use serde::{Deserialize, Serialize};

/// 缓存元数据记录
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: String,
    pub file_size: u64,
    pub original_filename: String,
    pub created_at: String,
    pub last_accessed_at: String,
    pub access_count: u64,
    pub is_pinned: bool,
}

/// 缓存交付策略
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStrategy {
    /// 优先尝试文件系统硬链接，跨卷或失败时回退为复制
    HardlinkWithCopyFallback,
    /// 强制执行文件物理复制
    CopyOnly,
}

/// 原版官方服务端元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VanillaServerMeta {
    pub mc_version: String,
    pub download_url: String,
    pub sha1: String,
    pub size_bytes: Option<u64>,
}

/// PaperMC 官方服务端元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperServerMeta {
    pub mc_version: String,
    pub build_id: u32,
    pub filename: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Project identity returned by the CurseForge mods API (not inferred from a filename).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurseForgeProjectMeta {
    pub id: u64,
    pub slug: String,
    pub name: String,
}

/// CurseForge 文件元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurseForgeFileMeta {
    pub id: u64,
    pub mod_id: u64,
    pub display_name: String,
    pub file_name: String,
    pub download_url: Option<String>,
    pub is_server_pack: bool,
    pub server_pack_file_id: Option<u64>,
    pub sha1: Option<String>,
    pub size_bytes: u64,
    pub game_versions: Vec<String>,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub download_count: u64,
    #[serde(default)]
    pub release_type: u32,
}

/// Bounded acquisition progress messages, forwarded to the owning task journal.
pub type AcquisitionProgress = std::sync::Arc<dyn Fn(String) + Send + Sync>;

/// Closed provider allowlists, applied to the initial URL and every redirect.
/// No arbitrary hosts, wildcard suffixes, HTTP, or alternate ports are admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficialArtifactOrigin {
    Modrinth,
    CurseForge,
}
impl OfficialArtifactOrigin {
    pub fn hosts(self) -> &'static [&'static str] {
        match self {
            Self::Modrinth => &["cdn.modrinth.com"],
            Self::CurseForge => &["edge.forgecdn.net", "mediafilez.forgecdn.net", "media.forgecdn.net"],
        }
    }
}

#[derive(Clone)]
pub struct ArtifactDownloadOptions {
    pub max_bytes: u64,
    /// Explicitly reject all redirects, even when an official origin is selected.
    /// Existing import flows keep their historical policy unless they opt in.
    pub reject_redirects: bool,
    /// Opt-in HTTPS/443 exact-host policy, including public-only DNS resolution.
    pub official_origin: Option<OfficialArtifactOrigin>,
    pub cancelled: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
    pub log: Option<AcquisitionProgress>,
}
impl Default for ArtifactDownloadOptions {
    fn default() -> Self { Self { max_bytes: u64::MAX, reject_redirects: false, official_origin: None, cancelled: None, log: None } }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModrinthFileIdentity {
    pub project_id: String,
    pub version_id: String,
    pub sha1: String,
    pub size: u64,
    #[serde(default)]
    pub environment: Option<String>,
}
#[derive(Debug, Clone)]
pub struct FetchedModrinthFile {
    pub bytes: Vec<u8>,
    pub identity: ModrinthFileIdentity,
}

/// Fetcher 模块统一错误定义
#[derive(Debug, thiserror::Error)]
pub enum FetcherError {
    #[error("Resource not found: {0}")]
    NotFound(String),

    #[error("HTTP request failed for {url}: {message}")]
    HttpError {
        url: String,
        message: String,
    },

    #[error("Network error: {0}")]
    NetworkError(#[from] reqwest::Error),

    #[error("API returned status {status} from {url}: {body}")]
    HttpStatusError {
        url: String,
        status: u16,
        body: String,
    },

    #[error("Serialization / JSON parse error: {0}")]
    JsonError(#[from] serde_json::Error),

    #[error("Checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        expected: String,
        actual: String,
    },

    #[error("Cache error: {0}")]
    CacheError(String),

    #[error("Configuration error: {0}")]
    ConfigError(#[from] crate::config::ConfigError),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Secret error: {0}")]
    SecretError(#[from] crate::secret::SecretError),
}
