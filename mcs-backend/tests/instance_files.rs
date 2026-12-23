//! External HTTP integration: only private temporary instances, no host process scan.
#![cfg(target_os = "linux")]
#[path = "support/world_http.rs"]
mod world_http;
use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    response::Response,
    Router,
};
use mcs_backend::{
    api,
    application::{
        AppError, Application, ApplicationConfig, ApplicationStore, ProcessInspector, SqliteStore,
    },
    auth::{Actor, AuthError, Authenticator},
    instance::InstanceState,
};
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tempfile::TempDir;
use tower::ServiceExt;

const BASE: &str = "/api/instances/files-test/files";
const ORIGIN: &str = "http://files.test";
const ACTOR: &str = "user:files-admin";

/// A real multi-entry archive, passed through the normal authenticated HTTP transport.
fn patch_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(path, content) in entries {
        zip.start_file(path, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

const PATCHES: &str = "/api/instances/files-test/patches";

async fn patch_request(f: &Fixture, method: &str, url: &str, body: Value) -> Value {
    let response = f.send(f.request(method, url, body)).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap();
    assert!(status.is_success(), "{method} {url}: {status} {}", String::from_utf8_lossy(&bytes));
    if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() }
}

async fn submit_patch_zip(f: &Fixture, entries: &[(&str, &[u8])]) -> String {
    let archive = patch_zip(entries);
    let created = patch_request(f, "POST", PATCHES, json!({"filename":"localization.zip","size":archive.len()})).await;
    let id = created["operation_id"].as_str().unwrap();
    let req = Request::builder().method("PUT").uri(format!("{PATCHES}/{id}/upload"))
        .header("cookie", "mcs_session=admin").header("origin", ORIGIN).header("x-mcs-request", "1")
        .header("content-type", "application/zip").body(Body::from(archive)).unwrap();
    let response = f.send(req).await;
    assert!(response.status().is_success(), "upload: {}", response.status());
    id.to_string()
}

async fn wait_patch(f: &Fixture, id: &str, phase: &str) -> Value {
    let url = format!("{PATCHES}/{id}");
    for _ in 0..250 {
        let task = patch_request(f, "GET", &url, Value::Null).await;
        if task["phase"] == phase { return task; }
        assert!(!matches!(task["phase"].as_str(), Some("failed" | "succeeded" | "cancelled")), "unexpected terminal task: {task}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("timeout waiting for {id} to reach {phase}");
}

#[tokio::test]
async fn patch_http_review_apply_and_history() {
    let f = Fixture::new().await;
    fs::create_dir(f.dir.join("config")).unwrap();
    fs::write(f.dir.join("config/settings.toml"), "old").unwrap();
    fs::write(f.dir.join("config/keep.toml"), "keep").unwrap();
    let id = submit_patch_zip(&f, &[("config/settings.toml", b"localized"), ("config/keep.toml", b"replace?"), ("lang/zh.json", b"{}")]).await;
    wait_patch(&f, &id, "awaiting_confirmation").await;
    assert_eq!(fs::read(f.dir.join("config/settings.toml")).unwrap(), b"old");
    assert!(!f.dir.join("lang").exists());
    let history = format!("/api/instances/files-test/operations/{id}");
    let blocked = patch_request(&f, "GET", &history, Value::Null).await;
    assert_eq!(blocked["operation"]["status"], "blocked");
    patch_request(&f, "POST", &format!("{PATCHES}/{id}/confirm"), json!({"decisions":[
        {"path":"config/settings.toml","resolution":"overwrite"}, {"path":"config/keep.toml","resolution":"skip"}
    ]})).await;
    wait_patch(&f, &id, "succeeded").await;
    assert_eq!(fs::read(f.dir.join("lang/zh.json")).unwrap(), b"{}");
    assert_eq!(fs::read(f.dir.join("config/settings.toml")).unwrap(), b"localized");
    assert_eq!(fs::read(f.dir.join("config/keep.toml")).unwrap(), b"keep");
    let finished = patch_request(&f, "GET", &history, Value::Null).await;
    assert_eq!(finished["operation"]["result"]["code"], "succeeded");
    assert!(!finished["events"].as_array().unwrap().is_empty());
    assert!(!finished["operation"]["logs"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn patch_http_refuses_busy_and_rejects_whole_protected_archive() {
    let f = Fixture::new().await;
    f.busy.store(true, Ordering::SeqCst);
    let req = f.request("POST", PATCHES, json!({"filename":"x.zip","size":256}));
    assert_eq!(f.send(req).await.status(), StatusCode::CONFLICT);
    f.busy.store(false, Ordering::SeqCst);
    let original = fs::read(f.dir.join("server.properties")).unwrap();
    let id = submit_patch_zip(&f, &[("config/new.txt", b"must not appear"), ("server.properties", b"forbidden")]).await;
    wait_patch(&f, &id, "failed").await;
    assert!(!f.dir.join("config/new.txt").exists());
    assert_eq!(fs::read(f.dir.join("server.properties")).unwrap(), original);
}

#[tokio::test]
async fn patch_http_mod_resource_triggers_dependency_report() {
    let f = Fixture::new().await;
    let id = submit_patch_zip(&f, &[("mods/resources/zh_cn.json", b"{}")]).await;
    wait_patch(&f, &id, "awaiting_confirmation").await;
    patch_request(&f, "POST", &format!("{PATCHES}/{id}/confirm"), json!({"decisions":[]})).await;
    wait_patch(&f, &id, "succeeded").await;
    assert_eq!(fs::read(f.dir.join("mods/resources/zh_cn.json")).unwrap(), b"{}");
    assert!(f.dir.join(".mcs/operations/diagnose/report.json").is_file(), "a committed mods change must refresh diagnostics");
}

#[tokio::test]
async fn patch_http_upload_reports_bytes_from_another_request() {
    let f = Fixture::new().await;
    let archive = patch_zip(&[("config/lang.json", b"{}")]);
    let created = patch_request(&f, "POST", PATCHES, json!({"filename":"upload.zip","size":archive.len()})).await;
    let id = created["operation_id"].as_str().unwrap();
    let split = archive.len() / 2;
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let body = Body::from_stream(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (Ok::<_, std::io::Error>(chunk), rx))
    }));
    let req = Request::builder().method("PUT").uri(format!("{PATCHES}/{id}/upload"))
        .header("cookie", "mcs_session=admin").header("origin", ORIGIN).header("x-mcs-request", "1")
        .header("content-type", "application/zip").body(body).unwrap();
    let pending = tokio::spawn(f.router.clone().oneshot(req));
    tx.send(archive[..split].to_vec()).await.unwrap();
    let url = format!("{PATCHES}/{id}");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let view = patch_request(&f, "GET", &url, Value::Null).await;
            if view["completed"] == split { assert_eq!(view["phase"], "uploading"); break; }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    }).await.expect("task should report bytes while PUT body is still open");
    tx.send(archive[split..].to_vec()).await.unwrap();
    drop(tx);
    assert!(pending.await.unwrap().unwrap().status().is_success());
    wait_patch(&f, id, "awaiting_confirmation").await;
    patch_request(&f, "POST", &format!("{PATCHES}/{id}/cancel"), json!({})).await;
    wait_patch(&f, id, "cancelled").await;
    assert!(!f.dir.join("config/lang.json").exists());
}

#[tokio::test]
async fn patch_http_rejects_managed_bridge_without_writing_sibling_mod() {
    let f = Fixture::new().await;
    fs::create_dir(f.dir.join("mods")).unwrap();
    let bridge = f.dir.join("mods/mcs-bridge-companion.jar");
    fs::write(&bridge, b"managed").unwrap();
    let id = submit_patch_zip(&f, &[("mods/localized.jar", b"ordinary"), ("mods/mcs-bridge-companion.jar", b"replacement")]).await;
    wait_patch(&f, &id, "failed").await;
    assert_eq!(fs::read(bridge).unwrap(), b"managed");
    assert!(!f.dir.join("mods/localized.jar").exists());
}
// Independent HTTP fixtures still share process-wide file-operation quotas.
// These tests assert authentication/path/revision semantics, not saturation;
// keep unrelated fixtures from consuming upload admission before those checks.
// Production limits and exact status assertions remain unchanged.
static SHARED_FILE_LIMITS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
struct FakeAuth;
#[async_trait]
impl Authenticator for FakeAuth {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
        match session {
            "admin" => Ok(Actor {
                sub: ACTOR.into(),
                username: "files-admin".into(),
            }),
            "reader" => Err(AuthError::Forbidden),
            _ => Err(AuthError::Unauthorized),
        }
    }
}
// Never inspect /proc or accept directories outside this fixture. No server is launched.
struct TestInspector {
    directory: PathBuf,
    busy: Arc<AtomicBool>,
}
impl ProcessInspector for TestInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), AppError> {
        if directory != self.directory {
            return Err(AppError::Unavailable);
        }
        if self.busy.load(Ordering::SeqCst) {
            return Err(AppError::Conflict("fixture process running".into()));
        }
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}
struct Fixture {
    _temp: TempDir,
    dir: PathBuf,
    app: Arc<Application>,
    store: Arc<SqliteStore>,
    router: Router,
    busy: Arc<AtomicBool>,
    _shared_file_limits: tokio::sync::MutexGuard<'static, ()>,
}
impl Fixture {
    async fn new() -> Self {
        let shared_file_limits = SHARED_FILE_LIMITS.lock().await;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/db.sqlite"),
            instances_root: root.join("instances"),
            java_roots: vec![root.join("java")],
        };
        let dir = config.instances_root.join("files-test");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&config.java_roots[0]).unwrap();
        let java = config.java_roots[0].join("java");
        fs::write(&java, "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = -version ]; then echo 'openjdk version \"17.0.12\"' >&2; exit 0; fi; done\nexit 91\n").unwrap();
        fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("server.jar"), b"fixture only").unwrap();
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        fs::write(dir.join("server.properties"), "server-port=25565\n").unwrap();
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let busy = Arc::new(AtomicBool::new(false));
        let app = Application::initialize_with_inspector(
            config,
            store.clone(),
            Arc::new(TestInspector {
                directory: dir.clone(),
                busy: busy.clone(),
            }),
        )
        .await
        .unwrap();
        let router = api::router(app.clone(), Arc::new(FakeAuth), ORIGIN.into()).merge(
            mcs_backend::api_instance_files::router(app.clone(), Arc::new(FakeAuth), ORIGIN.into()),
        );
        let f = Self {
            _temp: temp,
            dir,
            app,
            store,
            router,
            busy,
            _shared_file_limits: shared_file_limits,
        };
        let req = f.request("POST", "/api/instances", json!({"id":"files-test","name":"Files fixture","mc_version":"1.20.4","loader":null,"instance_dir":f.dir,"java_path":java,"entrypoint":{"kind":"jar","path":"server.jar"},"min_memory_mb":128,"max_memory_mb":256}));
        f.check(req, 201, false).await;
        f
    }
    fn request(&self, method: &str, uri: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("cookie", "mcs_session=admin")
            .header("origin", ORIGIN)
            .header("x-mcs-request", "1")
            .header("x-auth-sub", "spoofed")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }
    async fn send(&self, req: Request<Body>) -> Response {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.router.clone().oneshot(req),
        )
        .await
        .expect("HTTP request timed out")
        .unwrap()
    }
    async fn check(&self, req: Request<Body>, status: u16, file_headers: bool) -> Value {
        let r = self.send(req).await;
        let actual = r.status();
        if file_headers {
            assert_eq!(r.headers()["cache-control"], "no-store");
            assert_eq!(r.headers()["x-content-type-options"], "nosniff");
        }
        let bytes = to_bytes(r.into_body(), 8 * 1024 * 1024).await.unwrap();
        assert_eq!(
            actual.as_u16(),
            status,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        if status >= 400 {
            assert!(v["error"].is_string());
        }
        v
    }
    async fn json(&self, method: &str, suffix: &str, body: Value, status: u16) -> Value {
        self.check(
            self.request(method, &format!("{BASE}{suffix}"), body),
            status,
            true,
        )
        .await
    }
    async fn download(&self, path: &str) -> Vec<u8> {
        let response = self.send(self.request("GET", &format!("{BASE}/download?path={path}"), Value::Null)).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(response.headers()["content-disposition"].to_str().unwrap().starts_with("attachment;"));
        to_bytes(response.into_body(), 8 * 1024 * 1024).await.unwrap().to_vec()
    }
    async fn list(&self, path: &str) -> Value {
        self.json("GET", &format!("?path={path}"), Value::Null, 200)
            .await
    }
    async fn create(&self, path: &str, kind: &str) -> Value {
        let parent = path.rsplit_once('/').map(|v| v.0).unwrap_or("");
        let rev = self.list(parent).await["revision"].clone();
        self.json(
            "POST",
            "/create",
            json!({"path":path,"kind":kind,"expected_revision":rev}),
            200,
        )
        .await
    }
    async fn entry_revision(&self, path: &str) -> Value {
        let parent = path.rsplit_once('/').map(|v| v.0).unwrap_or("");
        self.list(parent).await["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == path)
            .unwrap()["revision"]
            .clone()
    }
    async fn upload(&self, path: &str, bytes: &[u8], extra: bool, expected: u16) -> Value {
        let parent = path.rsplit_once('/').map(|v| v.0).unwrap_or("");
        let rev = self.list(parent).await["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut body = b"--fixture-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"untrusted.txt\"\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
        body.extend_from_slice(bytes);
        if extra {
            body.extend_from_slice(b"\r\n--fixture-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"second.txt\"\r\n\r\nsecond");
        }
        body.extend_from_slice(b"\r\n--fixture-boundary--\r\n");
        let mut req = self.request(
            "POST",
            &format!("{BASE}/upload?path={path}&expected_revision={rev}"),
            Value::Null,
        );
        req.headers_mut().insert(
            "content-type",
            "multipart/form-data; boundary=fixture-boundary"
                .parse()
                .unwrap(),
        );
        *req.body_mut() = Body::from(body);
        self.check(req, expected, true).await
    }
}

#[tokio::test]
async fn properties_view_is_authenticated_readonly_and_not_content_searched() {
    let f = Fixture::new().await;
    let original = "\u{feff}server-port=25565\r\nrcon.password=fixture-private-value\r\n";
    fs::write(f.dir.join("server.properties"), original).unwrap();
    f.create("config", "directory").await;
    let root = f.list("").await;
    let entry = root["entries"].as_array().unwrap().iter()
        .find(|entry| entry["path"] == "server.properties").unwrap();
    assert_eq!(entry["kind"], "file");
    assert_eq!(entry["capabilities"]["read"], true);
    for capability in ["preview_image", "editable", "create", "delete", "move", "browse"] {
        assert_eq!(entry["capabilities"][capability], false, "{capability}");
    }
    let view = f.json("GET", "/text?path=server.properties", Value::Null, 200).await;
    assert_eq!(view["content"], original);
    assert_eq!(view["editable"], false);
    assert_eq!(view["bom"], true);
    assert_eq!(view["newline"], "crlf");
    assert!(view["reason"].as_str().unwrap().contains("服务配置"));
    assert_eq!(entry["capabilities"]["download"], true);
    assert!(entry["readonly_reason"].as_str().unwrap().contains("level-name"));
    assert_eq!(f.download("server.properties").await, original.as_bytes());
    f.json("PUT", "/text", json!({"path":"server.properties","expected_revision":view["revision"],"content":"changed"}), 403).await;
    f.json("POST", "/delete", json!({"path":"server.properties","expected_revision":entry["revision"],"confirmed":true}), 403).await;
    f.json("POST", "/create", json!({"path":"server.properties","kind":"file","expected_revision":root["revision"]}), 403).await;
    let config = f.list("config").await;
    f.json("POST", "/move", json!({"path":"server.properties","destination":"config/moved","expected_revision":entry["revision"],"destination_revision":config["revision"],"confirmed":true}), 403).await;
    f.create("config/source.txt", "file").await;
    let source_rev = f.entry_revision("config/source.txt").await;
    f.json("POST", "/move", json!({"path":"config/source.txt","destination":"server.properties","expected_revision":source_rev,"destination_revision":root["revision"],"confirmed":true}), 403).await;
    f.upload("server.properties", b"changed", false, 403).await;
    let found = f.json("POST", "/search", json!({"path":"","query":"server.properties","mode":"name"}), 200).await;
    assert_eq!(found["hits"], json!([{"path":"server.properties", "kind":"file"}]));
    let hidden = f.json("POST", "/search", json!({"path":"","query":"fixture-private-value","mode":"content","include_logs":true}), 200).await;
    assert_eq!(hidden["hits"], json!([]));
    fs::write(f.dir.join("config/server.properties"), original).unwrap();
    f.json("GET", "/text?path=config/server.properties", Value::Null, 200).await;
    assert_eq!(fs::read_to_string(f.dir.join("server.properties")).unwrap(), original);
    fs::remove_file(f.dir.join("server.properties")).unwrap();
    symlink("config/server.properties", f.dir.join("server.properties")).unwrap();
    f.json("GET", "/text?path=server.properties", Value::Null, 403).await;
    fs::remove_file(f.dir.join("server.properties")).unwrap();
    fs::hard_link(f.dir.join("config/server.properties"), f.dir.join("server.properties")).unwrap();
    f.json("GET", "/text?path=server.properties", Value::Null, 403).await;
}

#[tokio::test]
async fn mcs_readonly_browsing_keeps_auth_and_mutation_guards() {
    let f = Fixture::new().await;
    f.create("config", "directory").await;
    fs::create_dir_all(f.dir.join(".mcs/nested")).unwrap();
    let original = "\u{feff}fixture-mcs-private-value\r\n";
    fs::write(f.dir.join(".mcs/nested/.hidden.txt"), original).unwrap();
    fs::write(f.dir.join(".mcs/binary.zip"), [0xff, 0, 0xfe]).unwrap();
    let root = f.list("").await;
    assert!(root["entries"].as_array().unwrap().iter().any(|entry| entry["path"] == ".mcs" && entry["capabilities"]["browse"] == true));
    let directory = f.list(".mcs/nested").await;
    let entry = &directory["entries"][0];
    for cap in ["editable", "create", "delete", "move"] {
        assert_eq!(entry["capabilities"][cap], false);
        assert_eq!(directory["capabilities"][cap], false);
    }
    let path = ".mcs/nested/.hidden.txt";
    let view = f.json("GET", &format!("/text?path={path}"), Value::Null, 200).await;
    assert_eq!(view["content"], original);
    assert_eq!(view["editable"], false);
    assert_eq!(view["bom"], true);
    assert_eq!(view["newline"], "crlf");
    for uri in [format!("{BASE}?path=.mcs"), format!("{BASE}/text?path={path}")] {
        let mut req = f.request("GET", &uri, Value::Null);
        req.headers_mut().remove("cookie"); f.check(req, 401, false).await;
        let mut req = f.request("GET", &uri, Value::Null);
        req.headers_mut().insert("cookie", "mcs_session=reader".parse().unwrap()); f.check(req, 403, false).await;
    }
    f.json("GET", "/text?path=.mcs/binary.zip", Value::Null, 415).await;
    assert_eq!(entry["capabilities"]["download"], true);
    assert_eq!(f.download(path).await, original.as_bytes());
    assert_eq!(f.download(".mcs/binary.zip").await, [0xff, 0, 0xfe]);
    f.json("PUT", "/text", json!({"path":path,"expected_revision":view["revision"],"content":"changed"}), 403).await;
    f.json("POST", "/delete", json!({"path":path,"expected_revision":entry["revision"],"confirmed":true}), 403).await;
    f.json("POST", "/create", json!({"path":".mcs/nested/new","kind":"file","expected_revision":directory["revision"]}), 403).await;
    f.upload(".mcs/nested/upload", b"changed", false, 403).await;
    fs::create_dir(f.dir.join(".mcs/empty")).unwrap();
    for directory_path in [".mcs", ".mcs/empty"] {
        let revision = f.entry_revision(directory_path).await;
        f.json("POST", "/delete", json!({"path":directory_path,"expected_revision":revision,"confirmed":true}), 403).await;
    }
    let config = f.list("config").await;
    f.json("POST", "/move", json!({"path":path,"destination":"config/moved","expected_revision":entry["revision"],"destination_revision":config["revision"],"confirmed":true}), 403).await;
    f.create("config/source.txt", "file").await;
    let revision = f.entry_revision("config/source.txt").await;
    f.json("POST", "/move", json!({"path":"config/source.txt","destination":".mcs/nested/moved","expected_revision":revision,"destination_revision":directory["revision"],"confirmed":true}), 403).await;
    for start in ["", ".mcs"] {
        let found = f.json("POST", "/search", json!({"path":start,"query":".hidden.txt","mode":"name"}), 200).await;
        assert_eq!(found["hits"], json!([{"path":path, "kind":"file"}]));
    }
    let hidden = f.json("POST", "/search", json!({"path":"","query":"fixture-mcs-private-value","mode":"content","include_logs":true}), 200).await;
    assert_eq!(hidden["hits"], json!([]));
    // Legacy path selectors are ignored, including a protected starting path.
    let ignored_path = f.json("POST", "/search", json!({"path":".mcs","query":"fixture-mcs-private-value","mode":"content"}), 200).await;
    assert_eq!(ignored_path["hits"], json!([]));
    f.json("GET", "/text?path=.mcs%2F..%2Fconfig%2Fsource.txt", Value::Null, 400).await;
    symlink("../config/source.txt", f.dir.join(".mcs/link")).unwrap();
    fs::hard_link(f.dir.join("config/source.txt"), f.dir.join(".mcs/hard")).unwrap();
    for path in [".mcs/link", ".mcs/hard"] { f.json("GET", &format!("/text?path={path}"), Value::Null, 403).await; }
    assert_eq!(fs::read_to_string(f.dir.join(".mcs/nested/.hidden.txt")).unwrap(), original);
    assert!(!f.dir.join(".mcs/nested/new").exists());
    assert!(!f.dir.join(".mcs/nested/upload").exists());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn raster_previews_and_writable_mixin_directory_keep_authentication() {
    let f = Fixture::new().await;
    f.create("config", "directory").await;
    fs::create_dir_all(f.dir.join(".mixin.out/class")).unwrap();
    let gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
    fs::write(f.dir.join(".mixin.out/class/preview.gif"), gif).unwrap();
    fs::create_dir_all(f.dir.join(".mcs")).unwrap();
    fs::write(f.dir.join(".mcs/pack-icon"), gif).unwrap();
    let root = f.list("").await;
    let entry = root["entries"].as_array().unwrap().iter().find(|entry| entry["path"] == ".mixin.out").unwrap();
    assert_eq!(entry["kind"], "directory"); assert_eq!(entry["capabilities"]["browse"], true);
    let directory = f.list(".mixin.out/class").await;
    for cap in ["create", "delete", "move"] { assert_eq!(directory["capabilities"][cap], true); }
    for cap in ["editable", "download"] { assert_eq!(directory["capabilities"][cap], false); }
    for path in [".mixin.out/class/preview.gif", ".mcs/pack-icon"] {
        let uri = format!("{BASE}/image?path={path}");
        let response = f.send(f.request("GET", &uri, Value::Null)).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "image/gif");
        assert_eq!(response.headers()["content-disposition"], "inline");
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(response.headers()["cross-origin-resource-policy"], "same-origin");
        assert!(response.headers()["content-security-policy"].to_str().unwrap().contains("sandbox"));
        assert_eq!(&to_bytes(response.into_body(), 1024).await.unwrap()[..], gif);
        let mut req = f.request("GET", &uri, Value::Null); req.headers_mut().remove("cookie"); f.check(req, 401, false).await;
        let mut req = f.request("GET", &uri, Value::Null); req.headers_mut().insert("cookie", "mcs_session=reader".parse().unwrap()); f.check(req, 403, false).await;
        assert_eq!(f.download(path).await, gif);
    }
    f.json("POST", "/create", json!({"path":".mixin.out/class/new.txt","kind":"file","expected_revision":directory["revision"]}), 200).await;
    let revision = f.entry_revision(".mixin.out/class/new.txt").await;
    f.json("POST", "/delete", json!({"path":".mixin.out/class/new.txt","expected_revision":revision,"confirmed":true}), 200).await;
    f.upload(".mixin.out/class/upload", b"fixture", false, 200).await;
    fs::write(f.dir.join("config/fake.png"), "<html><script>bad</script></html>").unwrap();
    fs::write(f.dir.join("config/picture.svg"), "<svg onload='bad'/>").unwrap();
    for path in ["config/fake.png", "config/picture.svg"] { f.json("GET", &format!("/image?path={path}"), Value::Null, 415).await; }
    fs::write(f.dir.join("config/credentials.png"), gif).unwrap();
    let response = f.send(f.request("GET", &format!("{BASE}/image?path=config/credentials.png"), Value::Null)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(to_bytes(response.into_body(), 1024).await.unwrap().as_ref(), gif);
    f.json("GET", "/image?path=server.properties", Value::Null, 403).await;
    fs::write(f.dir.join("config/big.gif"), gif).unwrap();
    fs::OpenOptions::new().write(true).open(f.dir.join("config/big.gif")).unwrap().set_len(1024 * 1024 + 1).unwrap();
    let config = f.list("config").await;
    let big = config["entries"].as_array().unwrap().iter().find(|entry| entry["name"] == "big.gif").unwrap();
    assert_eq!(big["capabilities"]["read"], false);
    assert_eq!(big["capabilities"]["preview_image"], true);
    let response = f.send(f.request("GET", &format!("{BASE}/image?path=config/big.gif"), Value::Null)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(to_bytes(response.into_body(), 2 * 1024 * 1024).await.unwrap().len(), 1024 * 1024 + 1);
    f.json("GET", "/image?path=.mixin.out%2F..%2Fconfig%2Ffake.png", Value::Null, 400).await;
    fs::File::create(f.dir.join("config/large.png")).unwrap().set_len(8 * 1024 * 1024 + 1).unwrap();
    f.json("GET", "/image?path=config/large.png", Value::Null, 413).await;
    symlink("fake.png", f.dir.join("config/link.png")).unwrap();
    f.json("GET", "/image?path=config/link.png", Value::Null, 403).await;
    assert_eq!(fs::read(f.dir.join(".mixin.out/class/preview.gif")).unwrap(), gif);
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn real_file_workflow_revisions_streaming_and_durable_audit() {
    let f = Fixture::new().await;
    let mut operations = vec![];
    operations.push(f.create("config", "directory").await);
    operations.push(f.create("config/empty.txt", "file").await);
    let initial = f
        .json("GET", "/text?path=config/empty.txt", Value::Null, 200)
        .await;
    assert_eq!(initial["content"], "");
    assert_eq!(initial["editable"], true);
    operations.push(f.json("PUT", "/text", json!({"path":"config/empty.txt","expected_revision":initial["revision"],"content":"first\n"}), 200).await);
    f.json("PUT", "/text", json!({"path":"config/empty.txt","expected_revision":initial["revision"],"content":"stale\n"}), 409).await;
    assert_eq!(
        fs::read(f.dir.join("config/empty.txt")).unwrap(),
        b"first\n"
    );
    let original = "\u{feff}hello=one\r\nsecond=two\r\n";
    operations.push(
        f.upload("config/bom.txt", original.as_bytes(), false, 200)
            .await,
    );
    let text = f
        .json("GET", "/text?path=config/bom.txt", Value::Null, 200)
        .await;
    assert_eq!(text["content"], original);
    assert_eq!(text["bom"], true);
    assert_eq!(text["newline"], "crlf");
    assert_eq!(text["encoding"], "utf-8");
    assert_eq!(text["truncated"], false);
    let saved = "\u{feff}hello=changed\r\nsecond=two\r\n";
    let edit = f
        .json(
            "PUT",
            "/text",
            json!({"path":"config/bom.txt","expected_revision":text["revision"],"content":saved}),
            200,
        )
        .await;
    assert_ne!(edit["revision"], text["revision"]);
    operations.push(edit.clone());
    let reread = f
        .json("GET", "/text?path=config/bom.txt", Value::Null, 200)
        .await;
    assert_eq!(reread["content"], saved);
    assert_eq!(reread["revision"], edit["revision"]);
    assert_eq!(
        fs::read(f.dir.join("config/bom.txt")).unwrap(),
        saved.as_bytes()
    );
    f.json(
        "PUT",
        "/text",
        json!({"path":"config/bom.txt","expected_revision":text["revision"],"content":original}),
        409,
    )
    .await;
    let response = f
        .send(f.request(
            "GET",
            &format!("{BASE}/download?path=config/bom.txt"),
            Value::Null,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    let disposition = response.headers()["content-disposition"].to_str().unwrap();
    assert!(disposition.starts_with("attachment; filename=\"bom.txt\""));
    assert!(!disposition.contains("config/"));
    assert_eq!(
        response.headers()["content-length"].to_str().unwrap(),
        saved.len().to_string()
    );
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap().as_ref(),
        saved.as_bytes()
    );
    let search = f
        .json(
            "POST",
            "/search",
            json!({"path":"config","query":"hello=changed","mode":"content","include_logs":false}),
            200,
        )
        .await;
    assert_eq!(search["partial"], false);
    assert!(search["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hit| hit["path"] == "config/bom.txt" && hit["line"] == 1));
    operations.push(f.create("data", "directory").await);
    for (from, to, parent) in [
        ("config/bom.txt", "config/renamed.txt", "config"),
        ("config/renamed.txt", "data/moved.txt", "data"),
    ] {
        let rev = f.entry_revision(from).await;
        let dest = f.list(parent).await["revision"].clone();
        operations.push(f.json("POST", "/move", json!({"path":from,"destination":to,"expected_revision":rev,"destination_revision":dest,"confirmed":true}), 200).await);
        assert!(!f.dir.join(from).exists());
        assert_eq!(fs::read(f.dir.join(to)).unwrap(), saved.as_bytes());
    }
    // Documented behaviour: deleting a directory removes its contents with it.
    let rev = f.entry_revision("data").await;
    operations.push(
        f.json(
            "POST",
            "/delete",
            json!({"path":"data","expected_revision":rev,"confirmed":true}),
            200,
        )
        .await,
    );
    assert!(!f.dir.join("data").exists());
    for path in ["config/empty.txt", "config"] {
        let rev = f.entry_revision(path).await;
        operations.push(
            f.json(
                "POST",
                "/delete",
                json!({"path":path,"expected_revision":rev,"confirmed":true}),
                200,
            )
            .await,
        );
        assert!(!f.dir.join(path).exists());
    }
    let events = f.store.list_events("files-test", 200).await.unwrap();
    for op in operations {
        let matching: Vec<_> = events
            .iter()
            .filter(|e| e.details["operation_id"] == op["operation_id"])
            .collect();
        assert_eq!(matching.len(), 2, "intent + result for {op}");
        let intent = matching.iter().find(|e| e.kind == "file_intent").unwrap();
        let result = matching.iter().find(|e| e.kind == "file_result").unwrap();
        assert!(intent.id < result.id);
        assert_eq!(result.details["actor"], ACTOR);
        assert_eq!(result.details["result"], "committed");
        assert!(result.details["old_revision"].is_string());
        assert!(result.details["path"].is_string());
        assert!(result.details.get("content").is_none());
    }
    assert!(events
        .iter()
        .any(|e| e.kind == "file_result" && e.details["result"] == "failed"));
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn authentication_csrf_and_unsafe_paths_fail_closed() {
    let f = Fixture::new().await;
    for suffix in [
        "",
        "/text?path=server.properties",
        "/download?path=server.jar",
    ] {
        let mut req = f.request("GET", &format!("{BASE}{suffix}"), Value::Null);
        req.headers_mut().remove("cookie");
        f.check(req, 401, false).await;
    }
    let mut req = f.request("GET", BASE, Value::Null);
    req.headers_mut()
        .insert("cookie", "mcs_session=reader".parse().unwrap());
    f.check(req, 403, false).await;
    for suffix in ["/create", "/search", "/upload?path=config/x"] {
        for missing in ["origin", "x-mcs-request"] {
            let mut req = f.request("POST", &format!("{BASE}{suffix}"), json!({}));
            req.headers_mut().remove(missing);
            f.check(req, 403, false).await;
        }
    }
    f.create("config", "directory").await;
    f.json(
        "POST",
        "/create",
        json!({"path":"config/no-rev.txt","kind":"file"}),
        428,
    )
    .await;
    for path in [".mcs/new", "libraries/new", "mods/new.jar", "world/new", "server.properties"] {
        f.json(
            "POST",
            "/create",
            json!({"path":path,"kind":"file","expected_revision":"denied"}),
            403,
        )
        .await;
    }
    for path in [
        "../outside",
        "%2Ftmp%2Foutside",
        "config%2F..%2Fserver.properties",
        "config%5Coutside",
        "config%2F%2Fx",
        "config%00x",
    ] {
        f.json("GET", &format!("/text?path={path}"), Value::Null, 400)
            .await;
    }
    for path in [
        "../outside",
        "/tmp/outside",
        "config/../outside",
        "config//x",
        "config\\x",
    ] {
        f.json(
            "POST",
            "/create",
            json!({"path":path,"kind":"file","expected_revision":"denied"}),
            400,
        )
        .await;
    }
    let outside = f._temp.path().join("outside.txt");
    fs::write(&outside, "outside sentinel").unwrap();
    symlink(&outside, f.dir.join("config/link.txt")).unwrap();
    fs::hard_link(&outside, f.dir.join("config/hard.txt")).unwrap();
    for path in ["config/link.txt", "config/hard.txt"] {
        for endpoint in ["text", "download"] {
            f.json("GET", &format!("/{endpoint}?path={path}"), Value::Null, 403)
                .await;
        }
        f.json(
            "PUT",
            "/text",
            json!({"path":path,"expected_revision":"denied","content":"damage"}),
            403,
        )
        .await;
        f.json(
            "POST",
            "/delete",
            json!({"path":path,"expected_revision":"denied","confirmed":true}),
            403,
        )
        .await;
    }
    assert_eq!(fs::read_to_string(outside).unwrap(), "outside sentinel");
    let listing = f.list("config").await;
    for entry in listing["entries"].as_array().unwrap() {
        assert_eq!(entry["capabilities"]["editable"], false);
        assert_eq!(entry["capabilities"]["download"], false);
    }
    f.create(".private", "directory").await;
    for path in ["config/run.sh", "config/payload.jar", "config/server.properties", "config/credentials.txt", "config/Bridge.txt", ".env", ".private/key", "user_jvm_args.txt", "start.sh"] {
        f.create(path, "file").await;
        let view = f.json("GET", &format!("/text?path={path}"), Value::Null, 200).await;
        assert_eq!(view["editable"], true, "{path}");
        f.json("PUT", "/text", json!({"path":path,"expected_revision":view["revision"],"content":"ordinary fixture"}), 200).await;
        assert_eq!(f.download(path).await, b"ordinary fixture");
    }
    f.upload("root-upload.bin", b"root fixture", false, 200).await;
    assert_eq!(f.download("root-upload.bin").await, b"root fixture");
    f.upload("config/multiple.txt", b"first", true, 400).await;
    assert!(!f.dir.join("config/multiple.txt").exists());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn first_root_upload_preserves_revision_guards() {
    let f = Fixture::new().await;
    let before = f.list("").await["revision"].clone();
    f.upload("first-root.bin", b"first upload", false, 200).await;
    assert_eq!(f.download("first-root.bin").await, b"first upload");
    f.json("POST", "/create", json!({"path":"stale.txt","kind":"file","expected_revision":before}), 409).await;
    assert!(!f.dir.join("stale.txt").exists());
    f.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn readonly_files_and_large_ordinary_files_remain_downloadable() {
    let f = Fixture::new().await;
    for name in ["libraries", "mods", "world"] {
        fs::create_dir_all(f.dir.join(name)).unwrap();
        let path = format!("{name}/fixture.bin");
        fs::write(f.dir.join(&path), b"\0fixture\xff").unwrap();
        let listing = f.list(name).await;
        let entry = &listing["entries"][0];
        assert!(entry["readonly_reason"].as_str().unwrap().len() > 20);
        assert_eq!(entry["capabilities"]["download"], true);
        assert_eq!(entry["capabilities"]["delete"], false);
        assert_eq!(f.download(&path).await, b"\0fixture\xff");
    }
    let size = 1024_u64 * 1024 * 1024 + 1;
    fs::File::create(f.dir.join("large.zip")).unwrap().set_len(size).unwrap();
    let response = f.send(f.request("GET", &format!("{BASE}/download?path=large.zip"), Value::Null)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-length"].to_str().unwrap(), size.to_string());
    // Do not materialize the sparse payload; dropping the response releases its FD/read permit.
    drop(response);
    f.app.shutdown().await.unwrap();
}
#[tokio::test]
async fn running_and_recovery_instances_refuse_writes() {
    let f = Fixture::new().await;
    f.create("config", "directory").await;
    f.create("config/file.txt", "file").await;
    let text = f
        .json("GET", "/text?path=config/file.txt", Value::Null, 200)
        .await;
    // Simulate a live process discovered by the bounded inspector, without spawning one.
    f.busy.store(true, Ordering::SeqCst);
    f.json(
        "PUT",
        "/text",
        json!({"path":"config/file.txt","expected_revision":text["revision"],"content":"blocked"}),
        409,
    )
    .await;
    f.busy.store(false, Ordering::SeqCst);
    let mut stored = f.store.get_instance("files-test").await.unwrap();
    stored.metadata.state = InstanceState::Stopped;
    stored.recovery_required = true;
    f.store.save_instance(stored).await.unwrap();
    let listing = f.list("config").await;
    assert_eq!(listing["capabilities"]["create"], false);
    f.json(
        "POST",
        "/create",
        json!({"path":"config/recovery.txt","kind":"file","expected_revision":listing["revision"]}),
        409,
    )
    .await;
    f.json(
        "PUT",
        "/text",
        json!({"path":"config/file.txt","expected_revision":text["revision"],"content":"blocked"}),
        409,
    )
    .await;
    assert_eq!(fs::read(f.dir.join("config/file.txt")).unwrap(), b"");
    assert!(!f.dir.join("config/recovery.txt").exists());
    f.app.shutdown().await.unwrap();
}
