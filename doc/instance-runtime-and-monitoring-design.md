# MCS 实例启动、实时运行与监控架构设计规范 (Instance Runtime & Telemetry Architecture)

> **历史 Bridge MVP 验收快照（2026-07，非当前全仓库测试结果）**：当时交付是 Rust 后端 + Java 17 / Minecraft **1.20.4** / NeoForge **20.4.237** / bridge **0.1.1** / IPC **1**，没有接入该能力的前端实现（仓库现有 React 模拟交互原型不等于运行时集成）。**bridge IPC 无需认证**，不签发或验证 secret/token；保留私有 UDS 权限，hello/ack 的 protocol、run_id 与精确版本校验仅用于正确性，不改动外部 MiniAuth。最终 no-auth 版本已通过完整 Gradle 重建（hash 一致）、**72 项 Rust all-targets 测试**、真实 Rust manager test 15、Java 真实服集成及 probes、最终 CLI import/select。JAR **20,230 bytes**，SHA-256 **`0b5a40f5872d72d345a6de76366a0b26e7b8ba995400f3803b5cab99b84de3ca`**；artifact ID 为 `mc-bridge-neoforge-1.20.4-20.4.237-0.1.1`。`BridgeCredentials` 已改名 `BridgeSession`，通过 `session()` 获取；重复 cached timestamp 不刷新采样 freshness，已修复并测试。在线 bot/player 字段、profiler 与真实负载性能未测试。该轮没有新增 REST API、前端集成或持久 bridge registry，仅 core service methods 与 operator CLI；未部署或重启生产服务。完整验收和日志见 [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md)。保留的多 Loader、WebSocket/UI 与诊断背景不代表已实现。
>
> 代码工作区 `/data/srv/build/mcs`；运行数据根 `/data/srv/mcs`。路径、Java、资源与 bridge 限额由服务端配置治理，不允许用工作区作为实例根，亦不接受客户端任意指定制品仓库或 socket 路径。manager 使用绝对配置 `BridgeConfig.runtime_root`（默认 `/data/srv/mcs/data/bridge-runtime`）创建私有 per-run UDS 目录，不使用 `/tmp`。
>
> 容器部署尚未执行；现有 Compose 将 host `/data/srv/mcs/data` 映射到容器 `/data`。未来接入时须配置 `bridge_artifacts.store_dir=/data/bridge-artifacts` 与 **`bridge.runtime_root=/data/bridge-runtime`**（实际 IPC namespace 为 `bridge`，不是 `bridge_ipc`），或挂载同一绝对路径；不能落入容器临时可写层。当前 host-run 测试根路径不需因此更改。

> **当前应用层补充**：本轮已有实例注册/list/detail/start/stop/preflight/runs/recover HTTP API、在线 auth/admin 与应用实例/run SQLite，见 [第一阶段 API](stage1-api.md)。普通 running=spawn 非游戏 ready；重启隔离未知所有权，不收养/kill 存储 PID，recover 须管理员 confirm_stopped。本轮隔离五组合真实服 API 验收已通过，结果与限制见 [第一阶段验收](stage1-api.md#7-固定验收矩阵与证据状态)；NeoForge 使用既有 runtime 非 fresh install、生产 SSO 未验收，以下 Bridge 历史验收不替代本轮矩阵；完整 WS、Bridge REST 与持久 Bridge registry 仍未交付。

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
  /path/to/java17/bin/java -Xms2048M -Xmx6144M -XX:+UseG1GC @libraries/net/neoforged/neoforge/20.4.237/unix_args.txt nogui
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

### 3.4 传统模组端 (Legacy Forge 1.7.10 / 1.12.2 / 1.16.5；后续背景，非 bridge MVP)

- **核心执行体**：
  - 1.12.2 及以前：`forge-{mc}-{version}.jar`（传统独立 Universal Jar，通常由安装器直接生成）；
  - 1.17+：`@libraries/.../unix_args.txt`。
- **启动命令行示例 (1.12.2)**：
  ```bash
  /usr/lib/jvm/temurin-8-x86_64/jdk8u504-b01/bin/java -Xms2048M -Xmx4096M -jar forge-1.12.2-14.23.5.2859.jar nogui
  ```
- **运行特征**：
  - **旧版 Java 约束**：上述旧版 Forge 示例以 Java 8 为背景，实际按精确 MC/Forge/模组组合校验，不概括为所有 Forge 或 bridge 的强制要求；当前 NeoForge bridge MVP 明确使用 Java 17；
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

### 3.6 MVP 能力与降级边界

当前只实现 NeoForge 1.20.4 伴生桥接，其他 Loader 启动示例是背景，不是支持矩阵。Java 17 与 NeoForge 20.4.237 为当前构建目标，不推广为所有 1.20.x 兼容。

- OS CPU/RSS、JVM、TPS/MSPT、玩家、维度指标均需注明来源、采样时间与 stale/unknown；权限、进程退出或采样失败必须可表达缺失，不能承诺 100% 采集成功。
- 游戏数据通过桥接快照获取；按需在服务端线程读取世界、执行命令与调用 Brigadier，网络、JSON 和有界队列在 IPC 工作线程处理。不在主线程做 socket 等待或文件 I/O。
- `/tick query` 的目标 tick rate 和平均 tick 时间不等于实测 TPS；不能用其倒数、无 `Can't keep up` 日志或 `.mca` 修改时间伪造实时 TPS、加载区块或活跃维度。
- Vanilla 无 bridge 的控制仍可使用 stdin/RCON；二者没有原生命令补全接口。Vanilla 离线补全、Paper/Fabric/Forge 适配、聊天桥接与 UI 都延后，缺少能力时明确 unavailable。
- 采样周期目标 1–3 秒，保留有界窗口；主线程快照与命令工作量必须限额并基准测试。预算是待测目标，不承诺“零性能损耗”“0 TPS 损耗”或确定毫秒返回。

### 3.7 MVP 后端集成边界

`BridgeRuntime` 管理每次启动独立的私有 UDS（无需 bridge IPC 认证，保留文件系统权限和 hello/ack 正确性校验）、请求关联、超时、断连及 stale 快照；`InstanceManager` 管理实例状态、运行表、启动环境注入与退出清理。制品层 `BridgeArtifactManager` 仅接受本地发布包导入和精确版本选择，由调用者持有实例生命周期/VFS 锁并提供可信 loader/Java 事实。命令回执保留 output_truncated；补全 success:false 返回 RemoteRejected，不伪装为空候选成功。`acknowledge_crash` 仅允许已回收的死亡实例从 Crashed 转为 Stopped，不能替代停止/回收。当前未接入 Bridge 专用 REST API 或持久 bridge registry；新增普通实例应用 API 不改变这一边界。

能力协商是后端状态，不通过“收到 hello 就全部支持”推断。hello/ack 协议校验就绪（不是认证）、MC 世界启动就绪、SLP 本地服务可用是三个不同信号。启动失败、超时或断连不得使旧运行快照看似新鲜。

### 3.8 制品交付与安全维护

详见 [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md)。MVP 仅 NeoForge `mods/mcs-bridge-neoforge.jar`；不自动在线下载，不在启动时无条件覆写用户 jar。安装、升级、卸载只允许 **Stopped** 且无存活子进程，并持有同一状态锁直到事务结束。

**禁止热维度删除**：不存在 `prepare_dimension_unload` 成功后在线删除目录的安全协议；即使 flush/卸载 ack 也不能证明模组不再持有引用。维度重置、删除和恢复只在 Stopped 且进程回收后进行，校验维度路径、备份与 VFS 锁；本 MVP 无在线 dimension-delete/unload API。

---

## 4. 实时管理与双向控制台架构 (Interactive Console & Control)

> 除 4.5 后端补全外，本节 Web/UI/聊天描述为后续设计，不属于当前交付。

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
   - **第一轨（持久化边界）**：`logs/latest.log` 由 Minecraft/Log4j 自行维护，MCS 不覆盖或并发追加该文件。需要捕获 stdout/stderr 时使用独立的受限、轮转 MCS 文件，避免和游戏原生日志冲突；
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
  - 游戏原生日志由 Minecraft 自行写入 `logs/latest.log`；MCS 捕获日志独立轮转并设磁盘上限，满载时显式报告截断，不能承诺无限无损落盘；
- **前端虚拟滚动渲染 (Virtual Windowing)**：
  - Web 终端组件采用虚拟化渲染，固定只挂载当前视口对应的 50~80 个 DOM 节点，海量日志回放毫秒级丝滑无卡顿。

### 4.4 网页与游戏内双向聊天桥接 (Web-to-Game Chat Bridge)
- 当实例装载了 `mc-bridge` 时，控制台交互从单纯的“黑底终端”升级为带有“游戏聊天室”的协同体验：
  - 游戏内玩家聊天触发 `PlayerChatEvent`，通过 UDS 秒级推送到 Web 端，服主无需开游戏即可在手机/网页端清晰查看玩家聊天上下文；
  - 服主在 Web 专属聊天框输入内容，桥接器自动以 `[Server / Admin] <Message>` 的原生广播格式下发给全服玩家。


### 4.5 后端 Brigadier 补全（MVP，无前端）

命令执行与补全均使用 **server console `CommandSourceStack`**，不是玩家位置、权限、维度或客户端上下文，不能承诺与玩家 Tab 100% 相同。按服务器线程调度解析和 suggestions，返回 `text`、每项 `start/end` 及可选 tooltip。

调用边界统一处理至多一个前导 `/`；wire 使用无 slash 的 canonical buffer，命令同样去除前导 slash 并拒绝换行/NUL。cursor、range 都是 **UTF-16 code units**，不是 UTF-8 字节或 Unicode scalar 数，须验证合法范围及 surrogate 边界。低层 `BridgeRuntime.complete` 拒绝带 slash 的 buffer；如上层接收原始输入，应先归一化并变换 cursor，应用结果时再映射回原始输入坐标。

校正示例：`/execute in twi` 长度 **15**；移除 `/` 后 `execute in twi` 长度 **14**，wire cursor=14，替换范围 **[11,14)**（`twi`）。原输入范围则为 [12,15)。暮色维度只有在实际注册时才可作为候选，不能凭文件夹名注入。

```json
{"type":"complete","id":2,"buffer":"execute in twi","cursor":14}
{"type":"complete_result","id":2,"success":true,"suggestions":[{"text":"twilightforest:twilight_forest","start":11,"end":14,"tooltip":null}],"truncated":false}
```

RCON/stdin 无原生补全；Vanilla 离线语法树和任何 Web UI 都不在本 MVP。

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

> 下方 Rust 结构是后续示意模型，不是当前 IPC schema。实现时缺失字段必须用 Option/unknown 表达，并附来源与 stale 标记，禁止将未知值默认为 0。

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


### 5.4 进程退出与诊断证据

Unix 直接等待子进程时使用 `ExitStatusExt::signal()` 识别终止信号，`status.code()` 在信号退出时通常为 `None`。`128+signal` 是 shell/容器包装层常用约定，不是 Rust 直接子进程的固有退出码。

| 证据 | 解释与处理 |
| :--- | :--- |
| code=0 | 进程正常退出；结合是否请求 stop 记录原因 |
| code=1/2 | 一般失败/可能参数错误，须结合日志，不凭数字断言根因 |
| signal=SIGINT/SIGTERM | 结合管理器停机意图判断预期终止；不能证明世界已完整保存 |
| signal=SIGKILL | 强杀，可能来自管理员、超时升级、容器或 OOM；**不是 OOM 证据** |
| signal=SIGSEGV | native 崩溃线索，检查 `hs_err_pid` 与系统证据 |

只有 cgroup `memory.events` 的 oom_kill 增量、内核事件等关联证据才支持 OOM-kill 归因；缺少证据标 unknown。JVM `OutOfMemoryError` 与内核 OOM kill 是不同事件。

### 5.5 网络层在线嗅探探针 (Minecraft SLP Probe)
除了内部进程和 UDS 遥测，MCS 定期通过本地 TCP 对 `server-port` 发起一次轻量级 **Minecraft Server List Ping (SLP 原生协议握手)**：
- 发送原版 `0x00` 握手与 `0x00` 状态请求包；
- 提取返回的原版 JSON 状态：当前 MOTD、真实在线/最大人数、协议版本与游戏服务器往返响应延迟（Ping RTT）；
- **本地可用性限定**：本机 SLP 成功仅证明该探测地址可响应，不能证明公网防火墙、NAT、端口映射或 DNS 正确。公网可达需独立外部探测，本 MVP 不宣称已验证公网可达。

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
(第三阶段: 强制销毁) ──► 发送 SIGKILL (kill -9)  ──► 等待并回收子进程（无法保证存盘）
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

> 本节为历史完整运行时接口草案，不是当前全部路由清单。普通实例 start/stop 等本轮已在 [第一阶段 API](stage1-api.md) 实现，但命令、补全、监控、WS 等未因此接入；Web 原型仍未联通。以第一阶段契约区分已实现端点，保留本节作为后续设计。

所有运行时接口统一定义在 `/api/instances/{id}/runtime/`：

### 8.1 生命周期控制端点
- **`POST /api/instances/{id}/runtime/start`**
  - **行为**：自动先执行 `PreflightChecker` 预飞自检。若有阻断性 Failed（如端口冲突/未同意 EULA），直接拒绝并返回 400 与检查项；通过后拉起进程切换为 `Starting`。
- **`POST /api/instances/{id}/runtime/stop`**
  - **行为**：触发 30s 优雅停服流水线。
- **`POST /api/instances/{id}/runtime/restart`**
  - **行为**：执行安全 stop，等待彻底停止后立即执行 start。
- **`POST /api/instances/{id}/runtime/kill`**
  - **行为**：紧急情况强制发送 SIGKILL。

### 8.2 控制台与命令端点
- **`POST /api/instances/{id}/runtime/command`**
  - **请求体**：`{ "command": "op Steve" }`
  - **响应**：`{ "success": true, "timestamp": 1716000000 }`
- **`GET /api/instances/{id}/runtime/logs/tail?lines=500`**
  - **响应**：返回内存环形缓冲区中最新的 500 行日志文本。

### 8.3 WebSocket 实时双工信道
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


### 8.5 指令自动补全边界

MVP 暴露后端 Rust command/complete API，具体签名与 wire 示例见 [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md)。本节以前的 REST/WS 端点是后续接口草案，不宣称已注册或已有前端。补全范围采用 canonical UTF-16 [start,end)，不是旧示例的 12..18。
