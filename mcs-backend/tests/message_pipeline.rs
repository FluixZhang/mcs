//! Real protocol-1 event socket -> manager-owned capture -> archive -> HTTP/WS.
//! The only launched executable is a temporary shell fixture, never Java/Minecraft.
//! Event fixtures follow mc-bridge/EVENTS.md (not a synthetic `messages` producer).
#![cfg(target_os = "linux")]

use futures_util::FutureExt;
use mcs_backend::{
    api,
    application::{AppError, Application, ApplicationConfig, LinuxProcessInspector, ProcessInspector, SqliteStore},
    auth::{Actor, AuthError, Authenticator},
    bridge::artifact::{BridgeArtifactConfig, BridgeArtifactManager},
    messages,
};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString, fs, io::Write, net::SocketAddr, os::unix::fs::PermissionsExt,
    panic::AssertUnwindSafe, path::{Path, PathBuf}, sync::Arc, time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixStream}, task::JoinHandle,
};

const ORIGIN: &str = "http://messages.test";
const ID: &str = "wire-messages";
const API: &str = "/api/instances/wire-messages/messages";
const UUID: &str = "00000000-0000-0000-0000-000000000001";
const JAVA: &str = r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = '-version' ]; then
    echo 'openjdk version "17.0.12"' >&2
    exit 0
  fi
done
printf '%s\n%s\n' "$MCS_BRIDGE_SOCKET" "$MCS_BRIDGE_RUN_ID" > fixture.endpoint
# A console-looking line must never become a player message.
printf '[Server thread/INFO]: <FakePlayer> not a bridge event\n'
while IFS= read -r line; do
  printf '%s\n' "$line" >> fixture.commands
  if [ "$line" = stop ]; then exit 0; fi
  if [ "$line" = fixture-crash ]; then exit 7; fi
done
exit 0
"#;

// Authorize a fixed test principal; production cookie/origin middleware still runs.
// Online mini-auth verification is covered by stage1_api, not by this fixture.
struct TestAuth;
#[async_trait::async_trait]
impl Authenticator for TestAuth {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
        if session != "message-fixture" { return Err(AuthError::Unauthorized); }
        Ok(Actor { sub: "user:message-fixture".into(), username: "fixture".into() })
    }
}

// Retain actual child identity checks while ignoring unrelated unreadable /proc
// entries on shared CI hosts. This inspector never signals a discovered process.
struct TestInspector;
impl ProcessInspector for TestInspector {
    fn ensure_stopped(&self, directory: &Path) -> Result<(), AppError> {
        for entry in fs::read_dir("/proc").map_err(|_| AppError::Unavailable)? {
            let entry = entry.map_err(|_| AppError::Unavailable)?;
            if entry.file_name().to_string_lossy().parse::<u32>().is_err() { continue; }
            if fs::read_link(entry.path().join("cwd")).is_ok_and(|cwd| cwd.starts_with(directory)) {
                return Err(AppError::Conflict("Fixture directory still has a live process".into()));
            }
        }
        Ok(())
    }
    fn identity(&self, pid: u32) -> Option<String> { LinuxProcessInspector.identity(pid) }
}

// There is intentionally one test in this integration-test executable. Set these
// before constructing its Tokio runtime; never read/write a production CAS/socket.
struct Environment(Vec<(&'static str, Option<OsString>)>);
impl Environment {
    fn temporary(root: &Path) -> Self {
        let mut previous = Vec::new();
        for (key, path) in [
            ("MCS_BRIDGE_RUNTIME_ROOT", root.join("ipc")),
            ("MCS_BRIDGE_ARTIFACT_STORE", root.join("bridge-artifacts")),
        ] {
            previous.push((key, std::env::var_os(key)));
            std::env::set_var(key, path);
        }
        Self(previous)
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, previous) in &self.0 {
            match previous { Some(value) => std::env::set_var(key, value), None => std::env::remove_var(key) }
        }
    }
}

fn seed_artifact(root: &Path) {
    let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    archive.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
    archive.write_all(b"[[mods]]\nmodId = 'mcs_bridge'\nversion = '0.1.14'\n").unwrap();
    let bytes = archive.finish().unwrap().into_inner();
    let jar = root.join("fixture-bridge.jar");
    fs::write(&jar, &bytes).unwrap();
    let manifest = root.join("fixture-manifest.json");
    fs::write(&manifest, serde_json::to_vec(&json!({
        "schema":1,"artifact_id":"message-fixture","bridge_version":"0.1.14","protocol":1,
        "loader":"neoforge","mc_versions":["1.20.4"],"loader_versions":["20.4.237"],
        "java_major":17,"sha256":format!("{:x}", Sha256::digest(&bytes)),
        "size":bytes.len(),"file":"fixture-bridge.jar"
    })).unwrap()).unwrap();
    BridgeArtifactManager::new(BridgeArtifactConfig::new(root.join("bridge-artifacts")))
        .unwrap().import(&manifest, &jar).unwrap();
}

struct Harness {
    app: Arc<Application>,
    directory: PathBuf,
    address: SocketAddr,
    client: Client,
    server: JoinHandle<()>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}
impl Harness {
    async fn open(config: ApplicationConfig) -> Self {
        let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
        let app = Application::initialize_with_inspector(config.clone(), store, Arc::new(TestInspector)).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // Match web.rs composition: feature routers are not nested in api::router.
        let routes = api::router(app.clone(), Arc::new(TestAuth), ORIGIN.into())
            .merge(mcs_backend::api_messages::router(app.clone(), Arc::new(TestAuth), ORIGIN.into()));
        let (shutdown, done) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes).with_graceful_shutdown(async { let _ = done.await; }).await.unwrap();
        });
        Self {
            directory: config.instances_root.join(ID), app, address,
            client: Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap(),
            server, shutdown: Some(shutdown),
        }
    }
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, format!("http://{}{path}", self.address))
            .header("Cookie", "auth_session=message-fixture")
            .header("Origin", ORIGIN).header("X-MCS-Request", "1")
    }
    async fn json(&self, method: Method, path: &str, input: Option<Value>, status: u16) -> Value {
        let mut request = self.request(method.clone(), path);
        if let Some(input) = input { request = request.json(&input); }
        let response = request.send().await.unwrap();
        let actual = response.status().as_u16();
        let body = response.text().await.unwrap();
        assert_eq!(actual, status, "{method} {path}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn start(&self, events: bool) -> (BufReader<UnixStream>, String, u32) {
        let _ = fs::remove_file(self.directory.join("fixture.endpoint"));
        let instance = self.app.start(ID, "user:message-fixture").await.unwrap();
        let pid = instance.metadata.pid.unwrap();
        let endpoint = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = fs::read_to_string(self.directory.join("fixture.endpoint")) {
                    let parts: Vec<_> = text.lines().collect();
                    if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() { break text; }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("dummy child did not publish its owned bridge endpoint");
        let parts: Vec<_> = endpoint.lines().collect();
        let mut wire = BufReader::new(UnixStream::connect(parts[0]).await.unwrap());
        let mut capabilities = vec!["telemetry", "command", "complete"];
        if events { capabilities.extend(["events", "event_chat", "event_server_chat", "event_player_join", "event_player_leave", "event_player_death", "event_player_advancement"]); }
        capabilities.push("fixture_future_feature");
        send(&mut wire, json!({"type":"hello","protocol":1,"run_id":parts[1],
            "mc_version":"1.20.4","loader":"neoforge","loader_version":"20.4.237",
            "bridge_version":"0.1.14","capabilities":capabilities})).await;
        let mut ack = String::new();
        tokio::time::timeout(Duration::from_secs(3), wire.read_line(&mut ack)).await.unwrap().unwrap();
        let ack: Value = serde_json::from_str(&ack).unwrap();
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["run_id"], parts[1]);
        let status = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = self.app.message_status(ID).await.unwrap();
                if status["connected"] == true { break status; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(status["supported"], events);
        assert_eq!(status["event_capabilities"]["server_chat"], events);
        assert_eq!(status["can_send"], events);
        let run = status["run_id"].as_str().expect("capture must use the process run-log id").to_owned();
        assert!(mcs_backend::instance::valid_run_log_id(&run));
        (wire, run, pid)
    }
    async fn stop(&self, pid: u32) {
        self.app.stop(ID).await.unwrap();
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "dummy child must be reaped");
    }
    async fn close(mut self) {
        self.app.shutdown().await.unwrap();
        let _ = self.shutdown.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(5), &mut self.server).await.unwrap().unwrap();
    }
    async fn wait_archive(&self, run: &str, bridge_count: usize) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let view = self.json(Method::GET, &format!("{API}?run_id={run}"), None, 200).await;
                let disk_matches = messages::read_run(&self.directory, run, 0, 100)
                    .is_ok_and(|disk| serde_json::to_value(disk).unwrap() == view["batches"]);
                if game_messages(&view).len() == bridge_count && disk_matches { break view; }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }).await.expect("bridge events did not reach history API")
    }
}

async fn send(wire: &mut BufReader<UnixStream>, frame: Value) {
    wire.get_mut().write_all(format!("{frame}\n").as_bytes()).await.unwrap();
}
fn event(kind: &str, time: u64) -> Value {
    json!({"type":"event","event":kind,"timestamp":time,"player":{"uuid":UUID,"name":"Alex"}})
}
fn game_messages(view: &Value) -> Vec<Value> {
    view["batches"].as_array().unwrap().iter()
        .flat_map(|batch| batch["messages"].as_array().unwrap())
        .cloned().collect()
}

// Small receive-only WebSocket client, avoiding a new package dependency. Both
// HTTP upgrade and actual JSON text frames traverse the real TCP API listener.
struct Live(BufReader<TcpStream>);
impl Live {
    async fn connect(h: &Harness, after: u64, run: Option<&str>) -> Self {
        let mut socket = BufReader::new(TcpStream::connect(h.address).await.unwrap());
        let selected = run.map(|run| format!("&run_id={run}")).unwrap_or_default();
        socket.get_mut().write_all(format!(
            "GET {API}/ws?after={after}{selected} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nCookie: auth_session=message-fixture\r\nOrigin: {ORIGIN}\r\n\r\n", h.address
        ).as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                headers.push_str(&line);
                assert!(headers.len() < 16384);
                if line == "\r\n" { break; }
            }
            assert!(headers.starts_with("HTTP/1.1 101"), "{headers}");
            assert!(headers.to_ascii_lowercase().contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="));
        }).await.unwrap();
        Self(socket)
    }
    async fn next(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            let first = self.0.read_u8().await.unwrap();
            let second = self.0.read_u8().await.unwrap();
            assert_eq!(first, 0x81, "expected one complete text frame");
            assert_eq!(second & 0x80, 0, "server frames must not be masked");
            let length = match second & 0x7f {
                126 => self.0.read_u16().await.unwrap() as u64,
                127 => self.0.read_u64().await.unwrap(),
                length => length as u64,
            };
            assert!(length <= 1024 * 1024);
            let mut bytes = vec![0; length as usize];
            self.0.read_exact(&mut bytes).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }).await.expect("message WebSocket stalled")
    }
}

#[test]
fn bridge_event_wire_persists_and_streams_and_say_reaches_the_owned_dummy_child() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let _environment = Environment::temporary(&root);
    seed_artifact(&root);
    let config = ApplicationConfig {
        database_path: root.join("state/application.sqlite"), instances_root: root.join("instances"),
        java_roots: vec![root.join("runtimes")],
    };
    let java = root.join("runtimes/mock/bin/java");
    fs::create_dir_all(java.parent().unwrap()).unwrap();
    fs::write(&java, JAVA).unwrap();
    fs::set_permissions(&java, fs::Permissions::from_mode(0o700)).unwrap();
    let directory = config.instances_root.join(ID);
    let args = "libraries/net/neoforged/neoforge/20.4.237/unix_args.txt";
    fs::create_dir_all(directory.join(args).parent().unwrap()).unwrap();
    fs::write(directory.join(args), "").unwrap();
    fs::write(directory.join("eula.txt"), "eula=true\n").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    fs::write(directory.join("server.properties"), format!("server-port={port}\n")).unwrap();

    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let h = Harness::open(config.clone()).await;
        h.app.register(serde_json::from_value(json!({"id":ID,"name":"Message fixture","mc_version":"1.20.4",
            "loader":"neoforge","instance_dir":directory,"java_path":java,
            "entrypoint":{"kind":"args_file","path":args},"min_memory_mb":128,"max_memory_mb":256})).unwrap()).await.unwrap();
        h.app.install_bridge(ID).await.unwrap();
        let outcome = AssertUnwindSafe(exercise(&h)).catch_unwind().await;
        h.close().await;
        if let Err(panic) = outcome { std::panic::resume_unwind(panic); }

        // Reopen SQLite and the supervisor, not just a second reader in one process.
        let reopened = Harness::open(config).await;
        let outcome = AssertUnwindSafe(async {
            let history = reopened.json(Method::GET, &format!("{API}/runs"), None, 200).await;
            assert_eq!(history["runs"].as_array().unwrap().len(), 1);
            let old_run = history["runs"][0]["run_id"].as_str().unwrap().to_owned();
            let previous = reopened.wait_archive(&old_run, 7).await;
            assert_eq!(previous["status"]["connected"], false);
            assert_eq!(game_messages(&previous)[0]["text"], "hello <b>世界</b> 🧱");
            assert_eq!(reopened.json(Method::GET, &format!("{API}/config"), None, 200).await["retention_runs"], 2);

            // A compatible old bridge still handles telemetry but cannot claim event support.
            let (mut old_peer, new_run, pid) = reopened.start(false).await;
            assert_ne!(new_run, old_run);
            reopened.json(Method::POST, API, Some(json!({"message":"unsupported"})), 409).await;
            reopened.app.send_console_command(ID, "list").await.unwrap();
            send(&mut old_peer, json!({"type":"telemetry","timestamp":9000,"players":[]})).await;
            tokio::time::timeout(Duration::from_secs(3), async {
                while reopened.app.bridge_telemetry(ID).await.unwrap().is_none() { tokio::task::yield_now().await; }
            }).await.unwrap();
            let empty = reopened.json(Method::GET, API, None, 200).await;
            assert_eq!(empty["run_id"], new_run);
            assert!(game_messages(&empty).is_empty(), "new run must not inherit the prior run's chat");
            assert_eq!(empty["status"]["supported"], false);
            assert_eq!(reopened.wait_archive(&old_run, 7).await["batches"], previous["batches"]);
            reopened.json(Method::DELETE, &format!("{API}/runs/{new_run}"), None, 409).await;
            let deleted = reopened.request(Method::DELETE, &format!("{API}/runs/{old_run}")).send().await.unwrap();
            assert_eq!(deleted.status(), 204);
            assert!(deleted.bytes().await.unwrap().is_empty());
            reopened.json(Method::GET, &format!("{API}?run_id={old_run}"), None, 404).await;
            assert!(reopened.directory.join(format!(".mcs/runs/{old_run}.log")).is_file());
            assert!(reopened.directory.join(format!(".mcs/messages/runs/{new_run}.jsonl")).is_file());
            reopened.stop(pid).await;
            let commands = fs::read_to_string(reopened.directory.join("fixture.commands")).unwrap();
            assert!(commands.lines().any(|line| line == "list"));
            assert!(!commands.lines().any(|line| line == "say unsupported"));
            drop(old_peer);
            let remaining = reopened.json(Method::GET, &format!("{API}/runs"), None, 200).await;
            assert_eq!(remaining["runs"].as_array().unwrap().len(), 1);
            assert_eq!(remaining["runs"][0]["run_id"], new_run);

            // An unsolicited nonzero child exit uses the same visibility barrier,
            // without a stop caller to flush messages on its behalf.
            let (mut peer, crashed_run, _) = reopened.start(true).await;
            send(&mut peer, event("player_leave", 12345)).await;
            drop(peer);
            reopened.app.send_console_command(ID, "fixture-crash").await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while reopened.app.get(ID).await.unwrap().metadata.state != mcs_backend::instance::InstanceState::Crashed {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            let crashed = reopened.json(Method::GET, API, None, 200).await;
            assert_eq!(crashed["run_id"], crashed_run);
            assert!(crashed["status"]["run_id"].is_null());
            assert_eq!(game_messages(&crashed).len(), 1);
            assert_eq!(game_messages(&crashed)[0]["timestamp_ms"], 12345);
        }).catch_unwind().await;
        reopened.close().await;
        if let Err(panic) = outcome { std::panic::resume_unwind(panic); }
    });
}

async fn exercise(h: &Harness) {
    assert_eq!(h.client.get(format!("http://{}{API}", h.address)).send().await.unwrap().status(), 401);
    assert_eq!(h.client.post(format!("http://{}{API}", h.address)).header("Cookie", "auth_session=message-fixture")
        .json(&json!({"message":"not authorized by origin"})).send().await.unwrap().status(), 403);
    let configuration = json!({"retention_runs":2,"max_total_bytes":4*1024*1024,"batch_interval_ms":100});
    assert_eq!(h.json(Method::PUT, &format!("{API}/config"), Some(configuration.clone()), 200).await["effective"], "next_run");
    h.json(Method::POST, API, Some(json!({"message":"stopped"})), 409).await;
    for query in ["limit=0", "limit=101", "run_id=..%2Fescape", "after=-1"] {
        assert_eq!(h.request(Method::GET, &format!("{API}?{query}")).send().await.unwrap().status(), 400);
    }
    let (mut wire, run, pid) = h.start(true).await;
    let mut live = Live::connect(h, 0, None).await;
    let initial = live.next().await;
    assert_eq!(initial["type"], "snapshot");
    assert_eq!(initial["run_id"], run);
    assert!(game_messages(&initial).is_empty(), "stdout text must not become chat");

    // Verify actual bytes received by the owned child, not merely HTTP acceptance.
    for message in ["hello from HTTP", "/stop"] {
        assert_eq!(h.json(Method::POST, API, Some(json!({"message":message})), 200).await["accepted"], true);
    }
    for message in ["", "  ", "hello\nstop", "hello\rstop", "hello\0stop"] {
        h.json(Method::POST, API, Some(json!({"message":message})), 400).await;
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if fs::read_to_string(h.directory.join("fixture.commands")).is_ok_and(|s| s.lines().count() >= 2) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(fs::read_to_string(h.directory.join("fixture.commands")).unwrap(), "say hello from HTTP\nsay /stop\n");
    assert!(game_messages(&h.json(Method::GET, API, None, 200).await).is_empty(), "stdin acceptance is not a bridge-observed player event");

    let mut chat = event("chat", 1730000000000);
    chat["message"] = json!("hello <b>世界</b> 🧱");
    chat["player"]["dimension"] = json!("minecraft:overworld");
    chat["player"]["x"] = json!(1.0);
    let mut death = event("player_death", 1730000000003);
    death["message"] = json!("Alex fell from a high place");
    let mut advancement = event("player_advancement", 1730000000004);
    advancement["advancement_id"] = json!("minecraft:story/mine_stone");
    advancement["title"] = json!("Stone Age");
    advancement["description"] = json!("Mine stone with your new pickaxe");
    let events = vec![chat, event("player_join", 1730000000001), event("player_leave", 1730000000002), death, advancement];
    for frame in &events { send(&mut wire, frame.clone()).await; }
    let streamed = tokio::time::timeout(Duration::from_secs(5), async {
        let mut messages = Vec::new();
        while messages.len() < 5 {
            let frame = live.next().await;
            assert_eq!(frame["run_id"], run);
            messages.extend(game_messages(&frame));
        }
        messages
    }).await.unwrap();
    assert_eq!(streamed.len(), 5);
    let persisted = h.wait_archive(&run, 5).await;
    assert_eq!(streamed, game_messages(&persisted));
    let batches = persisted["batches"].as_array().unwrap();
    for (index, batch) in batches.iter().enumerate() {
        assert_eq!(batch["run_id"], run);
        assert_eq!(batch["sequence"], (index + 1) as u64);
        assert!(batch["messages"].as_array().unwrap().len() <= messages::MAX_BATCH);
    }
    for (index, kind) in ["chat", "join", "leave", "death", "advancement"].iter().enumerate() {
        assert_eq!(streamed[index]["type"], *kind);
        assert_eq!(streamed[index]["timestamp_ms"], 1730000000000u64 + index as u64);
        assert_eq!(streamed[index]["player_uuid"], UUID);
        assert_eq!(streamed[index]["player_name"], "Alex");
        assert_eq!(streamed[index]["details"], events[index]);
    }
    assert_eq!(streamed[0]["text"], "hello <b>世界</b> 🧱");
    assert_eq!(streamed[3]["text"], "Alex fell from a high place");
    assert_eq!(streamed[4]["text"], "Stone Age");
    let disk = messages::read_run(&h.directory, &run, 0, 100).unwrap();
    assert_eq!(serde_json::to_value(disk).unwrap(), persisted["batches"]);
    let archive = fs::read(h.directory.join(format!(".mcs/messages/runs/{run}.jsonl"))).unwrap();
    assert_eq!(archive.last(), Some(&b'\n'));
    let history = h.json(Method::GET, &format!("{API}/runs"), None, 200).await;
    assert_eq!(history["current_run_id"], run);
    assert_eq!(history["runs"][0]["run_id"], run);
    assert_eq!(history["runs"][0]["size_bytes"], archive.len());

    // A fresh WebSocket with a cursor must not replay already received batches.
    let cursor = persisted["next_after"].as_u64().unwrap();
    let mut resumed = Live::connect(h, cursor, Some(&run)).await;
    assert!(game_messages(&resumed.next().await).is_empty());
    let last = json!({"type":"event","event":"chat","source":"server","timestamp":1730000000005u64,"message":"hello from HTTP"});
    send(&mut wire, last.clone()).await;
    let new_messages = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = resumed.next().await;
            let messages = game_messages(&frame);
            if !messages.is_empty() { break messages; }
        }
    }).await.unwrap();
    assert_eq!(new_messages.len(), 1);
    assert_eq!(new_messages[0], json!({"type":"chat","timestamp_ms":1730000000005u64,"source":"server","text":"hello from HTTP","details":last}));
    let final_view = h.wait_archive(&run, 6).await;
    let page = h.json(Method::GET, &format!("{API}?run_id={run}&after={cursor}&limit=1"), None, 200).await;
    assert_eq!(game_messages(&page), new_messages);
    assert!(page["next_after"].as_u64().unwrap() > cursor);
    assert_eq!(final_view["status"]["storage_failed"], false);
    assert_eq!(final_view["status"]["dropped"], 0);
    // EVENTS.md explicitly allows unknown additive protocol-1 frames. They must
    // not kill the session or become message records; subsequent telemetry proves
    // the same socket remains usable, rather than merely checking stale status.
    send(&mut wire, json!({"type":"future_optional_frame","payload":"ignored"})).await;
    send(&mut wire, json!({"type":"telemetry","timestamp":9001,"players":[]})).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if h.app.bridge_telemetry(ID).await.unwrap().is_some_and(|sample| sample.data["timestamp"] == 9001) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("unknown additive frame invalidated an otherwise compatible session");
    assert_eq!(h.wait_archive(&run, 6).await["batches"], final_view["batches"]);
    drop(resumed);
    drop(live);
    // Do not poll the archive or await a realtime notification for the last frame.
    // The successful stop itself must be the barrier for both read paths.
    send(&mut wire, event("player_leave", 1730000000006)).await;
    drop(wire);
    h.stop(pid).await;
    for path in [API.to_string(), format!("{API}?run_id={run}")] {
        let stopped = h.json(Method::GET, &path, None, 200).await;
        assert_eq!(stopped["run_id"], run);
        assert!(stopped["status"]["run_id"].is_null());
        let messages = game_messages(&stopped);
        assert_eq!(messages.len(), 7);
        assert_eq!(messages[6]["timestamp_ms"], 1730000000006u64);
    }
    h.json(Method::POST, API, Some(json!({"message":"stopped again"})), 409).await;
}
