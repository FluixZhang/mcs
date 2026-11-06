use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 整合包分发源
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModpackProvider {
    CurseForge,
    Modrinth,
    Local,
}

/// 支持的模组加载器
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModLoaderType {
    NeoForge,
    Forge,
    Fabric,
    Quilt,
}

/// 统一排序规则
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModpackSortBy {
    #[default]
    Relevance,
    Downloads,
    Updated,
    Newest,
}

/// 整合包通用搜索查询条件
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModpackSearchQuery {
    /// 关键词搜索（支持名称、作者、关键字）
    pub keyword: Option<String>,
    /// 限定数据源，若为空则聚合多源
    pub provider: Option<ModpackProvider>,
    /// Minecraft 目标游戏版本，例如 "1.20.4", "1.20.1"
    pub game_version: Option<String>,
    /// 目标模组加载器，例如 NeoForge
    pub loader: Option<ModLoaderType>,
    /// 排序方式
    pub sort_by: ModpackSortBy,
    /// 标签/类别过滤（如 "technology", "magic", "quests"）
    pub category: Option<String>,
    /// 分页：偏移量 (从 0 开始)
    pub offset: u32,
    /// 分页：每页大小 (默认 20，最大 50)
    pub limit: u32,
}

/// 整合包作者
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackAuthor {
    pub name: String,
    pub url: Option<String>,
}

/// 整合包摘要信息 (搜索列表使用)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackSummary {
    /// 全局唯一复合 ID，例如 "modrinth:t1tOiUHZ" 或 "curseforge:447101"
    pub id: String,
    pub provider: ModpackProvider,
    /// 平台原始标识符 (数字 ID 或 slug)
    pub raw_id: String,
    pub slug: String,
    pub name: String,
    pub summary: String,
    pub icon_url: Option<String>,
    pub banner_url: Option<String>,
    pub authors: Vec<ModpackAuthor>,
    pub download_count: u64,
    pub follows_count: Option<u64>,
    pub categories: Vec<String>,
    /// 支持的所有 MC 版本列表（从新到旧排重）
    pub game_versions: Vec<String>,
    /// 支持的所有加载器列表
    pub loaders: Vec<ModLoaderType>,
    pub updated_at: String,
}

/// 整合包搜索结果分页集
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackSearchResult {
    pub total: u64,
    pub offset: u32,
    pub limit: u32,
    pub hits: Vec<ModpackSummary>,
}

/// 整合包发布版本渠道
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Release,
    Beta,
    Alpha,
}

/// 服务端包特征与关联状态 (核心推断)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "details", rename_all = "snake_case")]
pub enum ServerPackKind {
    /// 自身即为经过验证的独立成品服务端包
    StandaloneServerPack,
    /// 客户端整合包，但官方平台明确关联了独立配套服务端包文件
    LinkedServerPack {
        companion_file_id: String,
        companion_download_url: Option<String>,
        companion_filename: String,
        companion_size: u64,
    },
    /// 纯 Manifest 客户端包 (包含 manifest.json 或 modrinth.index.json)
    ClientManifestOnly {
        mod_count: usize,
        has_loader_installer: bool,
    },
    /// 结构未知，需要解压后由特征引擎深度扫描
    HeuristicRequired,
}

/// 版本内单个可下载资源的角色
///
/// - `server`：平台显式标记或明确关联的服务端资源（不按文件名推断）。
///   注意：该字段仅声明“平台将其标记为服务端资源”，**不保证**其为可直接启动的服务端包
///   （例如 CurseForge 上被标记 `isServerPack=true` 的文件实际可能是 PrismLauncher 客户端包）。
///   是否可自动开服必须由安装流程解压检查后判定，本层不做保证、不自动启动。
/// - `default`：该版本的默认/主文件（客户端整合包本体）
/// - `additional`：同一版本下的其余附加文件
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionResourceRole {
    Server,
    #[default]
    Default,
    Additional,
}

/// 版本内单个可下载资源（直接映射平台原始文件字段，缺失即 null，不伪造 name/size/url）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VersionResource {
    /// 平台文件 ID（CurseForge fileId / Modrinth file id）
    pub file_id: String,
    pub filename: String,
    /// 文件大小（字节），平台未返回时为 null
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// 实际下载直链，缺失或被平台禁止分发时为 null
    #[serde(default)]
    pub download_url: Option<String>,
    /// 校验和列表（算法名 -> 哈希值，如 sha1, sha512, md5）
    #[serde(default)]
    pub hashes: HashMap<String, String>,
    /// 资源角色：server / default / additional
    pub role: VersionResourceRole,
    /// 是否为平台标记的默认/主文件
    #[serde(default)]
    pub primary: bool,
    /// 是否为平台显式标记的服务端资源（如 CurseForge isServerPack / serverPackFileId）。
    /// 仅代表平台声明，不保证其为可直接启动的服务端包；禁止按名称推断。
    #[serde(default)]
    pub is_server_pack: bool,
    /// 是否为该版本推荐安装的资源（存在关联服务端包时指向服务端包）
    #[serde(default)]
    pub recommended: bool,
    /// 平台原始文件类型（如 Modrinth file_type），缺失时为 null
    #[serde(default)]
    pub file_type: Option<String>,
    /// 平台原始发布渠道（release / beta / alpha），缺失时为 null
    #[serde(default)]
    pub channel: Option<String>,
    /// 上传/发布时间（RFC3339），缺失时为 null
    #[serde(default)]
    pub upload_date: Option<String>,
    /// 平台下载次数，缺失时为 null
    #[serde(default)]
    pub download_count: Option<u64>,
    /// 是否被作者或平台禁止第三方程序直链下载
    #[serde(default)]
    pub is_download_restricted: bool,
}

/// 整合包实体文件元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackFile {
    pub file_id: String,
    pub filename: String,
    pub size_bytes: u64,
    pub download_url: Option<String>,
    /// 是否被作者或平台禁止第三方程序直链下载
    pub is_download_restricted: bool,
    /// 校验和列表 (算法名 -> 哈希值，如 sha1, sha512, md5)
    pub hashes: HashMap<String, String>,
    /// 该文件对应的服务端包适配特征
    pub server_pack_kind: ServerPackKind,
}

/// 版本摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModpackVersionSummary {
    pub version_id: String,
    pub version_name: String,
    pub version_number: String,
    pub channel: ReleaseChannel,
    pub game_versions: Vec<String>,
    pub loaders: Vec<ModLoaderType>,
    pub published_at: String,
    pub download_count: u64,
    /// 关联的主文件（向后兼容，保留；推荐资源以 resources 为准）
    pub primary_file: ModpackFile,
    /// 该版本实际可下载资源清单（含平台明确关联的服务端包），缺失时为空数组
    #[serde(default)]
    pub resources: Vec<VersionResource>,
}

/// 整合包完整详情元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackDetail {
    #[serde(flatten)]
    pub summary: ModpackSummary,
    /// Markdown 格式的长篇富文本说明与玩法介绍
    pub description_markdown: String,
    pub website_url: Option<String>,
    pub wiki_url: Option<String>,
    pub issues_url: Option<String>,
    pub source_url: Option<String>,
    /// 客户端需求状态 (required / optional / unsupported)
    pub client_side: String,
    /// 服务端需求状态 (required / optional / unsupported)
    pub server_side: String,
    /// 最新发布的版本列表
    pub versions: Vec<ModpackVersionSummary>,
}
