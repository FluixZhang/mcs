# 整合包与服务端安装组件设计 (Server & Modpack Installation Engine)

状态：技术方案与架构详细设计阶段；为自动化开服与实例准备的核心基石。本组件全面依赖已实现的 **`JvmManager`** 组件。

---

## 1. 目标与设计原则

整合包与服务端安装组件负责将**抽象的安装请求**转化为**磁盘上完整就绪、可被 Supervisor 直接接管运行的服务器实例**。

### 核心支持目标：
1. **原版服务端 (Vanilla)**：支持全版本官方 `server.jar` 自动获取、校验与初始化。
2. **Paper 服务端**：对接 PaperMC API v2，支持指定版本与构建号（或最新稳定构建）的纯净开服。
3. **NeoForge 独立服务端**：支持官方 Maven 无头安装（`--installServer`）与启动脚本参数提取。
4. **Modrinth 整合包 (`.mrpack`)**：标准规范解析、严格依据 `env.server` 过滤客户端专属 Mod、并发下载补全、`overrides` 覆盖、Loader 无头安装。
5. **CurseForge 整合包**：
   - 官方成品服务端包（Standalone Server Pack）自动识别与环境准备；
   - 客户端 Manifest 包（`manifest.json`）自动依赖补全与 Loader 安装；
   - 尊重作者授权限制（Opt-out），对受限文件提供友好的用户补全入口。

### 四大架构原则：
- **强类型与确定性输出**：最终输出标准化的 `LaunchSpec`（包含绝对路径 java 二进制、确切参数数组、工作目录、环境变量），彻底摒弃对黑盒 `run.sh` / `start.bat` 的任意执行。
- **Staging 沙箱事务隔离**：整个安装流程在隔离的临时目录完成，成功才提交至目标目录；失败自动回滚清理，绝不污染现有实例世界。
- **可测试性优先**：全链路外部依赖（下载、外部进程、持久化存储）完全接口抽象，支持纯内存测试套件在 0 秒内模拟各种成功与失败分支。
- **清晰细粒度日志与进度流**：每个阶段广播结构化进度（0% ~ 100%）、子步骤名称与详细日志，便于 Web 终端实时展示与事后诊断。

---

## 2. 组件依赖拓扑与系统边界

```text
 ┌────────────────────────────────────────────────────────────────────────┐
 │                         InstallService                                 │
 │  (协调流水线编排、分流路由器、事务提交、生成统一 LaunchSpec)            │
 └───────┬──────────────┬──────────────┬──────────────┬──────────────┬────┘
         │              │              │              │              │
         ▼              ▼              ▼              ▼              ▼
 ┌──────────────┐┌──────────────┐┌──────────────┐┌──────────────┐┌──────────────┐
 │  JvmManager  ││ InstallStore ││ModpackFetcher││ArchiveEngine ││ProcessRunner │
 └──────────────┘└──────────────┘└──────────────┘└──────────────┘└──────────────┘
         │              │              │              │              │
    (已就绪组件)   (状态与日志)   (网络与缓存)   (解压与过滤)   (执行安装器)
    提供匹配Java   - InMemory     - Reqwest      - Zip/Mrpack   - Tokioprocess
    及自动下载     - Sqlite       - Mock         - ZipSlip防护  - MockRunner
```

### 依赖关系说明：
- **`JvmManager` (强依赖)**：在执行安装器前（如 NeoForge `--installServer`）及生成 `LaunchSpec` 时，调用 `jvm_manager.resolve_or_ensure(mc_version, loader)`，获取确定可用的 `java` 路径（若本地缺失则自动拉取托管版本）。
- **`InstallStore` (状态持久化抽象)**：记录安装工单 `InstallJob`、阶段跃迁与实时日志流。
- **`ModpackFetcher` (外部网络抽象)**：负责下载 Mojang manifest、Paper API、Modrinth `.mrpack`、CurseForge 整合包及单个 `.jar` 依赖。
- **`ArchiveEngine` (解压与文件系统抽象)**：负责 ZIP 格式解压，强制校验解压路径防止 ZipSlip 穿越攻击，并处理 `overrides/` 覆盖。
- **`ProcessRunner` (子进程执行抽象)**：负责调用 `java -jar <installer>.jar --installServer` 执行无头安装并捕获全部 stdout/stderr。

---

## 3. 输入与输出模型 (Data Contracts)

### 3.1 输入：安装工单请求 (`InstallRequest`)

```rust
use std::path::PathBuf;
use crate::modpack::ModLoaderType;

/// 整合包与服务端安装总请求
#[derive(Debug, Clone)]
pub struct InstallRequest {
    /// 目标实例唯一标识 (如 "instance-s1")
    pub instance_id: String,
    /// 实例显示名称 (如 "NeoForge 1.20.4 生存一服")
    pub instance_name: String,
    /// 目标最终安装路径 (如 "/data/srv/mcs/data/instances/s1")
    pub target_dir: PathBuf,
    /// 安装目标与来源规约
    pub target: InstallTarget,
    /// 安装运行策略选项
    pub options: InstallOptions,
}

/// 安装目标类型与来源规约
#[derive(Debug, Clone)]
pub enum InstallTarget {
    /// 1. 原版纯净服务端
    Vanilla {
        mc_version: String,
    },
    /// 2. PaperMC 插件服务端
    Paper {
        mc_version: String,
        /// 可选指定特定构建号，若为 None 则自动获取最新稳定构建
        build: Option<u32>,
    },
    /// 3. 模组服务端 (NeoForge / Forge / Fabric)
    Modded {
        mc_version: String,
        loader: ModLoaderType,
        loader_version: Option<String>,
        source: InstallSource,
    },
}

/// 模组来源分类
#[derive(Debug, Clone)]
pub enum InstallSource {
    /// 仅安装纯净 Loader 运行时环境 (无第三方整合包)
    PureLoader,
    /// Modrinth 整合包源
    Modrinth {
        project_id: String,
        version_id: String,
    },
    /// CurseForge 整合包源
    CurseForge {
        project_id: u32,
        file_id: u32,
    },
    /// 本地已上传的文件 (zip 或 mrpack)
    LocalArchive {
        archive_path: PathBuf,
    },
}

/// 安装策略配置选项
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// 是否在安装完成后自动同意 EULA 并写入 eula=true
    pub agree_eula: bool,
    /// 预设分配的 JVM 堆内存限制 (例如 "-Xmx6G")
    pub max_memory_mb: Option<u32>,
    /// 模组文件批量下载的最大并发数 (默认 10)
    pub download_concurrency: usize,
    /// 若目标目录已存在非空文件，是否允许覆盖清理
    pub force_overwrite: bool,
}
```

### 3.2 输出：安装成果与标准启动规约 (`InstallResult`)

```rust
use std::collections::HashMap;

/// 安装结果输出
#[derive(Debug, Clone)]
pub struct InstallResult {
    pub instance_id: String,
    /// 标准化生成且经过验证的启动规约 (用于交付 Supervisor)
    pub launch_spec: LaunchSpec,
    /// 安装收据清单 (记录所有安装的文件哈希、MC版本、Loader版本，用于审计与升级对比)
    pub receipt: InstallReceipt,
    /// 过程诊断与非致命告警 (例如：自动剔除了 3 个客户端专属 Mod、部分 Mod 需手动补齐等)
    pub warnings: Vec<String>,
}

/// 标准启动规约 (零黑盒 shell 脚本依赖)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchSpec {
    /// 工作目录 (绝对路径)
    pub working_dir: PathBuf,
    /// 匹配解析出的准确 Java 可执行文件 (绝对路径)
    pub java_path: PathBuf,
    /// 最终切分好的 JVM 启动参数数组
    pub jvm_args: Vec<String>,
    /// 环境变量注入
    pub env: HashMap<String, String>,
}

/// 安装制品收据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallReceipt {
    pub instance_id: String,
    pub mc_version: String,
    pub loader: Option<ModLoaderType>,
    pub loader_version: Option<String>,
    pub installed_files_count: usize,
    pub total_size_bytes: u64,
    pub installed_at: String,
}
```

---

## 4. 状态机模型与生命周期 (State Machine)

安装属于典型的**有界、多阶段、可取消、支持断点重试的长任务**。

### 4.1 阶段状态枚举 (`InstallStage`)

```text
 ┌─────────────┐
 │   Queued    │ 0%: 任务已入队，等待资源调度
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │  Resolving  │ 10%: 解析目标版本、依赖 Loader 与匹配 JVM 环境
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │ Downloading │ 30%: 下载核心服务端 JAR 或整合包主压缩包
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │  Unpacking  │ 50%: 在 Staging 隔离沙箱中安全解压并检验 ZipSlip
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │FetchingMods │ 70%: 针对 Manifest/Index 包，并发下载补齐服务端依赖 Mod
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │ExecInstaller│ 85%: 针对 NeoForge/Forge，执行外部 --installServer 无头安装
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │ Configuring │ 95%: 写入 EULA、整合 overrides 覆盖、生成 LaunchSpec
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │ Finalizing  │ 99%: 事务提交：将 Staging 成果原子移入目标实例目录
 └──────┬──────┘
        │
        ▼
 ┌─────────────┐
 │  Succeeded  │ 100%: 成功就绪，交付 Supervisor
 └─────────────┘
```

### 4.2 异常与特殊终态：
- **`Failed`**：任何一步致命错误（如网络断开重试耗尽、SHA 校验失败、安装器非零退出），触发回滚并记录错误日志。
- **`WaitingForUser`**：遇到作者关闭第三方下载分发的 Opt-out 模组时，流水线安全暂停，列出需补齐的文件名与目标路径，等待用户补传后无缝继续。
- **`Cancelled`**：管理员主动取消，触发临时目录清理。

### 4.3 实时日志与进度广播结构 (`InstallEvent`)

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallEvent {
    pub job_id: String,
    pub timestamp: String,
    pub stage: InstallStage,
    pub percent: f32, // 0.0 ~ 100.0
    pub message: String,
    pub level: EventLogLevel, // INFO, WARN, ERROR
}
```

---

## 5. 分流流水线实现细节 (Pipelines)

### 5.1 原版 (Vanilla) 流水线
1. 调用 Mojang v2 Manifest API 获取 `mc_version` 对应的元数据 JSON；
2. 提取 `downloads.server.url` 及 `downloads.server.sha1`；
3. 调用 `JvmManager` 解析对应 Java（如 1.20.4 -> Java 17）；
4. 下载保存至 Staging 的 `server.jar` 并通过 SHA-1 比对；
5. 若 `agree_eula=true`，写入 `eula.txt` (`eula=true`)；
6. 生成 `LaunchSpec`: `[java_path, -Xmx4G, -jar, server.jar, nogui]`；
7. 提交至正式目录。

### 5.2 Paper 流水线
1. 调用 PaperMC API `https://api.papermc.io/v2/projects/paper/versions/{mc_version}/builds`；
2. 提取目标 build（默认取最后一个 release build）的 `downloads.application.name` 与 `sha256`；
3. 调用 `JvmManager` 解析对应 Java；
4. 下载保存至 Staging 的 `paper.jar` 并校验 SHA-256；
5. 处理 `agree_eula`，生成 `LaunchSpec`: `[java_path, -Xmx4G, -jar, paper.jar, nogui]`；
6. 提交至正式目录。

### 5.3 NeoForge 纯 Loader 流水线
1. 查询 NeoForge Maven 获取对应版本的 `neoforge-{version}-installer.jar`；
2. 调用 `JvmManager` 确保满足版本的真实 Java 可用；
3. 将安装器放入 Staging 目录；
4. 调用 `ProcessRunner` 执行无头安装：
   `java -jar neoforge-installer.jar --installServer`
5. 安装器会在目录生成 `libraries/`、`run.sh` 以及 `win_args.txt` / `unix_args.txt`；
6. 解析 `unix_args.txt`（包含完整的 class-path 与模块引导参数），构建准确的 `LaunchSpec`；
7. 清理 `neoforge-installer.jar` 与临时缓存，提交至正式目录。

### 5.4 Modrinth 整合包 (`.mrpack`) 流水线
1. 从 Modrinth CDN 下载 `.mrpack` 文件；
2. 解压提取根目录的 `modrinth.index.json`；
3. 解析 `dependencies` 提取 `minecraft` 版本与 `neoforge` / `fabric` 版本；
4. 并发拉取模组清单：
   - **严格侧别过滤**：检查每个文件的 `env.server`，若等于 `"unsupported"` 则**立即跳过**（绝不误将客户端 GUI/音效 Mod 放入服务端导致开服死锁）；
   - 对 `"required"` 与 `"optional"` 文件，并发下载至指定相对路径（如 `mods/create.jar`），并比对 SHA-1 / SHA-512；
5. 解压并覆盖 `overrides/` 目录中的文件（包含模组默认配置文件、预制地图等）；
6. 根据解析出的 loader，在当前目录执行对应 Loader 的无头安装；
7. 生成最终 `LaunchSpec`，提交至正式目录。

### 5.5 CurseForge 整合包流水线
1. 获取 CurseForge 整合包文件并解压至 Staging：
2. **分支判断**：
   - **分支 A（成品开服包 / Linked Server Pack）**：
     根目录下已存在 `run.sh`、`ServerStart.sh` 或带有 `installer.jar`：
     - 跳过逐个 Mod 的下载；
     - 若有 `*-installer.jar`，执行 `--installServer`；
     - 分析启动参数，生成标准 `LaunchSpec`。
   - **分支 B（纯 Manifest 包）**：
     根目录只有 `manifest.json` 与 `overrides/`：
     - 解析 `minecraft.version` 与 Loader 版本；
     - 提取 `files` 数组的 `(project_id, file_id)` 列表；
     - 批量查询 CurseForge API 获取直接下载链接；
     - 遇到 `allowModDistribution = false` 的 Opt-out 文件，转为 `WaitingForUser` 提示补充；
     - 下载完成后解压 `overrides/`；
     - 触发对应 Loader 的无头安装；
     - 生成标准 `LaunchSpec`。

---

## 6. 磁盘管理与 Staging 沙箱隔离设计

为避免安装意外中断导致原本完好的实例目录变成“半死不活的废弃状态”，强制采用 **Staging 沙箱机制**：

```text
/data/srv/mcs/data/
├── runtimes/java/                 # 由 JvmManager 统一管理的 JDK 目录
├── staging/                       # 安装隔离沙箱根目录
│   └── job-install-1001/          # 专用沙箱临时目录
│       ├── .staging_lock          # 锁文件
│       ├── installer.jar          # 下载与解压的全部过程文件
│       └── mods/
└── instances/                     # 正式实例目录
    └── s1/                        # 只有成功时才将成果同步至此
        ├── eula.txt
        ├── config/
        ├── mods/
        └── libraries/
```

### 沙箱安全守则：
1. **RAII 异常守护者 (`StagingGuard`)**：
   在任务启动时创建 `StagingGuard`。如果任务因 panic、错误返回、网络断开等非成功状态提前退出，`StagingGuard` 在 `Drop` 中自动清理临时目录，零磁盘垃圾。
2. **ZipSlip 路径穿越彻底防御**：
   解压 ZIP / mrpack 时，每一个文件的规范化相对路径必须通过校验，禁止包含 `..` 或绝对路径。
3. **原子提交**：
   只有所有文件就绪、自检通过，才将沙箱目录更名/移入目标 `instance_dir`。

---

## 7. 抽象解耦与独立测试能力 (Testability)

为了能够脱离数据库、脱离外网、脱离实际真实 Java 执行单元测试，提供以下抽象：

| 生产实现 | 测试实现 (Mock) | 测试验证场景 |
|---|---|---|
| `SqliteInstallStore` | **`InMemoryInstallStore`** | 验证状态机跃迁、事件日志顺序、多并发任务隔离 |
| `ReqwestModpackFetcher` | **`MockModpackFetcher`** | 模拟网络断开重试、SHA 哈希不匹配熔断、Opt-out 受限处理、离线 manifest 解析 |
| `SystemProcessRunner` | **`MockProcessRunner`** | 模拟安装器成功退出码 0、模拟异常退出码 2 并捕获错误日志 |
| 生产文件系统 | **`tempfile::TempDir`** | 验证 Staging 隔离、ZipSlip 路径穿越防御、文件覆盖策略 |

---

## 8. 下一步确认

请确认以上关于 **整合包与服务端 Install 组件** 的整体详细设计是否符合你的期望。
确认后我将按照此规范进行代码实现与全量单测套件验证！
