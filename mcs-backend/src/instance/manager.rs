use crate::instance::types::*;
use crate::installer::types::InstallResult;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

/// 实例管理器实现
pub struct ModpackInstanceManager {
    instances: Arc<RwLock<HashMap<String, InstanceMetadata>>>,
    stdin_handles: Arc<RwLock<HashMap<String, tokio::process::ChildStdin>>>,
}

impl Default for ModpackInstanceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ModpackInstanceManager {
    pub fn new() -> Self {
        Self {
            instances: Arc::new(RwLock::new(HashMap::new())),
            stdin_handles: Arc::new(RwLock::new(HashMap::new())),
        }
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

        if inst.state == InstanceState::Running {
            if let Some(pid) = inst.pid {
                return Err(InstanceError::AlreadyRunning(id.to_string(), pid));
            }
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

        let mut cmd = tokio::process::Command::new(&inst.launch_spec.java_path);
        cmd.current_dir(&inst.launch_spec.working_dir);
        cmd.args(&inst.launch_spec.jvm_args);
        cmd.envs(&inst.launch_spec.env);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());

        let mut child = cmd.spawn()?;
        let pid = child.id().unwrap_or(0);
        if let Some(stdin) = child.stdin.take() {
            let mut stdin_map = self.stdin_handles.write().await;
            stdin_map.insert(id.to_string(), stdin);
        }


        inst.state = InstanceState::Running;
        inst.pid = Some(pid);
        inst.updated_at = format!(
            "timestamp:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );

        info!("Instance '{}' ({}) started successfully with PID {}.", inst.name, inst.id, pid);
        Ok(pid)
    }

    /// 向正在运行的实例控制台发送指令 (通过子进程 stdin)
    pub async fn send_command(&self, id: &str, command: &str) -> Result<(), InstanceError> {
        use tokio::io::AsyncWriteExt;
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
            info!("Sent console command to instance '{}': {}", id, command.trim());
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

        crate::instance::mod_manager::ModManager::toggle_mod(&inst.instance_dir, file_name, enable).await
    }

    /// 3. 删除指定模组 (受 State Guard 强互斥保护: 只有 Stopped 状态才允许操作)
    pub async fn delete_instance_mod(&self, id: &str, file_name: &str) -> Result<(), InstanceError> {
        let lock = self.instances.read().await;
        let inst = lock.get(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state != InstanceState::Stopped {
            return Err(InstanceError::NotStopped(id.to_string(), inst.state));
        }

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
        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state == InstanceState::Running {
            if let Some(pid) = inst.pid {
                return Err(InstanceError::AlreadyRunning(id.to_string(), pid));
            }
        }

        if !inst.launch_spec.java_path.exists() {
            return Err(InstanceError::JavaNotFound(inst.launch_spec.java_path.clone()));
        }

        let mut cmd = tokio::process::Command::new(&inst.launch_spec.java_path);
        cmd.current_dir(&inst.launch_spec.working_dir);
        cmd.args(&inst.launch_spec.jvm_args);
        cmd.envs(&inst.launch_spec.env);
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());

        let child = cmd.spawn()?;
        let pid = child.id().unwrap_or(0);

        inst.state = InstanceState::Running;
        inst.pid = Some(pid);
        inst.updated_at = format!("timestamp:{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());

        info!("Instance '{}' ({}) started successfully with PID {}.", inst.name, inst.id, pid);
        Ok(pid)
    }

    /// 优雅停止正在运行的实例
    pub async fn stop_instance(&self, id: &str) -> Result<(), InstanceError> {
        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;

        if inst.state == InstanceState::Stopped {
            return Ok(());
        }

        if let Some(pid) = inst.pid {
            #[cfg(unix)]
            {
                let _ = tokio::process::Command::new("kill")
                    .arg(pid.to_string())
                    .output()
                    .await;
            }
        }
        // 移除 stdin 句柄
        {
            let mut stdin_map = self.stdin_handles.write().await;
            stdin_map.remove(id);
        }

        inst.state = InstanceState::Stopped;
        inst.pid = None;
        inst.updated_at = format!("timestamp:{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
        info!("Instance '{}' ({}) stopped.", inst.name, inst.id);
        Ok(())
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
