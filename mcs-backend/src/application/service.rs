use super::{registration::{canonical_child, normalize_synthetic_origin}, *};
use crate::bridge::artifact::{BridgeArtifactConfig, BridgeArtifactError, BridgeArtifactManager, BridgeArtifactManifest, BridgeWritePolicy};
use crate::config::{ConfigStore, ConfigurableComponent, FileConfigStore};
use crate::fetcher::{ArtifactFetcher, ArtifactFetcherConfigDef};
use crate::instance::{InstanceError, InstanceState, ModpackInstanceManager, ModpackUpdateNotice};
use crate::installer::InstallerConfigDef;
use serde::Serialize;
use serde_json::json;
use std::{collections::HashMap, ffi::{CString, OsStr}, fs::File, io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::sync::Mutex;

mod operations;
mod lifecycle_actions;
mod mod_interlock;
mod backups;
mod restart_scheduler;
mod backup_scheduler;
mod patches;
pub(crate) use patches::Decision as PatchDecision;
const RECONCILE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
struct PendingCommit { instance: StoredInstance, run: Option<RunRecord> }

/// Read-only bridge lifecycle view. `compatible`/`reason` are derived by
/// resolving the target and selecting an artifact; the instance and the artifact
/// store are never mutated to produce it.
#[derive(Debug, Clone, Serialize)]
pub struct BridgeStatusView {
    pub installed: bool,
    pub enabled: bool,
    pub artifact_id: Option<String>,
    pub bridge_version: Option<String>,
    pub compatible: bool,
    pub reason: Option<String>,
    pub mc_supported: bool,
    pub bridge_supported: bool,
    pub match_basis: Option<String>,
    pub policy_reason: Option<String>,
    pub policy_reason_code: Option<String>,
}

async fn build_bridge_artifacts(config: &ApplicationConfig, store: &dyn ConfigStore) -> Result<BridgeArtifactManager, AppError> {
    let bridge_config = BridgeArtifactConfig::from_store(store, config.data_root()).await.map_err(|error| {
        tracing::error!(%error, "Invalid bridge artifact configuration");
        AppError::Unavailable
    })?;
    BridgeArtifactManager::new(bridge_config).map_err(|error| {
        tracing::error!(%error, "Bridge artifact store initialization failed");
        AppError::Unavailable
    })
}

/// Build the one durable, shared configuration store for the whole process and
/// register every built-in component schema (fetcher, installer, bridge
/// artifacts). Registration is idempotent and never clears stored overrides, so
/// restarting the process re-attaches the same durable state.
async fn build_config_store(config: &ApplicationConfig) -> Result<Arc<dyn ConfigStore>, AppError> {
    let data_root = config.data_root();
    let store = FileConfigStore::open(data_root).map_err(|error| {
        tracing::error!(%error, "Config store initialization failed");
        AppError::Unavailable
    })?;
    for (namespace, fields) in [
        (crate::api_mods::operations::watch::NAMESPACE, crate::api_mods::operations::watch::schema()),
        (crate::relation_settings::NAMESPACE, crate::relation_settings::schema()),
        (
            ArtifactFetcherConfigDef.namespace(),
            ArtifactFetcherConfigDef.config_schema(),
        ),
        (
            InstallerConfigDef.namespace(),
            InstallerConfigDef.config_schema(),
        ),
        (
            BridgeArtifactConfig::NAMESPACE,
            BridgeArtifactConfig::schema(),
        ),
        (
            crate::bridge::artifact::BRIDGE_VALIDATION_NAMESPACE,
            crate::bridge::artifact::bridge_validation_config_schema(),
        ),
        (
            crate::server_metadata::CONFIG_NAMESPACE,
            crate::server_metadata::config::schema(),
        ),
    ] {
        store
            .register_schema(namespace, fields)
            .await
            .map_err(|error| {
                tracing::error!(%error, namespace, "Config schema registration failed");
                AppError::Unavailable
            })?;
    }
    Ok(Arc::new(store))
}

fn bridge_artifact_error(error: BridgeArtifactError) -> AppError {
    match &error {
        BridgeArtifactError::NotStopped => {
            AppError::Conflict("Instance must be stopped to manage the bridge".into())
        }
        BridgeArtifactError::Incompatible | BridgeArtifactError::Invalid(_) => {
            AppError::Invalid(error.to_string())
        }
        _ => AppError::Unavailable,
    }
}

fn bridge_instance_error(error: InstanceError) -> AppError {
    match &error {
        InstanceError::BridgeIncompatible => AppError::Invalid(error.to_string()),
        InstanceError::NotFound(_) => AppError::NotFound,
        InstanceError::NotStopped(_, _) => {
            AppError::Conflict("Instance must be stopped to manage the bridge".into())
        }
        _ => AppError::Unavailable,
    }
}

/// True when a manager completion error means no mc-bridge runtime is connected
/// (the instance is not running, or no bridge runtime was bound for it). Such a
/// request is unsupported, not a genuine failure, so the API layer surfaces it as
/// a distinct 409 instead of a generic 503.
fn bridge_completion_unavailable(error: &InstanceError) -> bool {
    matches!(
        error,
        InstanceError::LaunchFailed(message)
            if message == "Bridge unavailable" || message == "Bridge instance is not running"
    )
}

/// True when a console dispatch failure means the child is gone or its stdin is
/// unavailable (the instance is not running). Such a request is a state
/// conflict, not a genuine server error, so the API layer must answer 409 rather
/// than a misleading 503. The message prefix is defined by the manager's
/// [`crate::instance::CONSOLE_UNAVAILABLE`]; bridge failures keep their own
/// (genuine) `Unavailable` mapping.
fn console_dispatch_unavailable(error: &InstanceError) -> bool {
    matches!(
        error,
        InstanceError::LaunchFailed(message)
            if message.starts_with(crate::instance::CONSOLE_UNAVAILABLE)
    )
}

/// Serializes lifecycle decisions, while the core manager remains the sole child
/// owner. The repository never becomes authority to signal a persisted PID.
pub struct Application {
    config: ApplicationConfig,
    store: Arc<dyn ApplicationStore>,
    config_store: Arc<dyn ConfigStore>,
    server_metadata: Arc<crate::server_metadata::ServerMetadataService>,
    server_versions: Arc<crate::server_versions::ServerVersionCatalogService>,
    server_metadata_tasks: Arc<crate::api_server_metadata::ServerMetadataTaskHub>,
    system_tasks: Arc<crate::system_tasks::SystemTaskHub>,
    manager: Arc<ModpackInstanceManager>,
    bridge_artifacts: Arc<BridgeArtifactManager>,
    inspector: Arc<dyn ProcessInspector>,
    gate: Mutex<()>,
    active: Mutex<HashMap<String, RunRecord>>,
    pending: Mutex<HashMap<String, PendingCommit>>,
    mod_interlock: mod_interlock::Interlock,
    pub(crate) mod_status: crate::api_mods::status_stream::Hub,
    mod_operations: std::sync::OnceLock<Arc<crate::api_mods::operations::Operations>>,
    patch_jobs: Mutex<HashMap<String, Arc<patches::Job>>>,
    archive_slot: Arc<Mutex<()>>,
    lifecycle_workers: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    shutdown_signal: tokio::sync::watch::Sender<bool>,
    closing: AtomicBool,
    _supervisor_lock: File,
    _instance_root_lock: File,
}

impl Application {
    pub async fn initialize(config: ApplicationConfig, store: Arc<dyn ApplicationStore>) -> Result<Arc<Self>, AppError> {
        Self::initialize_with_inspector(config, store, Arc::new(LinuxProcessInspector)).await
    }

    pub async fn initialize_with_inspector(config: ApplicationConfig, store: Arc<dyn ApplicationStore>, inspector: Arc<dyn ProcessInspector>) -> Result<Arc<Self>, AppError> {
        std::fs::create_dir_all(&config.instances_root).map_err(|_| AppError::Unavailable)?;
        let parent = config.database_path.parent().ok_or_else(|| AppError::Invalid("Database needs a parent directory".into()))?;
        std::fs::create_dir_all(parent).map_err(|_| AppError::Unavailable)?;
        if parent.canonicalize().map_err(|_| AppError::Unavailable)?.starts_with(config.instances_root.canonicalize().map_err(|_| AppError::Unavailable)?) {
            return Err(AppError::Invalid("Database must be outside instance trees".into()));
        }
        let lock = File::options().read(true).write(true).create(true).truncate(false)
            .open(config.database_path.canonicalize().map_err(|_| AppError::Unavailable)?.with_extension("supervisor.lock")).map_err(|_| AppError::Unavailable)?;
        lock.try_lock().map_err(|_| AppError::Conflict("Another supervisor owns this application database".into()))?;
        let root_lock = File::options().read(true).write(true).create(true).truncate(false)
            .open(config.instances_root.canonicalize().map_err(|_| AppError::Unavailable)?.join(".mcs-supervisor.lock"))
            .map_err(|_| AppError::Unavailable)?;
        root_lock.try_lock().map_err(|_| AppError::Conflict("Another supervisor owns this instances root".into()))?;
        let manager = Arc::new(ModpackInstanceManager::new_with_bridge_config(crate::bridge::BridgeConfig {
            runtime_root: config.data_root().join("bridge-runtime"),
            ..Default::default()
        }));
        // The durable configuration store is created once and shared by the
        // config API, the fetcher and the installer for the whole process.
        let config_store = build_config_store(&config).await?;
        let server_metadata = crate::server_metadata::ServerMetadataService::open(
            config.data_root(),
            Some(config_store.clone()),
            None,
        )
        .map_err(|error| {
            tracing::error!(%error, "Server metadata catalog initialization failed");
            AppError::Unavailable
        })?;
        let server_versions =
            crate::server_versions::ServerVersionCatalogService::new(server_metadata.clone());
        let server_metadata_tasks = crate::api_server_metadata::ServerMetadataTaskHub::open(
            config.data_root(),
            server_metadata.clone(),
        );
        let system_tasks = crate::system_tasks::SystemTaskHub::new();
        // The artifact manager snapshots its validated size limit on startup.
        let bridge_artifacts = Arc::new(build_bridge_artifacts(&config, config_store.as_ref()).await?);
        store.recover_operations().await?;
        let patch_config=config.clone();
        tokio::task::spawn_blocking(move||patches::cleanup_stale_workspaces(&patch_config)).await.map_err(|_|AppError::Unavailable)??;
        for mut instance in store.list_instances().await? {
            // Repair pre-existing synthetic base-server provenance before the
            // manager (and every later read) observes it. Persisting once here
            // fixes legacy records durably instead of recomputing forever.
            let origin_repaired = normalize_synthetic_origin(&mut instance.metadata);
            let game_repaired = super::registration::repair_legacy_neoforge_game(&mut instance.metadata, &config.instances_root);
            let mut runs = store.list_runs(&instance.metadata.id, 1).await?;
            let unfinished = runs.first().is_some_and(|run| run.ended_at.is_none());
            if instance.metadata.pid.is_some() || matches!(instance.metadata.state, InstanceState::Starting | InstanceState::Running | InstanceState::Stopping) || unfinished {
                instance.metadata.state = InstanceState::Crashed;
                instance.metadata.pid = None;
                instance.metadata.updated_at = now();
                instance.recovery_required = true;
                instance.last_error = Some("Supervisor interrupted; process ownership is unknown. Explicit recovery is required; no stored PID was signalled.".into());
                if let Some(run) = runs.first_mut().filter(|run| run.ended_at.is_none()) {
                    run.outcome = "interrupted".into();
                    run.ended_at = Some(now());
                    run.error = instance.last_error.clone();
                    store.save_state(&instance, run).await?;
                } else { store.save_instance(instance.clone()).await?; }
            } else if origin_repaired || game_repaired {
                // Publish the repaired record to storage and the manager together.
                instance.metadata.updated_at = now();
                store.save_instance(instance.clone()).await?;
            }
            manager.restore_instance(instance.metadata).await?;
        }
        let app=Arc::new(Self { config, store, config_store, server_metadata, server_versions, server_metadata_tasks, system_tasks, manager, bridge_artifacts, inspector, gate: Mutex::new(()), active: Mutex::new(HashMap::new()), pending: Mutex::new(HashMap::new()), patch_jobs: Default::default(), archive_slot: Default::default(), lifecycle_workers: Default::default(), shutdown_signal: tokio::sync::watch::channel(false).0, closing: AtomicBool::new(false), mod_status: Default::default(), mod_interlock: Default::default(), mod_operations: std::sync::OnceLock::new(), _supervisor_lock: lock, _instance_root_lock: root_lock });
        app.mod_operations(); // Revalidate already-persisted executor-owned operations.
        Ok(app)
    }

    pub fn spawn_reconciler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(RECONCILE_INTERVAL);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let Some(app) = weak.upgrade() else { break; };
                if app.closing.load(Ordering::Acquire) { break; }
                let _guard = app.gate.lock().await;
                if let Err(error) = app.reconcile().await { tracing::error!(%error, "Lifecycle reconciliation failed; new starts fail closed until storage recovers"); }
            }
        })
    }

    /// Separate from process reconciliation: filesystem latency must not stall
    /// lifecycle supervision. All detected changes enter ordinary audited jobs.
    pub fn spawn_mod_watcher(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        crate::api_mods::operations::watch::spawn(Arc::downgrade(self))
    }

    pub(crate) fn is_closing(&self) -> bool { self.closing.load(Ordering::Acquire) }
    fn writable(&self) -> Result<(), AppError> {
        if self.closing.load(Ordering::Acquire) { Err(AppError::Unavailable) } else { Ok(()) }
    }

    /// Administrator-owned paths; installation callers cannot replace these roots.
    pub fn config(&self) -> &ApplicationConfig { &self.config }

    /// The one durable, process-wide configuration store. The config API writes
    /// here and the fetcher/installer read from the very same instance, so an
    /// accepted edit is observed at runtime without a restart.
    pub fn config_store(&self) -> Arc<dyn ConfigStore> { self.config_store.clone() }

    pub fn server_metadata(&self) -> Arc<crate::server_metadata::ServerMetadataService> {
        self.server_metadata.clone()
    }

    pub fn server_versions(&self) -> Arc<crate::server_versions::ServerVersionCatalogService> {
        self.server_versions.clone()
    }

    pub fn server_metadata_tasks(
        &self,
    ) -> Arc<crate::api_server_metadata::ServerMetadataTaskHub> {
        self.server_metadata_tasks.clone()
    }

    pub fn system_tasks(&self) -> Arc<crate::system_tasks::SystemTaskHub> {
        self.system_tasks.clone()
    }

    pub fn spawn_server_metadata_scheduler(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        crate::api_server_metadata::spawn_scheduler(self.clone())
    }

    pub(crate) fn mod_operations(self: &Arc<Self>) -> Arc<crate::api_mods::operations::Operations> {
        self.mod_operations.get_or_init(|| crate::api_mods::operations::Operations::new(Arc::downgrade(self))).clone()
    }

    pub fn syncing_mod_info(&self, id: &str) -> bool {
        self.mod_operations.get().is_some_and(|ops| ops.tasks.is_syncing(id))
    }

    pub(crate) async fn request_mod_operation(self: &Arc<Self>, id: &str, kind: crate::mod_operations::Kind, source: &str) -> Result<crate::mod_operations::View, AppError> {
        let _admission = self.mod_edit_lease(id).await?;
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if instance.last_error.as_deref().is_some_and(|error| error.starts_with("delete_pending:")) {
            return Err(AppError::Conflict("实例正在删除".into()));
        }
        let operations = self.mod_operations();
        match kind {
            crate::mod_operations::Kind::Sync => operations.tasks.sync(id, source),
            crate::mod_operations::Kind::Diagnose => operations.tasks.diagnose(id, source),
        }.map_err(AppError::Conflict)
    }

    /// Pin the registered incarnation and its status under the lifecycle gate.
    /// Tile fan-out does not reconcile every supervised process for every PNG.
    pub(crate) async fn world_read_context(&self, id: &str, status: bool) -> Result<(File, StoredInstance, Option<String>), AppError> {
        let _guard = self.gate.lock().await;
        if status { self.reconcile().await?; }
        let instance = self.store.get_instance(id).await?;
        let fd = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
            .map_err(|_| AppError::Conflict("实例目录不可访问".into()))?;
        let run = if status { self.active_run_log_id(id).await } else { None };
        Ok((fd, instance, run))
    }

    /// Pin the request's instance incarnation while registration/deletion is
    /// excluded. Keeping this FD alive prevents inode reuse after deletion.
    pub(crate) async fn pin_mod_write_instance(&self, id: &str) -> Result<File, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir)
            .map_err(|_| AppError::Conflict("实例目录不可用，请刷新后重试".into()))
    }

    fn check_mod_write_instance(instance: &StoredInstance, pinned: &File) -> Result<(), AppError> {
        use std::os::unix::fs::MetadataExt;
        let changed = || AppError::Conflict("实例已删除或重建，请刷新后重试".into());
        let current = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(|_| changed())?;
        let expected = pinned.metadata().map_err(|_| changed())?;
        let actual = current.metadata().map_err(|_| changed())?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) { return Err(changed()); }
        Ok(())
    }

    /// Local metadata clear/mutation only; no network work may hold this gate.
    /// Validate the pinned incarnation before exposing the lock-local snapshot.
    pub(crate) async fn mod_metadata_write<T, F: std::future::Future<Output = Result<T, AppError>>>(&self, id: &str, pinned: &File, work: impl FnOnce(StoredInstance) -> F) -> Result<T, AppError> {
        self.mod_task_admission(id, pinned, |instance| async {
            if self.mod_operations.get().is_some_and(|ops| ops.tasks.busy(id)) {
                return Err(AppError::Conflict("请先取消正在进行的模组任务，并等待它结束".into()));
            }
            work(instance).await
        }).await
    }

    /// Short, incarnation-bound task admission/audit only. Native work and its
    /// drain must run AFTER this gate is released; this does not authorize files
    /// publication or reading a cache concurrently with an active native writer.
    pub(crate) async fn mod_task_admission<T, F: std::future::Future<Output = Result<T, AppError>>>(&self, id: &str, pinned: &File, work: impl FnOnce(StoredInstance) -> F) -> Result<T, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        Self::check_mod_write_instance(&instance, pinned)?;
        if instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) {
            return Err(AppError::Conflict("实例正在删除".into()));
        }
        work(instance).await
    }

    pub(crate) async fn mod_files_write<T, E: From<AppError>, F: std::future::Future<Output = Result<T, E>>>(&self, id: &str, pinned: &File, work: impl FnOnce(StoredInstance) -> F) -> Result<T, E> {
        let _lease = self.mutation_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable().map_err(E::from)?;
        self.reconcile().await.map_err(E::from)?;
        let instance = self.store.get_instance(id).await.map_err(|error| E::from(AppError::from(error)))?;
        Self::check_mod_write_instance(&instance, pinned).map_err(E::from)?;
        if instance.recovery_required {
            return Err(E::from(AppError::Conflict("实例进程归属未知，请先确认实例已停止并完成恢复".into())));
        }
        if !matches!(instance.metadata.state, InstanceState::Stopped | InstanceState::Crashed) {
            return Err(E::from(AppError::Conflict("实例正在运行中或切换状态，请先停止实例".into())));
        }
        if self.mod_operations.get().is_some_and(|ops| ops.tasks.busy(id)) {
            return Err(E::from(AppError::Conflict("请先取消正在进行的模组任务，并等待它结束".into())));
        }
        if instance.metadata.pid.is_some() || instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) {
            return Err(E::from(AppError::Conflict("实例未安全停止或正在删除".into())));
        }
        self.inspector.ensure_stopped(&instance.metadata.instance_dir).map_err(E::from)?;
        work(instance).await
    }

    /// Called only inside mod_files_write's lifecycle lease. Conservative global
    /// reserve for one maximum-sized backup bundle across registered instances.
    pub(crate) async fn check_file_backup_budget(&self, reserve: u64) -> Result<(), AppError> {
        let instances = self.store.list_instances().await?;
        tokio::task::spawn_blocking(move || {
            let mut total = 0u64;
            for instance in instances {
                let fd = crate::instance::manager::open_directory_nofollow(&instance.metadata.instance_dir).map_err(|_| AppError::Unavailable)?;
                let bytes = crate::instance_files::Root::backup_bytes_at(fd).map_err(|_| AppError::Unavailable)?;
                total = total.saturating_add(bytes);
                if total.saturating_add(reserve).saturating_add(8192) > 100 * 1024 * 1024 {
                    return Err(AppError::Conflict("实例文件备份达到全局100MiB预算，请先由运维归档".into()));
                }
            }
            Ok(())
        }).await.map_err(|_| AppError::Unavailable)?
    }

    /// Suggest an editable ID, not a reservation. The installer must exclusively
    /// create its destination; registration rechecks collisions under the gate.
    pub async fn suggest_instance_id(&self, name: &str) -> Result<String, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        super::registration::validate_name(name)?;
        let mut stem: String = name.chars().map(|c| {
            if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }
        }).collect();
        stem = stem.trim_matches('-').chars().take(39).collect();
        if stem.is_empty() { stem = "instance".into(); }
        let existing = self.store.list_instances().await?;
        for _ in 0..16 {
            let mut entropy = [0u8; 12];
            File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut entropy)).map_err(|_| AppError::Unavailable)?;
            let suffix: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
            let id = format!("{stem}-{suffix}");
            if !existing.iter().any(|item| item.metadata.id == id)
                && !self.config.instances_root.join(&id).try_exists().map_err(|_| AppError::Unavailable)? {
                return Ok(id);
            }
        }
        Err(AppError::Conflict("Unable to allocate a unique instance ID".into()))
    }

    /// Internal installer handoff, deliberately not a deserializable public
    /// LaunchSpec registration API. Never starts a process.
    pub async fn register_install_result(&self, name: String, result: crate::installer::InstallResult) -> Result<StoredInstance, AppError> {
        self.register_install_result_logged(name, result, None).await
    }

    pub(crate) async fn register_install_result_logged(&self, name: String, result: crate::installer::InstallResult, installation_log: Option<String>) -> Result<StoredInstance, AppError> {
        // Provenance is captured before the installer result is consumed by the
        // metadata builder; it feeds the `install` timeline event below.
        let provenance = result.receipt.modpack_origin.clone();
        let instance = {
            let _guard = self.gate.lock().await;
            self.writable()?;
            self.reconcile().await?;
            let metadata = super::registration::installed_metadata(name, result, &self.config).await?;
            self.commit_registration(metadata).await?
        };
        // Best-effort bridge installation *after* the durable registration. A
        // bridge that cannot be installed must NEVER fail the instance install;
        // the operator can retry through the bridge API once the store is fixed.
        if let Err(error) = self.install_bridge(&instance.metadata.id).await {
            tracing::warn!(%error, instance = %instance.metadata.id, "Best-effort bridge installation failed; registration preserved");
        }
        let mut details = match &provenance {
            Some(origin) => json!({"provider": origin.provider, "project_id": origin.project_id}),
            None => json!({}),
        };
        if let Some(text) = installation_log {
            let log_id = crate::operation_id("install");
            self.begin_scan_log(&instance.metadata.id, &log_id, "安装任务留存的最近进度记录\n").await?;
            let lines: Vec<_> = text.lines().map(str::to_owned).collect();
            self.append_scan_log(&instance.metadata.id, &log_id, &lines).await?;
            self.finish_scan_log(&instance.metadata.id, &log_id, &["安装文件校验及实例注册已完成；未启动游戏进程".into()]).await?;
            details["log_kind"] = json!("scan");
            self.record_mod_event(&instance.metadata.id, "install", format!("已安装实例 {}", instance.metadata.name), Some(log_id), details).await?;
            return Ok(instance);
        }
        self.record_event(
            &instance.metadata.id,
            "install",
            format!("已安装实例 {}", instance.metadata.name),
            None,
            details,
        )
        .await;
        Ok(instance)
    }

    pub async fn register(&self, request: RegisterInstance) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let metadata = request.metadata(&self.config).await?;
        self.commit_registration(metadata).await
    }

    // Call only while holding gate: durable uniqueness precedes manager restore.
    async fn commit_registration(&self, metadata: crate::instance::InstanceMetadata) -> Result<StoredInstance, AppError> {
        self.inspector.ensure_stopped(&metadata.instance_dir)?;
        // Reject nested trees as well as exact duplicates, so two registrations
        // cannot write the same world's descendants concurrently.
        for existing in self.store.list_instances().await? {
            if existing.metadata.id == metadata.id {
                return Err(AppError::Conflict("Instance ID already exists".into()));
            }
            if existing.metadata.instance_dir.starts_with(&metadata.instance_dir) || metadata.instance_dir.starts_with(&existing.metadata.instance_dir) {
                return Err(AppError::Conflict("Instance directory overlaps an existing registration".into()));
            }
        }
        let mut instance = StoredInstance { metadata, last_error: None, recovery_required: false };
        self.store.insert_instance(instance.clone()).await?;
        // The process cannot start until the durable insert succeeds. Restoration
        // failure is fatal to this registration, never permission to spawn.
        self.manager.restore_instance(instance.metadata.clone()).await?;
        {
            let data_root = self.config.data_root().to_owned();
            let inst_id = instance.metadata.id.clone();
            let inst_dir = instance.metadata.instance_dir.clone();
            let mc_ver = instance.metadata.mc_version.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = crate::foundation_cache::record_instance(
                    &data_root,
                    &inst_id,
                    &inst_dir,
                    Some(&mc_ver),
                ) {
                    tracing::debug!(instance = %inst_id, error = %e, "Foundation cache instance reference update skipped");
                }
            });
        }
        crate::instance::pack_icon::project(&mut instance.metadata);
        Ok(instance)
    }

    // Under the lifecycle gate: flush older pending commits first so they cannot
    // subsequently overwrite a rename, and do not resurrect pending deletions.
    async fn editable_presentation(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let instance = self.store.get_instance(id).await?;
        if instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) {
            return Err(AppError::Conflict("Instance is being deleted".into()));
        }
        Ok(instance)
    }

    pub(crate) async fn rename_instance(&self, id: &str, name: String) -> Result<(), AppError> {
        super::registration::validate_name(&name)?;
        let _guard = self.gate.lock().await;
        let mut instance = self.editable_presentation(id).await?;
        let updated_at = now();
        instance.metadata.name = name.clone();
        instance.metadata.updated_at = updated_at.clone();
        self.store.save_instance(instance).await?;
        self.manager.set_display_name(id, name, updated_at).await?;
        Ok(())
    }

    pub(crate) async fn replace_icon(&self, id: &str, icon: crate::mod_enrichment::AssetBytes) -> Result<(), AppError> {
        let _guard = self.gate.lock().await;
        let instance = self.editable_presentation(id).await?;
        let directory = canonical_child(&instance.metadata.instance_dir, &self.config.instances_root)?;
        if directory != instance.metadata.instance_dir { return Err(AppError::Conflict("Registered directory has changed".into())); }
        crate::instance::pack_icon::save(&directory, &icon).map_err(|_| AppError::Unavailable)
    }

    pub async fn pack_icon(&self, id: &str) -> Result<Option<crate::mod_enrichment::AssetBytes>, AppError> {
        let (directory, source) = {
            let _guard = self.gate.lock().await;
            let instance = self.store.get_instance(id).await?;
            if instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) { return Err(AppError::NotFound) }
            let root = self.config.instances_root.canonicalize().map_err(|_| AppError::Unavailable)?;
            let directory = instance.metadata.instance_dir.canonicalize().map_err(|_| AppError::NotFound)?;
            if directory == root || !directory.starts_with(root) || directory != instance.metadata.instance_dir { return Err(AppError::NotFound) }
            if let Some(icon) = crate::instance::pack_icon::ensure(&directory, None).await.map_err(|_| AppError::NotFound)? { return Ok(Some(icon)) }
            let source = instance.metadata.modpack_info.as_ref().filter(|o| !o.disabled).and_then(|o| o.icon_url.clone());
            (directory, source)
        };
        // Never hold the lifecycle gate over a CDN request. Recheck registration
        // before persisting, so deletion cannot race a lazy icon write.
        let scratch = self.config.instances_root.parent().unwrap_or(&self.config.instances_root);
        let Some(icon) = crate::instance::pack_icon::download(scratch, source.as_deref()).await else { return Ok(None) };
        let _guard = self.gate.lock().await;
        let current = self.store.get_instance(id).await?;
        if current.metadata.instance_dir != directory || current.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:"))
            || current.metadata.modpack_info.as_ref().filter(|o| !o.disabled).and_then(|o| o.icon_url.as_deref()) != source.as_deref() { return Err(AppError::NotFound) }
        // Re-check local bytes *under the same gate as uploads*, after the CDN await.
        crate::instance::pack_icon::finish_lazy_download(&directory, icon).map(Some).map_err(|_| AppError::NotFound)
    }

    pub async fn list(&self) -> Result<Vec<StoredInstance>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let mut instances = self.store.list_instances().await?;
        // Read-only repair for records that appeared after startup (or predate
        // the startup loop). Never writes on read; the durable copy is fixed by
        // the startup loop or by the next lifecycle write.
        for instance in &mut instances {
            normalize_synthetic_origin(&mut instance.metadata);
            crate::instance::pack_icon::project(&mut instance.metadata);
        }
        Ok(instances)
    }
    /// Passive read for status subscribers: do not drive lifecycle reconciliation.
    pub(crate) async fn mod_status_instance(&self, id: &str, actor: &str) -> Result<(StoredInstance,u64), AppError> {
        Ok(self.store.mod_status_instance(id,actor).await?)
    }
    pub async fn get(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        normalize_synthetic_origin(&mut instance.metadata);
        crate::instance::pack_icon::project(&mut instance.metadata);
        Ok(instance)
    }

    pub async fn send_message(&self, id: &str, message: &str) -> Result<(), AppError> {
        self.manager.send_say(id,message).await.map_err(|error| match error {
            InstanceError::ServerChatUnavailable=>AppError::Conflict(error.to_string()),
            InstanceError::NotFound(_)=>AppError::NotFound,
            error if console_dispatch_unavailable(&error)=>AppError::Conflict("Instance is not running; console stdin is unavailable".into()),
            _=>AppError::Unavailable,
        })
    }
    pub(crate) async fn delete_message_run(&self, id: &str, run_id: &str) -> Result<(), AppError> {
        crate::messages::valid_id(run_id).map_err(|_| AppError::Invalid("Invalid message run id".into()))?;
        // Keep start and instance deletion/re-registration excluded through unlink. Do not
        // detach filesystem work that could outlive this guard on request cancellation.
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if self.manager.message_capture(id).await.is_some_and(|c| c.run_id == run_id) {
            return Err(AppError::Conflict("Cannot delete the current message run".into()));
        }
        crate::messages::delete_run(&instance.metadata.instance_dir, run_id).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound { AppError::NotFound } else { AppError::Unavailable }
        })
    }
    pub async fn message_capture(&self, id: &str) -> Option<Arc<crate::messages::MessageCapture>> {
        self.manager.message_capture(id).await
    }
    pub async fn message_status(&self, id: &str) -> Result<serde_json::Value, AppError> {
        self.manager.message_status(id).await.map_err(|error| match error {
            InstanceError::NotFound(_) => AppError::NotFound, _ => AppError::Unavailable,
        })
    }
    /// Read-only bridge telemetry for the instance metrics view.
    ///
    /// A thin passthrough: no lifecycle gate and no mutation, exactly like
    /// [`Self::check_for_update`]. `NotFound` means the manager does not know the
    /// instance; every other manager failure is `Unavailable`, never a client
    /// error. `Ok(None)` means the mc-bridge is not connected (or not installed)
    /// and is *not* an error. The raw snapshot is returned unchanged; the API
    /// layer projects the bounded, untyped JSON defensively and never invents a
    /// missing value.
    pub async fn bridge_telemetry(&self, id: &str) -> Result<Option<crate::bridge::TelemetrySnapshot>, AppError> {
        match self.manager.bridge_telemetry(id).await {
            Ok(snapshot) => Ok(snapshot),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) => {
                tracing::error!(%error, "Bridge telemetry read failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Ordinary console input goes to the current child. Route the literal
    /// vanilla stop command through owned lifecycle admission; acknowledging an
    /// input line alone would release its lease before the child had exited.
    pub async fn send_console_command(self: &Arc<Self>, id: &str, command: &str) -> Result<(), AppError> {
        if crate::instance::manager::is_console_stop(command) {
            return self.submit_lifecycle_action(id, "stop", 0, "console", false).await.map(|_| ());
        }
        match self.manager.send_command(id, command).await {
            Ok(()) => Ok(()),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(InstanceError::LifecycleBusy) => Err(InstanceError::LifecycleBusy.into()),
            Err(error) if console_dispatch_unavailable(&error) => Err(AppError::Conflict(
                "Instance is not running; console stdin is unavailable".into(),
            )),
            Err(error) => {
                tracing::error!(%error, "Console command dispatch failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Structured response only: unlike console input, never fall back to stdin.
    pub(crate) async fn run_bridge_command(&self, id: &str, command: &str) -> Result<crate::bridge::CommandResult, AppError> {
        self.writable()?;
        self.manager.bridge_command(id, command).await.map_err(|error| match error {
            InstanceError::NotFound(_) => AppError::NotFound,
            error if bridge_completion_unavailable(&error) => AppError::Conflict("Bridge unavailable".into()),
            error => {
                tracing::warn!(%error, "Bridge command dispatch failed");
                AppError::Unavailable
            }
        })
    }

    /// Tab-complete a console buffer through the connected mc-bridge runtime.
    ///
    /// A thin passthrough like [`Self::send_console_command`]: no lifecycle gate
    /// and no persisted-state mutation. `NotFound` means the manager does not
    /// know the instance. When no bridge runtime is connected (the instance is
    /// not running, or the bridge is not bound), the error is surfaced as
    /// `Conflict` so the API layer can answer with a clear "completion
    /// unsupported" 409 rather than a 200 empty list or a misleading 503. Every
    /// other manager failure is a genuine `Unavailable`.
    pub async fn complete_console_command(
        &self,
        id: &str,
        buffer: &str,
        cursor: usize,
    ) -> Result<crate::bridge::CompletionResult, AppError> {
        match self.manager.complete_command(id, buffer, cursor).await {
            Ok(result) => Ok(result),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) if bridge_completion_unavailable(&error) => Err(AppError::Conflict(
                "Tab completion requires a connected mc-bridge runtime".into(),
            )),
            Err(error) => {
                tracing::error!(%error, "Console completion failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Read-only modpack update check against the instance's recorded platform
    /// provenance. A missing instance is `NotFound`; any remote lookup failure
    /// (network, provider error) is `Unavailable`, never a client error. Like
    /// `preflight`, this does not take the lifecycle gate because it performs a
    /// network round-trip and mutates no state.
    pub async fn check_for_update(&self, id: &str, fetcher: &dyn ArtifactFetcher) -> Result<Option<ModpackUpdateNotice>, AppError> {
        match self.manager.check_for_updates(id, fetcher).await {
            Ok(notice) => Ok(notice),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) => {
                tracing::error!(%error, "Modpack update check failed");
                Err(AppError::Unavailable)
            }
        }
    }

    /// Best-effort bridge presence check for a start. Call ONLY while the
    /// lifecycle gate is already held: it must never take the gate itself, and
    /// the public [`Self::install_bridge`] would deadlock from inside `start`.
    ///
    /// An instance without a derivable bridge target (vanilla, an unsupported
    /// loader, an unprobeable Java) or an artifact store with no compatible build
    /// simply has no bridge; that is a normal unsupported case, not a failure.
    /// Any install error is logged and swallowed so a bridge problem can never
    /// turn a successful start into an error. On success the manager records the
    /// in-memory `ManagedBridge` binding that `prepare_bridge` needs to bind the
    /// IPC runtime at launch (and that is otherwise lost on a supervisor restart).
    async fn ensure_bridge_locked(&self, id: &str, policy: BridgeWritePolicy) -> Result<(), AppError> {
        if let Some(inst) = self.manager.get_instance(id).await {
            let disabled_marker = inst.instance_dir.join(".mcs/bridge-disabled");
            if disabled_marker.exists() {
                return Ok(());
            }
            match self.bridge_artifacts.inspect_installed(&inst) {
                Ok(Some(receipt)) => {
                    self.manager.bind_bridge_selected(id, self.bridge_artifacts.clone(), &receipt.artifact_id, policy)
                        .await.map_err(bridge_instance_error)?;
                    return Ok(());
                }
                Err(error) if policy == BridgeWritePolicy::VerifyOnly => return Err(bridge_artifact_error(error)),
                _ => (),
            }
        }
        if policy == BridgeWritePolicy::VerifyOnly { return Ok(()); }
        if let Some(inst) = self.manager.get_instance(id).await {
            if !crate::server_versions::policy::evaluate_mc_version(&inst.mc_version).bridge_supported {
                return Ok(());
            }
        }
        let target = match self.manager.resolve_bridge_target(id).await {
            Ok(target) => target,
            Err(_) => return Ok(()),
        };
        let manifest = match self.bridge_artifacts.select_preferred(&target) {
            Ok(manifest) => manifest,
            Err(BridgeArtifactError::Incompatible) => return Ok(()),
            Err(_) => return Ok(()),
        };
        if let Err(error) = self
            .manager
            .install_bridge(id, self.bridge_artifacts.clone(), &manifest.artifact_id, target)
            .await
        {
            tracing::warn!(%error, instance = id, "Best-effort bridge installation before start failed; starting without the bridge");
        }
        Ok(())
    }

    /// Install (or update) the managed bridge on a stopped instance. Resolves the
    /// exact target, selects the newest compatible artifact deterministically and
    /// delegates the install to the manager under its lifecycle guard.
    pub async fn install_bridge(&self, id: &str) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        self.install_bridge_with_operation(id, None).await
    }

    pub(crate) async fn install_bridge_with_operation(
        &self, id: &str, operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let eval = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
            if !eval.bridge_supported {
                return Err(AppError::Invalid(format!(
                    "Minecraft {} 低于 Bridge 支持的最低版本 {}（自动匹配已停用，仍可手动选择历史桥接包）",
                    inst.mc_version, eval.min_supported_version
                )));
            }
        }
        let target = self.manager.resolve_bridge_target(id).await.map_err(bridge_instance_error)?;
        let manifest = self.bridge_artifacts.select_preferred(&target).map_err(bridge_artifact_error)?;
        let receipt = self.manager
            .install_bridge(id, self.bridge_artifacts.clone(), &manifest.artifact_id, target)
            .await
            .map_err(bridge_instance_error)?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let _ = std::fs::remove_file(inst.instance_dir.join(".mcs/bridge-disabled"));
        }
        self.record_bridge_operation(
            id, "bridge_install", "已安装 Bridge",
            json!({"artifact_id": receipt.artifact_id.clone(), "bridge_version": receipt.bridge_version.clone()}),
            operation,
        ).await;
        Ok(receipt)
    }

    /// Manually install (or replace) the managed bridge using a caller-selected `artifact_id`.
    pub async fn install_bridge_artifact(
        &self,
        id: &str,
        artifact_id: &str,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        self.install_bridge_artifact_with_operation(id, artifact_id, None).await
    }

    pub(crate) async fn install_bridge_artifact_with_operation(
        &self, id: &str, artifact_id: &str,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<crate::bridge::artifact::BridgeInstallReceipt, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        if !crate::bridge::artifact::safe_artifact_id(artifact_id) {
            return Err(AppError::Invalid("Invalid bridge artifact ID".into()));
        }
        let receipt = self
            .manager
            .install_bridge_selected(id, self.bridge_artifacts.clone(), artifact_id)
            .await
            .map_err(bridge_instance_error)?;
        if let Some(inst) = self.manager.get_instance(id).await {
            let _ = std::fs::remove_file(inst.instance_dir.join(".mcs/bridge-disabled"));
        }
        self.record_bridge_operation(
            id, "bridge_install", "已安装 Bridge",
            json!({"artifact_id": receipt.artifact_id.clone(), "bridge_version": receipt.bridge_version.clone(), "manual": true}),
            operation,
        ).await;
        Ok(receipt)
    }

    /// Remove the managed bridge. `false` when none was managed. Holds the
    /// lifecycle gate so it cannot race a launch.
    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, AppError> {
        self.uninstall_bridge_with_operation(id, None).await
    }

    pub(crate) async fn uninstall_bridge_with_operation(
        &self, id: &str, operation: Option<&mut crate::short_operation::ShortOperation>,
    ) -> Result<bool, AppError> {
        let _lease = self.mutation_lease(id)?;
        let _admission = self.mod_edit_lease(id).await?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        // Capture the binding before removal so the event can name what was removed.
        let mut installation = self.manager.bridge_installation(id).await.map_err(bridge_instance_error)?;
        if installation.is_none() {
            if let Some(inst) = self.manager.get_instance(id).await {
                if let Ok(Some(receipt)) = self.bridge_artifacts.inspect_installed(&inst) {
                    installation = Some(crate::instance::BridgeInstallationStatus {
                        artifact_id: receipt.artifact_id,
                        bridge_version: receipt.bridge_version,
                        enabled: true,
                    });
                }
            }
        }
        let removed = self
            .manager
            .uninstall_bridge_with_store(id, &self.bridge_artifacts)
            .await
            .map_err(bridge_instance_error)?;
        if removed {
            if let Some(inst) = self.manager.get_instance(id).await {
                let mcs_dir = inst.instance_dir.join(".mcs");
                let _ = std::fs::create_dir_all(&mcs_dir);
                let _ = std::fs::write(mcs_dir.join("bridge-disabled"), b"1\n");
            }
            let details = match &installation {
                Some(status) => json!({"artifact_id": status.artifact_id, "bridge_version": status.bridge_version}),
                None => json!({}),
            };
            self.record_bridge_operation(id, "bridge_uninstall", "已卸载 Bridge", details, operation).await;
        } else if operation.is_some() {
            self.record_bridge_operation(id, "bridge_uninstall", "Bridge 未安装，无需卸载", json!({"removed": false}), operation).await;
        }
        Ok(removed)
    }

    /// Exact association supplied by the disconnect-owned handler, never inferred
    /// from event time or the latest scan. Legacy callers keep their existing audit.
    async fn record_bridge_operation(
        &self, id: &str, kind: &str, message: &str, mut details: serde_json::Value,
        operation: Option<&mut crate::short_operation::ShortOperation>,
    ) {
        let Some(operation) = operation else {
            self.record_event(id, kind, message, None, details).await;
            return;
        };
        details["unified_operation_id"] = json!(operation.id());
        let log = crate::operation_id("bridge");
        let log_id = match self.begin_scan_log(id, &log, "Bridge 操作记录\n").await {
            Ok(()) => {
                // Exclusive creation succeeded: only now may history own this log.
                if operation.claim_created_scan(self, &log).await.is_err() {
                    operation.warning("bridge_log_association_pending");
                }
                if self.finish_scan_log(id, &log, &[message.into(), "操作完成".into()]).await.is_err() {
                    operation.warning("bridge_log_footer_failed");
                }
                details["log_kind"] = json!("scan");
                Some(log)
            }
            Err(_) => {
                operation.warning("bridge_log_create_failed");
                None
            }
        };
        // Avoid record_event's automatic fallback log generation on create error.
        // This event still has an exact operation association if no log was created.
        if self.record_mod_event(id, kind, message, log_id, details).await.is_err() {
            operation.warning("bridge_event_write_failed");
        }
    }

    /// Read-only bridge lifecycle status. Never mutates the instance or store.
    /// `compatible`/`reason` come from resolving the target and selecting an
    /// artifact; an incompatible instance reports why instead of an error.
    pub async fn bridge_status(&self, id: &str) -> Result<BridgeStatusView, AppError> {
        let mut installation = self.manager.bridge_installation(id).await.map_err(bridge_instance_error)?;
        let inst = self.manager.get_instance(id).await.ok_or(AppError::NotFound)?;
        if installation.is_none() {
            if let Ok(Some(receipt)) = self.bridge_artifacts.inspect_installed(&inst) {
                installation = Some(crate::instance::BridgeInstallationStatus {
                    artifact_id: receipt.artifact_id,
                    bridge_version: receipt.bridge_version,
                    enabled: true,
                });
            }
        }
        let eval = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
        let (compatible, match_basis, reason) = if !eval.bridge_supported {
            (
                false,
                None,
                Some(format!(
                    "Minecraft {} 低于 Bridge 支持的最低版本 {}（自动匹配已停用，仍可手动选择历史桥接包）",
                    inst.mc_version, eval.min_supported_version
                )),
            )
        } else {
            match self.manager.resolve_bridge_target(id).await {
                Ok(target) => match self.bridge_artifacts.select_preferred_ranked(&target) {
                    Ok(ranked) => (true, Some(ranked.basis.to_string()), None),
                    Err(BridgeArtifactError::Incompatible) => {
                        (false, None, Some("无匹配的桥构建".to_string()))
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Bridge artifact selection failed");
                        (false, None, Some(error.to_string()))
                    }
                },
                Err(InstanceError::NotFound(_)) => return Err(AppError::NotFound),
                Err(error) => (false, None, Some(error.to_string())),
            }
        };
        Ok(BridgeStatusView {
            installed: installation.is_some(),
            enabled: installation.as_ref().map(|status| status.enabled).unwrap_or(false),
            artifact_id: installation.as_ref().map(|status| status.artifact_id.clone()),
            bridge_version: installation.as_ref().map(|status| status.bridge_version.clone()),
            compatible,
            reason,
            mc_supported: eval.supported,
            bridge_supported: eval.bridge_supported,
            match_basis,
            policy_reason: eval.reason,
            policy_reason_code: eval.reason_code.map(str::to_owned),
        })
    }

    pub(crate) fn bridge_store(&self) -> Arc<BridgeArtifactManager> {
        self.bridge_artifacts.clone()
    }

    pub(crate) async fn bridge_recommendations(
        &self,
        id: &str,
    ) -> Result<(Vec<crate::bridge::artifact::RankedArtifact>, crate::server_versions::McVersionPolicyEvaluation), AppError> {
        let inst = self.manager.get_instance(id).await.ok_or(AppError::NotFound)?;
        let mc_policy = crate::server_versions::policy::evaluate_mc_version(&inst.mc_version);
        if !mc_policy.bridge_supported {
            return Ok((Vec::new(), mc_policy));
        }
        let target = self
            .manager
            .resolve_bridge_target(id)
            .await
            .map_err(bridge_instance_error)?;
        let store = self.bridge_store();
        let artifacts = tokio::task::spawn_blocking(move || store.ranked_files(&target))
            .await
            .map_err(|_| AppError::Unavailable)?
            .map_err(bridge_artifact_error)?;
        Ok((artifacts, mc_policy))
    }

    /// List every valid bridge artifact in the private store, newest first.
    ///
    /// Read-only, so (like [`Self::bridge_status`]) it does not take the
    /// lifecycle gate. A store that cannot be scanned is `Unavailable`, never a
    /// fabricated empty list. Errors map like the other bridge methods.
    pub async fn list_bridge_artifacts(&self) -> Result<Vec<BridgeArtifactManifest>, AppError> {
        self.bridge_artifacts.list().map_err(bridge_artifact_error)
    }

    /// Remove one bridge artifact: its manifest, and its CAS object when no other
    /// manifest still references it. This mutates private store state, so it
    /// holds the lifecycle gate exactly like [`Self::uninstall_bridge`]. Errors
    /// map like the other bridge methods.
    pub async fn remove_bridge_artifact(&self, artifact_id: &str) -> Result<bool, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        self.bridge_artifacts.remove(artifact_id).map_err(bridge_artifact_error)
    }

    pub(crate) async fn active_run_log_id(&self, id: &str) -> Option<String> {
        self.manager.active_run_log_id(id).await
    }

    pub(crate) async fn delete_run_log(&self, id: &str, log_id: &str) -> Result<(), AppError> {
        if !crate::instance::valid_run_log_id(log_id) {
            return Err(AppError::Invalid("Invalid run log id".into()));
        }
        // Keep start/delete/re-registration excluded until unlink completes,
        // including on request cancellation. Do not detach this operation.
        let _guard = self.gate.lock().await;
        self.writable()?;
        let instance = self.store.get_instance(id).await?;
        if self.active_run_log_id(id).await.as_deref() == Some(log_id) {
            return Err(AppError::Conflict("Cannot delete the active run log".into()));
        }
        crate::api_logs::unlink_run_log(&instance.metadata.instance_dir, log_id).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound { AppError::NotFound } else {
                tracing::warn!(%error, "Run log deletion failed");
                AppError::Unavailable
            }
        })
    }

    pub async fn runs(&self, id: &str) -> Result<Vec<RunRecord>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        self.store.get_instance(id).await?;
        Ok(self.store.list_runs(id, 100).await?)
    }
    /// Newest-first durable lifecycle timeline for one instance. An unknown
    /// instance is `NotFound`; `limit` is clamped by the store.
    pub async fn events(&self, id: &str, limit: u32) -> Result<Vec<InstanceEvent>, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        self.store.get_instance(id).await?;
        Ok(self.store.list_events(id, limit).await?)
    }

    /// Best-effort lifecycle timeline append. A recording failure is logged and
    /// never propagated: the underlying lifecycle operation must still succeed.
    async fn record_event(
        &self,
        instance_id: &str,
        kind: &str,
        message: impl Into<String>,
        log_id: Option<String>,
        details: serde_json::Value,
    ) {
        let message = message.into();
        let mut log_id = log_id;
        let mut details = details;
        if log_id.is_none() && matches!(kind, "bridge_install" | "bridge_replace" | "bridge_uninstall") {
            let id = crate::operation_id("bridge");
            let audit = async {
                self.begin_scan_log(instance_id, &id, "Bridge 操作记录\n").await?;
                self.finish_scan_log(instance_id, &id, &[message.clone(), "操作完成".into()]).await
            }.await;
            match audit {
                Ok(()) => { log_id = Some(id); details["log_kind"] = json!("scan"); }
                Err(error) => tracing::warn!(%error, %instance_id, "Bridge operation log could not be persisted"),
            }
        }
        let event = InstanceEvent {
            id: 0,
            instance_id: instance_id.to_owned(),
            kind: kind.to_owned(),
            created_at: now(),
            log_id,
            message,
            details,
        };
        if let Err(error) = self.store.append_event(event).await {
            tracing::warn!(%error, instance = instance_id, kind, "Failed to record instance event; lifecycle operation preserved");
        }
    }

    /// Current run-log id used to link a timeline event to its process log.
    ///
    /// A live run reports its current log; once the child has exited (a crash is
    /// only detected after exit) the manager no longer calls it "current", so
    /// fall back to the newest retained run log, which is the run that ended.
    async fn current_log_id(&self, id: &str) -> Option<String> {
        if let Some(info) = self.manager.current_run_log(id).await {
            return Some(info.id);
        }
        self.manager
            .list_run_logs(id)
            .await
            .ok()
            .and_then(|logs| logs.into_iter().next())
            .map(|info| info.id)
    }
    pub async fn preflight(&self, id: &str) -> Result<crate::instance::preflight::PreflightReport, AppError> {
        let _guard = self.gate.lock().await;
        let instance = self.store.get_instance(id).await?;
        self.validate_paths(&instance).await?;
        let _admission = self.mod_launch_lease(&instance).await?;
        self.check_mod_additions_before_start(&instance).await?;
        Ok(self.manager.run_preflight(id).await?)
    }

    /// Called while the lifecycle gate is held. An unreadable or unfinished
    /// publication journal is not proof that the mods directory is safe to run.
    async fn check_mod_additions_before_start(&self, instance: &StoredInstance) -> Result<(), AppError> {
        if self.mod_operations.get().is_some_and(|ops| ops.additions.busy(&instance.metadata.id)) {
            return Err(AppError::Conflict("请先等待模组新增任务结束，或取消后等待其完全退出".into()));
        }
        let dir = instance.metadata.instance_dir.clone();
        let pending = tokio::task::spawn_blocking(move || {
            crate::api_mods::additions::storage::pending_commit(&dir)
        }).await.map_err(|_| AppError::Unavailable)?
            .map_err(AppError::Conflict)?;
        if pending {
            return Err(AppError::Conflict("存在未完成的模组发布记录，请先核对并恢复模组操作，暂不能启动实例".into()));
        }
        Ok(())
    }

    async fn validate_paths(&self, instance: &StoredInstance) -> Result<(), AppError> {
        let meta = &instance.metadata;
        let dir = canonical_child(&meta.instance_dir, &self.config.instances_root)?;
        if dir != meta.instance_dir || meta.launch_spec.working_dir != dir {
            return Err(AppError::Invalid("Registered directory has changed".into()));
        }
        let java = meta.launch_spec.java_path.canonicalize().map_err(|_| AppError::Invalid("Java executable is unavailable".into()))?;
        if java != meta.launch_spec.java_path || !self.config.contains_java(&java) {
            return Err(AppError::Invalid("Registered Java path has changed".into()));
        }
        let args = &meta.launch_spec.jvm_args;
        let jar = args.windows(2).find(|pair| pair[0] == "-jar").map(|pair| pair[1].as_str());
        let file = jar.or_else(|| args.iter().find_map(|arg| arg.strip_prefix('@')))
            .ok_or_else(|| AppError::Invalid("Registered entrypoint is unavailable".into()))?;
        if !canonical_child(&dir.join(file), &dir)?.is_file() { return Err(AppError::Invalid("Entrypoint is unavailable".into())); }
        Ok(())
    }

    pub async fn start(&self, id: &str, actor_sub: &str) -> Result<StoredInstance, AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.start_locked(id, actor_sub).await
    }

    async fn start_locked(&self, id: &str, actor_sub: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required || instance.metadata.state != InstanceState::Stopped {
            return Err(AppError::Conflict("Instance is not stopped or requires explicit recovery".into()));
        }
        let (_admission, bridge_policy) = self.mod_launch_lease(&instance).await?;
        self.check_mod_additions_before_start(&instance).await?;
        // The instance is provably stopped here, so the manager's stopped-state
        // bridge install is legal. Best-effort: a missing target/artifact or any
        // install error leaves the instance without a bridge and never fails the
        // start (the result is deliberately discarded rather than propagated).
        // Review can launch the existing inventory, but may not repair a broken
        // Bridge receipt or jar. Never silently fall back after failed verification.
        let bridge = self.ensure_bridge_locked(id, bridge_policy).await;
        if bridge_policy == BridgeWritePolicy::VerifyOnly { bridge?; }
        let validation = self.validate_paths(&instance).await
            .and_then(|_| self.inspector.ensure_stopped(&instance.metadata.instance_dir));
        if let Err(error) = validation {
            instance.last_error = Some(error.to_string());
            instance.metadata.updated_at = now();
            self.store.save_instance(instance).await?;
            return Err(error);
        }
        let report = self.manager.run_preflight(id).await?;
        if !report.passed {
            let reason = report.checks.iter().find(|check| check.status == crate::instance::preflight::PreflightStatus::Failed)
                .map(|check| check.message.as_str()).unwrap_or("Unknown preflight failure");
            instance.last_error = Some(format!("Preflight checks failed: {reason}"));
            instance.metadata.updated_at = now();
            self.store.save_instance(instance).await?;
            return Err(AppError::Preflight(report));
        }
        let mut entropy = [0u8; 16];
        File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut entropy)).map_err(|_| AppError::Unavailable)?;
        let mut run = RunRecord {
            id: entropy.iter().map(|b| format!("{b:02x}")).collect(), instance_id: id.into(), actor_sub: actor_sub.into(),
            started_at: now(), ended_at: None, pid: None, process_identity: None,
            outcome: "starting".into(), error: None, exit_code: None,
        };
        instance.metadata.state = InstanceState::Starting;
        instance.metadata.updated_at = now();
        instance.last_error = None;
        self.store.begin_run(&instance, &run).await?;
        // Instances installed before the pause fix still carry the vanilla
        // `pause-when-empty-seconds=60`: the dedicated server would stop reading
        // its console and ticking telemetry once empty. Best-effort patch before
        // the spawn; an unwritable or absent properties file must never fail the
        // start (the pause property is unknown to old Minecraft versions, which
        // ignore it).
        match crate::installer::staging::ensure_pause_when_empty_disabled(&instance.metadata.instance_dir).await {
            Ok(true) => tracing::info!(instance = id, "Disabled pause-when-empty-seconds so the server keeps running with no players"),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, instance = id, "Best-effort pause-when-empty patch failed; start continues"),
        }
        match self.manager.start_instance_owned(id, bridge_policy).await {
            Ok(pid) => {
                run.pid = Some(pid);
                run.process_identity = self.inspector.identity(pid);
                run.outcome = "running".into();
                let operation_id = Operation::from_run(&run).id;
                self.active.lock().await.insert(id.into(), run);
                // Record the start before the running-state reconcile below: a
                // child that exits immediately can be detected as a crash there,
                // and the crash must sort after the start it belongs to.
                let known_log = self.manager.current_run_log(id).await.map(|info| info.id);
                let log_id = self.current_log_id(id).await;
                let operation_log_reliable = known_log.is_some() && known_log == log_id;
                self.record_event(id, "start", "实例已启动", log_id, json!({"pid": pid, "unified_operation_id":operation_id, "operation_log_reliable":operation_log_reliable}))
                    .await;
                // If persistence is lost after spawning, reap our owned process
                // rather than acknowledge an untracked successful launch.
                if let Err(error) = self.reconcile().await {
                    let _ = self.manager.stop_instance_owned(id).await;
                    let _ = self.reconcile().await;
                    return Err(error);
                }
                Ok(self.store.get_instance(id).await?)
            }
            Err(error) => {
                instance.metadata = self.manager.get_instance(id).await.ok_or(AppError::NotFound)?;
                instance.last_error = Some(error.to_string());
                instance.metadata.updated_at = now();
                run.outcome = "spawn_failed".into();
                run.error = instance.last_error.clone();
                run.ended_at = Some(now());
                self.pending.lock().await.insert(id.into(), PendingCommit { instance, run: Some(run) });
                self.flush_pending().await?;
                Err(error.into())
            }
        }
    }

    pub async fn stop(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.stop_locked(id).await
    }

    async fn stop_locked(&self, id: &str) -> Result<StoredInstance, AppError> {
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required { return Err(AppError::Conflict("Interrupted instance requires recovery; MCS does not own its old PID".into())); }
        if instance.metadata.state == InstanceState::Stopped { return Ok(instance); }
        if instance.metadata.state == InstanceState::Crashed { return Err(AppError::Conflict("Crashed instance requires explicit recovery".into())); }
        // Capture the run identity/log before the child is asked to stop.
        let previous_pid = instance.metadata.pid;
        let known_log = self.manager.current_run_log(id).await.map(|info| info.id);
        let log_id = self.current_log_id(id).await;
        let operation_log_reliable = known_log.is_some() && known_log == log_id;
        let operation_id = self.active.lock().await.get(id).map(|run| Operation::from_run(run).id);
        instance.metadata.state = InstanceState::Stopping;
        instance.metadata.updated_at = now();
        if let Some(run) = self.active.lock().await.get(id).cloned() { self.store.save_state(&instance, &run).await?; }
        self.manager.stop_instance_owned(id).await?;
        self.reconcile().await?;
        let stopped = self.store.get_instance(id).await?;
        self.record_event(id, "stop", "实例已停止", log_id, json!({"pid": previous_pid, "unified_operation_id":operation_id, "operation_log_reliable":operation_log_reliable}))
            .await;
        Ok(stopped)
    }

    /// Explicit administrative acknowledgement, not automatic adoption or kill.
    pub async fn recover(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:")) { return Err(AppError::Conflict("删除尚未完成，禁止恢复启动；请重试删除实例".into())) }
        if instance.metadata.state != InstanceState::Crashed { return Err(AppError::Conflict("Only crashed instances may be recovered".into())); }
        self.validate_paths(&instance).await?;
        self.inspector.ensure_stopped(&instance.metadata.instance_dir)?;
        // Check historical PID identity too: cwd may have changed after spawn.
        if let Some(run) = self.store.list_runs(id, 1).await?.first() {
            if run.pid.zip(run.process_identity.as_ref()).is_some_and(|(pid, identity)| self.inspector.identity(pid).as_ref() == Some(identity)) {
                return Err(AppError::Conflict("Previous process still exists; stop it externally before recovery".into()));
            }
        }
        instance.metadata = self.manager.acknowledge_crash(id).await?;
        instance.recovery_required = false;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(id.into(), PendingCommit { instance: instance.clone(), run: None });
        self.flush_pending().await?;
        self.record_event(id, "recover", "已确认崩溃并恢复为停止状态", None, json!({}))
            .await;
        Ok(instance)
    }

    pub async fn apply_recommended_java(&self, id: &str, revision: &str, java: &Path, major: u32, mc_version: &str) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let _lease = self.mutation_lease(id)?;
        use crate::jvm::{JvmProbe, SystemProcessProbe};
        let _guard = self.gate.lock().await;
        self.writable()?; self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required || instance.metadata.pid.is_some() || !matches!(instance.metadata.state, InstanceState::Stopped | InstanceState::Crashed) { return Err(AppError::Conflict("请先停止实例并处理恢复状态".into())) }
        if revision != crate::instance::jvm_parameters::revision(&instance.metadata.launch_spec) || instance.metadata.mc_version != mc_version { return Err(AppError::Conflict("实例配置已改变，请刷新后重试".into())) }
        let old_java = instance.metadata.launch_spec.java_path.clone();
        instance.metadata.launch_spec.java_path = java.to_path_buf();
        self.validate_paths(&instance).await?;
        self.inspector.ensure_stopped(&instance.metadata.instance_dir)?;
        let runtime = SystemProcessProbe::new().probe(java).await.map_err(|e| AppError::Invalid(e.to_string()))?;
        if runtime.major_version != major { return Err(AppError::Invalid(format!("推荐 Java {major}，实际探测为 Java {}", runtime.major_version))) }
        instance.metadata = self.manager.apply_managed_java(id, runtime.java_path.clone()).await?;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(id.into(), PendingCommit { instance: instance.clone(), run: None });
        self.flush_pending().await?;
        self.record_event(id, "java_runtime", "已切换到推荐的 Java 主版本（未启动游戏）", None, json!({"major": major, "old_java": old_java, "java": runtime.java_path})).await;
        Ok(crate::instance::jvm_parameters::view(&instance.metadata))
    }

    pub async fn launch_parameters(&self, id: &str) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let instance = self.get(id).await?;
        let mut view = crate::instance::jvm_parameters::view(&instance.metadata);
        view.editable &= !instance.recovery_required;
        Ok(view)
    }

    pub async fn update_launch_parameters(&self, id: &str, change: crate::instance::jvm_parameters::ParameterChange) -> Result<crate::instance::jvm_parameters::ParameterView, AppError> {
        let _lease = self.mutation_lease(id)?;
        use crate::instance::jvm_parameters as parameters;
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required || instance.metadata.pid.is_some() || !matches!(instance.metadata.state, InstanceState::Stopped | InstanceState::Crashed) {
            return Err(AppError::Conflict("请先停止实例；中断恢复状态不可编辑 JVM 参数".into()));
        }
        self.validate_paths(&instance).await?;
        self.inspector.ensure_stopped(&instance.metadata.instance_dir)?;
        let previous = parameters::read_manifest(&instance.metadata.instance_dir);
        let (spec, options, manifest) = match change {
            parameters::ParameterChange::Edit(input) => {
                if input.revision != parameters::revision(&instance.metadata.launch_spec) { return Err(AppError::Conflict("启动参数已改变，请刷新后重试".into())) }
                let (spec, options, manifest) = parameters::prepare_update(&instance.metadata.launch_spec, &input, &previous).map_err(AppError::Invalid)?;
                (spec, Some(options), manifest)
            }
            parameters::ParameterChange::Import { revision } => {
                if revision != parameters::revision(&instance.metadata.launch_spec) { return Err(AppError::Conflict("启动参数已改变，请刷新后重试".into())) }
                let (spec, manifest) = parameters::plan_pack_arguments(&instance.metadata.instance_dir, &instance.metadata.launch_spec)
                    .map_err(|e| AppError::Invalid(e.to_string()))?.ok_or_else(|| AppError::Invalid("未找到 user_jvm_args.txt".into()))?;
                let options = super::registration::structured_options(&spec);
                (spec, options, manifest)
            }
        };
        let end = parameters::entrypoint(&spec.jvm_args).ok_or_else(|| AppError::Invalid("启动入口不可识别".into()))?;
        let flags: Vec<_> = spec.jvm_args[..end].iter().filter(|s| !s.starts_with("-Xms") && !s.starts_with("-Xmx")).cloned().collect();
        parameters::validate_with_java(&spec.java_path, &flags).await.map_err(AppError::Invalid)?;
        // Write provenance through pinned directory descriptors. On any failure
        // launch configuration remains unchanged, and mismatching old provenance
        // is ignored by the view rather than falsely attached to a new value.
        parameters::save_manifest(&instance.metadata.instance_dir, &manifest).await.map_err(|_| AppError::Unavailable)?;
        instance.metadata = self.manager.apply_managed_jvm_parameters(id, spec, options).await?;
        instance.metadata.updated_at = now();
        self.pending.lock().await.insert(id.into(), PendingCommit { instance: instance.clone(), run: None });
        self.flush_pending().await?;
        self.record_event(id, "jvm_config", "已校验并保存 JVM 启动参数（未启动游戏）", None, json!({"count":instance.metadata.launch_spec.jvm_args.len()})).await;
        Ok(parameters::view(&instance.metadata))
    }

    /// Delete the entire dedicated tree and only then remove the durable record.
    /// A persisted intent blocks starts/recovery after a partial failure or crash;
    /// retrying DELETE can finish it, even if the tree is already absent.
    pub async fn delete(&self, id: &str, delete_files: bool) -> Result<(), AppError> {
        let _lease = self.manager.lifecycle_lease(id)?;
        let _guard = self.gate.lock().await;
        self.writable()?; self.reconcile().await?;
        if self.mod_operations.get().is_some_and(|ops| ops.tasks.busy(id) || ops.additions.busy(id)) {
            return Err(AppError::Conflict("请先取消正在进行的模组任务，并等待它结束".into()));
        }
        let mut instance = self.store.get_instance(id).await?;
        if !delete_files { return Err(AppError::Invalid("删除实例必须同时删除专属数据目录；不再支持仅移除记录".into())) }
        let deleting = instance.last_error.as_deref().is_some_and(|e| e.starts_with("delete_pending:"));
        if instance.metadata.pid.is_some() || !matches!(instance.metadata.state, InstanceState::Stopped | InstanceState::Crashed) || (instance.recovery_required && !deleting) {
            return Err(AppError::Conflict("删除前必须停止实例并确认中断恢复状态".into()));
        }
        self.inspector.ensure_stopped(&instance.metadata.instance_dir)?;
        match self.manager.check_removable(id).await {
            Ok(()) | Err(InstanceError::NotFound(_)) => (),
            Err(error) => return Err(AppError::Conflict(error.to_string())),
        }
        let target = self.deletion_target(&instance).await?;
        instance.recovery_required = true;
        instance.last_error = Some("delete_pending: 实例目录删除尚未完成；禁止启动，请重试删除。".into());
        self.store.save_instance(instance.clone()).await?;
        if let Some(target) = target {
            // Unix remove_dir_all uses descriptor-relative traversal and does not
            // follow internal symlinks. Large trees must not block Tokio workers.
            let result = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(target)).await.map_err(|_| AppError::Unavailable)?;
            if let Err(error) = result {
                tracing::error!(%error, instance = id, "Instance directory deletion incomplete; durable intent retained");
                self.record_event(id, "delete_failed", "实例目录删除未完成，记录已保留且禁止启动；请处理权限/占用后重试删除", None, json!({})).await;
                return Err(AppError::Conflict("实例目录未能完全删除。记录已保留且禁止启动，请检查文件权限/占用后重试删除；部分文件可能已经删除。".into()));
            }
        }
        match self.manager.remove_instance(id).await { Ok(()) | Err(InstanceError::NotFound(_)) => (), Err(error) => return Err(error.into()) }
        if !self.store.delete_instance(id).await? { return Err(AppError::NotFound) }
        {
            let data_root = self.config.data_root().to_owned();
            let inst_id = id.to_owned();
            tokio::task::spawn_blocking(move || {
                if let Err(e) = crate::foundation_cache::remove_instance_refs(&data_root, &inst_id) {
                    tracing::debug!(instance = %inst_id, error = %e, "Foundation cache instance reference cleanup skipped");
                }
            });
        }
        if let Some(operations) = self.mod_operations.get() { operations.forget_instance(id).await; }
        Ok(())
    }

    async fn deletion_target(&self, instance: &StoredInstance) -> Result<Option<PathBuf>, AppError> {
        let root = self.config.instances_root.canonicalize().map_err(|_| AppError::Unavailable)?;
        let dir = &instance.metadata.instance_dir;
        if !dir.is_absolute() || dir == &root || !dir.starts_with(&root) || dir.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir)) {
            return Err(AppError::Invalid("拒绝删除实例根目录或受管目录外的路径".into()));
        }
        let target = match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                // Reject symlinks in every component, not merely the final one.
                crate::instance::manager::open_directory_nofollow(dir).map_err(|_| AppError::Invalid("实例目录路径含链接或不可访问".into()))?;
                let target = dir.canonicalize().map_err(|_| AppError::Unavailable)?;
                if target == root || !target.starts_with(&root) { return Err(AppError::Invalid("拒绝越界删除".into())) }
                Some(target)
            }
            Ok(_) => return Err(AppError::Invalid("实例路径不是普通目录，拒绝跟随链接删除".into())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err(AppError::Unavailable),
        };
        let path = target.as_ref().unwrap_or(dir);
        for other in self.store.list_instances().await? {
            if other.metadata.id == instance.metadata.id { continue }
            let other_path = other.metadata.instance_dir.canonicalize().unwrap_or(other.metadata.instance_dir);
            if other_path.starts_with(path) || path.starts_with(&other_path) { return Err(AppError::Conflict("实例目录与另一个实例目录重叠，拒绝删除".into())) }
        }
        Ok(target)
    }

    async fn flush_pending(&self) -> Result<(), AppError> {
        let pending: Vec<_> = self.pending.lock().await.values().cloned().collect();
        for commit in pending {
            if let Some(run) = &commit.run { self.store.save_state(&commit.instance, run).await?; }
            else { self.store.save_instance(commit.instance.clone()).await?; }
            self.pending.lock().await.remove(&commit.instance.metadata.id);
        }
        Ok(())
    }

    // Must be called under gate, including from the periodic reconciliation loop.
    async fn reconcile(&self) -> Result<(), AppError> {
        self.flush_pending().await?;
        let runs: Vec<_> = self.active.lock().await.values().cloned().collect();
        for mut run in runs {
            let mut instance = self.store.get_instance(&run.instance_id).await?;
            let metadata = self.manager.get_instance(&run.instance_id).await.ok_or(AppError::Unavailable)?;
            let ended = metadata.pid.is_none() && matches!(metadata.state, InstanceState::Stopped | InstanceState::Crashed);
            if ended {
                let exit = self.manager.last_exit(&run.instance_id).await;
                run.exit_code = exit.as_ref().and_then(|exit| exit.exit_code);
                run.error = exit.and_then(|exit| exit.error);
                run.outcome = if metadata.state == InstanceState::Crashed { "crashed" } else { "stopped" }.into();
                run.ended_at = Some(now());
                if metadata.state == InstanceState::Crashed {
                    instance.last_error = run.error.clone().or_else(|| Some("Server process exited unexpectedly".into()));
                }
            }
            if metadata.state != instance.metadata.state || metadata.pid != instance.metadata.pid || ended {
                instance.metadata = metadata;
                instance.metadata.updated_at = now();
                self.store.save_state(&instance, &run).await?;
            }
            if ended {
                if run.outcome == "crashed" {
                    let outcome = run.outcome.clone();
                    let error = run.error.clone();
                    let message = match &error {
                        Some(error) => format!("实例崩溃：{error}"),
                        None => "实例异常退出".to_string(),
                    };
                    let log_id = self.current_log_id(&run.instance_id).await;
                    self.record_event(
                        &run.instance_id,
                        "crash",
                        message,
                        log_id,
                        json!({"outcome": outcome, "error": error, "exit_code": run.exit_code, "unified_operation_id":Operation::from_run(&run).id}),
                    )
                    .await;
                }
                self.active.lock().await.remove(&run.instance_id);
            }
        }
        Ok(())
    }

    // -- Durable scanner event + log persistence ----------------------------
    //
    // The mod scanner (full/incremental/single-file refresh) is not a lifecycle
    // operation, but its outcome must be a durable `InstanceEvent` whose `log_id`
    // resolves to a scan log that never requires an MC run record. These helpers
    // persist only: the scanner core still owns run start/finish/status.

    /// Append one durable scanner event, validating instance membership first.
    ///
    /// Unlike the best-effort lifecycle [`Self::record_event`], this returns the
    /// storage error so a caller can refuse to report a scan as successful when
    /// the audit trail was not written.
    pub async fn record_mod_event(
        &self,
        instance_id: &str,
        kind: &str,
        message: impl Into<String>,
        log_id: Option<String>,
        mut details: serde_json::Value,
    ) -> Result<(), AppError> {
        self.store.get_instance(instance_id).await?;
        // All logs written by these helpers live in .mcs/operations/<category>, not runs.
        // Persist the routing contract so new operation kinds need no UI guesses.
        if log_id.as_deref().is_some_and(model::valid_scan_log_id) {
            if let Some(fields) = details.as_object_mut() {
                fields.entry("log_kind").or_insert_with(|| json!(model::log_kind::SCAN));
            }
        }
        let event = InstanceEvent {
            id: 0,
            instance_id: instance_id.to_owned(),
            kind: kind.to_owned(),
            created_at: now(),
            log_id,
            message: message.into(),
            details,
        };
        self.store.append_event(event).await?;
        Ok(())
    }

    /// Create `<instance>/.mcs/operations/<category>/<scan_id>.log` (mode 0600 inside a
    /// 0700 directory) and write a header. Exclusive: an existing scan id is an
    /// error, never a truncation, so a completed log can never be clobbered.
    pub async fn begin_scan_log(&self, instance_id: &str, scan_id: &str, header: &str) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let header = header.to_owned();
        run_scan_log_fs(move || begin_scan_log_file(&dir, &scan_id, &header)).await
    }

    /// Append (creating if needed) lines to a scan log, enforcing
    /// [`crate::application::model::SCAN_LOG_LIMIT`].
    pub async fn append_scan_log(&self, instance_id: &str, scan_id: &str, lines: &[String]) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let payload = encode_scan_log_lines(lines);
        run_scan_log_fs(move || append_scan_log_file(&dir, &scan_id, &payload)).await
    }

    /// Terminal write: append the footer, flush it durably, and prune retention.
    pub async fn finish_scan_log(&self, instance_id: &str, scan_id: &str, lines: &[String]) -> Result<(), AppError> {
        let dir = self.scan_log_instance_dir(instance_id, scan_id).await?;
        let scan_id = scan_id.to_owned();
        let payload = encode_scan_log_lines(lines);
        run_scan_log_fs(move || {
            append_scan_log_file(&dir, &scan_id, &payload)?;
            prune_scan_logs(&dir, crate::application::model::SCAN_LOG_RETENTION);
            Ok(())
        })
        .await
    }

    /// Resolve and validate the instance directory that scopes scan logs, and
    /// reject a malformed scan id before it ever forms a path.
    async fn scan_log_instance_dir(&self, instance_id: &str, scan_id: &str) -> Result<PathBuf, AppError> {
        if !crate::application::model::valid_scan_log_id(scan_id) {
            return Err(AppError::Invalid("Invalid scan log id".into()));
        }
        let instance = self.store.get_instance(instance_id).await?;
        Ok(instance.metadata.instance_dir)
    }

    pub async fn shutdown(&self) -> Result<(), AppError> {
        self.manager.inhibit_starts();
        self.closing.store(true, Ordering::Release);
        self.shutdown_signal.send_replace(true);
        // No new worker can be registered after this admission barrier.
        let workers = {
            let _guard = self.gate.lock().await;
            std::mem::take(&mut *self.lifecycle_workers.lock().unwrap())
        };
        for worker in workers { let _ = worker.await; }
        if let Some(operations) = self.mod_operations.get() {
            operations.tasks.cancel_all();
            operations.additions.shutdown().await;
            operations.tasks.wait_idle().await;
        }
        let _guard = self.gate.lock().await;
        self.manager.shutdown_all().await?;
        self.reconcile().await
    }
}

// ---------------------------------------------------------------------------
// Durable scan-log filesystem helpers
//
// These mirror the supervisor's run-log safety rules: every component is opened
// with `O_NOFOLLOW`, only a single-link regular file is ever accepted, and the
// directory/file modes are 0700/0600. Nothing here follows a symlink and no
// scan id may contain a path byte (validated by the caller).
// ---------------------------------------------------------------------------

/// Run one blocking scan-log filesystem operation off the async executor,
/// mapping a panic or I/O error to `Unavailable` (never a fabricated success).
async fn run_scan_log_fs<F>(work: F) -> Result<(), AppError>
where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| {
            tracing::error!(%error, "Scan log task failed to join");
            AppError::Unavailable
        })?
        .map_err(|error| {
            tracing::error!(%error, "Scan log filesystem operation failed");
            AppError::Unavailable
        })
}

fn encode_scan_log_lines(lines: &[String]) -> Vec<u8> {
    let mut buffer = Vec::new();
    for line in lines {
        buffer.extend_from_slice(line.as_bytes());
        buffer.push(b'\n');
    }
    buffer
}

fn open_relative(dir: &File, name: &OsStr, flags: i32) -> std::io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(std::io::Error::other("Expected one safe path component"));
    }
    let name = CString::new(name.as_bytes())?;
    // SAFETY: `dir` is live and `name` is NUL-terminated; the fd has one owner.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Open a directory by walking every component with `O_NOFOLLOW` so no symlink
/// anywhere in the path can redirect the open.
fn open_dir_nofollow(path: &Path) -> std::io::Result<File> {
    let absolute = std::path::absolute(path)?;
    let mut dir = File::open("/")?;
    for component in absolute.components() {
        match component {
            std::path::Component::RootDir | std::path::Component::CurDir => (),
            std::path::Component::Normal(name) => {
                dir = open_relative(&dir, name, libc::O_RDONLY | libc::O_DIRECTORY)?;
            }
            _ => return Err(std::io::Error::other("Unsafe directory component")),
        }
    }
    Ok(dir)
}

fn require_single_link_regular(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other("Expected a single-link regular file"));
    }
    Ok(())
}

fn ensure_child_dir(parent: &File, name: &str) -> std::io::Result<File> {
    use std::os::fd::AsRawFd;
    let cname = CString::new(name)?;
    // SAFETY: `parent` is live and `cname` is NUL-terminated.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    open_relative(parent, OsStr::new(name), libc::O_RDONLY | libc::O_DIRECTORY)
}

/// Create (if absent) `<instance>/.mcs/operations/<category>` with mode 0700
/// and return an open directory descriptor. A symlinked component is refused.
fn ensure_scan_log_dir(instance_dir: &Path, scan_id: &str) -> std::io::Result<File> {
    let root = open_dir_nofollow(instance_dir)?;
    let mcs = ensure_child_dir(&root, crate::application::model::SCAN_LOG_DIR)?;
    let ops = ensure_child_dir(&mcs, crate::application::model::OPERATIONS_SUBDIR)?;
    let category = crate::application::model::operation_log_subdir(scan_id);
    ensure_child_dir(&ops, category)
}

fn begin_scan_log_file(instance_dir: &Path, scan_id: &str, header: &str) -> std::io::Result<()> {
    let logs = ensure_scan_log_dir(instance_dir, scan_id)?;
    let name = format!("{scan_id}.log");
    let mut file = open_relative(
        &logs,
        OsStr::new(&name),
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL,
    )?;
    require_single_link_regular(&file)?;
    file.write_all(header.as_bytes())?;
    file.flush()?;
    Ok(())
}

fn append_scan_log_file(instance_dir: &Path, scan_id: &str, payload: &[u8]) -> std::io::Result<()> {
    let logs = ensure_scan_log_dir(instance_dir, scan_id)?;
    let name = format!("{scan_id}.log");
    let mut file = open_relative(
        &logs,
        OsStr::new(&name),
        libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT,
    )?;
    require_single_link_regular(&file)?;
    let limit = crate::application::model::SCAN_LOG_LIMIT;
    let len = file.metadata()?.len();
    if len >= limit {
        return Ok(());
    }
    let remaining = (limit - len) as usize;
    let marker = b"\n[... scan log truncated at limit ...]\n";
    if payload.len() <= remaining {
        file.write_all(payload)?;
    } else if remaining > marker.len() + 1 {
        let take = remaining - marker.len();
        file.write_all(&payload[..take])?;
        file.write_all(marker)?;
    } else {
        file.write_all(&payload[..remaining])?;
    }
    file.flush()?;
    Ok(())
}

/// Order two scan ids by the epoch-millis and counter `new_id` encodes.
fn scan_log_order(id: &str) -> (u64, u64) {
    let mut parts = id.split('-');
    let _prefix = parts.next();
    let started = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    let counter = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    (started, counter)
}

/// Delete all but the newest `keep` operation logs across `.mcs/operations/*/`.
/// Only single-link regular `.log` files with valid IDs are ever removed;
/// directories, symlinks, JSON records and unknown names are left untouched.
fn prune_scan_logs(instance_dir: &Path, keep: usize) {
    use std::os::fd::AsRawFd;
    let Ok(root) = open_dir_nofollow(instance_dir) else { return; };
    let Ok(mcs) = open_relative(
        &root,
        OsStr::new(crate::application::model::SCAN_LOG_DIR),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) else { return; };
    let Ok(ops) = open_relative(
        &mcs,
        OsStr::new(crate::application::model::OPERATIONS_SUBDIR),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) else { return; };
    let mut subdirs: Vec<(&'static str, File)> = Vec::new();
    let mut logs: Vec<(u64, u64, usize, String)> = Vec::new();
    for &category in crate::instance::paths::operation_dir::ALL {
        let Ok(dir) = open_relative(&ops, OsStr::new(category), libc::O_RDONLY | libc::O_DIRECTORY) else {
            continue;
        };
        let dir_path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let Ok(entries) = std::fs::read_dir(&dir_path) else { continue; };
        let idx = subdirs.len();
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else { continue; };
            if !file_type.is_file() || file_type.is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue; };
            let Some(id) = name.strip_suffix(".log") else { continue; };
            if !crate::application::model::valid_scan_log_id(id) {
                continue;
            }
            let (started, counter) = scan_log_order(id);
            logs.push((started, counter, idx, name));
        }
        subdirs.push((category, dir));
    }
    logs.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    for (_, _, idx, name) in logs.into_iter().skip(keep) {
        let (_, ref dir) = subdirs[idx];
        if let Ok(file) = open_relative(dir, OsStr::new(&name), libc::O_RDONLY) {
            if require_single_link_regular(&file).is_ok() {
                if let Ok(cname) = CString::new(name) {
                    unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0); }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
        // Historical 1.20.1 instance reports policy-based incompatibility clearly.
        let legacy_view = app.bridge_status("forge-one").await.unwrap();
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
        let java = app.get("forge-one").await.unwrap().metadata.launch_spec.java_path;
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
}
