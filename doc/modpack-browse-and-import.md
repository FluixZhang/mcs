# 整合包浏览与导入模块设计 (Modpack Browser & Ingestion)

状态：技术方案、数据结构与核心 Fetcher 实现并存。`mcs-backend/src/fetcher/{client,modrinth,curseforge}.rs` 与 `src/modpack/types.rs` 已提供统一拉取门面、平台适配及元数据类型；`verify-fetcher` 是验证入口。本文平台调研与历史实测不代表所有包/版本可安装；整合包检索/选择仍未接入当前 HTTP 路由和 Web 原型。接口字段与限制应以实际 API 响应及代码处理为准，下载授权与服务端兼容性必须逐包确认。

---

## 1. 目标与定位

整合包浏览与导入是 MCS 自动化开服链条的第一环。它的核心职责是：
1. **聚合检索与多维筛选**：向上层与未来前端提供统一的、跨源的整合包搜索接口（支持 Modrinth 与 CurseForge）。
2. **元数据完整抽象 (Normalization)**：抹平两大平台的接口差异、ID 差异、文件格式差异，产出**结构化、自包含、可序列化的整合包元数据对象**。
3. **精准感知服务端可用性**：在浏览和选择版本阶段，就能准确识别出当前文件是：
   - 官方成品服务端包（Standalone Server Pack）
   - 配套服务端文件（Linked Server Pack，由 CurseForge `serverPackFileId` 明确关联）
   - 纯客户端 Manifest（Modrinth `.mrpack` 或 CurseForge `manifest.json`）
   - 下载受限文件（需提示管理员手动补齐）
4. **为后续流水线输出标准制品定义 (InstallPlan / ArtifactSpec)**：下游模块（下载引擎、无头安装器、依赖分析器）直接基于统一的元数据启动任务，无需关心数据来源于哪个平台。

---

## 2. 外部平台 API 调研结论

### 2.1 Modrinth API (v2)

- **接口端点**：`https://api.modrinth.com/v2`
- **认证机制**：公开只读接口**无须 API Key**，但需在 `User-Agent` 中声明客户端信息（如 `User-Agent: mcs-platform/0.1.0`）。
- **项目类型**：`project_type=modpack`
- **检索端点**：
  `GET /v2/search?query={keyword}&facets=[["project_type:modpack"],["categories:{loader}"],["versions:{mc_version}"]]&index={sort}&offset={offset}&limit={limit}`
  - 支持多重组合 facet 过滤（MC 版本、Loader 类型、分类标签）。
  - 支持按相关性（relevance）、下载量（downloads）、关注度（follows）、最新发布（newest）、最后更新（updated）排序。
- **项目详情**：`GET /v2/project/{id|slug}`
- **版本列表**：`GET /v2/project/{id|slug}/version`
- **文件格式**：主文件为 `.mrpack`（ZIP 格式，内部根目录包含 `modrinth.index.json` 及 `overrides/`）。
  - `modrinth.index.json` 包含依赖的 Minecraft/Loader 版本、所有模组文件的直链、哈希校验（sha1/sha512）与环境侧声明（`env.server = "required" | "optional" | "unsupported"`）。
  - 无版权下载限制问题，Modrinth CDN 所有文件均允许合法直链高速下载。

### 2.2 CurseForge API (v1)

- **接口端点**：`https://api.curseforge.com/v1`
- **认证机制**：需携带 HTTP 头 `x-api-key: {CF_API_KEY}`（支持通过环境变量 `CURSEFORGE_API_KEY` 或用户配置提供）。
- **游戏标识**：Minecraft `gameId = 432`，整合包大类 `classId = 4471`。
- **检索端点**：
  `GET /v1/mods/search?gameId=432&classId=4471&searchFilter={keyword}&gameVersion={mc_version}&modLoaderType={loader_code}&sortField={sort_code}&index={offset}&pageSize={limit}`
  - `modLoaderType`: 0=Any, 1=Forge, 4=Fabric, 6=NeoForge, 5=Quilt。
  - `sortField`: 1=Featured, 2=Popularity, 6=TotalDownloads, 3=Updated, 4=Name。
- **项目详情**：`GET /v1/mods/{modId}`
- **文件列表**：`GET /v1/mods/{modId}/files`
- **关键突破点（服务端包自动关联）**：
  CurseForge File 对象包含极其重要的 `serverPackFileId` 字段：
  - 当用户在客户端看到某个版本（如 `ATM9-0.2.55.zip`，fileId 为 `1001`）时，作者若同时上传了开服专用的服务端压缩包，`serverPackFileId` 会直接返回对应文件的 ID（例如 `1002`）。
  - MCS 导入引擎可直接通过 `GET /v1/mods/{modId}/files/{serverPackFileId}` 精准锁定并优先下载官方开服包，避免人工到处寻找服务端下载链接！
- **下载受限处理（Opt-out）**：
  - 部分作者设置了 `allowModDistribution = false`，导致 `downloadUrl` 为 `null`。
  - 遇到此类文件，元数据将其标记为 `is_download_restricted = true`，进入 `WaitingForUser` 状态，安全透明地指引用户上传该特定文件，不搞不合规的页面爬虫。

---

## 3. 统一领域模型设计 (Domain Models)

在 `mcs-backend` 中，使用强类型 Rust 结构体表达完整元信息：

### 3.1 平台提供者与过滤条件

```rust
use serde::{Deserialize, Serialize};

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
```

### 3.2 整合包核心元数据 (ModpackMetadata)

```rust
/// 整合包摘要信息 (搜索列表使用)
#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// 整合包作者
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackAuthor {
    pub name: String,
    pub url: Option<String>,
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
```

### 3.3 版本与文件关联数据结构 (Version & File Resolution)

```rust
/// 整合包发布版本渠道
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseChannel {
    Release,
    Beta,
    Alpha,
}

/// 版本摘要
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackVersionSummary {
    pub version_id: String,
    pub version_name: String,
    pub version_number: String,
    pub channel: ReleaseChannel,
    pub game_versions: Vec<String>,
    pub loaders: Vec<ModLoaderType>,
    pub published_at: String,
    pub download_count: u64,
    /// 关联的主文件
    pub primary_file: ModpackFile,
}

/// 服务端包特征与关联状态 (核心推断)
#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// 整合包实体文件元数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackFile {
    pub file_id: String,
    pub filename: String,
    pub size_bytes: u64,
    pub download_url: Option<String>,
    /// 是否被作者或平台禁止第三方程序直链下载
    pub is_download_restricted: bool,
    /// 校验和列表 (算法名 -> 哈希值，如 sha1, sha512, md5)
    pub hashes: std::collections::HashMap<String, String>,
    /// 该文件对应的服务端包适配特征
    pub server_pack_kind: ServerPackKind,
}
```

---

## 4. 查询与导入流程 (Sequence Flow)

```text
[管理员/API] 
      │ 1. 提交搜索条件 (ModpackSearchQuery: keyword="create", loader=NeoForge, mc="1.20.4")
      ▼
[ModpackService] 
      │ 2. 分流并发请求 (Tokio Join)
      ├───> ModrinthClient: GET /v2/search?query=...
      └───> CurseForgeClient: GET /v1/mods/search?... (需 API Key)
      │ 3. 聚合结果、标准化清洗、按排序合并排重
      ▼
[返回规范化 ModpackSearchResult] (包含总条数、页码与统一 ModpackSummary 列表)
      │
      │ 4. 选定特定整合包，获取完整版本列表 (GET /api/modpacks/{id}/versions)
      ▼
[版本解析与服务端包探针 (ServerPack Inspector)]
      │ 5. 分析目标版本文件：
      │    - 若存在 serverPackFileId：标为 LinkedServerPack（推荐自动采用此服务端包）
      │    - 若为 .mrpack：提取 index.json 判定服务端适配能力
      │    - 若 download_url 为空：标为下载受限，准备补齐指引
      ▼
[生成标准导入工单 (ImportJobPlan)]
      │ 6. 生成包含目标文件直链、校验和、安装环境建议的不可变快照
      ▼
移交异步任务队列 (JobRunner) 执行持久化下载与解压流水线
```

---

## 5. 异常与边界防御

1. **API 限流与退避 (Rate Limiting)**：
   - Modrinth 限制通常较为宽松，CurseForge 存在速率限制；客户端应集成简单的令牌桶/有界并发信号量（`tokio::sync::Semaphore`）。
2. **直链失效与 Opt-out 优雅降级**：
   - 绝不因单个 mod 无法下载导致整个任务崩溃挂死；下载器在遇到 403/Opt-out 时，将缺失清单记录在 Job 状态中并转为 `WaitingForUser`，用户可一键拖拽补齐单个缺失的 `.jar` 并继续流水线。
3. **版本号混乱与别名兼容**：
   - 部分整合包在 `game_versions` 中同时标注了 `1.20`、`1.20.1`、`1.20.4`。模型以语义化版本标准清洗，确保过滤时精确匹配小版本。
4. **安全性防御**：
   - 抓取外部 URL 时，严防 SSRF（只允许请求合法的 Modrinth CDN `cdn.modrinth.com` 与 CurseForge 官方边缘节点 `mediafilez.forgecdn.net`）。
   - 下载的压缩包执行校验和校验，解压阶段严格实施路径穿越检查（ZipSlip 防御）。
