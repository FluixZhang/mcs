# JVM 管理组件设计与评估 (JVM Runtime Manager)

状态：设计与核心实现并存。`mcs-backend/src/jvm/` 已有 `JvmManager`、探测器、规则引擎、发布信息提供器、下载器与内存存储，`src/bin/verify_jvm.rs` 提供独立验证入口。尚未完整接入 Web/API 或持久运行时注册表；下文涉及 UI、全版本兼容与自动自愈的描述是设计目标，应按精确 MC/Loader/模组组合验证，不能由推荐规则推导为所有版本均已实测。

---

## 1. 为什么 Install 组件强依赖 JVM 管理？

Minecraft 服务端及模组安装器对 Java 版本有严格的硬性要求：
- **Minecraft < 1.17**：强要求 **Java 8**（部分 1.16 可用 11）。
- **Minecraft 1.17**：引入 **Java 16**。
- **Minecraft 1.18 ~ 1.20.4**：强要求 **Java 17**。
- **Minecraft >= 1.20.5 (含 1.21+)**：强要求 **Java 21**。

在自动化开服流水线中：
1. **安装阶段**：NeoForge/Forge 的 `--installServer` 无头安装器本身就是 Java 程序，如果使用错误版本（如用 Java 8 跑 1.20.4 的安装器，或用 Java 17 跑 1.21.1 的安装器），会在第一步就报 `UnsupportedClassVersionError` 并退出。
2. **运行阶段**：生成的 `LaunchSpec` 必须携带明确、绝对路径的 `java` 可执行文件（如 `/data/runtimes/java/temurin-17/bin/java`），而不能依赖容器全局未知的 `java`。
3. **缺失自愈**：当扫描到的本地 Java 都不满足目标版本时，能够**自动从可信源（如 Adoptium / Temurin）异步下载并解压对应的 JDK 运行时**，然后再交给 Install 组件使用。

---

## 2. 推断规则抽象引擎 (JvmRuleEngine)

推断规则**不硬编码**在代码分支中，而是抽象为可插拔、可替换的规则策略接口：

### 2.1 规则输出模型 (`JvmRequirement`)

```rust
/// 对目标环境的 Java 要求规约
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmRequirement {
    /// 官方标准/推荐的主版本 (如 17)
    pub recommended_major: u32,
    /// 严格允许的最低主版本 (如 17)
    pub min_major: u32,
    /// 严格允许的最高主版本 (若存在上限，如 1.12.2 的 Forge 强限制最高 Java 8)
    pub max_major: Option<u32>,
    /// 是否允许比推荐版本更高但在 max_major 范围内的版本兼容运行
    pub allow_higher_compatible: bool,
    /// 明确禁止的 Java 版本列表 (如某些已知存在严重 Bug 的小版本)
    pub blacklisted_versions: Vec<String>,
    /// 决策规则说明与警告提示
    pub explanation: String,
}
```

### 2.2 规则引擎特征抽象 (`JvmRuleEngine`)

```rust
use async_trait::async_trait;

#[async_trait]
pub trait JvmRuleEngine: Send + Sync {
    /// 根据游戏版本与加载器推断 Java 要求
    fn resolve_requirement(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmRequirement, JvmError>;
}
```

### 2.3 默认全局实现 (`DefaultJvmRuleEngine`) 与测试替换

1. **默认全局实现 (`DefaultJvmRuleEngine`)**：
   - 规则表清晰可配，支持原版、Paper、Forge、NeoForge、Fabric 的标准演进规则；
   - 包含旧版 Forge 8 限制规则与 1.20.5+ 强制 21 规则。
2. **Mock 规则引擎 (`MockJvmRuleEngine`)**：
   - 测试时可动态注入自定义规则（如强制要求 Java 22、设定特定禁止名单、模拟未知 MC 版本），用于完备测试上层决策分支。

---

## 3. JVM 托管下载与解压体系 (Managed JVM Runtimes)

当本地不存在匹配的 Java 时，由该子系统接管完成下载、校验、解压、提权与自检。

### 3.1 架构与流程

```text
[JvmManager] 触发自动下载 (Java 17, x86_64, Linux)
      │
      ▼
 1. [ReleaseProvider] 查询发布元数据 (查询 Adoptium API 获取直链与官方 SHA256)
      │
      ▼
 2. [Downloader] 异步分块流式下载至临时 Staging 文件，实时广播进度 (0% ~ 100%)
      │
      ▼
 3. [IntegrityChecker] 流式计算 SHA-256 并逐字节比对，不匹配立即熔断清理
      │
      ▼
 4. [Extractor] 解压 tar.gz 到隔离目录 `/data/runtimes/java/temurin-17-x64/`
      │
      ▼
 5. [PermissionFixer] 递归确保 `bin/java` 等所有可执行二进制具备 `0755` 权限
      │
      ▼
 6. [ProbeSelfCheck] 使用 `JvmProbe` 执行 `bin/java -version` 进行端到端自检
      │
      ▼
 7. [StoreRegister] 注册到 `JvmStore` (标注 source=Managed)，返回可用 `JvmRuntime`
```

### 3.2 核心抽象接口

1. **`JvmReleaseProvider` (远程发布版本索引抽象)**：
   ```rust
   #[derive(Debug, Clone, Serialize, Deserialize)]
   pub struct JvmRemoteAsset {
       pub vendor: JvmVendor,
       pub major_version: u32,
       pub full_version: String,
       pub os: String,           // "linux"
       pub architecture: String, // "x64", "aarch64"
       pub download_url: String,
       pub checksum_sha256: String,
       pub file_size: u64,
   }

   #[async_trait]
   pub trait JvmReleaseProvider: Send + Sync {
       /// 查询指定主版本、操作系统和架构的可下载二进制包
       async fn query_release(
           &self,
           major_version: u32,
           arch: &str,
       ) -> Result<JvmRemoteAsset, JvmError>;
   }
   ```
   - 生产实现：**`AdoptiumReleaseProvider`**（对接官方免费稳定的 Adoptium API v3）。
   - 测试实现：**`MockReleaseProvider`**（返回本地受控的假包或固定直链）。

2. **`JvmDownloader` (下载与解压管道抽象)**：
   ```rust
   #[derive(Debug, Clone)]
   pub struct DownloadProgress {
       pub downloaded_bytes: u64,
       pub total_bytes: u64,
       pub percent: f32,
   }

   #[async_trait]
   pub trait JvmDownloader: Send + Sync {
       /// 异步执行下载并解压到指定目标目录，通过通道或回调通知进度
       async fn download_and_extract(
           &self,
           asset: &JvmRemoteAsset,
           target_dir: &Path,
           progress_tx: Option<tokio::sync::mpsc::Sender<DownloadProgress>>,
       ) -> Result<PathBuf, JvmError>; // 返回最终生成的 bin/java 路径
   }
   ```
   - 生产实现：基于 `reqwest` 流式下载 + `sha2` 计算 + `flate2::read::GzDecoder` + `tar::Archive`。
   - 测试实现：**`MockJvmDownloader`**（模拟高仿真进度通知、模拟解压假可执行脚本、模拟 SHA256 校验失败等异常分支，**单测完全无需连外网**）。

---

## 4. 状态持久化与探测抽象 (JvmStore & JvmProbe)

```rust
#[async_trait]
pub trait JvmStore: Send + Sync {
    async fn list_all(&self) -> Result<Vec<JvmRuntime>, JvmError>;
    async fn get_by_id(&self, id: &str) -> Result<Option<JvmRuntime>, JvmError>;
    async fn save(&self, jvm: &JvmRuntime) -> Result<(), JvmError>;
    async fn remove(&self, id: &str) -> Result<(), JvmError>;
}

#[async_trait]
pub trait JvmProbe: Send + Sync {
    /// 执行探针检测，提取原始输出并解析为 JvmRuntime 结构
    async fn probe(&self, java_bin: &Path) -> Result<JvmRuntime, JvmError>;
}
```

- **`InMemoryJvmStore`**：单测零 IO、零依赖。
- **`MockProbe`**：预设 OpenJDK 8/17/21、Oracle、GraalVM 输出样例，覆盖复杂厂商的正则解析。

---

## 5. 统一输入输出接口 (`JvmManager`)

上层组件（`InstallService` / `Supervisor`）只调用 `JvmManager` 的高层方法：

```rust
impl JvmManager {
    /// 1. 获取所有已知可用 Java (扫描系统 + 托管已下载)
    pub async fn list_runtimes(&self) -> Result<Vec<JvmRuntime>, JvmError>;

    /// 2. 为目标 Minecraft 版本匹配最佳可用 Java
    pub async fn resolve_for_mc(
        &self,
        mc_version: &str,
        loader: Option<ModLoaderType>,
    ) -> Result<JvmRuntime, JvmError>;

    /// 3. 当缺少所需版本时，显式或自动按需触发下载托管 Java
    pub async fn ensure_version(
        &self,
        major_version: u32,
        progress_tx: Option<tokio::sync::mpsc::Sender<DownloadProgress>>,
    ) -> Result<JvmRuntime, JvmError>;
}
```

这样，`InstallService` 启动前只需调用一行：
```rust
let jvm = jvm_manager.resolve_or_download(mc_version, loader).await?;
// 获取到确定的 jvm.java_path，再去运行安装器或生成 LaunchSpec！
```


---

## 6. 端到端命令行真实验证工具 (`verify-jvm`)

为了满足实战中**端到端真实测试网络、Adoptium API、真实流式下载、SHA-256 校验和校验、真实解压与探针自检**的要求，同时**避免日常 `cargo test` 或主程序构建受大文件下载拖累**，在 `src/bin/verify_jvm.rs` 提供了独立的专用验证工具：

```bash
# 1. 真实查询 Adoptium API 元数据 (验证网络与版本解析)
cargo run --bin verify-jvm -- --query 17

# 2. 真实探测指定的本地 Java 二进制并提取完整元数据
cargo run --bin verify-jvm -- --probe /usr/bin/java

# 3. 真实端到端下载、解压、权限赋予与执行自检 (完成后自动安全清理临时目录)
cargo run --bin verify-jvm -- --download 17

# 4. 真实下载并持久保留在指定目录
cargo run --bin verify-jvm -- --download 21 --keep --dir "$(mktemp -d)/runtimes/java"
```

### 生产构建与日常开发解耦

- `Cargo.toml` 显式划分了 `[[bin]]`：主程序为 `mcs-backend`，验证工具为 `verify-jvm`。
- 日常 `cargo test`：纯内存执行 7 项单元测试（0.00 秒完成），零网络零磁盘 IO。
- 生产打镜像：只针对主程序构建 `cargo build --release --bin mcs-backend`，绝不浪费时间与带宽下载大体积 JDK。
- 运维与调试：随时可通过 `cargo run --bin verify-jvm -- ...` 验证目标主机网络及 Java 兼容性。
