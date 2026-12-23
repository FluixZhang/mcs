//! Real TCP HTTP -> fixture authentication -> Application -> SQLite -> owned child.
//! Linux-only: the production ownership/recovery checks intentionally use /proc.
#![cfg(target_os = "linux")]

use axum::Router;
use mcs_backend::{
    api,
    application::{
        AppError, Application, ApplicationConfig, ApplicationStore, LinuxProcessInspector,
        ProcessInspector, RunRecord, SqliteStore, StoredInstance,
    },
    auth::{Actor, AuthError, Authenticator},
    instance::InstanceState,
};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

// Unlike the production inspector, this fixture is not a host-wide supervisor:
// the tests own unique temp directories and can only observe readable processes.
// Ignore unrelated opaque /proc entries on shared CI hosts; never replace the
// production fail-closed policy, or stub out detection of our real children.
struct TestProcessInspector;
impl ProcessInspector for TestProcessInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), AppError> {
        for entry in fs::read_dir("/proc").map_err(|_| AppError::Unavailable)? {
            let entry = entry.map_err(|_| AppError::Unavailable)?;
            if entry.file_name().to_string_lossy().parse::<u32>().is_err() {
                continue;
            }
            if let Ok(cwd) = fs::read_link(entry.path().join("cwd")) {
                if cwd == directory || cwd.starts_with(directory) {
                    return Err(AppError::Conflict(
                        "Live process in test instance directory".into(),
                    ));
                }
            }
        }
        Ok(())
    }
    fn identity(&self, pid: u32) -> Option<String> {
        LinuxProcessInspector.identity(pid)
    }
}

const ORIGIN: &str = "http://mcs.test";
const ACTOR: &str = "user:stage1-admin";
// Never invoke a system JVM or download a Minecraft jar. -version is deliberately
// on stderr, as with Java. Fixture files select a natural crash or a bad probe.
const JAVA: &str = r##"#!/bin/sh
for arg in "$@"; do
if [ "$arg" = '-version' ]; then
  if [ -f "$(dirname "$0")/invalid" ]; then echo 'not a JVM' >&2; exit 1; fi
  echo 'openjdk version "17.0.12"' >&2
  exit 0
fi
done
echo "$$" > fixture.pid
if [ -f crash ]; then echo 'fixture crash' >&2; exit 7; fi
while IFS= read -r line; do
  printf '%s\n' "$line" >> fixture.stdin
  if [ "$line" = stop ]; then echo stop > fixture.stopped; exit 0; fi
done
exit 7
"##;

struct FixtureAuth;
#[async_trait::async_trait]
impl Authenticator for FixtureAuth {
    async fn authenticate(&self, token: &str) -> Result<Actor, AuthError> {
        match token {
            "admin" => Ok(Actor { sub: ACTOR.into(), username: "stage1".into() }),
            "broken" => Err(AuthError::Unavailable),
            _ => Err(AuthError::Unauthorized),
        }
    }
}

async fn serve(router: Router) -> (String, JoinHandle<()>, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    (url, task, shutdown)
}

#[tokio::test]
async fn pack_icons_are_local_authenticated_persistent_and_deleted_with_the_instance() {
    let fixture = Fixture::new(); let h = fixture.open().await;
    h.register(fixture.registration("pack-icon")).await;
    let mut stored = h.store.get_instance("pack-icon").await.unwrap();
    stored.metadata.modpack_info = Some(serde_json::from_value(json!({"provider":"modrinth","project_id":"pack","project_name":"Pack","version_id":"v1","version_name":"1","icon_url":"https://127.0.0.1/never-fetch","file_hashes":{}})).unwrap());
    h.store.save_instance(stored).await.unwrap();
    let directory = fixture.config.instances_root.join("pack-icon");
    let bytes = b"\x89PNG\r\n\x1a\nfixture image";
    fs::write(directory.join("icon.png"), bytes).unwrap();
    let path = "/api/instances/pack-icon/icon";
    assert_eq!(h.raw(Method::GET, path).send().await.unwrap().status(), 401);
    let response = h.request(Method::GET, path).send().await.unwrap();
    assert_eq!(response.status(), 200); assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(response.headers()["cache-control"], "private, no-cache");
    let etag = response.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
    assert!(directory.join(".mcs/pack-icon").is_file()); fs::remove_file(directory.join("icon.png")).unwrap();
    assert_eq!(h.request(Method::GET, path).send().await.unwrap().bytes().await.unwrap().as_ref(), bytes);
    let response = h.request(Method::GET, path).header("If-None-Match", &etag).send().await.unwrap();
    assert_eq!(response.status(), 304); assert!(response.bytes().await.unwrap().is_empty());
    assert_eq!(h.detail("pack-icon").await["metadata"]["modpack_info"]["icon_url"], path);
    assert_eq!(h.store.get_instance("pack-icon").await.unwrap().metadata.modpack_info.unwrap().icon_url.as_deref(), Some("https://127.0.0.1/never-fetch"));
    assert_eq!(h.request(Method::DELETE, "/api/instances/pack-icon").send().await.unwrap().status(), 204);
    assert!(!directory.exists());
    assert_eq!(h.request(Method::GET, path).header("If-None-Match", &etag).send().await.unwrap().status(), 404);
    h.close().await;
}

#[tokio::test]
async fn countdown_restart_is_exclusive_and_daily_settings_round_trip() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let id = "daily-test";
    let base = format!("/api/instances/{id}");
    let config = format!("{base}/restart-settings");
    let action = format!("{base}/lifecycle-action");
    h.register(fixture.registration(id)).await;
    let defaults = h.json(Method::GET, &config, None, 200).await;
    assert_eq!(defaults["enabled"], false);
    assert_eq!(defaults["delay_options"], json!([10,30,60,300,600]));
    assert_eq!(defaults["timezone"], "Asia/Shanghai");
    for (time, seconds) in [("24:00", 10), ("02:99", 30), ("01:00", 17)] {
        h.json(Method::PUT, &config, Some(json!({"enabled":true,"time":time,"delay_seconds":seconds})), 400).await;
    }
    // Disabled schedules still retain their chosen time/delay. Never schedule a real test clock minute.
    let settings = json!({"enabled":false,"time":"02:00","delay_seconds":30});
    let saved = h.json(Method::PUT, &config, Some(settings), 200).await;
    let restart = json!({"action":"restart","delay_seconds":10});
    h.json(Method::POST, &action, Some(restart.clone()), 409).await;
    h.action(id,"start",200).await;
    let first = h.wait_state(id,"running").await;
    let accepted = h.json(Method::POST,&action,Some(restart.clone()),202).await;
    let op = accepted["operation_id"].as_str().unwrap();
    h.json(Method::POST,&action,Some(json!({"action":"stop","delay_seconds":0})),409).await;
    h.action(id,"stop",409).await;
    let detail = format!("{base}/operations/{op}");
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            if h.json(Method::GET,&detail,None,200).await["operation"]["status"] == "finished" { break; }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }).await.expect("restart did not finish");
    let next = h.wait_state(id,"running").await;
    assert_ne!(first["metadata"]["pid"],next["metadata"]["pid"]);
    assert_eq!(h.runs(id).await.as_array().unwrap().len(),2);
    let commands = fs::read_to_string(fixture.config.instances_root.join(id).join("fixture.stdin")).unwrap();
    let lines: Vec<_> = commands.lines().collect();
    assert!(lines.first().is_some_and(|s| s.starts_with("say ") && s.contains("10") && s.contains("重启")), "{commands}");
    assert_eq!(lines.last(), Some(&"stop"));
    h.json(Method::POST, &action, Some(json!({"action":"stop","delay_seconds":0})), 202).await;
    h.wait_state(id,"stopped").await;
    h.close().await;
    let h = fixture.open().await;
    assert_eq!(h.json(Method::GET,&config,None,200).await,saved);
    h.close().await;
}

#[tokio::test]
async fn presentation_edits_are_bounded_live_and_durable() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let registration = fixture.registration("presentation");
    let directory = fixture.config.instances_root.join("presentation");
    fs::create_dir(directory.join("world")).unwrap();
    fs::write(directory.join("world/level.dat"), b"test-world").unwrap();
    h.register(registration).await;
    let path = "/api/instances/presentation";
    let icon = "/api/instances/presentation/icon";
    h.action("presentation", "start", 200).await;
    let before = h.wait_state("presentation", "running").await;
    // Start applies its own server-properties defaults; compare after start.
    let properties = fs::read(directory.join("server.properties")).unwrap();
    for invalid in [json!({"name":"   "}), json!({"name":"bad\nname"}), json!({"name":"界".repeat(86)}), json!({"name":"x","id":"moved"})] {
        h.json(Method::PATCH, path, Some(invalid), 400).await;
    }
    assert_eq!(h.request(Method::PATCH, path).json(&json!({"name":"新名称"})).send().await.unwrap().status(), 204);
    // Valid 1x1 PNG with an ancillary text chunk, above the general JSON
    // request limit but inside the icon route's separate 512 KiB limit.
    let mut bytes = include_bytes!("../testdata/presentation.png").to_vec();
    let end = bytes.split_off(bytes.len() - 12);
    bytes.extend_from_slice(&70005u32.to_be_bytes());
    bytes.extend_from_slice(b"tEXtNote\0");
    bytes.extend(std::iter::repeat_n(b'a', 70000));
    bytes.extend_from_slice(&0xf2250200u32.to_be_bytes());
    bytes.extend(end);
    assert_eq!(h.request(Method::PUT, icon).header("content-type", "image/png").body(bytes.clone()).send().await.unwrap().status(), 204);
    for (mime, bad, status) in [("image/jpeg", bytes.clone(), 400), ("image/png", b"<svg/>".to_vec(), 400), ("image/png", vec![0; 512*1024+1], 413)] {
        assert_eq!(h.request(Method::PUT, icon).header("content-type", mime).body(bad).send().await.unwrap().status().as_u16(), status);
    }
    let after = h.detail("presentation").await;
    let mut expected = before["metadata"].clone();
    expected["name"] = json!("新名称");
    expected["updated_at"] = after["metadata"]["updated_at"].clone();
    assert_eq!(after["metadata"], expected); // Includes live PID and launch spec.
    assert_eq!(after["icon_url"], icon);
    assert_eq!(h.runs("presentation").await.as_array().unwrap().len(), 1);
    h.action("presentation", "stop", 200).await;
    h.close().await;
    let h = fixture.open().await;
    let list = h.json(Method::GET, "/api/instances", None, 200).await;
    assert_eq!(list[0]["metadata"]["name"], "新名称");
    assert_eq!(list[0]["icon_url"], icon);
    assert_eq!(&h.request(Method::GET, icon).send().await.unwrap().bytes().await.unwrap()[..], &bytes);
    assert_eq!(fs::read(directory.join("server.properties")).unwrap(), properties);
    assert_eq!(fs::read(directory.join("world/level.dat")).unwrap(), b"test-world");
    h.close().await;
}

// Opt-in real Java integration suite; uses only disposable copies, never a registered world.
#[path = "support/backup_live.rs"]
mod backup_live;
struct Fixture {
    _temp: TempDir,
    config: ApplicationConfig,
    java: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = ApplicationConfig {
            database_path: root.join("state/application.sqlite"),
            instances_root: root.join("instances"),
            java_roots: vec![root.join("runtimes")],
        };
        fs::create_dir_all(&config.instances_root).unwrap();
        let java = root.join("runtimes/mock/bin/java");
        fs::create_dir_all(java.parent().unwrap()).unwrap();
        fs::write(&java, JAVA).unwrap();
        fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            _temp: temp,
            config,
            java,
        }
    }
    fn registration(&self, id: &str) -> Value {
        self.registration_at(id, &self.config.instances_root.join(id))
    }
    fn registration_at(&self, id: &str, dir: &Path) -> Value {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("server.jar"), b"test fixture, not a jar").unwrap();
        fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(
            dir.join("server.properties"),
            format!("server-port={port}\n"),
        )
        .unwrap();
        json!({"id":id,"name":format!("Server {id}"),"mc_version":"1.20.4","loader":null,
            "instance_dir":dir,"java_path":self.java,"entrypoint":{"kind":"jar","path":"server.jar"},
            "min_memory_mb":128,"max_memory_mb":256})
    }
    async fn open(&self) -> Harness {
        let store = Arc::new(SqliteStore::open(&self.config.database_path).await.unwrap());
        self.open_repository(store.clone(), store).await
    }
    async fn open_repository(
        &self,
        store: Arc<SqliteStore>,
        repository: Arc<dyn ApplicationStore>,
    ) -> Harness {
        let app = Application::initialize_with_inspector(
            self.config.clone(),
            repository,
            Arc::new(TestProcessInspector),
        )
        .await
        .unwrap();
        let reconciler = app.spawn_reconciler();
        let (url, server, server_shutdown) =
            serve(api::router(app.clone(), Arc::new(FixtureAuth), ORIGIN.into())).await;
        Harness {
            app,
            store,
            url,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(8))
                .build()
                .unwrap(),
            tasks: vec![server, reconciler],
            shutdown: vec![server_shutdown],
        }
    }
}
struct Harness {
    app: Arc<Application>,
    store: Arc<SqliteStore>,
    url: String,
    client: Client,
    tasks: Vec<JoinHandle<()>>,
    shutdown: Vec<tokio::sync::oneshot::Sender<()>>,
}
impl Harness {
    fn raw(&self, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, format!("{}{path}", self.url))
    }
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.raw(method, path)
            .header("Cookie", "mcs_session=admin; unrelated=not-forwarded")
            .header("Origin", ORIGIN)
            .header("X-MCS-Request", "1")
    }
    async fn json(&self, method: Method, path: &str, body: Option<Value>, expected: u16) -> Value {
        let mut req = self.request(method, path);
        if let Some(body) = body {
            req = req.json(&body);
        }
        check(req, expected).await
    }
    async fn register(&self, body: Value) -> Value {
        self.json(Method::POST, "/api/instances", Some(body), 201)
            .await
    }
    async fn action(&self, id: &str, action: &str, expected: u16) -> Value {
        let body = (action == "recover").then(|| json!({"confirm_stopped":true}));
        self.json(
            Method::POST,
            &format!("/api/instances/{id}/{action}"),
            body,
            expected,
        )
        .await
    }
    async fn detail(&self, id: &str) -> Value {
        self.json(Method::GET, &format!("/api/instances/{id}"), None, 200)
            .await
    }
    async fn runs(&self, id: &str) -> Value {
        self.json(Method::GET, &format!("/api/instances/{id}/runs"), None, 200)
            .await
    }
    async fn wait_state(&self, id: &str, state: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let value = self.detail(id).await;
                if value["metadata"]["state"] == state {
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("lifecycle state did not converge")
    }
    async fn close(mut self) {
        self.app.shutdown().await.unwrap();
        // Gracefully drain HTTP connections so their cloned Router state cannot
        // retain the application locks past close(), even with keep-alive clients.
        for shutdown in self.shutdown.drain(..) {
            let _ = shutdown.send(());
        }
        for task in self.tasks.drain(..) {
            tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .expect("test server did not shut down")
                .unwrap();
        }
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        if self.tasks.is_empty() {
            return;
        }
        for task in &self.tasks {
            task.abort();
        }
        // Also clean up on an assertion panic; never leave fixture children alive.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let app = self.app.clone();
            runtime.spawn(async move {
                let _ = app.shutdown().await;
            });
        }
    }
}
async fn check(request: RequestBuilder, expected: u16) -> Value {
    let described = request
        .try_clone()
        .and_then(|builder| builder.build().ok())
        .map(|built| format!("{} {}", built.method(), built.url()))
        .unwrap_or_else(|| "<unknown request>".into());
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status.as_u16(), expected, "{described} response: {text}");
    serde_json::from_str(&text).expect("API must return JSON")
}
#[tokio::test]
async fn launch_parameter_http_contract_is_authenticated_durable_and_never_starts_game() {
    let fixture = Fixture::new();
    let harness = fixture.open().await;
    harness.register(fixture.registration("jvm-ui")).await;
    let path = "/api/instances/jvm-ui/launch-parameters";
    check(harness.raw(Method::GET, path), 401).await;
    let before = harness.json(Method::GET, path, None, 200).await;
    let input = json!({"revision": before["revision"], "xms":"2048MB", "xmx":"4GB", "flags":["-XX:+UseG1GC"]});
    check(harness.raw(Method::PUT, path).header("Cookie", "mcs_session=admin").json(&input), 403).await;
    let saved = harness.json(Method::PUT, path, Some(input.clone()), 200).await;
    assert_eq!(saved["xms"], "2048M"); assert_eq!(saved["xmx"], "4G");
    harness.json(Method::PUT, path, Some(input), 409).await;
    harness.json(Method::PUT, path, Some(json!({"revision":saved["revision"],"xms":"2GB","xmx":"4GB","flags":["-javaagent:evil.jar"]})), 400).await;
    harness.json(Method::PUT, path, Some(json!({"revision":saved["revision"],"xms":"2GB","xmx":"4GB","flags":[],"java_path":"/bin/sh"})), 400).await;
    let dir = fixture.config.instances_root.join("jvm-ui");
    fs::write(dir.join("user_jvm_args.txt"), "# pack\n-Xms4G\n-Xmx8G\n-XX:+UseG1GC\n").unwrap();
    let imported = harness.json(Method::POST, &format!("{path}/import"), Some(json!({"revision":saved["revision"]})), 200).await;
    assert!(imported["rows"].as_array().unwrap().iter().any(|row| row["value"] == "-Xmx8G" && row["line"] == 3 && row["file"] == "user_jvm_args.txt" && row["editable"] == false));
    assert!(!dir.join("fixture.pid").exists(), "only the version branch of the fixture may run");
    assert!(harness.runs("jvm-ui").await.as_array().unwrap().is_empty());
    harness.close().await;
    let reopened = fixture.open().await;
    let durable = reopened.json(Method::GET, path, None, 200).await;
    assert_eq!(durable["revision"], imported["revision"]);
    assert_eq!(durable["xmx"], "8G");
    reopened.close().await;
}

fn assert_reaped(pid: u32) {
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "owned child {pid} was not reaped"
    );
}
fn identity(pid: u32) -> String {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    format!("{}:{pid}:{}", boot.trim(), fields[19])
}

#[tokio::test]
async fn authentication_and_csrf_fail_closed_on_every_api() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let routes = [
        (Method::GET, "/api/instances"),
        (Method::POST, "/api/instances"),
        (Method::GET, "/api/instances/a"),
        (Method::DELETE, "/api/instances/a"),
        (Method::PATCH, "/api/instances/a"),
        (Method::PUT, "/api/instances/a/icon"),
        (Method::GET, "/api/instances/a/preflight"),
        (Method::GET, "/api/instances/a/runs"),
        (Method::POST, "/api/instances/a/start"),
        (Method::POST, "/api/instances/a/stop"),
        (Method::POST, "/api/instances/a/recover"),
    ];
    for (method, path) in routes {
        check(h.raw(method.clone(), path), 401).await;
        check(
            h.raw(method.clone(), path)
                .header("X-Auth-Sub", ACTOR)
                .header("X-Auth-Role", "admin")
                .header("Origin", ORIGIN)
                .header("X-MCS-Request", "1"),
            401,
        )
        .await;
        for (cookie, expected) in [
            ("expired", 401),
            ("broken", 503),
            ("malformed", 401),
        ] {
            check(
                h.raw(method.clone(), path)
                    .header("Cookie", format!("mcs_session={cookie}"))
                    .header("Origin", ORIGIN)
                    .header("X-MCS-Request", "1")
                    .header("X-Auth-Role", "admin"),
                expected,
            )
            .await;
        }
        if method != Method::GET {
            for (origin, marker) in [
                (None, None),
                (Some(ORIGIN), None),
                (None, Some("1")),
                (Some("http://evil.test"), Some("1")),
                (Some(ORIGIN), Some("0")),
            ] {
                let mut req = h
                    .raw(method.clone(), path)
                    .header("Cookie", "mcs_session=admin");
                if let Some(value) = origin {
                    req = req.header("Origin", value);
                }
                if let Some(value) = marker {
                    req = req.header("X-MCS-Request", value);
                }
                check(req, 403).await;
            }
        }
    }
    assert_eq!(
        h.json(Method::GET, "/api/instances", None, 200).await,
        json!([])
    );
    h.close().await;
}

#[tokio::test]
async fn registration_validation_and_reopen_persistence() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let registration = fixture.registration("alpha");
    let registered = h.register(registration.clone()).await;
    assert_eq!(registered["metadata"]["state"], "stopped");
    assert_eq!(
        registered["metadata"]["launch_spec"]["java_path"],
        json!(fixture.java)
    );
    assert_eq!(h.detail("alpha").await, registered);
    assert_eq!(
        h.json(Method::GET, "/api/instances", None, 200).await,
        json!([registered.clone()])
    );
    // Duplicate ID in a different tree, same path under another ID, and nested trees.
    let mut duplicate_id = fixture.registration("other");
    duplicate_id["id"] = json!("alpha");
    h.json(Method::POST, "/api/instances", Some(duplicate_id), 409)
        .await;
    let mut duplicate_path = registration.clone();
    duplicate_path["id"] = json!("alias");
    h.json(Method::POST, "/api/instances", Some(duplicate_path), 409)
        .await;
    let nested = fixture.registration_at(
        "nested",
        &fixture.config.instances_root.join("alpha/nested"),
    );
    h.json(Method::POST, "/api/instances", Some(nested), 409)
        .await;
    let parent = fixture.config.instances_root.join("parent");
    h.register(fixture.registration_at("child", &parent.join("child")))
        .await;
    h.json(
        Method::POST,
        "/api/instances",
        Some(fixture.registration_at("parent", &parent)),
        409,
    )
    .await;

    let mut invalid = fixture.registration("invalid");
    invalid["java_path"] = json!(fixture.java.with_file_name("missing"));
    h.json(Method::POST, "/api/instances", Some(invalid), 400)
        .await;
    fs::write(fixture.java.parent().unwrap().join("invalid"), "").unwrap();
    h.json(
        Method::POST,
        "/api/instances",
        Some(fixture.registration("bad-probe")),
        400,
    )
    .await;
    fs::remove_file(fixture.java.parent().unwrap().join("invalid")).unwrap();
    let outside = fixture._temp.path().join("outside");
    h.json(
        Method::POST,
        "/api/instances",
        Some(fixture.registration_at("outside", &outside)),
        400,
    )
    .await;
    let outside_java = fixture._temp.path().join("outside-java/java");
    fs::create_dir_all(outside_java.parent().unwrap()).unwrap();
    fs::copy(&fixture.java, &outside_java).unwrap();
    let mut invalid = fixture.registration("outside-java");
    invalid["java_path"] = json!(outside_java);
    h.json(Method::POST, "/api/instances", Some(invalid), 400)
        .await;
    let mut invalid = fixture.registration("traversal");
    invalid["entrypoint"]["path"] = json!("../alpha/server.jar");
    h.json(Method::POST, "/api/instances", Some(invalid), 400)
        .await;
    let missing = fixture.registration("missing-jar");
    fs::remove_file(fixture.config.instances_root.join("missing-jar/server.jar")).unwrap();
    h.json(Method::POST, "/api/instances", Some(missing), 400)
        .await;
    // Invalid registrations must not leave partial durable rows.
    assert_eq!(
        h.json(Method::GET, "/api/instances", None, 200)
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
    h.close().await;
    let h = fixture.open().await;
    assert_eq!(h.detail("alpha").await, registered);
    assert_eq!(h.runs("alpha").await, json!([]));
    h.close().await;
}

#[tokio::test]
async fn preflight_concurrent_start_stop_and_shutdown_reap_owned_children() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    h.register(fixture.registration("alpha")).await;
    let dir = fixture.config.instances_root.join("alpha");
    fs::write(dir.join("eula.txt"), "eula=false\n").unwrap();
    let report = h
        .json(Method::GET, "/api/instances/alpha/preflight", None, 200)
        .await;
    assert_eq!(report["passed"], false);
    let rejected = h.action("alpha", "start", 422).await;
    assert_eq!(rejected["error"], "preflight_failed");
    assert_eq!(h.runs("alpha").await, json!([]));
    fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    let a = h.request(Method::POST, "/api/instances/alpha/start").send();
    let b = h.request(Method::POST, "/api/instances/alpha/start").send();
    let (a, b) = tokio::join!(a, b);
    let mut statuses = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    statuses.sort();
    assert_eq!(
        statuses,
        [200, 409],
        "only one concurrent start may own a child"
    );
    let running = h.wait_state("alpha", "running").await;
    let pid = running["metadata"]["pid"].as_u64().unwrap() as u32;
    let runs = h.runs("alpha").await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["actor_sub"], ACTOR);
    assert_eq!(runs[0]["pid"], pid);
    assert!(runs[0]["process_identity"].is_string());
    let stopped = h.action("alpha", "stop", 200).await;
    assert_eq!(stopped["metadata"]["state"], "stopped");
    assert!(stopped["metadata"]["pid"].is_null());
    assert_reaped(pid);
    assert_eq!(
        fs::read_to_string(dir.join("fixture.stopped")).unwrap(),
        "stop\n"
    );
    let runs = h.runs("alpha").await;
    assert_eq!(runs[0]["outcome"], "stopped");
    assert_eq!(runs[0]["exit_code"], 0);
    assert!(runs[0]["ended_at"].is_string());

    h.register(fixture.registration("beta")).await;
    let a = h.action("alpha", "start", 200).await;
    let b = h.action("beta", "start", 200).await;
    let pids = [
        a["metadata"]["pid"].as_u64().unwrap() as u32,
        b["metadata"]["pid"].as_u64().unwrap() as u32,
    ];
    h.app.shutdown().await.unwrap();
    for pid in pids {
        assert_reaped(pid);
    }
    for id in ["alpha", "beta"] {
        assert_eq!(h.detail(id).await["metadata"]["state"], "stopped");
        assert_eq!(h.runs(id).await[0]["exit_code"], 0);
    }
    h.action("alpha", "start", 503).await;
    h.close().await;
}

#[tokio::test]
async fn natural_crash_is_audited_and_requires_explicit_recovery() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    h.register(fixture.registration("crasher")).await;
    let dir = fixture.config.instances_root.join("crasher");
    fs::write(dir.join("crash"), "").unwrap();
    h.action("crasher", "start", 200).await;
    let crashed = h.wait_state("crasher", "crashed").await;
    assert!(crashed["last_error"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));
    assert!(crashed["metadata"]["pid"].is_null());
    let runs = h.runs("crasher").await;
    assert_eq!(runs[0]["actor_sub"], ACTOR);
    assert_eq!(runs[0]["exit_code"], 7);
    assert_eq!(runs[0]["outcome"], "crashed");
    assert!(runs[0]["ended_at"].is_string());
    assert_reaped(runs[0]["pid"].as_u64().unwrap() as u32);
    h.action("crasher", "start", 409).await;
    h.action("crasher", "stop", 409).await;
    h.json(
        Method::POST,
        "/api/instances/crasher/recover",
        Some(json!({"confirm_stopped":false})),
        400,
    )
    .await;
    fs::remove_file(dir.join("crash")).unwrap();
    assert_eq!(
        h.action("crasher", "recover", 200).await["metadata"]["state"],
        "stopped"
    );
    h.action("crasher", "start", 200).await;
    h.action("crasher", "stop", 200).await;
    assert_eq!(h.runs("crasher").await.as_array().unwrap().len(), 2);
    h.close().await;
}

#[tokio::test]
async fn interrupted_records_are_quarantined_without_signalling_historical_pids() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    h.register(fixture.registration("interrupted")).await;
    h.close().await;
    // Simulate a supervisor interruption in SQLite, NOT by killing the test
    // runner. A real live parent PID is the strongest no-signal regression check.
    let store = SqliteStore::open(&fixture.config.database_path)
        .await
        .unwrap();
    let parent_pid: u32 = fs::read_to_string("/proc/self/stat")
        .unwrap()
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut instance: StoredInstance = store.get_instance("interrupted").await.unwrap();
    instance.metadata.state = InstanceState::Running;
    instance.metadata.pid = Some(parent_pid);
    let mut record = RunRecord {
        id: "interrupted-run".into(),
        instance_id: "interrupted".into(),
        actor_sub: ACTOR.into(),
        started_at: "00000000000000000001".into(),
        ended_at: None,
        pid: Some(parent_pid),
        process_identity: Some(identity(parent_pid)),
        outcome: "running".into(),
        error: None,
        exit_code: None,
    };
    store.begin_run(&instance, &record).await.unwrap();
    drop(store);
    let h = fixture.open().await;
    let interrupted = h.detail("interrupted").await;
    assert_eq!(interrupted["metadata"]["state"], "crashed");
    assert_eq!(interrupted["recovery_required"], true);
    assert!(interrupted["metadata"]["pid"].is_null());
    assert!(interrupted["last_error"].is_string());
    let runs = h.runs("interrupted").await;
    assert_eq!(runs[0]["outcome"], "interrupted");
    assert!(runs[0]["ended_at"].is_string());
    h.action("interrupted", "start", 409).await;
    h.action("interrupted", "stop", 409).await;
    // Historical process identity is live even though its cwd is elsewhere.
    h.action("interrupted", "recover", 409).await;
    assert_eq!(
        identity(parent_pid),
        record.process_identity.clone().unwrap()
    );
    record = h.store.list_runs("interrupted", 1).await.unwrap().remove(0);
    record.process_identity = Some("stale-identity".into());
    h.store.save_run(record).await.unwrap();
    // An unrecorded live process in the tree must also block recovery.
    let dir = fixture.config.instances_root.join("interrupted");
    let mut external = tokio::process::Command::new(&fixture.java)
        .arg("server.jar")
        .current_dir(&dir)
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let external_pid = external.id().unwrap();
    h.action("interrupted", "recover", 409).await;
    assert!(
        external.try_wait().unwrap().is_none(),
        "recovery must not kill an unowned child"
    );
    external.kill().await.unwrap();
    external.wait().await.unwrap();
    assert_reaped(external_pid);
    let recovered = h.action("interrupted", "recover", 200).await;
    assert_eq!(recovered["recovery_required"], false);
    assert_eq!(recovered["metadata"]["state"], "stopped");
    assert!(Path::new(&format!("/proc/{parent_pid}")).exists());
    h.action("interrupted", "start", 200).await;
    h.action("interrupted", "stop", 200).await;
    h.close().await;
}

#[tokio::test]
async fn delete_route_removes_records_and_honors_delete_files() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    h.register(fixture.registration("doomed")).await;
    // A real lifecycle gives the instance a durable run to clean up.
    h.action("doomed", "start", 200).await;
    h.action("doomed", "stop", 200).await;
    assert_eq!(h.runs("doomed").await.as_array().unwrap().len(), 1);
    let dir = fixture.config.instances_root.join("doomed");
    assert!(dir.is_dir());

    // Unknown instance -> 404 before any ownership change.
    check(h.request(Method::DELETE, "/api/instances/ghost"), 404).await;

    // A bare DELETE removes the dedicated tree as well as the record.
    let response = h
        .request(Method::DELETE, "/api/instances/doomed")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 204);
    assert!(response.text().await.unwrap().is_empty());
    assert!(!dir.exists());
    check(h.request(Method::GET, "/api/instances/doomed"), 404).await;
    // A second delete is 404, never a fabricated success.
    check(h.request(Method::DELETE, "/api/instances/doomed"), 404).await;

    // delete_files=true removes the directory recursively.
    h.register(fixture.registration("doomed-files")).await;
    let dir = fixture.config.instances_root.join("doomed-files");
    let response = h
        .request(Method::DELETE, "/api/instances/doomed-files?delete_files=true")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 204);
    assert!(!dir.exists());
    // A malformed flag is a client error, never a silent default.
    h.register(fixture.registration("bad-flag")).await;
    h.json(
        Method::DELETE,
        "/api/instances/bad-flag?delete_files=maybe",
        None,
        400,
    )
    .await;
    assert!(fixture.config.instances_root.join("bad-flag").is_dir());
    h.json(Method::DELETE, "/api/instances/bad-flag?delete_files=false", None, 400).await;
    assert!(fixture.config.instances_root.join("bad-flag").is_dir());
    h.close().await;
}

#[tokio::test]
async fn delete_route_refuses_running_and_allows_reaped_crash() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    h.register(fixture.registration("busy")).await;
    h.action("busy", "start", 200).await;
    h.wait_state("busy", "running").await;
    check(h.request(Method::DELETE, "/api/instances/busy"), 409).await;
    // The refused delete leaves the running instance untouched.
    assert_eq!(h.detail("busy").await["metadata"]["state"], "running");
    h.action("busy", "stop", 200).await;
    let response = h
        .request(Method::DELETE, "/api/instances/busy")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 204);

    // A crashed instance whose child is reaped is deletable without recovery.
    h.register(fixture.registration("crashed-delete")).await;
    let dir = fixture.config.instances_root.join("crashed-delete");
    fs::write(dir.join("crash"), "").unwrap();
    h.action("crashed-delete", "start", 200).await;
    h.wait_state("crashed-delete", "crashed").await;
    let response = h
        .request(
            Method::DELETE,
            "/api/instances/crashed-delete?delete_files=true",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 204);
    assert!(!dir.exists());
    h.close().await;
}

#[test]
fn linux_process_inspector_identity_uses_real_kernel_process_identity() {
    let inspector = LinuxProcessInspector;
    let pid = std::process::id();
    assert_eq!(inspector.identity(pid), Some(identity(pid)));
    assert_eq!(inspector.identity(u32::MAX), None);
}

// Fault injection stays at the public repository boundary. All successful
// operations still exercise SQLite, including the cleanup after a failed commit.
struct FailingStore {
    inner: Arc<SqliteStore>,
    fail_begin: std::sync::atomic::AtomicBool,
    fail_running: std::sync::atomic::AtomicBool,
    fail_spawn_terminal: std::sync::atomic::AtomicBool,
    fail_recovered: std::sync::atomic::AtomicBool,
    spawned_pid: std::sync::atomic::AtomicU32,
}
#[async_trait::async_trait]
impl ApplicationStore for FailingStore {
    async fn list_instances(
        &self,
    ) -> Result<Vec<StoredInstance>, mcs_backend::application::StoreError> {
        self.inner.list_instances().await
    }
    async fn get_instance(
        &self,
        id: &str,
    ) -> Result<StoredInstance, mcs_backend::application::StoreError> {
        self.inner.get_instance(id).await
    }
    async fn insert_instance(
        &self,
        instance: StoredInstance,
    ) -> Result<(), mcs_backend::application::StoreError> {
        self.inner.insert_instance(instance).await
    }
    async fn save_instance(
        &self,
        instance: StoredInstance,
    ) -> Result<(), mcs_backend::application::StoreError> {
        if instance.metadata.state == InstanceState::Stopped
            && self
                .fail_recovered
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(mcs_backend::application::StoreError::Unavailable(
                "fixture recovered-state commit failure".into(),
            ));
        }
        self.inner.save_instance(instance).await
    }
    async fn begin_run(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), mcs_backend::application::StoreError> {
        if self
            .fail_begin
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(mcs_backend::application::StoreError::Unavailable(
                "fixture begin_run failure".into(),
            ));
        }
        self.inner.begin_run(instance, run).await
    }
    async fn save_state(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), mcs_backend::application::StoreError> {
        if run.outcome == "spawn_failed"
            && self
                .fail_spawn_terminal
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(mcs_backend::application::StoreError::Unavailable(
                "fixture spawn-failed terminal commit failure".into(),
            ));
        }
        if let Some(pid) = instance.metadata.pid {
            if self
                .fail_running
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.spawned_pid
                    .store(pid, std::sync::atomic::Ordering::SeqCst);
                return Err(mcs_backend::application::StoreError::Unavailable(
                    "fixture running commit failure".into(),
                ));
            }
        }
        self.inner.save_state(instance, run).await
    }
    async fn save_run(&self, run: RunRecord) -> Result<(), mcs_backend::application::StoreError> {
        self.inner.save_run(run).await
    }
    // The operation-storage defaults report the capability as unavailable, so a
    // wrapping fault store must forward them or every short operation fails with
    // 503 before its own fault injection is even reached.
    async fn save_operation(
        &self,
        operation: mcs_backend::application::Operation,
    ) -> Result<(), mcs_backend::application::StoreError> {
        self.inner.save_operation(operation).await
    }
    async fn operation_detail(
        &self,
        instance: &str,
        id: &str,
    ) -> Result<mcs_backend::application::OperationDetail, mcs_backend::application::StoreError> {
        self.inner.operation_detail(instance, id).await
    }
    async fn list_operations(
        &self,
        query: mcs_backend::application::OperationQuery,
    ) -> Result<mcs_backend::application::OperationPage, mcs_backend::application::StoreError> {
        self.inner.list_operations(query).await
    }
    async fn list_runs(
        &self,
        id: &str,
        limit: usize,
    ) -> Result<Vec<RunRecord>, mcs_backend::application::StoreError> {
        self.inner.list_runs(id, limit).await
    }
}

#[tokio::test]
async fn persistence_failures_never_acknowledge_an_untracked_child() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    let fixture = Fixture::new();
    let store = Arc::new(
        SqliteStore::open(&fixture.config.database_path)
            .await
            .unwrap(),
    );
    let failures = Arc::new(FailingStore {
        inner: store.clone(),
        fail_begin: AtomicBool::new(true),
        fail_running: AtomicBool::new(false),
        fail_spawn_terminal: AtomicBool::new(false),
        fail_recovered: AtomicBool::new(false),
        spawned_pid: AtomicU32::new(0),
    });
    let h = fixture.open_repository(store, failures.clone()).await;
    h.register(fixture.registration("durable")).await;
    // No durable intent -> no spawn, no incomplete run, still stopped.
    h.action("durable", "start", 503).await;
    assert!(!fixture
        .config
        .instances_root
        .join("durable/fixture.pid")
        .exists());
    assert_eq!(h.runs("durable").await, json!([]));
    assert_eq!(h.detail("durable").await["metadata"]["state"], "stopped");

    // A failed running-state commit must stop and reap the already spawned
    // child before returning an error, rather than orphan it or return 200.
    failures.fail_running.store(true, Ordering::SeqCst);
    h.action("durable", "start", 503).await;
    let pid = failures.spawned_pid.load(Ordering::SeqCst);
    assert_ne!(pid, 0, "failure must occur after a real child was spawned");
    assert_reaped(pid);
    let stopped = h.detail("durable").await;
    assert_eq!(stopped["metadata"]["state"], "stopped");
    assert!(stopped["metadata"]["pid"].is_null());
    let runs = h.runs("durable").await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["actor_sub"], ACTOR);
    assert_eq!(runs[0]["exit_code"], 0);
    assert!(runs[0]["ended_at"].is_string());
    // A transient repository outage does not permanently wedge the instance.
    h.action("durable", "start", 200).await;
    h.action("durable", "stop", 200).await;
    h.close().await;
}

fn fault_store(inner: Arc<SqliteStore>) -> Arc<FailingStore> {
    Arc::new(FailingStore {
        inner,
        fail_begin: Default::default(),
        fail_running: Default::default(),
        fail_spawn_terminal: Default::default(),
        fail_recovered: Default::default(),
        spawned_pid: Default::default(),
    })
}

#[tokio::test]
async fn spawn_failed_terminal_commit_is_retried_before_new_lifecycle_operations() {
    use std::sync::atomic::Ordering;
    let fixture = Fixture::new();
    let store = Arc::new(
        SqliteStore::open(&fixture.config.database_path)
            .await
            .unwrap(),
    );
    let failures = fault_store(store.clone());
    let h = fixture.open_repository(store, failures.clone()).await;
    h.register(fixture.registration("spawn-failure")).await;
    // A non-executable Java file passes path/preflight checks but fails the real
    // exec syscall, after begin_run has durably stored the starting intent.
    fs::set_permissions(&fixture.java, fs::Permissions::from_mode(0o644)).unwrap();
    failures.fail_spawn_terminal.store(true, Ordering::SeqCst);
    h.action("spawn-failure", "start", 503).await;
    let stale = h.store.get_instance("spawn-failure").await.unwrap();
    assert_eq!(stale.metadata.state, InstanceState::Starting);
    let stale_run = h.store.list_runs("spawn-failure", 10).await.unwrap();
    assert_eq!(stale_run.len(), 1);
    assert_eq!(stale_run[0].outcome, "starting");
    assert!(stale_run[0].ended_at.is_none());
    assert!(!fixture
        .config
        .instances_root
        .join("spawn-failure/fixture.pid")
        .exists());
    // Pending terminal state must not be bypassed, including by a second start.
    h.action("spawn-failure", "start", 503).await;
    h.json(Method::GET, "/api/instances/spawn-failure", None, 503)
        .await;
    fs::set_permissions(&fixture.java, fs::Permissions::from_mode(0o755)).unwrap();
    failures.fail_spawn_terminal.store(false, Ordering::SeqCst);
    let flushed = h.detail("spawn-failure").await;
    assert_eq!(flushed["metadata"]["state"], "stopped");
    assert!(flushed["metadata"]["pid"].is_null());
    assert!(flushed["last_error"].is_string());
    let runs = h.runs("spawn-failure").await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["outcome"], "spawn_failed");
    assert_eq!(runs[0]["actor_sub"], ACTOR);
    assert!(runs[0]["ended_at"].is_string());
    assert!(runs[0]["error"].is_string());
    assert!(runs[0]["pid"].is_null());
    h.action("spawn-failure", "start", 200).await;
    h.action("spawn-failure", "stop", 200).await;
    h.close().await;
    let h = fixture.open().await;
    assert_eq!(
        h.detail("spawn-failure").await["metadata"]["state"],
        "stopped"
    );
    assert_eq!(h.runs("spawn-failure").await.as_array().unwrap().len(), 2);
    h.close().await;
}

#[tokio::test]
async fn recovery_acknowledgement_commit_failure_does_not_split_manager_and_store() {
    use std::sync::atomic::Ordering;
    let fixture = Fixture::new();
    let store = Arc::new(
        SqliteStore::open(&fixture.config.database_path)
            .await
            .unwrap(),
    );
    let failures = fault_store(store.clone());
    let h = fixture.open_repository(store, failures.clone()).await;
    h.register(fixture.registration("recover-failure")).await;
    let crash_file = fixture.config.instances_root.join("recover-failure/crash");
    fs::write(&crash_file, "").unwrap();
    h.action("recover-failure", "start", 200).await;
    h.wait_state("recover-failure", "crashed").await;
    fs::remove_file(crash_file).unwrap();
    failures.fail_recovered.store(true, Ordering::SeqCst);
    h.action("recover-failure", "recover", 503).await;
    assert_eq!(
        h.store
            .get_instance("recover-failure")
            .await
            .unwrap()
            .metadata
            .state,
        InstanceState::Crashed
    );
    // The manager has already acknowledged the crash. Requests must flush that
    // pending acknowledgement, not invoke it twice or start from stale SQLite.
    h.action("recover-failure", "recover", 503).await;
    h.action("recover-failure", "start", 503).await;
    failures.fail_recovered.store(false, Ordering::SeqCst);
    let recovered = h.detail("recover-failure").await;
    assert_eq!(recovered["metadata"]["state"], "stopped");
    assert_eq!(recovered["recovery_required"], false);
    assert!(recovered["metadata"]["pid"].is_null());
    assert_eq!(
        h.store
            .get_instance("recover-failure")
            .await
            .unwrap()
            .metadata
            .state,
        InstanceState::Stopped
    );
    // No second recover call is needed after persistence comes back.
    h.action("recover-failure", "start", 200).await;
    h.action("recover-failure", "stop", 200).await;
    h.close().await;
    let h = fixture.open().await;
    assert_eq!(
        h.detail("recover-failure").await["metadata"]["state"],
        "stopped"
    );
    assert_eq!(h.runs("recover-failure").await.as_array().unwrap().len(), 2);
    h.close().await;
}

#[tokio::test]
async fn different_databases_cannot_supervise_the_same_canonical_instances_root() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let mut second_config = fixture.config.clone();
    second_config.database_path = fixture._temp.path().join("second-state/application.sqlite");
    let second_store = Arc::new(
        SqliteStore::open(&second_config.database_path)
            .await
            .unwrap(),
    );
    let second = Application::initialize_with_inspector(
        second_config.clone(),
        second_store.clone(),
        Arc::new(TestProcessInspector),
    )
    .await;
    assert!(
        matches!(second, Err(AppError::Conflict(_))),
        "a different database must not bypass instance-root ownership"
    );
    // A symlink spelling of the same root must acquire the same canonical lock.
    let alias = fixture._temp.path().join("instance-root-alias");
    std::os::unix::fs::symlink(&fixture.config.instances_root, &alias).unwrap();
    second_config.instances_root = alias;
    let second = Application::initialize_with_inspector(
        second_config.clone(),
        second_store.clone(),
        Arc::new(TestProcessInspector),
    )
    .await;
    assert!(matches!(second, Err(AppError::Conflict(_))));
    h.close().await;
    // Failed initialization must release its database lock; closing the first
    // application must release its root lock, allowing a later supervisor.
    let second = Application::initialize_with_inspector(
        second_config,
        second_store,
        Arc::new(TestProcessInspector),
    )
    .await
    .unwrap();
    second.shutdown().await.unwrap();
}

#[tokio::test]
async fn avatar_requires_auth_and_live_membership_before_cache_access() {
    let fixture = Fixture::new();
    let h = fixture.open().await;
    let id = "avatar-test";
    h.register(fixture.registration(id)).await;
    let path = format!("/api/instances/{id}/players/abcdef01-2345-6789-abcd-ef0123456789/avatar");
    assert_eq!(h.raw(Method::GET, &path).send().await.unwrap().status(), 401);
    let offline = h.request(Method::GET, &path).send().await.unwrap();
    assert_eq!(offline.status(), 404);
    assert_eq!(offline.headers()["cache-control"], "private, no-store");
    let invalid = format!("/api/instances/{id}/players/not-a-uuid/avatar");
    assert_eq!(h.request(Method::GET, &invalid).send().await.unwrap().status(), 400);
    assert!(!fixture.config.instances_root.join(id).join(".mcs/avatars").exists());
    h.close().await;
}

#[path = "support/workspace_snapshot.rs"]
mod workspace_snapshot;
