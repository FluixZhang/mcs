use super::{registration::{canonical_child, normalize_synthetic_origin}, *};
use crate::bridge::artifact::{BridgeArtifactConfig, BridgeArtifactError, BridgeArtifactManager, BridgeArtifactManifest};
use crate::config::{ConfigStore, ConfigurableComponent, FileConfigStore};
use crate::fetcher::{ArtifactFetcher, ArtifactFetcherConfigDef};
use crate::instance::{InstanceError, InstanceState, ModpackInstanceManager, ModpackUpdateNotice};
use crate::installer::InstallerConfigDef;
use serde::Serialize;
use serde_json::json;
use std::{collections::HashMap, ffi::{CString, OsStr}, fs::File, io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::sync::Mutex;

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
}

/// Resolve the private bridge artifact store root exactly like the imports API
/// derives its data root, with an absolute-path environment override.
fn bridge_artifact_store_dir(config: &ApplicationConfig) -> Result<PathBuf, AppError> {
    if let Ok(value) = std::env::var("MCS_BRIDGE_ARTIFACT_STORE") {
        if !value.trim().is_empty() {
            let path = PathBuf::from(&value);
            if !path.is_absolute() {
                return Err(AppError::Invalid(
                    "MCS_BRIDGE_ARTIFACT_STORE must be an absolute path".into(),
                ));
            }
            return Ok(path);
        }
    }
    let database_parent = config
        .database_path
        .parent()
        .ok_or_else(|| AppError::Invalid("Database needs a parent directory".into()))?;
    let data_root = database_parent
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| database_parent.to_path_buf());
    Ok(data_root.join("bridge-artifacts"))
}

fn build_bridge_artifacts(config: &ApplicationConfig) -> Result<BridgeArtifactManager, AppError> {
    let store_dir = bridge_artifact_store_dir(config)?;
    let bridge_config = BridgeArtifactConfig {
        store_dir,
        max_jar_bytes: BridgeArtifactConfig::default().max_jar_bytes,
    };
    BridgeArtifactManager::new(bridge_config).map_err(|error| {
        tracing::error!(%error, "Bridge artifact store initialization failed");
        AppError::Unavailable
    })
}

/// The application data root already used for imports, cache and bridge
/// artifacts: the grandparent of the database file.
fn application_data_root(config: &ApplicationConfig) -> Result<PathBuf, AppError> {
    let database_parent = config
        .database_path
        .parent()
        .ok_or_else(|| AppError::Invalid("Database needs a parent directory".into()))?;
    Ok(database_parent
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| database_parent.to_path_buf()))
}

/// Build the one durable, shared configuration store for the whole process and
/// register every built-in component schema (fetcher, installer, bridge
/// artifacts). Registration is idempotent and never clears stored overrides, so
/// restarting the process re-attaches the same durable state.
async fn build_config_store(config: &ApplicationConfig) -> Result<Arc<dyn ConfigStore>, AppError> {
    let data_root = application_data_root(config)?;
    let store = FileConfigStore::open(&data_root).map_err(|error| {
        tracing::error!(%error, "Config store initialization failed");
        AppError::Unavailable
    })?;
    for (namespace, fields) in [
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
    manager: Arc<ModpackInstanceManager>,
    bridge_artifacts: Arc<BridgeArtifactManager>,
    inspector: Arc<dyn ProcessInspector>,
    gate: Mutex<()>,
    active: Mutex<HashMap<String, RunRecord>>,
    pending: Mutex<HashMap<String, PendingCommit>>,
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
        let manager = Arc::new(ModpackInstanceManager::new());
        // Governance must not silently disable: a broken artifact store fails startup.
        let bridge_artifacts = Arc::new(build_bridge_artifacts(&config)?);
        // The durable configuration store is created once and shared by the
        // config API, the fetcher and the installer for the whole process.
        let config_store = build_config_store(&config).await?;
        for mut instance in store.list_instances().await? {
            // Repair pre-existing synthetic base-server provenance before the
            // manager (and every later read) observes it. Persisting once here
            // fixes legacy records durably instead of recomputing forever.
            let normalized = normalize_synthetic_origin(&mut instance.metadata);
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
            } else if normalized {
                // A quiet, healthy legacy record only needs its provenance fixed.
                instance.metadata.updated_at = now();
                store.save_instance(instance.clone()).await?;
            }
            manager.restore_instance(instance.metadata).await?;
        }
        Ok(Arc::new(Self { config, store, config_store, manager, bridge_artifacts, inspector, gate: Mutex::new(()), active: Mutex::new(HashMap::new()), pending: Mutex::new(HashMap::new()), closing: AtomicBool::new(false), _supervisor_lock: lock, _instance_root_lock: root_lock }))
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

    fn writable(&self) -> Result<(), AppError> {
        if self.closing.load(Ordering::Acquire) { Err(AppError::Unavailable) } else { Ok(()) }
    }

    /// Administrator-owned paths; installation callers cannot replace these roots.
    pub fn config(&self) -> &ApplicationConfig { &self.config }

    /// The one durable, process-wide configuration store. The config API writes
    /// here and the fetcher/installer read from the very same instance, so an
    /// accepted edit is observed at runtime without a restart.
    pub fn config_store(&self) -> Arc<dyn ConfigStore> { self.config_store.clone() }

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
        let details = match &provenance {
            Some(origin) => json!({"provider": origin.provider, "project_id": origin.project_id}),
            None => json!({}),
        };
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
        let instance = StoredInstance { metadata, last_error: None, recovery_required: false };
        self.store.insert_instance(instance.clone()).await?;
        // The process cannot start until the durable insert succeeds. Restoration
        // failure is fatal to this registration, never permission to spawn.
        self.manager.restore_instance(instance.metadata.clone()).await?;
        Ok(instance)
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
        }
        Ok(instances)
    }
    pub async fn get(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        normalize_synthetic_origin(&mut instance.metadata);
        Ok(instance)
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

    /// Write one console command line to a running instance's child stdin.
    ///
    /// A thin passthrough like [`Self::bridge_telemetry`]: no lifecycle gate and
    /// no persisted-state mutation. `NotFound` means the manager does not know
    /// the instance; a failure that means the child is gone / stdin is
    /// unavailable is a `Conflict` (the API layer's 409), never a fabricated
    /// acceptance or a misleading 503. Every other manager failure stays
    /// `Unavailable`. The API layer also checks the running state first so a
    /// stopped instance is rejected as a conflict before this is reached.
    pub async fn send_console_command(&self, id: &str, command: &str) -> Result<(), AppError> {
        match self.manager.send_command(id, command).await {
            Ok(()) => Ok(()),
            Err(InstanceError::NotFound(_)) => Err(AppError::NotFound),
            Err(error) if console_dispatch_unavailable(&error) => Err(AppError::Conflict(
                "Instance is not running; console stdin is unavailable".into(),
            )),
            Err(error) => {
                tracing::error!(%error, "Console command dispatch failed");
                Err(AppError::Unavailable)
            }
        }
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
    async fn ensure_bridge_locked(&self, id: &str) -> Result<(), AppError> {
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
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let target = self.manager.resolve_bridge_target(id).await.map_err(bridge_instance_error)?;
        let manifest = self.bridge_artifacts.select_preferred(&target).map_err(bridge_artifact_error)?;
        let receipt = self.manager
            .install_bridge(id, self.bridge_artifacts.clone(), &manifest.artifact_id, target)
            .await
            .map_err(bridge_instance_error)?;
        self.record_event(
            id,
            "bridge_install",
            "已安装 Bridge",
            None,
            json!({"artifact_id": receipt.artifact_id.clone(), "bridge_version": receipt.bridge_version.clone()}),
        )
        .await;
        Ok(receipt)
    }

    /// Remove the managed bridge. `false` when none was managed. Holds the
    /// lifecycle gate so it cannot race a launch.
    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        // Capture the binding before removal so the event can name what was removed.
        let installation = self.manager.bridge_installation(id).await.map_err(bridge_instance_error)?;
        let removed = self.manager.uninstall_bridge(id).await.map_err(bridge_instance_error)?;
        if removed {
            let details = match &installation {
                Some(status) => json!({"artifact_id": status.artifact_id, "bridge_version": status.bridge_version}),
                None => json!({}),
            };
            self.record_event(id, "bridge_uninstall", "已卸载 Bridge", None, details)
                .await;
        }
        Ok(removed)
    }

    /// Read-only bridge lifecycle status. Never mutates the instance or store.
    /// `compatible`/`reason` come from resolving the target and selecting an
    /// artifact; an incompatible instance reports why instead of an error.
    pub async fn bridge_status(&self, id: &str) -> Result<BridgeStatusView, AppError> {
        let installation = self.manager.bridge_installation(id).await.map_err(bridge_instance_error)?;
        let (compatible, reason) = match self.manager.resolve_bridge_target(id).await {
            Ok(target) => match self.bridge_artifacts.select_preferred(&target) {
                Ok(_) => (true, None),
                Err(BridgeArtifactError::Incompatible) => (false, Some("无匹配的桥构建".to_string())),
                Err(error) => {
                    tracing::warn!(%error, "Bridge artifact selection failed");
                    (false, Some(error.to_string()))
                }
            },
            Err(InstanceError::NotFound(_)) => return Err(AppError::NotFound),
            Err(error) => (false, Some(error.to_string())),
        };
        Ok(BridgeStatusView {
            installed: installation.is_some(),
            enabled: installation.as_ref().map(|status| status.enabled).unwrap_or(false),
            artifact_id: installation.as_ref().map(|status| status.artifact_id.clone()),
            bridge_version: installation.as_ref().map(|status| status.bridge_version.clone()),
            compatible,
            reason,
        })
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
        let event = InstanceEvent {
            id: 0,
            instance_id: instance_id.to_owned(),
            kind: kind.to_owned(),
            created_at: now(),
            log_id,
            message: message.into(),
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
        self.validate_paths(&self.store.get_instance(id).await?).await?;
        Ok(self.manager.run_preflight(id).await?)
    }

    async fn validate_paths(&self, instance: &StoredInstance) -> Result<(), AppError> {
        let meta = &instance.metadata;
        let dir = canonical_child(&meta.instance_dir, &self.config.instances_root)?;
        if dir != meta.instance_dir || meta.launch_spec.working_dir != dir {
            return Err(AppError::Invalid("Registered directory has changed".into()));
        }
        let java = meta.launch_spec.java_path.canonicalize().map_err(|_| AppError::Invalid("Java executable is unavailable".into()))?;
        if java != meta.launch_spec.java_path || !self.config.java_roots.iter().any(|root| canonical_child(&java, root).is_ok()) {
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
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required || instance.metadata.state != InstanceState::Stopped {
            return Err(AppError::Conflict("Instance is not stopped or requires explicit recovery".into()));
        }
        // The instance is provably stopped here, so the manager's stopped-state
        // bridge install is legal. Best-effort: a missing target/artifact or any
        // install error leaves the instance without a bridge and never fails the
        // start (the result is deliberately discarded rather than propagated).
        let _ = self.ensure_bridge_locked(id).await;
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
        match self.manager.start_instance(id).await {
            Ok(pid) => {
                run.pid = Some(pid);
                run.process_identity = self.inspector.identity(pid);
                run.outcome = "running".into();
                self.active.lock().await.insert(id.into(), run);
                // Record the start before the running-state reconcile below: a
                // child that exits immediately can be detected as a crash there,
                // and the crash must sort after the start it belongs to.
                let log_id = self.current_log_id(id).await;
                self.record_event(id, "start", "实例已启动", log_id, json!({"pid": pid}))
                    .await;
                // If persistence is lost after spawning, reap our owned process
                // rather than acknowledge an untracked successful launch.
                if let Err(error) = self.reconcile().await {
                    let _ = self.manager.stop_instance(id).await;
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
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
        if instance.recovery_required { return Err(AppError::Conflict("Interrupted instance requires recovery; MCS does not own its old PID".into())); }
        if instance.metadata.state == InstanceState::Stopped { return Ok(instance); }
        if instance.metadata.state == InstanceState::Crashed { return Err(AppError::Conflict("Crashed instance requires explicit recovery".into())); }
        // Capture the run identity/log before the child is asked to stop.
        let previous_pid = instance.metadata.pid;
        let log_id = self.current_log_id(id).await;
        instance.metadata.state = InstanceState::Stopping;
        instance.metadata.updated_at = now();
        if let Some(run) = self.active.lock().await.get(id).cloned() { self.store.save_state(&instance, &run).await?; }
        self.manager.stop_instance(id).await?;
        self.reconcile().await?;
        let stopped = self.store.get_instance(id).await?;
        self.record_event(id, "stop", "实例已停止", log_id, json!({"pid": previous_pid}))
            .await;
        Ok(stopped)
    }

    /// Explicit administrative acknowledgement, not automatic adoption or kill.
    pub async fn recover(&self, id: &str) -> Result<StoredInstance, AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        let mut instance = self.store.get_instance(id).await?;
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

    /// Delete one instance. Deletion is refused while the instance is not
    /// terminal or a child is still owned, so a running server is never silently
    /// orphaned. The order is deliberate: release ownership, remove the durable
    /// record, then optionally remove the directory. A partial file failure
    /// therefore never leaves the store pointing at a tree it no longer owns.
    pub async fn delete(&self, id: &str, delete_files: bool) -> Result<(), AppError> {
        let _guard = self.gate.lock().await;
        self.writable()?;
        self.reconcile().await?;
        // 404 for an unknown instance before any ownership change.
        let instance = self.store.get_instance(id).await?;
        if matches!(
            instance.metadata.state,
            InstanceState::Starting | InstanceState::Running | InstanceState::Stopping
        ) {
            return Err(AppError::Conflict(
                "Instance must be stopped or crashed before deletion".into(),
            ));
        }
        // Stop owning first. A crashed instance is deletable only once its child
        // is fully reaped; the manager reuses the acknowledge_crash ownership
        // checks. A manager that already forgot the instance is already released.
        match self.manager.remove_instance(id).await {
            Ok(()) | Err(InstanceError::NotFound(_)) => {}
            // A live/unreaped child is a state conflict, not a client error.
            Err(InstanceError::LaunchFailed(message)) => return Err(AppError::Conflict(message)),
            Err(error) => return Err(error.into()),
        }
        // Remove the durable record (and its runs/events). Only after this
        // succeeds is any file ever touched, so a failed file removal cannot
        // resurrect a record whose tree was deleted.
        if !self.store.delete_instance(id).await? {
            return Err(AppError::NotFound);
        }
        if delete_files {
            self.remove_instance_directory(&instance).await?;
        }
        Ok(())
    }

    /// Remove exactly one instance directory. The durable record has already been
    /// deleted; a filesystem failure is reported but never restores it. The path
    /// must be a real directory strictly inside the configured instances root,
    /// so a symlinked or out-of-root path is refused and the instances root
    /// itself is never removed.
    async fn remove_instance_directory(&self, instance: &StoredInstance) -> Result<(), AppError> {
        let root = self
            .config
            .instances_root
            .canonicalize()
            .map_err(|_| AppError::Unavailable)?;
        let dir = &instance.metadata.instance_dir;
        let metadata = match std::fs::symlink_metadata(dir) {
            Ok(metadata) => metadata,
            // Already absent: nothing left to remove.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(AppError::Invalid("Instance directory is unavailable".into())),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(AppError::Invalid(
                "Instance path is not a real directory".into(),
            ));
        }
        let canonical = dir
            .canonicalize()
            .map_err(|_| AppError::Invalid("Instance directory is unavailable".into()))?;
        if canonical == root || !canonical.starts_with(&root) {
            return Err(AppError::Invalid(
                "Refusing to delete a path outside the instances root".into(),
            ));
        }
        std::fs::remove_dir_all(&canonical).map_err(|error| {
            tracing::error!(%error, instance = %instance.metadata.id, "Instance file removal failed after the durable delete");
            AppError::Unavailable
        })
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
                        json!({"outcome": outcome, "error": error}),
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
        details: serde_json::Value,
    ) -> Result<(), AppError> {
        self.store.get_instance(instance_id).await?;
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

    /// Create `<instance>/.mcs/scan-logs/<scan_id>.log` (mode 0600 inside a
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
        self.closing.store(true, Ordering::Release);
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

fn scan_log_dir_path(instance_dir: &Path) -> PathBuf {
    instance_dir
        .join(crate::application::model::SCAN_LOG_DIR)
        .join(crate::application::model::SCAN_LOG_SUBDIR)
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

/// Create (if absent) `<instance>/.mcs/scan-logs` with mode 0700 and return an
/// open directory descriptor. A symlinked `.mcs` is refused, never followed.
fn ensure_scan_log_dir(instance_dir: &Path) -> std::io::Result<File> {
    use std::os::fd::AsRawFd;
    let dir = crate::application::model::SCAN_LOG_DIR;
    let subdir = crate::application::model::SCAN_LOG_SUBDIR;
    let root = open_dir_nofollow(instance_dir)?;
    let name = CString::new(dir)?;
    // SAFETY: `root` is live and `name` is NUL-terminated.
    if unsafe { libc::mkdirat(root.as_raw_fd(), name.as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let inner = open_relative(&root, OsStr::new(dir), libc::O_RDONLY | libc::O_DIRECTORY)?;
    let name = CString::new(subdir)?;
    // SAFETY: `inner` is live and `name` is NUL-terminated.
    if unsafe { libc::mkdirat(inner.as_raw_fd(), name.as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    open_relative(&inner, OsStr::new(subdir), libc::O_RDONLY | libc::O_DIRECTORY)
}

fn begin_scan_log_file(instance_dir: &Path, scan_id: &str, header: &str) -> std::io::Result<()> {
    let logs = ensure_scan_log_dir(instance_dir)?;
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
    let logs = ensure_scan_log_dir(instance_dir)?;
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

/// Delete all but the newest `keep` scan logs. Only single-link regular files
/// are ever removed; directories, symlinks and unknown names are left untouched.
fn prune_scan_logs(instance_dir: &Path, keep: usize) {
    let dir = scan_log_dir_path(instance_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else { return; };
    let mut logs: Vec<(u64, u64, std::path::PathBuf)> = Vec::new();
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
        logs.push((started, counter, entry.path()));
    }
    logs.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    for (_, _, path) in logs.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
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
    async fn application_with_bridge_instance() -> (Arc<Application>, tempfile::TempDir) {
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
    async fn bridge_status_reports_incompatible_with_reason_when_no_artifact_matches() {
        let (app, _temp) = application_with_bridge_instance().await;
        let view = app.bridge_status("forge-one").await.unwrap();
        assert!(!view.compatible);
        assert_eq!(view.reason.as_deref(), Some("无匹配的桥构建"));
        assert!(!view.installed);
        assert!(!view.enabled);
        assert!(view.artifact_id.is_none());
        assert!(view.bridge_version.is_none());
        assert_eq!(
            serde_json::to_string(&view).unwrap(),
            r#"{"installed":false,"enabled":false,"artifact_id":null,"bridge_version":null,"compatible":false,"reason":"无匹配的桥构建"}"#
        );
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
if [ "$1" = '-version' ]; then echo 'openjdk version "17.0.12"' >&2; exit 0; fi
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

    async fn lifecycle_application() -> (Arc<Application>, tempfile::TempDir) {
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
    async fn delete_removes_record_and_history_and_keeps_files_by_default() {
        let (app, _temp) = application_with_bridge_instance().await;
        let dir = app.config.instances_root.join("forge-one");
        seed_history(&app, "forge-one").await;
        assert_eq!(app.store.list_runs("forge-one", 10).await.unwrap().len(), 1);
        assert_eq!(app.store.list_events("forge-one", 10).await.unwrap().len(), 1);

        // delete_files defaults to false at the API layer; here it is explicit.
        app.delete("forge-one", false).await.unwrap();
        assert!(matches!(
            app.store.get_instance("forge-one").await,
            Err(StoreError::NotFound(_))
        ));
        assert!(app.store.list_runs("forge-one", 10).await.unwrap().is_empty());
        assert!(app.store.list_events("forge-one", 10).await.unwrap().is_empty());
        // The world directory is intentionally preserved.
        assert!(dir.is_dir());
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

        // The durable delete succeeds, but file removal refuses an out-of-root
        // path, so the caller sees the error and the tree is never touched.
        assert!(matches!(
            app.delete("outside-inst", true).await,
            Err(AppError::Invalid(_))
        ));
        assert!(outside.join("world.dat").is_file());
        assert!(matches!(
            app.store.get_instance("outside-inst").await,
            Err(StoreError::NotFound(_))
        ));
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
    fn seed_bridge_artifact(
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
        let (app, temp) = lifecycle_application().await;
        seed_bridge_artifact(
            &app, &temp, "forge-bridge", "0.1.0", "forge",
            &["1.20.1"], &["47.3.0"], 17,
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
        let store = bridge_artifact_store_dir(app.config()).unwrap();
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
        std::fs::create_dir_all(root.join("logs/runs")).unwrap();
        std::fs::set_permissions(root.join("logs"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = app.start("life", "user:test").await;

        // Restore permissions so the child can be stopped and the temp dir removed.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(root.join("logs"), std::fs::Permissions::from_mode(0o755)).unwrap();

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
}
