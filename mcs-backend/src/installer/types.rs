use crate::modpack::ModLoaderType;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// 安装请求
#[derive(Debug, Clone)]
pub struct InstallRequest {
    pub instance_id: String,
    pub instance_name: String,
    pub target_dir: PathBuf,
    pub target: InstallTarget,
    pub options: InstallOptions,
}

/// 安装目标类型
#[derive(Debug, Clone)]
pub enum InstallTarget {
    Vanilla {
        mc_version: String,
    },
    Paper {
        mc_version: String,
        build: Option<u32>,
    },
    Modded {
        mc_version: String,
        loader: ModLoaderType,
        loader_version: Option<String>,
    },
}

/// 安装选项
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub agree_eula: bool,
    pub max_memory_mb: Option<u32>,
    pub force_overwrite: bool,
}

/// 标准启动规约 (交付实例管理器与 Supervisor)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSpec {
    pub working_dir: PathBuf,
    pub java_path: PathBuf,
    pub jvm_args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// 安装制品收据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallReceipt {
    pub instance_id: String,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    pub loader_version: Option<String>,
    pub server_jar_path: PathBuf,
    pub installed_at: String,
}

/// 安装最终产物
#[derive(Debug, Clone)]
pub struct InstallResult {
    pub instance_id: String,
    pub launch_spec: LaunchSpec,
    pub receipt: InstallReceipt,
    pub warnings: Vec<String>,
}

/// 任务生命周期大状态 (单任务独占执行模型)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Blocked,
    Succeeded,
    Failed,
    Cancelled,
}

/// 挂起阻塞原因
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", content = "payload", rename_all = "snake_case")]
pub enum BlockerDetail {
    AwaitingEulaAgreement {
        eula_url: String,
        prompt: String,
    },
    AwaitingRestrictedMods {
        missing_mods: Vec<String>,
    },
}

/// 状态机跃迁历史记录
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateTransitionRecord {
    pub from_node: String,
    pub to_node: String,
    pub reason: String,
    pub entered_at: String,
    pub duration_ms: Option<u64>,
}

/// 任务核心状态记录
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallJobRecord {
    pub job_id: String,
    pub instance_id: String,
    pub instance_name: String,
    pub overall_status: JobStatus,
    pub current_node: String,
    pub active_blocker: Option<BlockerDetail>,
    pub progress_percent: f32,
    pub transition_history: Vec<StateTransitionRecord>,
    pub staging_dir: String,
    pub created_at: String,
    pub updated_at: String,
    pub error_summary: Option<String>,
}

/// 日志级别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum LogLevel {
    DEBUG,
    INFO,
    WARN,
    ERROR,
}

/// 分阶段作用域日志条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLogEntry {
    pub job_id: String,
    pub seq_id: u64,
    pub stage_node: String,
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
}

/// 安装统一错误定义
#[derive(Debug, thiserror::Error)]
pub enum InstallerError {
    #[error("Another installation is currently active (job_id: {0})")]
    ConflictBusy(String),

    #[error("Job not found: {0}")]
    JobNotFound(String),

    #[error("Active job cannot be deleted: {0}")]
    CannotDeleteActiveJob(String),

    #[error("Version not found in official manifest: {0}")]
    VersionNotFound(String),

    #[error("Checksum verification failed for {filename}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        filename: String,
        expected: String,
        actual: String,
    },

    #[error("EULA agreement is required to proceed")]
    EulaRequired,

    #[error("JVM resolution error: {0}")]
    JvmError(#[from] crate::jvm::JvmError),

    #[error("Fetcher error: {0}")]
    FetcherError(#[from] crate::fetcher::FetcherError),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}
