# 实例工作区、后台任务与配置展示

## 布局

顶部为全局页头（Logo、实例选择器、启动/重启/停止、任务面板开关、配置管理入口、管理员身份）。页头正下方是实例菜单：

`首页 / 控制台 / 世界与数据 / 快照备份 / 服务配置 / 整合包管理 / 文件管理 / 监控`

- 首页与控制台已接入真实数据；其余为规划占位，明确标注“待接入”，不展示伪数据。
- 左侧为可折叠的实例信息栏，展示所选整合包的真实信息（图标、名称、来源、版本名、MC 版本、加载器）；基础服务端则回退到 MC 版本与加载器。未知字段省略，不编造。
- 右侧为可折叠的任务面板。

## 全局配置与实例配置的区别

- 右上角“配置管理”是**系统/全局配置**（应用、认证、外部资产拉取器等模块），只读展示，绝不返回密钥明文。
- 实例菜单中的“服务配置”是**实例级服务端配置**，目前为占位。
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

每次启动都会新建一份日志文件 `<instance_dir>/logs/runs/<log_id>.log`（`log_id` 为启动时刻的毫秒时间戳），不再把多次运行混写进同一个文件；每个实例最多保留最新 50 份（可配置），裁剪只删除 `logs/runs` 内的普通文件，绝不触碰目录或符号链接。

- `GET /api/instances/:id/logs` 列出全部运行日志（id、开始时间、大小、是否当前运行），最新在前。
- `GET /api/instances/:id/logs/:log_id` 返回该次运行日志的末尾若干行；`log_id` 必须是纯数字（或 `<数字>-<n>`）令牌，拒绝任何路径。
- 控制台（`/api/instances/:id/console`）只显示**当前运行**的日志；实例停止后显示最近一次运行的日志，而不是历史混合内容。

## 实例事件系统

`GET /api/instances/:id/events?limit=N` 返回事件时间线（最新在前），事件类型：`start`、`stop`、`crash`、`recover`、`install`、`backup`、`rollback`、`bridge_install`、`bridge_uninstall`。每条事件包含 `kind`、`created_at`、`message`、`details`（JSON）以及可选的 `log_id`。

`log_id` 指向该事件对应的那次运行日志：崩溃事件因此可以直接跳转到“当次启动日志与崩溃日志”。事件写入是尽力而为的——记录失败绝不会让启动/停止等操作本身失败。

## 删除实例

`DELETE /api/instances/:id?delete_files=true|false`（默认 `false`）：

- 仅在实例已停止（`crashed` 且进程已回收也允许）时可删除，否则 `409`；未知实例 `404`。
- 顺序为：解除进程所有权 → 事务性删除实例记录（连同该实例的 runs 与 events）→ 可选删除实例目录。
- `delete_files=true` 只删除实例自身目录，且必须是 `instances_root` 内真实目录（拒绝符号链接与根目录本身）。
## 首页运行指标

`GET /api/instances/:id/metrics` 返回：

```json
{
  "instance_id": "my-server",
  "state": "running",
  "bridge": { "connected": true, "stale": false, "received_at_ms": 1793873902000 },
  "telemetry": { "tps": 19.98, "mspt": 3.4, "online_players": 2, "players": [], "dimensions": [],
                 "jvm": { "heap_used_bytes": 268435456, "heap_committed_bytes": 536870912, "heap_max_bytes": 2147483648, "nonheap_used_bytes": 104857600, "threads": 42, "uptime_ms": 987654 } },
  "memory": { "source": "proc_rss", "rss_bytes": 123456789, "vm_size_bytes": 234567890 }
}
```

- `bridge.connected` 仅在收到 mc-bridge 遥测且不陈旧时为真；否则 `telemetry` 为 `null`，接口仍返回 200。
- `telemetry.tps` 可能为 `null`（采样不足），如实透传，不强行归零。
- `memory` 来自 `/proc/<pid>/status` 的 `VmRSS`/`VmSize`，如实标注为进程内存（RSS），不代表 JVM 堆；不可读时为 `null`。

### JVM 内存来自桥

`telemetry.jvm` 由 mc-bridge 在 JVM 内部通过 `MemoryMXBean` 直接读取（堆已用/已提交/上限、非堆已用、线程数、运行时长），比外部进程 RSS 更准确。前端在桥已连接时展示“JVM 内存（桥上报）”，未连接时明确显示“桥未连接，暂无 JVM 数据”，不会用 RSS 冒充堆内存。

桥的构建版本为 `0.1.3`（`mc-bridge/`），已导入 `/data/srv/mcs/data/bridge-artifacts`。清单支持版本范围：Fabric 桥只依赖 Fabric Loader（用反射访问服务端，无 mixin），因此声明 `mc_versions: [">=1.20.0"]`、`loader_versions: [">=0.14.0"]`，一个产物覆盖所有常见 Fabric 版本，无需逐个小版本构建；NeoForge 桥直接编译 `net.minecraft.*`/`net.neoforged.*`，必须按 MC/loader 精确构建。

**诚实边界**：Fabric 桥没有服务端实例钩子，因此不采集 TPS/玩家/维度（前端显示为“暂无”），只上报真实 JVM 内存；NeoForge 桥通过真实 TickEvent/ServerStartedEvent 上报真实 TPS、玩家与 JVM 内存（已用真实 NeoForge 1.20.4 服务端端到端验证）。
