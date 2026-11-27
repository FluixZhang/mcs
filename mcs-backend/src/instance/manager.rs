mod bridge;
mod console;
mod lifecycle;
mod mods_worlds;
mod process_log;
mod registration;

#[cfg(test)]
#[path = "manager/tests.rs"]
mod managed_lifecycle_tests;

pub(crate) use self::bridge::bridge_mc_version;
pub(crate) use self::process_log::{
    open_directory_nofollow, open_relative, require_single_link_regular,
};
pub use self::process_log::{scan_run_logs, valid_run_log_id, RunLogInfo, RUN_LOG_RETENTION};

use self::registration::ensure_registration_available;
use crate::bridge::artifact::{BridgeArtifactManager, BridgeCompatibility};
use crate::bridge::{BridgeConfig, BridgeRuntime};
use crate::instance::types::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, watch, RwLock};

#[cfg(test)]
use self::bridge::{close_bridge, ensure_private_runtime_root, loader_version_from_args};
#[cfg(test)]
use self::process_log::{
    open_process_log, process_exit_description, prune_run_logs, PROCESS_LOG_LIMIT,
};
#[cfg(test)]
use crate::bridge::artifact::BridgeWritePolicy;
#[cfg(test)]
use crate::installer::types::InstallResult;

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

enum ProcessStop {
    Requested,
}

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
    pub(crate) fn inhibit_starts(&self) {
        *self.shutting_down.lock().unwrap() = true;
    }

    fn action_lock(&self, id: &str) -> Arc<RwLock<()>> {
        let mut leases = self.leases.lock().unwrap();
        if let Some(lock) = leases.get(id).and_then(|weak| weak.upgrade()) {
            return lock;
        }
        leases.retain(|_, weak| weak.strong_count() != 0);
        let lock = Arc::new(RwLock::new(()));
        leases.insert(id.into(), Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn lifecycle_lease(
        &self,
        id: &str,
    ) -> Result<tokio::sync::OwnedRwLockWriteGuard<()>, InstanceError> {
        self.action_lock(id)
            .try_write_owned()
            .map_err(|_| InstanceError::LifecycleBusy)
    }

    pub(crate) fn mutation_lease(
        &self,
        id: &str,
    ) -> Result<tokio::sync::OwnedRwLockReadGuard<()>, InstanceError> {
        self.action_lock(id)
            .try_read_owned()
            .map_err(|_| InstanceError::LifecycleBusy)
    }

    pub fn new() -> Self {
        Self::new_with_bridge_config(BridgeConfig::default())
    }

    /// Timeouts and queue limits are supplied by the service, never by a child.
    pub fn new_with_bridge_config(bridge_config: BridgeConfig) -> Self {
        let runtime_root = bridge_config.runtime_root.clone();
        Self::new_with_bridge_runtime_root(bridge_config, runtime_root)
    }

    /// Root is service-owned configuration, not an instance/client-supplied path.
    pub fn new_with_bridge_runtime_root(
        bridge_config: BridgeConfig,
        bridge_runtime_root: PathBuf,
    ) -> Self {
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
        self.runtime_snapshot(id)
            .await
            .ok()
            .and_then(|snapshot| snapshot.last_exit)
    }

    /// Update only durable presentation fields, never replace a live runtime snapshot.
    pub(crate) async fn set_display_name(
        &self,
        id: &str,
        name: String,
        updated_at: String,
    ) -> Result<(), InstanceError> {
        let mut instances = self.instances.write().await;
        let meta = instances
            .get_mut(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        meta.name = name;
        meta.updated_at = updated_at;
        Ok(())
    }

    /// Restore metadata only. No process ownership or PID-based signalling is restored.
    pub async fn restore_instance(&self, meta: InstanceMetadata) -> Result<(), InstanceError> {
        if !matches!(meta.state, InstanceState::Stopped | InstanceState::Crashed)
            || meta.pid.is_some()
        {
            return Err(InstanceError::LaunchFailed(
                "Restore requires Stopped/Crashed with no PID".into(),
            ));
        }
        let mut instances = self.instances.write().await;
        ensure_registration_available(&instances, &meta)?;
        instances.insert(meta.id.clone(), meta);
        Ok(())
    }

    /// An atomic state-guarded view suitable for persisting a RunRecord.
    pub async fn runtime_snapshot(&self, id: &str) -> Result<RuntimeSnapshot, InstanceError> {
        let instances = self.instances.read().await;
        if !instances.contains_key(id) {
            return Err(InstanceError::NotFound(id.into()));
        }
        Ok(self
            .snapshots
            .read()
            .await
            .get(id)
            .cloned()
            .unwrap_or_default())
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

    /// 仅供测试/内部使用：手动强制设置实例状态与 PID
    pub async fn set_instance_state_for_test(
        &self,
        id: &str,
        state: InstanceState,
        pid: Option<u32>,
    ) {
        let mut lock = self.instances.write().await;
        if let Some(inst) = lock.get_mut(id) {
            inst.state = state;
            inst.pid = pid;
        }
    }
}
