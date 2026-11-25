# mcs-backend

Rust 后端单体服务。

基于 Axum + Tokio 构建，分为 HTTP 入口与可独立验证的核心库：

- `src/main.rs` 装配监听、本地认证、应用配置、SQLite 与恢复/周期对账；`src/listen_config.rs` 解析 HOST/PORT；`src/web.rs` 托管内嵌 SPA 和公开 `/api/health`（Cargo 包元数据）。
- `src/api.rs` 提供真实注册、list/detail、start/stop、preflight、runs、recover；`src/application/` 的 `ApplicationStore` 是可替换存储边界，默认装配 SQLite，持久化应用实例和运行记录。子进程仍由实例核心管理器持有，不依赖数据库 PID 取得控制权。
- `src/auth.rs` 验证本地密码、签发和撤销 Cookie 会话。业务端点不区分用户类型；写请求校验精确 Origin 与 `X-MCS-Request: 1`。
- `src/lib.rs` 除 `api`、`auth`、`application` 外，还导出 `config`、`secret`、`jvm`、`fetcher`、`installer`、`instance` 与 Unix 平台的 `bridge`；这些核心库不等于所有功能均已接入 HTTP 或迁移 SQLite。
- `src/bin/`：`verify-jvm`、`verify-fetcher`、`verify-installer`、`bridge-artifact`、`verify-bridge` 等验证/操作 CLI。CLI 与库能力尚未完整接入 HTTP，不能据此声称 Web 已可管理真实服务器。

完整接口、请求/响应 JSON、配置、错误码与恢复见 [第一阶段 API](../doc/stage1-api.md)，认证细节见 [接入契约](../doc/auth-integration.md)。本阶段 `running` 代表 spawn 而非游戏 ready；不自动收养/kill 存储 PID，异常后需管理员核查停止并提交 `confirm_stopped=true`。`instance/world_manager.rs` 的 tar.gz 备份恢复等仍未由本阶段 API 完整暴露，完整 WS 控制台、通用 NBT 浏览与 Web 交互接入也是后续项。

本轮真实服矩阵固定为 Vanilla 1.7.10/1.12.2/1.20.4、NeoForge 1.20.4/20.4.237、Forge 1.12.2/14.23.5.2860（不存在 NeoForge 1.12）。**隔离 Compose 五组合真实服 API 验收通过，自动测试 100 lib + 5 binary + 10 API = 115 项通过**，见 [结果](../test-scripts/stage1/results.json) 与 [验收 README](../test-scripts/stage1/README.md)。NeoForge 复用有 115 文件 SHA-256 inventory 的既有 runtime，非 fresh install 通过；认证上游是隔离 mock，未验收生产 Mini-Auth SSO。正常重建保留注册/run、真实 Vanilla SIGKILL 后隔离/显式恢复/新 Done+TCP/stop 通过，专用测试项目已 down 清零。生产 Compose 未更新，本轮未部署或改动生产。

## 实例首页展示设置

- `PATCH /api/instances/:id` 仅接受 JSON `{"name":"新名称"}`；名称非空白、无控制字符，最多 256 字节（UTF-8）。修改展示名称不会改 ID、目录、世界或启动参数。
- `PUT /api/instances/:id/icon` 接受不超过 512 KiB 的原始图片字节（不是 multipart），`Content-Type` 必须与 PNG/JPEG/WebP 的文件签名匹配。不接收 URL、SVG、路径或文件名。文件原子替换到实例 `.mcs/pack-icon`，不改游戏的 `server-icon.png` 或整合包来源。
- 两个写接口均需已登录会话和写请求头，成功返回 `204`，不重启运行中的进程。刷新 list/detail，从 `metadata.name`、顶层 `icon_url`（本地受保护地址或 `null`）读取。`GET /api/instances/:id/icon` 保留 ETag 和私有缓存重新验证。

## 本地开发与构建

从仓库根目录执行（需 Node/npm、Rust/Cargo 1.89+（文件排他锁 API）；Bridge IPC 使用 Unix）：

```bash
(cd mcs-web && npm ci && npm run build)
cd mcs-backend
cargo test --all-targets
cargo build --release --bin mcs-backend
```

以上仅为构建/测试步骤，**不要从源码/build 目录直接运行宿主后端二进制或启动服务**。隔离集成验收使用专用 [stage1 统一 runner 与验收说明](../test-scripts/stage1/README.md)；正式服务配置维护于 `/data/srv/mcs/docker-compose.yml`，后端不声明 ports、接入外部 nginx_net，由 Nginx 反代。环境变量 YAML 片段见 [第一阶段配置](../doc/stage1-api.md#2-启动配置)，完整约束见 [部署规范](../doc/deployment.md)。生产 Compose 尚未更新，本轮不部署。

`HOST` 默认 `0.0.0.0`，只接受 IPv4/IPv6 地址文字值（不接受主机名）；`PORT` 默认 `8080`，允许 `0..65535`（`0` 由系统分配端口）。无效或空设置导致启动报错，不静默回退。`RUST_LOG` 控制日志级别。前端需先构建，release 编译才会嵌入新资产。`MCS_ALLOWED_ORIGIN` 必填；`MCS_DATA_PATH` 指定容器内的绝对数据根目录。SQLite、实例与 Java 运行时分别位于其下的 `state/mcs.sqlite3`、`instances/` 和 `runtimes/java/`；例如数据根为 `/data` 时，实例使用 `/data/runtimes/java/temurin-17/bin/java`。管理员 CLI 与服务必须使用同一个挂载和数据根。启动先打开/迁移 SQLite、同时锁定 canonical DB 和 canonical 实例根并恢复应用实例，再监听请求；并非自动初始化所有核心服务，也不读取一份统一持久化 ConfigStore 配置文件。默认 `LinuxProcessInspector` 对同 UID 不透明 `/proc/cwd` fail closed，需独立 PID namespace（Compose 默认）与专用 UID；测试的 ProcessInspector 注入不是环境变量后门。恢复仅结合管理员确认与可见证据，不保证识别换 cwd 的未知孤儿/管理后代，实例树须独占管理，不是完整进程树隔离。

终态写库失败会保留内存 pending commit 并对账重试（包括 spawn_failed 与 recover），不声称 pending 可跨进程恢复。SQLite 更新保持注册目录不变，持久化状态不依赖目录仍在磁盘；启动/预检/恢复另行校验路径。核心日志采用 dirfd/nofollow、拒绝硬链接、4MiB 轮转；EULA/properties 安全普通文件最大 64KiB，文件读取等待 1 秒、预检总等待 10 秒，完整语义见第一阶段文档。

Bridge 安装清单 schema 3 可为准确的 MC 列表、加载器类型和 Java major 声明乐观兼容区间。`loader_versions` 通常是多个备选的稳定数字坐标：每项为精确版本、`>=LOW <HIGH` 或 `>=LOW <=HIGH`（坐标段数一致）。例如同一 MC 的 NeoForge `>=20.4.237 <20.5.0` 可选择未列入上游快照的 `20.4.999`，但不能选择 `20.5.0` 或 beta。仅 NeoForge 还可声明裸的精确预发布坐标，如 `26.1.0.19-beta`；`-alpha`、`-beta`、`-rc`（可跟 `.N`）按字面匹配，不推断相邻预发布构建或稳定版。已知不兼容版本用不连续区间排除；Forge 1.21.9 / 59.0.5 始终不匹配 schema 3。范围声明不是运行验证：当前精确通过证据优先；没有证据时按兼容声明选择最新版，精确失败则拒绝该制品，包括手动安装。schema 1 的旧版匹配和 schema 2 的隔离规则不变。旧后端无法读取 schema 3 清单。

验证 CLI 的参数与副作用先查对应 `src/bin/` 源码及 [Bridge 契约](../doc/bridge-artifacts-and-protocol.md)，不要假设均支持 `--help`；涉及下载、Java 启动或实例写入的验证须使用专用测试数据目录，不在生产实例上盲跑。测试数量及真实服兼容性以对应执行日志为准。

### 工作区快照

`GET /api/workspace/snapshot?instance_id=…` 和 `WS /api/workspace/stream?instance_id=…` 共用已登录用户的快照结构。`instances` 与 `/api/instances` 一致；未指定或找不到请求的实例时选列表首项，空列表 `selected_instance_id` 为 `null`。`global_activity` 和 `instance_activity` 为精确的用户可见计数（不含 run，无选中实例时实例计数全零）。`recent_operations` 是所选实例最近 12 条及最多 4 条需关注操作的并集，按 sequence 降序；翻页和完整历史仍使用 operations 接口。`lifecycle_operation` 独立返回该实例运行中的关停或重启操作，否则为 `null`。

WS 握手要求与配置完全相符的 Origin 和有效的会话 Cookie。连接和重连均先发完整 JSON，此后仅发送有变化的快照；空闲连接每 20 秒发送协议级 Ping（不是 JSON），浏览器自动回复 Pong。发送前重新检查会话，退出或过期停止传输。WS 健康时无需再轮询 GET。快照读取不驱动进程 reconcile：实例状态由后台 supervisor 维护，数据库内容在同一读事务读取；相同用户和请求实例的连接共享投影缓存，另以低频刷新覆盖文件和内存中的变化。

### Catalog-only mod associations

`GET /api/instances/:id/mods` can return `catalog_projects: [{provider,project_id}]`
for catalog navigation and project descriptions without identifying the installed release.
Do not consume this field as `platforms`, `upgrade_projects`, compatibility or dependency evidence.
For existing inventories run **Update mod information** (normal sync, with CurseForge enabled)
**once** to refresh the cached descriptor/project evidence. No cache deletion, reinstall or
instance restart is required. List reads do not search providers. If a current diagnostic
report is needed after the parser update, run mod information analysis.
