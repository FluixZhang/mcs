use super::{registration::normalize_synthetic_origin, *};
use crate::bridge::artifact::{BridgeArtifactConfig, BridgeArtifactManager};
use crate::config::{ConfigStore, ConfigurableComponent, FileConfigStore};
use crate::fetcher::ArtifactFetcherConfigDef;
use crate::installer::InstallerConfigDef;
use crate::instance::{InstanceError, InstanceState, ModpackInstanceManager};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::CString,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Mutex;

#[cfg(test)]
use std::{ffi::OsStr, io::Write};

mod backup_scheduler;
mod backups;
mod bridge;
mod lifecycle;
mod lifecycle_actions;
mod mod_interlock;
mod mod_world;
mod operations;
mod patches;
mod registration;
mod restart_scheduler;
mod runtime;
mod scan_logs;

#[cfg(test)]
mod tests;

pub use bridge::BridgeStatusView;
pub(crate) use patches::Decision as PatchDecision;

const RECONCILE_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone)]
struct PendingCommit {
    instance: StoredInstance,
    run: Option<RunRecord>,
}

async fn build_bridge_artifacts(
    config: &ApplicationConfig,
    store: &dyn ConfigStore,
) -> Result<BridgeArtifactManager, AppError> {
    let bridge_config = BridgeArtifactConfig::from_store(store, config.data_root())
        .await
        .map_err(|error| {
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
        (
            crate::api_mods::operations::watch::NAMESPACE,
            crate::api_mods::operations::watch::schema(),
        ),
        (
            crate::relation_settings::NAMESPACE,
            crate::relation_settings::schema(),
        ),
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
    pub async fn initialize(
        config: ApplicationConfig,
        store: Arc<dyn ApplicationStore>,
    ) -> Result<Arc<Self>, AppError> {
        Self::initialize_with_inspector(config, store, Arc::new(LinuxProcessInspector)).await
    }

    pub async fn initialize_with_inspector(
        config: ApplicationConfig,
        store: Arc<dyn ApplicationStore>,
        inspector: Arc<dyn ProcessInspector>,
    ) -> Result<Arc<Self>, AppError> {
        std::fs::create_dir_all(&config.instances_root).map_err(|_| AppError::Unavailable)?;
        let parent = config
            .database_path
            .parent()
            .ok_or_else(|| AppError::Invalid("Database needs a parent directory".into()))?;
        std::fs::create_dir_all(parent).map_err(|_| AppError::Unavailable)?;
        if parent
            .canonicalize()
            .map_err(|_| AppError::Unavailable)?
            .starts_with(
                config
                    .instances_root
                    .canonicalize()
                    .map_err(|_| AppError::Unavailable)?,
            )
        {
            return Err(AppError::Invalid(
                "Database must be outside instance trees".into(),
            ));
        }
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(
                config
                    .database_path
                    .canonicalize()
                    .map_err(|_| AppError::Unavailable)?
                    .with_extension("supervisor.lock"),
            )
            .map_err(|_| AppError::Unavailable)?;
        lock.try_lock().map_err(|_| {
            AppError::Conflict("Another supervisor owns this application database".into())
        })?;
        let root_lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(
                config
                    .instances_root
                    .canonicalize()
                    .map_err(|_| AppError::Unavailable)?
                    .join(".mcs-supervisor.lock"),
            )
            .map_err(|_| AppError::Unavailable)?;
        root_lock.try_lock().map_err(|_| {
            AppError::Conflict("Another supervisor owns this instances root".into())
        })?;
        let manager = Arc::new(ModpackInstanceManager::new_with_bridge_config(
            crate::bridge::BridgeConfig {
                runtime_root: config.data_root().join("bridge-runtime"),
                ..Default::default()
            },
        ));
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
        let bridge_artifacts =
            Arc::new(build_bridge_artifacts(&config, config_store.as_ref()).await?);
        store.recover_operations().await?;
        let patch_config = config.clone();
        tokio::task::spawn_blocking(move || patches::cleanup_stale_workspaces(&patch_config))
            .await
            .map_err(|_| AppError::Unavailable)??;
        for mut instance in store.list_instances().await? {
            // Repair pre-existing synthetic base-server provenance before the
            // manager (and every later read) observes it. Persisting once here
            // fixes legacy records durably instead of recomputing forever.
            let origin_repaired = normalize_synthetic_origin(&mut instance.metadata);
            let game_repaired = super::registration::repair_legacy_neoforge_game(
                &mut instance.metadata,
                &config.instances_root,
            );
            let mut runs = store.list_runs(&instance.metadata.id, 1).await?;
            let unfinished = runs.first().is_some_and(|run| run.ended_at.is_none());
            if instance.metadata.pid.is_some()
                || matches!(
                    instance.metadata.state,
                    InstanceState::Starting | InstanceState::Running | InstanceState::Stopping
                )
                || unfinished
            {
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
                } else {
                    store.save_instance(instance.clone()).await?;
                }
            } else if origin_repaired || game_repaired {
                // Publish the repaired record to storage and the manager together.
                instance.metadata.updated_at = now();
                store.save_instance(instance.clone()).await?;
            }
            manager.restore_instance(instance.metadata).await?;
        }
        let app = Arc::new(Self {
            config,
            store,
            config_store,
            server_metadata,
            server_versions,
            server_metadata_tasks,
            system_tasks,
            manager,
            bridge_artifacts,
            inspector,
            gate: Mutex::new(()),
            active: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            patch_jobs: Default::default(),
            archive_slot: Default::default(),
            lifecycle_workers: Default::default(),
            shutdown_signal: tokio::sync::watch::channel(false).0,
            closing: AtomicBool::new(false),
            mod_status: Default::default(),
            mod_interlock: Default::default(),
            mod_operations: std::sync::OnceLock::new(),
            _supervisor_lock: lock,
            _instance_root_lock: root_lock,
        });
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
                let Some(app) = weak.upgrade() else {
                    break;
                };
                if app.closing.load(Ordering::Acquire) {
                    break;
                }
                let _guard = app.gate.lock().await;
                if let Err(error) = app.reconcile().await {
                    tracing::error!(%error, "Lifecycle reconciliation failed; new starts fail closed until storage recovers");
                }
            }
        })
    }

    /// Separate from process reconciliation: filesystem latency must not stall
    /// lifecycle supervision. All detected changes enter ordinary audited jobs.
    pub fn spawn_mod_watcher(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        crate::api_mods::operations::watch::spawn(Arc::downgrade(self))
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    fn writable(&self) -> Result<(), AppError> {
        if self.closing.load(Ordering::Acquire) {
            Err(AppError::Unavailable)
        } else {
            Ok(())
        }
    }

    /// Administrator-owned paths; installation callers cannot replace these roots.
    pub fn config(&self) -> &ApplicationConfig {
        &self.config
    }

    /// The one durable, process-wide configuration store. The config API writes
    /// here and the fetcher/installer read from the very same instance, so an
    /// accepted edit is observed at runtime without a restart.
    pub fn config_store(&self) -> Arc<dyn ConfigStore> {
        self.config_store.clone()
    }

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

    pub(crate) fn mod_operations(
        self: &Arc<Self>,
    ) -> Arc<crate::api_mods::operations::Operations> {
        self.mod_operations
            .get_or_init(|| crate::api_mods::operations::Operations::new(Arc::downgrade(self)))
            .clone()
    }

    pub fn syncing_mod_info(&self, id: &str) -> bool {
        self.mod_operations
            .get()
            .is_some_and(|ops| ops.tasks.is_syncing(id))
    }

    async fn flush_pending(&self) -> Result<(), AppError> {
        let pending: Vec<_> = self.pending.lock().await.values().cloned().collect();
        eprintln!("DIAG flush_pending entries={} states={:?}", pending.len(), pending.iter().map(|c| (c.instance.metadata.id.clone(), c.instance.metadata.state, c.instance.recovery_required, c.run.is_some())).collect::<Vec<_>>());
        for commit in pending {
            if let Some(run) = &commit.run {
                self.store.save_state(&commit.instance, run).await?;
            } else {
                self.store.save_instance(commit.instance.clone()).await?;
            }
            self.pending
                .lock()
                .await
                .remove(&commit.instance.metadata.id);
        }
        Ok(())
    }

    // Must be called under gate, including from the periodic reconciliation loop.
    async fn reconcile(&self) -> Result<(), AppError> {
        self.flush_pending().await?;
        let runs: Vec<_> = self.active.lock().await.values().cloned().collect();
        for mut run in runs {
            let mut instance = self.store.get_instance(&run.instance_id).await?;
            let metadata = self
                .manager
                .get_instance(&run.instance_id)
                .await
                .ok_or(AppError::Unavailable)?;
            let ended = metadata.pid.is_none()
                && matches!(
                    metadata.state,
                    InstanceState::Stopped | InstanceState::Crashed
                );
            if ended {
                let exit = self.manager.last_exit(&run.instance_id).await;
                run.exit_code = exit.as_ref().and_then(|exit| exit.exit_code);
                run.error = exit.and_then(|exit| exit.error);
                run.outcome = if metadata.state == InstanceState::Crashed {
                    "crashed"
                } else {
                    "stopped"
                }
                .into();
                run.ended_at = Some(now());
                if metadata.state == InstanceState::Crashed {
                    instance.last_error = run
                        .error
                        .clone()
                        .or_else(|| Some("Server process exited unexpectedly".into()));
                }
            }
            if metadata.state != instance.metadata.state
                || metadata.pid != instance.metadata.pid
                || ended
            {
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
                        json!({"outcome": outcome, "error": error, "exit_code": run.exit_code, "unified_operation_id": Operation::from_run(&run).id}),
                    )
                    .await;
                }
                self.active.lock().await.remove(&run.instance_id);
            }
        }
        Ok(())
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
        for worker in workers {
            let _ = worker.await;
        }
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
