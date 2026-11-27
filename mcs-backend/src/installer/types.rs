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
    /// Local uploads are read directly, never exposed through an HTTP URL.
    LocalArchive {
        archive_path: PathBuf,
        format: String,
        origin: Option<crate::instance::ModpackOriginInfo>,
    },
    /// A provider-linked server archive (e.g. CurseForge `serverPackFileId`/`isServerPack`)
    /// whose Minecraft/loader metadata is trusted from the paired client manifest and is
    /// cross-checked against the archive's own file evidence. It is never guessed.
    ServerArchive {
        archive_path: PathBuf,
        mc_version: String,
        loader: Option<ModLoaderType>,
        loader_version: Option<String>,
        origin: Option<crate::instance::ModpackOriginInfo>,
    },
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
    CurseForge {
        mod_id: u64,
        file_id: Option<u64>,
        file_url: Option<String>,
    },
    Modrinth {
        project_id_or_slug: String,
        version_id: Option<String>,
        file_url: Option<String>,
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
    pub modpack_origin: Option<crate::instance::ModpackOriginInfo>,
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

/// A platform-identified file that cannot be acquired automatically. Identity
/// fields come only from the provider API, never from an uploaded filename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualModRequirement {
    pub project_id: u64,
    pub file_id: u64,
    pub name: String,
    pub filename: String,
    pub download_url: String,
    pub reason: String,
    pub sha1: Option<String>,
    pub size: u64,
    #[serde(default)]
    pub uploaded: bool,
    #[serde(default)]
    pub modrinth_hint: Option<String>,
}

impl ManualModRequirement {
    pub fn apply_project(&mut self, project: &crate::fetcher::types::CurseForgeProjectMeta) {
        if project.id != self.project_id { return; }
        self.download_url = crate::fetcher::curseforge::official_mod_download_url(&project.slug, self.file_id).unwrap_or_default();
        if !project.name.trim().is_empty() { self.name = project.name.clone(); }
    }

    pub fn verify(&self, bytes: &[u8]) -> Result<(), String> {
        use sha1::{Digest, Sha1};
        if bytes.len() as u64 != self.size {
            return Err(format!(
                "文件大小不匹配：要求 {}，收到 {}",
                crate::foundation_cache::format_bytes(self.size),
                crate::foundation_cache::format_bytes(bytes.len() as u64)
            ));
        }
        let expected = self.sha1.as_deref().filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("平台未提供有效的 SHA-1，无法安全校验此文件，请刷新平台信息")?;
        let actual = format!("{:x}", Sha1::digest(bytes));
        if !actual.eq_ignore_ascii_case(expected) {
            return Err("SHA-1 校验不通过：请下载整合包要求的准确文件版本，而不是同名模组的其它版本".into());
        }
        Ok(())
    }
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

    #[error("Resource not found: {0}")]
    ResourceNotFound(String),

    #[error("需要人工介入：请上传受限模组后继续安装")]
    ManualModsRequired(Vec<ManualModRequirement>),

    #[error("Installation execution failed: {0}")]
    ExecutionFailed(String),
}

/// 渲染终端/日志可视化进度条
pub fn render_progress_bar(current: usize, total: usize, width: usize) -> String {
    if total == 0 {
        return format!("[{}] 100.0%", "▓".repeat(width));
    }
    let pct = (current as f64 / total as f64).clamp(0.0, 1.0);
    let filled = (pct * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("[{}{}] {:>5.1}%", "▓".repeat(filled), "░".repeat(empty), pct * 100.0)
}

/// 安装任务实时细粒度进度事件 (供终端 CLI 渲染进度条、或 Web 端 WebSocket 推送)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallProgressEvent {
    pub stage: String,
    pub resource_name: String,
    pub current: usize,
    pub total: usize,
    pub size_bytes: u64,
    pub is_cache_hit: bool,
    pub elapsed_secs: f64,
    pub is_done: bool,
    pub message: Option<String>,
}

pub type ProgressSender = tokio::sync::mpsc::UnboundedSender<InstallProgressEvent>;
