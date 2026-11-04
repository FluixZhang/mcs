# 整合包与服务端安装引擎设计 (Graph-Based Installation Workflow)

状态：技术方案深入设计；采用**动态图状状态机 (Statechart / DAG)**、**阻塞挂起唤醒协议**与**分阶段作用域日志模型**。本组件强依赖已实现的 **`JvmManager`** 与 **`CachedModpackFetcher`**。

---

## 1. 为什么安装流转绝不能是固定的线性流程？

在真实的 Minecraft 服务端与整合包生态中，**安装流程的路径完全取决于包的内部特征**：
1. **天然存在巨大的分支分流**：
   - 安装 **Vanilla / Paper**：下载核心 JAR 即可，**根本不需要解压，更不需要执行任何模组安装器**。
   - 安装 **CurseForge 成品开服包**：解压后已包含全部数百个模组，**无需拉取 mods**；若已包含成品 libraries，甚至**无需运行 installer.jar**。
   - 安装 **CurseForge 客户端 Manifest** 或 **Modrinth `.mrpack`**：解压后只有配置文件和索引，必须动态规划并批量拉取所有模组，再无头安装 Loader。
2. **客观存在异步人机阻塞点 (Blockers)**：
   - **EULA 确认阻塞**：用户未在创建时勾选同意 EULA，流转必须挂起并展示 EULA 协议正文，等待管理员在 Web 界面明确确认后恢复；
   - **Opt-out 受限模组阻塞**：遇到作者关闭第三方分发的模组（下载直链为 null），流水线不能直接抛错中断，也不能盲目跳过导致游戏缺依赖崩溃；必须安全挂起，列出缺失清单，等待用户上传补齐后无缝继续；
   - **多启动入口选择阻塞**：某些复合整合包解压后内含多个版本的启动器（如 Java 8 与 Java 17 双脚本），需要暂停等待用户决策。

因此，安装引擎必须基于**动态图状状态机（Graph-based Dynamic Workflow）**设计，由**决策节点（Inspectors）**根据实时上下文动态决定下一阶段跃迁，并原生支持**断点挂起与唤醒（Suspend & Resume）**。
3. **单任务独占执行模型 (Single Active Execution)**：针对个人自用与小团队管理，安装器一次只接收并执行一个安装任务，**彻底摒弃排队队列（Queued）**。提交即执行；若当前已有活跃任务，直接返回冲突拒绝（`Conflict: Another installation is active`），保持架构极致简洁、状态确定。

---

## 2. 动态安装状态流转图 (Workflow Graph)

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
      │    DownloadServerJar    │                 │     DownloadArchive     │
      └────────────┬────────────┘                 │  (zip / mrpack / maven) │
                   │                              └────────────┬────────────┘
                   │                                           │
                   │                                           ▼
                   │                              ┌─────────────────────────┐
                   │                              │  UnpackArchiveStaging   │
                   │                              └────────────┬────────────┘
                   │                                           │
                   │                                           ▼
                   │                              ┌─────────────────────────┐
                   │                              │  <<InspectPackageType>> │ (动态分支决策节点)
                   │                              └──────┬──────────┬───────┘
                   │                                     │          │
                   │          ┌──────────────────────────┘          └──────────────────────────┐
                   │          ▼ (纯 Manifest / mrpack)                                         ▼ (成品开服包)
                   │  ┌───────────────────────────────┐                                ┌───────────────────────────────┐
                   │  │ ResolveDependenciesManifest   │                                │  <<InspectStandaloneEntry>>   │
                   │  └───────────────┬───────────────┘                                └───────┬───────────────┬───────┘
                   │                  │                                                        │               │
                   │                  ▼ (存在 Opt-out 受限模组?)                                │ (有 installer)│ (仅 libraries)
                   │       ┌──────────┴──────────┐                                             ▼               ▼
                   │       ▼ (是)                ▼ (否)                              ┌──────────┐              │
                   │ ┌───────────────┐           │                                   │ExecInst..│              │
                   │ │   [BLOCKED]   │           │                                   └────┬─────┘              │
                   │ │ AwaitingMods  │           │                                        │                    │
                   │ └───────┬───────┘           │                                        │                    │
                   │         │ (用户上传后Resume) │                                        │                    │
                   │         └─────────►┌────────┴────────┐                               │                    │
                   │                    │ FetchModsBatch  │                               │                    │
                   │                    └────────┬────────┘                               │                    │
                   │                             │                                        │                    │
                   │                             ▼                                        │                    │
                   │                    ┌─────────────────┐                               │                    │
                   │                    │ ExecLoaderInst..│                               │                    │
                   │                    └────────┬────────┘                               │                    │
                   │                             │                                        │                    │
                   └─────────────────────┬───────┴────────────────────────────────────────┴────────────────────┘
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
                         │ (用户勾选同意后 Resume)         │
                         └───────────────►┌──────────────┴──────────────┐
                                          │     ConfigureEnvironment    │ (写入配置、生成 LaunchSpec)
                                          └──────────────┬──────────────┘
                                                         │
                                                         ▼
                                          ┌─────────────────────────────┐
                                          │     FinalizeAndCommit       │ (沙箱事务原子移入正式实例目录)
                                          └──────────────┬──────────────┘
                                                         │
                                                         ▼
                                                  ┌─────────────┐
                                                  │ [Succeeded] │ (就绪，交付 Supervisor)
                                                  └─────────────┘
```

---

## 3. 阻塞挂起与恢复协议 (Suspension & Resume Protocol)

当流水线进入阻塞状态时，任务**不中断、不报错退出，而是安全挂起并等待外部输入**：

### 3.1 阻塞原因与挂起上下文 (`BlockerDetail`)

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

### 3.2 恢复唤醒请求 (`ResumeJobRequest`)

用户在 Web 前端完成交互后，调用统一的 Resume 端点：

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", content = "data", rename_all = "snake_case")]
pub enum ResumePayload {
    /// 同意 EULA 协议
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

## 4. 任务状态信息记录与存储模型 (Job Storage)

为了向用户提供清晰的执行全貌、排查故障与历史溯源，任务状态持久化采用**三重视角结构**：

```text
 ┌────────────────────────────────────────────────────────────────────────┐
 │                      InstallJob (任务全局实体)                          │
 │  - id, instance_id, current_stage, status (Running/Blocked/Succeeded)  │
 └───────────────────┬────────────────────────────────┬───────────────────┘
                     │ 1:N                            │ 1:N
                     ▼                                ▼
       ┌───────────────────────────┐    ┌───────────────────────────┐
       │ StateTransition (流转拓扑) │    │ StageLogScope (分阶段日志) │
       │ - from_stage -> to_stage  │    │ - stage_id: "exec_install"│
       │ - trigger, duration_ms    │    │ - entries: [LogEntry, ..] │
       └───────────────────────────┘    └───────────────────────────┘
```

### 4.1 任务核心状态模型 (`InstallJobRecord`)

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallJobRecord {
    pub job_id: String,
    pub instance_id: String,
    pub instance_name: String,
    /// 任务全局生命周期大状态
    pub overall_status: JobStatus,
    /// 当前所在的图节点标识
    pub current_node: String,
    /// 当前若处于阻塞挂起状态，记录其阻塞详情
    pub active_blocker: Option<BlockerDetail>,
    /// 整体百分比进度 (0.0 ~ 100.0)
    pub progress_percent: f32,
    /// 工作流走过的所有历史跃迁链条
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

---

## 5. 分阶段作用域日志模型 (Stage-Scoped Log Architecture)

### 5.1 痛点与设计思路
传统流水线把所有日志无脑塞进一个巨大的字符串流，导致几百个 Mod 下载日志混在一起，用户极难找到“究竟是无头安装器报错，还是某个 Mod 损坏”。
因此，日志系统采用 **双维索引 (Dual-Index Logging)**：
- **维度 1：连续全局序列 (`global_seq_id`)**：用于控制台从头到尾以时间流方式实时滚屏。
- **维度 2：节点作用域 (`stage_id`)**：每条日志都精确绑定到当前执行的图节点上。用户在前端点击图上的任意节点（如 `ExecLoaderInstaller`），前端直接拉取该节点内部产生的日志切片！

### 5.2 日志条目模型 (`JobLogEntry`)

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

### 5.3 日志存储与流转特征 (`JobLogStore`)

```rust
use async_trait::async_trait;

#[async_trait]
pub trait JobLogStore: Send + Sync {
    /// 追加一条日志
    async fn append(&self, entry: JobLogEntry) -> Result<(), JvmError>;

    /// 批量追加日志
    async fn append_batch(&self, entries: Vec<JobLogEntry>) -> Result<(), JvmError>;

    /// 获取任务全部日志 (按时间序列)
    async fn get_full_logs(&self, job_id: &str) -> Result<Vec<JobLogEntry>, JvmError>;

    /// 仅获取特定阶段作用域内的日志 (如只看安装器输出)
    async fn get_stage_logs(&self, job_id: &str, stage_node: &str) -> Result<Vec<JobLogEntry>, JvmError>;

    /// 获取特定序列号之后的增量日志 (供 Web 前端轮询或 WebSocket 断点续传)
    async fn get_logs_after(&self, job_id: &str, after_seq: u64, limit: usize) -> Result<Vec<JobLogEntry>, JvmError>;
}
```

- **`InMemoryJobLogStore`**：单测零磁盘 IO，基于 `RwLock<HashMap<String, Vec<JobLogEntry>>>`；
- **`FileJobLogStore`**：生产环境下每个任务保存一份结构化日志文件 `/data/srv/mcs/data/logs/jobs/{job_id}.jsonl`，兼顾高性能顺序追加与低资源开销。

---

## 6. 前端可视化与交互映射 (UI Mapping)

这种图状状态与分阶段日志模型与前面设计的 **Minecraft 风格 UI** 完美契合：

1. **工作流进度节点树 (Interactive Pipeline Tree)**：
   - 界面上以 MC 像素方块/进度连线展示动态生成的任务图；
   - 节点颜色状态：灰（未到达）、蓝（运行中，带粒子转动）、黄（挂起等待用户输入）、绿（完成并显示耗时 `2.4s`）、红（失败）；
   - **分阶段折叠日志**：用户点击任意已完成的节点，右侧立刻展开该节点内部的日志输出；
2. **挂起交互弹窗 (Blocker Modal)**：
   - 当节点进入 `Blocked: AwaitingEula`：弹出 MC 风格协议书窗口，提供 `[同意协议并继续]` 按钮；
   - 当节点进入 `Blocked: AwaitingMods`：界面渲染凹陷槽位列表，标出缺失的 Opt-out 模组名称与作者原页面链接，并提供 `[拖拽上传 .jar 补齐]` 区域，用户补齐后点击 `[继续安装]`。

---

## 7. 磁盘隔离与生命周期管理

- **Staging 隔离沙箱**：无论经历多少个分支和挂起等待，所有中间态文件均被封印在 `/data/srv/mcs/data/staging/{job_id}/` 内；
- **挂起状态保护**：进入 `Blocked` 状态时，保留沙箱目录，并在数据库中标记锁；
- **终止清理**：
  - 任务 `Succeeded`：成果原子同步/重命名至目标 `instances/{instance_id}/`，随后清理沙箱；
  - 任务 `Failed` 或超时废弃：触发 `StagingGuard` 自动清理沙箱，实例目录保持初始状态。

---

## 8. 总结与下步规划

通过将安装引擎升级为**动态图状状态机**并引入**分阶段日志与挂起协议**，系统彻底摆脱了线性流水线的呆板脆弱：
- 能够无缝应对原版、Paper、纯 NeoForge、CurseForge 成品包、Modrinth mrpack 的天然差异；
- 对 EULA 与 Opt-out 受限模组具备优雅的人机交互恢复能力；
- 用户可以在控制台上对每个步骤的输入、耗时与日志进行细致查看。
