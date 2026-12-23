use super::*;
use crate::{
    application::{ApplicationConfig, SqliteStore},
    auth::{Actor, AuthError},
};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

mod auto_jobs;
mod lab_management;
mod sync_jobs;
mod seed_smoke;

#[test]
fn validation_catalog_enforces_minimum_mc_1_20_and_calendar_26_x() {
    for mc in ["1.20", "1.20.1", "1.20.2", "1.20.4", "1.20.10", "1.21", "26.1", "26.1.2"] {
        assert!(validate_line("fabric", mc).is_ok(), "{mc}");
    }
    for old in ["1.9", "1.19.4", "1.19", "1.12.2"] {
        let err = validate_line("fabric", old).unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST, "{old}");
        assert_eq!(err.1 .0["error"], "unsupported_mc_version", "{old}");
    }
    for bad in ["../1.20", "1..20", "01.20", "26.3-rc1", "26.3.2.0", "*"] {
        assert!(validate_line("fabric", bad).is_err(), "{bad}");
    }
}
struct Admin;
#[async_trait::async_trait]
impl Authenticator for Admin {
    async fn authenticate(&self, s: &str) -> Result<Actor, AuthError> {
        if s != "fixture" {
            return Err(AuthError::Unauthorized);
        }
        Ok(Actor {
            sub: "admin".into(),
            username: "admin".into(),
        })
    }
}
async fn request(
    app: &Router,
    endpoint: &str,
    payload: Option<Value>,
    cookie: bool,
    csrf: bool,
) -> (StatusCode, Value) {
    let mut r = Request::builder().uri(if endpoint.starts_with("/api/system/") {endpoint.to_owned()} else {format!("/api/admin/bridge-validation{endpoint}")});
    if cookie {
        r = r.header("cookie", "mcs_session=fixture");
    }
    if csrf {
        r = r
            .header("origin", "http://localhost:3000")
            .header("x-mcs-request", "1");
    }
    let req = if let Some(payload) = payload {
        r.method("POST")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
    } else {
        r.body(Body::empty())
    };
    let response = app.clone().oneshot(req.unwrap()).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn artifact_target_api_uses_live_links_not_obsolete_run_history() {
    let temp=tempfile::tempdir().unwrap();
    let cfg=ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store=Arc::new(SqliteStore::open(&cfg.database_path).await.unwrap());
    let app=Application::initialize(cfg,store).await.unwrap();
    let manifest:BridgeArtifactManifest=serde_json::from_value(json!({"schema":1,"protocol":1,"artifact_id":"observed","file":"bridge.jar","loader":"forge","loader_versions":["48.0.0"],"mc_versions":["1.20.2"],"sha256":"1".repeat(64),"bridge_version":"1.0","size":123,"java_major":17})).unwrap();
    let id=manifest.artifact_id.clone();
    std::fs::write(temp.path().join("bridge-artifacts/manifests/observed.json"),serde_json::to_vec(&manifest).unwrap()).unwrap();
    let journal=journal::Journal::new(app.config().database_path.with_file_name("bridge-validation.sqlite3"));
    journal.sync("1.20.2".into(),"forge".into(),vec!["48.0.1".into()]).await.unwrap();
    let t=Target{mc_version:"1.20.2".into(),loader:"forge".into(),loader_version:"48.0.1".into()};
    let mut run=new_run(t.clone(),&Candidate{source:Source::Production,manifest});
    run.status="completed".into();
    run.exit_code = Some(0); run.elapsed_ms = Some(1);
    run.checks=catalog().iter().map(|c|Check{capability:c.id.into(),revision:c.revision,status:"passed".into(),detail:String::new()}).collect();
    assert!(run.fully_verified());
    run.checks[0].revision+=1; assert!(!run.fully_verified()); run.checks[0].revision-=1;
    run.checks[0].status="skipped".into(); assert!(!run.fully_verified());
    let edge=crate::bridge::artifact::VerifiedTarget::direct(t.mc_version,t.loader,t.loader_version);
    app.bridge_store().record_evidence(&id,&run.sha256,&edge,true).unwrap();
    let router=router(app.clone(),Arc::new(Admin),"http://localhost:3000".into());
    let path="/artifacts/observed/targets";
    assert_eq!(request(&router,path,None,false,false).await.0,401);
    let (code,body)=request(&router,path,None,true,false).await; assert_eq!(code,200);assert_eq!(body["targets"][0],json!(edge));
    assert_eq!(request(&router,"",None,true,false).await.1["targets"][0]["verified_artifact_ids"],json!([id]));
    app.remove_bridge_artifact(&id).await.unwrap();
    assert_eq!(request(&router,path,None,true,false).await.0,404);
    assert_eq!(request(&router,"",None,true,false).await.1["targets"][0]["verified_artifact_ids"],json!([]));
}

#[tokio::test]
async fn catalog_reports_deduplicated_inventory_after_startup_backfill() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let lab = temp.path().join("bridge-validation");
    let seed = lab.join("seeds/fabric/26.3/0.20.1");
    let source = temp.path().join("installer-output");
    std::fs::create_dir_all(&seed).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&lab, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::create_dir(&source).unwrap();
    for name in ["one.jar", "two.jar"] {
        std::fs::write(source.join(name), b"same bytes").unwrap();
    }
    seed_cache::materialize_libraries(&source, &lab.join("library-cache"), &seed.join("libraries")).unwrap();
    // Simulate migration from a pre-index deployment with an existing CAS.
    std::fs::remove_dir_all(lab.join("library-index")).unwrap();
    let router = router(app, Arc::new(Admin), "http://localhost:3000".into());
    // The startup migration runs on the blocking pool; a loaded CI runner can
    // need far more than the previous 5 s before the index reports ready.
    let stats = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let (status, res) = request(&router, "", None, true, false).await;
            assert_eq!(status, 200);
            if res["library_cache"].is_object() { break res["library_cache"].clone(); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("background inventory did not become ready");
    assert_eq!(stats["object_count"], 1);
    assert_eq!(stats["total_bytes"], 10);
    assert_eq!(stats["reference_count"], 2);
    assert!(stats["indexed_at_ms"].is_u64());
    let endpoint="/api/system/foundation-cache";
    let clear=format!("{endpoint}/clear");
    assert_eq!(request(&router,endpoint,None,false,false).await.0,401);
    assert_eq!(request(&router,&format!("{endpoint}?path=../seeds"),None,true,false).await.0,400);
    let (s,p)=request(&router,&format!("{endpoint}?limit=1"),None,true,false).await;
    assert_eq!(s,200);assert_eq!(p["entries"][0]["size"],10);assert_eq!(p["entries"][0]["reference_count"],2);
    assert!(matches!(p["entries"][0]["example_path"].as_str(),Some("one.jar"|"two.jar")));
    assert_eq!(request(&router,&clear,Some(json!({"confirm":true})),true,false).await.0,403);
    assert_eq!(request(&router,&clear,Some(json!({"confirm":false})),true,true).await.0,400);
    assert_eq!(request(&router,&format!("{clear}?path=one.jar"),Some(json!({"confirm":true})),true,true).await.0,400);
    let guard=seed::writer_lock(&lab).unwrap();
    assert_eq!(request(&router,&clear,Some(json!({"confirm":true})),true,true).await.0,409);
    drop(guard);
    let (s,removed)=request(&router,&clear,Some(json!({"confirm":true})),true,true).await;
    assert_eq!(s,200);assert_eq!(removed,json!({"removed_objects":1,"removed_bytes":10}));
    assert_eq!(request(&router,endpoint,None,true,false).await.1["object_count"],0);
    assert_eq!(std::fs::read(seed.join("libraries/one.jar")).unwrap(),b"same bytes");
}

#[tokio::test]
async fn conflicting_legacy_and_global_caches_are_unavailable_not_empty() {
    let temp=tempfile::tempdir().unwrap();
    for root in ["bridge-validation", "server-foundation"] {
        use std::os::unix::fs::DirBuilderExt;
        let cache=temp.path().join(root).join("library-cache");std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&cache).unwrap();
        std::fs::write(cache.join("sentinel"),root.as_bytes()).unwrap();
    }
    let mut ready=cache_startup::start(temp.path().to_owned());
    // Shutdown of the initializer without ever announcing readiness is distinct
    // from a successful inventory of zero objects.
    assert!(tokio::time::timeout(Duration::from_secs(5),ready.changed()).await.unwrap().is_err());
    let rt=crate::auth::protected_router(crate::api_foundation_cache::routes(temp.path().to_owned(),ready),Arc::new(Admin),"http://localhost:3000".into());
    let path="/api/system/foundation-cache";assert_eq!(request(&rt,path,None,true,false).await.0,503);
    assert_eq!(request(&rt,&format!("{path}/clear"),Some(json!({"confirm":true})),true,true).await.0,503);
    for root in ["bridge-validation", "server-foundation"] {assert_eq!(std::fs::read(temp.path().join(root).join("library-cache/sentinel")).unwrap(),root.as_bytes())}
}

#[tokio::test]
async fn protected_sync_and_manual_run_use_real_catalog_and_local_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(upstream,Router::new().route("/net/neoforged/neoforge/maven-metadata.xml",get(||async {"<metadata><version>20.4.237</version><version>20.4.238</version><version>20.5.1</version></metadata>"}))).await.unwrap()
    });
    app.config_store()
        .set(
            "fetcher",
            crate::fetcher::sources::NEO.0,
            crate::config::ConfigValue::String(base),
        )
        .await
        .unwrap();
    let jar = json!({"schema":1,"protocol":1,"artifact_id":"jar-1","file":"actual-file.jar","loader":"neoforge","loader_versions":["20.4.237"],"mc_versions":["1.20.4"],"sha256":"a".repeat(64),"bridge_version":"1.0","size":10,"java_major":17});
    std::fs::write(
        temp.path().join("bridge-artifacts/manifests/jar-1.json"),
        jar.to_string(),
    )
    .unwrap();
    let router = router(app, Arc::new(Admin), "http://localhost:3000".into());
    let line = json!({"loader":"neoforge","mc_version":"1.20.4"});
    assert_eq!(request(&router, "", None, false, false).await.0, 401);
    assert_eq!(request(&router, "/activity", None, false, false).await.0, 401);
    let (s, activity) = request(&router, "/activity", None, true, false).await;
    assert_eq!(s, 200);
    assert_eq!(activity, json!({"run":null,"sync_jobs":[],"auto_match_jobs":[]}));
    for endpoint in ["/verify", "/sync"] {
        assert_eq!(
            request(&router, endpoint, Some(line.clone()), true, false)
                .await
                .0,
            403
        );
    }
    assert_eq!(
        request(
            &router,
            "/sync",
            Some(json!({"loader":"neoforge","mc_version":"../x"})),
            true,
            true
        )
        .await
        .0,
        400
    );
    let (s, res) = request(&router, "/sync", Some(line), true, true).await;
    assert_eq!(s, 200, "{res}");
    assert_eq!(res["count"], 2);
    let get = request(&router, "", None, true, false).await.1;
    assert_eq!(get["targets"].as_array().unwrap().len(), 2);
    assert_eq!(get["artifacts"][0]["artifact_id"], "jar-1");
    assert_eq!(get["artifacts"][0]["schema"], jar["schema"]);
    assert_eq!(get["artifacts"][0]["bridge_version"], jar["bridge_version"]);
    assert!(get["runs"].as_array().unwrap().is_empty());
    // A trusted file may be tested outside its declared *build* range. That is not evidence of compatibility.
    let mut body = json!({"loader":"neoforge","mc_version":"1.20.4","loader_version":"20.4.999","artifact_id":"jar-1"});
    assert_eq!(
        request(&router, "/verify", Some(body.clone()), true, true)
            .await
            .0,
        400
    );
    // A deliberately incomplete local seed fails before any downloads.
    std::fs::create_dir_all(temp.path().join("bridge-validation/seeds/neoforge/1.20.4/20.4.238")).unwrap();
    body["loader_version"] = json!("20.4.238");
    let (s, run) = request(&router, "/verify", Some(body), true, true).await;
    assert_eq!(s, 202, "{run}");
    let finished = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let got = request(&router, "", None, true, false).await.1;
            if got["runs"][0]["status"] != "running" {
                break got["runs"][0].clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(finished["status"], "not_tested");
    assert!(run["started_at_ms"].is_u64());
    assert!(run["finished_at_ms"].is_null());
    assert_eq!(run["phase"], "preparing");
    assert_eq!(finished["phase"], "not_tested");
    assert!(finished["stage_logs"].as_array().unwrap().iter().any(|stage|
        stage["lines"].as_array().unwrap().contains(&finished["summary"])));
    assert!(finished["finished_at_ms"].is_u64());
    assert_eq!(finished["started_at_ms"], run["started_at_ms"]);
    assert_eq!(finished["checks"], json!([]));
    assert_eq!(finished["file"], "actual-file.jar");
    assert_eq!(finished["sha256"], jar["sha256"]);
    let (s, activity) = request(&router, "/activity", None, true, false).await;
    assert_eq!(s, 200);
    assert_eq!(activity["run"], finished);
}

#[tokio::test]
async fn resync_preserves_evidence_and_recovers_abandoned_runs() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("lab.sqlite3");
    let j = journal::Journal::new(path.clone());
    let t = Target {
        mc_version: "26.1.2".into(),
        loader: "neoforge".into(),
        loader_version: "26.1.2.128-beta+pre-3".into(),
    };
    assert!(valid_build(&t.loader_version));
    j.sync(
        t.mc_version.clone(),
        t.loader.clone(),
        vec![t.loader_version.clone()],
    )
    .await
    .unwrap();
    let r = Run {
        id: "run".into(),
        target: t.clone(),
        artifact_id: "jar".into(),
        file: "file.jar".into(),
        sha256: "a".repeat(64),
        source: None,
        started_at_ms: Some(123),
        finished_at_ms: None,
        phase: Some("preparing".into()),
        status: "running".into(),
        summary: String::new(),
        checks: vec![],
        elapsed_ms: None,
        exit_code: None,
        log_tail: None,
        stage_logs: vec![],
    };
    let prelaunch = record_result(r.clone(), crate::bridge::manual_validation::ValidationEvidence {
        error: Some("seed digest mismatch before spawn".into()),
        ..Default::default()
    });
    assert_eq!(prelaunch.status, "not_tested");
    assert_eq!(prelaunch.summary, "seed digest mismatch before spawn");
    assert!(prelaunch.checks.is_empty());
    let report = crate::bridge::manual_validation::ValidationEvidence {
        passed: false,
        jvm_started: true,
        sha256: Some(r.sha256.clone()),
        checks: [("telemetry.tps".into(), json!({"value":19.9}))].into(),
        failed_checks: [("command.complete".into(), "no suggestions".into())].into(),
        skipped_checks: [("players.list".into(), "client unavailable".into())].into(),
        error: Some("Failed checks".into()),
        elapsed_ms: 12000,
        exit_code: Some(1),
        log_tail: Some("loader rejected dependencies".into()),
        ..Default::default()
    };
    let finished = record_result(
        Run {
            id: "finished".into(),
            ..r.clone()
        },
        report,
    );
    j.start(finished.clone(), None, false).await.unwrap();
    j.finish(finished).await.unwrap();
    // Earlier rows omit the optional field. A checkpoint on a newer row survives restart.
    assert!(serde_json::to_value(&r).unwrap().get("stage_logs").is_none());
    j.start(r.clone(), None, false).await.unwrap();
    let progress = crate::bridge::manual_validation::Progress::default();
    progress.phase("launching");
    progress.log("starting child");
    j.finish(Run { stage_logs: progress.diagnostics().2, ..r.clone() }).await.unwrap();
    j.sync(t.mc_version.clone(), t.loader.clone(), vec![])
        .await
        .unwrap();
    assert_eq!(
        j.start(Run {
            id: "withdrawn".into(),
            ..r
        }, None, false)
        .await
        .unwrap_err()
        .0,
        StatusCode::BAD_REQUEST
    );
    drop(j);
    let (targets, runs) = journal::Journal::new(path).snapshot().await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].target, t);
    assert!(!targets[0].available);
    assert_eq!(runs.len(), 2);
    let failed = &runs[1];
    assert_eq!(failed.status, "failed");
    assert_eq!(
        failed.log_tail.as_deref(),
        Some("loader rejected dependencies")
    );
    assert_eq!(
        (failed.exit_code, failed.elapsed_ms),
        (Some(1), Some(12000))
    );
    assert_eq!(failed.checks.len(), 3);
    assert!(failed.checks.iter().any(|c| c.capability == "players.list" && c.status == "skipped" && c.detail == "client unavailable"));
    assert!(failed
        .checks
        .iter()
        .any(|c| c.capability == "command.complete"
            && c.status == "failed"
            && c.detail == "no suggestions"));
    assert!(failed
        .checks
        .iter()
        .any(|c| c.capability == "telemetry.tps" && c.status == "passed" && c.revision == 1));
    assert_eq!(runs[0].target, t);
    assert_eq!(runs[0].status, "interrupted");
    let expected = progress.diagnostics().2;
    assert!(expected[0].started_at_ms.is_some());
    assert_eq!(runs[0].stage_logs, expected);
    assert!(failed.stage_logs.is_empty());
}

#[test]
fn stage_logs_bound_noisy_diagnostics_and_preserve_order() {
    use crate::bridge::manual_validation::{Progress, StageLog};
    let old = json!({"phase": "installing", "lines": ["first"]});
    let legacy: StageLog = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(legacy).unwrap(), old);
    let p = Progress::default();
    p.log("initial");
    p.phase("installing");
    p.log("first");
    p.phase("installing");
    p.log("second\nline");
    p.phase("checking");
    p.log("check");
    p.phase("installing");
    let (_, _, stages) = p.diagnostics();
    assert_eq!(
        stages.iter().map(|s| s.phase.as_str()).collect::<Vec<_>>(),
        ["preparing", "installing", "checking", "installing"]
    );
    assert_eq!(stages[1].lines, ["first", "second line"]);
    for n in 0..100 {
        p.phase(if n % 2 == 0 { "a" } else { "b" });
        for _ in 0..40 {
            p.log("界".repeat(200));
        }
    }
    p.log("last");
    let (_, _, stages) = p.diagnostics();
    assert_eq!(stages.len(), 32);
    assert_eq!(stages.last().unwrap().lines.last().unwrap(), "last");
    assert!(stages.iter().all(|s| s.lines.len() <= 32));
    let lengths: Vec<_> = stages
        .iter()
        .flat_map(|s| s.lines.iter().map(String::len))
        .collect();
    assert!(lengths.iter().all(|&n| n <= 512));
    assert!(lengths.iter().sum::<usize>() <= 8192);
}

async fn assert_live_failure(
    router: &Router,
    app: &Application,
    seed: &std::path::Path,
    target: &Target,
) {
    use std::{fs, os::unix::fs::PermissionsExt};
    let journal = journal::Journal::new(
        app.config()
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    journal
        .sync(
            target.mc_version.clone(),
            target.loader.clone(),
            vec![target.loader_version.clone()],
        )
        .await
        .unwrap();
    let module = seed.join("libraries/net/neoforged/neoforge/20.4.237");
    fs::create_dir_all(&module).unwrap();
    fs::write(module.join("unix_args.txt"), "fixture").unwrap();
    let release = seed.join("release");
    let java = seed.join("java");
    fs::write(&java, format!("#!/bin/sh\necho before-flood\ni=0; while [ $i -lt 1200 ]; do echo 123456789; i=$((i+1)); done\necho real-loader-error >&2\nwhile [ ! -e '{}' ]; do /bin/sleep .1; done\necho final-output\nexit 3\n", release.display())).unwrap();
    fs::set_permissions(java, fs::Permissions::from_mode(0o700)).unwrap();
    let selection = json!({"loader":target.loader,"mc_version":target.mc_version,"loader_version":target.loader_version,"artifact_id":"demo","accept_eula":false});
    let (status, run) = request(router, "/verify", Some(selection.clone()), true, true).await;
    assert_eq!(status, 202, "{run}");
    assert_eq!(
        request(router, "/verify", Some(selection), true, true)
            .await
            .0,
        409
    );
    for active in [true, false] {
        let row = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let list = request(router, "", None, true, false).await.1;
                let row = &list["runs"][0];
                if row["id"] == run["id"]
                    && row["log_tail"]
                        .as_str()
                        .is_some_and(|s| s.contains("real-loader-error"))
                    && (row["status"] == "running") == active
                {
                    break row.clone();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(row["started_at_ms"], run["started_at_ms"]);
        let stages = row["stage_logs"].as_array().unwrap();
        assert!(stages.iter().any(|s| s["phase"] == "preparing_exact_seed"));
        assert!(stages.iter().any(|s| s["phase"] == "waiting_for_bridge"));
        if !active {
            assert!(stages.last().unwrap()["lines"].as_array().unwrap().contains(&row["summary"]));
        }
        let log = row["log_tail"].as_str().unwrap();
        assert!(!log.contains("before-flood") && log.len() <= 8400);
        if active {
            assert_eq!(row["phase"], "waiting_for_bridge");
            assert!(row["finished_at_ms"].is_null());
            fs::write(&release, "").unwrap();
        } else {
            assert_eq!(row["status"], "failed");
            assert_eq!(row["exit_code"], 3);
            assert!(row["finished_at_ms"].is_u64() && log.contains("final-output"));
        }
    }
}

#[tokio::test]
async fn lab_only_import_is_addressable_but_never_selected_in_production() {
    use crate::bridge::artifact::BridgeCompatibility;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{Cursor, Write},
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let config = ApplicationConfig::from_data_root(root).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let router = router(app.clone(), Arc::new(Admin), "http://localhost:3000".into());
    let prod =
        BridgeArtifactManager::new(BridgeArtifactConfig::new(Source::Production.store(root)))
            .unwrap();
    let lab_path = Source::Lab.store(root);
    assert_eq!(request(&router, "", None, true, false).await.0, 200);
    assert!(
        !lab_path.exists(),
        "GET must not provision an optional store"
    );
    let lab = BridgeArtifactManager::new(BridgeArtifactConfig::new(&lab_path)).unwrap();
    let import = |manager: &BridgeArtifactManager, id: &str, version: &str| {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::<u8>::new()));
        zip.start_file(
            "META-INF/neoforge.mods.toml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        write!(
            zip,
            "modLoader=\"javafml\"\n[[mods]]\nmodId=\"mcs_bridge\"\nversion=\"{version}\"\n"
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let jar = format!("{id}.jar");
        let manifest = json!({"schema":1,"protocol":1,"artifact_id":id,"file":jar,"loader":"neoforge","loader_versions":[">=20.4.1"],"mc_versions":["1.20.4"],"sha256":format!("{:x}",Sha256::digest(&bytes)),"bridge_version":version,"size":bytes.len(),"java_major":17});
        fs::write(root.join(&jar), bytes).unwrap();
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        manager
            .import(root.join("manifest.json"), root.join(jar))
            .unwrap()
    };
    import(&prod, "installed-release", "1.0");
    let demo = import(&lab, "demo", "99.0");
    let (status, view) = request(&router, "", None, true, false).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["artifacts"][0]["source"], "production");
    assert_eq!(view["artifacts"][1]["artifact_id"], "demo");
    assert_eq!(view["artifacts"][1]["source"], "lab");
    assert_eq!(app.list_bridge_artifacts().await.unwrap().len(), 1);
    let target = Target {
        mc_version: "1.20.4".into(),
        loader: "neoforge".into(),
        loader_version: "20.4.237".into(),
    };
    let policy = BridgeCompatibility {
        mc_version: target.mc_version.clone(),
        loader: crate::modpack::ModLoaderType::NeoForge,
        loader_version: target.loader_version.clone(),
        java_major: 17,
        protocol: 1,
    };
    assert_eq!(
        prod.select_preferred(&policy).unwrap().artifact_id,
        "installed-release"
    );
    let state = Lab {
        app: app.clone(),
        cache_ready: tokio::sync::watch::channel(true).1,
        journal: journal::Journal::new(root.join("test-journal")),
        catalog: ModpackApiState::new(app.config_store()),
        sync: Arc::new(Semaphore::new(1)),
        latest_sync: Default::default(),
        active: Arc::new(Semaphore::new(1)),
    };
    let selected = state
        .inventory()
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.manifest.artifact_id == "demo")
        .unwrap();
    let seed = root.join("bridge-validation/seeds/neoforge/1.20.4/20.4.237");
    fs::create_dir_all(seed.join("libraries")).unwrap();
    fs::write(seed.join("java"), b"").unwrap();
    fs::write(seed.join("eula.txt"), b"eula=false\n").unwrap();
    assert_eq!(
        input(root, &target, &selected, false).unwrap().bridge_jar,
        lab_path.join(format!("objects/{}.jar", demo.sha256))
    );
    // Keep seed across this run so we can verify eula.txt rewrite in place.
    app.config_store()
        .set(
            "bridge_validation",
            "seed_cleanup_policy",
            crate::config::ConfigValue::String("retain".into()),
        )
        .await
        .unwrap();
    // Use the real owner/checkpoint loop, but a controlled failing child rather
    // than claiming bridge compatibility from a fixture.
    assert_live_failure(&router, &app, &seed, &target).await;
    assert_eq!(fs::read(seed.join("eula.txt")).unwrap(), b"eula=true\n");
    // Even an identical release in both inventories is ambiguous, not preference.
    import(&lab, "installed-release", "1.0");
    for (endpoint, body) in [
        ("", None),
        (
            "/verify",
            Some(
                json!({"loader":"neoforge","mc_version":"1.20.4","loader_version":"20.4.237","artifact_id":"demo"}),
            ),
        ),
    ] {
        let (status, body) = request(&router, endpoint, body, true, true).await;
        assert_eq!(status, 409);
        assert_eq!(body["error"], "duplicate_validation_artifact_id");
    }
}

#[tokio::test]
async fn bundle_export_returns_zip_and_import_requires_synced_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let router = router(app, Arc::new(Admin), "http://localhost:3000".into());

    // Export succeeds even on an empty store and uses the required filename format.
    let export_req = Request::builder()
        .method("GET")
        .uri("/api/admin/bridge-validation/bundle/export")
        .header("cookie", "mcs_session=fixture")
        .body(Body::empty())
        .unwrap();
    let export_resp = router.clone().oneshot(export_req).await.unwrap();
    assert_eq!(export_resp.status(), StatusCode::OK);
    assert_eq!(
        export_resp.headers().get("content-type").unwrap(),
        "application/zip"
    );
    let disp = export_resp
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        disp.contains("bridge_artifacts_with_verification_") && disp.contains(".zip"),
        "unexpected disposition: {disp}"
    );
    let zip_bytes = axum::body::to_bytes(export_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert!(!zip_bytes.is_empty());

    // Import must be rejected when server metadata catalog has not been synced.
    let import_req = Request::builder()
        .method("POST")
        .uri("/api/admin/bridge-validation/bundle/import")
        .header("cookie", "mcs_session=fixture")
        .header("origin", "http://localhost:3000")
        .header("x-mcs-request", "1")
        .header("content-type", "application/zip")
        .body(Body::from(zip_bytes))
        .unwrap();
    let import_resp = router.oneshot(import_req).await.unwrap();
    assert_eq!(import_resp.status(), StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(import_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["error"], "metadata_catalog_not_synced");
}

#[tokio::test]
async fn auto_match_with_sync_catalog_first_returns_waiting_for_sync_immediately() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let router = router(app, Arc::new(Admin), "http://localhost:3000".into());

    let (status, job) = request(
        &router,
        "/auto-match",
        Some(json!({
            "scope": "line",
            "mc_version": "1.20.4",
            "loader": "neoforge",
            "sync_catalog_first": true
        })),
        true,
        true,
    )
    .await;
    assert_eq!(status, 202, "{job}");
    assert_eq!(job["status"], "waiting_for_sync");
    let sync_id = job["sync_job_id"].as_str().unwrap_or_default();
    assert!(
        sync_id.starts_with("bridge-sync-"),
        "expected linked sync_job_id, got: {job}"
    );

    // Cancelling while waiting_for_sync succeeds cleanly.
    let job_id = job["id"].as_str().unwrap();
    let (cancel_status, cancelled) = request(
        &router,
        &format!("/auto-match/{job_id}/cancel"),
        Some(json!({})),
        true,
        true,
    )
    .await;
    assert_eq!(cancel_status, 200, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
}

#[tokio::test]
async fn auto_match_for_unsynced_single_mc_1_20_1_auto_syncs_instead_of_unknown_target() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let router = router(app, Arc::new(Admin), "http://localhost:3000".into());

    let (status, job) = request(
        &router,
        "/auto-match",
        Some(json!({
            "scope": "mc",
            "mc_version": "1.20.1",
            "sync_catalog_first": false
        })),
        true,
        true,
    )
    .await;
    assert_eq!(status, 202, "{job}");
    assert_eq!(job["status"], "waiting_for_sync");
    assert_eq!(job["mc_version"], "1.20.1");
    let sync_id = job["sync_job_id"].as_str().unwrap_or_default();
    assert!(
        sync_id.starts_with("bridge-sync-"),
        "expected linked sync_job_id, got: {job}"
    );

    let job_id = job["id"].as_str().unwrap();
    let (cancel_status, cancelled) = request(
        &router,
        &format!("/auto-match/{job_id}/cancel"),
        Some(json!({})),
        true,
        true,
    )
    .await;
    assert_eq!(cancel_status, 200, "{cancelled}");
    assert_eq!(cancelled["status"], "cancelled");
}
