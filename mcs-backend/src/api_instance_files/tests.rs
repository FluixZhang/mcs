use super::*;
use crate::{
    application::{
        ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore, StoredInstance,
    },
    auth::AuthError,
    installer::types::LaunchSpec,
    instance::InstanceMetadata,
};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
struct Allow;
#[async_trait::async_trait]
impl Authenticator for Allow {
    async fn authenticate(&self, s: &str) -> Result<Actor, AuthError> {
        if s == "test" {
            Ok(Actor {
                sub: "test-admin".into(),
                username: "test".into(),
            })
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}
struct Inspector;
impl ProcessInspector for Inspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}
struct Fixture {
    _temp: tempfile::TempDir,
    app: Arc<Application>,
    store: Arc<SqliteStore>,
    dir: std::path::PathBuf,
    routes: Router,
}
async fn fixture() -> Fixture {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let instances = root.join("instances");
    let java = root.join("java");
    std::fs::create_dir_all(&instances).unwrap();
    std::fs::create_dir_all(&java).unwrap();
    let dir = instances.join("test");
    std::fs::create_dir(&dir).unwrap();
    let java_path = java.join("java");
    std::fs::write(&java_path, b"fake").unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances,
        java_roots: vec![java],
    };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: InstanceMetadata {
                id: "test".into(),
                name: "test".into(),
                mc_version: "1.20.1".into(),
                loader: None,
                loader_version: None,
                instance_dir: dir.clone(),
                launch_spec: LaunchSpec {
                    working_dir: dir.clone(),
                    java_path,
                    jvm_args: vec!["-jar".into(), "server.jar".into()],
                    env: Default::default(),
                },
                jvm_options: None,
                state: InstanceState::Stopped,
                pid: None,
                modpack_info: None,
                created_at: "1".into(),
                updated_at: "1".into(),
            },
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(config, store.clone(), Arc::new(Inspector))
        .await
        .unwrap();
    let routes = router(app.clone(), Arc::new(Allow), "http://localhost:3000".into());
    Fixture {
        _temp: t,
        app,
        store,
        dir,
        routes,
    }
}
async fn request(
    f: &Fixture,
    method: &str,
    endpoint: &str,
    payload: Option<Value>,
) -> (StatusCode, Value) {
    scoped_request(f, method, &format!("/files{endpoint}"), payload).await
}
async fn scoped_request(f: &Fixture, method: &str, endpoint: &str, payload: Option<Value>) -> (StatusCode, Value) {
    let mut b = axum::http::Request::builder()
        .method(method)
        .uri(format!("/api/instances/test{endpoint}"))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1");
    let body = if let Some(p) = payload {
        b = b.header("Content-Type", "application/json");
        Body::from(p.to_string())
    } else {
        Body::empty()
    };
    let r = f
        .routes
        .clone()
        .oneshot(b.body(body).unwrap())
        .await
        .unwrap();
    let status = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw":String::from_utf8_lossy(&bytes)}));
    (status, value)
}
async fn ok(f: &Fixture, m: &str, p: &str, v: Option<Value>) -> Value {
    let (s, v) = request(f, m, p, v).await;
    assert_eq!(s, StatusCode::OK, "{p}: {v}");
    v
}
async fn directory(f: &Fixture, p: &str) -> Value {
    ok(f, "GET", &format!("?path={p}"), None).await
}
// Exercise the wire format used by the explorer, including a stale nested conflict.
#[tokio::test]
async fn explorer_reviewed_directory_move() {
    let f = fixture().await;
    for path in ["config/bundle", "save/bundle"] {
        std::fs::create_dir_all(f.dir.join(path)).unwrap();
    }
    for (path, text) in [("config/bundle/a", "incoming"), ("config/bundle/b", "keep source"),
                         ("save/bundle/a", "existing"), ("save/bundle/b", "keep target")] {
        std::fs::write(f.dir.join(path), text).unwrap();
    }
    let parent = directory(&f, "config").await;
    let request_body = json!({"mode":"move", "destination":"save", "items":[{
        "path":"config/bundle", "expected_revision":parent["entries"][0]["revision"]
    }]});
    let prepare = || ok(&f, "POST", "/transfer/preflight", Some(request_body.clone()));
    let plan = prepare().await;
    let conflicts: Vec<_> = plan["items"].as_array().unwrap().iter().filter(|i| i["status"] == "conflict").collect();
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts.iter().all(|i| i["source"]["size"].is_number() && i["target"]["mtime"].is_number()));
    let mut body = request_body.clone();
    body["token"] = plan["token"].clone();
    body["confirmed"] = json!(true);
    body["decisions"] = json!([{"destination":"save/bundle/a","resolution":"overwrite"},
                                {"destination":"save/bundle/b","resolution":"skip"}]);
    std::fs::write(f.dir.join("save/bundle/b"), "external change").unwrap();
    assert_eq!(request(&f, "POST", "/transfer", Some(body.clone())).await.0, StatusCode::CONFLICT);
    assert_eq!(std::fs::read_to_string(f.dir.join("save/bundle/a")).unwrap(), "existing");
    body["token"] = prepare().await["token"].clone();
    let result = ok(&f, "POST", "/transfer", Some(body)).await;
    assert_eq!(result["failed"], 0);
    assert!(!f.dir.join("config/bundle/a").exists());
    for (path, text) in [("save/bundle/a", "incoming"), ("save/bundle/b", "external change"), ("config/bundle/b", "keep source")] {
        assert_eq!(std::fs::read_to_string(f.dir.join(path)).unwrap(), text);
    }
}
#[tokio::test]
async fn real_router_complete_file_flow() {
    let f = fixture().await;
    let root = directory(&f, "").await;
    assert_eq!(root["capabilities"]["create"], true);
    ok(
        &f,
        "POST",
        "/create",
        Some(json!({"path":"data","kind":"directory","expected_revision":root["revision"]})),
    )
    .await;
    let d = directory(&f, "data").await;
    ok(
        &f,
        "POST",
        "/create",
        Some(json!({"path":"data/a.txt","kind":"file","expected_revision":d["revision"]})),
    )
    .await;
    let text = ok(&f, "GET", "/text?path=data/a.txt", None).await;
    assert_eq!(text["content"], "");
    let saved = ok(
        &f,
        "PUT",
        "/text",
        Some(
            json!({"path":"data/a.txt","expected_revision":text["revision"],"content":"hello\r\n"}),
        ),
    )
    .await;
    assert_ne!(saved["revision"], text["revision"]);
    let (s, _) = request(
        &f,
        "PUT",
        "/text",
        Some(json!({"path":"data/a.txt","expected_revision":text["revision"],"content":"lost"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        std::fs::read(f.dir.join("data/a.txt")).unwrap(),
        b"hello\r\n"
    );
    let d = directory(&f, "data").await;
    let bytes = b"<html>\0binary\xff</html>";
    let mut body=b"--bound\r\nContent-Disposition: form-data; name=\"file\"; filename=\"bad.html\"\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n--bound--\r\n");
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/instances/test/files/upload?path=data/upload.html&expected_revision={}",
            d["revision"].as_str().unwrap()
        ))
        .header("Cookie", "mcs_session=test")
        .header("Origin", "http://localhost:3000")
        .header("X-MCS-Request", "1")
        .header("Content-Type", "multipart/form-data; boundary=bound")
        .body(Body::from(body))
        .unwrap();
    let r = f.routes.clone().oneshot(req).await.unwrap();
    let status = r.status();
    let body = axum::body::to_bytes(r.into_body(), 65536).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let req = axum::http::Request::builder()
        .uri("/api/instances/test/files/download?path=data/upload.html")
        .header("Cookie", "mcs_session=test")
        .body(Body::empty())
        .unwrap();
    let r = f.routes.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(
        r.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert!(r.headers()[header::CONTENT_DISPOSITION]
        .to_str()
        .unwrap()
        .starts_with("attachment;"));
    let downloaded = axum::body::to_bytes(r.into_body(), 1024).await.unwrap();
    assert_eq!(Sha256::digest(&downloaded), Sha256::digest(bytes));
    let d = directory(&f, "data").await;
    let rev = d["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "upload.html")
        .unwrap()["revision"]
        .clone();
    let moved=ok(&f,"POST","/move",Some(json!({"path":"data/upload.html","destination":"data/renamed.bin","expected_revision":rev,"destination_revision":d["revision"],"confirmed":true}))).await;
    ok(&f,"POST","/delete",Some(json!({"path":"data/renamed.bin","expected_revision":moved["revision"],"confirmed":true}))).await;
    assert!(!f.dir.join("data/renamed.bin").exists());
    let search = ok(
        &f,
        "POST",
        "/search",
        Some(json!({"path":"data","query":"hello","mode":"content"})),
    )
    .await;
    assert_eq!(search["hits"][0]["path"], "data/a.txt");
    for path in [
        "../etc/passwd",
        "/etc/passwd",
        "data/.env",
        ".mcs/file-editor",
        "data/server.properties",
    ] {
        let (s, _) = request(&f, "GET", &format!("/text?path={path}"), None).await;
        assert!(s.is_client_error(), "{path}")
    }
    let mut i = f.store.get_instance("test").await.unwrap();
    i.metadata.state = InstanceState::Running;
    f.store.save_instance(i).await.unwrap();
    let (s, _) = request(
        &f,
        "POST",
        "/delete",
        Some(json!({"path":"data/a.txt","expected_revision":"stale","confirmed":true})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        ok(&f, "GET", "/text?path=data/a.txt", None).await["editable"],
        false
    );
    f.app.shutdown().await.unwrap();
}
#[tokio::test]
async fn auth_csrf_limits_and_root_replacement() {
    let f = fixture().await;
    let r = f
        .routes
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/instances/test/files")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let r = f
        .routes
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/instances/test/files/create")
                .header("Cookie", "mcs_session=test")
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    std::fs::create_dir(f.dir.join("data")).unwrap();
    let revision = directory(&f, "data").await["revision"].clone();
    std::fs::rename(&f.dir, f.dir.with_extension("old")).unwrap();
    std::fs::create_dir(&f.dir).unwrap();
    std::fs::create_dir(f.dir.join("data")).unwrap();
    let (s, _) = request(
        &f,
        "POST",
        "/create",
        Some(json!({"path":"data/a","kind":"file","expected_revision":revision})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    std::fs::write(
        f.dir.join("data/big"),
        vec![b'x'; fs::TEXT_LIMIT as usize + 1],
    )
    .unwrap();
    assert_eq!(
        request(&f, "GET", "/text?path=data/big", None).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let root = Root::new(File::open(&f.dir).unwrap())
        .unwrap()
        .scoped("test", "1");
    let mut large = root.staging().unwrap();
    large.set_len(fs::UPLOAD_LIMIT + 1).unwrap();
    let rev = directory(&f, "data").await["revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        root.create("data/upload", &rev, false, Some(&mut large))
            .unwrap_err()
            .0,
        413
    );
    assert!(!f.dir.join("data/upload").exists());
    let mut i = f.store.get_instance("test").await.unwrap();
    i.recovery_required = true;
    f.store.save_instance(i).await.unwrap();
    let (s, _) = request(
        &f,
        "POST",
        "/create",
        Some(json!({"path":"data/a","kind":"file","expected_revision":rev})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn committed_warning_is_not_failure_and_global_backup_quota_fails_before_edit() {
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("data")).unwrap();
    std::fs::write(f.dir.join("data/a.txt"), "before").unwrap();
    let before = ok(&f, "GET", "/text?path=data/a.txt", None).await;
    let root = Root::new(File::open(&f.dir).unwrap()).unwrap();
    root.fail_next_finalize();
    let (status, result) = request(&f, "PUT", "/text", Some(json!({
        "path": "data/a.txt", "expected_revision": before["revision"], "content": "after",
    }))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(result["committed"], true);
    assert_eq!(result["requires_reload"], true);
    assert_eq!(result["durability_warning"], true);
    assert!(result["revision"].is_null());
    assert_eq!(std::fs::read_to_string(f.dir.join("data/a.txt")).unwrap(), "after");
    let events = f.app.events("test", 100).await.unwrap();
    assert!(events.iter().any(|e| e.kind == "file_result" && e.details["result"] == "committed_unknown"));
    let current = ok(&f, "GET", "/text?path=data/a.txt", None).await;
    // Sparse fixture file exercises accounting without allocating 100MiB RAM/disk.
    let quota_file = File::create(f.dir.join(".mcs/file-editor/quota.bak")).unwrap();
    quota_file.set_len(100 * 1024 * 1024).unwrap();
    let (status, _) = request(&f, "PUT", "/text", Some(json!({
        "path": "data/a.txt", "expected_revision": current["revision"], "content": "must not commit",
    }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(std::fs::read_to_string(f.dir.join("data/a.txt")).unwrap(), "after");
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_upload_commit_retains_owned_permit_until_gate_write_and_audit_drain() {
    use std::io::Write;
    let f = fixture().await;
    std::fs::create_dir(f.dir.join("data")).unwrap();
    let revision = directory(&f, "data").await["revision"].as_str().unwrap().to_owned();
    let root = Root::new(File::open(&f.dir).unwrap()).unwrap();
    let mut stage = root.staging().unwrap();
    stage.write_all(b"abc").unwrap();
    let semaphore = Arc::new(Semaphore::new(1));
    let permit = semaphore.clone().acquire_owned().await.unwrap();
    let pin = f.app.pin_mod_write_instance("test").await.unwrap();
    let gate_pin = pin.try_clone().unwrap();
    let gate_app = f.app.clone();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let gate = tokio::spawn(async move {
        gate_app.mod_files_write("test", &gate_pin, |_| async move {
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Ok::<_, Error>(())
        }).await.unwrap();
    });
    entered_rx.await.unwrap();
    let change = Change {
        nbt: None,
        path: "data/drained.bin".into(), expected_revision: revision,
        content: String::new(), kind: String::new(), destination: String::new(),
        destination_revision: String::new(), confirmed: false,
    };
    let outer = tokio::spawn(mutate(
        f.app.clone(), "test".into(), Actor { sub: "test".into(), username: "test".into() },
        change, "upload", Some((stage, permit)), Some(pin),
    ));
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    outer.abort();
    assert!(outer.await.unwrap_err().is_cancelled());
    assert_eq!(semaphore.available_permits(), 0, "detached commit owns upload capacity");
    release_tx.send(()).unwrap();
    gate.await.unwrap();
    let _finished = tokio::time::timeout(Duration::from_secs(5), semaphore.acquire()).await.unwrap().unwrap();
    assert_eq!(std::fs::read(f.dir.join("data/drained.bin")).unwrap(), b"abc");
    let events = f.app.events("test", 100).await.unwrap();
    assert!(events.iter().any(|e| e.kind == "file_result" && e.details["bytes"] == 3 && e.details["result"] == "committed"));
    assert_eq!(std::fs::read_dir(f.dir.join(".mcs/file-staging")).unwrap().count(), 0);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn disconnected_staging_drains_before_releasing_capacity() {
    let f = fixture().await;
    let root = Root::new(File::open(&f.dir).unwrap()).unwrap();
    let semaphore = Arc::new(Semaphore::new(1));
    let permit = semaphore.clone().acquire_owned().await.unwrap();
    let mut stage = UploadStage {
        file: Some(tokio::fs::File::from_std(root.staging().unwrap())),
        permit: Some(permit),
    };
    stage.file.as_mut().unwrap().write_all(&vec![42; 65536]).await.unwrap();
    drop(stage);
    assert_eq!(semaphore.available_permits(), 0);
    let _finished = tokio::time::timeout(Duration::from_secs(5), semaphore.acquire()).await.unwrap().unwrap();
    assert_eq!(std::fs::read_dir(f.dir.join(".mcs/file-staging")).unwrap().count(), 0);
    f.app.shutdown().await.unwrap();
}

// The capacity regression deliberately exhausts the process-wide NBT permits.
static NBT_HTTP_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
#[tokio::test]
async fn nbt_preview_auth_versions_limits_and_open_modes() {
    let _isolate = NBT_HTTP_TEST.lock().await;
    let f = fixture().await;
    std::fs::write(f.dir.join("level.dat"), [10,0,0,3,0,1,b'x',0,0,0,42,0]).unwrap();
    std::fs::write(f.dir.join("wide.txt"), "a".repeat(16*1024+1)).unwrap();
    std::fs::write(f.dir.join("unknown.bin"), b"ordinary text").unwrap();
    let unauth = f.routes.clone().oneshot(axum::http::Request::builder()
        .uri("/api/instances/test/files/nbt?path=level.dat")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauth.headers()[header::CACHE_CONTROL], "no-store");
    let malformed = f.routes.clone().oneshot(axum::http::Request::builder()
        .uri("/api/instances/test/files/nbt?path=level.dat&limit=invalid")
        .header("Cookie", "mcs_session=test").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    assert_eq!(malformed.headers()[header::CACHE_CONTROL], "no-store");
    let entries = directory(&f, "").await;
    let entry = entries["entries"].as_array().unwrap().iter().find(|e|e["name"]=="level.dat").unwrap();
    assert_eq!(entry["default_viewer"], "nbt");
    assert_eq!(entry["viewers"][2]["available"], true);
    let unknown = entries["entries"].as_array().unwrap().iter().find(|e|e["name"]=="unknown.bin").unwrap();
    assert_eq!(unknown["default_viewer"], "info");
    assert_eq!(request(&f,"GET","/nbt?path=level.dat",None).await.0, StatusCode::PRECONDITION_REQUIRED);
    let endpoint = format!("/nbt?path=level.dat&expected_revision={}",entry["revision"].as_str().unwrap());
    let first = ok(&f,"GET",&endpoint,None).await;
    assert_eq!(first["page"]["children"][0]["value"], "42");
    let page = format!("{endpoint}&snapshot={}&node=1",first["snapshot"].as_str().unwrap());
    assert_eq!(ok(&f,"GET",&page,None).await["page"]["node"]["value"], "42");
    std::fs::write(f.dir.join("level.dat"), [10,0,0,0]).unwrap();
    assert_eq!(request(&f,"GET",&page,None).await.0, StatusCode::CONFLICT);
    assert_eq!(request(&f,"GET","/text?path=wide.txt",None).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    let text_revision = unknown["revision"].as_str().unwrap();
    assert_eq!(ok(&f,"GET",&format!("/text?path=unknown.bin&expected_revision={text_revision}"),None).await["content"],"ordinary text");
    std::fs::write(f.dir.join("unknown.bin"), b"changed").unwrap();
    assert_eq!(request(&f,"GET",&format!("/text?path=unknown.bin&expected_revision={text_revision}"),None).await.0,StatusCode::CONFLICT);
    std::os::unix::fs::symlink("level.dat", f.dir.join("link.dat")).unwrap();
    assert_eq!(request(&f,"GET","/nbt?path=link.dat&expected_revision=x",None).await.0,StatusCode::FORBIDDEN);
    let permits = NBT.acquire_many(2).await.unwrap();
    assert_eq!(request(&f,"GET",&endpoint,None).await.0, StatusCode::TOO_MANY_REQUESTS);
    drop(permits);
    f.app.shutdown().await.unwrap();
}

#[path = "search_tests.rs"]
mod search_tests;
#[path = "history_tests.rs"]
mod history_tests;

mod editor;
