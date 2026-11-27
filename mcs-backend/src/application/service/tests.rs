use super::*;
use crate::application::{ApplicationConfig, ProcessInspector, SqliteStore, StoredInstance};
use crate::installer::types::LaunchSpec;
use crate::instance::{InstanceMetadata, InstanceState};
use crate::modpack::ModLoaderType;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

struct NoopInspector;
impl ProcessInspector for NoopInspector {
    fn ensure_stopped(&self, _: &std::path::Path) -> Result<(), AppError> {
        Ok(())
    }
    fn identity(&self, _: u32) -> Option<String> {
        None
    }
}

fn fake_java(root: &std::path::Path) -> PathBuf {
    let java = root.join("java");
    std::fs::write(&java, "#!/bin/sh\necho 'openjdk version \"17.0.12\"' >&2\n").unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    java
}

fn metadata(id: &str, dir: &std::path::Path, java: &std::path::Path) -> InstanceMetadata {
    InstanceMetadata {
        id: id.into(),
        name: id.into(),
        mc_version: "1.20.1".into(),
        loader: Some(ModLoaderType::Forge),
        loader_version: Some("47.3.0".into()),
        instance_dir: dir.to_path_buf(),
        launch_spec: LaunchSpec {
            working_dir: dir.to_path_buf(),
            java_path: java.to_path_buf(),
            jvm_args: vec!["-jar".into(), "server.jar".into()],
            env: HashMap::new(),
        },
        jvm_options: None,
        state: InstanceState::Stopped,
        pid: None,
        modpack_info: None,
        created_at: "1".into(),
        updated_at: "1".into(),
    }
}

/// An application with one stopped Forge instance (`forge-one`) and an empty
/// bridge artifact store, seeded directly so no installer or network runs.
pub(super) async fn application_with_bridge_instance() -> (Arc<Application>, tempfile::TempDir) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let instances_root = root.join("instances");
    let java_root = root.join("java");
    std::fs::create_dir_all(&instances_root).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = fake_java(&java_root);
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances_root.clone(),
        java_roots: vec![java_root],
    };
    let store = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let dir = instances_root.join("forge-one");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    store
        .insert_instance(StoredInstance {
            metadata: metadata("forge-one", &dir, &java),
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
        .await
        .unwrap();
    (app, temp)
}

#[tokio::test]
async fn size_config_bridge_startup_applies_legacy_jar_limit() {
    let temp = tempfile::tempdir().unwrap();
    let config = ApplicationConfig::from_data_root(temp.path()).unwrap();
    let database = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    std::fs::create_dir(temp.path().join("config")).unwrap();
    std::fs::write(temp.path().join("config/overrides.json"),
        br#"{"bridge_artifacts":{"max_jar_bytes":1024,"store_dir":"/ignored"}}"#).unwrap();
    let app = Application::initialize_with_inspector(config, database, Arc::new(NoopInspector)).await.unwrap();
    for (id, size) in [("small", 1024), ("large", 1025)] {
        let manifest = json!({"schema":1,"artifact_id":id,"bridge_version":"1.0","protocol":1,
            "loader":"neoforge","mc_versions":["1.20.4"],"loader_versions":["20.4.237"],
            "java_major":17,"sha256":"0".repeat(64),"size":size,"file":"bridge.jar"});
        std::fs::write(temp.path().join("bridge-artifacts/manifests").join(id), manifest.to_string()).unwrap();
    }
    let listed = app.list_bridge_artifacts().await.unwrap();
    assert_eq!(listed.iter().map(|m| m.artifact_id.as_str()).collect::<Vec<_>>(), ["small"]);
}

#[tokio::test]
async fn unfinished_or_unreadable_mod_publication_blocks_preflight_and_start() {
    for mode in ["unfinished", "malformed", "symlink"] {
        let (app, _temp) = application_with_bridge_instance().await;
        let instance = app.get("forge-one").await.unwrap();
        let storage = instance.metadata.instance_dir.join(".mcs/mod-additions");
        std::fs::create_dir_all(&storage).unwrap();
        let journal = storage.join("commit-journal.json");
        match mode {
            "unfinished" => std::fs::write(&journal, serde_json::to_vec(&serde_json::json!({
                "task_id":"modinstall-1-1", "plan_id":"modplan-1-1", "started_ms":1,
                "finished_ms":null, "in_progress":true, "planned_files":["fixture.jar"],
                "changed_files":[], "failed_files":[], "refresh_error":null
            })).unwrap()).unwrap(),
            "malformed" => std::fs::write(&journal, b"{broken").unwrap(),
            "symlink" => std::os::unix::fs::symlink("missing-journal", &journal).unwrap(),
            _ => unreachable!(),
        }
        assert!(matches!(app.preflight("forge-one").await, Err(AppError::Conflict(_))), "{mode}");
        assert!(matches!(app.start("forge-one", "fixture-actor").await, Err(AppError::Conflict(_))), "{mode}");
        let after = app.get("forge-one").await.unwrap();
        assert_eq!(after.metadata.state, InstanceState::Stopped);
        assert!(after.metadata.pid.is_none());
        assert!(app.runs("forge-one").await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn recovery_accept_requires_current_actor_and_inventory_bound_confirmation() {
    use crate::api_mods::additions::types::RecoveryConfirmRequest;
    let (app, _temp) = application_with_bridge_instance().await;
    let instance = app.get("forge-one").await.unwrap();
    let storage = instance.metadata.instance_dir.join(".mcs/mod-additions");
    std::fs::create_dir_all(&storage).unwrap();
    let journal = storage.join("commit-journal.json");
    std::fs::write(&journal, serde_json::to_vec(&serde_json::json!({
        "task_id":"modinstall-1-1", "plan_id":"modplan-1-1", "started_ms":1,
        "finished_ms":null, "in_progress":true, "planned_files":["fixture.jar"],
        "changed_files":[], "failed_files":[], "refresh_error":null
    })).unwrap()).unwrap();
    let service = app.mod_operations().additions.clone();
    let view = service.get_recovery_status("forge-one", Some("owner")).await.unwrap();
    let token = view.confirm_token.unwrap();
    let expires = view.expires_at_ms.unwrap();
    let request = |action: &str, token: &str, expires_at_ms| RecoveryConfirmRequest {
        action: action.into(), confirm_token: token.into(), expires_at_ms,
    };
    assert!(service.confirm_recovery("forge-one", request("accept", &"0".repeat(64), expires), Some("owner".into())).await.is_err());
    assert!(journal.exists(), "a random 64-character token must not clear recovery");
    assert!(service.confirm_recovery("forge-one", request("accept", &token, expires), Some("other".into())).await.is_err());
    assert!(service.confirm_recovery("forge-one", request("rollback", &token, expires), Some("owner".into())).await.is_err());
    assert!(service.confirm_recovery("forge-one", request("accept", &token, 0), Some("owner".into())).await.is_err());
    std::fs::create_dir_all(instance.metadata.instance_dir.join("mods")).unwrap();
    std::fs::write(instance.metadata.instance_dir.join("mods/new.jar"), b"external change").unwrap();
    assert!(service.confirm_recovery("forge-one", request("accept", &token, expires), Some("owner".into())).await.is_err());
    assert!(journal.exists());
    let current = service.get_recovery_status("forge-one", Some("owner")).await.unwrap();
    let result = service.confirm_recovery("forge-one", request("accept", current.confirm_token.as_deref().unwrap(), current.expires_at_ms.unwrap()), Some("owner".into())).await.unwrap();
    assert!(result.cleared_journal);
    assert!(!journal.exists());
    assert!(instance.metadata.instance_dir.join("mods/new.jar").is_file(), "recovery acceptance does not delete files");
    assert!(app.runs("forge-one").await.unwrap().is_empty());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn checking_mod_publication_does_not_create_storage() {
    let (app, _temp) = application_with_bridge_instance().await;
    let instance = app.get("forge-one").await.unwrap();
    let storage = instance.metadata.instance_dir.join(".mcs/mod-additions");
    assert!(!storage.exists());
    app.check_mod_additions_before_start(&instance).await.unwrap();
    assert!(!storage.exists(), "passive journal inspection must not initialize storage");
}

#[tokio::test]
async fn java_repair_is_explicit_preserves_arguments_and_checks_actual_major() {
    let (app, _temp) = application_with_bridge_instance().await;
    let before = app.get("forge-one").await.unwrap();
    let args = before.metadata.launch_spec.jvm_args.clone();
    // A second managed runtime still has an executable named `java`.
    let alternate_dir = before.metadata.launch_spec.java_path.parent().unwrap().join("alternate");
    std::fs::create_dir(&alternate_dir).unwrap();
    let alternate = alternate_dir.join("java");
    std::fs::copy(&before.metadata.launch_spec.java_path, &alternate).unwrap();
    let revision = crate::instance::jvm_parameters::revision(&before.metadata.launch_spec);
    assert!(app.apply_recommended_java("forge-one", &revision, &alternate, 21, "1.20.1").await.is_err());
    assert_eq!(app.get("forge-one").await.unwrap().metadata.launch_spec.java_path, before.metadata.launch_spec.java_path);
    let saved = app.apply_recommended_java("forge-one", &revision, &alternate, 17, "1.20.1").await.unwrap();
    assert_eq!(saved.java_path, alternate.to_string_lossy());
    assert_eq!(app.store.get_instance("forge-one").await.unwrap().metadata.launch_spec.jvm_args, args);
    assert!(matches!(app.apply_recommended_java("forge-one", &revision, &alternate, 17, "1.20.1").await, Err(AppError::Conflict(_))));
    assert!(app.runs("forge-one").await.unwrap().is_empty());
}

#[tokio::test]
async fn jvm_parameter_updates_are_guarded_durable_and_preserve_managed_tail() {
    use crate::instance::jvm_parameters::{ParameterChange, ParameterUpdate};
    let (app, _temp) = application_with_bridge_instance().await;
    let before = app.launch_parameters("forge-one").await.unwrap();
    let input = ParameterUpdate { revision: before.revision.clone(), xms: "2048MB".into(), xmx: "4GB".into(), flags: vec!["-XX:+UseG1GC".into()] };
    let saved = app.update_launch_parameters("forge-one", ParameterChange::Edit(input.clone())).await.unwrap();
    assert_eq!(saved.xms.as_deref(), Some("2048M"));
    assert_eq!(saved.xmx.as_deref(), Some("4G"));
    assert!(saved.rows.iter().any(|r| r.value == "nogui" && !r.editable));
    assert!(saved.rows.iter().any(|r| r.value == "-Xmx4G" && !r.editable && r.source == "user"));
    let stored = app.store.get_instance("forge-one").await.unwrap();
    assert_eq!(stored.metadata.launch_spec.jvm_args, ["-Xms2048M", "-Xmx4G", "-XX:+UseG1GC", "-jar", "server.jar", "nogui"]);
    assert!(matches!(app.update_launch_parameters("forge-one", ParameterChange::Edit(input)).await, Err(AppError::Conflict(_))));
    let mut invalid = ParameterUpdate { revision: saved.revision.clone(), xms: "2G".into(), xmx: "4G".into(), flags: vec!["-Xmx999G".into()] };
    assert!(matches!(app.update_launch_parameters("forge-one", ParameterChange::Edit(invalid.clone())).await, Err(AppError::Invalid(_))));
    invalid.flags = vec!["-javaagent:evil.jar".into()];
    assert!(app.update_launch_parameters("forge-one", ParameterChange::Edit(invalid)).await.is_err());
    assert_eq!(app.launch_parameters("forge-one").await.unwrap().revision, saved.revision);
    let manifest = crate::instance::jvm_parameters::read_manifest(&stored.metadata.instance_dir);
    assert!(manifest.entries.iter().any(|e| e.value == "-Xmx4G"));
    assert!(app.runs("forge-one").await.unwrap().is_empty(), "validation never launches a game run");
}

#[tokio::test]
async fn jvm_parameter_import_has_file_line_provenance_and_running_is_read_only() {
    use crate::instance::jvm_parameters::ParameterChange;
    let (app, _temp) = application_with_bridge_instance().await;
    let row = app.store.get_instance("forge-one").await.unwrap();
    std::fs::write(row.metadata.instance_dir.join("user_jvm_args.txt"), "# ATM style\n-Xms4G\n-Xmx8G\n-XX:+UseG1GC\n").unwrap();
    let view = app.launch_parameters("forge-one").await.unwrap();
    let saved = app.update_launch_parameters("forge-one", ParameterChange::Import { revision: view.revision }).await.unwrap();
    assert!(saved.rows.iter().any(|r| r.value == "-Xmx8G" && r.file.as_deref() == Some("user_jvm_args.txt") && r.line == Some(3)));
    let mut row = app.store.get_instance("forge-one").await.unwrap();
    row.metadata.state = InstanceState::Running; row.metadata.pid = Some(4242);
    app.store.save_instance(row).await.unwrap();
    assert!(!app.launch_parameters("forge-one").await.unwrap().editable);
    assert!(matches!(app.update_launch_parameters("forge-one", ParameterChange::Import { revision: saved.revision }).await, Err(AppError::Conflict(_))));
}

#[tokio::test]
async fn bridge_status_reports_incompatible_with_reason_when_no_artifact_matches() {
    let (app, _temp) = application_with_bridge_instance().await;
    let java = app.get("forge-one").await.unwrap().metadata.launch_spec.java_path;

    // Historical 1.19.4 instance (below MIN_SUPPORTED_MC_VERSION = "1.20") reports policy-based incompatibility clearly.
    let legacy_dir = app.config().instances_root.join("forge-1194");
    let legacy_args = "libraries/net/minecraftforge/forge/1.19.4-45.4.0/unix_args.txt";
    std::fs::create_dir_all(legacy_dir.join(legacy_args).parent().unwrap()).unwrap();
    std::fs::write(legacy_dir.join(legacy_args), "").unwrap();
    app.register(
        serde_json::from_value(json!({
            "id": "forge-1194",
            "name": "Forge 1.19.4",
            "mc_version": "1.19.4",
            "loader": "forge",
            "instance_dir": legacy_dir,
            "java_path": java,
            "entrypoint": {"kind": "args_file", "path": legacy_args}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let legacy_view = app.bridge_status("forge-1194").await.unwrap();
    assert!(!legacy_view.compatible);
    assert!(!legacy_view.mc_supported);
    assert!(!legacy_view.bridge_supported);
    assert_eq!(
        legacy_view.policy_reason_code.as_deref(),
        Some("mc_below_min_supported")
    );
    assert!(!legacy_view.installed);
    assert!(!legacy_view.enabled);
    assert!(legacy_view.artifact_id.is_none());
    assert!(legacy_view.bridge_version.is_none());

    // Supported 1.20.4 instance with no matching artifact reports "无匹配的桥构建".
    let supported_dir = app.config().instances_root.join("forge-1204");
    let args = "libraries/net/minecraftforge/forge/1.20.4-49.0.30/unix_args.txt";
    std::fs::create_dir_all(supported_dir.join(args).parent().unwrap()).unwrap();
    std::fs::write(supported_dir.join(args), "").unwrap();
    app.register(
        serde_json::from_value(json!({
            "id": "forge-1204",
            "name": "Forge 1.20.4",
            "mc_version": "1.20.4",
            "loader": "forge",
            "instance_dir": supported_dir,
            "java_path": java,
            "entrypoint": {"kind": "args_file", "path": args}
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let view = app.bridge_status("forge-1204").await.unwrap();
    assert!(!view.compatible);
    assert!(view.mc_supported);
    assert!(view.bridge_supported);
    assert_eq!(view.reason.as_deref(), Some("无匹配的桥构建"));
    assert!(view.match_basis.is_none());
    assert!(view.policy_reason.is_none());
    assert!(view.policy_reason_code.is_none());
    assert!(matches!(
        app.bridge_status("ghost").await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn bridge_install_failure_does_not_fail_registration() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config().instances_root.join("new-one");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    let java = app.config().java_roots[0].join("java");
    let result = crate::installer::InstallResult {
        instance_id: "new-one".into(),
        launch_spec: LaunchSpec {
            working_dir: dir.clone(),
            java_path: java,
            jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
            env: HashMap::new(),
        },
        receipt: crate::installer::types::InstallReceipt {
            instance_id: "new-one".into(),
            mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::Forge),
            loader_version: Some("47.3.0".into()),
            server_jar_path: dir.join("server.jar"),
            installed_at: "2026-01-01T00:00:00Z".into(),
            modpack_origin: None,
        },
        warnings: vec![],
    };
    // The artifact store has no matching build, so the best-effort bridge
    // install fails; the durable registration must still succeed.
    let instance = app.register_install_result("New".into(), result).await.unwrap();
    assert_eq!(instance.metadata.id, "new-one");
    assert_eq!(instance.metadata.loader_version.as_deref(), Some("47.3.0"));
    assert!(app.get("new-one").await.is_ok());
    let view = app.bridge_status("new-one").await.unwrap();
    assert!(!view.installed);
    assert!(!view.compatible);
}

/// A mock JVM: answers `-version`, crashes when a `crash` file is present,
/// and exits cleanly when it reads `stop` on stdin.
const LIFECYCLE_JAVA: &str = r##"#!/bin/sh
for arg in "$@"; do if [ "$arg" = '-version' ]; then echo 'openjdk version "17.0.12"' >&2; exit 0; fi; done
if [ -f crash ]; then echo 'fixture crash' >&2; exit 7; fi
while IFS= read -r line; do
  if [ "$line" = stop ]; then exit 0; fi
done
exit 7
"##;

async fn lifecycle_fixture() -> (tempfile::TempDir, ApplicationConfig, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let instances_root = root.join("instances");
    let java_root = root.join("java");
    std::fs::create_dir_all(&instances_root).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = java_root.join("java");
    std::fs::write(&java, LIFECYCLE_JAVA).unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances_root.clone(),
        java_roots: vec![java_root],
    };
    let dir = instances_root.join("life");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    // Bind and release a port so preflight's availability probe passes.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    std::fs::write(dir.join("server.properties"), format!("server-port={port}\n")).unwrap();
    (temp, config, dir, java)
}

pub(super) async fn lifecycle_application() -> (Arc<Application>, tempfile::TempDir) {
    let (temp, config, dir, java) = lifecycle_fixture().await;
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: metadata("life", &dir, &java),
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app =
        Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
            .await
            .unwrap();
    (app, temp)
}

async fn wait_for_state(app: &Arc<Application>, id: &str, state: InstanceState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if app.get(id).await.unwrap().metadata.state == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("lifecycle state did not converge");
}

#[tokio::test]
async fn deleting_run_log_checks_supervisor_identity_not_newest_filename() {
    let (app, temp) = lifecycle_application().await;
    app.start("life", "user:test").await.unwrap();
    let active = app.active_run_log_id("life").await.unwrap();
    let runs = temp.path().join("instances/life/.mcs/runs");
    std::fs::write(runs.join("9999999999999.log"), "other").unwrap();
    assert!(matches!(app.delete_run_log("life", &active).await, Err(AppError::Conflict(_))));
    app.delete_run_log("life", "9999999999999").await.unwrap();
    app.stop("life").await.unwrap();
    app.delete_run_log("life", &active).await.unwrap();
    assert!(!runs.join(format!("{active}.log")).exists());
}

#[tokio::test]
async fn lifecycle_sequence_records_start_stop_crash_in_order() {
    let (app, temp) = lifecycle_application().await;
    let dir = temp.path().canonicalize().unwrap().join("instances/life");

    app.start("life", "user:test").await.unwrap();
    wait_for_state(&app, "life", InstanceState::Running).await;
    app.stop("life").await.unwrap();
    assert_eq!(
        app.get("life").await.unwrap().metadata.state,
        InstanceState::Stopped
    );

    std::fs::write(dir.join("crash"), "").unwrap();
    app.start("life", "user:test").await.unwrap();
    wait_for_state(&app, "life", InstanceState::Crashed).await;

    let events = app.events("life", 100).await.unwrap();
    let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
    // Newest first. Chronologically: start, stop, start, crash.
    assert_eq!(kinds, vec!["crash", "start", "stop", "start"]);
    assert_eq!(events[3].message, "实例已启动");
    assert_eq!(events[3].details["pid"].is_number(), true);
    assert_eq!(events[2].message, "实例已停止");
    assert_eq!(events[2].details["pid"].is_number(), true);
    assert_eq!(events[1].message, "实例已启动");
    assert_eq!(events[0].details["outcome"], "crashed");
    assert!(
        events[0].details["error"].is_string(),
        "crash event must carry the exit detail"
    );
    // Every event links to the run's per-run process log.
    assert!(
        events.iter().all(|event| event.log_id.is_some()),
        "start/stop/crash events must all carry a run log id: {:?}",
        events.iter().map(|event| event.log_id.as_deref()).collect::<Vec<_>>()
    );
}

struct FailingEventStore {
    inner: Arc<SqliteStore>,
}
#[async_trait::async_trait]
impl ApplicationStore for FailingEventStore {
    async fn list_instances(&self) -> Result<Vec<StoredInstance>, StoreError> {
        self.inner.list_instances().await
    }
    async fn get_instance(&self, id: &str) -> Result<StoredInstance, StoreError> {
        self.inner.get_instance(id).await
    }
    async fn insert_instance(&self, instance: StoredInstance) -> Result<(), StoreError> {
        self.inner.insert_instance(instance).await
    }
    async fn save_instance(&self, instance: StoredInstance) -> Result<(), StoreError> {
        self.inner.save_instance(instance).await
    }
    async fn begin_run(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), StoreError> {
        self.inner.begin_run(instance, run).await
    }
    async fn save_state(
        &self,
        instance: &StoredInstance,
        run: &RunRecord,
    ) -> Result<(), StoreError> {
        self.inner.save_state(instance, run).await
    }
    async fn save_run(&self, run: RunRecord) -> Result<(), StoreError> {
        self.inner.save_run(run).await
    }
    async fn list_runs(
        &self,
        instance_id: &str,
        limit: usize,
    ) -> Result<Vec<RunRecord>, StoreError> {
        self.inner.list_runs(instance_id, limit).await
    }
    async fn append_event(&self, _event: InstanceEvent) -> Result<InstanceEvent, StoreError> {
        Err(StoreError::Unavailable("fixture event failure".into()))
    }
    async fn list_events(
        &self,
        instance_id: &str,
        limit: u32,
    ) -> Result<Vec<InstanceEvent>, StoreError> {
        self.inner.list_events(instance_id, limit).await
    }
}

#[tokio::test]
async fn event_append_failure_never_fails_the_lifecycle_operation() {
    let (temp, config, dir, java) = lifecycle_fixture().await;
    let sqlite = Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    sqlite
        .insert_instance(StoredInstance {
            metadata: metadata("life", &dir, &java),
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let repository: Arc<dyn ApplicationStore> =
        Arc::new(FailingEventStore { inner: sqlite.clone() });
    let app =
        Application::initialize_with_inspector(config, repository, Arc::new(NoopInspector))
            .await
            .unwrap();

    // Every append is rejected, yet start and stop must still succeed.
    app.start("life", "user:test").await.unwrap();
    wait_for_state(&app, "life", InstanceState::Running).await;
    let stopped = app.stop("life").await.unwrap();
    assert_eq!(stopped.metadata.state, InstanceState::Stopped);
    // Nothing became durable because the failing store rejected all appends.
    assert!(sqlite.list_events("life", 10).await.unwrap().is_empty());
    let _ = temp;
}

#[tokio::test]
async fn install_event_records_modpack_provenance() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config().instances_root.join("packed");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    let java = app.config().java_roots[0].join("java");
    let result = crate::installer::InstallResult {
        instance_id: "packed".into(),
        launch_spec: LaunchSpec {
            working_dir: dir.clone(),
            java_path: java,
            jvm_args: vec!["-jar".into(), "server.jar".into(), "nogui".into()],
            env: HashMap::new(),
        },
        receipt: crate::installer::types::InstallReceipt {
            instance_id: "packed".into(),
            mc_version: "1.20.1".into(),
            loader: Some(ModLoaderType::Forge),
            loader_version: Some("47.3.0".into()),
            server_jar_path: dir.join("server.jar"),
            installed_at: "2026-01-01T00:00:00Z".into(),
            modpack_origin: Some(crate::instance::ModpackOriginInfo {
                provider: crate::modpack::ModpackProvider::CurseForge,
                project_id: "715572".into(),
                project_name: "All the Mods 9".into(),
                project_slug: Some("all-the-mods-9".into()),
                version_id: "7000000".into(),
                version_name: "1.0.2".into(),
                icon_url: None,
                summary: None,
                website_url: None,
                file_hashes: HashMap::new(),
                disabled: false,
            }),
        },
        warnings: vec![],
    };
    app.register_install_result("Packed".into(), result)
        .await
        .unwrap();
    let events = app.events("packed", 10).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "install");
    assert_eq!(events[0].details["provider"], "curse_forge");
    assert_eq!(events[0].details["project_id"], "715572");
}

/// Give `id` one durable run and one durable event so deletion can prove it
/// removes the whole history, not only the instance row.
async fn seed_history(app: &Arc<Application>, id: &str) {
    let instance = app.store.get_instance(id).await.unwrap();
    let run = RunRecord {
        id: format!("run-{id}"),
        instance_id: id.into(),
        actor_sub: "user:test".into(),
        started_at: "1".into(),
        ended_at: Some("2".into()),
        pid: None,
        process_identity: None,
        outcome: "stopped".into(),
        error: None,
        exit_code: Some(0),
    };
    app.store.save_state(&instance, &run).await.unwrap();
    app.store
        .append_event(InstanceEvent {
            id: 0,
            instance_id: id.into(),
            kind: "start".into(),
            created_at: "1".into(),
            log_id: None,
            message: "started".into(),
            details: json!({}),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_removes_record_history_and_full_data_tree() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    seed_history(&app, "forge-one").await;
    assert_eq!(app.store.list_runs("forge-one", 10).await.unwrap().len(), 1);
    assert_eq!(app.store.list_events("forge-one", 10).await.unwrap().len(), 1);

    assert!(matches!(app.delete("forge-one", false).await, Err(AppError::Invalid(_))));
    assert!(dir.exists());
    app.delete("forge-one", true).await.unwrap();
    assert!(matches!(
        app.store.get_instance("forge-one").await,
        Err(StoreError::NotFound(_))
    ));
    assert!(app.store.list_runs("forge-one", 10).await.unwrap().is_empty());
    assert!(app.store.list_events("forge-one", 10).await.unwrap().is_empty());
    // Success means the entire data directory is gone, not just its record.
    assert!(!dir.exists());
    // A second delete is a 404, never a fabricated success.
    assert!(matches!(
        app.delete("forge-one", false).await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        app.delete("ghost", false).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn delete_includes_hidden_nested_files_but_does_not_follow_links() {
    let (app, temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    std::fs::create_dir_all(dir.join("world/region/nested")).unwrap();
    std::fs::write(dir.join("world/region/nested/r.mca"), "world").unwrap();
    std::fs::create_dir_all(dir.join(".mcs/cache")).unwrap();
    std::fs::write(dir.join(".mcs/cache/.hidden"), "hidden").unwrap();
    let outside = temp.path().join("must-survive");
    std::fs::create_dir(&outside).unwrap(); std::fs::write(outside.join("keep"), "keep").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("outside-link")).unwrap();
    app.delete("forge-one", true).await.unwrap();
    assert!(!dir.exists()); assert!(outside.join("keep").exists());
}

#[tokio::test]
async fn failed_delete_keeps_durable_intent_blocks_start_and_is_retryable_after_restart() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = app.delete("forge-one", true).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(result.is_err());
    let pending = app.store.get_instance("forge-one").await.unwrap();
    assert!(pending.recovery_required); assert!(pending.last_error.unwrap().starts_with("delete_pending:"));
    assert!(app.start("forge-one", "test-admin").await.is_err()); assert!(app.recover("forge-one").await.is_err());
    let config = app.config.clone(); let store = app.store.clone();
    app.shutdown().await.unwrap(); drop(app);
    // Other parallel process-probe fixtures may briefly inherit a lock FD
    // between fork and exec. Keep restart verification bounded, not flaky.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let reopened = loop {
        match Application::initialize_with_inspector(config.clone(), store.clone(), Arc::new(NoopInspector)).await {
            Ok(app) => break app,
            Err(AppError::Conflict(message)) if message.starts_with("Another supervisor owns") && tokio::time::Instant::now() < deadline => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            Err(error) => panic!("restart failed: {error}"),
        }
    };
    assert!(reopened.start("forge-one", "test-admin").await.is_err());
    reopened.delete("forge-one", true).await.unwrap(); assert!(!dir.exists());
}

#[tokio::test]
async fn delete_refuses_root_symlink_and_overlapping_registered_trees() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    let java = app.config.java_roots[0].join("java");
    let nested = dir.join("nested-instance"); std::fs::create_dir(&nested).unwrap();
    app.store.insert_instance(StoredInstance { metadata: metadata("nested", &nested, &java), last_error: None, recovery_required: false }).await.unwrap();
    assert!(matches!(app.delete("forge-one", true).await, Err(AppError::Conflict(_))));
    assert!(dir.join("server.jar").exists());
    let root = app.config.instances_root.clone();
    app.store.insert_instance(StoredInstance { metadata: metadata("root-ref", &root, &java), last_error: None, recovery_required: false }).await.unwrap();
    assert!(matches!(app.delete("root-ref", true).await, Err(AppError::Invalid(_))));
    let link_target = root.parent().unwrap().join("unregistered-target"); std::fs::create_dir(&link_target).unwrap();
    let linked = root.join("linked"); std::os::unix::fs::symlink(&link_target, &linked).unwrap();
    app.store.insert_instance(StoredInstance { metadata: metadata("link-ref", &linked, &java), last_error: None, recovery_required: false }).await.unwrap();
    assert!(matches!(app.delete("link-ref", true).await, Err(AppError::Invalid(_))));
    assert!(dir.join("server.jar").exists());
}

#[tokio::test]
async fn delete_files_true_removes_the_instance_directory() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    assert!(dir.is_dir());
    app.delete("forge-one", true).await.unwrap();
    assert!(!dir.exists());
    assert!(matches!(
        app.store.get_instance("forge-one").await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn delete_refuses_a_running_instance_without_touching_it() {
    let (app, _temp) = application_with_bridge_instance().await;
    let dir = app.config.instances_root.join("forge-one");
    let mut instance = app.store.get_instance("forge-one").await.unwrap();
    instance.metadata.state = InstanceState::Running;
    instance.metadata.pid = Some(4242);
    app.store.save_instance(instance).await.unwrap();

    assert!(matches!(
        app.delete("forge-one", true).await,
        Err(AppError::Conflict(_))
    ));
    // The refused delete leaves both the record and the directory intact.
    assert!(app.store.get_instance("forge-one").await.is_ok());
    assert!(dir.is_dir());
}

#[tokio::test]
async fn delete_never_removes_a_path_outside_the_instances_root() {
    let (app, temp) = application_with_bridge_instance().await;
    let root = temp.path().canonicalize().unwrap();
    let outside = root.join("outside-tree");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("world.dat"), "keep").unwrap();
    let java = app.config().java_roots[0].join("java");
    app.store
        .insert_instance(StoredInstance {
            metadata: metadata("outside-inst", &outside, &java),
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();

    // Path checks precede both file deletion and durable record removal.
    assert!(matches!(
        app.delete("outside-inst", true).await,
        Err(AppError::Invalid(_))
    ));
    assert!(outside.join("world.dat").is_file());
    assert!(app.store.get_instance("outside-inst").await.is_ok());
}

fn synthetic_vanilla_origin() -> crate::instance::ModpackOriginInfo {
    crate::instance::ModpackOriginInfo {
        provider: crate::modpack::ModpackProvider::Local,
        project_id: "vanilla".into(),
        project_name: "Minecraft Vanilla".into(),
        project_slug: Some("minecraft-vanilla".into()),
        version_id: "26.3".into(),
        version_name: "26.3".into(),
        icon_url: None,
        summary: None,
        website_url: None,
        file_hashes: HashMap::new(),
        disabled: false,
    }
}

/// Reproduce a record written before `ModpackOriginInfo::disabled` existed
/// by deleting the key from the persisted `modpack_info` JSON.
fn strip_persisted_disabled(database: &std::path::Path, id: &str) {
    let connection = rusqlite::Connection::open(database).unwrap();
    let json: String = connection
        .query_row("SELECT metadata FROM instances WHERE id = ?1", [id], |row| row.get(0))
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["modpack_info"].as_object_mut().unwrap().remove("disabled");
    connection
        .execute(
            "UPDATE instances SET metadata = ?2 WHERE id = ?1",
            rusqlite::params![id, value.to_string()],
        )
        .unwrap();
}

/// The raw persisted `modpack_info.disabled`, or `None` when the field was
/// never written (a pre-field record).
fn persisted_disabled(database: &std::path::Path, id: &str) -> Option<bool> {
    let connection = rusqlite::Connection::open(database).unwrap();
    let json: String = connection
        .query_row("SELECT metadata FROM instances WHERE id = ?1", [id], |row| row.get(0))
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value["modpack_info"]["disabled"].as_bool()
}

/// Seed one stored synthetic vanilla instance whose durable JSON lacks the
/// `disabled` key, exactly like `fabric-26-3`.
async fn seed_legacy_vanilla(
    root: &std::path::Path,
) -> (ApplicationConfig, Arc<dyn ApplicationStore>) {
    let instances_root = root.join("instances");
    let java_root = root.join("java");
    std::fs::create_dir_all(&instances_root).unwrap();
    std::fs::create_dir_all(&java_root).unwrap();
    let java = fake_java(&java_root);
    let config = ApplicationConfig {
        database_path: root.join("state/db.sqlite"),
        instances_root: instances_root.clone(),
        java_roots: vec![java_root],
    };
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    let dir = instances_root.join("legacy-vanilla");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    let mut meta = metadata("legacy-vanilla", &dir, &java);
    meta.modpack_info = Some(synthetic_vanilla_origin());
    store
        .insert_instance(StoredInstance {
            metadata: meta,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    strip_persisted_disabled(&config.database_path, "legacy-vanilla");
    (config, store)
}

#[tokio::test]
async fn startup_repairs_only_corroborated_legacy_neoforge_game() {
    let temp = tempfile::tempdir().unwrap();
    let (config, store) = seed_legacy_vanilla(temp.path()).await;
    let relative = "libraries/net/neoforged/neoforge/26.1.2.127/unix_args.txt";
    let evidence = "--fml.neoForgeVersion 26.1.2.127\n--fml.mcVersion 26.1.2\n";
    for id in ["verified", "wrong-mc", "wrong-loader", "ambiguous", "inactive", "symlink", "oversized", "absent"] {
        let dir = config.instances_root.join(id);
        let args = dir.join(relative);
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        let mut meta = metadata(id, &dir, &config.java_roots[0].join("java"));
        meta.loader = Some(ModLoaderType::NeoForge);
        meta.loader_version = Some(if id == "wrong-loader" { "26.1.0.19-beta" } else { "26.1.2.127" }.into());
        meta.mc_version = "26.1".into();
        if id != "inactive" { meta.launch_spec.jvm_args = vec!["-Xmx4096M".into(), format!("@{relative}"), "nogui".into()]; }
        match id {
            "wrong-mc" => std::fs::write(args, evidence.replace("mcVersion 26.1.2", "mcVersion 26.1")),
            "ambiguous" => std::fs::write(args, format!("{evidence}--fml.mcVersion 26.1\n")),
            "oversized" => std::fs::write(args, format!("{evidence}{}", " ".repeat(128 * 1024))),
            "symlink" => std::os::unix::fs::symlink(config.instances_root.join("verified").join(relative), args),
            "absent" => Ok(()), _ => std::fs::write(args, evidence),
        }.unwrap();
        store.insert_instance(StoredInstance { metadata: meta, recovery_required: false, last_error: None }).await.unwrap();
    }
    let app = Application::initialize_with_inspector(config, store.clone(), Arc::new(NoopInspector)).await.unwrap();
    for id in ["verified", "wrong-mc", "wrong-loader", "ambiguous", "inactive", "symlink", "oversized", "absent"] {
        let expected = if id == "verified" { "26.1.2" } else { "26.1" };
        assert_eq!(store.get_instance(id).await.unwrap().metadata.mc_version, expected, "{id}");
        assert_eq!(app.manager.get_instance(id).await.unwrap().mc_version, expected, "{id}");
        assert_eq!(app.get(id).await.unwrap().metadata.mc_version, expected, "{id}");
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_normalizes_and_persists_legacy_synthetic_origin() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (config, store) = seed_legacy_vanilla(&root).await;
    // The durable record really predates the field.
    assert_eq!(persisted_disabled(&config.database_path, "legacy-vanilla"), None);

    let app = Application::initialize_with_inspector(
        config.clone(),
        store,
        Arc::new(NoopInspector),
    )
    .await
    .unwrap();

    // The startup loop persisted the correction, not just the in-memory view.
    assert_eq!(persisted_disabled(&config.database_path, "legacy-vanilla"), Some(true));
    assert!(app
        .get("legacy-vanilla")
        .await
        .unwrap()
        .metadata
        .modpack_info
        .unwrap()
        .disabled);
}

#[tokio::test]
async fn reads_normalize_a_legacy_record_without_writing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (config, store) = seed_legacy_vanilla(&root).await;
    let app = Application::initialize_with_inspector(
        config.clone(),
        store,
        Arc::new(NoopInspector),
    )
    .await
    .unwrap();
    // The startup loop already repaired and persisted the seeded record.
    assert_eq!(persisted_disabled(&config.database_path, "legacy-vanilla"), Some(true));

    // A record that appears after startup must still read as disabled.
    let dir = config.instances_root.join("late-vanilla");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("server.jar"), "fixture").unwrap();
    let java = config.java_roots[0].join("java");
    let mut meta = metadata("late-vanilla", &dir, &java);
    meta.modpack_info = Some(synthetic_vanilla_origin());
    app.store
        .insert_instance(StoredInstance {
            metadata: meta,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    strip_persisted_disabled(&config.database_path, "late-vanilla");
    assert_eq!(persisted_disabled(&config.database_path, "late-vanilla"), None);

    let fetched = app.get("late-vanilla").await.unwrap();
    assert!(fetched.metadata.modpack_info.unwrap().disabled);
    let listed = app.list().await.unwrap();
    assert!(listed
        .iter()
        .find(|item| item.metadata.id == "late-vanilla")
        .unwrap()
        .metadata
        .modpack_info
        .as_ref()
        .unwrap()
        .disabled);
    // Read normalization is read-only: the durable row is untouched.
    assert_eq!(persisted_disabled(&config.database_path, "late-vanilla"), None);
}

/// A minimal but valid bridge JAR: one Forge/NeoForge mod metadata entry whose
/// `modId` is the managed bridge ID and whose version matches the manifest.
fn bridge_jar(bridge_version: &str) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file(
            "META-INF/mods.toml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    write!(
        writer,
        "modLoader=\"javafml\"\n[[mods]]\nmodId=\"{}\"\nversion=\"{bridge_version}\"\n",
        crate::bridge::artifact::BRIDGE_MOD_ID
    )
    .unwrap();
    writer.finish().unwrap().into_inner()
}

/// Import one artifact into the application's private CAS so selection finds
/// it. Returns the object digest so a test can corrupt or remove it.
pub(super) fn seed_bridge_artifact(
    app: &Arc<Application>,
    temp: &tempfile::TempDir,
    artifact_id: &str,
    bridge_version: &str,
    loader: &str,
    mc_versions: &[&str],
    loader_versions: &[&str],
    java_major: u32,
) -> String {
    let bytes = bridge_jar(bridge_version);
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    let file = format!("{artifact_id}.jar");
    let manifest = crate::bridge::artifact::BridgeArtifactManifest {
        schema: 1,
        artifact_id: artifact_id.into(),
        bridge_version: bridge_version.into(),
        protocol: 1,
        loader: loader.into(),
        mc_versions: mc_versions.iter().map(|v| (*v).to_string()).collect(),
        loader_versions: loader_versions.iter().map(|v| (*v).to_string()).collect(),
        java_major,
        sha256: sha256.clone(),
        size: bytes.len() as u64,
        file: file.clone(),
    };
    let manifest_path = temp.path().join(format!("{artifact_id}.manifest.json"));
    let jar_path = temp.path().join(&file);
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    std::fs::write(&jar_path, bytes).unwrap();
    app.bridge_artifacts
        .import(&manifest_path, &jar_path)
        .unwrap();
    sha256
}

/// A lifecycle application whose single instance uses an explicit loader, so
/// tests can exercise the vanilla (no loader) branch.
async fn lifecycle_application_with_loader(
    loader: Option<ModLoaderType>,
    loader_version: Option<&str>,
) -> (Arc<Application>, tempfile::TempDir) {
    let (temp, config, dir, java) = lifecycle_fixture().await;
    let mut meta = metadata("life", &dir, &java);
    meta.loader = loader;
    meta.loader_version = loader_version.map(str::to_string);
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: meta,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app =
        Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
            .await
            .unwrap();
    (app, temp)
}

#[tokio::test]
async fn start_installs_a_compatible_bridge_before_the_spawn() {
    let (temp, config, dir, java) = lifecycle_fixture().await;
    let mut meta = metadata("life", &dir, &java);
    meta.mc_version = "1.20.4".into();
    meta.loader = Some(ModLoaderType::Forge);
    meta.loader_version = Some("49.0.30".into());
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: meta,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
        .await
        .unwrap();
    seed_bridge_artifact(
        &app, &temp, "forge-bridge", "0.1.0", "forge",
        &["1.20.4"], &["49.0.30"], 17,
    );
    // `start` returns immediately after the child is spawned, so anything
    // asserted here was established before (or during) the spawn.
    app.start("life", "user:test").await.unwrap();
    let installation = app.manager.bridge_installation("life").await.unwrap();
    assert!(
        installation.is_some(),
        "a compatible artifact must register the managed bridge before the spawn"
    );
    assert_eq!(installation.unwrap().artifact_id, "forge-bridge");
    let receipt = temp
        .path()
        .canonicalize()
        .unwrap()
        .join("instances/life/.mcs/bridge-install.json");
    assert!(
        receipt.is_file(),
        "the durable bridge receipt must be written before the spawn"
    );
}

#[tokio::test]
async fn start_of_historical_mc_instance_skips_auto_bridge_without_failing() {
    let (temp, config, dir, java) = lifecycle_fixture().await;
    let mut meta = metadata("life", &dir, &java);
    meta.mc_version = "1.19.4".into();
    meta.loader = Some(ModLoaderType::Forge);
    meta.loader_version = Some("45.2.0".into());
    let store: Arc<dyn ApplicationStore> =
        Arc::new(SqliteStore::open(&config.database_path).await.unwrap());
    store
        .insert_instance(StoredInstance {
            metadata: meta,
            last_error: None,
            recovery_required: false,
        })
        .await
        .unwrap();
    let app = Application::initialize_with_inspector(config, store, Arc::new(NoopInspector))
        .await
        .unwrap();
    seed_bridge_artifact(
        &app, &temp, "legacy-forge-bridge", "0.1.0", "forge",
        &["1.19.4"], &["45.2.0"], 17,
    );
    // Historical < 1.20 instance starts normally; auto-bridge install is skipped.
    app.start("life", "user:test").await.unwrap();
    assert!(app.manager.bridge_installation("life").await.unwrap().is_none());
}

#[tokio::test]
async fn start_of_a_vanilla_instance_succeeds_without_a_bridge() {
    let (app, temp) = lifecycle_application_with_loader(None, None).await;
    // Even with a compatible artifact available, an instance with no derivable
    // bridge target must start and install nothing.
    seed_bridge_artifact(
        &app, &temp, "forge-bridge", "0.1.0", "forge",
        &["1.20.1"], &["47.3.0"], 17,
    );
    app.start("life", "user:test").await.unwrap();
    assert!(app
        .manager
        .bridge_installation("life")
        .await
        .unwrap()
        .is_none());
    assert!(!temp
        .path()
        .canonicalize()
        .unwrap()
        .join("instances/life/.mcs/bridge-install.json")
        .exists());
}

#[tokio::test]
async fn start_without_a_compatible_artifact_succeeds_without_a_bridge() {
    // The default fixture's CAS is empty: the target resolves but no artifact
    // is compatible, which is a normal unsupported case, not a failure.
    let (app, temp) = lifecycle_application().await;
    app.start("life", "user:test").await.unwrap();
    assert!(app
        .manager
        .bridge_installation("life")
        .await
        .unwrap()
        .is_none());
    assert!(!temp
        .path()
        .canonicalize()
        .unwrap()
        .join("instances/life/.mcs/bridge-install.json")
        .exists());
}

#[tokio::test]
async fn a_forced_bridge_install_failure_does_not_prevent_the_start() {
    let (app, temp) = lifecycle_application().await;
    let sha = seed_bridge_artifact(
        &app, &temp, "forge-bridge", "0.1.0", "forge",
        &["1.20.1"], &["47.3.0"], 17,
    );
    // Selection still succeeds (the manifest is present) but the install now
    // fails because the CAS object is gone.
    let store = app.config().data_root().join("bridge-artifacts");
    std::fs::remove_file(store.join("objects").join(format!("{sha}.jar"))).unwrap();
    app.start("life", "user:test").await.unwrap();
    assert!(app
        .manager
        .bridge_installation("life")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn start_disables_pause_when_empty_before_the_spawn() {
    let (app, temp) = lifecycle_application().await;
    let dir = temp.path().canonicalize().unwrap().join("instances/life");
    let before = std::fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(!before.contains("pause-when-empty-seconds"));

    app.start("life", "user:test").await.unwrap();

    let after = std::fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(after.contains("pause-when-empty-seconds=0\n"), "{after}");
    assert!(after.contains("server-port="), "other keys preserved: {after}");
    app.stop("life").await.unwrap();
}

#[tokio::test]
async fn start_survives_an_unwritable_pause_when_empty_patch() {
    let (app, temp) = lifecycle_application().await;
    let root = temp.path().canonicalize().unwrap().join("instances/life");
    // Pre-create the writable run-log tree so the start's own logging works,
    // then make the instance root read-only: the best-effort
    // server.properties patch cannot create its temp file, but the start
    // must still succeed.
    std::fs::create_dir_all(root.join(".mcs/runs")).unwrap();
    std::fs::create_dir_all(root.join(".mcs/messages/runs")).unwrap();
    std::fs::set_permissions(root.join(".mcs"), std::fs::Permissions::from_mode(0o555)).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();

    let result = app.start("life", "user:test").await;

    // Restore permissions so the child can be stopped and the temp dir removed.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(root.join(".mcs"), std::fs::Permissions::from_mode(0o755)).unwrap();

    result.expect("an unwritable server.properties must never fail the start");
    wait_for_state(&app, "life", InstanceState::Running).await;
    // The patch could not be applied, yet the instance is running.
    let props = std::fs::read_to_string(root.join("server.properties")).unwrap();
    assert!(!props.contains("pause-when-empty-seconds"), "{props}");
    app.stop("life").await.unwrap();
}

#[tokio::test]
async fn console_dispatch_to_a_dead_child_is_a_conflict_not_a_server_error() {
    let (app, _temp) = lifecycle_application().await;
    app.start("life", "user:test").await.unwrap();
    wait_for_state(&app, "life", InstanceState::Running).await;
    let pid = app.get("life").await.unwrap().metadata.pid.unwrap();
    // Kill the owned child: the instance is no longer running.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    wait_for_state(&app, "life", InstanceState::Crashed).await;

    // A dispatch to a dead child is a state conflict (409), not a generic
    // 503 that looks like a server error.
    match app.send_console_command("life", "list").await {
        Err(AppError::Conflict(_)) => {}
        other => panic!("expected Conflict for a dead child, got {other:?}"),
    }
}

#[tokio::test]
async fn mod_writes_reject_deleted_and_recreated_id_at_same_path_and_timestamp() {
    let (app, _temp) = lifecycle_application().await;
    let pinned = app.pin_mod_write_instance("life").await.unwrap();
    let guard = app.gate.lock().await;
    let old = app.store.get_instance("life").await.unwrap();
    let metadata_write = app.mod_metadata_write("life", &pinned, |_| async {
        panic!("stale metadata write must not execute");
        #[allow(unreachable_code)] Ok(())
    });
    let files_write = app.mod_files_write("life", &pinned, |_| async {
        panic!("stale file write must not execute");
        #[allow(unreachable_code)] Ok::<(), AppError>(())
    });
    tokio::pin!(metadata_write, files_write);
    assert!(futures_util::poll!(&mut metadata_write).is_pending());
    assert!(futures_util::poll!(&mut files_write).is_pending());
    // Model deletion/registration under the lifecycle gate. The complete
    // registration metadata (including timestamps and path) is identical.
    app.manager.remove_instance("life").await.unwrap();
    assert!(app.store.delete_instance("life").await.unwrap());
    std::fs::remove_dir_all(&old.metadata.instance_dir).unwrap();
    std::fs::create_dir_all(old.metadata.instance_dir.join("mods")).unwrap();
    let sentinel = old.metadata.instance_dir.join("mods/new-instance.jar");
    std::fs::write(&sentinel, b"new incarnation").unwrap();
    app.store.insert_instance(old.clone()).await.unwrap();
    app.manager.restore_instance(old.metadata.clone()).await.unwrap();
    drop(guard);
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2), &mut metadata_write).await.unwrap(), Err(AppError::Conflict(_))));
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2), &mut files_write).await.unwrap(), Err(AppError::Conflict(_))));
    assert!(matches!(app.mod_task_admission("life", &pinned, |_| async {
        panic!("stale preparation admission must not execute");
        #[allow(unreachable_code)] Ok::<(), AppError>(())
    }).await, Err(AppError::Conflict(_))));
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"new incarnation");
    let fresh = app.pin_mod_write_instance("life").await.unwrap();
    assert_eq!(app.mod_metadata_write("life", &fresh, |current| async move {
        Ok(current.metadata.instance_dir)
    }).await.unwrap(), old.metadata.instance_dir);
    assert_eq!(app.mod_files_write("life", &fresh, |current| async move {
        Ok::<_, AppError>(current.metadata.instance_dir)
    }).await.unwrap(), old.metadata.instance_dir);
}
