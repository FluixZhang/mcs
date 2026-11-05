# ModpackFetcher 缓存层架构设计 (Artifact & Metadata Cache Layer)

状态：缓存目标设计与部分实现并存。当前门面为 `mcs-backend/src/fetcher/client.rs` 的 `UnifiedArtifactFetcher`（兼容别名 `ReqwestModpackFetcher`），`cache.rs` 已有内存缓存、磁盘 CAS 与硬链接/复制交付。本文的 `CachedModpackFetcher`、L1 TTL 元数据缓存、SingleFlight、配额淘汰及自动离线复现仍是设计，不应由存在 CAS 推断为全部落地。下文性能数字是方案预期/示例，不是本仓库基准测试结果。

---

## 1. 为什么必须引入缓存层？

Minecraft 整合包部署具有高度重合与大体积特性：
- **体积庞大且碎片化**：主流大型整合包（如 All the Mods 9、Create: Perfect World、DawnCraft）通常包含 **200 ~ 500 个独立 `.jar` 依赖**，总大小在 600MB ~ 2.5GB 之间。
- **高频重复资产**：
  - 原版 `server.jar`、Paper 构建包、NeoForge 安装器是所有相同版本实例通用的。
  - 大量核心基础模组（如 `JEI`、`Curios API`、`Architectury`、`Create`、`Cloth Config`）在不同整合包或相同整合包的不同版本之间**具有高达 80% ~ 95% 的重合度**。
- **外部 CDN 限流与脆弱性**：CurseForge / Modrinth 均对 API 请求与下载并发有速率限制（Rate Limit）；每次都全量重拉极易触发 429 报错或偶发网络抖动导致任务失败。

**引入缓存层后的收益**：
1. **安装速度提升数十倍**：原本需要 5 ~ 15 分钟的网络拉取，缓存命中后只需 **1 ~ 3 秒**！
2. **节省海量公网带宽**：同一个模组全服只需下载一次，永久复用。
3. **支持断网/离线复现**：相同版本的整合包安装在网络不可用时依然可快速完成。

---

## 2. 双层缓存架构拓扑 (Two-Tier Cache Topology)

采用**装饰器模式 (Decorator Pattern)**，在基础 `ModpackFetcher` 外包装一层透明的 `CachedModpackFetcher`，上层 `InstallService` 完全无感知：

```text
 ┌───────────────────────────────────────────────────────────────────┐
 │                   CachedModpackFetcher (透明代理)                 │
 └─────────────────┬───────────────────────────────┬─────────────────┘
                   │                               │
       1. 查询/拉取元数据              2. 拉取二进制包/模组 JAR
                   ▼                               ▼
      ┌─────────────────────────┐     ┌─────────────────────────────┐
      │   L1: 元数据 TTL 缓存    │     │   L2: CAS 二进制内容寻址缓存 │
      │  (内存 / 短期失效)      │     │  (磁盘持久化 / 不可变复用)   │
      └─────────────────────────┘     └─────────────────────────────┘
                   │                               │
        (若未命中，防击穿流控)         (若未命中，分块下载并落盘)
                   ▼                               ▼
      ┌─────────────────────────────────────────────────────────────┐
      │               底层传输通道 (Reqwest Client)                 │
      │        (Mojang API / PaperMC API / Modrinth / CurseForge)   │
      └─────────────────────────────────────────────────────────────┘
```

### 2.1 L1：元数据 TTL 缓存 (Metadata Cache)
- **缓存对象**：Mojang Version Manifest、Paper Builds 列表、Modrinth Project 详情、CurseForge File 元数据。
- **生命周期**：具有短时 TTL（Time-To-Live）：
  - 官方版本列表：TTL = 60 分钟；
  - Paper 最新构建列表：TTL = 10 分钟；
  - 单个整合包版本详情：TTL = 30 分钟。
- **存储介质**：内存 `RwLock<HashMap<Key, TimedEntry>>`，内存占用极小（< 2MB）。

### 2.2 L2：CAS 二进制制品缓存 (Content-Addressable Storage)
- **缓存对象**：Minecraft `server.jar`、Paper 构建 JAR、第三方模组 `.jar`、整合包 `.mrpack` / `.zip`。
- **寻址方式（基于内容哈希）**：
  在 Minecraft 生态中，只要文件哈希（SHA-1 或 SHA-256）一致，其内容具有**绝对的不可变性 (Immutable)**。
  因此，缓存键统一遵循 CAS 格式：`algo:hash_hex`（如 `sha1:7849fc32ce...` 或 `sha256:8b9b611d...`）。
- **交付策略（阶段性 Hardlink 与最终独立交付隔离）**：
  在 Staging 沙箱装配期间，若缓存目录与工作目录位于同一物理卷，优先使用**硬链接 (Hardlink)** 达到秒级无拷贝组装；
  **但在最终交付至正式实例目录 (`instances/{id}/`) 时，必须强制脱钩转为独立物理副本 (Unlink / Independent Copy)**：
  - **杜绝全局缓存污染 (Cache Poisoning)**：防止用户在实例目录内修改、升级某个 JAR 或修改配置时，因硬链接导致全局 CAS 缓存池中的共享文件被连带污染；
  - **独立自治**：确保每个实例的文件系统生命周期与备份彻底独立。

---

## 3. 磁盘 CAS 目录组织规范

缓存目录严格隔离在 MCS 数据根目录下的 `cache/` 中，采用**双层子目录哈希分桶**防止单个目录下 inode 溢出：

```text
/data/srv/mcs/data/cache/
├── metadata.db                     # 缓存元数据索引与 LRU 追踪库 (SQLite 或 JSON)
├── staging_downloads/              # 下载中未完成校验的临时残卷 (.tmp)
└── artifacts/                      # CAS 二进制存储池
    ├── sha1/
    │   ├── 78/
    │   │   └── 49/
    │   │       └── 7849fc32ce8499...jar
    │   └── a1/
    │       └── b2/
    │           └── a1b2c3d4e5...jar
    └── sha256/
        └── 8b/
            └── 9b/
                └── 8b9b611d917e3dfd...jar
```

---

## 4. 并发防击穿机制 (SingleFlight)

在安装拥有数百个模组的整合包时，流水线通常开启 10 ~ 20 个高并发下载任务。
如果同一个整合包的多个依赖引用了相同的基础库，或者管理员同时创建了 2 个新实例：
- **风暴风险**：20 个并发协程同时发现本地缓存未命中，同时发起对同一个远程 URL 的并发请求，导致带宽浪费和 CDN 封禁。
- **SingleFlight 设计**：
  通过 `tokio::sync::broadcast` 与飞行中的锁表（`in_flight: HashMap<Key, broadcast::Sender<Result<PathBuf, JvmError>>>`）：
  - **第一个协程**发起真实的远程网络下载；
  - **后续相同请求的协程**挂起并订阅广播通道；
  - 第一个下载完成并校验落盘后，通过通道一次性唤醒所有等待者，直接复用已下载好的本地文件！

---

## 5. 容量配额与 LRU 自动淘汰策略 (Eviction Policy)

缓存不能无限膨胀耗尽服务器磁盘空间，引入**有界配额与自适应淘汰机制**：

### 5.1 策略规则
- **最大容量配额 (`max_cache_size_bytes`)**：默认上限例如 20 GB（可在面板设置中自定义）。
- **高低水位线 (High/Low Watermark)**：
  - 当缓存总占用达到 **90%**（高水位线）时，触发后台异步修剪任务；
  - 按照 **LRU (Least Recently Used，最近最少访问时间)** 顺序逐个清理旧资产，直至容量回落至 **70%**（低水位线）。
- **保留保护标记 (`pinned`)**：
  - 管理员或系统可标记“核心锁定包”（如当前正在运行的实例所使用的核心 `server.jar`），带有 `pinned: true` 的制品永不被自动清理。

### 5.2 损坏自愈 (Self-Healing)
- 当从 CAS 缓存池读取文件交付给安装流水线时，进行极低开销的**流式哈希校验**；
- 若检测出磁盘坏道或被意外篡改导致哈希不匹配，系统自动清理该损坏缓存条目，并安全降级重新发起远程网络拉取，确保给到实例的文件 100% 完好。

---

## 6. 核心抽象与接口定义 (Rust Contracts)

### 6.1 缓存存储特征抽象 (`ArtifactCacheStore`)

```rust
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use crate::jvm::JvmError;

/// 缓存元数据记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: String,             // 如 "sha1:7849fc32..."
    pub file_size: u64,
    pub original_filename: String,
    pub created_at: String,
    pub last_accessed_at: String,
    pub access_count: u64,
    pub is_pinned: bool,
}

#[async_trait]
pub trait ArtifactCacheStore: Send + Sync {
    /// 检查指定哈希键的资产是否在本地缓存中命中
    async fn get(&self, key: &str) -> Result<Option<PathBuf>, JvmError>;

    /// 将临时下载好的制品以原子方式提交到 CAS 缓存池中
    async fn put(
        &self,
        key: &str,
        temp_file: &Path,
        original_filename: &str,
    ) -> Result<PathBuf, JvmError>;

    /// 标记更新访问时间与命中计数
    async fn touch(&self, key: &str) -> Result<(), JvmError>;

    /// 获取当前缓存总占用大小 (字节)
    async fn current_size(&self) -> Result<u64, JvmError>;

    /// 执行 LRU 淘汰修剪至指定目标配额
    async fn prune_to_size(&self, target_size_bytes: u64) -> Result<u64, JvmError>;
}
```

### 6.2 交付动作抽象 (`ArtifactDelivery`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStrategy {
    /// 优先硬链接，失败自动回退为快速复制
    HardlinkWithCopyFallback,
    /// 严格强制复制 (用于确保实例拥有独立物理副本)
    Copy,
}

impl ArtifactDelivery {
    /// 将缓存中的文件交付到目标目录
    pub async fn deliver(
        source_cached_file: &Path,
        destination_path: &Path,
        strategy: DeliveryStrategy,
    ) -> Result<(), std::io::Error> {
        if strategy == DeliveryStrategy::HardlinkWithCopyFallback {
            if let Ok(_) = std::fs::hard_link(source_cached_file, destination_path) {
                return Ok(());
            }
        }
        // 回退复制
        tokio::fs::copy(source_cached_file, destination_path).await?;
        Ok(())
    }
}
```

---

## 7. 纯内存与独立测试设计 (Testability)

为了完全满足“**可在零外网、零磁盘污染下进行独立测试**”的要求：

1. **`InMemoryArtifactCache` (纯内存测试实现)**：
   - 内部维护 `Arc<RwLock<HashMap<String, (Vec<u8>, CacheEntry)>>>`；
   - 单元测试可在内存中验证：缓存命中、未命中流转、SingleFlight 并发去重、LRU 水位线淘汰。
2. **`DiskCasArtifactCache` (真实磁盘单测)**：
   - 使用 `tempfile::TempDir` 模拟文件系统，验证哈希分桶路径正确性、硬链接降级与损坏文件自愈。

---

## 8. 总结

引入该缓存层后，MCS 整合包安装引擎将从传统的“每次都重新下全套模组”跃升为**具备类似 Docker 镜像层复用能力的内容寻址开服系统**。
它与前面设计的 `InstallService` 和 `JvmManager` 形成完美的正交组合：
- `JvmManager`：保障运行与安装环境（Java 8/16/17/21）就绪；
- `CachedModpackFetcher`：保障安装资产与模组（JAR/MRPACK/ZIP）极速就绪；
- `InstallService`：在沙箱中专注完成装配与参数生成。
