use super::*;
use crate::mod_enrichment::{HttpTransport, HttpResponse, TransportError};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Semaphore;
use std::time::Duration;

#[path = "tests/platform_fixtures.rs"]
mod platform_fixtures;
#[path = "tests/client_batch.rs"]
mod client_batch;
pub(in crate::api_mods) use platform_fixtures::install_platform_transport;
#[test]
fn client_inventory_does_not_displace_server_diagnosis_at_size_limit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = Directory::operation(temp.path(), operation_dir::DIAGNOSE, true).unwrap().unwrap();
    let baseline = json!({"local_facts":[{"metadata":{"mod_id":"a"}}], "candidates":["a.jar"]});
    let cap = serde_json::to_vec(&baseline).unwrap().len();
    let mut report = baseline.clone();
    report["local_facts"][0]["metadata"]["client_provider_inventory"] = json!({"complete":true,"provided":[]});
    publish_report(&dir, report.clone(), cap * 4).unwrap();
    assert_eq!(dir.read::<Value>(DIAGNOSTIC_REPORT, 4096).unwrap(), Some(report.clone()));
    publish_report(&dir, report.clone(), cap).unwrap();
    assert_eq!(dir.read::<Value>(DIAGNOSTIC_REPORT, 4096).unwrap(), Some(baseline.clone()));
    assert!(publish_report(&dir, report, cap - 1).is_err());
    assert_eq!(dir.read::<Value>(DIAGNOSTIC_REPORT, 4096).unwrap(), Some(baseline));
}

struct Transport {
    requests: AtomicUsize,
    fail_cf: AtomicBool,
    slow: AtomicBool,
    began: Semaphore,
    release: Semaphore,
}

impl Transport {
    fn new() -> Arc<Self> {
        Arc::new(Self { requests: AtomicUsize::new(0), fail_cf: AtomicBool::new(false), slow: AtomicBool::new(false), began: Semaphore::new(0), release: Semaphore::new(0) })
    }
}

#[async_trait]
impl HttpTransport for Transport {
    async fn post_json(&self, url: &str, _headers: &[(String, String)], _body: &Value) -> Result<HttpResponse, TransportError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.began.add_permits(1);
        if self.slow.load(Ordering::SeqCst) { self.release.acquire().await.unwrap().forget(); }
        let is_cf = url.ends_with("/fingerprints/432");
        Ok(HttpResponse { status: if is_cf && self.fail_cf.load(Ordering::SeqCst) { 503 } else { 200 }, headers: Vec::new(),
            body: serde_json::to_vec(&if is_cf { json!({"data":{"exactMatches":[]}}) } else { json!({}) }).unwrap() })
    }
    async fn get(&self, url: &str, _headers: &[(String, String)], _cap: u64) -> Result<HttpResponse, TransportError> {
        if url.contains("/mods/search?") && url.contains("searchFilter=Expanded+Delight") {
            self.requests.fetch_add(1, Ordering::SeqCst);
            return Ok(HttpResponse { status: 200, headers: vec![], body: serde_json::to_vec(&json!({
                "pagination":{"index":0,"resultCount":1,"totalCount":1},"data":[{"gameId":432,"classId":6,"id":620770,"name":"Expanded Delight",
                "slug":"expanded-delight","authors":[{"name":"ianm1647"}],"links":{"sourceUrl":"https://github.com/ianm1647/expandeddelight"}}]})).unwrap() });
        }
        Err(TransportError::Network("unexpected detail or dependency request".into()))
    }
}

async fn fixture() -> (String, Arc<Application>, tempfile::TempDir, Arc<Transport>, ModsContext) {
    let (url, app, _store, temp) = crate::api_mods::tests::http_fixture().await;
    let transport = install_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    (url, app, temp, transport, ctx)
}

// Exercise real sync/diagnosis with deterministic provider responses, never the network.
async fn install_transport(app: &Arc<Application>) -> Arc<Transport> {
    app.config_store().set("fetcher", "curseforge_api_key", crate::config::ConfigValue::String("test-key-not-a-production-secret".into())).await.unwrap();
    let ctx = load_context(app, "inst").await.unwrap();
    let native = &app.mod_operations().native;
    let old = native.cache(&ctx, true).await.unwrap().unwrap();
    let mut config = EnrichmentConfig::new(old.directory.path());
    config.cache_dir = old.directory.path().join("provider-cache");
    config.assets_dir = old.directory.path().join("assets");
    config.max_retries = 0;
    let transport = Transport::new();
    let enrichment = Arc::new(EnrichmentService::new(config).unwrap().with_transport(transport.clone()).with_api_keys(old.keys.clone()));
    native.handles.lock().await.insert("inst".into(), Arc::new(Cache { scanner: old.scanner.clone(), enrichment, keys: old.keys.clone(), directory: old.directory.clone() }));
    transport
}

pub(in crate::api_mods) async fn install_test_transport(app: &Arc<Application>) {
    install_transport(app).await;
}

async fn idle(app: &Arc<Application>) {
    tokio::time::timeout(Duration::from_secs(10), app.mod_operations().tasks.wait_idle()).await.expect("operation must finish");
}

async fn info(base: &str) -> Value {
    reqwest::Client::new().get(format!("{base}/api/instances/inst/mods/information")).header("Cookie", "mcs_session=test").send().await.unwrap().error_for_status().unwrap().json().await.unwrap()
}

#[tokio::test]
async fn platform_diagnostic_rejects_legacy_context_generation_and_inventory_reports() {
    let (base, app, _temp, transport, ctx) = fixture().await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    idle(&app).await;
    let ops = app.mod_operations();
    let task = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(task.status, Status::Succeeded, "{task:?}");
    let original = ops.native.diagnostic(&ctx).await.unwrap().unwrap();
    assert_eq!(original["graph_schema"], 4);
    let requests = transport.requests.load(Ordering::SeqCst);
    let dir = Directory::operation(&ctx.dir, operation_dir::DIAGNOSE, false).unwrap().unwrap();
    for (key, stale) in [
        ("graph_schema", json!(3)), ("graph_schema", json!(2)), ("graph_schema", Value::Null), ("schema", json!(0)),
        ("revision", Value::Null), ("operation_id", json!("")),
        ("instance_generation", json!({"device":0,"inode":0})),
        ("facts_context", json!({})), ("facts_parser_version", json!(0)),
        ("files", json!([])),
    ] {
        let mut report = original.clone(); report[key] = stale;
        dir.write(DIAGNOSTIC_REPORT, &report, REPORT_CAP).unwrap();
        assert!(ops.native.diagnostic(&ctx).await.unwrap().is_none(), "accepted stale {key}");
    }
    let mut legacy = original.clone();
    legacy["graph_schema"] = json!(3);
    legacy["platform_dependencies_complete"] = json!(true);
    legacy["disable_graph"] = json!([{"file":"plain.jar","dependencies":[{"dependency":"curseforge:42","providers":[]}]}]);
    dir.write(DIAGNOSTIC_REPORT, &legacy, REPORT_CAP).unwrap();
    let body = info(&base).await;
    assert!(body["diagnostic"].is_null());
    assert!(body["mods"].as_array().unwrap().iter().all(|row| row["diagnosis"].is_null()
        && row["dependency_relations"]["available"] == false));
    assert_eq!(preview_response(&base).await.status(), reqwest::StatusCode::CONFLICT);
    let mut duplicate = original.clone();
    duplicate["files"][1] = duplicate["files"][0].clone();
    dir.write(DIAGNOSTIC_REPORT, &duplicate, REPORT_CAP).unwrap();
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_none(), "duplicate report inventory");
    let mut wrong_hash = original.clone(); wrong_hash["files"][0]["sha512"] = json!("f".repeat(128));
    dir.write(DIAGNOSTIC_REPORT, &wrong_hash, REPORT_CAP).unwrap();
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_none(), "stale report hashes");
    dir.write(DIAGNOSTIC_REPORT, &original, REPORT_CAP).unwrap();
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_some());
    let mut changed_context = ctx.clone(); changed_context.mc_version = "different".into();
    assert!(ops.native.diagnostic(&changed_context).await.unwrap().is_none());
    assert_eq!(transport.requests.load(Ordering::SeqCst), requests, "report reads must remain local");
    app.shutdown().await.unwrap();
}
#[tokio::test]
async fn mod_upgrade_interlock_denies_both_directions() {
    let (base, app, _temp, _, _) = fixture().await;
    let svc = app.mod_operations().additions.clone();
    let upgrade = app.try_mod_upgrade("inst").unwrap();
    assert!(app.try_mod_upgrade("inst").is_err());
    let unrelated = app.try_mod_upgrade("other-instance").unwrap();
    assert!(svc.reserve_upload_slot("inst").await.is_err());
    let client = reqwest::Client::new();
    for request in [client.post(format!("{base}/api/instances/inst/mods/example.jar.disabled/enable")).json(&json!({"force":true})),
                    client.delete(format!("{base}/api/instances/inst/mods/metadata")),
                    client.post(format!("{base}/api/instances/inst/mods/sync"))] {
        let response = request.header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(response.text().await.unwrap().contains("升级"));
    }
    drop(upgrade);
    let edit = app.mod_edit_lease("inst").await.unwrap();
    assert!(app.try_mod_upgrade("inst").is_err());
    drop(edit);
    let (_, receiving) = svc.reserve_upload_slot("inst").await.unwrap();
    assert!(app.try_mod_upgrade("inst").is_err(), "upload still owns instance after HTTP admission");
    drop(receiving);
    assert!(app.try_mod_upgrade("inst").is_ok());
    drop(unrelated);
}

#[tokio::test]
async fn real_adapter_checks_each_hash_without_requerying_unchanged_files() {
    let (base, app, _temp, transport, ctx) = fixture().await;
    let before = physical_names(&ctx.mods_dir()).unwrap();
    assert_eq!(info(&base).await["mods"], json!([]));
    assert_eq!(transport.requests.load(Ordering::SeqCst), 0, "listing cannot perform metadata network I/O");
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap();
    idle(&app).await;
    let ops = app.mod_operations();
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().status, Status::Succeeded);
    assert_eq!(transport.requests.load(Ordering::SeqCst), 6, "three physical files, both providers each");
    let body = info(&base).await;
    assert_eq!(body["counts"]["synced"], 3);
    assert_eq!(body["counts"]["pending"], 0);
    assert!(body["diagnostic"].is_null());
    assert!(body["mods"].as_array().unwrap().iter().all(|row| row["diagnosis"].is_null()));
    let rows = ops.native.records(&ctx).await.unwrap();
    assert!(rows.iter().all(|row| row.metadata.server_dependencies.is_none()));
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before, "sync must not toggle mods");
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap();
    idle(&app).await;
    assert_eq!(transport.requests.load(Ordering::SeqCst), 6);
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().hashed, 3);
    let row = rows.iter().find(|row| row.file == "plain.jar").unwrap();
    let path = ctx.mods_dir().join(&row.file);
    let mut changed = std::fs::read(&path).unwrap();
    changed.extend_from_slice(b"changed archive comment");
    std::fs::write(path, changed).unwrap();
    assert_eq!(info(&base).await["counts"]["pending"], 1);
    assert_eq!(transport.requests.load(Ordering::SeqCst), 6);
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap();
    idle(&app).await;
    assert_eq!(transport.requests.load(Ordering::SeqCst), 8, "only the changed hash needs both provider lookups");
    assert_eq!(info(&base).await["counts"]["pending"], 0);
}

#[tokio::test]
async fn catalog_project_backfills_homestead_without_promoting_changed_bytes() {
    let (base, app, _temp, transport, ctx) = fixture().await;
    let file = "expandeddelight-0.3.2.jar";
    add_jar(&ctx, file, br#"{"schemaVersion":1,"id":"expandeddelight","version":"0.3.2","name":"Expanded Delight","authors":["ianm1647"],"contact":{"sources":"https://github.com/ianm1647/expandeddelight","issues":"https://github.com/ianm1647/expandeddelight/issues"}}"#, None);
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap(); idle(&app).await;
    // Legacy snapshot: already checked, with neither the new descriptor evidence nor a catalog association.
    let db = rusqlite::Connection::open(ctx.dir.join(".mcs/mod-metadata/index.sqlite3")).unwrap();
    assert_eq!(db.execute("UPDATE mod_file SET parser_version=8, enrichment_json=json_remove(enrichment_json,'$.catalog_projects'), metadata_json=json_remove(metadata_json,'$.declared_title','$.project_links') WHERE path=?1", [file]).unwrap(), 1);
    drop(db);
    let target = |body: Value| body["mods"].as_array().unwrap().iter().find(|m| m["file"] == file).cloned();
    let before = transport.requests.load(Ordering::SeqCst);
    assert_eq!(target(info(&base).await).unwrap()["catalog_projects"], json!([]));
    assert_eq!(before, transport.requests.load(Ordering::SeqCst));
    app.request_mod_operation("inst", Kind::Sync, "backfill").await.unwrap(); idle(&app).await;
    let wanted = json!([{"provider":"curseforge","project_id":"620770"}]);
    let after = transport.requests.load(Ordering::SeqCst);
    let row = target(info(&base).await).unwrap();
    assert_eq!(row["catalog_projects"], wanted);
    for k in ["platforms", "upgrade_projects", "dependencies"] { assert_eq!(row[k], json!([])); }
    let cached = app.mod_operations().native.records(&ctx).await.unwrap().into_iter().find(|r| r.file == file).unwrap();
    assert!(cached.enrichment.file_metadata.is_empty());
    assert_eq!(description_project(&cached, Some("curseforge")).unwrap(), (EnrichProvider::CurseForge,"620770"));
    assert!(description_project(&cached, Some("modrinth")).is_err());
    app.request_mod_operation("inst", Kind::Sync, "cache").await.unwrap(); idle(&app).await;
    assert_eq!(target(info(&base).await).unwrap()["catalog_projects"], wanted);
    assert_eq!(after, transport.requests.load(Ordering::SeqCst));
    add_jar(&ctx, file, br#"{"schemaVersion":1,"id":"expandeddelight","name":"Expanded Delight","version":"different"}"#, None);
    assert!(target(info(&base).await).is_none());
    app.request_mod_operation("inst", Kind::Sync, "replace").await.unwrap(); idle(&app).await;
    assert_eq!(target(info(&base).await).unwrap()["catalog_projects"], json!([]));
}

#[tokio::test]
async fn provider_failure_remains_pending_and_stops_dependent_diagnosis() {
    let (base, app, _temp, transport, ctx) = fixture().await;
    transport.fail_cf.store(true, Ordering::SeqCst);
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    idle(&app).await;
    let ops = app.mod_operations();
    let sync = ops.tasks.current("inst", Kind::Sync).unwrap();
    assert_eq!(sync.status, Status::Failed);
    assert_eq!(sync.failed, 3);
    assert_eq!(ops.tasks.current("inst", Kind::Diagnose).unwrap().status, Status::Failed);
    assert_eq!(info(&base).await["counts"]["pending"], 3);
    assert!(!ctx.dir.join(".mcs/operations/diagnose/report.json").exists());
    transport.fail_cf.store(false, Ordering::SeqCst);
    app.request_mod_operation("inst", Kind::Sync, "retry").await.unwrap();
    idle(&app).await;
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().status, Status::Succeeded);
    assert_eq!(info(&base).await["counts"]["pending"], 0);
}

// Gate the actual Native.save_task spawn_blocking closure, not its async
// caller. This models an unabortable filesystem write without timing sleeps.
pub(super) struct ProgressWriteGate {
    armed: AtomicBool,
    began: Semaphore,
    released: std::sync::Mutex<bool>,
    release: std::sync::Condvar,
    pub(super) writes: std::sync::Mutex<Vec<(String, Status)>>,
}
impl ProgressWriteGate {
    pub(super) fn before_write(&self, view: &View) {
        if view.active() && view.phase == "syncing" && view.completed > 0 && self.armed.swap(false, Ordering::SeqCst) {
            self.began.add_permits(1);
            let mut released = self.released.lock().unwrap();
            while !*released { released = self.release.wait(released).unwrap(); }
        }
    }
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.release.notify_all();
    }
}

async fn wait_for_blocked_progress(ops: &Operations, _transport: &Transport, gate: &ProgressWriteGate) {
    // This is fixture startup (hashing + mock enrichment + durable progress),
    // not a cancellation deadline. Under the complete concurrent suite it can
    // exceed two seconds. Use the same bounded 10s budget as idle(), retain a
    // 2s phase diagnostic, and keep waiting on the SAME write-arrival signal.
    let started = std::time::Instant::now();
    let diagnostic = || format!("task={:?}; mock_requests={}; completed_writes={:?}",
        ops.tasks.current("inst", Kind::Sync), _transport.requests.load(Ordering::SeqCst), gate.writes.lock().unwrap());
    let arrival = gate.began.acquire();
    tokio::pin!(arrival);
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            permit = &mut arrival => permit.unwrap().forget(),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                eprintln!("native write-arrival still pending after 2s: {}", diagnostic());
                assert!(ops.tasks.current("inst", Kind::Sync).is_some_and(|task| task.active()),
                    "native task ended before blocked write: {}", diagnostic());
                arrival.await.unwrap().forget();
            }
        }
    }).await.unwrap_or_else(|error| panic!("native blocked-write arrival timed out: {error}; {}", diagnostic()));
    eprintln!("native blocked-write signal reached after {:?}; {}", started.elapsed(), diagnostic());
}

#[tokio::test]
async fn cancellation_drains_native_blocking_progress_before_terminal_and_lease_release() {
    let (_base, app, _temp, _transport, ctx) = fixture().await;
    let ops = app.mod_operations();
    let gate = Arc::new(ProgressWriteGate {
        armed: AtomicBool::new(true), began: Semaphore::new(0),
        released: std::sync::Mutex::new(false), release: std::sync::Condvar::new(),
        writes: std::sync::Mutex::new(Vec::new()),
    });
    // Ensure even a failed assertion releases the runtime's blocking worker.
    struct Release(Arc<ProgressWriteGate>);
    impl Drop for Release { fn drop(&mut self) { self.0.release(); } }
    let _release = Release(gate.clone());
    *ops.native.progress_write_gate.lock().unwrap() = Some(gate.clone());
    let task = app.request_mod_operation("inst", Kind::Sync, "drain-test").await.unwrap();
    wait_for_blocked_progress(&ops, &_transport, &gate).await;
    ops.tasks.cancel("inst", &task.id).unwrap();
    // The old abort path returned and wrote terminal state while this exact
    // progress write was still paused. Await terminal to distinguish the paths.
    assert!(tokio::time::timeout(Duration::from_millis(50), ops.tasks.wait_idle()).await.is_err(),
        "accepted cancel must wait for the already-started blocking write");
    let current = ops.tasks.current("inst", Kind::Sync).unwrap();
    assert!(current.active());
    assert!(current.cancel_requested);
    assert!(current.finished_ms.is_none());
    assert!(ops.tasks.busy("inst"), "write lease must stay held while progress IO drains");
    assert_eq!(app.request_mod_operation("inst", Kind::Sync, "retry-too-early").await.unwrap().id, task.id);
    let pinned = app.pin_mod_write_instance("inst").await.unwrap();
    assert!(app.mod_metadata_write("inst", &pinned, |_| async { Ok(()) }).await.is_err(),
        "clear/mutation admission must remain blocked until journal IO finishes");
    gate.release();
    idle(&app).await;
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().status, Status::Cancelled);
    assert!(!ops.tasks.busy("inst"));
    let path = ctx.dir.join(".mcs/operations/sync/latest.json");
    let saved: View = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.id, task.id);
    assert_eq!(saved.status, Status::Cancelled);
    let writes = gate.writes.lock().unwrap().clone();
    let terminal = writes.iter().position(|(id, status)| id == &task.id && *status == Status::Cancelled).unwrap();
    assert!(writes[terminal..].iter().all(|(_, status)| !status.active()), "no late progress may overwrite terminal");
    let next = app.request_mod_operation("inst", Kind::Sync, "after-drain").await.unwrap();
    assert_ne!(next.id, task.id);
    idle(&app).await;
    let saved: View = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.id, next.id, "old progress must never overwrite a subsequent operation");
    assert_eq!(saved.status, Status::Succeeded);
    let writes = gate.writes.lock().unwrap();
    let first_next = writes.iter().position(|(id, _)| id == &next.id).unwrap();
    assert!(writes[first_next..].iter().all(|(id, _)| id == &next.id));
}

#[tokio::test]
async fn cancelling_network_work_does_not_publish_a_successful_cache() {
    let (_base, app, _temp, transport, ctx) = fixture().await;
    transport.slow.store(true, Ordering::SeqCst);
    let requested = app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), transport.began.acquire()).await.unwrap().unwrap().forget();
    let ops = app.mod_operations();
    assert!(app.syncing_mod_info("inst"));
    ops.tasks.cancel("inst", &requested.id).unwrap();
    idle(&app).await;
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().status, Status::Cancelled);
    assert!(!app.syncing_mod_info("inst"));
    assert!(ops.native.records(&ctx).await.unwrap().is_empty());
    assert!(!ctx.dir.join(".mcs/mod-metadata/revision.json").exists());
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap().len(), 3);
}

#[tokio::test]
async fn information_exposes_symmetric_readonly_dependency_views_without_network_work() {
    let (base, app, _temp, transport, ctx) = fixture().await;
    add_jar(&ctx, "requester.jar", br#"{"schemaVersion":1,"id":"requester","version":"1","environment":"*","depends":{"library":"*"}}"#, None);
    add_jar(&ctx, "library.jar", br#"{"schemaVersion":1,"id":"library","version":"1","environment":"*"}"#, None);
    let names = physical_names(&ctx.mods_dir()).unwrap();
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    idle(&app).await;
    let requests = transport.requests.load(Ordering::SeqCst);
    let body = info(&base).await;
    let mods = body["mods"].as_array().unwrap();
    let requester = mods.iter().find(|r|r["file"]=="requester.jar").unwrap();
    let library = mods.iter().find(|r|r["file"]=="library.jar").unwrap();
    assert_eq!(requester["dependency_relations"]["available"],true);
    assert_eq!(requester["dependency_relations"]["outgoing_partial"],true);
    let report=Directory::operation(&ctx.dir,operation_dir::DIAGNOSE,false).unwrap().unwrap()
        .read::<Value>(DIAGNOSTIC_REPORT,REPORT_CAP as u64).unwrap().unwrap();
    let facts=report["local_facts"].as_array().unwrap();
    let facts=facts.iter().find(|f|f["file"]=="requester.jar").unwrap();
    assert_eq!(facts["complete"],true);
    assert!(facts.get("dependencies").is_none(), "local dependency declarations are not report evidence");
    assert!(requester["dependency_relations"]["outgoing"].as_array().unwrap().is_empty());
    assert!(library["dependency_relations"]["incoming"].as_array().unwrap().is_empty());
    assert_eq!(requester["compatible"], true);
    assert_eq!(requester["environment"], "both");
    assert_eq!(report["graph_schema"], 4);
    assert_eq!(transport.requests.load(Ordering::SeqCst),requests,"GET cannot fetch or sync dependencies");
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(),names,"display cannot toggle any mod");
    app.shutdown().await.unwrap();
}

fn add_jar(ctx: &ModsContext, name: &str, descriptor: &[u8], icon: Option<&[u8]>) {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(ctx.mods_dir().join(name)).unwrap());
    zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(descriptor).unwrap();
    if let Some(icon) = icon { zip.start_file("icon.png", zip::write::SimpleFileOptions::default()).unwrap(); zip.write_all(icon).unwrap(); }
    zip.finish().unwrap();
}
async fn post(base: &str, path: &str, value: Value) -> reqwest::Response {
    reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap().post(format!("{base}/api/instances/inst/mods{path}")).header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").json(&value).send().await.unwrap()
}

#[tokio::test]
async fn bulk_disable_requires_current_diagnosis_and_records_single_and_batch_logs() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client"}"#, None);
    assert_eq!(post(&base, "/disable-clients", json!({})).await.status(), reqwest::StatusCode::CONFLICT);
    install_platform_transport(&app, &ctx, json!({"client-extra.jar":{"environment":"client_only"}})).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let ops = app.mod_operations();
    let diagnostic = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(diagnostic.status, Status::Succeeded, "{diagnostic:?}");
    assert_eq!(ops.native.diagnostic(&ctx).await.unwrap().unwrap()["candidates"], json!(["client-extra.jar"]));
    assert_eq!(post(&base, "/disable-clients", json!({})).await.status(), reqwest::StatusCode::CONFLICT);
    let preview = preview_body(&base).await;
    let response = post(&base, "/disable-clients", json!({"confirmation_token":preview["confirmation_token"]})).await;
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "bulk_disable response: {}", text);
    assert!(ctx.mods_dir().join("client-extra.jar.disabled").exists());
    assert!(ctx.mods_dir().join("client.jar.client-only-disabled").exists());
    assert!(ctx.mods_dir().join(BRIDGE_COMPANION).exists());
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_none());
    assert_eq!(post(&base, "/disable-clients", json!({})).await.status(), reqwest::StatusCode::CONFLICT);
    idle(&app).await;
    let refreshed = ops.tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(refreshed.status, Status::Succeeded, "{refreshed:?}");
    assert_eq!(post(&base, "/client-extra.jar.disabled/enable", json!({"force":false})).await.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(post(&base, "/client-extra.jar.disabled/enable", json!({"force":true})).await.status(), reqwest::StatusCode::OK);
    assert!(ctx.mods_dir().join("client-extra.jar").exists());
    let events = app.events("inst", 100).await.unwrap();
    assert_eq!(events.iter().filter(|event| event.kind == "mod_disable_clients").count(), 1);
    assert_eq!(events.iter().filter(|event| event.kind == "mod_enable").count(), 1);
    for event in events.iter().filter(|event| matches!(event.kind.as_str(), "mod_disable_clients" | "mod_enable")) {
        assert_eq!(event.details["log_kind"], "scan");
        let log_id = event.log_id.as_ref().unwrap();
        let text = std::fs::read_to_string(
            ctx.dir
                .join(".mcs/operations")
                .join(crate::application::model::operation_log_subdir(log_id))
                .join(format!("{log_id}.log")),
        ).unwrap();
        assert!(text.contains("操作完成")); assert!(text.contains("client-extra.jar"));
    }
}

#[tokio::test]
async fn changed_files_invalidate_diagnosis_before_any_bulk_mutation() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client"}"#, None);
    install_platform_transport(&app, &ctx, json!({"client-extra.jar":{"environment":"client_only"}})).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let preview = preview_body(&base).await;
    let path = ctx.mods_dir().join("client-extra.jar");
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"changed").unwrap();
    assert_eq!(post(&base, "/disable-clients", json!({})).await.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":preview["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(path.exists()); assert!(!ctx.mods_dir().join("client-extra.jar.disabled").exists());
}

#[tokio::test]
async fn metadata_icons_are_instance_scoped_and_authenticated() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    let png = b"\x89PNG\r\n\x1a\nfixture-icon";
    add_jar(&ctx, "iconic.jar", br#"{"schemaVersion":1,"id":"iconic","version":"1","icon":"icon.png"}"#, Some(png));
    app.request_mod_operation("inst", Kind::Sync, "test").await.unwrap(); idle(&app).await;
    let body = info(&base).await;
    let url = body["mods"].as_array().unwrap().iter().find(|row| row["file"] == "iconic.jar").unwrap()["icon_url"].as_str().unwrap();
    assert!(url.starts_with("/api/instances/inst/mod-assets/"));
    let client = reqwest::Client::new();
    assert_eq!(client.get(format!("{base}{url}")).send().await.unwrap().status(), reqwest::StatusCode::UNAUTHORIZED);
    let response = client.get(format!("{base}{url}")).header("Cookie", "mcs_session=test").send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert!(response.headers()["cache-control"].to_str().unwrap().starts_with("private"));
    assert_eq!(response.bytes().await.unwrap().as_ref(), png);
}

#[test]
fn clear_serializes_get_cache_initialization_until_cleanup_finishes() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2)
        .max_blocking_threads(1).enable_all().build().unwrap();
    runtime.block_on(async {
        let (_base, app, _temp, _transport, ctx) = fixture().await;
        let ops = app.mod_operations();
        let old = ops.native.cache(&ctx, false).await.unwrap().unwrap();
        // Occupy the only blocking worker, pausing clear after eviction but
        // before its filesystem removal. GET initialization must wait too.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (started, began) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            let _ = wait.recv();
        });
        began.await.unwrap();
        let clear_ops = ops.clone();
        let clear_ctx = ctx.clone();
        let clear = tokio::spawn(async move { clear_ops.native.clear(&clear_ctx).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if ops.native.handles.try_lock().is_err() { break; }
                tokio::task::yield_now().await;
            }
        }).await.expect("clear must retain the cache lock while cleanup is queued");
        assert!(tokio::time::timeout(Duration::from_millis(30), ops.native.cache(&ctx, false)).await.is_err());
        release.send(()).unwrap();
        blocker.await.unwrap();
        clear.await.unwrap().unwrap();
        assert!(ops.native.cache(&ctx, false).await.unwrap().is_none());
        let fresh = ops.native.cache(&ctx, true).await.unwrap().unwrap();
        assert!(!Arc::ptr_eq(&old, &fresh));
        assert!(ctx.dir.join(".mcs/mod-metadata/index.sqlite3").is_file());
        assert!(fresh.scanner.list_files(&ctx.id).await.unwrap().is_empty());
    });
}

#[tokio::test]
async fn information_rejects_same_size_in_place_changes_with_restored_mtime() {
    use std::io::{Seek, SeekFrom, Write};
    let (base, app, _temp, _transport, ctx) = fixture().await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    idle(&app).await;
    let ops = app.mod_operations();
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_some());
    let path = ctx.mods_dir().join("plain.jar");
    let before = std::fs::metadata(&path).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(b"different").unwrap();
    file.set_times(std::fs::FileTimes::new().set_modified(before.modified().unwrap())).unwrap();
    file.sync_all().unwrap();
    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    #[cfg(unix)] {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino());
        assert_ne!((before.ctime(), before.ctime_nsec()), (after.ctime(), after.ctime_nsec()));
    }
    assert!(ops.native.diagnostic(&ctx).await.unwrap().is_none());
    let body = info(&base).await;
    assert_eq!(body["counts"]["pending"], 1);
    assert!(!body["mods"].as_array().unwrap().iter().any(|row| row["file"] == "plain.jar"));
}

async fn preview_response(base: &str) -> reqwest::Response {
    reqwest::Client::new().get(format!("{base}/api/instances/inst/mods/disable-clients/preview")).header("Cookie", "mcs_session=test").send().await.unwrap()
}
async fn preview_body(base: &str) -> Value {
    let response = preview_response(base).await;
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn preview_is_read_only_and_report_inventory_and_plan_changes_expire_confirmation() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    assert_eq!(preview_response(&base).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(!ctx.dir.join(".mcs/operations/diagnose/report.json").exists());
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client"}"#, None);
    install_platform_transport(&app, &ctx, json!({"client-extra.jar":{"environment":"client_only"}})).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let before = physical_names(&ctx.mods_dir()).unwrap();
    let report_path = ctx.dir.join(".mcs/operations/diagnose/report.json");
    let bytes = std::fs::read(&report_path).unwrap();
    let events = app.events("inst", 100).await.unwrap().len();
    app.mod_operations().native.handles.lock().await.remove("inst");
    let first = preview_body(&base).await;
    assert!(app.mod_operations().native.handles.lock().await.is_empty(), "cold preview must not open/recover the SQLite scanner");
    assert_eq!(first, preview_body(&base).await);
    assert_eq!(std::fs::read(&report_path).unwrap(), bytes);
    assert_eq!(app.events("inst", 100).await.unwrap().len(), events);
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before);
    assert_eq!(post(&base, "/disable-clients", json!({})).await.status(), reqwest::StatusCode::CONFLICT);
    let mut report: Value = serde_json::from_slice(&bytes).unwrap();
    report["operation_id"] = json!("different-report");
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":first["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    let second = preview_body(&base).await;
    report["disable_graph"][0]["dependencies"] = json!([{ "dependency":"clientextra", "providers":["client-extra.jar"] }]);
    std::fs::write(&report_path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":second["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    std::fs::write(&report_path, &bytes).unwrap();
    // Entire inventory, including disabled non-candidates, is bound.
    add_jar(&ctx, "unrelated.jar.disabled", br#"{"schemaVersion":1,"id":"other","version":"1"}"#, None);
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":first["confirmation_token"]})).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(ctx.mods_dir().join("client-extra.jar").exists());
}

#[tokio::test]
async fn explicit_impact_cascades_platform_required_but_not_optional_or_local_aliases() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    // The platform declares this file client-only. Descriptor aliases must not
    // create extra providers or override its explicit platform dependencies.
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client","provides":["shared"]}"#, None);
    add_jar(&ctx, "dependent.jar", br#"{"schemaVersion":1,"id":"dependent","version":"1","depends":{"clientextra":"*"}}"#, None);
    add_jar(&ctx, "recursive.jar", br#"{"schemaVersion":1,"id":"recursive","version":"1","depends":{"dependent":"*"}}"#, None);
    add_jar(&ctx, "optional.jar", br#"{"schemaVersion":1,"id":"optional","version":"1","recommends":{"clientextra":"*"}}"#, None);
    add_jar(&ctx, "alternate.jar", br#"{"schemaVersion":1,"id":"alternate","version":"1","provides":["shared"]}"#, None);
    add_jar(&ctx, "survivor.jar", br#"{"schemaVersion":1,"id":"survivor","version":"1","depends":{"shared":"*"}}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "client-extra.jar":{"environment":"client_only"},
        "dependent.jar":{"dependencies":[{"project_id":"client-extra","dependency_type":"required"}]},
        "recursive.jar":{"dependencies":[{"project_id":"dependent","dependency_type":"required"}]},
        "optional.jar":{"dependencies":[{"project_id":"client-extra","dependency_type":"optional"}]},
        "survivor.jar":{"dependencies":[{"project_id":"alternate","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let request = json!({"action":"disable","file":"client-extra.jar"});
    let response = post(&base, "/impact/preview", request).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let preview: Value = response.json().await.unwrap();
    assert_eq!(preview["cascade_files"], json!(["dependent.jar", "recursive.jar"]));
    let response = post(&base, "/impact/commit", json!({"action":"disable","file":"client-extra.jar",
        "cascade_files":preview["cascade_files"],"confirmation_token":preview["confirmation_token"],"acknowledge_risks":true})).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{}", response.text().await.unwrap());
    for file in ["client-extra.jar", "dependent.jar", "recursive.jar"] { assert!(ctx.mods_dir().join(format!("{file}.disabled")).exists()); }
    for file in ["optional.jar", "alternate.jar", "survivor.jar", BRIDGE_COMPANION] { assert!(ctx.mods_dir().join(file).exists()); }
    let events = app.events("inst", 100).await.unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == "mod_impact_disable").count(), 1);
}

#[tokio::test]
async fn bridge_in_reverse_dependency_chain_refuses_entire_batch() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client"}"#, None);
    add_jar(&ctx, BRIDGE_COMPANION, br#"{"schemaVersion":1,"id":"mcsbridge","version":"1","depends":{"clientextra":"*"}}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "client-extra.jar":{"environment":"client_only"},
        (BRIDGE_COMPANION):{"dependencies":[{"project_id":"client-extra","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let response = post(&base, "/impact/preview", json!({"action":"disable","file":"client-extra.jar"})).await;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(post(&base, "/disable-clients", json!({"confirmation_token":"anything"})).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(ctx.mods_dir().join("client-extra.jar").exists()); assert!(ctx.mods_dir().join(BRIDGE_COMPANION).exists());
}

#[tokio::test]
async fn selected_java_probe_diagnoses_environment_versions_without_game() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    let java = app.get("inst").await.unwrap().metadata.launch_spec.java_path;
    std::fs::write(&java, "#!/bin/sh\n[ \"$1\" = '-Xmx64M' ] && [ \"$2\" = '-version' ] || exit 97\necho 'openjdk version \"21.0.6\"' >&2\n").unwrap();
    add_jar(&ctx, "environment.jar", br#"{"schemaVersion":1,"id":"environment","version":"1","depends":{"java":">=17","minecraft":">=1.20","fabricloader":">=0.15"}}"#, None);
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let body = info(&base).await;
    let row = body["mods"].as_array().unwrap().iter().find(|r| r["file"] == "environment.jar").unwrap();
    assert_eq!(row["dependencies"], json!([]));
}

#[tokio::test]
async fn reverse_dependency_cycle_terminates_and_is_deterministic() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"1","environment":"client"}"#, None);
    add_jar(&ctx, "cycle-a.jar", br#"{"schemaVersion":1,"id":"cyclea","version":"1","depends":{"clientextra":"*","cycleb":"*"}}"#, None);
    add_jar(&ctx, "cycle-b.jar", br#"{"schemaVersion":1,"id":"cycleb","version":"1","depends":{"cyclea":"*"}}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "client-extra.jar":{"environment":"client_only"},
        "cycle-a.jar":{"dependencies":[{"project_id":"client-extra","dependency_type":"required"},{"project_id":"cycle-b","dependency_type":"required"}]},
        "cycle-b.jar":{"dependencies":[{"project_id":"cycle-a","dependency_type":"required"}]}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let request = json!({"action":"disable","file":"client-extra.jar"});
    let response = post(&base, "/impact/preview", request.clone()).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let preview: Value = response.json().await.unwrap();
    assert_eq!(preview["cascade_files"], json!(["cycle-a.jar", "cycle-b.jar"]));
    assert_eq!(preview, post(&base, "/impact/preview", request).await.json::<Value>().await.unwrap());
    let response = post(&base, "/impact/commit", json!({"action":"disable","file":"client-extra.jar",
        "cascade_files":preview["cascade_files"],"confirmation_token":preview["confirmation_token"],"acknowledge_risks":true})).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    for file in ["client-extra.jar", "cycle-a.jar", "cycle-b.jar"] { assert!(ctx.mods_dir().join(format!("{file}.disabled")).exists()); }
}

#[tokio::test]
async fn unknown_platform_dependencies_require_explicit_ack_and_generation_change_expires_token() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "client-extra.jar", br#"{"schemaVersion":1,"id":"clientextra","version":"unparseable","environment":"client"}"#, None);
    add_jar(&ctx, "consumer.jar", br#"{"schemaVersion":1,"id":"consumer","version":"1","depends":{"clientextra":">=1"}}"#, None);
    install_platform_transport(&app, &ctx, json!({
        "client-extra.jar":{"environment":"client_only"},
        "consumer.jar":{"dependencies":null}
    })).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let preview = preview_body(&base).await;
    assert_eq!(preview["requires_ack"], true);
    let unknown = preview["unknown"].as_array().unwrap();
    assert_eq!(unknown.len(), 1);
    assert!(unknown[0].as_str().unwrap().contains("consumer.jar"));
    let token = &preview["confirmation_token"];
    for rejected in [json!({"confirmation_token":token}), json!({"confirmation_token":token,"acknowledge_incomplete":false}),
        json!({"confirmation_token":token,"acknowledge_incomplete":"true"})] {
        assert_eq!(post(&base, "/disable-clients", rejected).await.status(), reqwest::StatusCode::CONFLICT);
        assert!(ctx.mods_dir().join("client-extra.jar").exists());
    }
    let path = ctx.dir.join(".mcs/operations/diagnose/report.json");
    let mut report: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let current = report.clone();
    let confirmed = json!({"confirmation_token":token,"acknowledge_incomplete":true});
    report["instance_generation"]["inode"] = json!(0);
    std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
    assert_eq!(post(&base, "/disable-clients", confirmed.clone()).await.status(), reqwest::StatusCode::CONFLICT);
    assert!(ctx.mods_dir().join("client-extra.jar").exists());
    std::fs::write(&path, serde_json::to_vec(&current).unwrap()).unwrap();
    assert_eq!(post(&base, "/disable-clients", confirmed).await.status(), reqwest::StatusCode::OK);
    assert!(ctx.mods_dir().join("client-extra.jar.disabled").exists());
    assert!(ctx.mods_dir().join("consumer.jar").exists());
    idle(&app).await;
}


// Preserve the actual endpoint as well as the error body: single_mutation may
// return a rejected preview without ever sending the mutation. Task snapshots
// distinguish per-instance admission from process-wide impact capacity errors.
async fn assert_single_write_ok(app: &Arc<Application>, response: reqwest::Response, action: &str) {
    let status = response.status();
    let endpoint = response.url().path().to_owned();
    let ops = app.mod_operations();
    let busy = ops.tasks.busy("inst");
    let sync = ops.tasks.current("inst", Kind::Sync);
    let diagnose = ops.tasks.current("inst", Kind::Diagnose);
    let body = response.text().await.expect("mutation response body must be readable");
    assert_eq!(status, reqwest::StatusCode::OK,
        "action={action}; endpoint={endpoint}; body={body}; busy={busy}; sync={sync:?}; diagnose={diagnose:?}");
}

async fn single_mutation(base: &str, app: &Arc<Application>, file: &str, action: &str, force: bool) -> reqwest::Response {
    idle(app).await;
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap();
    if action == "enable" {
        let mut url = reqwest::Url::parse(base).unwrap();
        {
            let mut segments = url.path_segments_mut().unwrap();
            segments.extend(["api", "instances", "inst", "mods", file, "enable"]);
        }
        return client.post(url).json(&json!({"force":force})).header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").send().await.unwrap();
    }

    // A 202 owns an already-created diagnosis: wait for it, check success, then
    // preview once more. Never hide preparation failure with a tokenless write.
    let preview_body = json!({"action": action, "file": file, "cascade_files": []});
    let mut preview_res = post(base, "/impact/preview", preview_body.clone()).await;
    if preview_res.status() == reqwest::StatusCode::ACCEPTED {
        let preparing: Value = preview_res.json().await.unwrap();
        let task_id = preparing["task"]["id"].as_str().unwrap();
        idle(app).await;
        let task = app.mod_operations().tasks.current("inst", Kind::Diagnose).unwrap();
        assert_eq!(task.id, task_id);
        assert_eq!(task.status, Status::Succeeded, "{task:?}");
        preview_res = post(base, "/impact/preview", preview_body).await;
        assert_ne!(preview_res.status(), reqwest::StatusCode::ACCEPTED, "completed diagnosis must produce a plan");
    }
    if preview_res.status() != reqwest::StatusCode::OK {
        return preview_res;
    }
    let plan: Value = preview_res.json().await.unwrap();
    let token = plan["confirmation_token"].as_str().expect("ready preview must have a token");
    let body = json!({
        "action": action,
        "file": file,
        "cascade_files": [],
        "confirmation_token": token,
        "acknowledge_risks": true
    });

    let mut url = reqwest::Url::parse(base).unwrap();
    {
        let mut segments = url.path_segments_mut().unwrap();
        segments.extend(["api", "instances", "inst", "mods", file]);
        if action != "delete" { segments.push(action); }
    }
    let request = if action == "delete" { client.delete(url).json(&body) } else { client.post(url).json(&body) };
    request.header("Cookie", "mcs_session=test").header("Origin", "http://localhost:3000").header("X-MCS-Request", "1").send().await.unwrap()
}

#[tokio::test]
async fn single_mutations_round_trip_index_state_and_invalidate_diagnosis() {
    let _fixture_guard = mutations::impact::lock_impact_http_fixture().await;
    let (base, app, _temp, _transport, ctx) = fixture().await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let before = app.mod_operations().native.records(&ctx).await.unwrap().into_iter().find(|r| r.file == "plain.jar").unwrap();
    assert!(app.mod_operations().native.diagnostic(&ctx).await.unwrap().is_some());
    let res_dis = single_mutation(&base, &app, "plain.jar", "disable", false).await;
    assert_single_write_ok(&app, res_dis, "disable").await;
    assert!(!ctx.mods_dir().join("plain.jar").exists());
    assert!(ctx.mods_dir().join("plain.jar.disabled").exists());
    assert!(app.mod_operations().native.diagnostic(&ctx).await.unwrap().is_none());
    let state = load_state(&ctx.dir);
    let record = state.get("plain.jar.disabled").unwrap();
    assert_eq!(record.by, "user"); assert_eq!(record.reason, "user");
    assert!(record.detail.is_some()); assert!(record.at_ms.is_some());
    let disabled = app.mod_operations().native.records(&ctx).await.unwrap().into_iter().find(|r| r.file == "plain.jar.disabled").unwrap();
    assert!(!disabled.enabled);
    assert_eq!(disabled.hashes.sha512, before.hashes.sha512);
    assert_eq!(disabled.metadata, before.metadata);
    assert_eq!(serde_json::to_value(&disabled.enrichment).unwrap(), serde_json::to_value(&before.enrichment).unwrap());
    let res_en = single_mutation(&base, &app, "plain.jar.disabled", "enable", false).await;
    assert_single_write_ok(&app, res_en, "enable").await;
    assert!(ctx.mods_dir().join("plain.jar").exists());
    assert!(!load_state(&ctx.dir).contains_key("plain.jar.disabled"));
    let enabled = app.mod_operations().native.records(&ctx).await.unwrap().into_iter().find(|r| r.file == "plain.jar").unwrap();
    assert!(enabled.enabled); assert_eq!(enabled.hashes.sha512, before.hashes.sha512);
    let res_del = single_mutation(&base, &app, "plain.jar", "delete", false).await;
    assert_single_write_ok(&app, res_del, "delete").await;
    assert!(!ctx.mods_dir().join("plain.jar").exists());
}

#[tokio::test]
async fn client_only_descriptor_still_requires_force_independently_of_ignored_dependencies() {
    let _fixture_guard = mutations::impact::lock_impact_http_fixture().await;
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "local-client.jar.disabled", br#"{"schemaVersion":1,"id":"localclient","version":"1","environment":"client","depends":{"minecraft":">=99.0"}}"#, None);
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap();
    idle(&app).await;
    let response = single_mutation(&base, &app, "local-client.jar.disabled", "enable", false).await;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT, "{}", response.text().await.unwrap());
    assert!(ctx.mods_dir().join("local-client.jar.disabled").exists());
    assert!(!ctx.mods_dir().join("local-client.jar").exists());
    idle(&app).await;
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn incompatible_diagnosis_requires_explicit_force_on_current_handler() {
    let (base, app, _temp, _transport, ctx) = fixture().await;
    add_jar(&ctx, "newmod.jar.disabled", br#"{"schemaVersion":1,"id":"newmod","version":"1","depends":{"minecraft":">=99.0"}}"#, None);
    install_platform_transport(&app, &ctx, json!({"newmod.jar.disabled":{"game_versions":["99.0"]}})).await;
    app.request_mod_operation("inst", Kind::Diagnose, "test").await.unwrap(); idle(&app).await;
    let response = single_mutation(&base, &app, "newmod.jar.disabled", "enable", false).await;
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(response.json::<Value>().await.unwrap()["error"], "force_required");
    assert!(ctx.mods_dir().join("newmod.jar.disabled").exists());
    assert_eq!(single_mutation(&base, &app, "newmod.jar.disabled", "enable", true).await.status(), reqwest::StatusCode::OK);
    assert!(ctx.mods_dir().join("newmod.jar").exists());
}

#[tokio::test]
async fn every_single_write_obeys_lifecycle_and_recovery_gate() {
    let _fixture_guard = mutations::impact::lock_impact_http_fixture().await;
    let (base, app, store, _temp) = crate::api_mods::tests::http_fixture().await;
    install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    for (state, recovery) in [(InstanceState::Starting, false), (InstanceState::Running, false), (InstanceState::Stopping, false), (InstanceState::Crashed, true)] {
        let mut stored = store.get_instance("inst").await.unwrap();
        stored.metadata.state = state; stored.recovery_required = recovery;
        store.save_instance(stored).await.unwrap();
        for action in ["enable", "disable", "delete"] {
            let response = single_mutation(&base, &app, "plain.jar", action, true).await;
            assert_eq!(response.status(), reqwest::StatusCode::CONFLICT, "{state:?} {action}");
            let error: Value = response.json().await.unwrap();
            assert_eq!(error["error"], "state_conflict");
            let expected = if recovery { "恢复" } else { "正在运行中" };
            assert!(error["message"].as_str().unwrap().contains(expected), "{state:?} {action}: {error}");
        }
        assert!(ctx.mods_dir().join("plain.jar").exists());
    }
    for state in [InstanceState::Stopped, InstanceState::Crashed] {
        let mut stored = store.get_instance("inst").await.unwrap();
        stored.metadata.state = state; stored.metadata.pid = None; stored.recovery_required = false;
        store.save_instance(stored).await.unwrap();
        // When instance is stopped/crashed, single_mutation previews and commits
        let res_dis = single_mutation(&base, &app, "plain.jar", "disable", false).await;
        assert_eq!(res_dis.status(), reqwest::StatusCode::OK, "res_dis failed: {}", res_dis.text().await.unwrap_or_default());
        let res_en = single_mutation(&base, &app, "plain.jar.disabled", "enable", false).await;
        assert_eq!(res_en.status(), reqwest::StatusCode::OK, "res_en failed: {}", res_en.text().await.unwrap_or_default());
    }
}

#[tokio::test]
async fn current_mutations_protect_bridge_paths_symlinks_and_existing_targets() {
    let _fixture_guard = mutations::impact::lock_impact_http_fixture().await;
    let (base, app, _store, _temp) = crate::api_mods::tests::http_fixture().await;
    install_test_transport(&app).await;
    let ctx = load_context(&app, "inst").await.unwrap();
    let bridge_bytes = std::fs::read(ctx.mods_dir().join(BRIDGE_COMPANION)).unwrap();
    for action in ["enable", "disable", "delete"] {
        let response = single_mutation(&base, &app, BRIDGE_COMPANION, action, true).await;
        assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
        assert_eq!(response.json::<Value>().await.unwrap()["error"], "bridge_protected");
        for file in ["../outside.jar", "sub/evil.jar", "/abs.jar", "a.txt"] {
            assert!(single_mutation(&base, &app, file, action, true).await.status().is_client_error(), "{file} {action}");
        }
    }
    assert_eq!(std::fs::read(ctx.mods_dir().join(BRIDGE_COMPANION)).unwrap(), bridge_bytes);
    let original = std::fs::read(ctx.mods_dir().join("plain.jar")).unwrap();
    std::fs::write(ctx.mods_dir().join("plain.jar.disabled"), b"existing target").unwrap();
    assert_eq!(single_mutation(&base, &app, "plain.jar", "disable", false).await.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(std::fs::read(ctx.mods_dir().join("plain.jar.disabled")).unwrap(), b"existing target");
    assert_eq!(std::fs::read(ctx.mods_dir().join("plain.jar")).unwrap(), original);
    #[cfg(unix)] {
        let outside = ctx.dir.join("outside.jar"); std::fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, ctx.mods_dir().join("evil.jar")).unwrap();
        for action in ["enable", "disable", "delete"] {
            assert!(single_mutation(&base, &app, "evil.jar", action, true).await.status().is_client_error());
        }
        assert_eq!(std::fs::read(outside).unwrap(), b"outside");
        assert!(std::fs::symlink_metadata(ctx.mods_dir().join("evil.jar")).unwrap().file_type().is_symlink());
    }
}

#[tokio::test]
async fn impact_preparation_reuses_created_task_and_unknown_only_requires_ack() {
    let _fixture_guard = mutations::impact::lock_impact_http_fixture().await;
    let (base, app, _temp, transport, ctx) = fixture().await;
    std::fs::write(ctx.mods_dir().join("opaque.jar"), b"not a zip archive").unwrap();
    let before = physical_names(&ctx.mods_dir()).unwrap();
    transport.slow.store(true, Ordering::SeqCst);
    let request = json!({"action":"disable", "file":"plain.jar", "cascade_files":[]});
    let response = post(&base, "/impact/preview", request.clone()).await;
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    let preparing: Value = response.json().await.unwrap();
    let task_id = preparing["task"]["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(5), transport.began.acquire()).await.unwrap().unwrap().forget();
    let repeated = post(&base, "/impact/preview", request.clone()).await;
    assert_eq!(repeated.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(repeated.json::<Value>().await.unwrap()["task"]["id"], task_id);
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before);
    transport.slow.store(false, Ordering::SeqCst);
    transport.release.add_permits(16);
    idle(&app).await;
    let task = app.mod_operations().tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(task.id, task_id);
    assert_eq!(task.status, Status::Succeeded, "{task:?}");
    let response = post(&base, "/impact/preview", request).await;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let plan: Value = response.json().await.unwrap();
    assert!(plan["residual_risks"].as_array().unwrap().is_empty());
    assert!(!plan["unknown"].as_array().unwrap().is_empty(), "{plan}");
    assert_eq!(plan["requires_ack"], true);
    let mut commit = json!({
        "action":"disable", "file":"plain.jar", "cascade_files":[],
        "confirmation_token":plan["confirmation_token"], "acknowledge_risks":false
    });
    let rejected = post(&base, "/plain.jar/disable", commit.clone()).await;
    assert_eq!(rejected.status(), reqwest::StatusCode::CONFLICT);
    let error: Value = rejected.json().await.unwrap();
    assert!(error["message"].as_str().unwrap().contains("确认风险"), "{error}");
    assert_eq!(physical_names(&ctx.mods_dir()).unwrap(), before);
    commit["acknowledge_risks"] = json!(true);
    let accepted = post(&base, "/plain.jar/disable", commit).await;
    assert_eq!(accepted.status(), reqwest::StatusCode::OK);
    let result: Value = accepted.json().await.unwrap();
    assert_eq!(result["changed"], json!(["plain.jar.disabled"]));
    assert_eq!(result["partial"], false);
    let refresh_id = result["refresh_task"]["id"].as_str().unwrap();
    idle(&app).await;
    let refresh = app.mod_operations().tasks.current("inst", Kind::Diagnose).unwrap();
    assert_eq!(refresh.id, refresh_id);
    assert_eq!(refresh.status, Status::Succeeded, "{refresh:?}");
    assert_eq!(std::fs::read(ctx.mods_dir().join("opaque.jar")).unwrap(), b"not a zip archive");
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn additions_cancel_waits_for_shared_native_real_write_drain_without_cancelling_owner() {
    use crate::api_mods::additions::types::TaskStatus;
    let (_base, app, _temp, _transport, ctx) = fixture().await;
    let ops = app.mod_operations();
    let gate = Arc::new(ProgressWriteGate {
        armed: AtomicBool::new(true), began: Semaphore::new(0),
        released: std::sync::Mutex::new(false), release: std::sync::Condvar::new(),
        writes: std::sync::Mutex::new(Vec::new()),
    });
    struct Release(Arc<ProgressWriteGate>);
    impl Drop for Release { fn drop(&mut self) { self.0.release(); } }
    let _release = Release(gate.clone());
    *ops.native.progress_write_gate.lock().unwrap() = Some(gate.clone());
    let native = app.request_mod_operation("inst", Kind::Sync, "manual-owner").await.unwrap();
    wait_for_blocked_progress(&ops, &_transport, &gate).await;
    let (task, admission) = ops.additions.reserve_upload_slot("inst").await.unwrap();
    std::fs::write(admission.staging.as_ref().unwrap().file_path("cancelled.jar"), b"not inspected after cancellation").unwrap();
    ops.additions.launch_upload_inspect(admission, "cancelled.jar".into(), 32, "fixture".into(), "fixture".into(), Some("owner".into()));
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = ops.additions.get_task("inst", &task.id, &ctx.dir).unwrap();
            assert!(current.status.active(), "{current:?}");
            if current.phase == "waiting_mod_scan" { assert!(current.current_file.is_none()); break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    ops.additions.cancel_task("inst", &task.id).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let current = ops.additions.get_task("inst", &task.id, &ctx.dir).unwrap();
            assert!(current.status.active(), "cancel must retain additions lease until native drains");
            if current.phase == "draining_mod_scan" { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let owner = ops.tasks.current("inst", Kind::Sync).unwrap();
    assert_eq!(owner.id, native.id);
    assert!(!owner.cancel_requested);
    assert!(ops.additions.busy("inst"));
    assert!(ops.additions.reserve_upload_slot("inst").await.is_err());
    // Waiting for native work must not hold the lifecycle gate.
    let pinned = tokio::time::timeout(Duration::from_secs(1), app.pin_mod_write_instance("inst")).await.unwrap().unwrap();
    assert!(app.mod_metadata_write("inst", &pinned, |_| async { Ok(()) }).await.is_err());
    gate.release();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let current = ops.additions.get_task("inst", &task.id, &ctx.dir).unwrap();
            if !current.status.active() {
                assert_eq!(current.status, TaskStatus::Cancelled, "{current:?}");
                assert!(current.plan.is_none());
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(!ops.additions.busy("inst"));
    assert_eq!(ops.tasks.current("inst", Kind::Sync).unwrap().status, Status::Succeeded);
    assert!(!ctx.mods_dir().join("cancelled.jar").exists());
    app.shutdown().await.unwrap();
}

mod unified_tests;
