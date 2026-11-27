use super::{
    BridgeInstallationStatus, ManagedBridge, ModpackInstanceManager,
};
use crate::bridge::artifact::{
    BridgeArtifactManager, BridgeCompatibility, BridgeInstallReceipt, BridgeWritePolicy,
    SelectionCheck,
};
use crate::bridge::{BridgeRuntime, CommandResult, CompletionResult, TelemetrySnapshot};
use crate::instance::types::*;
use std::path::PathBuf;
use std::sync::Arc;

pub(super) fn bridge_failure(_error: impl std::fmt::Display) -> InstanceError {
    // Do not expose protocol payloads, filesystem details or command contents.
    InstanceError::LaunchFailed("Managed bridge operation failed".into())
}

fn bridge_install_failure(error: crate::bridge::artifact::BridgeArtifactError) -> InstanceError {
    match error {
        crate::bridge::artifact::BridgeArtifactError::Incompatible => {
            InstanceError::BridgeIncompatible
        }
        other => bridge_failure(other),
    }
}

impl ModpackInstanceManager {
    /// Service-authorized artifact import/selection is external; this guard serializes
    /// installation with launch and keeps the verified exact compatibility facts.
    pub async fn install_bridge(
        &self,
        id: &str,
        artifacts: Arc<BridgeArtifactManager>,
        artifact_id: &str,
        target: BridgeCompatibility,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || inst.pid.is_some()
        {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        self.validate_bridge_target(&stopped_inst, &target).await?;
        let receipt = artifacts
            .install(&stopped_inst, artifact_id, &target)
            .map_err(bridge_install_failure)?;
        self.bridge_installations.write().await.insert(
            id.into(),
            ManagedBridge {
                artifacts,
                artifact_id: artifact_id.into(),
                bridge_version: receipt.bridge_version.clone(),
                target,
                enabled: true,
                manual: false,
            },
        );
        Ok(receipt)
    }

    /// Manually install (or restore) a specific `artifact_id` chosen by the user,
    /// even when the instance has no persisted `loader_version` or its version range
    /// did not auto-match.
    pub async fn install_bridge_selected(
        &self,
        id: &str,
        artifacts: Arc<BridgeArtifactManager>,
        artifact_id: &str,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        self.bind_bridge_selected(id, artifacts, artifact_id, BridgeWritePolicy::Allow)
            .await
    }

    pub(crate) async fn bind_bridge_selected(
        &self,
        id: &str,
        artifacts: Arc<BridgeArtifactManager>,
        artifact_id: &str,
        policy: BridgeWritePolicy,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || inst.pid.is_some()
        {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let loader = stopped_inst
            .loader
            .ok_or_else(|| bridge_failure("instance has no supported loader"))?;
        if !matches!(
            loader,
            crate::modpack::ModLoaderType::NeoForge
                | crate::modpack::ModLoaderType::Forge
                | crate::modpack::ModLoaderType::Fabric
        ) {
            return Err(bridge_failure(
                "instance loader does not support the managed bridge",
            ));
        }
        if stopped_inst.mc_version.trim().is_empty() {
            return Err(bridge_failure("instance Minecraft version is unavailable"));
        }
        let receipt_version = self
            .installed_loader_versions
            .read()
            .await
            .get(&stopped_inst.id)
            .cloned();
        let metadata_version = stopped_inst.loader_version.clone();
        let disk_version = fabric_loader_version_from_disk(&stopped_inst);
        // Unknown/conflicting launch facts may support legacy manual selection,
        // but must never be mistaken for a candidate's exact validated build.
        let loader_version = loader_version_from_args(&stopped_inst).and_then(|args_version| {
            agree_loader_versions([
                receipt_version.as_deref(),
                metadata_version.as_deref(),
                args_version.as_deref(),
                disk_version.as_deref(),
            ])
        });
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
        let receipt = artifacts
            .selected_with_policy(
                &stopped_inst,
                artifact_id,
                java_major,
                policy,
                Some(SelectionCheck::Manual(&target)),
            )
            .map_err(bridge_install_failure)?;
        self.bridge_installations.write().await.insert(
            id.into(),
            ManagedBridge {
                artifacts,
                artifact_id: artifact_id.into(),
                bridge_version: receipt.bridge_version.clone(),
                target,
                enabled: true,
                manual: true,
            },
        );
        Ok(receipt)
    }

    pub async fn enable_bridge(&self, id: &str, enabled: bool) -> Result<(), InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || inst.pid.is_some()
        {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let bridge = bridges
            .get_mut(id)
            .ok_or_else(|| InstanceError::LaunchFailed("No managed bridge installation".into()))?;
        // Disabling removes the managed mod, rather than leaving a loaded mod with no IPC.
        if enabled {
            self.validate_bridge_target(&stopped_inst, &bridge.target)
                .await?;
            let receipt = if bridge.manual {
                bridge
                    .artifacts
                    .selected_with_policy(
                        &stopped_inst,
                        &bridge.artifact_id,
                        bridge.target.java_major,
                        BridgeWritePolicy::Allow,
                        Some(SelectionCheck::Manual(&bridge.target)),
                    )
                    .map_err(bridge_failure)?
            } else {
                bridge
                    .artifacts
                    .install(&stopped_inst, &bridge.artifact_id, &bridge.target)
                    .map_err(bridge_failure)?
            };
            bridge.bridge_version = receipt.bridge_version;
        } else {
            bridge
                .artifacts
                .uninstall(&stopped_inst)
                .map_err(bridge_failure)?;
        }
        bridge.enabled = enabled;
        Ok(())
    }

    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || inst.pid.is_some()
        {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let Some(bridge) = bridges.get(id) else {
            return Ok(false);
        };
        let removed = bridge
            .artifacts
            .uninstall(&stopped_inst)
            .map_err(bridge_failure)?;
        bridges.remove(id);
        Ok(removed)
    }

    pub async fn uninstall_bridge_with_store(
        &self,
        id: &str,
        artifacts: &BridgeArtifactManager,
    ) -> Result<bool, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if !matches!(inst.state, InstanceState::Stopped | InstanceState::Crashed)
            || inst.pid.is_some()
        {
            return Err(InstanceError::NotStopped(id.into(), inst.state));
        }
        let mut stopped_inst = inst.clone();
        stopped_inst.state = InstanceState::Stopped;
        let mut bridges = self.bridge_installations.write().await;
        let removed = artifacts
            .uninstall(&stopped_inst)
            .map_err(bridge_failure)?;
        bridges.remove(id);
        Ok(removed)
    }

    /// Read-only status of the manager's in-memory bridge binding. `NotFound`
    /// when the instance is unknown; `None` when it has no managed bridge.
    pub async fn bridge_installation(
        &self,
        id: &str,
    ) -> Result<Option<BridgeInstallationStatus>, InstanceError> {
        if !self.instances.read().await.contains_key(id) {
            return Err(InstanceError::NotFound(id.into()));
        }
        Ok(self
            .bridge_installations
            .read()
            .await
            .get(id)
            .map(|bridge| BridgeInstallationStatus {
                artifact_id: bridge.artifact_id.clone(),
                bridge_version: bridge.bridge_version.clone(),
                enabled: bridge.enabled,
            }))
    }

    /// Derive the exact bridge compatibility facts for an instance: a supported
    /// loader, a non-empty Minecraft version, a loader version agreed on by the
    /// receipt, the persisted metadata and the launch args, and the probed Java
    /// major. Any disagreement between the known sources fails closed.
    pub async fn resolve_bridge_target(
        &self,
        id: &str,
    ) -> Result<BridgeCompatibility, InstanceError> {
        let inst = self
            .get_instance(id)
            .await
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        let loader = inst
            .loader
            .ok_or_else(|| bridge_failure("instance has no supported loader"))?;
        if !matches!(
            loader,
            crate::modpack::ModLoaderType::NeoForge
                | crate::modpack::ModLoaderType::Forge
                | crate::modpack::ModLoaderType::Fabric
        ) {
            return Err(bridge_failure(
                "instance loader does not support the managed bridge",
            ));
        }
        if inst.mc_version.trim().is_empty() {
            return Err(bridge_failure("instance Minecraft version is unavailable"));
        }
        let receipt_version = self
            .installed_loader_versions
            .read()
            .await
            .get(&inst.id)
            .cloned();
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

    pub(super) async fn validate_bridge_target(
        &self,
        inst: &InstanceMetadata,
        target: &BridgeCompatibility,
    ) -> Result<(), InstanceError> {
        let mc_version = bridge_mc_version(inst)?;
        if inst.loader != Some(target.loader)
            || mc_version != target.mc_version
            || target.protocol != 1
        {
            return Err(bridge_failure("incompatible instance"));
        }
        if target.loader_version != "*" || mc_version != inst.mc_version {
            let receipt_version = self
                .installed_loader_versions
                .read()
                .await
                .get(&inst.id)
                .cloned();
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
            if actual_loader != target.loader_version {
                return Err(bridge_failure("loader mismatch"));
            }
        }
        let actual_java = probe_bridge_java(&inst.launch_spec.java_path).await?;
        if actual_java != target.java_major {
            return Err(bridge_failure("Java mismatch"));
        }
        Ok(())
    }

    pub(super) async fn prepare_bridge(
        &self,
        inst: &InstanceMetadata,
        policy: BridgeWritePolicy,
    ) -> Result<Option<Arc<BridgeRuntime>>, InstanceError> {
        let bridges = self.bridge_installations.read().await;
        let Some(bridge) = bridges.get(&inst.id).filter(|bridge| bridge.enabled) else {
            return Ok(None);
        };
        self.validate_bridge_target(inst, &bridge.target).await?;
        // Re-verify CAS, receipt ownership and installed bytes at every launch.
        let receipt = if bridge.manual || policy == BridgeWritePolicy::VerifyOnly {
            bridge
                .artifacts
                .selected_with_policy(
                    inst,
                    &bridge.artifact_id,
                    bridge.target.java_major,
                    policy,
                    Some(if bridge.manual {
                        SelectionCheck::Manual(&bridge.target)
                    } else {
                        SelectionCheck::Automatic(&bridge.target)
                    }),
                )
                .map_err(bridge_failure)?
        } else {
            bridge
                .artifacts
                .install(inst, &bridge.artifact_id, &bridge.target)
                .map_err(bridge_failure)?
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
        if root.starts_with(&instance_root) || instance_root.starts_with(&root) {
            return Err(bridge_failure(
                "runtime and instance roots must be disjoint",
            ));
        }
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
            Err(error) => {
                let _ = std::fs::remove_dir(&directory);
                Err(bridge_failure(error))
            }
        }
    }

    pub async fn message_capture(&self, id: &str) -> Option<Arc<crate::messages::MessageCapture>> {
        self.message_captures.read().await.get(id).cloned()
    }

    pub async fn message_status(&self, id: &str) -> Result<serde_json::Value, InstanceError> {
        let instances = self.instances.read().await;
        let inst = instances
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        let mut status = self
            .bridge_runtimes
            .read()
            .await
            .get(id)
            .map(|r| r.message_status())
            .unwrap_or_else(|| {
                serde_json::json!({"connected":false,"supported":false,"partial":false,"capabilities":[],
                    "event_capabilities":crate::bridge::message_event_capabilities(&[])})
            });
        let capture = self.message_capture(id).await;
        status["run_id"] = serde_json::json!(capture.as_ref().map(|c| &c.run_id));
        status["dropped"] = serde_json::json!(
            capture
                .as_ref()
                .map_or(0, |c| c.dropped.load(std::sync::atomic::Ordering::Relaxed))
        );
        status["storage_failed"] = serde_json::json!(capture.as_ref().is_some_and(|c| c
            .storage_failed
            .load(std::sync::atomic::Ordering::Relaxed)));
        let server_chat = status["event_capabilities"]["server_chat"] == true;
        status["can_send"] = serde_json::json!(
            inst.state == InstanceState::Running
                && server_chat
                && self.stdin_handles.read().await.contains_key(id)
        );
        Ok(status)
    }

    /// Bridge calls hold the instance read guard for the bounded request, preventing
    /// a stop/start transition from redirecting a response into another run.
    pub async fn bridge_command(
        &self,
        id: &str,
        command: &str,
    ) -> Result<CommandResult, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed(
                "Bridge instance is not running".into(),
            ));
        }
        let runtime = self
            .bridge_runtimes
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| InstanceError::LaunchFailed("Bridge unavailable".into()))?;
        runtime.command(command).await.map_err(bridge_failure)
    }

    pub async fn complete_command(
        &self,
        id: &str,
        buffer: &str,
        cursor: usize,
    ) -> Result<CompletionResult, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock
            .get(id)
            .ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed(
                "Bridge instance is not running".into(),
            ));
        }
        let runtime = self
            .bridge_runtimes
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| InstanceError::LaunchFailed("Bridge unavailable".into()))?;
        runtime
            .complete(buffer, cursor)
            .await
            .map_err(bridge_failure)
    }

    pub async fn bridge_telemetry(
        &self,
        id: &str,
    ) -> Result<Option<TelemetrySnapshot>, InstanceError> {
        let lock = self.instances.read().await;
        if !lock.contains_key(id) {
            return Err(InstanceError::NotFound(id.into()));
        }
        Ok(self
            .bridge_runtimes
            .read()
            .await
            .get(id)
            .and_then(|runtime| runtime.latest_telemetry()))
    }
}

fn ensure_no_symlink_components(path: &std::path::Path) -> Result<(), InstanceError> {
    use std::path::Component;
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(bridge_failure("parent traversal"));
        }
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(bridge_failure("symlink"))
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(super) fn ensure_private_runtime_root(root: &std::path::Path) -> Result<(), InstanceError> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if !root.is_absolute() {
        return Err(bridge_failure("runtime root must be absolute"));
    }
    ensure_no_symlink_components(root)?;
    // Each missing ancestor is created privately, never chmod an existing ancestor.
    let mut current = PathBuf::new();
    for component in root.components() {
        current.push(component);
        if !current.exists() {
            std::fs::DirBuilder::new().mode(0o700).create(&current)?;
        }
        let metadata = std::fs::symlink_metadata(&current)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(bridge_failure("runtime parent is not a directory"));
        }
    }
    let metadata = std::fs::symlink_metadata(root)?;
    let own_uid = std::fs::metadata("/proc/self")?.uid();
    if metadata.uid() != own_uid || metadata.permissions().mode() & 0o077 != 0 {
        return Err(bridge_failure(
            "runtime root must be private and service-owned",
        ));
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
        let Some(value) = source.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        match agreed {
            None => agreed = Some(value),
            Some(previous) if previous != value => {
                return Err(bridge_failure("loader facts disagree"))
            }
            Some(_) => (),
        }
    }
    agreed
        .map(str::to_owned)
        .ok_or_else(|| bridge_failure("loader version unavailable"))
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

pub(super) fn loader_version_from_args(inst: &InstanceMetadata) -> Result<Option<String>, InstanceError> {
    let mut found: Option<String> = None;
    for arg in &inst.launch_spec.jvm_args {
        let Some(path) = arg.strip_prefix('@') else {
            continue;
        };
        let path = std::path::Path::new(path);
        if !path
            .file_name()
            .is_some_and(|name| name == "unix_args.txt")
        {
            continue;
        }
        if path.is_absolute() {
            return Err(bridge_failure("absolute loader args"));
        }
        let version = inst
            .loader
            .and_then(|loader| {
                crate::installer::loader::maven_args_version(
                    path.to_str()?,
                    loader,
                    &inst.mc_version,
                )
            })
            .ok_or_else(|| bridge_failure("unrecognized loader args path"))?;
        let actual_path = inst.instance_dir.join(path);
        ensure_no_symlink_components(&actual_path)?;
        if !std::fs::metadata(&actual_path)?.is_file() {
            return Err(bridge_failure("missing loader args"));
        }
        if found
            .as_deref()
            .is_some_and(|previous| previous != version)
        {
            return Err(bridge_failure("ambiguous loader version"));
        }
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
    let dir = inst
        .instance_dir
        .join("libraries/net/fabricmc/fabric-loader");
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut found: Option<String> = None;
    for entry in entries.flatten() {
        let Some(version) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if version.is_empty()
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte))
        {
            continue;
        }
        let jar = entry.path().join(format!("fabric-loader-{version}.jar"));
        let Ok(meta) = std::fs::symlink_metadata(&jar) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        if found
            .as_deref()
            .is_some_and(|previous| previous != version)
        {
            return None;
        }
        found = Some(version);
    }
    found
}

async fn probe_bridge_java(java: &std::path::Path) -> Result<u32, InstanceError> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(java)
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(bridge_failure)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| bridge_failure("probe stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| bridge_failure("probe stderr"))?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = stdout.take(32769);
        let mut stderr = stderr.take(32769);
        let (status, out_result, err_result) = tokio::join!(
            child.wait(),
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err)
        );
        out_result.map_err(bridge_failure)?;
        err_result.map_err(bridge_failure)?;
        if !status.map_err(bridge_failure)?.success() || out.len() > 32768 || err.len() > 32768 {
            return Err(bridge_failure("invalid Java probe"));
        }
        out.extend_from_slice(&err);
        crate::jvm::probe::parse_version_output(&String::from_utf8_lossy(&out), java)
            .map(|runtime| runtime.major_version)
            .map_err(bridge_failure)
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            let _ = child.kill().await;
            Err(bridge_failure("Java probe timed out"))
        }
    }
}

pub(super) async fn close_bridge(runtime: &BridgeRuntime) {
    let directory = runtime
        .session()
        .socket_path
        .parent()
        .map(|path| path.to_owned());
    runtime.close().await;
    if let Some(directory) = directory {
        let _ = std::fs::remove_dir(directory);
    }
}
