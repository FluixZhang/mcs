//! Synthetic official-response fixtures only. No production keys or external HTTP.
use super::{community, resolver::{Resolver, PREPARE_CATALOG_FIXTURE}, types::*};
use crate::{catalog::{Catalog, Provider}, modpack::ModLoaderType};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

fn ids(provider: Provider) -> (&'static str, &'static str) {
    if provider == Provider::Cf { ("1042", "2042") } else { ("Root", "RootV") }
}
fn payload(provider: Provider) -> (Value, Value) {
    if provider == Provider::Cf {
        (json!({"id":1042,"classId":6,"gameId":432,"name":"Synthetic root","slug":"synthetic-mod"}), json!({
            "id":2042,"modId":1042,"fileName":"root.jar","fileLength":42,
            "downloadUrl":"https://edge.forgecdn.net/files/2042/root.jar",
            "hashes":[{"algo":1,"value":"a".repeat(40)}],"gameVersions":["1.20.1","Fabric"],"dependencies":[]
        }))
    } else {
        (json!({"id":"Root","project_type":"mod","title":"Synthetic root"}), json!({
            "id":"RootV","project_id":"Root","game_versions":["1.20.1"],"loaders":["fabric"],"dependencies":[],
            "files":[{"filename":"root.jar","url":"https://cdn.modrinth.com/data/Root/versions/RootV/root.jar",
                "size":42,"primary":true,"hashes":{"sha1":"a".repeat(40),"sha512":"b".repeat(128)}}]
        }))
    }
}
fn file_mut(provider: Provider, version: &mut Value) -> &mut Value {
    if provider == Provider::Cf { version } else { &mut version["files"][0] }
}
fn url_key(provider: Provider) -> &'static str { if provider == Provider::Cf { "downloadUrl" } else { "url" } }
fn catalog(provider: Provider, project: Value, version: Value) -> Catalog {
    let (project_path, version_path) = if provider == Provider::Cf {
        ("/mods/1042", "/mods/1042/files/2042")
    } else { ("/project/Root", "/version/RootV") };
    let (project, version) = if provider == Provider::Cf { (json!({"data":project}), json!({"data":version})) } else { (project, version) };
    // Any missing fixture is rejected by a provider cooldown BEFORE HTTP.
    Catalog::acquisition_fixture_for(provider, &[(project_path, project), (version_path, version)])
}
async fn resolve(provider: Provider, project: Value, version: Value) -> Result<super::resolver::ResolvedCommunityPlan, String> {
    let (_tx, rx) = watch::channel(false);
    let resolver = Resolver::with_catalog(catalog(provider, project, version), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
    let (project, version) = ids(provider);
    resolver.resolve(provider.name(), project, version, true).await
}

#[tokio::test]
async fn community_download_raw_url_and_exact_identity_survive_catalog_and_resolver() {
    for provider in [Provider::Cf, Provider::Mr] {
        let (project, version) = payload(provider);
        let (project_id, version_id) = ids(provider);
        let raw = catalog(provider, project.clone(), version.clone()).raw_install_version(provider, project_id, version_id).await.unwrap();
        assert_eq!(raw, version, "raw metadata must not drop or remap the official URL");
        let expected_url = if provider == Provider::Cf { version["downloadUrl"].as_str() } else { version["files"][0]["url"].as_str() };
        let resolved = resolve(provider, project, version.clone()).await.unwrap();
        assert_eq!(resolved.target_artifact.download_url.as_deref(), expected_url);
        assert_eq!(resolved.target_artifact.sha1.as_deref(), Some("a".repeat(40).as_str()));
        assert_eq!(resolved.target_artifact.size_bytes, 42);
        assert_eq!(resolved.target_mod.provider.as_deref(), Some(provider.name()));
        assert_eq!(resolved.target_mod.project_id.as_deref(), Some(project_id));
        assert_eq!(resolved.target_mod.version_id.as_deref(), Some(version_id));
        assert!(resolved.blockers.is_empty());
        assert!(resolved.dependency_artifacts.is_empty());
    }
}

#[tokio::test]
async fn community_download_missing_url_never_infers_distribution_denial_or_queries_dependencies() {
    for provider in [Provider::Cf, Provider::Mr] {
        for unavailable in [None, Some(Value::Null), Some(json!(false)), Some(json!(42)), Some(json!("")), Some(json!("  "))] {
            for distribution in [None, Some(Value::Null), Some(json!(true))] {
                let (mut project, mut version) = payload(provider);
                if let Some(value) = distribution { project["allowModDistribution"] = value; }
                let file = file_mut(provider, &mut version);
                if let Some(value) = unavailable.clone() { file[url_key(provider)] = value; }
                else { file.as_object_mut().unwrap().remove(url_key(provider)); }
                // No fixture for this required dependency: a lookup would mask the root failure.
                version["dependencies"] = if provider == Provider::Cf { json!([{"modId":9999,"relationType":3}]) }
                    else { json!([{"project_id":"Missing","version_id":"MissingV","dependency_type":"required"}]) };
                let error = resolve(provider, project, version).await.err().expect("unavailable root must fail before recursion");
                assert!(error.contains("无法准备主模组") && error.contains("有效下载地址") && error.contains("官方页面") && error.contains("上传"), "{error}");
                assert!(!error.contains("作者") && !error.contains("不允许第三方自动分发") && !error.contains("第三方分发"), "{error}");
                if provider == Provider::Cf { assert!(error.contains("具体原因未说明")); }
                assert!(!error.contains("Missing") && !error.contains("9999") && !error.contains("catalog_rate_limited"), "{error}");
            }
        }
    }
}

#[tokio::test]
async fn community_download_explicit_distribution_denial_blocks_even_an_available_url() {
    for url_available in [true, false] {
        let (mut project, mut version) = payload(Provider::Cf);
        project["allowModDistribution"] = json!(false);
        if !url_available { version["downloadUrl"] = Value::Null; }
        let error = resolve(Provider::Cf, project, version).await.err().unwrap();
        assert!(error.contains("CurseForge 明确标记该项目不允许第三方自动分发") && error.contains("官方页面") && error.contains("上传"), "{error}");
        assert!(!error.contains("作者") && !error.contains("具体原因未说明"));
    }
}

// Every case below reaches the REAL preparation function. The updater is a tripwire
// before the first artifact fetch: regressions fail here instead of doing HTTP.
fn blocked_cases(provider: Provider) -> Vec<(Value, Value, &'static str, CommunityFailureCode)> {
    let mut cases = Vec::new();
    for kind in ["missing_url", "origin", "hash", "incompatible", "zero_size", "oversize"] {
        let (project, mut version) = payload(provider);
        let file = file_mut(provider, &mut version);
        let expected = match kind {
            "missing_url" => { file[url_key(provider)] = Value::Null; "有效下载地址" }
            "origin" => { file[url_key(provider)] = json!("https://not-official.invalid/root.jar"); "官方 CDN" }
            "hash" => {
                if provider == Provider::Cf { file["hashes"][0]["value"] = json!("bad"); }
                else { file["hashes"]["sha512"] = json!("bad"); }
                "校验哈希格式无效"
            }
            "incompatible" => {
                version[if provider == Provider::Cf { "gameVersions" } else { "game_versions" }] = json!(["1.19"]);
                "兼容性未通过验证"
            }
            "zero_size" => { file[if provider == Provider::Cf { "fileLength" } else { "size" }] = json!(0); "文件大小无效" }
            _ => { file[if provider == Provider::Cf { "fileLength" } else { "size" }] = json!(MAX_SINGLE_FILE_BYTES + 1); "256 MiB" }
        };
        cases.push((project, version, expected, if kind == "missing_url" { CommunityFailureCode::DownloadUnavailable } else { CommunityFailureCode::CandidateRejected }));
    }
    if provider == Provider::Cf {
        let (mut project, version) = payload(provider);
        project["allowModDistribution"] = json!(false);
        cases.push((project, version, "不允许第三方自动分发", CommunityFailureCode::DistributionRestricted));
    }
    cases
}

#[tokio::test]
async fn community_download_blocked_roots_never_stage_download_create_plan_or_publish() {
    let _quota = community::lock_validation_fixture().await;
    let (app, _temp) = super::tests::application_fixture(ModLoaderType::Fabric).await;
    for provider in ["mods_modrinth_enabled", "mods_curseforge_enabled"] {
        app.config_store().set("fetcher", provider, crate::config::ConfigValue::Boolean(false)).await.unwrap();
    }
    let directory = app.get("instance").await.unwrap().metadata.instance_dir;
    std::fs::create_dir_all(directory.join("mods")).unwrap();
    let root = crate::instance::manager::open_directory_nofollow(&directory).unwrap();
    for provider in [Provider::Cf, Provider::Mr] {
        for (project, version, expected, expected_code) in blocked_cases(provider) {
            let task_id = crate::mod_operations::operation_id("modadd");
            let task = Arc::new(Mutex::new(Task {
                community_failure: None,
                batch_id: None,
                id:task_id.clone(), instance_id:"instance".into(), kind:TaskKind::CommunityPrepare, status:TaskStatus::Queued,
                phase:"queued".into(), started_ms:0, finished_ms:None, current_file:None, total:0, completed:0,
                cancel_requested:false, error:None, log_id:task_id.clone(), plan_id:None, plan:None, changed_files:None, refresh_error:None,
            }));
            let observer = task.clone();
            let updater: Arc<dyn Fn(Box<dyn FnOnce(&mut Task) + Send>) + Send + Sync> = Arc::new(move |update| {
                let mut task = observer.lock().unwrap();
                update(&mut task);
                assert_ne!(task.phase, "staging_candidates", "blocked root reached the download loop");
            });
            let (project_id, version_id) = ids(provider);
            let (_tx, rx) = watch::channel(false);
            let result = PREPARE_CATALOG_FIXTURE.scope(catalog(provider, project, version), community::run_community_prepare(
                app.clone(), "instance".into(), task_id, PrepareRequest { provider:provider.name().into(), project_id:project_id.into(), version_id:version_id.into(), include_dependencies:true },
                Some("fixture".into()), rx, updater, &root,
            )).await;
            let error = result.err().expect("blocked root created a plan");
            assert!(error.contains(expected) && error.contains("无法准备主模组"), "{error}");
            let task = task.lock().unwrap();
            assert_eq!(task.phase, "resolving_dependencies");
            let failure = task.community_failure.as_ref().expect("typed failure must survive the real prepare boundary");
            assert_eq!(failure.code, expected_code);
            assert_eq!(failure.provider, provider.name());
            assert_eq!(failure.project_id, project_id);
            assert_eq!(failure.version_id, version_id);
            assert_eq!(failure.file_name.as_deref(), Some("root.jar"));
            if expected_code == CommunityFailureCode::CandidateRejected { assert!(failure.manual_download.is_none()); }
            else {
                let guide = failure.manual_download.as_ref().unwrap();
                assert_eq!(guide.project_url.as_deref(), Some(if provider == Provider::Cf { "https://www.curseforge.com/minecraft/mc-mods/synthetic-mod" } else { "https://modrinth.com/mod/Root" }));
                assert!(guide.file_url.is_none());
            }
            let detail_json = serde_json::to_value(&*task).unwrap();
            let summary_json = serde_json::to_value(TaskSummary::from(&*task)).unwrap();
            assert_eq!(detail_json["community_failure"], summary_json["community_failure"]);
            assert!(!detail_json.to_string().contains("forgecdn.net") && !detail_json.to_string().contains("cdn.modrinth.com"));
            assert!(task.plan.is_none() && task.plan_id.is_none() && task.changed_files.is_none());
            assert!(!directory.join(".mcs/mod-additions").exists(), "blocked root reserved staging or wrote a plan/journal");
            assert_eq!(std::fs::read_dir(directory.join("mods")).unwrap().count(), 0);
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn community_download_exact_project_version_and_cancel_boundaries_remain_closed() {
    for provider in [Provider::Cf, Provider::Mr] {
        for wrong_parent in [true, false] {
            let (project, mut version) = payload(provider);
            let key = if wrong_parent { if provider == Provider::Cf { "modId" } else { "project_id" } } else { "id" };
            version[key] = if provider == Provider::Cf { json!(9999) } else { json!("Other") };
            let error = resolve(provider, project, version).await.err().unwrap();
            assert!(error.contains("供方版本归属未通过校验"), "{error}");
        }
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let resolver = Resolver::with_catalog(Catalog::acquisition_fixture_for(provider, &[]), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
        let (project, version) = ids(provider);
        assert!(resolver.resolve(provider.name(), project, version, true).await.err().unwrap().contains("取消"));
    }
}

#[tokio::test]
async fn community_download_required_dependency_selection_blocker_remains_reviewable() {
    let (project, mut version) = payload(Provider::Mr);
    version["dependencies"] = json!([{"project_id":"Dep","version_id":"DepV","dependency_type":"required"}]);
    let (_, mut dependency) = payload(Provider::Mr);
    dependency["id"] = json!("DepV"); dependency["project_id"] = json!("Dep");
    dependency["files"][0]["filename"] = json!("dep.jar");
    dependency["files"][0]["url"] = json!("https://cdn.modrinth.com/data/Dep/versions/DepV/dep.jar");
    for include in [false, true] {
        let catalog = Catalog::acquisition_fixture(&[("/project/Root", project.clone()), ("/version/RootV", version.clone()),
            ("/project/Dep", json!({"id":"Dep","project_type":"mod"})), ("/version/DepV", dependency.clone())]);
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(catalog, &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
        let resolved = resolver.resolve("modrinth", "Root", "RootV", include).await.unwrap();
        assert_eq!(resolved.dependencies.len(), 1);
        assert_eq!(resolved.dependencies[0].will_install, include);
        assert_eq!(resolved.dependency_artifacts.len(), usize::from(include));
        if include { assert!(resolved.blockers.is_empty()); }
        else { assert!(resolved.blockers.iter().any(|b| b.contains("缺失必需依赖 Dep"))); }
    }
}

#[tokio::test]
async fn community_download_http_failure_is_not_a_distribution_restriction() {
    use axum::{http::StatusCode, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().fallback(|| async { (StatusCode::BAD_GATEWAY, "fixture upstream body must not leak") });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for provider in [Provider::Cf, Provider::Mr] {
        let (_tx, rx) = watch::channel(false);
        let resolver = Resolver::with_catalog(Catalog::acquisition_http_fixture(address), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
        let (project, version) = ids(provider);
        let failure = resolver.resolve_with_failure(provider.name(), project, version, true).await.err().unwrap();
        assert!(!failure.message.contains("fixture upstream body") && !failure.message.contains("不允许第三方自动分发"));
        let details = failure.community_failure.unwrap();
        assert_eq!(details.code, CommunityFailureCode::MetadataUnavailable);
        assert_eq!(details.project_id, project);
        assert_eq!(details.version_id, version);
        assert!(details.manual_download.is_none() && details.file_name.is_none());
    }
    server.abort();
    let _ = server.await;
}

#[test]
fn community_download_old_tasks_and_summaries_remain_serde_compatible() {
    let legacy = json!({"id":"legacy","instance_id":"instance","kind":"community_prepare","status":"failed",
        "phase":"staging_candidates","started_ms":1,"total":1,"completed":0,"cancel_requested":false,
        "error":"候选缺少下载地址","log_id":"legacy"});
    let task: Task = serde_json::from_value(legacy.clone()).unwrap();
    let summary: TaskSummary = serde_json::from_value(legacy).unwrap();
    assert!(task.community_failure.is_none() && summary.community_failure.is_none());
    assert!(serde_json::to_value(task).unwrap().get("community_failure").is_none());
    assert!(serde_json::to_value(summary).unwrap().get("community_failure").is_none());
}

#[tokio::test]
async fn community_download_unverified_web_page_is_omitted_without_inventing_a_link() {
    let (mut project, mut version) = payload(Provider::Cf);
    project["slug"] = Value::Null;
    project["links"] = json!({"websiteUrl":"https://evil.invalid/"});
    version["downloadUrl"] = Value::Null;
    let (_tx, rx) = watch::channel(false);
    let resolver = Resolver::with_catalog(catalog(Provider::Cf, project, version), &[], "1.20.1", Some(ModLoaderType::Fabric), rx);
    let details = resolver.resolve_with_failure("curseforge", "1042", "2042", true).await.err().unwrap().community_failure.unwrap();
    assert_eq!(details.code, CommunityFailureCode::DownloadUnavailable);
    let manual = details.manual_download.unwrap();
    assert!(manual.project_url.is_none() && manual.file_url.is_none());
}
