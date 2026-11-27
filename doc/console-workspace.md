# 实例工作区、后台任务与配置展示

## 布局与 URL 路由

顶部为全局页头（Logo、实例选择器、启动/重启/停止、浏览平台模组、系统管理入口、新建实例、任务面板开关与退出登录）。页头下方为实例工作区标签页，涵盖首页、控制台、游戏消息、世界管理、模组管理、备份管理、服务配置、启动参数、实例文件及操作与事件。

- 前端采用轻量 History API 路由：实例页签对应 `/instances/:id/:tab`，系统管理对应 `/admin`，根路径 `/` 自动落到默认实例首页；支持刷新保留当前上下文及浏览器前进/后退，并在离开含未保存修改的「实例文件」页时触发拦截提示。
- 左侧为可折叠的实例信息栏，展示所选整合包的真实信息（图标、名称、来源、版本名、MC 版本、加载器）；基础服务端回退到 MC 版本与加载器，未知字段省略不编造。
- 右侧为可折叠的后台任务抽屉。

## 全局配置与实例配置的区别

- 顶栏「系统管理 → 系统配置」是**系统/全局配置**（数据源、缓存配额、同步并发、目录监测等），仅非默认覆盖值落盘到 `$MCS_DATA_PATH/config/overrides.json`，绝不返回密钥明文。
- 实例菜单中的「服务配置」是**实例级 `server.properties` 配置**（支持常用表单、全部字段与原始文本编辑）。
- 两者不可混用：全局配置不会展示实例专属路径，实例配置也不会展示全局密钥。

## 后台任务

`GET /api/tasks` 返回当前用户全部导入与安装任务，按创建时间倒序，每项包含 `kind`、`status`、`stage`、`progress`、`created`、`logs`、`result`、`error`。

实时推送使用 WebSocket `GET /api/tasks/stream`：

- 连接后先发一帧 `{"type":"snapshot","tasks":[...]}`（含已结束任务）。
- 之后每次任务变化推送 `{"type":"task","task":{...}}`，按任务合并，约每秒不超过 5 帧。
- 任务被清理时推送 `{"type":"removed","id":"..."}`。
- 连接按用户隔离；已结束任务无需继续推送。
- 前端在 WebSocket 不可用时回退到轮询 `/api/tasks`，全部任务结束后停止轮询。

下载与解包进度通过 `progress_detail {current,total,unit,label}` 驱动进度条，日志只保留少量语义行（开始/完成/告警/错误），不为每次进度变化追加日志。

## 新建向导的最小化与恢复

安装向导可以最小化：隐藏浮层但保留会话与正在运行的任务，用户可继续浏览其它页面，再从任务面板的“进行中的新建”条目点击“继续”回到原步骤。只有显式“取消”才会重置并丢弃会话。


## 每次运行独立日志与日志管理

每次启动都会新建一份日志文件 `<instance_dir>/.mcs/runs/<log_id>.log`（`log_id` 为启动时刻的毫秒时间戳），不再把多次运行混写进同一个文件；每个实例最多保留最新 50 份，裁剪只删除 `.mcs/runs` 内的普通文件，绝不触碰目录或符号链接。Minecraft 自身的 `logs/` 文件保持原位，不移动也不清理。

- `GET /api/instances/:id/logs` 列出全部运行日志（id、开始时间、大小、是否当前运行），最新在前。
- `GET /api/instances/:id/logs/:log_id` 返回该次运行日志的末尾若干行；`log_id` 必须是纯数字（或 `<数字>-<n>`）令牌，拒绝任何路径。
- `GET /api/instances/:id/logs/:log_id/download` 以 `<log_id>.log` 附件流式下载完整原始内容。当前运行也可下载，仅包含打开文件时已有的字节，不持续追踪新增输出。
- `DELETE /api/instances/:id/logs/:log_id` 只删除指定的运行日志，保留事件和操作记录。成功返回 `204`；当前运行日志返回 `409`，实例或日志不存在返回 `404`，非法日志 ID 返回 `400`。删除需要正常的会话与 CSRF 校验。
- 控制台（`/api/instances/:id/console`）显示当前运行日志；停止或崩溃后保留最近一次输出，刷新页面仍可查看，不在退出瞬间清屏。响应及 WebSocket 快照/状态帧携带 `log_id` 与 `last_error`；新启动使用独立日志并替换旧快照，不混合两次运行。界面注明进程是否在线，并提供查看该次完整日志的入口。
- 进程退出后，监督器在同一次运行日志末尾追加 `[MCS/INFO]` 或 `[MCS/ERROR]` 中文退出摘要，区分正常退出、主动停止、异常退出码与终止信号；信号本身不被伪装成确定的 OOM 原因。崩溃事件同时记录退出码和错误。
- **启动不设 Bridge 就绪时限**：已删除 `bridge.ready_timeout_ms` 配置与超时杀进程逻辑。`Running` 表示进程 spawn 成功，不承诺游戏已完成启动；Bridge 连接、遥测状态独立展示。未连接/首份遥测延迟不会终止游戏。协议握手、单次命令 I/O、主动停止的有界超时仍保留，避免坏连接或停止请求无限挂起。
- 历史 `Bridge readiness failed` 记录保留原始审计值，界面解释为旧版管理器的就绪检查失败，并注明当前版本已取消该启动时限；不改写历史为游戏自身崩溃。

## 实例事件系统

`GET /api/instances/:id/events?limit=N` 返回事件时间线（最新在前），事件类型：`start`、`stop`、`crash`、`recover`、`install`、`backup`、`rollback`、`bridge_install`、`bridge_uninstall`。每条事件包含 `kind`、`created_at`、`message`、`details`（JSON）以及可选的 `log_id`。

`log_id` 指向该事件对应的那次运行日志：崩溃事件因此可以直接跳转到“当次启动日志与崩溃日志”。事件写入是尽力而为的——记录失败绝不会让启动/停止等操作本身失败。

## 删除实例

`DELETE /api/instances/:id` 默认完整清理实例专属目录，成功后才删除实例记录、runs 与 events。旧客户端 `delete_files=false` 返回 400 而不删除文件，`true` 仍兼容。运行/未回收子进程/未确认恢复时拒绝；越界、根目录、路径链接和与其他实例重叠的目录均拒绝。清理前持久化删除意图；失败保留记录、禁止启动，修复权限后可重试，重启也不丢失删除意图。详见 [完整删除与失败重试](instance-deletion.md)。
## 首页运行指标

`GET /api/instances/:id/metrics` 返回：

```json
{
  "instance_id": "my-server",
  "state": "running",
  "bridge": { "connected": true, "stale": false, "received_at_ms": 1793873902000 },
  "telemetry": { "tps": 19.98, "mspt": 3.4, "online_players": 1,
                 "players": [{ "name": "Alex", "uuid": "927d9aa5-55cb-4636-b122-071915eb4fb1", "latency_ms": 42 }], "dimensions": [],
                 "jvm": { "heap_used_bytes": 268435456, "heap_committed_bytes": 536870912, "heap_max_bytes": 2147483648, "nonheap_used_bytes": 104857600, "threads": 42, "uptime_ms": 987654 } },
  "memory": { "source": "proc_rss", "rss_bytes": 123456789, "vm_size_bytes": 234567890 }
}
```

- `bridge.connected` 仅在收到 mc-bridge 遥测且不陈旧时为真；否则 `telemetry` 为 `null`，接口仍返回 200。
- `telemetry.tps` 可能为 `null`（采样不足），如实透传，不强行归零。
- `memory` 来自 `/proc/<pid>/status` 的 `VmRSS`/`VmSize`，如实标注为进程内存（RSS），不代表 JVM 堆；不可读时为 `null`。

### 历史性能指标（时间序列）

后台采样器定期采集运行/启动中实例的 Bridge 遥测与进程 RSS 并存入 SQLite（带自动保留裁剪，避免无限增长）。首页通过以下接口展示可切换时间窗口的趋势图表（TPS / MSPT、JVM 堆与进程 RSS 内存、在线玩家数）：

- `GET /api/instances/:id/metrics/history?window=15m|1h|6h|24h`（默认 `1h`，需有效登录会话）。
- 响应包含 `instance_id`、`window`、`resolution_ms`、`from_ms`、`to_ms` 以及按时间桶降采样后的有界 `points` 数组；无 Bridge 或无采样点时前端展示明确空态，不伪造曲线。

### 在线玩家头像

首页通过 `GET /api/instances/:id/players/:uuid/avatar` 请求头像，不让浏览器访问第三方站点。后端仅为该实例最新有效快照里的玩家向 Mojang 查询公开皮肤，并裁取脸部（含帽子图层）。每个实例的 `.mcs/avatars/` 最多缓存 256 个槽位；头像有效期 24 小时，无皮肤或上游失败的结果缓存 5 分钟。槽位冲突时允许提前替换。没有有效 UUID、离线模式账号查不到皮肤或上游不可用时，显示玩家名首字符，不影响名单和延迟。

### JVM 内存来自桥

`telemetry.jvm` 由 mc-bridge 在 JVM 内部通过 `MemoryMXBean` 直接读取（堆已用/已提交/上限、非堆已用、线程数、运行时长），比外部进程 RSS 更准确。前端在桥已连接时展示“JVM 内存（桥上报）”，未连接时明确显示“桥未连接，暂无 JVM 数据”，不会用 RSS 冒充堆内存。

桥的构建版本为 `0.1.3`（`mc-bridge/`），已导入 `/data/srv/mcs/data/bridge-artifacts`。清单支持版本范围：Fabric 桥只依赖 Fabric Loader（用反射访问服务端，无 mixin），因此声明 `mc_versions: [">=1.20.0"]`、`loader_versions: [">=0.14.0"]`，一个产物覆盖所有常见 Fabric 版本，无需逐个小版本构建；NeoForge 桥直接编译 `net.minecraft.*`/`net.neoforged.*`，必须按 MC/loader 精确构建。

以上 `0.1.3` 的能力说明为历史记录。当前 Fabric、Forge 和 NeoForge 适配器均支持玩家快照；实际可用字段取决于实例安装的 bridge 和游戏版本。首页把玩家快照中的 `ping` 映射为 `latency_ms`：这是游戏服务端记录的连接延迟，不是浏览器到控制台的耗时。缺失或无效时返回 `null`，与上报的 `0 ms` 区分。
