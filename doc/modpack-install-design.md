# 整合包与服务端安装引擎设计 (Graph-Based Installation Workflow)

状态：设计与流水线核心实现并存。`mcs-backend/src/installer/service.rs` 已通过互斥锁执行单活跃任务，分派 Vanilla、Paper、CurseForge 与 Modrinth 流水线；有 staging、进度事件与 `InMemoryInstallStore`。实际依赖为 `JvmManager` 与 `ArtifactFetcher` trait（统一门面 `UnifiedArtifactFetcher`），不存在已交付的 `CachedModpackFetcher` 类型。独立目标未匹配的分支仍返回未实现错误；Loader 内部安装能力不等于所有独立安装目标可用。下文动态图状态机、持久化、跨重启恢复和阻塞唤醒完整协议为目标设计，不代表当前顺序流水线已经实现通用 DAG 引擎或完整 Web 任务中心。

当前 `installer/loader.rs` 将官方分发 URL、Fabric installer 版本与无头安装超时集中为常量；实际无头安装超时为 **30 秒**，并设置 `kill_on_drop(true)`。它们不是已通过 ConfigStore 动态治理的设置；旧的 15 秒日志/60 秒注释不应作为现状依据，超时回退也不能视为安装成功的充分证据。

---

## 1. 目标与设计原则

整合包与服务端安装组件负责将抽象的安装请求转化为**磁盘上就绪、完整且受控的独立服务器实例**，最终交付至 **`ModpackInstanceManager` (实例管理器)**。

### 核心支持目标：
1. **原版服务端 (Vanilla)**：支持全版本官方 `server.jar` 自动获取、校验与初始化。
2. **Paper 服务端**：对接 PaperMC API v2，支持指定版本与构建号（或最新稳定构建）的纯净开服。
3. **NeoForge 独立服务端**：支持官方 Maven 无头安装（`--installServer`）与启动脚本参数提取。
4. **Modrinth 整合包 (`.mrpack`)**：标准规范解析、严格依据 `env.server` 过滤客户端专属 Mod、并发下载补全、`overrides` 覆盖、Loader 无头安装。
5. **CurseForge 整合包**：
   - 官方成品服务端包（Standalone Server Pack）自动识别与环境准备；
   - 客户端 Manifest 包（`manifest.json`）自动依赖补全与 Loader 安装；
   - 尊重作者授权限制（Opt-out），对受限文件提供友好的用户补全入口。

### 五大架构原则：
1. **交付至 ModpackInstanceManager（开服前人工审阅窗口）**：
   安装完成后的第一接收者是实例管理器（`ModpackInstanceManager`），此时实例已在磁盘就绪，但**处于停止状态，尚未被启动**。用户在此阶段拥有充分的机会审阅、调整配置文件（如 `server.properties`、`config/`）、增删特定模组或调整启动内存，待确认无误后再由用户主动触发 Supervisor 开服。
2. **交付物彻底去硬链接（严防全局缓存污染）**：
   最终交付到正式实例目录（`instances/{id}/`）的所有文件，**必须是完全独立的实体物理副本，严禁残留任何指向全局 CAS 缓存的硬链接 (Hardlink)**。防止用户后续在实例内修改、升级某个 JAR 时因硬链接副作用连带污染全局缓存池。
3. **单任务独占执行模型 (Single Active Execution)**：
   针对自用与小团队管理，安装器一次只接收并执行一个安装任务，**彻底摒弃排队队列（Queued）**。提交即执行；若当前已有活跃任务，直接返回冲突拒绝（`Conflict: Another installation is active`），保持架构极致简洁、状态确定。
4. **全生命周期错误与不支持场景防御**：
   状态机显式建模所有可能的失败（网络中断、哈希损坏、安装器崩溃）与不支持场景（纯客户端包、未知损坏包、拒绝 EULA），遇到异常自动触发沙箱回滚清理，保障磁盘零垃圾。
5. **任务记录支持物理删除与磁盘空间释放**：
   提供显式的删除清理接口，支持管理员清理历史已完成或失败的 `InstallJobRecord`，彻底释放对应的分阶段日志文件与临时残留。

---

## 2. 动态安装状态流转图 (Workflow Graph: 包含失败与不支持场景)

```text
                                 ┌───────────────┐
                                 │  [Resolving]  │ (提交即执行：解析目标、准备 JVM 环境)
                                 └───────┬───────┘
                                         │
                   ┌─────────────────────┴─────────────────────┐
                   ▼                                           ▼
          [Vanilla / Paper]                                 [Modded]
                   │                                           │
                   ▼                                           ▼
      ┌─────────────────────────┐                 ┌─────────────────────────┐
      │    DownloadServerJar    │──(下载/校验失败)─►│                         │
      └────────────┬────────────┘                 │     DownloadArchive     │──(下载/校验失败)─┐
                   │                              │  (zip / mrpack / maven) │                 │
                   │                              └────────────┬────────────┘                 │
                   │                                           │                              │
                   │                                           ▼                              │
                   │                              ┌─────────────────────────┐                 │
                   │                              │  UnpackArchiveStaging   │──(解压/损坏)─────┤
                   │                              └────────────┬────────────┘                 │
                   │                                           │                              │
                   │                                           ▼                              │
                   │                              ┌─────────────────────────┐                 │
                   │                              │  <<InspectPackageType>> │                 │
                   │                              └──────┬──────────┬───────┘                 │
                   │                                     │          │                         │
                   │      ┌──────────────────────────────┘          └──────────────┐          │
                   │      ▼ (纯 Manifest / mrpack)                                 ▼ (成品包)  ▼ (未知/不受支持格式)
                   │  ┌───────────────────────────────┐                  ┌──────────────────┐ ┌──────────────────┐
                   │  │ ResolveDependenciesManifest   │                  │<<InspectEntry>>  │ │  [Unsupported]   │
                   │  └───────────────┬───────────────┘                  └──────┬────────┬──┘ └────────┬─────────┘
                   │                  │                                         │        │             │
                   │                  ▼ (存在 Opt-out 受限模组?)                 │(有inst)│(仅libs)     │
                   │       ┌──────────┴──────────┐                              ▼        ▼             │
                   │       ▼ (是)                ▼ (否)                    ┌──────────┐  │             │
                   │ ┌───────────────┐           │                         │ExecInst..│──┼(安装器退出!=0)
                   │ │   [BLOCKED]   │           │                         └────┬─────┘  │             │
                   │ │ AwaitingMods  │           │                              │        │             │
                   │ └───────┬───────┘           │                              │        │             │
                   │         │ (上传后Resume)    │                              │        │             │
                   │         └─────────►┌────────┴────────┐                     │        │             │
                   │                    │ FetchModsBatch  │──(模组拉取失败)──────┼────────┼─────────────┤
                   │                    └────────┬────────┘                     │        │             │
                   │                             │                              │        │             │
                   │                             ▼                              │        │             │
                   │                    ┌─────────────────┐                     │        │             │
                   │                    │ ExecLoaderInst..│──(安装器退出!=0)─────┘        │             │
                   │                    └────────┬────────┘                              │             │
                   │                             │                                       │             │
                   └─────────────────────┬───────┴───────────────────────────────────────┴─────────────┘
                                         │
                                         ▼
                               ┌───────────────────┐
                               │  <<InspectEula>>  │ (EULA 校验节点)
                               └─────────┬─────────┘
                                         │
                         ┌───────────────┴───────────────┐
                         ▼ (agree_eula == false)         ▼ (agree_eula == true)
                 ┌───────────────┐                       │
                 │   [BLOCKED]   │                       │
                 │ AwaitingEula  │                       │
                 └───────┬───────┘                       │
                         │                               │
         ┌───────────────┴───────────────┐               │
         ▼ (管理员拒绝/取消)               ▼ (同意并Resume) │
  ┌─────────────┐                        └───────────────►┌─────────────────────────────┐
  │ [Cancelled] │                                         │    ConfigureEnvironment     │ (写入配置、生成 LaunchSpec)
  └─────────────┘                                         └──────────────┬──────────────┘
                                                                         │
                                                                         ▼
                                                          ┌─────────────────────────────┐
                                                          │   UnlinkAndFinalizeCommit   │ (彻底去硬链接、原子提交)
                                                          └──────────────┬──────────────┘
                                                                         │
                                                                         ▼
                                                          ┌─────────────────────────────┐
                                                          │   ModpackInstanceManager    │ (实例就绪！供用户开服前调配)
                                                          │         [Succeeded]         │
                                                          └─────────────────────────────┘

                                ┌──────────────────────────────────────────────┐
                                │             异常与失败处理分支                │
                                │  StagingRollback -> LogError -> [Failed]     │
                                └──────────────────────────────────────────────┘
```

---

## 3. 交付解耦与去硬链接规范 (Delivery Decoupling & Unlinking)

在前期下载与装配阶段，`ModpackFetcher` 可利用 CAS 缓存实现秒级命中。然而，**在最终交付给 `ModpackInstanceManager` 时，必须消除硬链接：**

### 3.1 为什么必须消除硬链接？
1. **防止全局缓存被意外污染 (Cache Poisoning)**：
   - Minecraft 运行或管理员维护过程中，经常会直接编辑配置文件、删除不兼容的模组、甚至用修复补丁替换某个模组 `.jar`。
   - 如果正式实例目录中的文件与全局 CAS 缓存池共享同一个底层物理 Inode（硬链接）：**任何对该文件的写入或覆写都会立刻同步污染全局缓存池！**
   - 这将导致后续所有新建实例或已有实例在复用该缓存时，全部使用被篡改损坏的文件，引发灾难性故障。
2. **支持独立的生命周期与清理**：
   - 实例目录应该可以随时被独立打包、移动、备份或销毁，不与缓存池的生命周期产生不可控的交叉引用。

### 3.2 交付实现策略 (`UnlinkAndFinalizeCommit`)
在进入提交阶段时，引擎执行两步物理脱钩：
1. **沙箱内脱钩检测与独立化**：
   对暂存沙箱（`staging/{job_id}/`）内的所有文件进行检查：若文件的硬链接数 `st_nlink > 1`（说明它是指向缓存池的硬链接），通过原子写时复制将其**重写为独占的单链接物理文件 (Break Hardlink to Copy)**。
2. **原子目录移动交付**：
   将已彻底脱钩、完全由独立物理文件构成的暂存沙箱，通过文件系统级别的原子重命名或移动（`fs::rename`）提交至最终的目标实例目录 `/data/srv/mcs/data/instances/{instance_id}/`。

---

## 4. 交付至 ModpackInstanceManager 后的用户操作空间

当安装工作流到达终态 `Succeeded` 时：
1. **实例状态为 `STOPPED` (就绪未开服)**：
   系统不盲目自动启动游戏，而是将完整生成的 `LaunchSpec`、模组清单与配置收据交付至 **`ModpackInstanceManager`**。
2. **开服前人工审阅与调配窗口**：
   此时实例已经在面板可见，管理员可以在点击“开服”前进行任意微调：
   - 检查并修改 `server.properties`（如端口、种子、正版验证、视距）；
   - 浏览并编辑 `config/` 目录下的模组配置文件；
   - 补充私有模组（如管理插件、私有材质包），或者删除已知的冲突模组；
   - 在面板上微调启动内存（Xms/Xmx）或指定特定的 JVM 运行时。
3. **交付 Supervisor 开服**：
   当管理员完成所有审阅与配置后，在面板上主动点击“启动”，实例管理器才将经过审阅调优后的 `LaunchSpec` 交付给 `Supervisor` 启动 Java 进程并开始守护。

---

## 5. 阻塞挂起与恢复协议 (Suspension & Resume Protocol)

### 5.1 阻塞原因与挂起上下文 (`BlockerDetail`)

```rust
use serde::{Deserialize, Serialize};

/// 挂起阻塞原因与待决载荷
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", content = "payload", rename_all = "snake_case")]
pub enum BlockerDetail {
    /// 1. 等待管理员确认接受 Minecraft EULA
    AwaitingEulaAgreement {
        eula_url: String,
        prompt: String,
    },
    /// 2. 等待补齐受作者版权保护禁止直链下载的模组文件 (CurseForge Opt-out)
    AwaitingRestrictedMods {
        missing_mods: Vec<RestrictedModRequirement>,
    },
    /// 3. 等待启动入口决策确认
    AwaitingEntrypointSelection {
        candidates: Vec<String>,
        default_choice: String,
    },
}

/// 待补齐受限模组描述
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestrictedModRequirement {
    pub project_id: u32,
    pub file_id: u32,
    pub filename: String,
    pub download_page_url: String,
    pub target_relative_path: String, // 如 "mods/jei-1.20.4.jar"
    pub expected_sha1: Option<String>,
}
```

### 5.2 恢复唤醒请求 (`ResumeJobRequest`)

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", content = "data", rename_all = "snake_case")]
pub enum ResumePayload {
    /// 同意或拒绝 EULA 协议 (若 agree == false 则走向 Cancelled 终态)
    ConfirmEula { agree: bool },
    /// 用户补齐已上传的文件指引
    ProvidedRestrictedMods {
        uploaded_files: Vec<UploadedModMapping>,
    },
    /// 选择指定的启动入口
    SelectedEntrypoint { choice: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadedModMapping {
    pub file_id: u32,
    pub temp_uploaded_path: String,
}
```

- **唤醒逻辑**：
  引擎加载该 Job 的执行快照，校验传入的 `ResumePayload`（如校验补齐的 JAR 哈希），校验通过后将状态由 `Blocked` 切换为下一步可执行节点，**直接从断点继续**，无需重跑前置大文件下载！

---

## 6. 任务状态记录与删除释放磁盘设计 (Job Storage & Pruning)

### 6.1 任务核心状态模型 (`InstallJobRecord`)

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallJobRecord {
    pub job_id: String,
    pub instance_id: String,
    pub instance_name: String,
    /// 任务全局生命周期大状态 (单任务独占模型，无 Queued)
    pub overall_status: JobStatus,
    /// 当前所在的图节点标识
    pub current_node: String,
    /// 当前若处于阻塞挂起状态，记录其阻塞详情
    pub active_blocker: Option<BlockerDetail>,
    /// 整体百分比进度 (0.0 ~ 100.0)
    pub progress_percent: f32,
    /// 工作流走过的所有历史跃迁链条 (含决策原因与耗时)
    pub transition_history: Vec<StateTransitionRecord>,
    pub staging_dir: String,
    pub created_at: String,
    pub updated_at: String,
    pub error_summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// 任务处于执行中 (正处于图中的某个活动节点)
    Running,
    /// 任务挂起阻塞 (等待用户交互输入，如同意 EULA 或补齐受限 Mod)
    Blocked,
    /// 任务成功完成并提交至实例目录
    Succeeded,
    /// 任务执行失败并触发回滚清理
    Failed,
    /// 任务被主动取消
    Cancelled,
}

/// 状态机跃迁历史记录
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateTransitionRecord {
    pub from_node: String,
    pub to_node: String,
    pub reason: String,
    pub entered_at: String,
    pub duration_ms: Option<u64>,
}
```

### 6.2 任务记录物理删除与空间释放 (`InstallStore::delete_job`)

安装完成后，产生的大量日志切片以及失败时的历史记录可能长期占用磁盘空间。因此，**`InstallStore` 必须提供显式的删除清理接口**：

```rust
#[async_trait]
pub trait InstallStore: Send + Sync {
    /// 保存或更新任务记录
    async fn save_job(&self, job: &InstallJobRecord) -> Result<(), JvmError>;
    /// 获取特定任务
    async fn get_job(&self, job_id: &str) -> Result<Option<InstallJobRecord>, JvmError>;
    /// 获取当前唯一正在运行或阻塞的任务
    async fn get_active_job(&self) -> Result<Option<InstallJobRecord>, JvmError>;
    /// 列出所有任务历史
    async fn list_jobs(&self) -> Result<Vec<InstallJobRecord>, JvmError>;

    /// 物理删除任务记录并彻底释放关联的磁盘资源
    /// - 必须校验：处于 Running 或 Blocked 状态的活跃任务禁止删除，需先 Cancelled
    /// - 物理删除关联的分阶段日志文件 (如 logs/jobs/{job_id}.jsonl)
    /// - 物理清除残留的孤儿暂存沙箱 (staging/{job_id}/)
    /// - 从 SQLite / 内存元数据库中抹除该任务记录
    async fn delete_job(&self, job_id: &str) -> Result<bool, JvmError>;
}
```

---

## 7. 分阶段作用域日志模型 (Stage-Scoped Log Architecture)

为了向用户提供细致、结构化的排错与进度追踪，日志系统采用 **双维索引 (Dual-Index Logging)**：

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobLogEntry {
    pub job_id: String,
    /// 全局自增序列号 (保证严格时间线排序)
    pub seq_id: u64,
    /// 所属的图节点/阶段标识 (如 "unpack_staging", "exec_installer")
    pub stage_node: String,
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
    /// 结构化元数据 (如模组名称、下载耗时、进程退出码等)
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "uppercase")]
pub enum LogLevel {
    DEBUG,
    INFO,
    WARN,
    ERROR,
}
```

- **全局控制台流**：按 `seq_id` 获取连续时间流；
- **分阶段折叠日志**：用户点击前端节点图上的任意方块（如 `ExecLoaderInstaller`），前端直接按 `stage_node` 拉取该步骤的独立日志切片与退出码诊断，极速排障！

---

## 8. 总结

本版设计彻底解决了四大核心现实问题：
1. **安装交付给 `ModpackInstanceManager`**：明确安装完成后不直接启动游戏，而是进入就绪状态，留给管理员开服前自由审查、修改配置和微调模组的文件操作空间；
2. **彻底脱钩去硬链接**：交付到实例目录的文件全部为独立物理副本，杜绝实例内修改污染全局 CAS 缓存池的严重隐患；
3. **闭环建模失败与不支持场景**：图状状态机清晰涵盖了下载失败、哈希校验失败、安装器崩溃、不支持的包格式等所有异常回滚分支；
4. **支持任务物理删除与磁盘空间释放**：提供了安全严密的 `delete_job` 机制，保障服务器磁盘长期整洁。
