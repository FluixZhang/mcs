use crate::installer::types::LaunchSpec;
use crate::modpack::ModLoaderType;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 实例运行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Crashed,
}

/// 实例完整元数据 (供用户和上层浏览)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceMetadata {
    pub id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    pub instance_dir: PathBuf,
    pub launch_spec: LaunchSpec,
    pub state: InstanceState,
    pub pid: Option<u32>,
    pub created_at: String,
    pub updated_at: String,
}

/// 实例管理统一错误
#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("Instance not found: {0}")]
    NotFound(String),

    #[error("Instance {0} is already running (PID: {1})")]
    AlreadyRunning(String, u32),

    #[error("Java executable not found at {0:?}")]
    JavaNotFound(PathBuf),

    #[error("Server jar not found at {0:?}")]
    ServerJarNotFound(PathBuf),

    #[error("Launch failed: {0}")]
    LaunchFailed(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}
