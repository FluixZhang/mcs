# mcs-backend

MCS Rust 后端单体服务，基于 Axum + Tokio + SQLite 构建，内嵌 `mcs-web/dist` 静态资源。

## 模块结构

- `src/main.rs`：装配监听配置、本地认证、SQLite、后台调度器（进程对账、定时备份、定时重启、指标历史采样）与优雅停机。
- `src/listen_config.rs`：严格校验 `HOST` / `PORT`（无效值启动失败，不静默回退）。
- `src/web.rs`：托管内嵌 SPA 与公开 `GET /api/health`（执行真实 SQLite 连通性就绪检查，健康返回 `200`，异常返回 `503`）。
- `src/auth.rs` & `src/admin_cli.rs`：本地 SQLite 用户认证、Cookie 会话、CSRF（精确 Origin + `X-MCS-Request: 1`）以及管理员初始化/密码重置 CLI，详见[本地账号与登录](../doc/auth-integration.md)。
- `src/application/`：实例生命周期协调、`ApplicationStore` 抽象（默认 `SqliteStore`）、统一操作、恢复状态与备份/重启计划。
- `src/instance/`：受管子进程 Supervisor、JVM 参数、预飞检查、Scoped VFS、世界/维度扫描与归档备份。
- `src/api_*.rs` & `src/metrics_history.rs`：实例控制、工作区快照与 WebSocket 同步、控制台、运行日志、游戏消息、实时与历史指标（`GET /api/instances/:id/metrics` 与 `GET /api/instances/:id/metrics/history`）、实例文件与 NBT 预览、`server.properties` 配置、世界与备份、模组管理与目录浏览、整合包导入安装、服务端元数据与 Bridge 验证实验室等路由。
- `src/config/`、`src/secret/`、`src/jvm/`、`src/fetcher/`、`src/installer/`、`src/bridge/`：配置中心、环境变量机密、JVM 管理、统一资源拉取与 CAS 缓存、安装流水线及 Unix 平台 Bridge IPC/制品管理。
- `src/bin/`：`verify-jvm`、`verify-fetcher`、`verify-installer`、`bridge-artifact`、`verify-bridge` 等独立验证与运维 CLI。

## 本地开发与构建

从仓库根目录执行（需 Node.js/npm、Rust/Cargo 1.89+；Bridge IPC 依赖 Unix 环境）：

```bash
(cd mcs-web && npm ci && npm run build)
cd mcs-backend
cargo test --all-targets
cargo clippy --all-targets
cargo build --release --bin mcs-backend
```

前端须先构建生成 `mcs-web/dist`，后端 release 编译才会嵌入最新静态资产。正式服务配置与环境变量约束见[部署约束与运维](../doc/deployment.md)，架构与恢复语义见[架构与子项目边界](../doc/architecture.md)。

> 验证 CLI 的参数与副作用请先查阅对应 `src/bin/` 源码与[Bridge 协议契约](../doc/bridge-artifacts-and-protocol.md)；涉及下载、Java 启动或实例写入的验证须使用专用测试数据目录，勿在生产实例上运行。

## 运行与接口要点

### 实例首页展示设置

- `PATCH /api/instances/:id` 仅接受 JSON `{"name":"新名称"}`（非空白、无控制字符、最多 256 UTF-8 字节）。修改展示名称不改变实例 ID、目录、世界或启动参数。
- `PUT /api/instances/:id/icon` 接受不超过 512 KiB 的原始图片字节（非 multipart），`Content-Type` 必须与 PNG/JPEG/WebP 文件签名匹配，原子替换到实例 `.mcs/pack-icon`，不改动游戏的 `server-icon.png`。
- 两个写接口均需有效会话与写请求头，成功返回 `204`，不重启运行中的进程。`GET /api/instances/:id/icon` 支持 ETag 与私有缓存重验证。

### 工作区快照与实时流

`GET /api/workspace/snapshot?instance_id=…` 和 `WS /api/workspace/stream?instance_id=…` 共用快照结构：

- `instances` 与 `/api/instances` 一致；未指定或找不到目标实例时回退为列表首项，空列表时 `selected_instance_id` 为 `null`。
- `global_activity` 与 `instance_activity` 为精确的用户可见活动计数；`recent_operations` 为所选实例最近 12 条及最多 4 条需关注操作的并集，按 sequence 降序；`lifecycle_operation` 独立返回运行中的关停或重启操作。
- WS 握手要求精确 Origin 与有效会话 Cookie；连接/重连先发完整快照，此后仅发送变化帧，空闲每 20 秒发送协议级 Ping，发送前复核会话有效性。

### 历史性能指标采样

- 后台采样器周期采集运行/启动中实例的 Bridge 遥测与进程 `/proc/<pid>/status` RSS，写入 SQLite 并自动按保留策略裁剪。
- `GET /api/instances/:id/metrics/history?window=15m|1h|6h|24h`（默认 `1h`）返回降采样后的有界时间序列点，供前端首页趋势图表展示。

### Bridge 安装清单匹配规则

Bridge 安装清单 schema 3 支持为精确 MC 列表、加载器类型和 Java 主版本声明乐观兼容区间（精确版本、`>=LOW <HIGH` 或 `>=LOW <=HIGH`）；仅 NeoForge 支持裸精确预发布坐标（如 `26.1.0.19-beta`）。范围声明不等于运行验证：当前精确通过证据优先，精确失败则拒绝该制品（含手动安装）。详见[Bridge 兼容性验证](../doc/bridge-compatibility-matrix.md)。

### Catalog-only mod associations

`GET /api/instances/:id/mods` can return `catalog_projects: [{provider,project_id}]` for catalog navigation and project descriptions without identifying the installed release. Do not consume this field as `platforms`, `upgrade_projects`, compatibility, or dependency evidence. For existing inventories, run **Update mod information** (normal sync) once to refresh cached descriptor/project evidence; list reads do not search providers.
