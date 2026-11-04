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

        inst.state = InstanceState::Stopped;
        inst.pid = None;
        inst.updated_at = format!("timestamp:{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
        info!("Instance '{}' ({}) stopped.", inst.name, inst.id);
        Ok(())
    }
}
