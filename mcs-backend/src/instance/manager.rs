use crate::instance::types::*;
use crate::installer::types::InstallResult;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

/// 实例管理器最小骨架实现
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
    pub async fn register_installed(
        &self,
        res: &InstallResult,
        name: &str,
        instance_dir: PathBuf,
    ) -> Result<InstanceMetadata, InstanceError> {
        let meta = InstanceMetadata {
            id: res.instance_id.clone(),
            name: name.to_string(),
            mc_version: res.receipt.mc_version.clone(),
            loader: res.receipt.loader,
            instance_dir,
            launch_spec: res.launch_spec.clone(),
            state: InstanceState::Stopped,
            pid: None,
            created_at: res.receipt.installed_at.clone(),
            updated_at: res.receipt.installed_at.clone(),
        };

        let mut lock = self.instances.write().await;
        lock.insert(meta.id.clone(), meta.clone());
        info!("Registered new instance '{}' ({}) in STOPPED state.", meta.name, meta.id);
        Ok(meta)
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

        let java_path = &inst.launch_spec.java_path;
        if !java_path.exists() {
            return Err(InstanceError::JavaNotFound(java_path.clone()));
        }

        let jar_name = inst
            .launch_spec
            .jvm_args
            .iter()
            .position(|a| a == "-jar")
            .and_then(|idx| inst.launch_spec.jvm_args.get(idx + 1))
            .map(|s| s.as_str())
            .unwrap_or("server.jar");

        let server_jar = inst.instance_dir.join(jar_name);
        if !server_jar.exists() {
            return Err(InstanceError::ServerJarNotFound(server_jar));
        }

        info!("Starting instance {} via {:?}", id, java_path);
        info!("JVM Args: {:?}", inst.launch_spec.jvm_args);

        // 使用 tokio::process 启动子进程
        let mut cmd = tokio::process::Command::new(java_path);
        cmd.current_dir(&inst.launch_spec.working_dir);
        cmd.args(&inst.launch_spec.jvm_args);
        
        // 环境变量注入
        for (k, v) in &inst.launch_spec.env {
            cmd.env(k, v);
        }

        // 管道 stdin/stdout
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let child = cmd.spawn().map_err(|e| InstanceError::LaunchFailed(e.to_string()))?;
        let pid = child.id().unwrap_or(0);

        inst.state = InstanceState::Running;
        inst.pid = Some(pid);
        inst.updated_at = format!("timestamp:{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());

        info!("Instance {} successfully started with PID {}", id, pid);
        Ok(pid)
    }

    /// 标记停止实例
    pub async fn stop_instance(&self, id: &str) -> Result<(), InstanceError> {
        let mut lock = self.instances.write().await;
        let inst = lock.get_mut(id).ok_or_else(|| InstanceError::NotFound(id.to_string()))?;
        inst.state = InstanceState::Stopped;
        inst.pid = None;
        Ok(())
    }
}
