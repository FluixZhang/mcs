use crate::instance::types::*;
use crate::installer::types::InstallResult;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, watch, RwLock};
use crate::bridge::{BridgeConfig, BridgeRuntime, CommandResult, CompletionResult, TelemetrySnapshot};
use tracing::info;
use crate::bridge::artifact::{BridgeArtifactManager, BridgeCompatibility, BridgeInstallReceipt, BridgeWritePolicy, SelectionCheck};

/// Exit details belong to a child launched by this manager, never a restored PID.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuntimeExit {
    pub pid: u32,
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub graceful_stop: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuntimeSnapshot {
    pub pid: Option<u32>,
    pub last_exit: Option<RuntimeExit>,
}

/// 实例管理器实现
pub struct ModpackInstanceManager {
    instances: Arc<RwLock<HashMap<String, InstanceMetadata>>>,
    stdin_handles: Arc<RwLock<HashMap<String, tokio::process::ChildStdin>>>,
    processes: Arc<RwLock<HashMap<String, ProcessRun>>>,
    snapshots: Arc<RwLock<HashMap<String, RuntimeSnapshot>>>,
    /// Current run log id per instance, set on spawn and cleared on exit.
    current_run_logs: Arc<RwLock<HashMap<String, String>>>,
    // Lifecycle and world operations take exclusive leases. Ordinary short
    // editors take shared leases, still subject to their existing write gates.
    leases: std::sync::Mutex<HashMap<String, std::sync::Weak<RwLock<()>>>>,
    shutting_down: std::sync::Mutex<bool>,
    bridge_runtimes: Arc<RwLock<HashMap<String, Arc<BridgeRuntime>>>>,
    message_captures: Arc<RwLock<HashMap<String, Arc<crate::messages::MessageCapture>>>>,
    bridge_config: BridgeConfig,
    bridge_runtime_root: PathBuf,
    installed_loader_versions: RwLock<HashMap<String, String>>,
    bridge_installations: RwLock<HashMap<String, ManagedBridge>>,
}

struct ManagedBridge {
    artifacts: Arc<BridgeArtifactManager>,
    artifact_id: String,
    bridge_version: String,
    target: BridgeCompatibility,
    enabled: bool,
    manual: bool,
}

/// Read-only view of the manager's in-memory bridge binding for one instance.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BridgeInstallationStatus {
    pub artifact_id: String,
    pub bridge_version: String,
    pub enabled: bool,
}

fn bridge_failure(_error: impl std::fmt::Display) -> InstanceError {
    // Do not expose protocol payloads, filesystem details or command contents.
    InstanceError::LaunchFailed("Managed bridge operation failed".into())
}

fn bridge_install_failure(error: crate::bridge::artifact::BridgeArtifactError) -> InstanceError {
    match error {
        crate::bridge::artifact::BridgeArtifactError::Incompatible => InstanceError::BridgeIncompatible,
        other => bridge_failure(other),
    }
}

/// Prefix shared by every `send_command` failure that means the instance is not
/// running (its child is gone or its console stdin is unavailable). The
/// application layer maps these to a 409 conflict, never a generic 503 that
/// looks like a server error.
pub const CONSOLE_UNAVAILABLE: &str = "Instance is not running";

/// Recognize the ordinary vanilla stop command, including its namespace. Do not
/// reinterpret `say stop`, arbitrary plugin names, or other console commands.
pub(crate) fn is_console_stop(command: &str) -> bool {
    let command = command.trim();
    command.eq_ignore_ascii_case("stop") || command.eq_ignore_ascii_case("minecraft:stop")
}

enum ProcessStop { Requested }

struct ProcessRun {
    stop: mpsc::Sender<ProcessStop>,
    done: watch::Receiver<bool>,
}

impl Default for ModpackInstanceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ModpackInstanceManager {
    pub(crate) fn inhibit_starts(&self) { *self.shutting_down.lock().unwrap() = true; }

    fn action_lock(&self, id: &str) -> Arc<RwLock<()>> {
        let mut leases = self.leases.lock().unwrap();
        if let Some(lock) = leases.get(id).and_then(|weak| weak.upgrade()) { return lock; }
        leases.retain(|_, weak| weak.strong_count() != 0);
        let lock = Arc::new(RwLock::new(()));
        leases.insert(id.into(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn lifecycle_lease(&self, id: &str) -> Result<tokio::sync::OwnedRwLockWriteGuard<()>, InstanceError> {
        self.action_lock(id).try_write_owned().map_err(|_| InstanceError::LifecycleBusy)
    }

    pub(crate) fn mutation_lease(&self, id: &str) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, InstanceError> {
        self.action_lock(id).try_read_owned().map_err(|_| InstanceError::LifecycleBusy)
    }

    pub fn new() -> Self { Self::new_with_bridge_config(BridgeConfig::default()) }

    /// Timeouts and queue limits are supplied by the service, never by a child.
    pub fn new_with_bridge_config(bridge_config: BridgeConfig) -> Self {
        let runtime_root = bridge_config.runtime_root.clone();
        Self::new_with_bridge_runtime_root(bridge_config, runtime_root)
    }

    /// Root is service-owned configuration, not an instance/client-supplied path.
    pub fn new_with_bridge_runtime_root(bridge_config: BridgeConfig, bridge_runtime_root: PathBuf) -> Self {
        Self {
            instances: Arc::new(RwLock::new(HashMap::new())),
            stdin_handles: Arc::new(RwLock::new(HashMap::new())),
            processes: Arc::new(RwLock::new(HashMap::new())),
            snapshots: Arc::new(RwLock::new(HashMap::new())),
            current_run_logs: Arc::new(RwLock::new(HashMap::new())),
            leases: Default::default(),
            shutting_down: Default::default(),
            bridge_runtimes: Arc::new(RwLock::new(HashMap::new())),
            message_captures: Arc::new(RwLock::new(HashMap::new())),
            bridge_config,
            bridge_runtime_root,
            installed_loader_versions: RwLock::new(HashMap::new()),
            bridge_installations: RwLock::new(HashMap::new()),
        }
    }

    /// Convenience accessor for application persistence.
    pub async fn last_exit(&self, id: &str) -> Option<RuntimeExit> {
        self.runtime_snapshot(id).await.ok().and_then(|snapshot| snapshot.last_exit)
    }

    /// Update only durable presentation fields, never replace a live runtime snapshot.
    pub(crate) async fn set_display_name(&self, id: &str, name: String, updated_at: String) -> Result<(), InstanceError> {
        let mut instances = self.instances.write().await;
        let meta = instances.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        meta.name = name;
        meta.updated_at = updated_at;
        Ok(())
    }

    /// Restore metadata only. No process ownership or PID-based signalling is restored.
    pub async fn restore_instance(&self, meta: InstanceMetadata) -> Result<(), InstanceError> {
        if !matches!(meta.state, InstanceState::Stopped | InstanceState::Crashed) || meta.pid.is_some() {
            return Err(InstanceError::LaunchFailed("Restore requires Stopped/Crashed with no PID".into()));
        }
        let mut instances = self.instances.write().await;
        ensure_registration_available(&instances, &meta)?;
        instances.insert(meta.id.clone(), meta);
        Ok(())
    }

    /// An atomic state-guarded view suitable for persisting a RunRecord.
    pub async fn runtime_snapshot(&self, id: &str) -> Result<RuntimeSnapshot, InstanceError> {
        let instances = self.instances.read().await;
        if !instances.contains_key(id) { return Err(InstanceError::NotFound(id.into())); }
        Ok(self.snapshots.read().await.get(id).cloned().unwrap_or_default())
    }

    /// Supervisor identity, independent of the state of the file on disk.
    pub(crate) async fn active_run_log_id(&self, id: &str) -> Option<String> {
        self.current_run_logs.read().await.get(id).cloned()
    }

    /// The run log the manager is currently supervising for `id`, if any. A
    /// stopped instance has no current run, even though its last log remains.
    pub async fn current_run_log(&self, id: &str) -> Option<RunLogInfo> {
        let instance_dir = self.instances.read().await.get(id)?.instance_dir.clone();
        let log_id = self.current_run_logs.read().await.get(id)?.clone();
        let runs = verified_runs_dir(&instance_dir).ok().flatten()?;
        let path = runs.join(format!("{log_id}.log"));
        if !is_regular_file(&path) { return None; }
        let size_bytes = std::fs::symlink_metadata(&path).ok()?.len();
        Some(RunLogInfo {
            started_at_ms: run_log_started_at_ms(&log_id),
            current: true,
            id: log_id,
            size_bytes,
        })
    }

    /// Every retained run log for `id`, newest first, with the current run
    /// marked. Unknown instances are NotFound.
    pub async fn list_run_logs(&self, id: &str) -> Result<Vec<RunLogInfo>, InstanceError> {
        let instance_dir = {
            let instances = self.instances.read().await;
            instances
                .get(id)
                .map(|inst| inst.instance_dir.clone())
                .ok_or_else(|| InstanceError::NotFound(id.to_string()))?
        };
        let current = self.current_run_logs.read().await.get(id).cloned();
        Ok(scan_run_logs(&instance_dir, current.as_deref()))
    }

    /// Permanently reject new starts, then stop every owned child (not stored PIDs).
    /// Call and await this before shutting down the Tokio runtime.
    pub async fn shutdown_all(&self) -> Result<(), InstanceError> {
        self.inhibit_starts();
        let ids = {
            let mut guard = self.instances.write().await;
            let processes = self.processes.read().await;
            for (id, run) in processes.iter() {
                if let Some(inst) = guard.get_mut(id) { inst.state = InstanceState::Stopping; }
                let _ = run.stop.try_send(ProcessStop::Requested);
            }
            processes.keys().cloned().collect::<Vec<_>>()
        };
        let mut errors = Vec::new();
        for id in ids {
            // A child can finish naturally between the snapshot and this call.
            if let Err(error) = self.stop_instance_owned(&id).await {
                if self.processes.read().await.contains_key(&id) { errors.push(error.to_string()); }
            }
        }
        if errors.is_empty() { Ok(()) }
        else { Err(InstanceError::LaunchFailed(errors.join("; "))) }
    }

    /// Service-authorized artifact import/selection is external; this guard serializes
    /// installation with launch and keeps the verified exact compatibility facts.
    pub async fn install_bridge(
        &self, id: &str, artifacts: Arc<BridgeArtifactManager>, artifact_id: &str,
        target: BridgeCompatibility,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed) || inst.pid.is_some() {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        self.validate_bridge_target(&stopped_inst, &target).await?;
        let receipt = artifacts.install(&stopped_inst, artifact_id, &target).map_err(bridge_install_failure)?;
        self.bridge_installations.write().await.insert(id.into(), ManagedBridge {
            artifacts, artifact_id: artifact_id.into(), bridge_version: receipt.bridge_version.clone(),
            target, enabled: true, manual: false,
        });
        Ok(receipt)
    }

    /// Manually install (or restore) a specific `artifact_id` chosen by the user,
    /// even when the instance has no persisted `loader_version` or its version range
    /// did not auto-match.
    pub async fn install_bridge_selected(
        &self, id: &str, artifacts: Arc<BridgeArtifactManager>, artifact_id: &str,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        self.bind_bridge_selected(id, artifacts, artifact_id, BridgeWritePolicy::Allow).await
    }

    pub(crate) async fn bind_bridge_selected(
        &self, id: &str, artifacts: Arc<BridgeArtifactManager>, artifact_id: &str, policy: BridgeWritePolicy,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed) || inst.pid.is_some() {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let loader = stopped_inst.loader.ok_or_else(|| bridge_failure("instance has no supported loader"))?;
        if !matches!(
            loader,
            crate::modpack::ModLoaderType::NeoForge
                | crate::modpack::ModLoaderType::Forge
                | crate::modpack::ModLoaderType::Fabric
        ) {
            return Err(bridge_failure("instance loader does not support the managed bridge"));
        }
        if stopped_inst.mc_version.trim().is_empty() {
            return Err(bridge_failure("instance Minecraft version is unavailable"));
        }
        let receipt_version = self.installed_loader_versions.read().await.get(&stopped_inst.id).cloned();
        let metadata_version = stopped_inst.loader_version.clone();
        let disk_version = fabric_loader_version_from_disk(&stopped_inst);
        // Unknown/conflicting launch facts may support legacy manual selection,
        // but must never be mistaken for a candidate's exact validated build.
        let loader_version = loader_version_from_args(&stopped_inst).and_then(|args_version| agree_loader_versions([
            receipt_version.as_deref(),
            metadata_version.as_deref(),
            args_version.as_deref(),
            disk_version.as_deref(),
        ]));
        let mc_version = bridge_mc_version(&stopped_inst)?;
        // The narrow MC alias requires known, agreeing loader facts even for a
        // manual selection; do not turn a disagreement into a wildcard hello.
        let loader_version = if mc_version != stopped_inst.mc_version {
            loader_version?
        } else {
            loader_version.unwrap_or_else(|_| "*".to_string())
        };
        let java_major = probe_bridge_java(&stopped_inst.launch_spec.java_path).await?;
        let target = BridgeCompatibility {
            mc_version,
            loader,
            loader_version,
            java_major,
            protocol: 1,
        };
        let receipt = artifacts.selected_with_policy(&stopped_inst, artifact_id, java_major, policy,
            Some(SelectionCheck::Manual(&target))).map_err(bridge_install_failure)?;
        self.bridge_installations.write().await.insert(id.into(), ManagedBridge {
            artifacts,
            artifact_id: artifact_id.into(),
            bridge_version: receipt.bridge_version.clone(),
            target,
            enabled: true,
            manual: true,
        });
        Ok(receipt)
    }

    pub async fn enable_bridge(&self, id: &str, enabled: bool) -> Result<(), InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed) || inst.pid.is_some() {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let bridge = bridges.get_mut(id).ok_or_else(|| InstanceError::LaunchFailed("No managed bridge installation".into()))?;
        // Disabling removes the managed mod, rather than leaving a loaded mod with no IPC.
        if enabled {
            self.validate_bridge_target(&stopped_inst, &bridge.target).await?;
            let receipt = if bridge.manual {
                bridge.artifacts.selected_with_policy(&stopped_inst, &bridge.artifact_id, bridge.target.java_major, BridgeWritePolicy::Allow, Some(SelectionCheck::Manual(&bridge.target))).map_err(bridge_failure)?
            } else {
                bridge.artifacts.install(&stopped_inst, &bridge.artifact_id, &bridge.target).map_err(bridge_failure)?
            };
            bridge.bridge_version = receipt.bridge_version;
        } else { bridge.artifacts.uninstall(&stopped_inst).map_err(bridge_failure)?; }
        bridge.enabled = enabled;
        Ok(())
    }

    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed) || inst.pid.is_some() {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let Some(bridge) = bridges.get(id) else { return Ok(false); };
        let removed = bridge.artifacts.uninstall(&stopped_inst).map_err(bridge_failure)?;
        bridges.remove(id);
        Ok(removed)
    }

    pub async fn uninstall_bridge_with_store(
        &self, id: &str, artifacts: &BridgeArtifactManager,
    ) -> Result<bool, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed) || inst.pid.is_some() {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let removed = artifacts.uninstall(&stopped_inst).map_err(bridge_failure)?;
        bridges.remove(id);
        Ok(removed)
    }

    /// Read-only status of the manager's in-memory bridge binding. `NotFound`
    /// when the instance is unknown; `None` when it has no managed bridge.
    pub async fn bridge_installation(&self, id: &str) -> Result<Option<BridgeInstallationStatus>, InstanceError> {
        if !self.instances.read().await.contains_key(id) {
            return Err(InstanceError::NotFound(id.into()));
        }
        Ok(self.bridge_installations.read().await.get(id).map(|bridge| BridgeInstallationStatus {
            artifact_id: bridge.artifact_id.clone(),
            bridge_version: bridge.bridge_version.clone(),
            enabled: bridge.enabled,
        }))
    }

    /// Derive the exact bridge compatibility facts for an instance: a supported
    /// loader, a non-empty Minecraft version, a loader version agreed on by the
    /// receipt, the persisted metadata and the launch args, and the probed Java
    /// major. Any disagreement between the known sources fails closed.
    pub async fn resolve_bridge_target(&self, id: &str) -> Result<BridgeCompatibility, InstanceError> {
        let inst = self.get_instance(id).await.ok_or_else(|| InstanceError::NotFound(id.into()))?;
        let loader = inst.loader.ok_or_else(|| bridge_failure("instance has no supported loader"))?;
        if !matches!(
            loader,
            crate::modpack::ModLoaderType::NeoForge
                | crate::modpack::ModLoaderType::Forge
                | crate::modpack::ModLoaderType::Fabric
        ) {
            return Err(bridge_failure("instance loader does not support the managed bridge"));
        }
        if inst.mc_version.trim().is_empty() {
            return Err(bridge_failure("instance Minecraft version is unavailable"));
        }
        let receipt_version = self.installed_loader_versions.read().await.get(&inst.id).cloned();
        let metadata_version = inst.loader_version.clone();
        let args_version = loader_version_from_args(&inst)?;
        let disk_version = fabric_loader_version_from_disk(&inst);
        let loader_version = agree_loader_versions([
            receipt_version.as_deref(),
            metadata_version.as_deref(),
            args_version.as_deref(),
            disk_version.as_deref(),
        ])?;
        let mc_version = bridge_mc_version(&inst)?;
        let java_major = probe_bridge_java(&inst.launch_spec.java_path).await?;
        Ok(BridgeCompatibility {
            mc_version,
            loader,
            loader_version,
            java_major,
            protocol: 1,
        })
    }

    async fn validate_bridge_target(&self, inst: &InstanceMetadata, target: &BridgeCompatibility) -> Result<(), InstanceError> {
        let mc_version = bridge_mc_version(inst)?;
        if inst.loader != Some(target.loader)
            || mc_version != target.mc_version
            || target.protocol != 1
        {
            return Err(bridge_failure("incompatible instance"));
        }
        if target.loader_version != "*" || mc_version != inst.mc_version {
            let receipt_version = self.installed_loader_versions.read().await.get(&inst.id).cloned();
            let args_version = loader_version_from_args(inst)?;
            // Cross-check the persisted metadata version too, so a drifted record is
            // rejected rather than silently accepted from a single source.
            let disk_version = fabric_loader_version_from_disk(inst);
            let actual_loader = agree_loader_versions([
                receipt_version.as_deref(),
                inst.loader_version.as_deref(),
                args_version.as_deref(),
                disk_version.as_deref(),
            ])?;
            if actual_loader != target.loader_version { return Err(bridge_failure("loader mismatch")); }
        }
        let actual_java = probe_bridge_java(&inst.launch_spec.java_path).await?;
        if actual_java != target.java_major { return Err(bridge_failure("Java mismatch")); }
        Ok(())
    }

    async fn prepare_bridge(&self, inst: &InstanceMetadata, policy: BridgeWritePolicy) -> Result<Option<Arc<BridgeRuntime>>, InstanceError> {
        let bridges = self.bridge_installations.read().await;
        let Some(bridge) = bridges.get(&inst.id).filter(|bridge| bridge.enabled) else { return Ok(None); };
        self.validate_bridge_target(inst, &bridge.target).await?;
        // Re-verify CAS, receipt ownership and installed bytes at every launch.
        let receipt = if bridge.manual || policy == BridgeWritePolicy::VerifyOnly {
            bridge.artifacts.selected_with_policy(inst, &bridge.artifact_id, bridge.target.java_major, policy, Some(if bridge.manual { SelectionCheck::Manual(&bridge.target) } else { SelectionCheck::Automatic(&bridge.target) })).map_err(bridge_failure)?
        } else {
            bridge.artifacts.install(inst, &bridge.artifact_id, &bridge.target).map_err(bridge_failure)?
        };
        // Random generation identity prevents stale-run reuse; this is not an auth token.
        // IPC deliberately generates no authentication credential.
        let mut entropy = [0u8; 16];
        std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut entropy)?;
        let run_id: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
        // Keep the service IPC endpoint outside /tmp and the game-controlled VFS.
        ensure_private_runtime_root(&self.bridge_runtime_root)?;
        let root = std::fs::canonicalize(&self.bridge_runtime_root)?;
        let instance_root = std::fs::canonicalize(&inst.instance_dir)?;
        if root.starts_with(&instance_root) || instance_root.starts_with(&root) { return Err(bridge_failure("runtime and instance roots must be disjoint")); }
        let directory = root.join(&run_id);
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let mut config = self.bridge_config.clone();
        config.identity.run_id = run_id;
        config.identity.loader = match bridge.target.loader {
            crate::modpack::ModLoaderType::NeoForge => "neoforge".into(),
            crate::modpack::ModLoaderType::Forge => "forge".into(),
            crate::modpack::ModLoaderType::Fabric => "fabric".into(),
            _ => "unknown".into(),
        };
        config.identity.loader_version = bridge.target.loader_version.clone();
        config.identity.mc_version = bridge.target.mc_version.clone();
        config.identity.bridge_version = receipt.bridge_version;
        match BridgeRuntime::bind(directory.join("ipc.sock"), config).await {
            Ok(runtime) => Ok(Some(runtime)),
            Err(error) => { let _ = std::fs::remove_dir(&directory); Err(bridge_failure(error)) }
        }
    }

    pub async fn message_capture(&self, id: &str) -> Option<Arc<crate::messages::MessageCapture>> {
        self.message_captures.read().await.get(id).cloned()
    }
    pub async fn message_status(&self, id: &str) -> Result<serde_json::Value, InstanceError> {
        let instances = self.instances.read().await;
        let inst=instances.get(id).ok_or_else(||InstanceError::NotFound(id.into()))?;
        let mut status=self.bridge_runtimes.read().await.get(id).map(|r| r.message_status()).unwrap_or_else(||
            serde_json::json!({"connected":false,"supported":false,"partial":false,"capabilities":[],
                "event_capabilities":crate::bridge::message_event_capabilities(&[])}));
        let capture=self.message_capture(id).await;
        status["run_id"]=serde_json::json!(capture.as_ref().map(|c|&c.run_id));
        status["dropped"]=serde_json::json!(capture.as_ref().map_or(0,|c|c.dropped.load(std::sync::atomic::Ordering::Relaxed)));
        status["storage_failed"]=serde_json::json!(capture.as_ref().is_some_and(|c|c.storage_failed.load(std::sync::atomic::Ordering::Relaxed)));
        let server_chat = status["event_capabilities"]["server_chat"] == true;
        status["can_send"] = serde_json::json!(inst.state == InstanceState::Running && server_chat
            && self.stdin_handles.read().await.contains_key(id));
        Ok(status)
    }
    /// Bridge calls hold the instance read guard for the bounded request, preventing
    /// a stop/start transition from redirecting a response into another run.
    pub async fn bridge_command(&self, id: &str, command: &str) -> Result<CommandResult, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running { return Err(InstanceError::LaunchFailed("Bridge instance is not running".into())); }
        let runtime = self.bridge_runtimes.read().await.get(id).cloned()
            .ok_or_else(|| InstanceError::LaunchFailed("Bridge unavailable".into()))?;
        runtime.command(command).await.map_err(bridge_failure)
    }

    pub async fn complete_command(&self, id: &str, buffer: &str, cursor: usize) -> Result<CompletionResult, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running { return Err(InstanceError::LaunchFailed("Bridge instance is not running".into())); }
        let runtime = self.bridge_runtimes.read().await.get(id).cloned()
            .ok_or_else(|| InstanceError::LaunchFailed("Bridge unavailable".into()))?;
        runtime.complete(buffer, cursor).await.map_err(bridge_failure)
    }

    pub async fn bridge_telemetry(&self, id: &str) -> Result<Option<TelemetrySnapshot>, InstanceError> {
        let lock = self.instances.read().await;
        if !lock.contains_key(id) { return Err(InstanceError::NotFound(id.into())); }
        Ok(self.bridge_runtimes.read().await.get(id).and_then(|runtime| runtime.latest_telemetry()))
    }

    /// 仅供测试/内部使用：手动强制设置实例状态与 PID
    pub async fn set_instance_state_for_test(&self, id: &str, state: InstanceState, pid: Option<u32>) {
        let mut lock = self.instances.write().await;
        if let Some(inst) = lock.get_mut(id) {
            inst.state = state;
            inst.pid = pid;
        }
    }

    /// 接收 Installer 安装交付的成果并注册为新实例 (初始状态为 STOPPED)
    /// 名称严格遵循平台信息生成真实展示名（如 "平台整合包名称 + 版本号"）
    pub async fn register_installed(
        &self,
        res: &InstallResult,
        custom_name: Option<&str>,
        instance_dir: PathBuf,
    ) -> Result<InstanceMetadata, InstanceError> {
        let display_name = match custom_name.filter(|s| !s.trim().is_empty()) {
            Some(n) => n.to_string(),
            None => {
                if let Some(ref origin) = res.receipt.modpack_origin {
                    let clean_ver = origin
                        .version_name
                        .trim_end_matches(".zip")
                        .trim_end_matches(".mrpack")
                        .trim_end_matches(".jar")
                        .trim();
                    if clean_ver.starts_with(&origin.project_name) {
                        clean_ver.to_string()
                    } else {
                        format!("{} {}", origin.project_name, clean_ver)
                    }
                } else if let Some(ref loader_ver) = res.receipt.loader_version {
                    format!("Minecraft {} ({})", res.receipt.mc_version, loader_ver)
                } else {
                    format!("Minecraft Server {}", res.receipt.mc_version)
                }
            }
        };

        let meta = InstanceMetadata {
            id: res.instance_id.clone(),
            name: display_name,
            mc_version: res.receipt.mc_version.clone(),
            loader: res.receipt.loader,
            loader_version: res.receipt.loader_version.clone(),
            instance_dir,
            launch_spec: res.launch_spec.clone(),
            jvm_options: Some(crate::instance::launch_args::InstanceJvmOptions {
                java_path: res.launch_spec.java_path.clone(),
                xms: "1024M".to_string(),
                xmx: "2048M".to_string(),
                custom_flags: vec!["-XX:+UseG1GC".to_string()],
                game_args: vec!["nogui".to_string()],
                env: res.launch_spec.env.clone(),
            }),
            state: InstanceState::Stopped,
            pid: None,
            modpack_info: res.receipt.modpack_origin.clone(),
            created_at: res.receipt.installed_at.clone(),
            updated_at: res.receipt.installed_at.clone(),
        };

        let mut lock = self.instances.write().await;
        ensure_registration_available(&lock, &meta)?;
        let mut loader_versions = self.installed_loader_versions.write().await;
        if let Some(version) = &res.receipt.loader_version {
            loader_versions.insert(meta.id.clone(), version.clone());
        } else { loader_versions.remove(&meta.id); }
        drop(loader_versions);
        lock.insert(meta.id.clone(), meta.clone());
        info!("Registered new instance '{}' ({}) in STOPPED state.", meta.name, meta.id);
        Ok(meta)
    }

    /// 检查指定实例的整合包是否存在可用新版本
    pub async fn check_for_updates(
        &self,
        id: &str,
        fetcher: &dyn crate::fetcher::traits::ArtifactFetcher,
    ) -> Result<Option<ModpackUpdateNotice>, InstanceError> {
        // Snapshot provenance before network I/O; a slow provider must not block instance writes.
        let origin = {
            let instances = self.instances.read().await;
            let instance = instances.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
            instance.modpack_info.clone()
        };
        let Some(origin) = origin else { return Ok(None) };

        // 查询该整合包在平台上的最新详情
        let detail = fetcher
            .get_modpack_detail(origin.provider, &origin.project_id)
            .await
            .map_err(|e| InstanceError::LaunchFailed(format!("Failed to query remote modpack detail: {}", e)))?;

        // 查找最新版本
        if let Some(latest) = detail.versions.first() {
            let has_update = latest.version_id != origin.version_id;
            Ok(Some(ModpackUpdateNotice {
                current_version_id: origin.version_id.clone(),
                current_version_name: origin.version_name.clone(),
                latest_version_id: latest.version_id.clone(),
                latest_version_name: latest.version_name.clone(),
                has_update,
                release_channel: format!("{:?}", latest.channel).to_lowercase(),
            }))
        } else {
            Ok(None)
        }
    }

    /// 浏览所有实例元数据列表
    pub async fn list_instances(&self) -> Vec<InstanceMetadata> {
        let lock = self.instances.read().await;
        lock.values().cloned().collect()
    }

    /// 获取特定实例的元数据
    pub async fn get_instance(&self, id: &str) -> Option<InstanceMetadata> {
        let lock = self.instances.read().await;
        lock.get(id).cloned()
    }

    /// 更新实例的 JVM 启动配置与参数 (受 State Guard 严格互斥保护: 只有 Stopped 状态才允许修改)
    pub async fn update_jvm_options(
        &self,
        id: &str,
        new_opts: crate::instance::launch_args::InstanceJvmOptions,
        check_java_exists: bool,
    ) -> Result<InstanceMetadata, InstanceError> {
        new_opts.validate(check_java_exists)?;

        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        // State Guard 校验：必须处于 Stopped 状态
        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        // 重新同步 launch_spec 中的参数列表 (与安装期共享同一套解析)
        let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);

        let synthesized = new_opts.synthesize_args(
            &inst.instance_dir,
            target.unix_args.as_deref(),
            target.jar.as_deref(),
        );

        inst.launch_spec.java_path = new_opts.java_path.clone();
        inst.launch_spec.jvm_args = synthesized;
        inst.launch_spec.env = new_opts.env.clone();
        inst.jvm_options = Some(new_opts);
        inst.updated_at = format!(
            "timestamp:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );

        info!("Updated JVM options for instance '{}' ({}).", inst.name, inst.id);
        Ok(inst.clone())
    }

    /// The application must validate/probe a service-owned Java path first.
    pub(crate) async fn apply_managed_java(&self, id: &str, java: std::path::PathBuf) -> Result<InstanceMetadata, InstanceError> {
        let mut instances = self.instances.write().await;
        let instance = instances.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if instance.pid.is_some() || !matches!(instance.state, InstanceState::Stopped | InstanceState::Crashed) {
            return Err(InstanceError::NotStopped(id.into(), instance.state));
        }
        instance.launch_spec.java_path = java.clone();
        if let Some(options) = &mut instance.jvm_options { options.java_path = java; }
        Ok(instance.clone())
    }

    pub async fn apply_managed_jvm_parameters(
        &self, id: &str, spec: crate::installer::types::LaunchSpec, options: Option<crate::instance::launch_args::InstanceJvmOptions>,
    ) -> Result<InstanceMetadata, InstanceError> {
        let mut instances = self.instances.write().await;
        let instance = instances.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if instance.pid.is_some() || !matches!(instance.state, InstanceState::Stopped | InstanceState::Crashed) {
            return Err(InstanceError::NotStopped(id.into(), instance.state));
        }
        if instance.launch_spec.java_path != spec.java_path || instance.launch_spec.working_dir != spec.working_dir || instance.launch_spec.env != spec.env {
            return Err(InstanceError::LaunchFailed("只允许修改 JVM 参数，不允许替换 Java/工作目录/环境".into()));
        }
        instance.launch_spec = spec;
        instance.jvm_options = options;
        Ok(instance.clone())
    }

    /// 获取实例当前的启动命令单行预览字符串
    pub async fn get_command_preview(&self, id: &str) -> Result<String, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let preview = if let Some(ref opts) = inst.jvm_options {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            opts.synthesize_command_preview(
                &inst.instance_dir,
                target.unix_args.as_deref(),
                target.jar.as_deref(),
            )
        } else {
            format!(
                "{} {}",
                inst.launch_spec.java_path.display(),
                inst.launch_spec.jvm_args.join(" ")
            )
        };

        Ok(preview)
    }

    /// 统一启动实例 (适用于 Vanilla / Paper / NeoForge / Fabric 各类服务端)
    pub async fn start_instance(&self, id: &str) -> Result<u32, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        self.start_instance_owned(id, BridgeWritePolicy::Allow).await
    }

    pub(crate) async fn start_instance_owned(&self, id: &str, bridge_policy: BridgeWritePolicy) -> Result<u32, InstanceError> {
        let mut lock = self.instances.write().await;
        if *self.shutting_down.lock().unwrap() {
            return Err(InstanceError::LaunchFailed("Instance manager is shutting down".into()));
        }
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        // Re-check immediately in the common launch path, including direct/vanilla callers.
        super::preflight::validate_properties(inst).await.map_err(InstanceError::LaunchFailed)?;
        self.snapshots.write().await.insert(id.into(), RuntimeSnapshot::default());
        if !inst.launch_spec.java_path.exists() {
            return Err(InstanceError::JavaNotFound(inst.launch_spec.java_path.clone()));
        }

        // 如果用户配置了结构化 jvm_options，则实时刷新一次合成参数
        if let Some(ref opts) = inst.jvm_options {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            inst.launch_spec.jvm_args = opts.synthesize_args(
                &inst.instance_dir,
                target.unix_args.as_deref(),
                target.jar.as_deref(),
            );
        }

        // Legacy Forge 1.7.10 launchers crash under Java 8u20+ before Minecraft starts
        // (MinecraftForge/FML PR #501). Apply the shared installer patch here too so
        // already-registered instances are repaired at launch time. Idempotent.
        if inst.loader == Some(crate::modpack::ModLoaderType::Forge) {
            let target = crate::installer::loader::resolve_launch_target(&inst.instance_dir);
            if let Some(jar) = target.jar.as_deref() {
                if jar.starts_with("forge-") && jar.ends_with(".jar") {
                    if let Err(error) =
                        crate::installer::loader::patch_legacy_forge_launcher(&inst.instance_dir.join(jar))
                    {
                        tracing::warn!(%error, instance = %inst.id, "Legacy Forge launcher compatibility patch skipped");
                    }
                }
            }
        }

        let process_log = open_process_log(&inst.instance_dir)?;
        let run_log_id = process_log.log_id().to_string();
        let runtime = self.prepare_bridge(inst, bridge_policy).await?;
        let mut cmd = tokio::process::Command::new(&inst.launch_spec.java_path);
        cmd.current_dir(&inst.launch_spec.working_dir);
        cmd.args(&inst.launch_spec.jvm_args);
        cmd.envs(&inst.launch_spec.env);
        // Socket and run identity belong only to this launch, not persisted previews.
        for key in ["MCS_BRIDGE_SOCKET", "MCS_BRIDGE_RUN_ID"] { cmd.env_remove(key); }
        // Legacy cleanup only: no IPC secret is issued or required.
        cmd.env_remove("MCS_BRIDGE_SECRET");
        if let Some(runtime) = &runtime { cmd.envs(runtime.session().env_vars()); }
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.kill_on_drop(true);
        let spawn = {
            // Linearize shutdown with the actual OS spawn, not preflight.
            let inhibited = self.shutting_down.lock().unwrap();
            if *inhibited { Err(std::io::Error::other("Instance manager is shutting down")) } else { cmd.spawn() }
        };
        let mut child = match spawn {
            Ok(child) => child,
            Err(error) => {
                // A run that never spawned must not leave an empty log behind.
                process_log.discard();
                if let Some(runtime) = runtime { close_bridge(&runtime).await; }
                return Err(error.into());
            }
        };
        let pid = child.id().expect("spawned child has a PID");
        let message_capture=match crate::messages::MessageWriter::create(&inst.instance_dir,&run_log_id) {
            Ok(writer)=>crate::messages::MessageCapture::new(writer),
            Err(_)=>crate::messages::MessageCapture::unavailable(run_log_id.clone()),
        };
        if let Some(runtime)=&runtime {runtime.attach_messages(message_capture.clone());}
        self.message_captures.write().await.insert(id.to_owned(),message_capture.clone());
        // Remember and retain this run's log before the child can write to it.
        self.current_run_logs.write().await.insert(id.to_owned(), run_log_id.clone());
        prune_run_logs(&inst.instance_dir, RUN_LOG_RETENTION);
        self.snapshots.write().await.insert(id.into(), RuntimeSnapshot { pid: Some(pid), last_exit: None });
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let mut log_task = tokio::spawn(capture_process_log(stdout, stderr, process_log));
        if let Some(stdin) = child.stdin.take() { self.stdin_handles.write().await.insert(id.to_owned(), stdin); }
        if let Some(runtime) = &runtime { self.bridge_runtimes.write().await.insert(id.to_owned(), runtime.clone()); }
        // Running means the owned process spawned, not game/Bridge readiness.
        // Large packs can take arbitrarily long before their first server tick.
        inst.state = InstanceState::Running;
        inst.pid = Some(pid);
        let (stop, mut stop_rx) = mpsc::channel(1);
        let (done_tx, done) = watch::channel(false);
        self.processes.write().await.insert(id.to_owned(), ProcessRun { stop: stop.clone(), done });
        let instances = self.instances.clone();
        let snapshots = self.snapshots.clone();
        let stdins = self.stdin_handles.clone();
        let processes = self.processes.clone();
        let runtimes = self.bridge_runtimes.clone();
        let message_captures=self.message_captures.clone();
        let current_run_logs = self.current_run_logs.clone();
        let instance_id = id.to_owned();
        // The configured request deadline also bounds graceful process termination.
        let stop_grace = self.bridge_config.request_timeout;
        tokio::spawn(async move {
            let mut stop_requested = false;
            let mut graceful_stop = false;
            let status = tokio::select! {
                result = child.wait() => result,
                _ = stop_rx.recv() => {
                    stop_requested = true;
                    // Ask Minecraft to save and stop via stdin before OS escalation.
                    use tokio::io::AsyncWriteExt;
                    let graceful = async {
                        let mut handles = stdins.write().await;
                        if let Some(stdin) = handles.get_mut(&instance_id) {
                            stdin.write_all(b"stop\n").await?;
                            stdin.flush().await?;
                        } else {
                            return Err(std::io::Error::other("No stdin for graceful stop"));
                        }
                        drop(handles);
                        child.wait().await
                    };
                    if let Ok(Ok(status)) = tokio::time::timeout(stop_grace, graceful).await {
                        graceful_stop = status.success();
                        Ok(status)
                    } else {
                    // Graceful termination, then bounded escalation, always wait/reap.
                    #[cfg(unix)]
                    {
                        let mut signal = tokio::process::Command::new("kill");
                        signal.arg("-TERM").arg(pid.to_string()).kill_on_drop(true);
                        let _ = tokio::time::timeout(stop_grace, signal.status()).await;
                    }
                    match tokio::time::timeout(stop_grace, child.wait()).await {
                        Ok(result) => result,
                        Err(_) => { let _ = child.start_kill(); child.wait().await }
                    }
                    }
                }
            };
            // Reaped but still finalizing: reject commands/restarts and retain the
            // current run until its data is readable from disk. A later stop waiter
            // must not turn a previously observed crash into a clean exit.
            let stopped = {
                let mut lock = instances.write().await;
                let mut requested = stop_requested;
                if let Some(inst) = lock.get_mut(&instance_id).filter(|inst| inst.pid == Some(pid)) {
                    requested |= inst.state == InstanceState::Stopping;
                    inst.state = InstanceState::Stopping;
                }
                requested || status.as_ref().is_ok_and(|s| s.success())
            };
            let exit_reason = process_exit_description(&status, stop_requested);
            let unexpected = !stop_requested && !status.as_ref().is_ok_and(|s| s.success());
            let footer = format!("\n[MCS/{}] {exit_reason}\n", if unexpected { "ERROR" } else { "INFO" });
            // Descendants may retain inherited pipes; never wait unboundedly for EOF.
            let log_error = match tokio::time::timeout(std::time::Duration::from_secs(1), &mut log_task).await {
                Ok(Ok(Ok(mut log))) => log.append(footer.as_bytes()).err().map(|e| format!("进程退出摘要写入失败：{e}")),
                Ok(Ok(Err(error))) => Some(format!("Process log failed: {error}")),
                Ok(Err(error)) => Some(format!("Process log task failed: {error}")),
                Err(_) => { log_task.abort(); Some("Process log drain timed out".into()) }
            };
            // The child owner retains its PID/run binding until the IPC producer and
            // disk worker have finished. Do not hide the live capture or hold the
            // global instance lock across socket drain / potentially slow fsync.
            if let Some(runtime) = runtime { close_bridge(&runtime).await; }
            message_capture.finish().await;
            if message_capture.storage_failed.load(std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(instance = %instance_id, run = %message_capture.run_id, "Message archive incomplete at run end");
            }
            let mut lock = instances.write().await;
            if let Some(inst) = lock.get_mut(&instance_id) {
                if inst.pid == Some(pid) {
                    message_captures.write().await.remove(&instance_id);
                    runtimes.write().await.remove(&instance_id);
                    stdins.write().await.remove(&instance_id);
                    processes.write().await.remove(&instance_id);
                    current_run_logs.write().await.remove(&instance_id);
                    let error = match &status {
                        Err(_) => Some(exit_reason.clone()),
                        Ok(status) if !status.success() && !stop_requested => Some(exit_reason.clone()),
                        _ => log_error,
                    };
                    snapshots.write().await.insert(instance_id.clone(), RuntimeSnapshot {
                        pid: None,
                        last_exit: Some(RuntimeExit { pid, graceful_stop, exit_code: status.as_ref().ok().and_then(|s| s.code()), error }),
                    });
                    inst.pid = None;
                    inst.state = if stopped {
                        InstanceState::Stopped
                    } else { InstanceState::Crashed };
                }
            }
            done_tx.send_replace(true);
        });
        info!("Instance '{}' started with PID {}.", id, pid);
        Ok(pid)
    }

    pub async fn send_say(&self, id: &str, message: &str) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
        let instances=self.instances.read().await;
        let inst=instances.get(id).ok_or_else(||InstanceError::NotFound(id.into()))?;
        if inst.state!=InstanceState::Running {return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));}
        if !self.bridge_runtimes.read().await.get(id).is_some_and(|r| r.supports_server_chat()) {
            return Err(InstanceError::ServerChatUnavailable);
        }
        let mut handles=self.stdin_handles.write().await;
        let stdin=handles.get_mut(id).ok_or_else(||InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()))?;
        stdin.write_all(format!("say {message}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }
    /// 向正在运行的实例控制台发送指令。
    ///
    /// Routing rule: the child's **stdin** is always preferred. Writing the
    /// command line to stdin makes the dedicated server execute it itself and
    /// echo the feedback to its stdout, which the manager captures into the run
    /// log the console streams. The bridge's `command` IPC instead returns the
    /// captured output over the socket, and the console API has no channel to
    /// display it, so every command that produces output but no self-logged side
    /// effect (e.g. `list`, `help`, `time query daytime`) would silently vanish.
    /// The bridge path is therefore only a fallback for a bridge-only deployment
    /// that has no usable stdin handle. The bridge IPC command capability itself
    /// is left intact for other callers.
    ///
    /// The command is forwarded verbatim: the API layer already validates it and
    /// strips a single leading `/`, so this method never re-interprets it.
    pub async fn send_command(&self, id: &str, command: &str) -> Result<(), InstanceError> {
        if is_console_stop(command) {
            let _lease = self.lifecycle_lease(id)?;
            if self.get_instance(id).await.ok_or_else(|| InstanceError::NotFound(id.into()))?.state != InstanceState::Running {
                return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
            }
            return self.stop_instance_owned(id).await;
        }
        let _lease = self.mutation_lease(id)?;
        self.dispatch_command(id, command, false).await
    }

    pub(crate) async fn dispatch_command(&self, id: &str, command: &str, require_stdin: bool) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into()));
        }
        // Prefer the child's stdin so the server executes the command and writes
        // the result to stdout (the run log the console tails).
        {
            let mut stdin_map = self.stdin_handles.write().await;
            if let Some(stdin) = stdin_map.get_mut(id) {
                let cmd_with_newline = if command.ends_with('\n') {
                    command.to_string()
                } else {
                    format!("{}\n", command)
                };

                let written = async {
                    stdin.write_all(cmd_with_newline.as_bytes()).await?;
                    stdin.flush().await
                }
                .await;
                if let Err(error) = written {
                    // A closed stdin pipe means the child has exited: the instance is
                    // no longer running. Report that state conflict honestly instead
                    // of masquerading as a generic server error, and do NOT fall back
                    // to the bridge (a present stdin handle means this is not a
                    // bridge-only deployment).
                    tracing::debug!(%error, instance = id, "Console stdin write failed; child is gone");
                    return Err(InstanceError::LaunchFailed(format!(
                        "{CONSOLE_UNAVAILABLE}: console stdin to '{id}' is closed"
                    )));
                }
                info!("Sent console command to instance '{}'.", id);
                return Ok(());
            }
        }
        if require_stdin { return Err(InstanceError::LaunchFailed(CONSOLE_UNAVAILABLE.into())); }
        // No usable stdin handle: only now fall back to the bridge. Its captured
        // output is not routed to the console stream, so this is a last resort for
        // a bridge-only deployment, never the default path.
        if let Some(runtime) = self.bridge_runtimes.read().await.get(id).cloned() {
            let result = runtime.command(command).await.map_err(bridge_failure)?;
            return if result.success { Ok(()) } else { Err(InstanceError::LaunchFailed("Bridge command failed".into())) };
        }
        Err(InstanceError::LaunchFailed(format!(
            "{CONSOLE_UNAVAILABLE}: console stdin for '{id}' is unavailable"
        )))
    }

    /// 执行实例启动前的预飞健康巡检
    pub async fn run_preflight(&self, id: &str) -> Result<crate::instance::preflight::PreflightReport, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let others: Vec<InstanceMetadata> = lock
            .values()
            .filter(|other| other.id != id)
            .cloned()
            .collect();

        let inst = inst.clone();
        drop(lock); // Filesystem/probe work must never hold the global lifecycle gate.
        Ok(crate::instance::preflight::PreflightChecker::check(&inst, &others).await)
    }

    /// 1. 获取指定实例所有已安装模组列表 (只读操作，任何状态均可调用)
    pub async fn list_instance_mods(&self, id: &str) -> Result<Vec<crate::instance::mod_manager::InstalledModInfo>, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::mod_manager::ModManager::list_mods(&inst.instance_dir).await
    }

    /// 2. 切换模组启用/禁用 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn toggle_instance_mod(
        &self,
        id: &str,
        file_name: &str,
        enable: bool,
    ) -> Result<String, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::toggle_mod(&inst.instance_dir, file_name, enable).await
    }

    /// 3. 删除指定模组 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn delete_instance_mod(&self, id: &str, file_name: &str) -> Result<(), InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::delete_mod(&inst.instance_dir, file_name).await
    }

    /// 4. 检查待安装模组的兼容性 (Loader/依赖/纯客户端)
    pub async fn check_mod_compatibility(
        &self,
        id: &str,
        file_name: &str,
        jar_bytes: &[u8],
    ) -> Result<crate::instance::mod_manager::ModCompatibilityReport, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        crate::instance::mod_manager::ModManager::check_compatibility(
            &inst.instance_dir,
            inst.loader,
            &inst.mc_version,
            jar_bytes,
            file_name,
        )
        .await
    }

    /// 5. 安装模组文件 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn install_instance_mod(
        &self,
        id: &str,
        file_name: &str,
        jar_bytes: &[u8],
        force: bool,
    ) -> Result<crate::instance::mod_manager::InstalledModInfo, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        reject_managed_bridge_filename(file_name)?;
        crate::instance::mod_manager::ModManager::install_mod(
            &inst.instance_dir,
            inst.loader,
            &inst.mc_version,
            file_name,
            jar_bytes,
            force,
        )
        .await
    }

    /// 启动已就绪的 Vanilla 实例 (基于标准 LaunchSpec 启动 Java 子进程)
    pub async fn start_vanilla(&self, id: &str) -> Result<u32, InstanceError> {
        self.start_instance(id).await
    }

    /// Operator acknowledgement after a crash. Recovery never substitutes for reaping:
    /// all process/runtime handles must already have been removed by the child owner.
    pub async fn acknowledge_crash(&self, id: &str) -> Result<InstanceMetadata, InstanceError> {
        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Crashed || inst.pid.is_some()
            || self.processes.read().await.contains_key(id)
            || self.stdin_handles.read().await.contains_key(id)
            || self.bridge_runtimes.read().await.contains_key(id)
        {
            return Err(InstanceError::LaunchFailed("Crash acknowledgement requires a fully reaped crashed instance".into()));
        }
        inst.state = InstanceState::Stopped;
        inst.updated_at = format!("timestamp:{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs());
        info!("Instance '{}' crash acknowledged after child cleanup.", id);
        Ok(inst.clone())
    }

    /// Remove an instance the application no longer wants to supervise.
    ///
    /// The caller must have established that the instance is terminal. This
    /// reuses the live-child ownership checks of [`Self::acknowledge_crash`], so
    /// a live or unreaped child can never be silently dropped. The run-log
    /// binding, runtime snapshot, managed bridge binding and any bridge runtime
    /// are cleared with the metadata (a lingering bridge runtime is closed, not
    /// treated as a live child).
    pub(crate) async fn check_removable(&self, id: &str) -> Result<(), InstanceError> {
        let instances = self.instances.read().await;
        let inst = instances.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.pid.is_some() || !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || self.processes.read().await.contains_key(id) || self.stdin_handles.read().await.contains_key(id) {
            return Err(InstanceError::LaunchFailed("删除实例前必须停止且完全回收子进程".into()));
        }
        Ok(())
    }

    pub async fn remove_instance(&self, id: &str) -> Result<(), InstanceError> {
        let mut instances = self.instances.write().await;
        let inst = instances
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.pid.is_some()
            || self.processes.read().await.contains_key(id)
            || self.stdin_handles.read().await.contains_key(id)
        {
            return Err(InstanceError::LaunchFailed(
                "Instance still owns a live process; deletion requires a reaped child".into(),
            ));
        }
        instances.remove(id);
        // Close any bridge runtime before the metadata is dropped. A fully reaped
        // instance normally has none; closing is defensive so no stale IPC
        // endpoint outlives the instance it belonged to.
        if let Some(runtime) = self.bridge_runtimes.write().await.remove(id) {
            close_bridge(&runtime).await;
        }
        if let Some(capture)=self.message_captures.write().await.remove(id) {capture.finish().await;}
        self.current_run_logs.write().await.remove(id);
        self.snapshots.write().await.remove(id);
        self.bridge_installations.write().await.remove(id);
        Ok(())
    }

    /// Mark Stopping under the state guard; only the child owner may mark Stopped.
    pub async fn stop_instance(&self, id: &str) -> Result<(), InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        self.stop_instance_owned(id).await
    }

    pub(crate) async fn stop_instance_owned(&self, id: &str) -> Result<(), InstanceError> {
        let (stop, mut done) = {
            let mut lock = self.instances.write().await;
            let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_owned()))?;
            if inst.state == InstanceState::Stopped { return Ok(()); }
            let processes = self.processes.read().await;
            let run = processes.get(id).ok_or_else(|| InstanceError::LaunchFailed("No owned child process to stop".into()))?;
            inst.state = InstanceState::Stopping;
            (run.stop.clone(), run.done.clone())
        };
        let _ = stop.try_send(ProcessStop::Requested);
        // A timeout is an error, never permission to advertise Stopped before reaping.
        let deadline = self.bridge_config.request_timeout.saturating_mul(3)
            .saturating_add(self.bridge_config.write_timeout)
            .saturating_add(std::time::Duration::from_secs(2));
        tokio::time::timeout(deadline, async {
            loop {
                if *done.borrow_and_update() { return Ok(()); }
                done.changed().await.map_err(|_| InstanceError::LaunchFailed("Child watcher stopped unexpectedly".into()))?;
            }
        }).await.map_err(|_| InstanceError::LaunchFailed("Timed out waiting for owned child to exit".into()))?
    }

    /// 1. 获取世界与全维度概览信息 (只读操作，任何状态均可调用)
    pub async fn get_instance_world_overview(&self, id: &str) -> Result<crate::instance::world_manager::WorldOverview, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::world_manager::WorldManager::get_world_overview(&inst.instance_dir).await
    }

    /// 2. 独立重置某个指定维度 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许重置)
    pub async fn reset_instance_dimension(&self, id: &str, dimension_rel_path: &str) -> Result<usize, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        crate::instance::world_manager::WorldManager::reset_dimension(&inst.instance_dir, dimension_rel_path).await
    }

    /// 3. 创建世界备份 (支持运行时在线热备与停服冷备)
    pub async fn create_instance_backup(
        &self,
        id: &str,
        note: Option<&str>,
    ) -> Result<crate::instance::world_manager::BackupRecord, InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        let is_live = inst.state == InstanceState::Running;

        crate::instance::world_manager::WorldManager::create_backup(&inst.instance_dir, is_live, note).await
    }

    /// 4. 列出实例的所有备份
    pub async fn list_instance_backups(&self, id: &str) -> Result<Vec<crate::instance::world_manager::BackupRecord>, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        crate::instance::world_manager::WorldManager::list_backups(&inst.instance_dir).await
    }

    /// 5. 安全回滚世界备份 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许回滚)
    pub async fn restore_instance_backup(&self, id: &str, backup_id: &str) -> Result<(), InstanceError> {
        let _lease = self.lifecycle_lease(id)?;
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        crate::instance::world_manager::WorldManager::restore_backup(&inst.instance_dir, backup_id).await
    }
}


fn ensure_registration_available(
    instances: &HashMap<String, InstanceMetadata>, meta: &InstanceMetadata,
) -> Result<(), InstanceError> {
    if instances.contains_key(&meta.id) {
        return Err(InstanceError::LaunchFailed("Instance ID already registered".into()));
    }
    let directory = normalized_directory(&meta.instance_dir)?;
    for existing in instances.values() {
        if normalized_directory(&existing.instance_dir)? == directory {
            return Err(InstanceError::LaunchFailed("Instance directory already registered".into()));
        }
    }
    Ok(())
}

// Resolve existing ancestors as well as lexical aliases of not-yet-created paths.
fn normalized_directory(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut result = PathBuf::new();
    for part in absolute.components() {
        match part {
            std::path::Component::ParentDir => { result.pop(); }
            std::path::Component::CurDir => (),
            part => result.push(part),
        }
        match result.canonicalize() {
            Ok(canonical) => result = canonical,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

const PROCESS_LOG_LIMIT: u64 = 4 * 1024 * 1024;

// Every component is opened relative to a pinned directory descriptor. Never
// canonicalize-then-open: an untrusted instance tree may change between syscalls.
pub(crate) fn open_directory_nofollow(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let absolute = std::path::absolute(path)?;
    let mut dir = std::fs::File::open("/")?;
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

pub(crate) fn open_relative(
    dir: &std::fs::File, name: &std::ffi::OsStr, flags: i32,
) -> std::io::Result<std::fs::File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::fd::{AsRawFd, FromRawFd};
    if name.as_bytes().contains(&b'/') || name == "." || name == ".." {
        return Err(std::io::Error::other("Expected one safe path component"));
    }
    let name = std::ffi::CString::new(name.as_bytes())?;
    // SAFETY: dir is live and name is NUL-terminated. The returned fd has one owner.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(),
        flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC, 0o600) };
    if fd < 0 { return Err(std::io::Error::last_os_error()); }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

pub(crate) fn require_single_link_regular(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(std::io::Error::other("Expected a single-link regular file"));
    }
    Ok(())
}

/// Maximum number of per-run log files retained for one instance.
pub const RUN_LOG_RETENTION: usize = 50;
/// Subdirectory (under `.mcs`) that holds one file per supervised run.
const RUN_LOG_SUBDIR: &str = "runs";

/// One per-run process log, as reported to the console and the logs API.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunLogInfo {
    /// Filesystem-safe, sortable id derived from the spawn instant.
    pub id: String,
    /// Spawn instant in epoch milliseconds (the numeric prefix of `id`).
    pub started_at_ms: u64,
    /// Current size of the run log on disk.
    pub size_bytes: u64,
    /// Whether this is the run the manager is currently supervising.
    pub current: bool,
}

/// Whether `id` is a plain `<digits>` or `<digits>-<n>` run log id. Anything
/// containing a path separator, a dot or other bytes is rejected, so an id can
/// never escape `.mcs/runs`.
pub fn valid_run_log_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let Some(first) = parts.next() else { return false; };
    if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    match parts.next() {
        None => true,
        Some(suffix) => {
            !suffix.is_empty()
                && suffix.bytes().all(|byte| byte.is_ascii_digit())
                && parts.next().is_none()
        }
    }
}

/// The numeric spawn instant encoded in a run log id.
fn run_log_started_at_ms(id: &str) -> u64 {
    id.split('-')
        .next()
        .and_then(|prefix| prefix.parse().ok())
        .unwrap_or(0)
}

/// Strip the `.log` suffix and return the id only when it is a valid run id.
fn run_log_id_from_name(name: &str) -> Option<String> {
    let id = name.strip_suffix(".log")?;
    valid_run_log_id(id).then(|| id.to_string())
}

/// Resolve `<instance_dir>/.mcs/runs` only when both `.mcs` and `runs` are real
/// directories, never symlinks. `Ok(None)` means it does not exist yet.
fn verified_runs_dir(instance_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    let logs = instance_dir.join(".mcs");
    match std::fs::symlink_metadata(&logs) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => return Err(std::io::Error::other(".mcs is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let runs = logs.join(RUN_LOG_SUBDIR);
    match std::fs::symlink_metadata(&runs) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(Some(runs)),
        Ok(_) => Err(std::io::Error::other("runs is not a real directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// True only for a single-link regular file (never a symlink, directory or FIFO).
fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.is_file() && !meta.file_type().is_symlink())
        .unwrap_or(false)
}

/// Every per-run log inside `.mcs/runs`, newest first. `current_id` marks the
/// active run. Non-regular entries and unknown names are skipped, never opened.
pub fn scan_run_logs(instance_dir: &Path, current_id: Option<&str>) -> Vec<RunLogInfo> {
    let Ok(Some(runs)) = verified_runs_dir(instance_dir) else { return Vec::new(); };
    let Ok(entries) = std::fs::read_dir(&runs) else { return Vec::new(); };
    let mut logs: Vec<RunLogInfo> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = run_log_id_from_name(name.to_str()?)?;
            let path = runs.join(format!("{id}.log"));
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() { return None; }
            Some(RunLogInfo {
                started_at_ms: run_log_started_at_ms(&id),
                current: current_id == Some(id.as_str()),
                id,
                size_bytes: meta.len(),
            })
        })
        .collect();
    logs.sort_by(|left, right| {
        right
            .started_at_ms
            .cmp(&left.started_at_ms)
            .then_with(|| right.id.cmp(&left.id))
    });
    logs
}

/// Delete all but the newest `keep` run logs. Only regular files are ever
/// removed; directories, symlinks and unknown names are left untouched.
fn prune_run_logs(instance_dir: &Path, keep: usize) {
    let Ok(Some(runs)) = verified_runs_dir(instance_dir) else { return; };
    // `scan_run_logs` is newest-first: keep the first `keep` and delete the rest.
    let logs = scan_run_logs(instance_dir, None);
    for log in logs.into_iter().skip(keep) {
        for name in [format!("{}.log", log.id), format!("{}.log.1", log.id)] {
            let path = runs.join(name);
            if is_regular_file(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

struct ProcessLog {
    runs: std::fs::File,
    file: std::fs::File,
    log_id: String,
    size: u64,
}

impl ProcessLog {
    fn log_id(&self) -> &str { &self.log_id }

    fn file_name(&self) -> String { format!("{}.log", self.log_id) }

    /// Remove the not-yet-used file after a failed spawn.
    fn discard(&self) {
        use std::os::fd::AsRawFd;
        if let Ok(name) = std::ffi::CString::new(self.file_name()) {
            // SAFETY: the descriptor and NUL-terminated name are live.
            let _ = unsafe { libc::unlinkat(self.runs.as_raw_fd(), name.as_ptr(), 0) };
        }
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let fd = self.runs.as_raw_fd();
        let current = std::ffi::CString::new(self.file_name())?;
        let rotated = std::ffi::CString::new(format!("{}.log.1", self.log_id))?;
        // unlink/rename operate on directory entries, never dereference their targets.
        // SAFETY: descriptor and both constant C strings remain live for each call.
        if unsafe { libc::unlinkat(fd, rotated.as_ptr(), 0) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::NotFound { return Err(error); }
        }
        if unsafe { libc::renameat(fd, current.as_ptr(), fd, rotated.as_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // Exclusive creation makes a concurrent replacement fail closed, not truncate
        // or append to a substituted symlink/hard link/FIFO.
        self.file = open_relative(&self.runs, std::ffi::OsStr::new(&self.file_name()),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL)?;
        require_single_link_regular(&self.file)?;
        self.size = 0;
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        require_single_link_regular(&self.file)?;
        if self.size + bytes.len() as u64 > PROCESS_LOG_LIMIT { self.rotate()?; }
        self.file.write_all(bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }
}

fn open_process_log(directory: &std::path::Path) -> std::io::Result<ProcessLog> {
    use std::os::fd::AsRawFd;
    let root = open_directory_nofollow(directory)?;
    // SAFETY: the descriptor is live and the name is a constant C string.
    if unsafe { libc::mkdirat(root.as_raw_fd(), c".mcs".as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists { return Err(error); }
    }
    let logs = open_relative(&root, std::ffi::OsStr::new(".mcs"), libc::O_RDONLY | libc::O_DIRECTORY)?;
    // SAFETY: the descriptor is live and the name is a constant C string.
    if unsafe { libc::mkdirat(logs.as_raw_fd(), c"runs".as_ptr(), 0o700) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::AlreadyExists { return Err(error); }
    }
    let runs = open_relative(&logs, std::ffi::OsStr::new("runs"), libc::O_RDONLY | libc::O_DIRECTORY)?;
    // A fresh file per run: the id is the spawn instant in epoch milliseconds,
    // with a `-N` suffix when two runs share the same millisecond.
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut file = None;
    let mut log_id = String::new();
    for attempt in 1..=1000u32 {
        let candidate = if attempt == 1 { base.to_string() } else { format!("{base}-{attempt}") };
        let name = format!("{candidate}.log");
        match open_relative(&runs, std::ffi::OsStr::new(&name),
            libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT | libc::O_EXCL) {
            Ok(opened) => { log_id = candidate; file = Some(opened); break; }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let file = file.ok_or_else(|| std::io::Error::other("Could not allocate a unique run log id"))?;
    require_single_link_regular(&file)?;
    Ok(ProcessLog { runs, file, log_id, size: 0 })
}

fn process_exit_description(status: &std::io::Result<std::process::ExitStatus>, requested: bool) -> String {
    let detail = match status {
        Err(error) => return format!("无法读取服务端进程退出状态：{error}"),
        Ok(status) => {
            if let Some(code) = status.code() { format!("退出码 {code}") }
            else {
                #[cfg(unix)] {
                    use std::os::unix::process::ExitStatusExt;
                    format!("终止信号 {}；仅凭信号不能判定是否内存不足", status.signal().unwrap_or(0))
                }
                #[cfg(not(unix))] { status.to_string() }
            }
        }
    };
    if requested { format!("已按停止请求结束服务端进程（{detail}）。") }
    else if status.as_ref().is_ok_and(|s| s.success()) { format!("服务端进程正常退出（{detail}）。") }
    else { format!("服务端进程异常退出（{detail}）。请查看本次运行日志中的错误及异常堆栈。") }
}

async fn capture_process_log(
    mut stdout: tokio::process::ChildStdout, mut stderr: tokio::process::ChildStderr,
    mut log: ProcessLog,
) -> std::io::Result<ProcessLog> {
    use tokio::io::AsyncReadExt;
    let mut out = [0u8; 8192];
    let mut err = [0u8; 8192];
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        let bytes = tokio::select! {
            result = stdout.read(&mut out), if out_open => {
                let count = result?;
                if count == 0 { out_open = false; continue; }
                &out[..count]
            }
            result = stderr.read(&mut err), if err_open => {
                let count = result?;
                if count == 0 { err_open = false; continue; }
                &err[..count]
            }
        };
        log.append(bytes)?;
    }
    Ok(log)
}


fn reject_managed_bridge_filename(file_name: &str) -> Result<(), InstanceError> {
    let basename = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let name = basename.to_ascii_lowercase();
    if name == crate::bridge::artifact::MANAGED_JAR
        || name.starts_with("mcs-bridge-companion.jar.")
        || name.starts_with("mcs-bridge-neoforge.jar.")
        || name == "mcs-bridge-neoforge.jar"
    {
        return Err(InstanceError::LaunchFailed("Use managed bridge lifecycle APIs for this artifact".into()));
    }
    Ok(())
}

fn ensure_no_symlink_components(path: &std::path::Path) -> Result<(), InstanceError> {
    use std::path::Component;
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir) { return Err(bridge_failure("parent traversal")); }
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Err(bridge_failure("symlink")),
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn ensure_private_runtime_root(root: &std::path::Path) -> Result<(), InstanceError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if !root.is_absolute() { return Err(bridge_failure("runtime root must be absolute")); }
    ensure_no_symlink_components(root)?;
    // Each missing ancestor is created privately, never chmod an existing ancestor.
    let mut current = PathBuf::new();
    for component in root.components() {
        current.push(component);
        if !current.exists() {
            std::fs::DirBuilder::new().mode(0o700).create(&current)?;
        }
        let metadata = std::fs::symlink_metadata(&current)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() { return Err(bridge_failure("runtime parent is not a directory")); }
    }
    let metadata = std::fs::symlink_metadata(root)?;
    let own_uid = std::fs::metadata("/proc/self")?.uid();
    if metadata.uid() != own_uid || metadata.permissions().mode() & 0o077 != 0 {
        return Err(bridge_failure("runtime root must be private and service-owned"));
    }
    Ok(())
}

/// Agree on a single loader version across every known source. Empty values are
/// treated as absent; the first non-empty value wins and any later value that
/// differs fails closed.
fn agree_loader_versions<'a>(
    sources: impl IntoIterator<Item = Option<&'a str>>,
) -> Result<String, InstanceError> {
    let mut agreed: Option<&str> = None;
    for source in sources {
        let Some(value) = source.filter(|value| !value.trim().is_empty()) else { continue; };
        match agreed {
            None => agreed = Some(value),
            Some(previous) if previous != value => return Err(bridge_failure("loader facts disagree")),
            Some(_) => (),
        }
    }
    agreed.map(str::to_owned).ok_or_else(|| bridge_failure("loader version unavailable"))
}

/// Bridge-only alias for the known NeoForge 26.1.2.127 installation that was
/// registered under the release family `26.1`. Never infer a patch version from
/// arbitrary loader versions or metadata alone. The existing args reader checks
/// the exact relative library layout, regular file, symlinks and ambiguity.
/// Stored instance metadata remains unchanged.
pub(crate) fn bridge_mc_version(inst: &InstanceMetadata) -> Result<String, InstanceError> {
    if inst.mc_version == "26.1"
        && inst.loader == Some(crate::modpack::ModLoaderType::NeoForge)
        && loader_version_from_args(inst)?.as_deref() == Some("26.1.2.127")
    {
        agree_loader_versions([Some("26.1.2.127"), inst.loader_version.as_deref()])?;
        return Ok("26.1.2".into());
    }
    Ok(inst.mc_version.clone())
}

fn loader_version_from_args(inst: &InstanceMetadata) -> Result<Option<String>, InstanceError> {
    let mut found: Option<String> = None;
    for arg in &inst.launch_spec.jvm_args {
        let Some(path) = arg.strip_prefix('@') else { continue; };
        let path = std::path::Path::new(path);
        if !path.file_name().is_some_and(|name| name == "unix_args.txt") { continue; }
        if path.is_absolute() { return Err(bridge_failure("absolute loader args")); }
        let version = inst.loader.and_then(|loader| crate::installer::loader::maven_args_version(
            path.to_str()?, loader, &inst.mc_version,
        )).ok_or_else(|| bridge_failure("unrecognized loader args path"))?;
        let actual_path = inst.instance_dir.join(path);
        ensure_no_symlink_components(&actual_path)?;
        if !std::fs::metadata(&actual_path)?.is_file() { return Err(bridge_failure("missing loader args")); }
        if found.as_deref().is_some_and(|previous| previous != version) { return Err(bridge_failure("ambiguous loader version")); }
        found = Some(version.to_owned());
    }
    Ok(found)
}

/// Fabric ships no `@unix_args.txt`, so an instance registered before the loader
/// version was persisted has no in-memory receipt. The downloaded Fabric loader
/// library on disk is an authoritative local fact; return it only when exactly
/// one valid version directory is present, never guessing on ambiguity.
fn fabric_loader_version_from_disk(inst: &InstanceMetadata) -> Option<String> {
    if inst.loader != Some(crate::modpack::ModLoaderType::Fabric) {
        return None;
    }
    let dir = inst.instance_dir.join("libraries/net/fabricmc/fabric-loader");
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut found: Option<String> = None;
    for entry in entries.flatten() {
        let Some(version) = entry.file_name().to_str().map(str::to_owned) else { continue; };
        if version.is_empty()
            || !version.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte))
        {
            continue;
        }
        let jar = entry.path().join(format!("fabric-loader-{version}.jar"));
        let Ok(meta) = std::fs::symlink_metadata(&jar) else { continue; };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        if found.as_deref().is_some_and(|previous| previous != version) {
            return None;
        }
        found = Some(version);
    }
    found
}

async fn probe_bridge_java(java: &std::path::Path) -> Result<u32, InstanceError> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(java).arg("-version")
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn().map_err(bridge_failure)?;
    let stdout = child.stdout.take().ok_or_else(|| bridge_failure("probe stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| bridge_failure("probe stderr"))?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = stdout.take(32769);
        let mut stderr = stderr.take(32769);
        let (status, out_result, err_result) = tokio::join!(
            child.wait(), stdout.read_to_end(&mut out), stderr.read_to_end(&mut err)
        );
        out_result.map_err(bridge_failure)?;
        err_result.map_err(bridge_failure)?;
        if !status.map_err(bridge_failure)?.success() || out.len() > 32768 || err.len() > 32768 {
            return Err(bridge_failure("invalid Java probe"));
        }
        out.extend_from_slice(&err);
        crate::jvm::probe::parse_version_output(&String::from_utf8_lossy(&out), java)
            .map(|runtime| runtime.major_version).map_err(bridge_failure)
    }).await;
    match result {
        Ok(result) => result,
        Err(_) => { let _ = child.kill().await; Err(bridge_failure("Java probe timed out")) }
    }
}

async fn close_bridge(runtime: &BridgeRuntime) {
    let directory = runtime.session().socket_path.parent().map(|path| path.to_owned());
    runtime.close().await;
    if let Some(directory) = directory { let _ = std::fs::remove_dir(directory); }
}

#[cfg(test)]
mod managed_lifecycle_tests {
    use super::*;

    #[test]
    fn process_logs_and_retention_leave_minecraft_logs_untouched() {
        let game = tempfile::tempdir().unwrap();
        let minecraft = game.path().join("logs");
        std::fs::create_dir_all(minecraft.join("runs")).unwrap();
        for name in ["latest.log", "2026-01-01-1.log.gz", "runs/1.log"] {
            std::fs::write(minecraft.join(name), b"Minecraft or unmigrated history").unwrap();
        }
        let mut log = open_process_log(game.path()).unwrap();
        log.append(b"managed output\n").unwrap();
        let path = game.path().join(".mcs/runs").join(log.file_name());
        assert_eq!(std::fs::read(&path).unwrap(), b"managed output\n");
        assert_eq!(scan_run_logs(game.path(), None).len(), 1);
        prune_run_logs(game.path(), 0);
        assert!(!path.exists());
        for name in ["latest.log", "2026-01-01-1.log.gz", "runs/1.log"] {
            assert_eq!(std::fs::read(minecraft.join(name)).unwrap(), b"Minecraft or unmigrated history");
        }
    }
    #[test]
    fn process_log_rejects_symlinked_log_tree_without_mutating_targets() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let game = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();

        // `.mcs` is a symlink: never follow it.
        symlink(outside.path(), game.path().join(".mcs")).unwrap();
        assert!(open_process_log(game.path()).is_err());
        assert!(!outside.path().join("runs").exists());

        // `.mcs/runs` is a symlink: never follow it either.
        std::fs::remove_file(game.path().join(".mcs")).unwrap();
        std::fs::create_dir(game.path().join(".mcs")).unwrap();
        symlink(outside.path(), game.path().join(".mcs/runs")).unwrap();
        assert!(open_process_log(game.path()).is_err());
        assert!(!outside.path().join("runs").exists());

        // A clean tree yields a fresh, single-link regular file.
        std::fs::remove_file(game.path().join(".mcs/runs")).unwrap();
        let log = open_process_log(game.path()).unwrap();
        assert!(valid_run_log_id(log.log_id()));
        let path = game.path().join(".mcs/runs").join(format!("{}.log", log.log_id()));
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(meta.nlink(), 1);
    }

    #[test]
    fn process_log_rotation_stays_on_pinned_dirfd_after_directory_replacement() {
        use std::os::unix::fs::symlink;
        let game = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("run.log");
        std::fs::write(&target, b"untouched").unwrap();
        let mut log = open_process_log(game.path()).unwrap();
        let id = log.log_id().to_string();
        log.append(&vec![b'x'; PROCESS_LOG_LIMIT as usize]).unwrap();
        std::fs::rename(game.path().join(".mcs"), game.path().join("pinned")).unwrap();
        symlink(outside.path(), game.path().join(".mcs")).unwrap();
        log.append(b"rotate safely").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
        assert_eq!(std::fs::read(game.path().join("pinned/runs").join(format!("{id}.log"))).unwrap(), b"rotate safely");
        // Creating a hard link after opening is also detected before subsequent writes.
        std::fs::hard_link(game.path().join("pinned/runs").join(format!("{id}.log")), outside.path().join("linked")).unwrap();
        assert!(log.append(b"must not write").is_err());
        assert_eq!(std::fs::read(outside.path().join("linked")).unwrap(), b"rotate safely");
    }

    #[tokio::test]
    async fn restore_rejects_active_metadata_and_duplicate_identity_or_directory() {
        let (manager, _root) = instance("exit 0").await;
        let original = manager.get_instance("test").await.unwrap();
        for state in [InstanceState::Running, InstanceState::Starting, InstanceState::Stopping] {
            let mut meta = original.clone();
            meta.id = "restored".into(); meta.state = state;
            assert!(manager.restore_instance(meta).await.is_err());
        }
        let mut meta = original.clone(); meta.pid = Some(123);
        assert!(manager.restore_instance(meta).await.is_err());
        let mut meta = original.clone(); meta.name = "replacement".into();
        assert!(manager.restore_instance(meta).await.is_err());
        let mut meta = original.clone(); meta.id = "alias".into();
        meta.instance_dir = meta.instance_dir.join(".");
        assert!(manager.restore_instance(meta).await.is_err());
        assert_eq!(manager.get_instance("test").await.unwrap(), original);
        let restored = ModpackInstanceManager::new();
        let mut meta = original.clone(); meta.state = InstanceState::Crashed;
        restored.restore_instance(meta).await.unwrap();
        assert!(restored.processes.read().await.is_empty());
        assert!(restored.last_exit("test").await.is_none());
    }

    #[tokio::test]
    async fn installed_registration_never_overwrites_existing_id_or_directory() {
        let (manager, _root) = instance("exit 0").await;
        let original = manager.get_instance("test").await.unwrap();
        let mut result = InstallResult {
            instance_id: original.id.clone(), launch_spec: original.launch_spec.clone(), warnings: vec![],
            receipt: crate::installer::types::InstallReceipt {
                instance_id: original.id.clone(), mc_version: "other".into(), loader: None,
                loader_version: Some("overwrite".into()), server_jar_path: "server.jar".into(),
                installed_at: "now".into(), modpack_origin: None,
            },
        };
        assert!(manager.register_installed(&result, Some("overwrite"), original.instance_dir.join("different")).await.is_err());
        result.instance_id = "different".into();
        assert!(manager.register_installed(&result, None, original.instance_dir.clone()).await.is_err());
        assert_eq!(manager.get_instance("test").await.unwrap(), original);
        assert!(manager.installed_loader_versions.read().await.is_empty());
    }

    #[tokio::test]
    async fn exit_details_and_diagnostics_survive_and_restart_clears_exit() {
        let (manager, root) = instance("echo diagnostic; echo failure >&2; exit 23").await;
        let pid = manager.start_instance("test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
        }).await.unwrap();
        let exit = manager.last_exit("test").await.unwrap();
        assert_eq!(exit.pid, pid); assert_eq!(exit.exit_code, Some(23));
        assert!(exit.error.is_some());
        let log = std::fs::read_to_string(
            root.path().join(".mcs/runs").join(format!("{}.log", manager.list_run_logs("test").await.unwrap()[0].id)),
        ).unwrap();
        assert!(log.contains("diagnostic") && log.contains("failure"));
        assert!(log.contains("[MCS/ERROR]") && log.contains("退出码 23"));
        assert!(exit.error.as_deref().unwrap().contains("退出码 23"));
        manager.acknowledge_crash("test").await.unwrap();
        manager.instances.write().await.get_mut("test").unwrap().launch_spec.jvm_args =
            vec!["-c".into(), "read line; exit 0".into()];
        let pid = manager.start_instance("test").await.unwrap();
        assert_eq!(manager.runtime_snapshot("test").await.unwrap(), RuntimeSnapshot { pid: Some(pid), last_exit: None });
        manager.stop_instance("test").await.unwrap();
        assert_eq!(manager.last_exit("test").await.unwrap().exit_code, Some(0));
    }

    #[tokio::test]
    async fn shutdown_sends_console_stop_to_all_owned_children_and_rejects_restart() {
        let (manager, root) = instance("read line; echo \"$line\" > saved; exit 0").await;
        let second = tempfile::tempdir().unwrap();
        let mut meta = manager.get_instance("test").await.unwrap();
        meta.id = "second".into(); meta.instance_dir = second.path().into();
        meta.launch_spec.working_dir = second.path().into();
        manager.restore_instance(meta).await.unwrap();
        manager.start_instance("test").await.unwrap();
        manager.start_instance("second").await.unwrap();
        manager.shutdown_all().await.unwrap();
        for directory in [root.path(), second.path()] {
            assert_eq!(std::fs::read_to_string(directory.join("saved")).unwrap(), "stop\n");
        }
        assert!(manager.processes.read().await.is_empty());
        assert!(manager.start_instance("test").await.is_err());
        manager.shutdown_all().await.unwrap();
    }

    #[tokio::test]
    async fn process_log_rotation_is_bounded() {
        let (manager, root) = instance("head -c 9000000 /dev/zero; exit 0").await;
        manager.start_instance("test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
        }).await.unwrap();
        let logs = manager.list_run_logs("test").await.unwrap();
        assert_eq!(logs.len(), 1);
        let id = logs[0].id.clone();
        let runs = root.path().join(".mcs/runs");
        for name in [format!("{id}.log"), format!("{id}.log.1")] {
            let size = std::fs::metadata(runs.join(name)).unwrap().len();
            assert!(size > 0 && size <= PROCESS_LOG_LIMIT);
        }
        assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn two_runs_produce_distinct_log_files_and_track_the_current_one() {
        let (manager, root) = instance("read line; echo \"$line\"; exit 0").await;
        manager.start_instance("test").await.unwrap();
        let first = manager.current_run_log("test").await.expect("current run during first run");
        assert!(first.current);
        manager.stop_instance("test").await.unwrap();
        // After the child exits there is no current run, but the log remains.
        assert!(manager.current_run_log("test").await.is_none());

        manager.start_instance("test").await.unwrap();
        let second = manager.current_run_log("test").await.expect("current run during second run");
        assert!(second.current);
        manager.stop_instance("test").await.unwrap();

        assert_ne!(first.id, second.id, "each run gets its own log id");
        let logs = manager.list_run_logs("test").await.unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].id, second.id, "newest first");
        assert_eq!(logs[1].id, first.id);
        assert!(!logs[0].current && !logs[1].current, "no current run after stop");
        for log in &logs {
            assert!(valid_run_log_id(&log.id));
            assert!(root.path().join(".mcs/runs").join(format!("{}.log", log.id)).is_file());
        }
    }

    #[tokio::test]
    async fn retention_prunes_to_the_newest_run_logs_and_skips_non_files() {
        let (manager, root) = instance("exit 0").await;
        let runs = root.path().join(".mcs/runs");
        std::fs::create_dir_all(&runs).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"secret").unwrap();
        // 55 synthetic run logs plus two decoys that must never be touched.
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64 - 10_000;
        for n in 0..55u64 {
            std::fs::write(runs.join(format!("{}.log", base + n)), b"x\n").unwrap();
        }
        std::fs::create_dir(runs.join("9999999999999.log")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), runs.join("8888888888888.log")).unwrap();

        manager.start_instance("test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while manager.last_exit("test").await.is_none() { tokio::task::yield_now().await; }
        }).await.unwrap();

        let logs = manager.list_run_logs("test").await.unwrap();
        assert_eq!(logs.len(), RUN_LOG_RETENTION, "retention keeps exactly the newest 50");
        let kept: std::collections::HashSet<u64> = logs.iter().map(|log| log.started_at_ms).collect();
        for n in 0..6u64 { assert!(!kept.contains(&(base + n)), "oldest run log {n} must be pruned"); }
        for n in 6..55u64 { assert!(kept.contains(&(base + n)), "newer run log {n} must be retained"); }
        assert!(runs.join("9999999999999.log").is_dir(), "directories are never pruned");
        assert!(std::fs::symlink_metadata(runs.join("8888888888888.log")).unwrap().file_type().is_symlink(), "symlinks are never pruned");
        assert_eq!(std::fs::read(outside.path().join("secret")).unwrap(), b"secret");
        assert!(matches!(manager.list_run_logs("ghost").await, Err(InstanceError::NotFound(_))));
    }

    #[tokio::test]
    async fn launch_strips_legacy_ipc_secret_without_issuing_token() {
        let (manager, game) = instance("if [ \"${MCS_BRIDGE_SECRET+x}\" = x ]; then printf present > env-state; else printf absent > env-state; fi; exec sleep 60").await;
        manager.instances.write().await.get_mut("test").unwrap().launch_spec.env
            .insert("MCS_BRIDGE_SECRET".into(), "legacy-test-value".into());
        manager.start_instance("test").await.unwrap();
        let state_file = game.path().join("env-state");
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !std::fs::read_to_string(&state_file).is_ok_and(|value| !value.is_empty()) {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert_eq!(std::fs::read_to_string(state_file).unwrap(), "absent");
        manager.stop_instance("test").await.unwrap();
    }


    #[test]
    fn signal_and_requested_stop_messages_do_not_invent_an_oom_cause() {
        use std::os::unix::process::ExitStatusExt;
        let status = Ok(std::process::ExitStatus::from_raw(9));
        let crash = process_exit_description(&status, false);
        assert!(crash.contains("终止信号 9"));
        assert!(crash.contains("不能判定是否内存不足"));
        let stopped = process_exit_description(&status, true);
        assert!(stopped.contains("按停止请求"));
        assert!(!stopped.contains("异常退出"));
    }

    async fn installed_timeout_bridge() -> (ModpackInstanceManager, tempfile::TempDir, tempfile::TempDir) {
        use std::io::Write;
        use sha2::{Digest, Sha256};
        let (mut manager, game) = bridge_candidate(17).await;
        let service = tempfile::tempdir().unwrap();
        manager.bridge_runtime_root = service.path().join("runtime");
        manager.bridge_config.request_timeout = std::time::Duration::from_millis(100);
        let java = game.path().join("java");
        std::fs::write(&java, "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = '-version' ]; then echo 'openjdk version \"17.0.1\"' >&2; exit 0; fi; done\ntrap 'exit 0' TERM\nwhile :; do :; done\n").unwrap();
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        archive.start_file("META-INF/mods.toml", zip::write::SimpleFileOptions::default()).unwrap();
        archive.write_all(b"[[mods]]\nmodId = 'mcs_bridge'\nversion = '0.1.0'\n").unwrap();
        let bytes = archive.finish().unwrap().into_inner();
        let jar = service.path().join("bridge.jar");
        std::fs::write(&jar, &bytes).unwrap();
        let manifest = crate::bridge::artifact::BridgeArtifactManifest {
            schema: 1, artifact_id: "test".into(), bridge_version: "0.1.0".into(), protocol: 1,
            loader: "neoforge".into(), mc_versions: vec!["1.20.4".into()], loader_versions: vec!["20.4.237".into()],
            java_major: 17, sha256: format!("{:x}", Sha256::digest(&bytes)), size: bytes.len() as u64, file: "bridge.jar".into(),
        };
        let manifest_path = service.path().join("manifest.json");
        std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let artifacts = Arc::new(BridgeArtifactManager::new(crate::bridge::artifact::BridgeArtifactConfig::new(service.path().join("cas"))).unwrap());
        artifacts.import(&manifest_path, &jar).unwrap();
        manager.install_bridge("test", artifacts, "test", target()).await.unwrap();
        (manager, game, service)
    }

    #[tokio::test]
    async fn bridge_without_readiness_never_terminates_live_child() {
        for complete_handshake in [false, true] {
            let (manager, _game, _service) = installed_timeout_bridge().await;
            manager.start_instance("test").await.unwrap();
            let runtime = manager.bridge_runtimes.read().await.get("test").unwrap().clone();
            let socket = runtime.session().socket_path.clone();
            assert!(runtime.session().env_vars().iter().all(|(key, _)| key != "MCS_BRIDGE_SECRET"));
            let mut held_connection = None;
            if complete_handshake {
                use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
                let credentials = runtime.session();
                let hello = serde_json::json!({"type":"hello", "protocol":1,
                    "run_id":credentials.run_id,
                    "mc_version":"1.20.4", "loader":"neoforge", "loader_version":"20.4.237",
                    "bridge_version":"0.1.0", "capabilities":["telemetry","command","complete"]});
                let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
                let mut stream = tokio::io::BufReader::new(stream);
                stream.get_mut().write_all(format!("{hello}\n").as_bytes()).await.unwrap();
                let mut ack = String::new();
                stream.read_line(&mut ack).await.unwrap();
                assert!(ack.contains("hello_ack"));
                held_connection = Some(stream);
            }
            // No startup deadline: neither absent handshake nor an established
            // connection without telemetry may kill a live game process.
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(3600)).await;
            tokio::task::yield_now().await;
            tokio::time::resume();
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            let inst = manager.get_instance("test").await.unwrap();
            assert_eq!(inst.state, InstanceState::Running);
            assert!(inst.pid.is_some());
            assert!(manager.last_exit("test").await.is_none());
            manager.stop_instance("test").await.unwrap();
            drop(held_connection);
            assert_eq!(manager.get_instance("test").await.unwrap().pid, None);
            assert!(manager.processes.read().await.is_empty());
            assert!(manager.bridge_runtimes.read().await.is_empty());
            assert!(manager.stdin_handles.read().await.is_empty());
            assert!(!socket.exists());
            assert!(!socket.parent().unwrap().exists());
        }
    }

    #[tokio::test]
    async fn generic_mod_mutations_reject_managed_bridge_filename() {
        let (manager, _root) = instance("exit 0").await;
        for name in [
            "mcs-bridge-companion.jar",
            "mcs-bridge-companion.jar.disabled",
            "mcs-bridge-neoforge.jar",
            "mcs-bridge-neoforge.jar.disabled"
        ] {
            assert!(manager.toggle_instance_mod("test", name, false).await.unwrap_err().to_string().contains("managed bridge"));
            assert!(manager.delete_instance_mod("test", name).await.unwrap_err().to_string().contains("managed bridge"));
            assert!(manager.install_instance_mod("test", name, b"invalid", true).await.unwrap_err().to_string().contains("managed bridge"));
        }
    }

    include!("bridge_target_tests.rs");

    fn target() -> BridgeCompatibility {
        BridgeCompatibility { mc_version: "1.20.4".into(), loader: crate::modpack::ModLoaderType::NeoForge,
            loader_version: "20.4.237".into(), java_major: 17, protocol: 1 }
    }

    async fn bridge_candidate(java_major: u32) -> (ModpackInstanceManager, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt;
        let (manager, root) = instance("exit 0").await;
        let java = root.path().join("java");
        std::fs::write(&java, format!("#!/bin/sh\necho 'openjdk version \"{java_major}.0.1\"' >&2\n")).unwrap();
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o700)).unwrap();
        let args = root.path().join("libraries/net/neoforged/neoforge/20.4.237/unix_args.txt");
        std::fs::create_dir_all(args.parent().unwrap()).unwrap();
        std::fs::write(&args, "").unwrap();
        {
            let mut lock = manager.instances.write().await;
            let inst = lock.get_mut("test").unwrap();
            inst.loader = Some(crate::modpack::ModLoaderType::NeoForge);
            inst.launch_spec.java_path = java;
            inst.launch_spec.jvm_args = vec!["@libraries/net/neoforged/neoforge/20.4.237/unix_args.txt".into()];
        }
        (manager, root)
    }

    #[tokio::test]
    async fn bridge_target_checks_probed_java_and_installed_loader() {
        let (manager, _root) = bridge_candidate(17).await;
        let inst = manager.get_instance("test").await.unwrap();
        manager.validate_bridge_target(&inst, &target()).await.unwrap();
        let mut false_target = target();
        false_target.loader_version = "20.4.238".into();
        assert!(manager.validate_bridge_target(&inst, &false_target).await.is_err());
        false_target = target();
        false_target.java_major = 21;
        assert!(manager.validate_bridge_target(&inst, &false_target).await.is_err());
        manager.installed_loader_versions.write().await.insert("test".into(), "20.4.999".into());
        assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
        let (manager, _root) = bridge_candidate(21).await;
        let inst = manager.get_instance("test").await.unwrap();
        assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
    }

    #[tokio::test]
    async fn bridge_target_rejects_symlink_loader_args_and_unknown_version() {
        let (manager, root) = bridge_candidate(17).await;
        let mut inst = manager.get_instance("test").await.unwrap();
        let args = root.path().join("libraries/net/neoforged/neoforge/20.4.237/unix_args.txt");
        std::fs::remove_file(&args).unwrap();
        std::os::unix::fs::symlink("/dev/null", &args).unwrap();
        assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
        inst.launch_spec.jvm_args.clear();
        assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
    }

    #[tokio::test]
    async fn resolve_bridge_target_prefers_receipt_then_metadata_and_rejects_disagreement() {
        let (manager, _root) = bridge_candidate(17).await;
        // Launch args are the last-resort source.
        let resolved = manager.resolve_bridge_target("test").await.unwrap();
        assert_eq!(resolved.loader_version, "20.4.237");
        assert_eq!(resolved.mc_version, "1.20.4");
        assert_eq!(resolved.loader, crate::modpack::ModLoaderType::NeoForge);
        assert_eq!(resolved.java_major, 17);
        assert_eq!(resolved.protocol, 1);

        // Receipt (installed_loader_versions) is preferred when present.
        manager.instances.write().await.get_mut("test").unwrap().launch_spec.jvm_args.clear();
        manager.installed_loader_versions.write().await.insert("test".into(), "20.4.237".into());
        assert_eq!(manager.resolve_bridge_target("test").await.unwrap().loader_version, "20.4.237");

        // Falls back to the persisted metadata when the receipt is absent.
        manager.installed_loader_versions.write().await.remove("test");
        manager.instances.write().await.get_mut("test").unwrap().loader_version = Some("20.4.237".into());
        assert_eq!(manager.resolve_bridge_target("test").await.unwrap().loader_version, "20.4.237");

        // Any disagreement between the sources fails closed.
        manager.installed_loader_versions.write().await.insert("test".into(), "20.4.999".into());
        assert!(manager.resolve_bridge_target("test").await.is_err());

        // A missing instance is NotFound.
        assert!(matches!(manager.resolve_bridge_target("ghost").await, Err(InstanceError::NotFound(_))));
    }

    #[tokio::test]
    async fn validate_bridge_target_rejects_drifted_metadata_version() {
        let (manager, _root) = bridge_candidate(17).await;
        let mut inst = manager.get_instance("test").await.unwrap();
        // The persisted metadata alone can reject a drifted record.
        inst.loader_version = Some("20.4.238".into());
        assert!(manager.validate_bridge_target(&inst, &target()).await.is_err());
        // Agreeing metadata is accepted.
        inst.loader_version = Some("20.4.237".into());
        manager.validate_bridge_target(&inst, &target()).await.unwrap();
    }

    #[test]
    fn runtime_root_is_private_configurable_and_rejects_symlink_parents() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runtime");
        let mut config = BridgeConfig::default();
        config.runtime_root = root.clone();
        let manager = ModpackInstanceManager::new_with_bridge_config(config);
        assert_eq!(manager.bridge_runtime_root, root);
        ensure_private_runtime_root(&root).unwrap();
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        let linked = temp.path().join("linked");
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        assert!(ensure_private_runtime_root(&linked.join("child")).is_err());
        assert!(!root.join("child").exists());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_private_runtime_root(&root).is_err());
        assert!(ensure_private_runtime_root(std::path::Path::new("relative/runtime")).is_err());
    }

    async fn instance(script: &str) -> (ModpackInstanceManager, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let manager = ModpackInstanceManager::new_with_bridge_runtime_root(
            BridgeConfig::default(), root.path().join("private-runtime"),
        );
        manager.instances.write().await.insert("test".into(), InstanceMetadata {
            id: "test".into(), name: "test".into(), mc_version: "1.20.4".into(), loader: None,
            loader_version: None,
            instance_dir: root.path().to_owned(),
            launch_spec: crate::installer::types::LaunchSpec {
                java_path: "/bin/sh".into(), working_dir: root.path().to_owned(),
                jvm_args: vec!["-c".into(), script.into()], env: HashMap::new(),
            },
            jvm_options: None, state: InstanceState::Stopped, pid: None,
            modpack_info: None, created_at: String::new(), updated_at: String::new(),
        });
        (manager, root)
    }

    #[tokio::test]
    async fn lifecycle_actions_world_backup_restore_reset_refuse_each_other_before_io() {
        let (manager, _root) = instance("true").await;
        // Suspend each real world entrypoint between lease acquisition and I/O.
        let _barrier = manager.instances.write().await;
        for mut work in [
            Box::pin(async { let _ = manager.create_instance_backup("test", None).await; }) as std::pin::Pin<Box<dyn std::future::Future<Output=()>>>,
            Box::pin(async { let _ = manager.restore_instance_backup("test", "old").await; }),
            Box::pin(async { let _ = manager.reset_instance_dimension("test", "DIM1").await; }),
        ] {
            assert!(futures_util::poll!(&mut work).is_pending());
            assert!(matches!(manager.start_instance("test").await, Err(InstanceError::LifecycleBusy)));
            assert!(matches!(manager.stop_instance("test").await, Err(InstanceError::LifecycleBusy)));
            assert!(matches!(manager.create_instance_backup("test", None).await, Err(InstanceError::LifecycleBusy)));
            assert!(matches!(manager.restore_instance_backup("test", "old").await, Err(InstanceError::LifecycleBusy)));
            assert!(matches!(manager.reset_instance_dimension("test", "DIM1").await, Err(InstanceError::LifecycleBusy)));
        }
    }

    #[tokio::test]
    async fn properties_gate_blocks_direct_and_vanilla_spawns_before_creating_a_run() {
        let (manager, root) = instance("printf spawned > spawned; exec sleep 60").await;
        for content in ["level-name=DO_NOT_LEAK", "level\\u002dname=DO_NOT_LEAK", "level-name=world ", "server-port=DO_NOT_LEAK", "online-mode=trueevil", "view-distance=0", "difficulty=DO_NOT_LEAK"] {
            std::fs::write(root.path().join("server.properties"), content).unwrap();
            for vanilla in [false, true] {
                let result = if vanilla { manager.start_vanilla("test").await } else { manager.start_instance("test").await };
                let error = result.unwrap_err().to_string();
                assert!(!error.contains("DO_NOT_LEAK"));
                assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
                assert!(manager.processes.read().await.is_empty());
                assert!(manager.current_run_logs.read().await.is_empty());
                assert!(!root.path().join("spawned").exists());
            }
        }
        let report = manager.run_preflight("test").await.unwrap();
        assert!(report.checks.iter().any(|check| check.name == "properties_validation" && check.status == crate::instance::PreflightStatus::Failed));
        // Missing configuration defaults to world; these are isolated shell fixtures, not game launches.
        std::fs::remove_file(root.path().join("server.properties")).unwrap();
        manager.start_vanilla("test").await.unwrap();
        manager.stop_instance("test").await.unwrap();
        std::fs::write(root.path().join("server.properties"), "level-name=world\nmod.custom=anything\n").unwrap();
        manager.start_instance("test").await.unwrap();
        manager.stop_instance("test").await.unwrap();
    }

    #[tokio::test]
    async fn properties_gate_rejects_links_special_files_and_oversize_without_spawning() {
        let (manager, root) = instance("exec sleep 60").await;
        let props = root.path().join("server.properties");
        let target = root.path().join("target");
        std::fs::write(&target, "level-name=world").unwrap();
        std::os::unix::fs::symlink(&target, &props).unwrap();
        assert!(manager.start_instance("test").await.is_err());
        std::fs::remove_file(&props).unwrap();
        std::fs::hard_link(&target, &props).unwrap();
        assert!(manager.start_instance("test").await.is_err());
        std::fs::remove_file(&props).unwrap();
        std::fs::create_dir(&props).unwrap();
        assert!(manager.start_instance("test").await.is_err());
        std::fs::remove_dir(&props).unwrap();
        std::fs::File::create(&props).unwrap().set_len(crate::properties_validation::MAX_BYTES as u64 + 1).unwrap();
        assert!(manager.start_instance("test").await.is_err());
        assert!(manager.processes.read().await.is_empty());
    }

    #[tokio::test]
    async fn stop_reaps_and_removes_handles_before_returning() {
        let (manager, _root) = instance("exec sleep 60").await;
        manager.start_instance("test").await.unwrap();
        assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Running);
        manager.stop_instance("test").await.unwrap();
        let inst = manager.get_instance("test").await.unwrap();
        assert_eq!(inst.state, InstanceState::Stopped);
        assert_eq!(inst.pid, None);
        assert!(manager.processes.read().await.is_empty());
        assert!(manager.stdin_handles.read().await.is_empty());
        manager.start_instance("test").await.unwrap();
        manager.stop_instance("test").await.unwrap();
    }

    #[tokio::test]
    async fn natural_crash_is_reaped_and_start_requires_stopped() {
        let (manager, _root) = instance("exit 3").await;
        manager.start_instance("test").await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if manager.get_instance("test").await.unwrap().state == InstanceState::Crashed { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert!(matches!(manager.start_instance("test").await, Err(InstanceError::NotStopped(_, InstanceState::Crashed))));
        assert!(manager.stdin_handles.read().await.is_empty());
        let acknowledged = manager.acknowledge_crash("test").await.unwrap();
        assert_eq!(acknowledged.state, InstanceState::Stopped);
        // Operators can now disable a bad ordinary mod before restarting.
        let mods = acknowledged.instance_dir.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(mods.join("bad-mod.jar"), b"fixture").unwrap();
        manager.toggle_instance_mod("test", "bad-mod.jar", false).await.unwrap();
        assert!(!mods.join("bad-mod.jar").exists());
        manager.start_instance("test").await.unwrap();
        // The unchanged fixture crashes again; wait for ownership cleanup, not a fake stop.
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while manager.get_instance("test").await.unwrap().state != InstanceState::Crashed {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    }

    #[tokio::test]
    async fn crash_acknowledgement_rejects_live_or_unreaped_instances() {
        let (manager, _root) = instance("exec sleep 60").await;
        assert!(manager.acknowledge_crash("test").await.is_err());
        manager.start_instance("test").await.unwrap();
        assert!(manager.acknowledge_crash("test").await.is_err());
        manager.stop_instance("test").await.unwrap();
        manager.set_instance_state_for_test("test", InstanceState::Crashed, Some(123)).await;
        assert!(manager.acknowledge_crash("test").await.is_err());
        manager.set_instance_state_for_test("test", InstanceState::Crashed, None).await;
        let (stop, _receiver) = mpsc::channel(1);
        let (_done_tx, done) = watch::channel(false);
        manager.processes.write().await.insert("test".into(), ProcessRun { stop, done });
        assert!(manager.acknowledge_crash("test").await.is_err());
        assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Crashed);
        manager.processes.write().await.remove("test");
        manager.acknowledge_crash("test").await.unwrap();
        assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
    }

    #[tokio::test]
    async fn remove_instance_rejects_live_children_and_clears_reaped_state() {
        let (manager, _root) = instance("exec sleep 60").await;
        assert!(matches!(
            manager.remove_instance("ghost").await,
            Err(InstanceError::NotFound(_))
        ));
        // A live child (and its bridge ownership) blocks removal.
        manager.start_instance("test").await.unwrap();
        assert!(manager.remove_instance("test").await.is_err());
        manager.stop_instance("test").await.unwrap();
        // A crashed, fully reaped instance is removable without recovery.
        manager
            .set_instance_state_for_test("test", InstanceState::Crashed, None)
            .await;
        manager
            .current_run_logs
            .write()
            .await
            .insert("test".into(), "retained".into());
        manager.remove_instance("test").await.unwrap();
        assert!(manager.get_instance("test").await.is_none());
        assert!(manager.current_run_logs.read().await.get("test").is_none());
        assert!(manager.snapshots.read().await.get("test").is_none());
        // Removal is not idempotent-by-fabrication: a second call is NotFound.
        assert!(matches!(
            manager.remove_instance("test").await,
            Err(InstanceError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn all_transitional_states_reject_start_without_spawn() {
        let (manager, _root) = instance("exec sleep 60").await;
        for state in [InstanceState::Starting, InstanceState::Stopping, InstanceState::Running, InstanceState::Crashed] {
            manager.set_instance_state_for_test("test", state, None).await;
            assert!(matches!(manager.start_instance("test").await, Err(InstanceError::NotStopped(_, _))));
        }
        assert!(manager.processes.read().await.is_empty());
    }

    #[tokio::test]
    async fn spawn_failure_leaves_stopped_without_handles() {
        let (manager, root) = instance("exec sleep 60").await;
        let invalid = root.path().join("invalid-java");
        std::fs::write(&invalid, "not executable").unwrap();
        manager.instances.write().await.get_mut("test").unwrap().launch_spec.java_path = invalid;
        assert!(manager.start_instance("test").await.is_err());
        assert_eq!(manager.get_instance("test").await.unwrap().state, InstanceState::Stopped);
        assert!(manager.processes.read().await.is_empty());
        assert!(manager.stdin_handles.read().await.is_empty());
    }

    #[tokio::test]
    async fn console_command_to_a_missing_stdin_reports_not_running() {
        let (manager, _root) = instance("exec sleep 60").await;
        // A Running instance with no bound stdin cannot accept a command.
        manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
        let error = manager.send_command("test", "list").await.unwrap_err();
        assert!(
            matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
            "got {error:?}"
        );
    }

    fn stdin_pipe_has_no_readers(stdin: &tokio::process::ChildStdin) -> bool {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd { fd: stdin.as_raw_fd(), events: 0, revents: 0 };
        // Only inspect this fixture-owned pipe. POLLERR on a pipe's write end
        // means all read ends are closed; child.wait() alone cannot prove that
        // while another concurrent fork temporarily retains an inherited reader.
        let result = unsafe { libc::poll(&mut fd, 1, 0) };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(error.kind(), std::io::ErrorKind::Interrupted, "poll fixture stdin: {error}");
            return false;
        }
        assert_eq!(fd.revents & libc::POLLNVAL, 0, "fixture stdin descriptor became invalid");
        fd.revents & libc::POLLERR != 0
    }

    async fn wait_for_closed_stdin(stdin: &tokio::process::ChildStdin) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !stdin_pipe_has_no_readers(stdin) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        }).await.expect("fixture child exited but its stdin pipe still has a reader");
    }

    async fn exited_child_stdin() -> tokio::process::ChildStdin {
        let mut child = tokio::process::Command::new("/bin/sh")
            .arg("-c").arg("exit 0").kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await.expect("fixture child did not exit").expect("reap fixture child");
        assert!(status.success(), "fixture child exited unexpectedly: {status}");
        wait_for_closed_stdin(&stdin).await;
        stdin
    }

    #[tokio::test]
    async fn closed_stdin_fixture_waits_for_the_last_reader_not_just_child_exit() {
        let (manager, _root) = instance("exec sleep 60").await;
        let (reader, writer) = std::io::pipe().unwrap();
        let writer: std::os::fd::OwnedFd = writer.into();
        let stdin = tokio::process::ChildStdin::from_std(std::process::ChildStdin::from(writer)).unwrap();
        // Deliberately retain a duplicate reader to model concurrent inheritance.
        // Even a successfully reaped child is insufficient until this closes.
        let mut child = tokio::process::Command::new("/bin/sh")
            .arg("-c").arg("exit 0").kill_on_drop(true)
            .stdin(reader.try_clone().unwrap())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .spawn().unwrap();
        let status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
        assert!(status.success());
        assert!(!stdin_pipe_has_no_readers(&stdin));
        {
            let ready = wait_for_closed_stdin(&stdin);
            tokio::pin!(ready);
            tokio::select! {
                biased;
                _ = &mut ready => panic!("exit alone must not satisfy the closed-pipe fixture"),
                _ = std::future::ready(()) => (),
            }
            drop(reader);
            ready.await;
        }
        manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
        manager.stdin_handles.write().await.insert("test".into(), stdin);
        let error = manager.send_command("test", "list").await.unwrap_err();
        assert!(matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)), "got {error:?}");
    }

    #[tokio::test]
    async fn console_command_write_to_a_dead_child_reports_not_running() {
        let (manager, _root) = instance("exec sleep 60").await;
        let stdin = exited_child_stdin().await;
        // Present the dead child's stdin as if the instance were still Running.
        manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
        manager.stdin_handles.write().await.insert("test".into(), stdin);

        let error = manager.send_command("test", "list").await.unwrap_err();
        assert!(
            matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
            "a closed stdin must be reported as not-running, got {error:?}"
        );
    }

    /// A failed stdin write is a not-running conflict even when a bridge runtime
    /// is present: a present stdin handle means this is not a bridge-only
    /// deployment, so the bridge must never be consulted as a fallback.
    #[tokio::test]
    async fn console_command_failed_stdin_write_never_falls_back_to_the_bridge() {
        let (manager, root) = instance("exec sleep 60").await;
        let stdin = exited_child_stdin().await;
        manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
        manager.stdin_handles.write().await.insert("test".into(), stdin);
        let (runtime, _companion) = connected_bridge(&root.path().join("runtime")).await;
        manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

        let error = manager.send_command("test", "list").await.unwrap_err();
        assert!(
            matches!(error, InstanceError::LaunchFailed(ref message) if message.starts_with(CONSOLE_UNAVAILABLE)),
            "a closed stdin must be reported as not-running, never a bridge failure, got {error:?}"
        );
        runtime.close().await;
        manager.bridge_runtimes.write().await.remove("test");
    }

    /// With a stdin handle present, the command is written to stdin and the
    /// bridge is never called, even when a bridge runtime is bound.
    #[tokio::test]
    async fn console_command_prefers_stdin_and_never_calls_the_bridge() {
        let (manager, root) = instance("read line; printf '%s' \"$line\" > saved; exec sleep 60").await;
        manager.start_instance("test").await.unwrap();
        // Bind a bridge runtime with no companion connected. A bridge call would
        // fail (`Disconnected` -> "Managed bridge operation failed"), so a
        // successful send plus a delivered stdin line proves stdin was used.
        let runtime = bridge_runtime(&root.path().join("runtime")).await;
        manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

        manager.send_command("test", "list").await.unwrap();

        let saved = root.path().join("saved");
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !std::fs::read_to_string(&saved).is_ok_and(|value| !value.is_empty()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "list");

        runtime.close().await;
        manager.bridge_runtimes.write().await.remove("test");
        manager.stop_instance("test").await.unwrap();
    }

    /// With no stdin handle but a bridge runtime, the bridge path is used and the
    /// command reaches the connected companion.
    #[tokio::test]
    async fn console_command_uses_the_bridge_when_no_stdin_is_available() {
        let (manager, root) = instance("exec sleep 60").await;
        // Running but with no stdin handle bound (bridge-only deployment).
        manager.set_instance_state_for_test("test", InstanceState::Running, None).await;
        let (runtime, companion) = connected_bridge(&root.path().join("runtime")).await;
        manager.bridge_runtimes.write().await.insert("test".into(), runtime.clone());

        manager.send_command("test", "list").await.unwrap();

        assert_eq!(companion.await.unwrap(), "list");
        runtime.close().await;
        manager.bridge_runtimes.write().await.remove("test");
    }

    /// Bind a bridge runtime and drive the companion side of the IPC handshake
    /// far enough to deliver `command` requests. Returns the runtime and a task
    /// resolving to the command text the bridge was asked to run.
    async fn connected_bridge(root: &std::path::Path) -> (Arc<BridgeRuntime>, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        std::fs::create_dir_all(root).unwrap();
        let runtime = bridge_runtime(root).await;
        let socket = runtime.session().socket_path.clone();
        let companion = tokio::spawn(async move {
            let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            let hello = serde_json::json!({"type":"hello","protocol":1,"run_id":"run-1",
                "mc_version":"1.20.4","loader":"fabric","loader_version":"0.16.0",
                "bridge_version":"0.1.0","capabilities":["command","complete","telemetry"]});
            stream.get_mut().write_all(format!("{hello}\n").as_bytes()).await.unwrap();
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.contains("hello_ack"), "got {line:?}");
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            let request: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            let id = request["id"].clone();
            let command = request["command"].as_str().unwrap().to_owned();
            let reply = serde_json::json!({"id": id, "type":"command_result", "success": true, "output": ["mock"]});
            stream.get_mut().write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            stream.get_mut().flush().await.unwrap();
            command
        });
        // The runtime is only Ready once the companion handshake has completed.
        runtime.wait_ready().await.unwrap();
        (runtime, companion)
    }

    /// Bind a bridge runtime with no companion; a command would fail, so this is
    /// only used to prove the bridge path was *not* taken.
    async fn bridge_runtime(root: &std::path::Path) -> Arc<BridgeRuntime> {
        std::fs::create_dir_all(root).unwrap();
        let mut config = BridgeConfig::default();
        config.identity.run_id = "run-1".into();
        config.identity.loader = "fabric".into();
        config.identity.loader_version = "0.16.0".into();
        config.identity.mc_version = "1.20.4".into();
        config.identity.bridge_version = "0.1.0".into();
        config.runtime_root = root.to_owned();
        BridgeRuntime::bind(root.join("ipc.sock"), config).await.unwrap()
    }
}
