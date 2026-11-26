use super::*;
use crate::fetcher::sources;

#[tokio::test]
async fn version_sync_is_exclusive_and_commits_only_successful_lines() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let journal = journal::Journal::new(
        config
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();
    let mc = "1.20.4";
    for loader in ["forge", "fabric", "neoforge"] {
        journal
            .sync(mc.into(), loader.into(), vec!["1.0".into()])
            .await
            .unwrap();
    }
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    for source in [sources::FORGE, sources::FABRIC, sources::NEO] {
        app.config_store()
            .set(
                "fetcher",
                source.0,
                crate::config::ConfigValue::String(base.clone()),
            )
            .await
            .unwrap();
    }
    let gate = Arc::new(tokio::sync::Notify::new());
    let wait = gate.clone();
    let upstream_app = Router::new()
        .route(
            "/net/minecraftforge/forge/maven-metadata.xml",
            get(move || async move {
                wait.notified().await;
                "<metadata><version>1.20.4-49.1</version></metadata>"
            }),
        )
        .route("/versions/loader/1.20.4", get(|| async { "not JSON" }))
        .route(
            "/net/neoforged/neoforge/maven-metadata.xml",
            get(|| async { "<metadata></metadata>" }),
        );
    let server = tokio::spawn(async move { axum::serve(upstream, upstream_app).await.unwrap() });
    let new_router = || router(app.clone(), Arc::new(Admin), "http://localhost:3000".into());
    let r = new_router();
    let sync = |body| request(&r, "/sync", Some(body), true, true);
    assert_eq!(sync(json!({"mc_version":"../x"})).await.0, 400);
    assert!(!sync(json!({"mc_version":mc,"loader":null}))
        .await
        .0
        .is_success());
    let (status, job) = sync(json!({"mc_version":mc})).await;
    assert_eq!(status, 202, "{job}");
    assert_eq!(job["status"], "running");
    assert_eq!(job["mc_version"], mc);
    assert!(job["id"].is_string());
    for body in [
        json!({"mc_version":mc}),
        json!({"mc_version":mc,"loader":"fabric"}),
    ] {
        assert_eq!(sync(body).await.0, 409);
    }
    assert_eq!(
        request(&r, "", None, true, false).await.1["sync_jobs"][0]["status"],
        "running"
    );
    // A replacement process has no in-flight worker to report.
    assert_eq!(
        request(&new_router(), "", None, true, false).await.1["sync_jobs"],
        json!([])
    );
    gate.notify_one();
    let view = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, view) = request(&r, "", None, true, false).await;
            if view["sync_jobs"][0]["status"] != "running" {
                break view;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let finished = &view["sync_jobs"][0];
    assert_eq!(finished["id"], job["id"]);
    assert_eq!(finished["status"], "partial");
    assert_eq!(
        finished["lines"],
        json!([
            {"loader":"forge","status":"completed","count":1},
            {"loader":"fabric","status":"failed","error":"validation_catalog_unavailable"},
            {"loader":"neoforge","status":"completed","count":0}
        ])
    );
    let active: Vec<_> = view["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["available"] == true)
        .map(|v| {
            (
                v["loader"].as_str().unwrap(),
                v["loader_version"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(active, [("fabric", "1.0"), ("forge", "49.1")]);
    // A cancellation request is idempotent and the next loader must not be fetched.
    let (code, second) = sync(json!({"mc_version":mc})).await;
    assert_eq!(code, 202);
    let endpoint = format!("/sync/{}/cancel", second["id"].as_str().unwrap());
    let (_, running) = request(&r, "/activity", None, true, false).await;
    assert_eq!(running["sync_jobs"][0]["status"], "running");
    assert_eq!(request(&r, &endpoint, Some(json!({})), true, false).await.0, 403);
    assert_eq!(request(&r, &endpoint, Some(json!({})), true, true).await.0, 200);
    gate.notify_one();
    let cancelled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, activity) = request(&r, "/activity", None, true, false).await;
            let state = &activity["sync_jobs"][0];
            if state["status"] == "cancelled" { break state.clone(); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(cancelled["lines"][1]["status"], "cancelled");
    assert_eq!(cancelled["lines"][2]["status"], "cancelled");
    assert_eq!(request(&r, &endpoint, Some(json!({})), true, true).await.0, 200);
    server.abort();
}

#[tokio::test]
async fn validation_tree_and_sync_align_with_local_catalog_constraints() {
    use crate::server_metadata::{
        parse_rfc3339_utc_secs,
        store::{StagedAsset, StagedRelease},
        RequirementRecord, SyncRunRecord, PROVIDER_FABRIC, QUERY_FABRIC_MC_LOADERS,
        UID_FABRIC_INSTALLER, UID_FABRIC_LOADER, UID_MINECRAFT, UID_NEOFORGE,
    };

    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let journal = journal::Journal::new(
        config
            .database_path
            .with_file_name("bridge-validation.sqlite3"),
    );
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app = Application::initialize(config, store).await.unwrap();

    // Seed local metadata catalog with MC 26.3 (2026-09-15T11:23:02Z; cutoff = 2026-09-20T11:23:02Z)
    let versions_svc = app.server_versions();
    let meta = versions_svc.metadata();
    let cat_store = meta.store();
    let gen = cat_store.create_staging_generation().unwrap();
    let mc_t = parse_rfc3339_utc_secs("2026-09-15T11:23:02Z").unwrap();
    let now = crate::server_metadata::now_unix_secs();

    cat_store
        .stage_releases(
            gen,
            &[
                StagedRelease {
                    component_uid: UID_MINECRAFT.into(),
                    version: "26.3".into(),
                    raw_type: Some("release".into()),
                    official_stable: None,
                    recommended: None,
                    release_time_raw: Some("2026-09-15T11:23:02Z".into()),
                    release_time_utc: Some(mc_t),
                    sources_json: "[\"mojang\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![],
                },
                // Valid post-cutoff latest Fabric Loader
                StagedRelease {
                    component_uid: UID_FABRIC_LOADER.into(),
                    version: "0.20.1".into(),
                    raw_type: Some("release".into()),
                    official_stable: Some(true),
                    recommended: Some(true),
                    release_time_raw: Some("2026-10-19T19:02:12Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-10-19T19:02:12Z"),
                    sources_json: "[\"prism\",\"fabric_meta\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![],
                },
                // Valid post-cutoff historical Fabric Loader (`stable: false` in Fabric Meta)
                StagedRelease {
                    component_uid: UID_FABRIC_LOADER.into(),
                    version: "0.20.0".into(),
                    raw_type: Some("release".into()),
                    official_stable: Some(false),
                    recommended: Some(false),
                    release_time_raw: Some("2026-10-15T10:23:56Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-10-15T10:23:56Z"),
                    sources_json: "[\"prism\",\"fabric_meta\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![],
                },
                // Pre-cutoff Fabric Loader (must be excluded by 120h rule)
                StagedRelease {
                    component_uid: UID_FABRIC_LOADER.into(),
                    version: "0.19.5".into(),
                    raw_type: Some("release".into()),
                    official_stable: Some(false),
                    recommended: Some(false),
                    release_time_raw: Some("2026-08-28T11:01:04Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-08-28T11:01:04Z"),
                    sources_json: "[\"prism\",\"fabric_meta\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![],
                },
                // Nonstandard Fabric Loader (must be excluded even if after cutoff)
                StagedRelease {
                    component_uid: UID_FABRIC_LOADER.into(),
                    version: "0.10.6+build.214".into(),
                    raw_type: Some("release".into()),
                    official_stable: Some(false),
                    recommended: Some(false),
                    release_time_raw: Some("2026-10-16T00:00:00Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-10-16T00:00:00Z"),
                    sources_json: "[\"prism\",\"fabric_meta\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![],
                },
                // Standard Fabric Installer so Fabric is installable
                StagedRelease {
                    component_uid: UID_FABRIC_INSTALLER.into(),
                    version: "1.1.2".into(),
                    raw_type: None,
                    official_stable: Some(true),
                    recommended: None,
                    release_time_raw: None,
                    release_time_utc: None,
                    sources_json: "[\"fabric_meta\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![],
                    assets: vec![StagedAsset {
                        purpose: "installer".into(),
                        group_id: Some("net.fabricmc".into()),
                        artifact_id: Some("fabric-installer".into()),
                        version: Some("1.1.2".into()),
                        classifier: None,
                        maven_path: None,
                        url: Some("https://maven.fabricmc.net/fabric-installer-1.1.2.jar".into()),
                        hash_algo: None,
                        hash_value: None,
                        size_bytes: None,
                        source_name: "fabric_installer".into(),
                    }],
                },
                // Standard NeoForge release vs preview beta
                StagedRelease {
                    component_uid: UID_NEOFORGE.into(),
                    version: "26.3.0.113".into(),
                    raw_type: None,
                    official_stable: None,
                    recommended: None,
                    release_time_raw: Some("2026-10-01T00:00:00Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-10-01T00:00:00Z"),
                    sources_json: "[\"prism\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![RequirementRecord {
                        ordinal: 0,
                        target_uid: UID_MINECRAFT.into(),
                        constraint_kind: "equals".into(),
                        target_version: Some("26.3".into()),
                        evidence: None,
                    }],
                    assets: vec![StagedAsset {
                        purpose: "installer".into(),
                        group_id: Some("net.neoforged".into()),
                        artifact_id: Some("neoforge".into()),
                        version: Some("26.3.0.113".into()),
                        classifier: Some("installer".into()),
                        maven_path: None,
                        url: Some("https://maven.neoforged.net/releases/neoforge-26.3.0.113-installer.jar".into()),
                        hash_algo: None,
                        hash_value: None,
                        size_bytes: None,
                        source_name: "prism".into(),
                    }],
                },
                StagedRelease {
                    component_uid: UID_NEOFORGE.into(),
                    version: "26.3.0.0-beta".into(),
                    raw_type: None,
                    official_stable: None,
                    recommended: None,
                    release_time_raw: Some("2026-09-16T00:00:00Z".into()),
                    release_time_utc: parse_rfc3339_utc_secs("2026-09-16T00:00:00Z"),
                    sources_json: "[\"prism\"]".into(),
                    conflicts_json: None,
                    entry_key: None,
                    requirements: vec![RequirementRecord {
                        ordinal: 0,
                        target_uid: UID_MINECRAFT.into(),
                        constraint_kind: "equals".into(),
                        target_version: Some("26.3".into()),
                        evidence: None,
                    }],
                    assets: vec![StagedAsset {
                        purpose: "installer".into(),
                        group_id: Some("net.neoforged".into()),
                        artifact_id: Some("neoforge".into()),
                        version: Some("26.3.0.0-beta".into()),
                        classifier: Some("installer".into()),
                        maven_path: None,
                        url: Some("https://maven.neoforged.net/releases/neoforge-26.3.0.0-beta-installer.jar".into()),
                        hash_algo: None,
                        hash_value: None,
                        size_bytes: None,
                        source_name: "prism".into(),
                    }],
                },
            ],
        )
        .unwrap();
    cat_store
        .upsert_provider_answer(
            PROVIDER_FABRIC,
            QUERY_FABRIC_MC_LOADERS,
            "26.3",
            "listed",
            Some(&json!({"loaders": ["0.20.1", "0.20.0", "0.19.5", "0.10.6+build.214"]}).to_string()),
            Some("fp-26-3"),
            now,
            now + 3600,
            None,
            None,
        )
        .unwrap();
    let run = SyncRunRecord {
        run_id: "seed-26-3".into(),
        status: "succeeded".into(),
        stage: "complete".into(),
        trigger: "test".into(),
        started_at: now,
        finished_at: Some(now),
        bytes_read: 0,
        entries_read: 0,
        supplemental_fetched: 0,
        prism_not_modified: false,
        published_generation_id: Some(gen),
        error: None,
        summary_json: None,
    };
    cat_store
        .commit_generation(gen, Some("sha263"), None, None, None, &[], &run)
        .unwrap();

    // Pre-seed stale/out-of-constraint rows in bridge-validation journal (simulating pre-fix DB)
    journal
        .sync(
            "26.3".into(),
            "fabric".into(),
            vec![
                "0.20.1".into(),
                "0.20.0".into(),
                "0.19.5".into(),
                "0.10.6+build.214".into(),
            ],
        )
        .await
        .unwrap();
    journal
        .sync(
            "26.3".into(),
            "neoforge".into(),
            vec!["26.3.0.113".into(), "26.3.0.0-beta".into()],
        )
        .await
        .unwrap();

    let r = router(app.clone(), Arc::new(Admin), "http://localhost:3000".into());

    // 1. Even BEFORE re-syncing, GET /api/admin/bridge-validation filters out nonstandard & out-of-constraint targets!
    let (status, before) = request(&r, "", None, true, false).await;
    assert_eq!(status, 200);
    let mut visible: Vec<(String, String)> = before["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["loader"].as_str().unwrap().to_string(),
                t["loader_version"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    visible.sort();
    assert_eq!(
        visible,
        vec![
            ("fabric".into(), "0.20.0".into()),
            ("fabric".into(), "0.20.1".into()),
            ("neoforge".into(), "26.3.0.113".into()),
        ]
    );

    // 2. Syncing fabric and neoforge commits ONLY the eligible builds and prunes dead withdrawn rows.
    let (s_fab, res_fab) = request(
        &r,
        "/sync",
        Some(json!({"mc_version": "26.3", "loader": "fabric"})),
        true,
        true,
    )
    .await;
    assert_eq!(s_fab, 200, "{res_fab}");
    assert_eq!(res_fab["count"], 2);

    let (s_neo, res_neo) = request(
        &r,
        "/sync",
        Some(json!({"mc_version": "26.3", "loader": "neoforge"})),
        true,
        true,
    )
    .await;
    assert_eq!(s_neo, 200, "{res_neo}");
    assert_eq!(res_neo["count"], 1);

    let (snap_targets, _) = journal.snapshot().await.unwrap();
    let mut persisted: Vec<(String, String, bool)> = snap_targets
        .into_iter()
        .map(|t| (t.target.loader, t.target.loader_version, t.available))
        .collect();
    persisted.sort();
    assert_eq!(
        persisted,
        vec![
            ("fabric".into(), "0.20.0".into(), true),
            ("fabric".into(), "0.20.1".into(), true),
            ("neoforge".into(), "26.3.0.113".into(), true),
        ]
    );

    // 3. Full-MC sync (`scope: "all"`) syncs all supported MC versions from local catalog.
    let (s_all, job_all) = request(
        &r,
        "/sync",
        Some(json!({"scope": "all", "loaders": ["fabric", "neoforge"]})),
        true,
        true,
    )
    .await;
    assert_eq!(s_all, 202, "{job_all}");
    assert_eq!(job_all["scope"], "all");
    assert_eq!(job_all["mc_versions_total"], 1);
    let done_all = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, act) = request(&r, "/activity", None, true, false).await;
            let state = &act["sync_jobs"][0];
            if state["status"] != "running" {
                break state.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done_all["status"], "completed", "{done_all}");
    assert_eq!(done_all["mc_versions_completed"], 1);
}
