use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// JVM 厂商标识
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JvmVendor {
    EclipseAdoptium,
    Oracle,
    OpenJdk,
    GraalVm,
    Microsoft,
    Zulu,
    Unknown,
}

impl std::fmt::Display for JvmVendor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EclipseAdoptium => write!(f, "Eclipse Adoptium (Temurin)"),
            Self::Oracle => write!(f, "Oracle"),
            Self::OpenJdk => write!(f, "OpenJDK"),
            Self::GraalVm => write!(f, "GraalVM"),
            Self::Microsoft => write!(f, "Microsoft"),
            Self::Zulu => write!(f, "Azul Zulu"),
            Self::Unknown => write!(f, "Unknown Vendor"),
        }
    }
}

/// JVM 来源分类
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JvmSource {
    /// 自动从系统环境变量或已知路径扫描发现
    System,
    /// 由平台下载并安装在数据目录中托管
    Managed,
    /// 用户手动录入的自定义路径
    Custom,
}

/// 已识别并验证的完整 JVM 运行时元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmRuntime {
    /// 全局唯一标识，例如 "system:java-17-openjdk" 或 "managed:temurin-21.0.3-x64"
    pub id: String,
    /// 用户友好的展示名称
    pub display_name: String,
    /// 来源类型
    pub source: JvmSource,
    /// bin/java 绝对路径
    pub java_path: PathBuf,
    /// JAVA_HOME 根目录
    pub home_path: PathBuf,
    /// 主版本号 (例如 8, 11, 16, 17, 21)
    pub major_version: u32,
    /// 完整版本字符串 (例如 "17.0.10+7")
    pub full_version: String,
    /// 发行厂商
    pub vendor: JvmVendor,
    /// 硬件架构 (x86_64, aarch64 等)
    pub architecture: String,
    /// 是否为完整 JDK（包含 javac 等开发工具）
    pub is_jdk: bool,
    /// 发现或安装记录的时间戳
    pub detected_at: String,
}

/// Minecraft 目标环境对 Java 的要求规约
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmRequirement {
    /// 官方标准/推荐的主版本 (如 17)
    pub recommended_major: u32,
    /// 严格允许的最低主版本 (如 17)
    pub min_major: u32,
    /// 严格允许的最高主版本 (若存在上限，如 1.12.2 Forge 强限制为 8)
    pub max_major: Option<u32>,
    /// 是否允许使用更高版本兼容运行
    pub allow_higher_compatible: bool,
    /// 明确黑名单版本 (如已知有严重崩溃 bug 的特定小版本)
    pub blacklisted_versions: Vec<String>,
    /// 规则决策说明
    pub explanation: String,
}

/// 可远程下载的托管 JVM 资产
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmRemoteAsset {
    pub vendor: JvmVendor,
    pub major_version: u32,
    pub full_version: String,
    pub os: String,
    pub architecture: String,
    pub download_url: String,
    pub checksum_sha256: String,
    pub file_size: u64,
}

/// 下载进度回调结构
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f32,
}

/// JVM 解析决策结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmResolveResult {
    pub matched_jvm: JvmRuntime,
    pub recommended_major: u32,
    pub notices: Vec<String>,
}

/// JVM 模块统一错误定义
#[derive(Debug, thiserror::Error)]
pub enum JvmError {
    #[error("JVM runtime not found: {0}")]
    NotFound(String),

    #[error("No compatible JVM found for Minecraft {mc_version}. Required Java {required_major}, but available majors are: {available:?}")]
    MissingRequiredVersion {
        mc_version: String,
        required_major: u32,
        available: Vec<u32>,
    },

    #[error("Incompatible Java version {actual_major}: {reason}")]
    IncompatibleVersion {
        actual_major: u32,
        reason: String,
    },

    #[error("Failed to probe Java binary at {path:?}: {message}")]
    ProbeFailed {
        path: PathBuf,
        message: String,
    },

    #[error("Unrecognized Java version output: {0}")]
    UnrecognizedVersionString(String),

    #[error("Download failed from {url}: {message}")]
    DownloadFailed {
        url: String,
        message: String,
    },

    #[error("Checksum mismatch for {filename}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        filename: String,
        expected: String,
        actual: String,
    },

    #[error("Failed to extract JVM archive: {0}")]
    ExtractFailed(String),

    #[error("Store error: {0}")]
    StoreError(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}
