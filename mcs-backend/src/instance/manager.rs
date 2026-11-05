use crate::instance::types::*;
use crate::installer::types::InstallResult;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, watch, RwLock};
use crate::bridge::{BridgeConfig, BridgeRuntime, CommandResult, CompletionResult, TelemetrySnapshot};
use tracing::info;
use crate::bridge::artifact::{BridgeArtifactManager, BridgeCompatibility, BridgeInstallReceipt};

/// 实例管理器实现
pub struct ModpackInstanceManager {
    instances: Arc<RwLock<HashMap<String, InstanceMetadata>>>,
    stdin_handles: Arc<RwLock<HashMap<String, tokio::process::ChildStdin>>>,
    processes: Arc<RwLock<HashMap<String, ProcessRun>>>,
    bridge_runtimes: Arc<RwLock<HashMap<String, Arc<BridgeRuntime>>>>,
    bridge_config: BridgeConfig,
    bridge_runtime_root: PathBuf,
    installed_loader_versions: RwLock<HashMap<String, String>>,
    bridge_installations: RwLock<HashMap<String, ManagedBridge>>,
}

struct ManagedBridge {
    artifacts: Arc<BridgeArtifactManager>,
    artifact_id: String,
    target: BridgeCompatibility,
    enabled: bool,
}

fn bridge_failure(_error: impl std::fmt::Display) -> InstanceError {
    // Do not expose protocol payloads, filesystem details or command contents.
    InstanceError::LaunchFailed("Managed bridge operation failed".into())
}

enum ProcessStop { Requested, ReadinessFailed }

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
            bridge_runtimes: Arc::new(RwLock::new(HashMap::new())),
            bridge_config,
            bridge_runtime_root,
            installed_loader_versions: RwLock::new(HashMap::new()),
            bridge_installations: RwLock::new(HashMap::new()),
        }
    }

    /// Service-authorized artifact import/selection is external; this guard serializes
    /// installation with launch and keeps the verified exact compatibility facts.
    pub async fn install_bridge(
        &self, id: &str, artifacts: Arc<BridgeArtifactManager>, artifact_id: &str,
        target: BridgeCompatibility,
    ) -> Result<BridgeInstallReceipt, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Stopped { return Err(InstanceError::NotStopped(id.into(), inst.state)); }
        self.validate_bridge_target(inst, &target).await?;
        let receipt = artifacts.install(inst, artifact_id, &target).map_err(bridge_failure)?;
        self.bridge_installations.write().await.insert(id.into(), ManagedBridge {
            artifacts, artifact_id: artifact_id.into(), target, enabled: true,
        });
        Ok(receipt)
    }

    pub async fn enable_bridge(&self, id: &str, enabled: bool) -> Result<(), InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Stopped { return Err(InstanceError::NotStopped(id.into(), inst.state)); }
        let mut bridges = self.bridge_installations.write().await;
        let bridge = bridges.get_mut(id).ok_or_else(|| InstanceError::LaunchFailed("No managed bridge installation".into()))?;
        // Disabling removes the managed mod, rather than leaving a loaded mod with no IPC.
        if enabled {
            self.validate_bridge_target(inst, &bridge.target).await?;
            bridge.artifacts.install(inst, &bridge.artifact_id, &bridge.target).map_err(bridge_failure)?;
        } else { bridge.artifacts.uninstall(inst).map_err(bridge_failure)?; }
        bridge.enabled = enabled;
        Ok(())
    }

    pub async fn uninstall_bridge(&self, id: &str) -> Result<bool, InstanceError> {
        let lock = self.instances.write().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Stopped { return Err(InstanceError::NotStopped(id.into(), inst.state)); }
        let mut bridges = self.bridge_installations.write().await;
        let Some(bridge) = bridges.get(id) else { return Ok(false); };
        let removed = bridge.artifacts.uninstall(inst).map_err(bridge_failure)?;
        bridges.remove(id);
        Ok(removed)
    }

    async fn validate_bridge_target(&self, inst: &InstanceMetadata, target: &BridgeCompatibility) -> Result<(), InstanceError> {
        if inst.loader != Some(target.loader)
            || inst.mc_version != target.mc_version
            || target.protocol != 1
        {
            return Err(bridge_failure("incompatible instance"));
        }
        let receipt_version = self.installed_loader_versions.read().await.get(&inst.id).cloned();
        let args_version = loader_version_from_args(inst)?;
        if receipt_version.as_ref().zip(args_version.as_ref()).is_some_and(|(a,b)| a != b) {
            return Err(bridge_failure("loader facts disagree"));
        }
        let actual_loader = args_version.or(receipt_version).ok_or_else(|| bridge_failure("loader version unavailable"))?;
        if actual_loader != target.loader_version { return Err(bridge_failure("loader mismatch")); }
        let actual_java = probe_bridge_java(&inst.launch_spec.java_path).await?;
        if actual_java != target.java_major { return Err(bridge_failure("Java mismatch")); }
        Ok(())
    }

    async fn prepare_bridge(&self, inst: &InstanceMetadata) -> Result<Option<Arc<BridgeRuntime>>, InstanceError> {
        let bridges = self.bridge_installations.read().await;
        let Some(bridge) = bridges.get(&inst.id).filter(|bridge| bridge.enabled) else { return Ok(None); };
        self.validate_bridge_target(inst, &bridge.target).await?;
        // Re-verify CAS, receipt ownership and installed bytes at every launch.
        let receipt = bridge.artifacts.install(inst, &bridge.artifact_id, &bridge.target).map_err(bridge_failure)?;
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
        config.identity.mc_version = inst.mc_version.clone();
        config.identity.bridge_version = receipt.bridge_version;
        match BridgeRuntime::bind(directory.join("ipc.sock"), config).await {
            Ok(runtime) => Ok(Some(runtime)),
            Err(error) => { let _ = std::fs::remove_dir(&directory); Err(bridge_failure(error)) }
        }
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
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let origin = match &inst.modpack_info {
            Some(o) => o,
            None => return Ok(None),
        };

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

        // 重新同步 launch_spec 中的参数列表
        let unix_args_path = find_unix_args_file(&inst.instance_dir).await;
        let target_jar = find_server_jar_file(&inst.instance_dir).await;

        let synthesized = new_opts.synthesize_args(
            &inst.instance_dir,
            unix_args_path.as_deref(),
            target_jar.as_deref(),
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

    /// 获取实例当前的启动命令单行预览字符串
    pub async fn get_command_preview(&self, id: &str) -> Result<String, InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        let preview = if let Some(ref opts) = inst.jvm_options {
            let unix_args_path = find_unix_args_file(&inst.instance_dir).await;
            let target_jar = find_server_jar_file(&inst.instance_dir).await;
            opts.synthesize_command_preview(
                &inst.instance_dir,
                unix_args_path.as_deref(),
                target_jar.as_deref(),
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
        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        if !inst.launch_spec.java_path.exists() {
            return Err(InstanceError::JavaNotFound(inst.launch_spec.java_path.clone()));
        }

        // 如果用户配置了结构化 jvm_options，则实时刷新一次合成参数
        if let Some(ref opts) = inst.jvm_options {
            let unix_args_path = find_unix_args_file(&inst.instance_dir).await;
            let target_jar = find_server_jar_file(&inst.instance_dir).await;
            inst.launch_spec.jvm_args = opts.synthesize_args(
                &inst.instance_dir,
                unix_args_path.as_deref(),
                target_jar.as_deref(),
            );
        }

        let runtime = self.prepare_bridge(inst).await?;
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
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        cmd.kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                if let Some(runtime) = runtime { close_bridge(&runtime).await; }
                return Err(error.into());
            }
        };
        let pid = child.id().expect("spawned child has a PID");
        if let Some(stdin) = child.stdin.take() { self.stdin_handles.write().await.insert(id.to_owned(), stdin); }
        if let Some(runtime) = &runtime { self.bridge_runtimes.write().await.insert(id.to_owned(), runtime.clone()); }
        inst.state = if runtime.is_some() { InstanceState::Starting } else { InstanceState::Running };
        inst.pid = Some(pid);
        let (stop, mut stop_rx) = mpsc::channel(1);
        let (done_tx, done) = watch::channel(false);
        self.processes.write().await.insert(id.to_owned(), ProcessRun { stop: stop.clone(), done });
        let instances = self.instances.clone();
        let stdins = self.stdin_handles.clone();
        let processes = self.processes.clone();
        let runtimes = self.bridge_runtimes.clone();
        let instance_id = id.to_owned();
        if let Some(runtime) = runtime.clone() {
            let instances = instances.clone();
            let id = instance_id.clone();
            let ready_timeout = self.bridge_config.ready_timeout;
            tokio::spawn(async move {
                if await_bridge_readiness(&instances, &id, pid, &runtime, ready_timeout).await.is_err() {
                    let lock = instances.read().await;
                    if lock.get(&id).is_some_and(|inst| inst.pid == Some(pid) && inst.state == InstanceState::Starting) {
                        tracing::warn!("Instance '{}' bridge readiness failed; terminating owned child.", id);
                        let _ = stop.try_send(ProcessStop::ReadinessFailed);
                    }
                }
            });
        }
        // The configured request deadline also bounds graceful process termination.
        let stop_grace = self.bridge_config.request_timeout;
        tokio::spawn(async move {
            let mut readiness_failed = false;
            let status = tokio::select! {
                result = child.wait() => result,
                reason = stop_rx.recv() => {
                    readiness_failed = matches!(reason, Some(ProcessStop::ReadinessFailed));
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
            };
            let mut lock = instances.write().await;
            if let Some(inst) = lock.get_mut(&instance_id) {
                if inst.pid == Some(pid) {
                    if let Some(runtime) = runtime { close_bridge(&runtime).await; }
                    runtimes.write().await.remove(&instance_id);
                    stdins.write().await.remove(&instance_id);
                    processes.write().await.remove(&instance_id);
                    inst.pid = None;
                    inst.state = if readiness_failed { InstanceState::Crashed }
                    else if inst.state == InstanceState::Stopping || status.as_ref().is_ok_and(|s| s.success()) {
                        InstanceState::Stopped
                    } else { InstanceState::Crashed };
                }
            }
            done_tx.send_replace(true);
        });
        info!("Instance '{}' started with PID {}.", id, pid);
        Ok(pid)
    }

    /// 向正在运行的实例控制台发送指令 (通过子进程 stdin)
    pub async fn send_command(&self, id: &str, command: &str) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.into()))?;
        if inst.state != InstanceState::Running {
            return Err(InstanceError::LaunchFailed("Instance is not running".into()));
        }
        if let Some(runtime) = self.bridge_runtimes.read().await.get(id).cloned() {
            let result = runtime.command(command).await.map_err(bridge_failure)?;
            return if result.success { Ok(()) } else { Err(InstanceError::LaunchFailed("Bridge command failed".into())) };
        }
        let mut stdin_map = self.stdin_handles.write().await;
        if let Some(stdin) = stdin_map.get_mut(id) {
            let cmd_with_newline = if command.ends_with('\n') {
                command.to_string()
            } else {
                format!("{}\n", command)
            };

            stdin
                .write_all(cmd_with_newline.as_bytes())
                .await
                .map_err(InstanceError::Io)?;
            stdin.flush().await.map_err(InstanceError::Io)?;
            info!("Sent console command to instance '{}'.", id);
            Ok(())
        } else {
            Err(InstanceError::LaunchFailed(format!(
                "Cannot send command: instance '{}' is not running or stdin is unavailable",
                id
            )))
        }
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

        Ok(crate::instance::preflight::PreflightChecker::check(inst, &others).await)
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

    /// Mark Stopping under the state guard; only the child owner may mark Stopped.
    pub async fn stop_instance(&self, id: &str) -> Result<(), InstanceError> {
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
        let deadline = self.bridge_config.request_timeout.saturating_mul(2)
            .saturating_add(self.bridge_config.write_timeout);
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
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

        crate::instance::world_manager::WorldManager::restore_backup(&inst.instance_dir, backup_id).await
    }
}


async fn await_bridge_readiness(
    instances: &RwLock<HashMap<String, InstanceMetadata>>, id: &str, pid: u32,
    runtime: &BridgeRuntime, ready_timeout: std::time::Duration,
) -> Result<(), InstanceError> {
    tokio::time::timeout(ready_timeout, async {
        runtime.wait_ready().await.map_err(bridge_failure)?;
        loop {
            {
                let mut lock = instances.write().await;
                let Some(inst) = lock.get_mut(id) else { return Ok(()); };
                if inst.pid != Some(pid) || inst.state != InstanceState::Starting { return Ok(()); }
                if runtime.latest_telemetry().is_some_and(|snapshot| !snapshot.stale) {
                    inst.state = InstanceState::Running;
                    return Ok(());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }).await.map_err(bridge_failure)?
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

fn loader_version_from_args(inst: &InstanceMetadata) -> Result<Option<String>, InstanceError> {
    let mut found: Option<String> = None;
    for arg in &inst.launch_spec.jvm_args {
        let Some(path) = arg.strip_prefix('@') else { continue; };
        let path = std::path::Path::new(path);
        if !path.file_name().is_some_and(|name| name == "unix_args.txt") { continue; }
        if path.is_absolute() { return Err(bridge_failure("absolute loader args")); }
        let parts: Vec<_> = path.components().collect();
        use std::path::Component;
        let names: Option<Vec<&str>> = parts.iter().map(|component| match component {
            Component::Normal(name) => name.to_str(), _ => None,
        }).collect();
        let names = names.ok_or_else(|| bridge_failure("invalid loader args path"))?;
        if names.len() != 6 || names[..4] != ["libraries", "net", "neoforged", "neoforge"] {
            return Err(bridge_failure("unrecognized loader args path"));
        }
        let version = names[4];
        if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-+_".contains(&byte)) {
            return Err(bridge_failure("invalid loader version"));
        }
        let actual_path = inst.instance_dir.join(path);
        ensure_no_symlink_components(&actual_path)?;
        if !std::fs::metadata(&actual_path)?.is_file() { return Err(bridge_failure("missing loader args")); }
        if found.as_deref().is_some_and(|previous| previous != version) { return Err(bridge_failure("ambiguous loader version")); }
        found = Some(version.to_owned());
    }
    Ok(found)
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

/// 探测实例目录下是否存在 Loader 生成的只读 unix_args.txt
async fn find_unix_args_file(instance_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let libraries = instance_dir.join("libraries");
    if !libraries.exists() {
        return None;
    }

    let mut stack = vec![libraries];
    while let Some(dir) = stack.pop() {
        if let Ok(mut read) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(entry)) = read.next_entry().await {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name() == "unix_args.txt" {
                        if let Ok(rel) = path.strip_prefix(instance_dir) {
                            return Some(rel.to_path_buf());
                        }
                    }
                } else if path.is_dir() {
                    stack.push(path);
                }
            }
        }
    }
    None
}

/// 探测实例目录下的核心 jar 文件 (server.jar / paper.jar / fabric-server-launch.jar)
async fn find_server_jar_file(instance_dir: &std::path::Path) -> Option<String> {
    let candidates = [
        "fabric-server-launch.jar",
        "paper.jar",
        "server.jar",
    ];

    for name in &candidates {
        if instance_dir.join(name).exists() {
            return Some(name.to_string());
        }
    }
    None
}
#[cfg(test)]
mod managed_lifecycle_tests {
    use super::*;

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

    async fn installed_timeout_bridge() -> (ModpackInstanceManager, tempfile::TempDir, tempfile::TempDir) {
        use std::io::Write;
        use sha2::{Digest, Sha256};
        let (mut manager, game) = bridge_candidate(17).await;
        let service = tempfile::tempdir().unwrap();
        manager.bridge_runtime_root = service.path().join("runtime");
        manager.bridge_config.ready_timeout = std::time::Duration::from_millis(150);
        manager.bridge_config.request_timeout = std::time::Duration::from_millis(100);
        let java = game.path().join("java");
        std::fs::write(&java, "#!/bin/sh\nif [ \"$1\" = '-version' ]; then echo 'openjdk version \"17.0.1\"' >&2; exit 0; fi\ntrap 'exit 0' TERM\nwhile :; do :; done\n").unwrap();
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
    async fn bridge_readiness_timeout_reaps_child_and_reports_crashed() {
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
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    if manager.get_instance("test").await.unwrap().state == InstanceState::Crashed { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap();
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
}
