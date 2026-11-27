use super::*;
use crate::auth::AuthError;

fn running_record() -> Record {
    Record {
        owner: "user:test".into(),
        kind: "import".into(),
        created: 0,
        next_seq: 1,
        snapshot: json!({"id": "x", "status": "running", "stage": "queued", "progress": 0, "logs": []}),
        origin: None,
        in_use: false,
        worker_active: true,
    }
}

fn idle_record(id: &str, kind: &str, status: &str, created: u64) -> Record {
    Record {
        owner: "user:test".into(),
        kind: kind.into(),
        created,
        next_seq: 1,
        snapshot: json!({"id": id, "status": status, "stage": "complete", "progress": 100, "logs": []}),
        origin: None,
        in_use: false,
        worker_active: false,
    }
}

#[test]
fn repeated_cancel_and_reopen_never_exhausts_capacity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut jobs: HashMap<String, Record> = HashMap::new();
    // 17 cancel/reopen cycles: each cycle creates one job, then cancels it.
    // Idle tombstones must be swept so the next create is never a 429.
    for cycle in 0..17u64 {
        sweep(&mut jobs, root);
        evict_for_capacity(&mut jobs, root);
        assert!(jobs.len() < MAX_JOBS, "cycle {cycle} would return 429");
        let id = format!("{cycle:040x}");
        private_dir(&root.join(&id)).unwrap();
        jobs.insert(id.clone(), running_record());
        // Worker finishes; client cancels the finished job.
        let record = jobs.get_mut(&id).unwrap();
        record.worker_active = false;
        record.snapshot["status"] = json!("cancelled");
        record.snapshot["stage"] = json!("cancelled");
    }
    // The final sweep leaves no cancelled tombstones behind.
    sweep(&mut jobs, root);
    assert!(jobs.is_empty());
}

#[test]
fn sweep_and_eviction_never_touch_active_jobs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut jobs: HashMap<String, Record> = HashMap::new();
    // A cancelled job whose worker is still writing must survive cleanup.
    let writing = format!("{:040x}", 1);
    private_dir(&root.join(&writing)).unwrap();
    let mut record = idle_record(&writing, "import", "cancelled", 1);
    record.worker_active = true;
    jobs.insert(writing.clone(), record);
    // An in-use import must survive too.
    let in_use = format!("{:040x}", 2);
    private_dir(&root.join(&in_use)).unwrap();
    let mut record = idle_record(&in_use, "import", "succeeded", 2);
    record.in_use = true;
    jobs.insert(in_use.clone(), record);
    // Fill the rest with idle tombstones.
    for index in 3..(MAX_JOBS as u64 + 5) {
        let id = format!("{index:040x}");
        private_dir(&root.join(&id)).unwrap();
        jobs.insert(id.clone(), idle_record(&format!("{index:040x}"), "import", "cancelled", index));
    }
    assert!(jobs.len() > MAX_JOBS);
    sweep(&mut jobs, root);
    evict_for_capacity(&mut jobs, root);
    assert!(jobs.contains_key(&writing), "worker-owned job must survive");
    assert!(jobs.contains_key(&in_use), "in-use job must survive");
    assert!(jobs.len() <= MAX_JOBS);
}

#[test]
fn logs_are_sequenced_and_bounded() {
    let mut record = running_record();
    for index in 0..(MAX_LOGS + 50) {
        push_log(&mut record, "identify", "info", &format!("line {index}"));
    }
    let logs = record.snapshot["logs"].as_array().unwrap();
    assert_eq!(logs.len(), MAX_LOGS);
    assert_eq!(logs.first().unwrap()["seq"], json!(51));
    assert_eq!(logs.last().unwrap()["seq"], json!(MAX_LOGS + 50));
    assert!(logs
        .last()
        .unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("line"));
}

#[test]
fn filename_hint_is_sanitized() {
    assert_eq!(percent_decode("pack%20v2.zip"), "pack v2.zip");
    assert_eq!(percent_decode("bad%zz.zip"), "bad%zz.zip");
}

/// Builds a ZIP with `entries` tiny files so extraction progress can be
/// observed deterministically without depending on wall-clock timing.
fn write_entry_zip(path: &std::path::Path, entries: usize) {
    use std::io::Write as _;
    let file = std::fs::File::create(path).unwrap();
    let mut writer = zip::write::ZipWriter::new(file);
    for index in 0..entries {
        writer
            .start_file(
                format!("mods/mod-{index}.jar"),
                zip::write::FileOptions::<()>::default(),
            )
            .unwrap();
        writer.write_all(b"x").unwrap();
    }
    writer.finish().unwrap();
}

/// Extraction advances `progress_detail.current` while emitting only the
/// semantic start/completion log lines (previously it logged one line per
/// 64 entries).
#[tokio::test]
async fn extraction_progress_uses_few_log_lines() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();
    let snapshot = state
        .create("user:test".into(), "import", json!({"filename": "many.zip"}))
        .unwrap();
    let id = snapshot["id"].as_str().unwrap().to_string();
    let archive = harness._temp.path().join("many.zip");
    let dest = harness._temp.path().join("many-out");
    const ENTRIES: usize = 500;
    write_entry_zip(&archive, ENTRIES);

    // The two semantic lines `analyze` emits around extraction; the
    // extraction worker itself must not append any log line.
    state
        .log(&id, "extraction", 28.0, "Extracting archive into the private inspection directory")
        .unwrap();
    let (entries, bytes) = worker::extract_with_progress(state.clone(), &id, &archive, &dest)
        .await
        .unwrap();
    state
        .log(
            &id,
            "extraction",
            46.0,
            &format!(
                "Archive extracted within the bounded limits ({entries} entries, {})",
                crate::foundation_cache::format_bytes(bytes)
            ),
        )
        .unwrap();

    assert_eq!(entries, ENTRIES);
    assert!(bytes > 0);
    let record = state.owned(&id, "user:test", "import").unwrap();
    let logs = record.snapshot["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 2, "only the start and completion lines are logged");
    let detail = &record.snapshot["progress_detail"];
    assert_eq!(detail["unit"], "entries");
    assert_eq!(detail["current"], ENTRIES as u64);
    assert_eq!(detail["total"], ENTRIES as u64);
    // The task-list projection (and therefore every WS `task` frame) carries
    // the structured detail alongside `progress`.
    let projected = task_snapshot(&record);
    assert_eq!(projected["progress_detail"], *detail);
    assert_eq!(projected["progress"], 46.0);
}

/// Byte progress is streamed into `progress_detail` without appending a log
/// line per chunk; the start/completion lines remain the only log output.
#[tokio::test]
async fn download_progress_updates_detail_without_logs() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();
    let snapshot = state
        .create("user:test".into(), "import", json!({"filename": "pack.zip"}))
        .unwrap();
    let id = snapshot["id"].as_str().unwrap().to_string();
    state
        .log(&id, "download", 8.0, "Downloading the selected provider archive")
        .unwrap();

    let log_count = state.owned(&id, "user:test", "import").unwrap().snapshot["logs"]
        .as_array()
        .unwrap()
        .len();
    let total = 4 * 1024 * 1024u64;
    for current in [1024u64, 256 * 1024, 1024 * 1024, total] {
        state
            .progress_detail(
                &id,
                "download",
                8.0 + 14.0 * (current as f64 / total as f64),
                json!({"current": current, "total": total, "unit": "bytes", "label": "downloading"}),
            )
            .unwrap();
    }

    let after = state.owned(&id, "user:test", "import").unwrap();
    assert_eq!(
        after.snapshot["logs"].as_array().unwrap().len(),
        log_count,
        "streaming byte progress must not append log lines"
    );
    assert_eq!(after.snapshot["progress_detail"]["unit"], "bytes");
    assert_eq!(after.snapshot["progress_detail"]["current"], total);
    assert_eq!(after.snapshot["progress_detail"]["total"], total);
}

#[tokio::test]
async fn stream_broadcasts_log_and_finish_snapshots() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();
    let mut receiver = state.subscribe("user:test");

    // Creating a job announces it with the task-list shape (kind + created).
    let snapshot = state
        .create("user:test".into(), "import", json!({"filename": "pack.zip"}))
        .unwrap();
    let id = snapshot["id"].as_str().unwrap().to_string();
    let event = receiver.try_recv().unwrap();
    assert_eq!(event["type"], "task");
    assert_eq!(event["task"]["id"], id);
    assert_eq!(event["task"]["kind"], "import");
    assert!(event["task"]["created"].as_u64().unwrap() > 0);

    // A log line broadcasts the updated snapshot (stage/progress/logs).
    state.log(&id, "extraction", 46.0, "Archive extracted").unwrap();
    let event = receiver.try_recv().unwrap();
    assert_eq!(event["type"], "task");
    assert_eq!(event["task"]["id"], id);
    assert_eq!(event["task"]["stage"], "extraction");
    assert_eq!(event["task"]["progress"], 46.0);
    assert_eq!(event["task"]["kind"], "import");
    assert_eq!(
        event["task"]["logs"].as_array().unwrap().last().unwrap()["message"],
        "Archive extracted"
    );

    // Completion broadcasts the terminal snapshot with its result.
    state.finish(&id, Ok(json!({"instance": {"metadata": {"id": "done"}}})));
    let event = receiver.try_recv().unwrap();
    assert_eq!(event["type"], "task");
    assert_eq!(event["task"]["status"], "succeeded");
    assert_eq!(event["task"]["progress"], 100);
    assert_eq!(event["task"]["result"]["instance"]["metadata"]["id"], "done");
}

#[tokio::test]
async fn stream_is_actor_scoped() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();
    let mut receiver_a = state.subscribe("user:a");
    let mut receiver_b = state.subscribe("user:b");

    // An event for actor A reaches A's receiver but never B's receiver.
    state.create("user:a".into(), "import", json!({"filename": "a.zip"})).unwrap();
    let event = receiver_a.try_recv().unwrap();
    assert_eq!(event["type"], "task");
    assert_eq!(event["task"]["kind"], "import");
    assert!(
        matches!(receiver_b.try_recv(), Err(broadcast::error::TryRecvError::Empty)),
        "actor B must not receive actor A's jobs"
    );
}

#[test]
fn stream_initial_snapshot_is_newest_first_with_kind() {
    let mut jobs: HashMap<String, Record> = HashMap::new();
    let mut older = idle_record("older", "import", "succeeded", 10);
    older.owner = "user:a".into();
    let mut newer = idle_record("newer", "installation", "running", 20);
    newer.owner = "user:a".into();
    let mut other = idle_record("other", "import", "succeeded", 30);
    other.owner = "user:b".into();
    jobs.insert("older".into(), older);
    jobs.insert("newer".into(), newer);
    jobs.insert("other".into(), other);

    let tasks = task_snapshots(&jobs, "user:a");
    assert_eq!(tasks.len(), 2, "only the calling actor's jobs are listed");
    // Newest first, with the per-id snapshot shape plus kind/created.
    assert_eq!(tasks[0]["id"], "newer");
    assert_eq!(tasks[0]["kind"], "installation");
    assert_eq!(tasks[0]["created"], 20);
    assert!(tasks[0]["logs"].is_array());
    assert_eq!(tasks[1]["id"], "older");
    assert_eq!(tasks[1]["kind"], "import");
    assert_eq!(tasks[1]["created"], 10);
}

#[test]
fn pack_install_defaults_to_post_install_sync_but_accepts_opt_out() {
    let base = json!({"import_id":"import","name":"Pack","instance_id":"pack","agree_eula":true});
    let default: InstallInput = serde_json::from_value(base.clone()).unwrap();
    assert!(default.sync_mod_info);
    let mut opted_out = base;
    opted_out["sync_mod_info"] = json!(false);
    assert!(!serde_json::from_value::<InstallInput>(opted_out).unwrap().sync_mod_info);
}

#[test]
fn base_install_validation_rejects_bad_inputs() {
    let base = |kind: &str, mc: &str, loader: Option<&str>| BaseInstallInput {
        kind: kind.into(),
        mc_version: mc.into(),
        loader_version: loader.map(str::to_string),
        name: "My Server".into(),
        instance_id: "my-server".into(),
        agree_eula: false,
    };

    let (loader, version) = validate_base(&base("vanilla", "1.20.4", None)).unwrap();
    assert_eq!(loader, None);
    assert_eq!(version, None);
    // A stray loader_version is ignored for vanilla.
    assert!(validate_base(&base("vanilla", "1.20.4", Some("1.2.3"))).is_ok());
    let (loader, version) =
        validate_base(&base("neoforge", "1.20.4", Some("20.4.237"))).unwrap();
    assert_eq!(loader, Some(ModLoaderType::NeoForge));
    assert_eq!(version.as_deref(), Some("20.4.237"));

    // A stale picker or a direct client cannot register a 26.1.2 server as 26.1.
    assert!(validate_base(&base("neoforge", "26.1", Some("26.1.2.127"))).is_err());
    assert!(validate_base(&base("neoforge", "26.1.2", Some("26.1.2.127"))).is_ok());
    assert!(validate_base(&base("neoforge", "26.1", Some("26.1.0.19-beta"))).is_ok());
    assert!(validate_base(&base("neoforge", "26.1", Some("26.1.0.0-alpha.15+pre-3"))).is_err());

    // Unknown / unsupported kinds.
    for kind in ["paper", "", "NeoForge", "modded", "quilt"] {
        assert!(
            validate_base(&base(kind, "1.20.4", Some("1.0"))).is_err(),
            "kind {kind} must be rejected"
        );
    }
    // A non-vanilla kind requires a non-empty loader version.
    assert!(validate_base(&base("neoforge", "1.20.4", None)).is_err());
    assert!(validate_base(&base("forge", "1.20.4", Some(""))).is_err());
    assert!(validate_base(&base("fabric", "1.20.4", Some("bad version"))).is_err());
    // Bad mc_version: empty, traversal, illegal chars, too long.
    for mc in ["", "../etc", "1.20.4; rm", &"x".repeat(65)] {
        assert!(validate_base(&base("vanilla", mc, None)).is_err(), "mc {mc} must be rejected");
    }
}

struct NoopInspector;
impl crate::application::ProcessInspector for NoopInspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), crate::application::AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

pub(super) struct BaseHarness {
    pub(super) coordinator: Arc<Coordinator>,
    pub(super) fetcher: Arc<crate::fetcher::MockModpackFetcher>,
    _temp: tempfile::TempDir,
}

pub(super) async fn base_harness() -> BaseHarness {
    use crate::application::{Application, ApplicationConfig, SqliteStore};
    use crate::fetcher::types::VanillaServerMeta;
    use crate::fetcher::MockModpackFetcher;
    use crate::jvm::{
        InMemoryJvmStore, JvmRuntime, JvmSource, JvmVendor, MockJvmDownloader, MockProbe,
        MockReleaseProvider,
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: root.join("instances"),
        java_roots: vec![root.join("java")],
    };
    std::fs::create_dir_all(&config.java_roots[0]).unwrap();
    let java = config.java_roots[0].join("java");
    std::fs::write(
        &java,
        b"#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = -version ]; then echo 'openjdk version \"17.0.10\" 2024-01-16' >&2; exit 0; fi; done\nmkdir -p libraries/net/neoforged/neoforge/20.4.237\nprintf '%s\\n' '-cp fixture' > libraries/net/neoforged/neoforge/20.4.237/unix_args.txt\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let app =
        Application::initialize_with_inspector(config.clone(), store, Arc::new(NoopInspector))
            .await
            .unwrap();

    let jvm_store = Arc::new(InMemoryJvmStore::new());
    jvm_store
        .save(&JvmRuntime {
            id: "system:java-17".into(),
            display_name: "Java 17".into(),
            source: JvmSource::System,
            java_path: java.clone(),
            home_path: config.java_roots[0].clone(),
            major_version: 17,
            full_version: "17.0.10".into(),
            vendor: JvmVendor::EclipseAdoptium,
            architecture: std::env::consts::ARCH.to_string(),
            is_jdk: true,
            detected_at: "now".into(),
        })
        .await
        .unwrap();
    let jvm_probe = Arc::new(MockProbe::new());
    jvm_probe
        .register_mock_output(
            java.clone(),
            "openjdk version \"17.0.10\" 2024-01-16\n".to_string(),
        )
        .await;

    let fetcher = Arc::new(MockModpackFetcher::new());
    fetcher
        .register_vanilla_meta(
            "1.20.4",
            VanillaServerMeta {
                mc_version: "1.20.4".into(),
                download_url: "https://mock.mojang/server.jar".into(),
                sha1: "0123456789abcdef0123456789abcdef01234567".into(),
                size_bytes: Some(100),
            },
        )
        .await;

    let config_store = app.config_store();
    config_store.set("fetcher", "mojang_manifest_url", crate::config::ConfigValue::String("http://127.0.0.1:1/mojang/manifest.json".into())).await.unwrap();
    let coordinator = Arc::new(Coordinator {
        app,
        root: root.join("imports"),
        jobs: Mutex::new(HashMap::new()),
        broadcasts: Mutex::new(HashMap::new()),
        install_gate: Arc::new(Semaphore::new(1)),
        analysis_gate: Arc::new(Semaphore::new(2)),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(500))
            .build()
            .unwrap(),
        fetcher: fetcher.clone(),
        config_store,
        jvm_store,
        jvm_probe,
        jvm_release: Arc::new(MockReleaseProvider::new()),
        jvm_downloader: Arc::new(MockJvmDownloader::new()),
        runtimes_root: root.join("runtimes"),
    });
    BaseHarness { coordinator, fetcher, _temp: temp }
}

async fn wait_for_task(state: &Arc<Coordinator>, id: &str) -> Value {
    for _ in 0..400 {
        let record = state.owned(id, "user:test", "installation").unwrap();
        match record.snapshot.get("status").and_then(Value::as_str) {
            Some("succeeded") => return record.snapshot["result"].clone(),
            Some("failed") => panic!("job failed: {}", record.snapshot["error"]),
            _ => tokio::time::sleep(std::time::Duration::from_millis(25)).await,
        }
    }
    panic!("installation job did not finish in time");
}

async fn wait_gate_free(state: &Arc<Coordinator>) {
    for _ in 0..400 {
        if state.install_gate.available_permits() > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("install gate was never released");
}

#[tokio::test]
async fn pack_upgrade_cannot_replace_an_existing_instance_directory() {
    let harness = base_harness().await;
    let state = &harness.coordinator;
    let existing = state.app.config().instances_root.join("source-pack");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(existing.join("level.dat"), b"original").unwrap();
    let analysis = state.create("user:test".into(), "import", json!({})).unwrap();
    let id = analysis["id"].as_str().unwrap();
    state.mutate(id, |record| record.snapshot["status"] = json!("succeeded")).unwrap();

    let rejected = install(
        State(state.clone()),
        Extension(Actor { sub: "user:test".into(), username: "test".into() }),
        Ok(Json(InstallInput { import_id: id.into(), name: "New pack".into(), instance_id: "source-pack".into(), agree_eula: true, sync_mod_info: false })),
    ).await.unwrap_err();
    assert_eq!(rejected.0, StatusCode::CONFLICT);
    assert_eq!(std::fs::read(existing.join("level.dat")).unwrap(), b"original");
    assert!(!state.jobs.lock().unwrap()[id].in_use, "user can retry with a fresh ID");
}

#[tokio::test]
async fn post_install_sync_runs_only_after_success_and_respects_opt_out() {
    let harness = base_harness().await;
    let state = &harness.coordinator;
    for (instance_id, automatic) in [("auto-sync", true), ("no-sync", false)] {
        let created = state.create("user:test".into(), "installation", json!({})).unwrap();
        let id = created["id"].as_str().unwrap();
        let installed = state.run_base_install(id, base_input("vanilla", None, instance_id), None, None).await.unwrap();
        let request = InstallInput { import_id: "source".into(), name: instance_id.into(), instance_id: instance_id.into(), agree_eula: true, sync_mod_info: automatic };
        state.finish_pack_install(id, &request, Ok(installed)).await;
        assert_eq!(state.jobs.lock().unwrap()[id].snapshot["status"], "succeeded");
        let operations = state.app.mod_operations();
        tokio::time::timeout(std::time::Duration::from_secs(10), operations.tasks.wait_idle()).await.unwrap();
        assert_eq!(operations.tasks.current(instance_id, crate::mod_operations::Kind::Sync).is_some(), automatic);
        let stored = state.app.get(instance_id).await.unwrap();
        let install_events = state.app.events(instance_id, 100).await.unwrap();
        let event = install_events.iter().find(|event| event.kind == "installation").unwrap();
        assert_eq!(event.details["log_kind"], "scan");
        let path = stored.metadata.instance_dir.join(".mcs/operations/install").join(format!("{}.log", event.log_id.as_ref().unwrap()));
        let log = std::fs::read_to_string(path).unwrap();
        assert!(log.contains("Registering the instance durably"));
        assert!(log.contains("实例注册已完成"));
        assert_eq!(stored.metadata.state, crate::instance::InstanceState::Stopped);
        assert!(stored.metadata.pid.is_none());
        if automatic {
            assert!(state.jobs.lock().unwrap()[id].snapshot["mod_info_sync"]["operation_id"].is_string());
            assert_eq!(operations.tasks.current(instance_id, crate::mod_operations::Kind::Sync).unwrap().status, crate::mod_operations::Status::Succeeded);
            assert_eq!(state.app.events(instance_id, 100).await.unwrap().iter().filter(|event| event.kind == "mod_sync").count(), 1);
        } else {
            assert!(!stored.metadata.instance_dir.join(".mcs/mod-metadata").exists());
            assert!(!stored.metadata.instance_dir.join(".mcs/operations/diagnose/report.json").exists());
        }
    }
    let created = state.create("user:test".into(), "installation", json!({})).unwrap();
    let id = created["id"].as_str().unwrap();
    let request = InstallInput { import_id: "source".into(), name: "failed".into(), instance_id: "failed".into(), agree_eula: true, sync_mod_info: true };
    state.finish_pack_install(id, &request, Err("installation failed".into())).await;
    assert_eq!(state.jobs.lock().unwrap()[id].snapshot["status"], "failed");
    assert!(state.app.mod_operations().tasks.current("failed", crate::mod_operations::Kind::Sync).is_none());
}

fn base_input(kind: &str, loader: Option<&str>, instance_id: &str) -> BaseInstallInput {
    BaseInstallInput {
        kind: kind.into(),
        mc_version: "1.20.4".into(),
        loader_version: loader.map(str::to_string),
        name: format!("Base {instance_id}"),
        instance_id: instance_id.into(),
        agree_eula: true,
    }
}

async fn submit(state: &Arc<Coordinator>, input: BaseInstallInput) -> Result<String, ApiError> {
    let (status, Json(snapshot)) = install_base(
        State(state.clone()),
        Extension(Actor { sub: "user:test".into(), username: "test".into() }),
        Ok(Json(input)),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    Ok(snapshot["id"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn base_install_vanilla_and_modded_reach_success_and_register() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();

    // Vanilla base server: real installer pipeline, durable registration.
    let vanilla_id = submit(&state, base_input("vanilla", None, "vanilla-one")).await.unwrap();
    let result = wait_for_task(&state, &vanilla_id).await;
    assert_eq!(result["instance"]["metadata"]["id"], "vanilla-one");
    assert!(state.app.config().instances_root.join("vanilla-one/server.jar").is_file());
    assert!(state.app.config().instances_root.join("vanilla-one/eula.txt").is_file());
    assert!(state.app.get("vanilla-one").await.is_ok());
    wait_gate_free(&state).await;

    // Modded base server (NeoForge 1.20.4).
    let modded_id = submit(&state, base_input("neoforge", Some("20.4.237"), "neoforge-one"))
        .await
        .unwrap();
    let result = wait_for_task(&state, &modded_id).await;
    assert_eq!(result["instance"]["metadata"]["id"], "neoforge-one");
    assert_eq!(result["instance"]["metadata"]["loader"], "neoforge");
    assert_eq!(result["instance"]["metadata"]["mc_version"], "1.20.4");
    assert!(state.app.get("neoforge-one").await.is_ok());
    wait_gate_free(&state).await;

    // A duplicate registered instance_id is rejected with 409.
    let error = submit(&state, base_input("vanilla", None, "vanilla-one")).await.unwrap_err();
    assert_eq!(error.0, StatusCode::CONFLICT);

    // A pre-existing destination directory is rejected with 409 too.
    std::fs::create_dir_all(state.app.config().instances_root.join("reserved-dir")).unwrap();
    let error = submit(&state, base_input("vanilla", None, "reserved-dir")).await.unwrap_err();
    assert_eq!(error.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn base_install_jobs_appear_in_the_task_list() {
    let harness = base_harness().await;
    let state = harness.coordinator.clone();
    let id = submit(&state, base_input("vanilla", None, "listed-one")).await.unwrap();
    wait_for_task(&state, &id).await;

    let Json(tasks) = list_tasks(
        State(state.clone()),
        Extension(Actor { sub: "user:test".into(), username: "test".into() }),
    )
    .await
    .unwrap();
    let tasks = tasks["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], id);
    assert_eq!(tasks[0]["kind"], "installation");
    assert!(tasks[0]["created"].as_u64().unwrap() > 0);
    assert_eq!(tasks[0]["result"]["instance"]["metadata"]["id"], "listed-one");

    // Another actor never sees this job.
    let Json(other) = list_tasks(
        State(state.clone()),
        Extension(Actor { sub: "user:other".into(), username: "other".into() }),
    )
    .await
    .unwrap();
    assert!(other["tasks"].as_array().unwrap().is_empty());
}

struct AlwaysAdmin;
#[async_trait::async_trait]
impl Authenticator for AlwaysAdmin {
    async fn authenticate(&self, session: &str) -> Result<Actor, AuthError> {
        if session == "good" {
            Ok(Actor { sub: "user:test".into(), username: "test".into() })
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}

async fn ok_handler() -> StatusCode {
    StatusCode::OK
}

#[tokio::test]
async fn import_routes_enforce_session_origin_and_csrf() {
    let origin = "https://mcs.example.com".to_string();
    let router = auth::protected_router(
        Router::new().route("/api/imports", post(ok_handler)),
        Arc::new(AlwaysAdmin),
        origin.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();

    let anonymous = client
        .post(format!("{base}/api/imports"))
        .header("origin", &origin)
        .header("x-mcs-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let no_csrf = client
        .post(format!("{base}/api/imports"))
        .header("cookie", "mcs_session=good")
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    let wrong_origin = client
        .post(format!("{base}/api/imports"))
        .header("cookie", "mcs_session=good")
        .header("origin", "https://evil.test")
        .header("x-mcs-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_origin.status(), StatusCode::FORBIDDEN);

    let accepted = client
        .post(format!("{base}/api/imports"))
        .header("cookie", "mcs_session=good")
        .header("origin", &origin)
        .header("x-mcs-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::OK);
}
