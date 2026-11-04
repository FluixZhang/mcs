# MCS 实例启动、实时运行与监控架构设计规范 (Instance Runtime & Telemetry Architecture)

## 1. 概述与核心目标

在 Minecraft 服务器运维中，**实例启动、实时交互与性能监控**是生命周期管理中最为动态和复杂的环节。本组件（`Instance Runtime & Telemetry Component`）负责实例从冷状态（`Stopped`）到完全就绪（`Running`）的进程调度，接管运行期的双向交互控制台、性能遥测与异常看门狗，并协调安全关停。

针对个人与小团队场景，重点解决以下核心挑战：
1. **多 Loader 启动范式分歧**：统一抹平 Vanilla（官方原版）、Paper（Bukkit 分离世界与 Aikar 参数）、NeoForge（FML 模块路径与 `unix_args.txt`）、Forge（旧版 Java 8 与 Universal Jar）以及 Fabric（Knot 启动器）的引导差异。
2. **实时双向通信与日志吞吐**：高频终端输出不阻塞业务线程，支持 WebSocket 实时广播、ANSI 过滤、历史日志环形回放与敏感凭据脱敏。
3. **多维度精细监控与看门狗机制**：融合宿主机进程（CPU/RSS）、JVM 内部状态（GC/堆内存）以及游戏内部状态（TPS/MSPT/实体数/玩家列表），提供假死检测与崩溃熔断保护。

---

## 2. 总体运行时架构与状态机

### 2.1 整体架构拓扑图

```text
                        ┌──────────────────────────────────────────────┐
                        │      MCS Web UI (Minecraft 像素控制台面板)    │
                        └──────────────┬───────────────────────────────┘
                                       │ HTTP REST (管理) / WebSocket (实时流)
                        ┌──────────────▼───────────────────────────────┐
                        │          Axum Runtime Gateway                │
                        │     (/api/instances/{id}/console, metrics)   │
                        └──────────────┬───────────────────────────────┘
                                       │
            ┌──────────────────────────┼──────────────────────────┐
            ▼                          ▼                          ▼
 ┌──────────────────────┐  ┌──────────────────────┐  ┌──────────────────────┐
 │ 进程运行器 (Runner)  │  │ 双向流中继 (Hub)     │  │ 性能遥测 (Telemetry) │
 │ - 进程创建与参数合成 │  │ - 标准输入命令队列   │  │ - 进程物理监控 (sys) │
 │ - 退出码与信号处理   │  │ - 标准输出广播广播流 │  │ - 游戏指标提取 (TPS) │
 │ - 优雅关停超时编排   │  │ - 环形缓冲区 (2000行)│  │ - 僵尸/死锁看门狗    │
 └──────────┬───────────┘  └──────────┬───────────┘  └──────────┬───────────┘
            │                         │                         │
 ┌──────────┴─────────────────────────┴─────────────────────────┴──────────┐
 │                        Loader 适配层 (Loader Adapters)                   │
 │   ┌──────────────┬──────────────┬──────────────┬──────────────┐         │
 │   │   Vanilla    │    Paper     │   NeoForge   │    Fabric    │         │
 │   │  server.jar  │  Aikar's/TPS │@unix_args.txt│fabric-launch │         │
 │   └──────────────┴──────────────┴──────────────┴──────────────┘         │
 └─────────────────────────────────────┬───────────────────────────────────┘
                                       ▼
 ┌─────────────────────────────────────────────────────────────────────────┐
 │               底层隔离物理进程 (Target Minecraft Subprocess)             │
 └─────────────────────────────────────────────────────────────────────────┘
```

### 2.2 严格的实例状态流转模型 (State Machine)

实例生命周期由严格的有限状态机治理，配合**状态互斥守卫（State Guard）**保障安全：

```text
          ┌──────────────────────────────────────────────────┐
          │                                                  │
          ▼                                                  │
     [ STOPPED ] ────────(start / 预飞通过)────────► [ STARTING ]
          ▲                                                  │
          │                                           (就绪信号检测成功)
          │                                                  │
          │                                                  ▼
     [ STOPPING ] ◄────────(stop / 正常退出)───────── [ RUNNING ]
          ▲                                                  │
          │                                           (异常退出 / 崩溃)
          │                                                  │
          │                                                  ▼
          └────────────────(清理并落盘)────────────── [ CRASHED ]
```

- **`STOPPED`（已停止）**：允许所有配置修改、模组变更、世界备份与回滚；
- **`STARTING`（启动中）**：进程已拉起，正在初始化类加载器与区块生成，尚未接收游戏连接，写操作互斥锁定；
- **`RUNNING`（运行中）**：已检测到 `Done!` 启动完毕标志，开放控制台交互与在线热备；
- **`STOPPING`（停止中）**：下发停机指令后等待世界数据冲刷写盘；
- **`CRASHED`（已崩溃）**：非正常退出（Exit code != 0 或捕获严重异常），自动触发诊断分析与崩溃报告生成。

---

## 3. 分 Loader 类型专有启动与运行时设计 (Per-Loader Architecture)

不同服务端的启动入口、参数依赖与运行特征存在本质差异，系统按 Loader 分别设立专有适配器：

```
                    ┌──────────────────────────────────┐
                    │    Loader Launch Abstraction     │
                    └────────────────┬─────────────────┘
         ┌───────────────────┬───────┴───────────┬───────────────────┐
         ▼                   ▼                   ▼                   ▼
  ┌──────────────┐    ┌──────────────┐    ┌──────────────┐    ┌──────────────┐
  │   Vanilla    │    │    Paper     │    │   NeoForge   │    │    Fabric    │
  │   Adapter    │    │   Adapter    │    │   Adapter    │    │   Adapter    │
  └──────────────┘    └──────────────┘    └──────────────┘    └──────────────┘
```

---

### 3.1 官方原版 (Vanilla) 启动与运行设计

- **核心执行体**：`server.jar`
- **动态启动命令行**：
  ```bash
  {java_path} -Xms{xms} -Xmx{xmx} {custom_flags} -jar server.jar {game_args}
  ```
- **典型命令示例**：
  ```bash
  /usr/lib/jvm/java-21-openjdk-amd64/bin/java -Xms1024M -Xmx2048M -XX:+UseG1GC -jar server.jar nogui
  ```
- **关键运行特征**：
  - **单体世界模型**：下界与末地分别位于 `world/DIM-1` 和 `world/DIM1`；
  - **就绪判定特征**：标准 Log4j 正则匹配 `.*Done \([0-9\.]+s\)! For help, type "help".*`；
  - **优雅停机协议**：向 stdin 发送 `stop\n`，原版会自动触发 `Saving players`、`Saving worlds` 和 `ThreadedAnvilChunkStorage: All dimensions are saved`。

---

### 3.2 高性能服务端 (Paper / Purpur / Spigot)

- **核心执行体**：`paper.jar`（或自定义命名 `paper-{version}-{build}.jar`）
- **动态启动命令行**：
  ```bash
  {java_path} -Xms{xms} -Xmx{xmx} {aikar_flags} -jar paper.jar nogui
  ```
- **关键运行特征与专有优化**：
  1. **Aikar's Flags 一键性能调优**：
     针对现代 G1GC 垃圾回收器，内置 Paper 官方强烈推荐的黄金参数预设：
     ```text
     -XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200 
     -XX:+UnlockExperimentalVMOptions -XX:+DisableExplicitGC -XX:+AlwaysPreTouch 
     -XX:G1NewSizePercent=30 -XX:G1MaxNewSizePercent=40 -XX:G1ReservePercent=20 
     -XX:G1HeapWastePercent=5 -XX:G1MixedGCCountTarget=4 -XX:InitiatingHeapOccupancyPercent=15 
     -XX:G1MixedGCLiveThresholdPercent=90 -XX:G1RSetUpdatingPauseTimePercent=5 -XX:SurvivorRatio=32 
     -XX:+PerfDisableSharedMem -XX:MaxTenuringThreshold=1 -Dusing.aikars.flags=https://mcflags.emc.gs
     ```
  2. **多世界分离结构处理 (`BukkitMultiWorld`)**：
     Paper 默认将下界和末地切分为同级的 `world_nether` 与 `world_the_end`，监控和备份模块必须联合感知。
  3. **实时性能提取**：
     通过控制台定期隐式下发 `/tps` 与 `/spark tps` 指令，解析返回输出提取 1m、5m、15m 的实时 TPS 与 MSPT 指标。

---

### 3.3 现代模组端 (NeoForge 1.20.2+)

- **引导入口**：`libraries/net/neoforged/neoforge/{version}/unix_args.txt`
- **动态启动命令行**：
  ```bash
  {java_path} -Xms{xms} -Xmx{xmx} {custom_flags} @libraries/net/neoforged/neoforge/{version}/unix_args.txt {game_args}
  ```
- **典型命令示例**：
  ```bash
  /usr/lib/jvm/java-21-openjdk-amd64/bin/java -Xms2048M -Xmx6144M -XX:+UseG1GC @libraries/net/neoforged/neoforge/20.4.167/unix_args.txt nogui
  ```
- **关键运行特征与生命周期监管**：
  1. **参数权责分离**：
     Loader 生成的 `unix_args.txt` 声明了数百个模块路径与运行时补丁依赖（`cpw.mods.modlauncher`、`fancymodloader` 等），MCS 严格作为**只读参数源**消费，严禁覆写；用户堆内存及调优 Flags 位于指令前缀。
  2. **分阶段启动监听（FML Lifecycle）**：
     - `SCAN`：模组发现与 Jar 清单扫描；
     - `CORE`：Mixin 字节码动态注入与类加载器转换；
     - `PRE_INIT` / `REGISTRY`：方块、物品、自定义维度（如暮色森林 `twilightforest:twilight_forest`）注册；
     - `SERVER_START`：进入 DedicatedServer 逻辑。
  3. **模组依赖异常快速熔断**：
     若扫描到模组缺失必须依赖（如 `Missing or unsupported mandatory dependencies`），FML 会在 2 秒内抛出 `ModLoadingException`，看门狗快速捕获该模式并自动将状态置为 `CRASHED`，提取报错模组名，避免无休止挂起。

---

### 3.4 传统模组端 (Legacy Forge 1.7.10 / 1.12.2 / 1.16.5)

- **核心执行体**：
  - 1.12.2 及以前：`forge-{mc}-{version}.jar`（传统独立 Universal Jar，通常由安装器直接生成）；
  - 1.17+：`@libraries/.../unix_args.txt`。
- **启动命令行示例 (1.12.2)**：
  ```bash
  /usr/lib/jvm/temurin-8-x86_64/jdk8u504-b01/bin/java -Xms2048M -Xmx4096M -jar forge-1.12.2-14.23.5.2859.jar nogui
  ```
- **运行特征**：
  - **强制绑定 Java 8**：必须由 JVM 管理器严格分配 Java 8 运行时，高版本 Java 会直接导致 `ClassCastException` 崩溃；
  - **数字维度目录感知**：模组维度（如旧版暮色 `DIM7`、星系月球 `DIM-28`）直接作为主世界子目录存在，关停与备份逻辑按 `DIM*` 匹配。

---

### 3.5 轻量模组端 (Fabric)

- **核心执行体**：`fabric-server-launch.jar`
- **动态启动命令行**：
  ```bash
  {java_path} -Xms{xms} -Xmx{xmx} {custom_flags} -jar fabric-server-launch.jar nogui
  ```
- **运行特征**：
  - **基于 Knot 类加载器**：极速冷启动，通常 3~5 秒即可完成类加载；
  - **崩溃特征**：Fabric 若缺少前置库（如缺少 Fabric API），会在 `net.fabricmc.loader.impl.FormattedException` 处立即退出进程（Exit code = 1）。


---

### 3.6 各 Loader 遥测数据支持度差异与自适应降级矩阵 (Telemetry Support & Fallback Matrix)

并非所有 Loader 都能提供全套相同的游戏层内部指标。在操作系统物理层，所有 Loader 数据完全一致；但在游戏内部逻辑层（TPS/MSPT/玩家Ping/实体区块），各 Loader 存在显著的功能断层。

#### 1. 全 Loader 核心指标横向支持度矩阵

| 遥测指标分类 | 具体指标项 | Vanilla (<=1.20.2) | Vanilla (1.20.3+) | Paper / Purpur | Fabric (纯净端) | NeoForge / Forge |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: |
| **OS 物理层** | CPU 占用率 (%) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) |
| | 常驻内存 (RSS / MB) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) |
| | 磁盘与网络 I/O 速率 | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) | **原生** (OS /proc) |
| **JVM 状态层** | 堆内存配额 (-Xmx/-Xms) | **原生** (启动参数) | **原生** (启动参数) | **原生** (启动参数) | **原生** (启动参数) | **原生** (启动参数) |
| | GC 频率与停顿 | **原生** (统一GC日志)| **原生** (统一GC日志)| **原生** (统一GC日志)| **原生** (统一GC日志)| **原生** (统一GC日志)|
| **游戏运行层** | **实时 TPS (理想 20.0)** | **不支持** ❌ | **原生** (`/tick`) | **原生** (`/tps`) | **受限** (`/tick`) | **受限** (`/tick`或依赖Mod)|
| | **实时 MSPT (毫秒/Tick)**| **不支持** ❌ | **原生** (`/tick`) | **原生** (`/mspt`) | **受限** (`/tick`) | **受限** (`/tick`或依赖Mod)|
| | 在线玩家人数与名字 | **原生** (`/list`) | **原生** (`/list`) | **原生** (`/list`) | **原生** (`/list`) | **原生** (`/list`) |
| | **玩家网络延迟 (Ping ms)**| **不支持** ❌ | **不支持** ❌ | **原生** (`/ping`) | **不支持** ❌ | **不支持** ❌ |
| | 活跃区块总数 (Chunks) | **不支持** ❌ | **受限** | **原生** (Bukkit) | **不支持** ❌ | **不支持** ❌ |
| | 活跃实体总数 (Entities) | **不支持** ❌ | **受限** | **原生** (Bukkit) | **不支持** ❌ | **不支持** ❌ |
| **生态专属层** | 插件列表 (`/plugins`) | ❌ (无插件体系) | ❌ (无插件体系) | **原生** (`/plugins`)| ❌ (无插件体系) | ❌ (无插件体系) |
| | 模组生命周期阶段 | ❌ (无模组体系) | ❌ (无模组体系) | ❌ (无模组体系) | **受限** (仅Knot加载)| **原生** (完整FML阶段)|

#### 2. 差异成因深度剖析
- **官方原版（<= 1.20.2）的设计黑盒**：
  Mojang 官方在 1.20.2 及之前版本中，**没有内置任何查询 TPS 或单 Tick 耗时的指令**。若下发 `/tps` 会直接返回 `Unknown command`。只有在服务器发生严重卡顿落后时，原版才会偶尔在控制台抛出一行警告：`Can't keep up! Running 2450ms or 49 ticks behind`。
- **官方原版（1.20.3+）的指令救场**：
  Mojang 在 1.20.3 原生引入了 `/tick` 指令集（如 `/tick query`），返回 `Target tick rate: 20.0. Average tick time: 14.2ms`，解决了高版本原版与纯净 Fabric 的 TPS 采集困难。
- **Paper / Purpur 的天然完备性**：
  Bukkit 架构长期面向大型服，内置了开箱即用的 `/tps`（提供 1m, 5m, 15m 三段统计）与 `/mspt`，数据最全面精准。
- **NeoForge / Forge 的模组依赖性**：
  底座自身不随意扩展原版命令，因此默认无专用 `/tps`，但通常小团队开服会加装性能模组（如 `Spark`、`FTB Chunks`），存在模组命令可消费。

#### 3. MCS 四级自适应降级探测流水线 (Graceful Degradation)
为确保任何 Loader、任何版本在 MCS 控制台和监控大屏上都能正常渲染、绝不崩溃报错，监控调度器采取分级尝试策略：

```text
[监控数据采样请求 (每 3 秒)]
       │
       ▼
 [第一级: OS 进程硬指标] ──► 100% 采集成功 (CPU% / RSS常驻内存 / 磁盘IO) ──► 任何 Loader 均有真实曲线
       │
       ▼
 [第二级: 协议级玩家采集] ──► 提取控制台 /list ──► 100% 采集成功 (在线人数 / 玩家名称列表)
       │
       ▼
 [第三级: 游戏 TPS/MSPT 提取]
       ├── (优先尝试) Paper 原生 /tps 与 /mspt ────► 命中则高保真渲染三段 TPS
       ├── (次选尝试) 现代原版 1.20.3+ /tick query ─► 提取实时 Average tick time 并折算 TPS
       ├── (三选尝试) 探测第三方模组命令 (/spark tps) ► 命中则提取
       └── (保底降级) 监测日志 Can't keep up 频率 ──► 计算近似掉帧度，无卡顿时恒定显示 20.0 (估算)
       │
       ▼
 [第四级: 活跃区块与维度嗅探] ──► 通过 WorldManager 扫描活跃 .mca 修改时间 ──► 零性能损耗展示活跃维度
```

---

### 3.7 Minecraft 自身观测与控制能力协商模型 (Capability Negotiation Model)

为了让前端 UI 准确知道“当前实例能看什么、能控什么”，系统建立了**动态能力协商引擎（Capability Engine）**。它在实例注册或每次启动就绪时，基于 Loader 类型、MC 版本及已安装的模组/插件动态计算出《能力集报告》，前端根据该报告动态开启/置灰/隐藏相应的功能模块。

#### 1. 能力集数据模型 (`InstanceCapabilities`)

```rust
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MinecraftInstanceCapabilities {
    pub instance_id: String,
    pub loader: ModLoaderType,
    pub mc_version: String,
    
    /// 1. 游戏内部状态观测能力 (Observation)
    pub observation: ObservationCapabilities,
    
    /// 2. 游戏内部控制能力 (Control)
    pub control: ControlCapabilities,
    
    /// 3. 当前激活的能力增强驱动源 (Active Providers)
    pub active_providers: Vec<CapabilityProviderBadge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObservationCapabilities {
    /// 是否具备精确到小数点的实时 TPS (如 20.0, 19.8)
    pub has_realtime_tps: bool,
    /// 是否具备每 Tick 耗时统计 (MSPT，毫秒/Tick)
    pub has_realtime_mspt: bool,
    /// 玩家列表是否携带真实往返延迟 (Ping ms)
    pub has_player_latency_ping: bool,
    /// 是否具备各维度详细活跃区块数拆分 (Dimension Chunk Breakdown)
    pub has_dimension_chunk_breakdown: bool,
    /// 是否具备实体密度分布与异常堆叠追踪
    pub has_entity_density_tracking: bool,
    /// 是否支持生成高级性能火焰图/采样剖析 (Profiler)
    pub has_performance_profiler: bool,
    /// TPS 采集的具体技术来源
    pub tps_source: TpsSourceKind, // PaperNative | TickCommand | SparkMod | EstimatedLogFallback
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlCapabilities {
    /// 标准输入控制台实时交互通道 (stdin)
    pub has_interactive_stdin: bool,
    /// 具备 RCON 远程指令协议支持
    pub has_rcon: bool,
    /// 支持原版维度级强制加载区块 (/forceload)
    pub has_forceload_command: bool,
    /// 支持游戏主频动态调速 (/tick rate, 1.20.3+)
    pub has_tick_rate_control: bool,
    /// 具备白名单增删改查管理
    pub has_whitelist_control: bool,
    /// 具备模组领地划分与常载区块管理 (如 FTB Chunks 提供的常载/认领管理)
    pub has_chunk_claim_control: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityProviderBadge {
    pub provider_name: String,     // "Paper Core", "Spark Profiler", "FTB Chunks", "Vanilla 1.20.4"
    pub provider_type: ProviderKind,// NativePlatform | CompanionMod | BukkitPlugin
    pub description: String,
}
```

#### 2. 原版 (Vanilla) 极简无侵入策略 (Zero-Magic Policy)
- **明确边界**：**原版既然原生不支持模组与插件，MCS 坚决不使用任何黑魔法（如 Java Agent 字节码动态注入）强行入侵**，以保障原版的绝对稳定与纯粹。
- **原版基本能力界定**：
  - **观测面**：操作系统级硬指标（CPU、RSS 物理内存、磁盘 I/O）+ 控制台 `/list` 在线玩家名录 + 1.20.3+ `/tick query` 原生查询（或日志落后报警反推）；
  - **控制面**：标准标准输入交互通道 (`stdin`)，原版自带管理指令（`/op`, `/whitelist`, `/difficulty`, `/stop`）。
- **前端呈现**：能力协商判定 `has_bridge: false`，自动隐藏“性能剖析”、“区块领地热图”等高级面板，界面呈现干净利落的原版仪表盘。

---

### 3.8 统一伴生桥接工程架构 (`mc-bridge` Unified Architecture)

为了彻底终结过去依赖零散第三方模组（Spark、FTB Chunks 等）导致不同 Loader 规则不一、难以维护的困境，MCS 确立了**自研统一的 `mc-bridge` 服务端伴生体系**。原 `neoforge-bridge` 升级为此统一项目，负责为所有支持模组/插件的 Loader 提供**标准统一的 IPC 接口协议与基本一致的高级观测/控制能力**。

```text
                               ┌────────────────────────────────┐
                               │   MCS 后端 (Rust / Tokio)       │
                               └──────────────┬─────────────────┘
                                              │ 统一 IPC 协议 (UDS / Loopback JSON-RPC)
                               ┌──────────────▼─────────────────┐
                               │      mc-bridge 统一协议入口     │
                               └──────────────┬─────────────────┘
                                              │
                       ┌──────────────────────┴──────────────────────┐
                       │           bridge-common (核心跨端公共库)    │
                       │   - 协议序列化 / 命令路由 / 环形采样缓冲区  │
                       │   - Tick 监控抽象 / 内存指标 / 线程安全调度 │
                       └──────┬──────────────┬──────────────┬────────┘
                              ▼              ▼              ▼
                       ┌─────────────┐┌─────────────┐┌─────────────┐
                       │bridge-bukkit││bridge-neoforge│bridge-fabric│
                       │ (Paper插件) ││(NeoForge模组)││(Fabric模组) │
                       └─────────────┘└─────────────┘└─────────────┘
```

#### 1. 跨 Loader 代码复用架构 (Code Reuse Pattern)
采用分层 Gradle 多项目模块化架构：
- **`bridge-common`（公共核心层，纯 Java 编写，零平台依赖）**：
  - 承载与 MCS 后端的**统一 IPC 通信引擎**（Unix Domain Socket 或本地 TCP 通道）；
  - 统一数据契约的 JSON 编解码（`TelemetrySnapshot`, `CommandRequest`, `CommandResponse`）；
  - 内存无锁环形采样器（无性能损耗采集最近 120 个 Tick 耗时曲线）；
  - 抽象事件与服务接口（`ServerLifecycleListener`, `TickMonitor`, `DimensionAccessor`, `PlayerInspector`）。
- **平台适配层（Platform Adapters）**：
  - **`bridge-bukkit`**：编译为标准 Bukkit 插件（`.jar`），放入 `plugins/`，基于 Bukkit API 与 Paper 专有接口（若有）实现，服务于 Paper / Purpur / Spigot；
  - **`bridge-neoforge`**：编译为 NeoForge 模组，放入 `mods/`，挂载在 NeoForge EventBus 上，服务于现代 NeoForge 生态；
  - **`bridge-forge`**：编译为 Forge 模组，放入 `mods/`，挂载在 Forge EventBus 上，服务于 1.12.2 ~ 1.20.1 传统模组生态；
  - **`bridge-fabric`**：编译为 Fabric 模组，放入 `mods/`，基于 Fabric Lifecycle Events 与轻量 Mixin 实现。

#### 2. 版本兼容性抽象与防炸服保障 (Version Compatibility Guard)
Minecraft 频繁的版本更迭会导致混淆映射（Mappings）与内部类名剧烈变动，为此设立三大兼容性铁律：
1. **优先依赖公共官方 API**：
   - 绝不直接依赖非稳定的私有混淆字段；
   - 在 Bukkit 侧严格使用公共 Bukkit API，在 NeoForge/Fabric 侧严格基于 Loader 提供的稳定公共事件总线（ServerStarting, ServerStopping, ServerTickEvent）；
2. **轻量版本适配层 (Version Shims)**：
   - 针对不同 MC 版本（如 1.12.2 vs 1.20.4 vs 1.21）获取世界维度列表或玩家 Ping 延迟的语法差异，封装在极小的 `VersionShim` 接口中，每个大版本对应独立实现，主逻辑保持 100% 复用；
3. **安全沙箱与主线程保护 (Thread Safety)**：
   - 所有采集与网络 IPC 通信均在独立的守护线程运行，仅在需要访问游戏世界状态时通过 Loader 的调度器（如 `ServerTickEvent` 尾部）进行毫秒级快照读取，**绝对禁止阻塞游戏主线程**，保障 0 TPS 损耗。

#### 3. 模组/插件的一键注入与交付逻辑 (Seamless Deployment)
- **开箱即用（一键伴生）**：
  - 当实例为 Paper / NeoForge / Forge / Fabric 且用户启用增强监控时，MCS 安装与启动器会自动从预构建的发行库中，将对应 Loader 版本的 `mc-bridge-{loader}.jar` 原子放置到实例的 `plugins/` 或 `mods/` 目录；
  - 命名统一规范为 `.mcs_bridge_{loader}.jar`；
- **状态自检与热握手**：
  - 实例开机后，`mc-bridge` 会在 1 秒内通过 UDS 向 MCS 发送握手包（`HandshakeHello`）；
  - MCS 收到握手后，自动将实例能力集标记为 `has_bridge: true`，前端瞬间点亮高保真监控大屏；若未安装，平滑降级为原版基础视图。


#### 4. MCS 与 mc-bridge 统一 IPC 协议契约规范 (IPC Protocol Specification)
MCS 后端（Rust）与位于 JVM 内部的 `mc-bridge` 之间统一通过 **实例私有 Unix Domain Socket (`.mcs/bridge.sock`)** 交换结构化数据帧。启动时 MCS 动态签发一次性握手密钥并注入环境变量 `MCS_BRIDGE_SECRET`。

- **握手鉴权帧 (Handshake)**：
  ```json
  // Client (mc-bridge) -> Server (MCS)
  {
    "type": "hello",
    "secret": "d8a1c9e...",
    "loader": "NeoForge",
    "loader_version": "20.4.167",
    "mc_version": "1.20.4",
    "bridge_version": "0.1.0"
  }
  ```
- **遥测数据推送帧 (Telemetry Push，每 3 秒自动上报)**：
  ```json
  // Client (mc-bridge) -> Server (MCS)
  {
    "type": "telemetry",
    "timestamp": 1716000000,
    "tps": 20.0,
    "mspt": 14.2,
    "online_players": [
      { "name": "Steve", "uuid": "...", "ping_ms": 28, "dimension": "minecraft:overworld" }
    ],
    "dimensions": [
      { "id": "minecraft:overworld", "loaded_chunks": 441, "loaded_entities": 85 },
      { "id": "twilightforest:twilight_forest", "loaded_chunks": 121, "loaded_entities": 34 }
    ]
  }
  ```
- **结构化控制请求与响应 (Command & Maintenance)**：
  ```json
  // Server (MCS) -> Client (mc-bridge)
  { "id": "req_101", "type": "exec_command", "command": "whitelist add Alex" }

  // Client (mc-bridge) -> Server (MCS)
  { "id": "req_101", "type": "command_result", "success": true, "output": "Added Alex to the whitelist" }
  ```
- **安全维度卸载握手帧 (Dimension Reset Preparation)**：
  当执行独立维度重置前，MCS 发送 `{ "type": "prepare_dimension_unload", "dimension_id": "twilightforest:twilight_forest" }`，`mc-bridge` 负责先在主线程将该维度的区块安全踢出内存并 flush 写盘，返回 ack 后 MCS 才执行物理文件清理，彻底规避文件被 JVM 锁死或内存脏写。
---

## 4. 实时管理与双向控制台架构 (Interactive Console & Control)

```text
  [Web Browser] ◄───(WebSocket: JSON Log Frame)───┐
                                                   │
  [Web Browser] ────(WebSocket: Input Command)───►├─► [Log & Stream Hub]
                                                   │   ├── Broadcast Sender (tokio::broadcast)
  [REST API]    ────(POST /command)───────────────┘   ├── Ring Buffer (最新 2000 行)
                                                       └── Stdin Writer (AsyncWriteExt)
```

### 4.1 控制台标准输出处理管线 (Stdout / Stderr Pipeline)
1. **流式分行解析**：
   通过 `tokio::io::BufReader::lines()` 异步非阻塞逐行消费子进程输出流。
2. **三轨处理机制**：
   - **第一轨（持久化落盘）**：保持原始输出直接写入实例目录下的 `logs/latest.log`（保留 MC 原生颜色代码与时间戳）；
   - **第二轨（内存环形缓冲区）**：维护定长 2,000 行的 `VecDeque<ConsoleLogLine>`，当新用户打开 Web 控制台时，秒级回放最近历史；
   - **第三轨（WebSocket 实时广播）**：基于 `tokio::sync::broadcast` 通道无锁分发给当前所有连接的 Web 客户端。
3. **敏感凭据动态脱敏 (Sensitive Redaction)**：
   在向 WebSocket 广播与接口输出前，经由安全过滤器自动替换敏感信息：
   - RCON 密码、数据库连接字符串、外部 API Key 统一转为 `[REDACTED]`。

### 4.2 控制台命令下发通道 (Stdin Channel)
- **并发互斥控制**：写通道由 `Mutex<ChildStdin>` 保护，避免多管理员并发输入导致命令字符交织；
- **回车规整与编码保障**：自动校验命令尾部 `\n`，强制以 UTF-8 编码向管道冲刷（`flush()`）。


### 4.3 日志洪峰反压与抑制保护 (Log Flood & Backpressure Guard)
- **痛点场景**：某些报错模组或死循环 Bug 会在 1 秒内向终端狂刷数万行错误堆栈，导致 Tokio 广播队列滞后丢包（`Lagged`），并直接击垮前端浏览器的 DOM 渲染导致网页崩溃。
- **服务端抑制器 (Flood Throttler)**：
  - 单实例每秒广播限制阈值（如单秒最多 200 行日志）；
  - 当检测到同一错误特征高频重现超过阈值时，自动开启合并抑制，向客户端下发汇总提示行：
    `[MCS LogGuard] Suppressed 1,420 rapid duplicate error lines in 1.0s...`
  - 原始无损日志仍全量异步刷盘至 `logs/latest.log`，保障排查完整性的同时守护网络与前端 UI 稳定性；
- **前端虚拟滚动渲染 (Virtual Windowing)**：
  - Web 终端组件采用虚拟化渲染，固定只挂载当前视口对应的 50~80 个 DOM 节点，海量日志回放毫秒级丝滑无卡顿。

### 4.4 网页与游戏内双向聊天桥接 (Web-to-Game Chat Bridge)
- 当实例装载了 `mc-bridge` 时，控制台交互从单纯的“黑底终端”升级为带有“游戏聊天室”的协同体验：
  - 游戏内玩家聊天触发 `PlayerChatEvent`，通过 UDS 秒级推送到 Web 端，服主无需开游戏即可在手机/网页端清晰查看玩家聊天上下文；
  - 服主在 Web 专属聊天框输入内容，桥接器自动以 `[Server / Admin] <Message>` 的原生广播格式下发给全服玩家。


### 4.5 原生级指令 `/tab` 自动补全架构 (Brigadier Tab-Completion Engine)

在传统网页管理面板中，控制台通常只能“黑框盲打”或仅能在前端生硬写死几条原版基础命令，一旦面对模组服（如 `/create`, `/ftbchunks`, `/execute in ...`）以及动态参数（在线玩家名、已注册维度、方块/物品ID）时便彻底失效。

为了在 Web 浏览器中**百分之百复刻 Minecraft 原生客户端按 Tab 补全的无缝体验**，MCS 构建了**基于 Brigadier 抽象语法树（AST）的动态双轨补全管线**。

```text
  [Web 控制台输入框] ────(按 Tab / 输入变化)────► [WebSocket Client]
                                                      │
                                                      ▼
  [MCS 后端 Gateway] ◄───(JSON: tab_complete)─────────┘
          │
          ├──► (实例装载 mc-bridge 时) ──► 派发给 JVM 原生 Brigadier 引擎 ──► 100% 官方一致补全
          │                                     │
          │                                     ▼
          │                            [返回 Suggestions 候选集]
          │                            (包含 text / tooltip / range)
          │                                     │
          └──► (Vanilla 纯净无桥接时) ──► 降级为离线语法树 + 动态参数注入 ──────┘
                                                │
                                                ▼
  [Web 前端像素浮层渲染] ◄───(WS: tab_suggestions)───┘
```

#### 1. 通道 A：装载 `mc-bridge` 时的原生级完全复刻 (100% Native Fidelity)
- **底层原理**：
  Minecraft 1.13+ 全面采用 Mojang 自研的 **Brigadier** 作为命令分发器，每个指令都是树状节点（字面量节点、实体参数、维度参数等）。游戏客户端在聊天框按 Tab 时，本质上也是向服务端请求获取 `Suggestions`。
- **协议链路**：
  1. 用户在 Web 控制台输入 `/execute in twi` 并按下 `Tab`；
  2. 前端通过 WebSocket 向 MCS 发送补全请求帧：
     ```json
     { "type": "tab_complete", "buffer": "/execute in twi", "cursor": 18 }
     ```
  3. MCS 通过 UDS 发送给 `mc-bridge`，桥接器直接调用服务端主线程的 `CommandDispatcher`：
     ```java
     ParseResults<CommandSourceStack> parse = dispatcher.parse(buffer, server.createCommandSourceStack());
     CompletableFuture<Suggestions> suggestions = dispatcher.getCompletionSuggestions(parse, cursor);
     ```
  4. 几毫秒内即可得到官方引擎计算出的 `Suggestions`，原样序列化回传给前端：
     ```json
     {
       "type": "tab_suggestions",
       "range": { "start": 12, "end": 18 },
       "suggestions": [
         { "text": "twilightforest:twilight_forest", "tooltip": "暮色森林自定义维度" }
       ]
     }
     ```
- **核心体验优势**：
  - **动态感知全模组**：无论是原版还是任何第三方模组添加的指令、子参数、实体选择器（`@a`, `@p[distance=..5]`），补全结果与你在游戏客户端中按 Tab **逐字逐句完全一致**！
  - **动态参数补全**：实时感知当前在线玩家名、当前加载的全部维度 ID、当前安装的模组物品 ID。

#### 2. 通道 B：Vanilla 纯净原版无桥接时的智能降级补全
- 原版服务端未安装 `mc-bridge` 时，MCS 采用**离线语法树 + 运行时动态探测**：
  - **离线语法树**：MCS 后台内置对应 MC 版本的原版 Brigadier 命令定义清单，覆盖原版全量基础命令与子参数；
  - **动态参数注入**：将已通过 `/list` 采集的在线玩家名注入到 `<targets>` 节点，将通过 `WorldManager` 扫描到的已知维度注入到 `<dimension>` 节点；
  - 同样保证原版服拥有极高的补全可用度。

#### 3. Web 前端像素风浮层与键盘交互高保真复刻
- **视觉风格**：严格采用 Minecraft 原生深灰色半透明、像素描边样式浮层，跟随输入框光标动态定位；
- **双行提示排版**：
  - 候选列表项（左侧显示命令补全词，右侧显示黄色方括号参数说明，如 `<targets> [location]`）；
  - 若有官方悬浮提示，在浮层下方显示原生的详细 Tooltip 文本；
- **全套快捷键操作**：
  - `Tab` / `Shift+Tab`：在候选列表中循环正向/逆向高亮下一个词；
  - `↑` / `↓` 方向键：直接上下导航选择候选项；
  - `Enter`（有补全时）：确认上屏补全（光标自动后移一位并补全空格），不立即发送执行命令；再次按下 `Enter` 才是发送执行；
  - `Esc`：关闭补全候选浮层。

---

## 5. 性能监控与遥测架构 (Telemetry Architecture)

性能监控系统以 **3 秒为周期** 异步采样，并在内存中保留 **最近 60 个数据点（3 分钟滑动窗口）** 供前端实时渲染性能图表。

```
                    ┌──────────────────────────────────┐
                    │      Telemetry Sampler (3s)      │
                    └────────────────┬─────────────────┘
         ┌───────────────────┼───────────────────┐
         ▼                   ▼                   ▼
  ┌──────────────┐    ┌──────────────┐    ┌──────────────┐
  │ 操作系统层   │    │  JVM 运行层  │    │  游戏世界层  │
  │ CPU / RSS    │    │ 堆内存 / GC  │    │  TPS / MSPT  │
  │ IOPS / Net   │    │ 线程总数     │    │  在线玩家/实体│
  └──────────────┘    └──────────────┘    └──────────────┘
```

### 5.1 监控指标定义

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceMetricsSnapshot {
    pub timestamp_secs: u64,
    pub instance_id: String,
    
    // 1. 操作系统物理进程指标
    pub cpu_usage_percent: f32,       // 进程 CPU 占用率 (0% ~ 800% 依核心数)
    pub memory_rss_mb: u64,           // 物理常驻内存占用
    pub memory_vms_mb: u64,           // 虚拟内存大小
    pub disk_read_bytes_per_sec: u64, // 磁盘读速率
    pub disk_write_bytes_per_sec: u64,// 磁盘写速率

    // 2. JVM 堆内存与状态
    pub jvm_heap_used_mb: u64,        // 当前堆内存使用量
    pub jvm_heap_max_mb: u64,         // 设定的最大堆内存 (-Xmx)
    pub jvm_heap_usage_percent: f32,  // 堆内存使用比率

    // 3. 游戏与世界遥测指标
    pub tps: f32,                     // 游戏 Tick 速率 (理想 20.0)
    pub mspt: f32,                    // 单 Tick 平均耗时 (< 50ms 视为流畅)
    pub online_players_count: usize,  // 在线玩家总数
    pub max_players_limit: usize,     // 最大玩家容量
    pub loaded_chunks_count: usize,   // 全球活跃区块总数
    pub loaded_entities_count: usize, // 活跃实体总数
}
```

### 5.2 监控采集途径设计
1. **OS 进程级指标**：直接读取 Linux `/proc/{pid}/stat` 与 `/proc/{pid}/status`（零外部依赖，毫秒级开销），提取精确的 CPU Tick 增量与 VmRSS。
2. **游戏性能指标（TPS / 玩家）**：
   - **无 Mod/插件环境（Vanilla）**：控制台静默下发 `/list` 提取在线玩家列表；通过日志中的周期性警告（如 `Can't keep up! Did the system time change, or is the server overloaded? Running 2450ms or 49 ticks behind`）计算卡顿偏差；
   - **Paper / 模组环境**：通过 RCON 或内部控制台发送 `/tps` 快速正则匹配：`§620.0, §620.0, §620.0`。

### 5.3 智能看门狗与自动防护策略 (Watchdog & Health Supervisor)
- **假死检测 (Deadlock / Hang Watchdog)**：
  若服务器处于 `Running` 状态超过 60 秒既没有产生任何输出日志，且 CPU 占用持续接近 0% 或持续占满 100% 且不响应控制台空行命令，触发“服务疑似假死告警”；
- **内存溢出熔断预警**：
  当 `memory_rss_mb` 达到物理限额且持续 3 次采样堆使用率 > 95% 时，触发界面红色告警，建议扩容内存或重启；
- **崩溃自动恢复策略 (Auto-Restart Policy)**：
  可配置项 `auto_restart_on_crash: bool`。为防止无限循环崩溃，设立**熔断器规则**：若 5 分钟内连续崩溃超过 3 次，停止自动拉起，保持 `CRASHED` 状态并推送故障诊断报告。


### 5.4 进程退出码 (Exit Codes) 诊断矩阵
当子进程退出时，看门狗通过退出码快速定性事故级别：

| 退出码 | 信号/含义 | 事故归因分析 | 实例最终状态 |
| :--- | :--- | :--- | :--- |
| **0** | `SUCCESS` | 正常执行 `/stop` 关机完成 | `STOPPED` |
| **130** | `SIGINT (128+2)` | 收到键盘 Ctrl+C 信号平滑退出 | `STOPPED` |
| **143** | `SIGTERM (128+15)` | 收到系统优雅终止信号停机 | `STOPPED` |
| **137** | `SIGKILL (128+9)` | **Linux OOM Killer 强杀**（常驻物理内存超出宿主机极限或容器限制） | `CRASHED` (高亮提示 OOM 杀进程) |
| **1** | `GENERAL_ERROR` | 模组依赖缺失、配置语法严重错误、Java 主版本不匹配 | `CRASHED` (触发诊断器解析最新日志) |
| **2** | `INVALID_ARGS` | 命令行参数格式不合法（如 Loader 参数缺失、非法 flag） | `CRASHED` (提示检查启动参数) |
| **139** | `SIGSEGV (128+11)`| JVM 发生底层段错误/JNI Native 崩溃（如底层图形库/加速模组冲突） | `CRASHED` (提示检查 hs_err_pid 日志) |

### 5.5 网络层在线嗅探探针 (Minecraft SLP Probe)
除了内部进程和 UDS 遥测，MCS 定期通过本地 TCP 对 `server-port` 发起一次轻量级 **Minecraft Server List Ping (SLP 原生协议握手)**：
- 发送原版 `0x00` 握手与 `0x00` 状态请求包；
- 提取返回的原版 JSON 状态：当前 MOTD、真实在线/最大人数、协议版本与游戏服务器往返响应延迟（Ping RTT）；
- **公网可达性确证**：只有当 SLP 探针成功握手且进程存活时，系统才正式点亮前端的“网络已就绪 (Connectable)”绿灯。

---

## 6. 优雅停机与进程销毁编排 (Graceful Shutdown Pipeline)

当管理员触发“停止服务器”或宿主机关闭容器时，执行三级安全关停流程：

```text
[触发关停] 
    │
    ▼
(第一阶段: 协议停机) ──► 发送 stop\n ──► 等待世界存盘与进程自行退出 (最长 30s)
    │                                          │ (在 30s 内退出)
    │ (超时未退出)                              ▼
    ▼                                      [安全退出成功]
(第二阶段: 终止信号) ──► 发送 SIGTERM (kill -15) ──► 等待落盘 (最长 10s)
    │                                          │ (在 10s 内退出)
    │ (仍未退出)                                ▼
    ▼                                      [清理退出成功]
(第三阶段: 强制销毁) ──► 发送 SIGKILL (kill -9)  ──► 强制销毁僵尸进程
```

---

## 7. 运行前/运行中诊断与崩溃报告智能分析 (Crash & Diagnostic Analyzer)

当服务端出现开机即退、启动中途挂死或运行期间因异常退出（状态流转为 `CRASHED`）时，系统启动智能诊断分析管线，免去管理员面对数千行晦涩 Java 报错栈的排查成本。

### 7.1 双源错误定位采集机制 (Error Ingestion)
1. **第一源（结构化崩溃报告优先）**：
   - 自动扫描实例目录下的 `crash-reports/` 文件夹；
   - 识别以 `crash-YYYY-MM-DD_HH.mm.ss-{server|client|fml}.txt` 命名的崩溃报告，按文件修改时间排序定位最新一份；
   - 提取崩溃原因（`Description: ...`）、发生线程、触发模组（`-- MOD {mod_id} --`）及核心异常栈。
2. **第二源（最新日志逆向扫描兜底）**：
   - 若进程非零退出但未触发崩溃报告（例如 JVM 直接 OOM 退出或系统信号终止），逆向扫描 `logs/latest.log` 末尾 1,000 行；
   - 提取带有 `[FATAL]`、`[ERROR]`、`Exception in thread` 以及 `Caused by:` 的完整异常块。

### 7.2 智能故障特征知识库 (Heuristic Pattern Engine)

系统内置常见 Minecraft 典型故障模式库，将技术堆栈自动翻译为**人类可读的归因分析与一键自愈建议**：

| 故障类别 | 签名特征 (Regex Signature) | 故障归因分析 | 建议自愈操作 |
| :--- | :--- | :--- | :--- |
| **Java 版本错配** | `UnsupportedClassVersionError: .* has been compiled by a more recent version of the Java Runtime \(class file version (\d+)\)` | 模组编译于更高版本的 Java，当前实例绑定的 Java 版本过低 | 提取目标类版本（如 65 对应 Java 21），提示前往实例概览中一键切换至匹配的 Java 运行时 |
| **Java 堆内存溢出** | `java.lang.OutOfMemoryError: Java heap space` | JVM 设定的最大堆内存不足以加载庞大模组资产 | 提示前往 JVM 参数面板将 `-Xmx` 调大（如从 2G 调整至 4G 或 6G） |
| **端口已被占用** | `java.net.BindException: Address already in use` | `server.properties` 中指定的 `server-port` 已被其他运行中实例或宿主机进程监听 | 提示修改 `server-port` 或在管理列表中停用冲突的实例 |
| **FML 模组依赖缺失** | `Missing or unsupported mandatory dependencies:\s+Mod ID: '([^']+)', Requested by: '([^']+)', Expected range: '([^']+)', Actual version: '([^']*)'` | 模组 B 依赖模组 A，但实例中未安装模组 A 或版本不满足要求 | 精确提取缺失的 Mod ID 与版本区间，提示前往模组管理页面在线加装或升级对应依赖 |
| **Fabric 依赖未满足** | `net.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other` | Fabric 模组前置缺失（如缺少 Fabric API 或版本冲突） | 提取冲突 Mod 列表，提示加装依赖或剔除不兼容模组 |
| **纯客户端模组混入** | `java.lang.NoSuchMethodError: net.minecraft.client.` 或类加载失败 | 纯客户端渲染模组（如 Sodium, Oculus, Iris 等）被误装入纯服务端 | 提示前往模组管理页面将对应模组状态切换为禁用（`.disabled`） |
| **世界存档区块损坏** | `Corrupt chunk at \[(-?\d+), (-?\d+)\]` 或 `Chunk file at .* is incomplete` | 异常掉电导致特定区块 `.mca` 损坏 | 提示定位受损维度（如 `DIM-1` 或模组维度），建议从统一备份中恢复，或单独执行维度重置 |

### 7.3 诊断输出数据模型 (`DiagnosticReport`)

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticReport {
    pub instance_id: String,
    pub timestamp_secs: u64,
    pub source_type: DiagnosticSourceType, // CrashReportFile | LatestLog
    pub source_file: String,
    pub issue_category: String,           // "JavaMismatch" | "OutOfMemory" | "MissingDependency" | "PortConflict" | "Unknown"
    pub summary: String,                  // 人类可读简短说明
    pub root_cause: String,               // 根因分析
    pub suggested_actions: Vec<String>,   // 明确的修复建议清单
    pub culprit_mod: Option<String>,      // 罪魁祸首模组名 (若有)
    pub raw_snippet: String,              // 截取的原始核心错误日志段落
}
```

---

## 8. RESTful & WebSocket API 接口规范

所有运行时接口统一定义在 `/api/instances/{id}/runtime/`：

### 7.1 生命周期控制端点
- **`POST /api/instances/{id}/runtime/start`**
  - **行为**：自动先执行 `PreflightChecker` 预飞自检。若有阻断性 Failed（如端口冲突/未同意 EULA），直接拒绝并返回 400 与检查项；通过后拉起进程切换为 `Starting`。
- **`POST /api/instances/{id}/runtime/stop`**
  - **行为**：触发 30s 优雅停服流水线。
- **`POST /api/instances/{id}/runtime/restart`**
  - **行为**：执行安全 stop，等待彻底停止后立即执行 start。
- **`POST /api/instances/{id}/runtime/kill`**
  - **行为**：紧急情况强制发送 SIGKILL。

### 7.2 控制台与命令端点
- **`POST /api/instances/{id}/runtime/command`**
  - **请求体**：`{ "command": "op Steve" }`
  - **响应**：`{ "success": true, "timestamp": 1716000000 }`
- **`GET /api/instances/{id}/runtime/logs/tail?lines=500`**
  - **响应**：返回内存环形缓冲区中最新的 500 行日志文本。

### 7.3 WebSocket 实时双工信道
- **`WS /api/instances/{id}/runtime/ws`**
  - **协议消息帧设计**：
    ```json
    // 服务端下发日志帧
    {
      "type": "log",
      "data": {
        "timestamp": 1716000000,
        "level": "INFO",
        "raw_text": "[12:00:00] [Server thread/INFO]: Done (12.3s)! For help, type \"help\""
      }
    }
    
    // 服务端下发性能帧 (每 3 秒)
    {
      "type": "telemetry",
      "data": {
        "cpu_usage_percent": 14.5,
        "memory_rss_mb": 2450,
        "tps": 20.0,
        "mspt": 18.2,
        "online_players": 3
      }
    }
    
    // 客户端上行命令帧
    {
      "type": "command",
      "data": {
        "command": "say Hello Minecraft"
      }
    }
    ```


### 8.4 智能诊断与排错端点
- **`GET /api/instances/{id}/runtime/diagnostics/latest-crash`**
  - **响应**：返回经知识库分析后的 `DiagnosticReport` 结构（含归因分类、定位文件、解决指引、罪魁祸首模组与日志关键段落）。


### 8.5 指令自动补全端点 (Tab Completion)
- **`GET /api/instances/{id}/runtime/command/tab-complete?buffer={buffer}&cursor={cursor}`**
  - **响应**：
    ```json
    {
      "range": { "start": 12, "end": 18 },
      "suggestions": [
        { "text": "twilightforest:twilight_forest", "tooltip": "暮色森林自定义维度" },
        { "text": "minecraft:the_nether", "tooltip": "下界" }
      ]
    }
    ```
