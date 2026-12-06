//! Scratch-only route tests. Fake Java is a temporary shell fixture, never a game.
//! Compile on the host; execute in the project's isolated test container.
use super::*;
use crate::{
    application::{ApplicationConfig, ApplicationStore, OperationQuery, OperationStatus, ProcessInspector, SqliteStore, StoredInstance},
    auth::{Actor, AuthError, Authenticator},
    installer::types::LaunchSpec,
    instance::{InstanceMetadata, InstanceState},
};
use axum::{body::Body, http::{Request, StatusCode}, Router};
use std::{path::PathBuf, sync::Arc};
use tower::ServiceExt;

struct Allow;
#[async_trait::async_trait]
impl Authenticator for Allow {
    async fn authenticate(&self, _: &str) -> Result<Actor, AuthError> {
        Ok(Actor { sub: "short-test".into(), username: "short-test".into() })
    }
}
struct Inspector;
impl ProcessInspector for Inspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> { Ok(()) }
    fn identity(&self, _: u32) -> Option<String> { None }
}
struct Fixture {
    _temp: tempfile::TempDir,
    app: Arc<Application>,
    store: Arc<SqliteStore>,
    dir: PathBuf,
    java: PathBuf,
    routes: Router,
}
async fn fixture() -> Fixture {
    fixture_with_options(false, InstanceState::Stopped, false).await
}
async fn fixture_with_bridge_target(bridge_target: bool) -> Fixture {
    fixture_with_options(bridge_target, InstanceState::Stopped, false).await
}
async fn fixture_with_options(bridge_target: bool, state: InstanceState, recovery_required: bool) -> Fixture {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let instances = root.join("instances");
    let java_root = root.join("java");
    let dir = instances.join("test");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = java_root.join("java");
    std::fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.9\"' >&2\nexit 0\n").unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    std::fs::write(dir.join("server.properties"), "max-players=20\n").unwrap();
    let jvm_args = if bridge_target {
        let args = "libraries/net/neoforged/neoforge/20.4.237/unix_args.txt";
        std::fs::create_dir_all(dir.join(args).parent().unwrap()).unwrap();
        std::fs::write(dir.join(args), "-cp fixture\n").unwrap();
        vec![format!("@{args}")]
    } else {
        vec!["-Xms512M".into(), "-Xmx1024M".into(), "-jar".into(), "server.jar".into(), "nogui".into()]
    };
    let config = ApplicationConfig { database_path: root.join("state/db.sqlite"), instances_root: instances, java_roots: vec![java_root] };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store.insert_instance(StoredInstance {
        metadata: InstanceMetadata {
            id: "test".into(), name: "Test".into(), mc_version: "1.20.4".into(),
            loader: bridge_target.then_some(crate::modpack::ModLoaderType::NeoForge),
            loader_version: bridge_target.then(|| "20.4.237".into()),
            instance_dir: dir.clone(), launch_spec: LaunchSpec {
                working_dir: dir.clone(), java_path: java.clone(),
                jvm_args,
                env: Default::default(),
            },
            jvm_options: None, state, pid: None, modpack_info: None,
            created_at: "1".into(), updated_at: "1".into(),
        },
        last_error: None, recovery_required,
    }).await.unwrap();
    let app = Application::initialize_with_inspector(config, store.clone(), Arc::new(Inspector)).await.unwrap();
    let auth: Arc<dyn Authenticator> = Arc::new(Allow);
    let origin = "http://localhost:3000".to_string();
    let routes = crate::api::router(app.clone(), auth.clone(), origin.clone())
        .merge(crate::api_properties::router(app.clone(), auth.clone(), origin.clone()))
        .merge(crate::api_instance_files::router(app.clone(), auth.clone(), origin.clone()))
        .merge(crate::api_bridge::router(app.clone(), auth, origin));
    Fixture { _temp: temp, app, store, dir, java, routes }
}
fn request(method: &str, url: &str, content_type: &str, body: Body) -> Request<Body> {
    Request::builder().method(method).uri(url)
        .header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1").header("Content-Type", content_type).body(body).unwrap()
}
async fn call(f: &Fixture, method: &str, url: &str, body: Value) -> (StatusCode, Value) {
    let response = f.routes.clone().oneshot(request(method, url, "application/json", Body::from(body.to_string()))).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}
async fn ok(f: &Fixture, method: &str, url: &str, body: Value) -> Value {
    let (status, body) = call(f, method, url, body).await;
    assert_eq!(status, StatusCode::OK, "{method} {url}: {body}");
    body
}
async fn operations(f: &Fixture) -> Vec<Operation> {
    f.store.list_operations(OperationQuery { instance_id: Some("test".into()), ..Default::default() }).await.unwrap().items
}
fn trigger(f: &Fixture, sql: &str) {
    rusqlite::Connection::open(&f.app.config().database_path).unwrap().execute_batch(sql).unwrap();
}

#[tokio::test]
async fn properties_history_has_safe_field_summaries_and_structured_rejections() {
    let f = fixture().await;
    ok(&f, "GET", "/api/instances/test/properties", Value::Null).await;
    assert!(operations(&f).await.is_empty());
    ok(&f, "PUT", "/api/instances/test/properties", json!({"updates":{"motd":"private-form-marker","max-players":"25"}})).await;
    ok(&f, "PUT", "/api/instances/test/properties/raw", json!({"content":"max-players=30\nmotd=private-raw-marker\n"})).await;
    let (status, _) = call(&f, "PUT", "/api/instances/test/properties", json!({"updates":{"private-invalid-key":"private-invalid-value"}})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|op| op.status == OperationStatus::Finished && op.logs.is_empty()));
    let saved = rows.iter().find(|op| op.kind == "properties_update" && op.result.as_ref().unwrap().code == "succeeded").unwrap();
    assert_eq!(saved.result.as_ref().unwrap().payload["summary"]["fields"], json!(["max-players", "motd"]));
    assert_eq!(saved.result.as_ref().unwrap().payload["summary"]["field_count"], 2);
    assert_eq!(rows[0].result.as_ref().unwrap().issues[0].code, "invalid_request");
    let serialized = serde_json::to_string(&rows).unwrap();
    for marker in ["private-form-marker", "private-raw-marker", "private-invalid-key", "private-invalid-value"] {
        assert!(!serialized.contains(marker));
    }
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn short_running_persistence_failure_prevents_properties_side_effects() {
    let f = fixture().await;
    trigger(&f, "CREATE TRIGGER deny_short_running BEFORE INSERT ON operations WHEN NEW.status='running' BEGIN SELECT RAISE(ABORT,'injected'); END;");
    let (status, _) = call(&f, "PUT", "/api/instances/test/properties", json!({"updates":{"max-players":"35"}})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(std::fs::read_to_string(f.dir.join("server.properties")).unwrap(), "max-players=20\n");
    assert!(operations(&f).await.is_empty());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn short_terminal_persistence_failure_preserves_committed_http_success() {
    let f = fixture().await;
    trigger(&f, "CREATE TRIGGER deny_short_terminal BEFORE INSERT ON operations WHEN NEW.status='finished' BEGIN SELECT RAISE(ABORT,'injected'); END;");
    ok(&f, "PUT", "/api/instances/test/properties", json!({"updates":{"max-players":"35"}})).await;
    assert_eq!(std::fs::read_to_string(f.dir.join("server.properties")).unwrap(), "max-players=35\n");
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, OperationStatus::Running);
    assert!(rows[0].result.is_none());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_mutations_are_single_operations_and_record_deletion_preserves_files_and_backups() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("data")).unwrap();
    let listing = ok(&f, "GET", "/api/instances/test/files?path=data", Value::Null).await;
    ok(&f, "POST", "/api/instances/test/files/create", json!({"path":"data/a.txt","kind":"file","expected_revision":listing["revision"]})).await;
    let text = ok(&f, "GET", "/api/instances/test/files/text?path=data/a.txt", Value::Null).await;
    let edited = ok(&f, "PUT", "/api/instances/test/files/text", json!({"path":"data/a.txt","content":"private-file-marker","expected_revision":text["revision"]})).await;
    let listing = ok(&f, "GET", "/api/instances/test/files?path=data", Value::Null).await;
    // Text edit revisions include content bytes; move/delete deliberately use
    // metadata-only revisions from directory entries. Do not interchange them.
    let source_revision = listing["entries"].as_array().unwrap().iter()
        .find(|entry| entry["name"] == "a.txt").unwrap()["revision"].clone();
    assert_ne!(source_revision, edited["revision"]);
    let moved = ok(&f, "POST", "/api/instances/test/files/move", json!({"path":"data/a.txt","destination":"data/b.txt","confirmed":true,"expected_revision":source_revision,"destination_revision":listing["revision"]})).await;
    ok(&f, "POST", "/api/instances/test/files/delete", json!({"path":"data/b.txt","confirmed":true,"expected_revision":moved["revision"]})).await;
    let listing = ok(&f, "GET", "/api/instances/test/files?path=data", Value::Null).await;
    let url = format!("/api/instances/test/files/upload?path=data/upload.txt&expected_revision={}", listing["revision"].as_str().unwrap());
    let upload = "--bound\r\nContent-Disposition: form-data; name=\"file\"; filename=\"upload.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nprivate-upload-marker\r\n--bound--\r\n";
    let response = f.routes.clone().oneshot(request("POST", &url, "multipart/form-data; boundary=bound", Body::from(upload))).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 5);
    for kind in ["file_create", "file_edit", "file_move", "file_delete", "file_upload"] {
        let op = rows.iter().find(|op| op.kind == kind).unwrap();
        assert_eq!(op.status, OperationStatus::Finished);
        assert_eq!(op.result.as_ref().unwrap().code, "succeeded");
        assert_eq!(op.result.as_ref().unwrap().payload["summary"]["item_count"], 1);
        assert!(op.logs.is_empty());
    }
    let serialized = serde_json::to_string(&rows).unwrap();
    assert!(!serialized.contains("private-file-marker"));
    assert!(!serialized.contains("private-upload-marker"));
    let edit = rows.iter().find(|op| op.kind == "file_edit").unwrap();
    f.app.delete_operation("test", &edit.id).await.unwrap();
    assert!(f.dir.join(".mcs/file-editor").is_dir());
    assert_eq!(std::fs::read_to_string(f.dir.join("data/upload.txt")).unwrap(), "private-upload-marker");
    assert_eq!(operations(&f).await.len(), 4);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn file_202_history_is_committed_unknown_with_safe_summary() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("data")).unwrap();
    std::fs::write(f.dir.join("data/a.txt"), "before").unwrap();
    let text = ok(&f, "GET", "/api/instances/test/files/text?path=data/a.txt", Value::Null).await;
    crate::instance_files::Root::new(std::fs::File::open(&f.dir).unwrap()).unwrap().fail_next_finalize();
    let (status, body) = call(&f, "PUT", "/api/instances/test/files/text", json!({"path":"data/a.txt","content":"after","expected_revision":text["revision"]})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["committed"], true);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    let result = rows[0].result.as_ref().unwrap();
    assert_eq!(result.code, "committed_unknown");
    assert_eq!(result.payload["committed"], true);
    assert_eq!(result.payload["summary"]["path"], "data/a.txt");
    assert_eq!(std::fs::read_to_string(f.dir.join("data/a.txt")).unwrap(), "after");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bridge_preferred_explicit_and_uninstall_each_record_real_outcome() {
    // A supported, fully resolved target with an empty artifact store reaches
    // the incompatible-artifact branch. Vanilla has no bridge target at all.
    let f = fixture_with_bridge_target(true).await;
    let status = ok(&f, "GET", "/api/instances/test/bridge", Value::Null).await;
    assert_eq!(status["compatible"], false);
    assert_eq!(status["reason"], "无匹配的桥构建");
    let (preferred, _) = call(&f, "POST", "/api/instances/test/bridge", json!({})).await;
    assert_eq!(preferred, StatusCode::UNPROCESSABLE_ENTITY);
    let (selected, _) = call(&f, "POST", "/api/instances/test/bridge", json!({"artifact_id":"../private-artifact-marker"})).await;
    assert_eq!(selected, StatusCode::UNPROCESSABLE_ENTITY);
    let removed = ok(&f, "DELETE", "/api/instances/test/bridge", Value::Null).await;
    assert_eq!(removed["removed"], false);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().filter(|op| op.kind == "bridge_install" && op.result.as_ref().unwrap().code == "failed").count(), 2);
    let uninstall = rows.iter().find(|op| op.kind == "bridge_uninstall").unwrap();
    assert_eq!(uninstall.result.as_ref().unwrap().payload["removed"], false);
    assert!(!serde_json::to_string(&rows).unwrap().contains("private-artifact-marker"));
    f.app.shutdown().await.unwrap();
}

fn seed_bridge(f: &Fixture) -> (PathBuf, PathBuf, Vec<u8>) {
    use crate::bridge::artifact::{BridgeArtifactConfig, BridgeArtifactManager, BridgeArtifactManifest, BRIDGE_MOD_ID};
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
    write!(zip, "modLoader=\"javafml\"\n[[mods]]\nmodId=\"{BRIDGE_MOD_ID}\"\nversion=\"0.1.0\"\n").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let manifest = BridgeArtifactManifest {
        schema: 1, artifact_id: "short-test-bridge".into(), bridge_version: "0.1.0".into(), protocol: 1,
        loader: "neoforge".into(), mc_versions: vec!["1.20.4".into()], loader_versions: vec!["20.4.237".into()],
        java_major: 17, sha256: digest.clone(), size: bytes.len() as u64, file: "short-test-bridge.jar".into(),
    };
    let root = f._temp.path();
    let manifest_path = root.join("short-test-bridge.manifest.json");
    let jar_path = root.join(&manifest.file);
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    std::fs::write(&jar_path, &bytes).unwrap();
    let store = root.join("bridge-artifacts");
    BridgeArtifactManager::new(BridgeArtifactConfig::new(&store)).unwrap().import(&manifest_path, &jar_path).unwrap();
    (store.join("manifests/short-test-bridge.json"), store.join("objects").join(format!("{digest}.jar")), bytes)
}

#[tokio::test]
async fn bridge_success_detail_and_cleanup_use_exact_ids_and_preserve_artifacts() {
    let f = fixture_with_bridge_target(true).await;
    let (manifest, object, bytes) = seed_bridge(&f);
    let manifest_before = std::fs::read(&manifest).unwrap();
    let foreign_id = crate::operation_id("bridge");
    f.app.begin_scan_log("test", &foreign_id, "unrelated bridge audit\n").await.unwrap();
    f.app.record_mod_event("test", "bridge_install", "unrelated", Some(foreign_id.clone()), json!({})).await.unwrap();
    let foreign = f.dir.join(".mcs/operations/bridge").join(format!("{foreign_id}.log"));
    let foreign_before = std::fs::read(&foreign).unwrap();
    let mut ids = Vec::new();
    let mut logs = Vec::new();
    for body in [json!({}), json!({"artifact_id":"short-test-bridge"})] {
        let receipt = ok(&f, "POST", "/api/instances/test/bridge", body).await;
        assert_eq!(receipt["artifact_id"], "short-test-bridge");
        let rows = operations(&f).await;
        assert_eq!(rows.len(), ids.len() + 1);
        let operation = rows.iter().find(|op| !ids.contains(&op.id)).unwrap();
        assert_eq!(operation.result.as_ref().unwrap().code, "succeeded");
        assert!(operation.result.as_ref().unwrap().issues.is_empty());
        let detail = ok(&f, "GET", &format!("/api/instances/test/operations/{}", operation.id), Value::Null).await;
        assert_eq!(detail["operation"]["logs"].as_array().unwrap().len(), 1);
        assert_eq!(detail["operation"]["logs"][0]["owned"], true);
        assert_eq!(detail["events"].as_array().unwrap().len(), 1);
        assert_eq!(detail["events"][0]["details"]["unified_operation_id"], operation.id);
        assert_eq!(detail["events"][0]["details"]["artifact_id"], "short-test-bridge");
        assert_eq!(detail["events"][0]["log_id"], operation.logs[0].id);
        let log = f.dir.join(".mcs/operations/bridge").join(format!("{}.log", operation.logs[0].id));
        assert!(std::fs::read_to_string(&log).unwrap().contains("操作完成"));
        ids.push(operation.id.clone());
        logs.push(log);
    }
    assert_ne!(logs[0], logs[1]);
    let installed = f.dir.join("mods/mcs-bridge-companion.jar");
    let receipt = f.dir.join(".mcs/bridge-install.json");
    let receipt_before = std::fs::read(&receipt).unwrap();
    let (status, _) = call(&f, "DELETE", &format!("/api/instances/test/operations/{}", ids[0]), Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!logs[0].exists());
    assert!(logs[1].exists());
    assert_eq!(std::fs::read(&foreign).unwrap(), foreign_before);
    assert_eq!(std::fs::read(&installed).unwrap(), bytes);
    assert_eq!(std::fs::read(&receipt).unwrap(), receipt_before);
    assert_eq!(std::fs::read(&object).unwrap(), bytes);
    assert_eq!(std::fs::read(&manifest).unwrap(), manifest_before);
    assert!(!f.app.events("test", 100).await.unwrap().iter().any(|event| event.details["unified_operation_id"] == ids[0]));

    let removed = ok(&f, "DELETE", "/api/instances/test/bridge", Value::Null).await;
    assert_eq!(removed["removed"], true);
    assert!(!installed.exists());
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 2);
    let uninstall = rows.iter().find(|op| op.kind == "bridge_uninstall").unwrap();
    let detail = ok(&f, "GET", &format!("/api/instances/test/operations/{}", uninstall.id), Value::Null).await;
    assert_eq!(detail["events"].as_array().unwrap().len(), 1);
    assert_eq!(detail["events"][0]["details"]["unified_operation_id"], uninstall.id);
    assert_eq!(detail["events"][0]["details"]["artifact_id"], "short-test-bridge");
    assert_eq!(uninstall.logs.len(), 1);
    assert!(uninstall.logs[0].owned);
    let log = f.dir.join(".mcs/operations/bridge").join(format!("{}.log", uninstall.logs[0].id));
    assert!(log.is_file());
    let (status, _) = call(&f, "DELETE", &format!("/api/instances/test/operations/{}", uninstall.id), Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!log.exists());
    assert!(logs[1].exists());
    assert_eq!(std::fs::read(&foreign).unwrap(), foreign_before);
    assert_eq!(std::fs::read(&object).unwrap(), bytes);
    assert_eq!(std::fs::read(&manifest).unwrap(), manifest_before);
    assert!(!installed.exists(), "history deletion must not restore an uninstalled bridge");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bridge_log_create_failure_keeps_committed_success_and_exact_event_without_ownership() {
    let f = fixture_with_bridge_target(true).await;
    let (manifest, object, bytes) = seed_bridge(&f);
    std::fs::create_dir_all(f.dir.join(".mcs/operations")).unwrap();
    let blocker = f.dir.join(".mcs/operations/bridge");
    std::fs::write(&blocker, "do not remove unrelated file").unwrap();
    let receipt = ok(&f, "POST", "/api/instances/test/bridge", json!({})).await;
    assert_eq!(receipt["artifact_id"], "short-test-bridge");
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    let operation = &rows[0];
    assert_eq!(operation.result.as_ref().unwrap().code, "succeeded");
    assert!(operation.result.as_ref().unwrap().issues.iter().any(|issue| issue.code == "bridge_log_create_failed"));
    assert!(operation.logs.is_empty());
    let detail = f.app.operation("test", &operation.id).await.unwrap();
    assert_eq!(detail.events.len(), 1);
    assert_eq!(detail.events[0].details["unified_operation_id"], operation.id);
    assert!(detail.events[0].log_id.is_none());
    f.app.delete_operation("test", &operation.id).await.unwrap();
    assert_eq!(std::fs::read_to_string(&blocker).unwrap(), "do not remove unrelated file");
    assert_eq!(std::fs::read(f.dir.join("mods/mcs-bridge-companion.jar")).unwrap(), bytes);
    assert_eq!(std::fs::read(&object).unwrap(), bytes);
    assert!(manifest.is_file());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn jvm_edit_import_and_stale_revision_have_safe_terminal_records() {
    let f = fixture().await;
    let view = ok(&f, "GET", "/api/instances/test/launch-parameters", Value::Null).await;
    let saved = ok(&f, "PUT", "/api/instances/test/launch-parameters", json!({"revision":view["revision"],"xms":"512M","xmx":"1024M","flags":["-XX:+UseG1GC"]})).await;
    std::fs::write(f.dir.join("user_jvm_args.txt"), "-XX:+UseG1GC\n").unwrap();
    ok(&f, "POST", "/api/instances/test/launch-parameters/import", json!({"revision":saved["revision"]})).await;
    let (status, _) = call(&f, "PUT", "/api/instances/test/launch-parameters", json!({"revision":"stale","xms":"512M","xmx":"1024M","flags":["-Dprivate=private-jvm-marker"]})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().filter(|op| op.result.as_ref().unwrap().code == "succeeded").count(), 2);
    assert!(rows.iter().all(|op| op.status == OperationStatus::Finished));
    assert_eq!(rows[0].result.as_ref().unwrap().issues[0].code, "state_or_revision_conflict");
    assert!(!serde_json::to_string(&rows).unwrap().contains("private-jvm-marker"));
    assert!(!serde_json::to_string(&rows).unwrap().contains("UseG1GC"));
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn registration_records_only_committed_instance_and_instance_delete_adds_nothing() {
    let f = fixture().await;
    let dir = f.app.config().instances_root.join("registered");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    let input = json!({"id":"registered","name":"Registered","mc_version":"1.20.4","instance_dir":dir,"java_path":f.java,"entrypoint":{"kind":"jar","path":"server.jar"}});
    let (status, _) = call(&f, "POST", "/api/instances", input.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let rows = f.store.list_operations(OperationQuery::default()).await.unwrap().items;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "instance_register");
    assert_eq!(rows[0].instance_id, "registered");
    assert_eq!(rows[0].result.as_ref().unwrap().payload["registered"], true);
    let (status, _) = call(&f, "POST", "/api/instances", input).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(f.store.list_operations(OperationQuery::default()).await.unwrap().items.len(), 1);
    let rejected = json!({"id":"rejected-new","name":"Rejected","mc_version":"1.20.4","instance_dir":dir.join("missing"),"java_path":f.java,"entrypoint":{"kind":"jar","path":"server.jar"}});
    let (status, _) = call(&f, "POST", "/api/instances", rejected).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(matches!(f.app.get("rejected-new").await, Err(AppError::NotFound)));
    assert_eq!(f.store.list_operations(OperationQuery::default()).await.unwrap().items.len(), 1);
    let (status, _) = call(&f, "DELETE", "/api/instances/registered", Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(f.store.list_operations(OperationQuery::default()).await.unwrap().items.is_empty());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn instance_recover_http_route_succeeds_without_self_conflict_and_respects_active_lease() {
    let f = fixture_with_options(false, InstanceState::Crashed, true).await;

    let held = f.app.mutation_lease("test").unwrap();
    let (status, body) = call(&f, "POST", "/api/instances/test/recover", json!({"confirm_stopped": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "state_conflict");
    assert!(operations(&f).await.is_empty());
    drop(held);

    let (status, body) = call(&f, "POST", "/api/instances/test/recover", json!({"confirm_stopped": true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata"]["state"], "stopped");
    assert_eq!(body["recovery_required"], false);
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "instance_recover");
    assert_eq!(rows[0].status, OperationStatus::Finished);
    assert_eq!(rows[0].result.as_ref().unwrap().code, "succeeded");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn backup_delete_http_route_succeeds_without_self_conflict_and_respects_active_lease() {
    let f = fixture().await;
    let backup_dir = f.dir.join(".mcs/backup");
    std::fs::create_dir_all(&backup_dir).unwrap();
    let backup = backup_dir.join("world-20261206.zip");
    std::fs::write(&backup, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();

    let held = f.app.mutation_lease("test").unwrap();
    let (status, body) = call(&f, "DELETE", "/api/instances/test/backups/world-20261206.zip", Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "state_conflict");
    assert!(backup.exists());
    assert!(operations(&f).await.is_empty());
    drop(held);

    let (status, body) = call(&f, "DELETE", "/api/instances/test/backups/world-20261206.zip", Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(!backup.exists());
    let rows = operations(&f).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "backup_delete");
    assert_eq!(rows[0].status, OperationStatus::Finished);
    assert_eq!(rows[0].result.as_ref().unwrap().code, "succeeded");
    f.app.shutdown().await.unwrap();
}
