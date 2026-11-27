# 架构与子项目边界

本文描述 MCS 的整体架构、子项目职责边界、核心数据存储与运行恢复语义。认证细节见[本地账号与登录](auth-integration.md)，部署与环境变量见[部署约束与运维](deployment.md)。

## 1. 单仓库、模块化单体

三个子项目各司其职，不因目录拆分而引入微服务、Redis 或外部数据库服务：

```text
Browser / mcs-web (History API SPA)
       | HTTPS / WebSocket，mcs_session Cookie
     Nginx
       |
mcs-backend (Axum + Tokio + embedded mcs-web/dist)
       |-- SQLite ($MCS_DATA_PATH/state/mcs.sqlite3)
       |     └── users / sessions / instances / runs / operations
       |         backup & restart schedules / metrics_samples
       |-- ConfigStore ($MCS_DATA_PATH/config/overrides.json)
       |-- ArtifactFetcher + CAS Cache (Modrinth / CurseForge / Mojang / Loaders)
       |-- InstanceService / Supervisor ---- Java 子进程 + mc-bridge
       |                                          | (Private UDS IPC)
       +-- Files / Properties / World / NBT / Mods / Backups / Metrics Sampler
```

前端只访问同源 MCS API 与 WebSocket；不直连 Java、Bridge、第三方模组平台或宿主机文件系统。

## 2. 子项目职责

### `mcs-backend`

Rust 单体后端，基于 Axum + Tokio 构建：

- **HTTP / WebSocket 入口**：`src/main.rs` 装配监听、认证、SQLite、后台调度器（对账、定时备份、定时重启、指标历史采样）与优雅停机；`src/web.rs` 托管内嵌 SPA 与 `GET /api/health`（含 SQLite 连通性检查）。
- **认证与安全**：`src/auth.rs` 管理本地密码校验、Cookie 会话签发/撤销与 CSRF（精确 Origin + `X-MCS-Request: 1`）校验；`src/admin_cli.rs` 提供初始化唯一管理员与密码重置 CLI。
- **应用层与核心域**：
  - `src/application/`：实例生命周期协调、`ApplicationStore` 抽象（默认 `SqliteStore`）、操作记录、恢复状态与备份/重启计划。
  - `src/instance/`：进程 Supervisor、JVM 参数、预飞检查、Scoped VFS、世界/维度扫描与归档备份。
  - `src/api_*.rs`：实例控制、控制台、日志、游戏消息、实时与历史指标（`api_metrics.rs` + `metrics_history.rs`）、文件管理、属性配置、世界与备份、模组管理与目录浏览、整合包导入安装、工作区实时同步、服务端元数据与 Bridge 验证实验室等路由。
  - `src/fetcher/`、`src/installer/`、`src/jvm/`、`src/config/`、`src/secret/`：资源统一拉取与 CAS 缓存、服务端与整合包安装流水线、JVM 管理、配置中心与环境变量机密加载。
  - `src/bridge/`：Unix 平台私有 UDS IPC、Bridge 制品管理与实测兼容验证。

### `mcs-web`

React + TypeScript + Vite + Tailwind CSS 前端应用：

- 编译产物内嵌于后端二进制，采用轻量 History API 路由（`/instances/:id/:tab`、`/admin`），支持刷新保留上下文与浏览器前进/后退，并配合文件编辑未保存离开拦截。
- 统一使用 Minecraft 风格设计 Token 与弹层尺寸规范（见[UI 规范](ui-design.md)）。
- 通过工作区快照 WebSocket（`/api/workspace/stream`）、控制台 WebSocket、模组状态流与任务流实时同步后端状态；所有权限控制均在后端强制执行。

### `mc-bridge`

独立 Git 子模块（Java / Gradle），提供 Fabric、Forge 与 NeoForge 多加载器服务端伴生模组：

- 仅服务端运行，不要求客户端安装。
- 通过私有 Unix Domain Socket（每运行独立目录，无认证 Token，依赖目录/Socket 权限与协议/run_id 校验）向后端上报 TPS/MSPT、JVM 内存、在线玩家、维度信息与游戏内事件，并支持结构化命令执行与补全（详见[Bridge 制品与协议契约](bridge-artifacts-and-protocol.md)）。
- 不承担外部进程保活或世界备份压缩。

## 3. 核心契约与并发模型

- **Web API 与错误语义**：未知 `/api/*` 返回 JSON 404，不回退 SPA；业务接口均要求有效会话 Cookie（`/api/health` 与登录接口除外），写请求必须通过同源 Origin 与 `X-MCS-Request: 1` 校验。
- **长任务与操作模型**：整合包导入/安装、模组同步/诊断/安装、世界备份等均采用显式状态机（进行中 / 阻断 / 结束），单实例写操作通过生命周期锁互斥，网络等待期间不持有生命周期锁（详见[实例操作与事件](instance-operations.md)）。
- **数据来源区分**：接口明确区分磁盘快照、进程 `/proc` 指标与 Bridge 运行时遥测，并标注采集时间、陈旧状态（`stale`）或截断标记，避免将缺失值伪造为 `0`。

## 4. 状态持久化、排他锁与恢复语义

### SQLite 与文件边界

- SQLite 位于 `$MCS_DATA_PATH/state/mcs.sqlite3`，开启 WAL 模式、外键约束与 5 秒 busy timeout，数据库操作在 Tokio blocking pool 执行。
- 持久化内容包括本地用户与会话、已注册实例、运行记录、统一操作与事件、定时备份与重启计划，以及周期采样的实例时间序列性能指标（带自动保留裁剪，防止数据库无限增长）。
- 游戏存档、模组、配置、运行日志（`.mcs/runs/`）、游戏消息（`.mcs/messages/`）与世界备份保留在实例目录中，不将整份存档镜像进数据库。

### 启动顺序与排他锁

后端启动按以下顺序执行：

1. 解析监听地址（`HOST` / `PORT`）、`MCS_ALLOWED_ORIGIN` 与 `MCS_DATA_PATH`。
2. 打开并迁移 SQLite（拒绝高于当前二进制支持的 schema 版本）。
3. 获取双排他锁：canonical 数据库旁的 `.supervisor.lock` 与 canonical 实例根下的 `.mcs-supervisor.lock`，防止多实例后端并发操作同一数据目录。
4. 恢复应用实例元数据并启动后台任务（进程状态对账、备份调度、重启调度、指标历史采样器）。
5. 绑定 HTTP 监听并对外提供服务。

### 进程所有权与异常恢复

- `LaunchSpec` 使用结构化 `executable`、`argv`、`cwd` 与受控环境变量，不拼接 shell。
- 子进程所有权由内存中的 `ModpackInstanceManager` 持有；`running` 表示受管进程已成功 spawn，游戏就绪与 Bridge 连接状态独立展示。
- 若后端异常重启且数据库中残留活跃运行记录，启动对账会将该实例隔离为 `crashed` + `recovery_required`，并将历史运行标记为 `interrupted`；**不会**仅凭数据库 PID 自动收养、接管 stdin 或强杀进程。
- 管理员在确认外部已无残留游戏进程后，通过恢复接口提交 `confirm_stopped: true`，后端结合默认 `LinuxProcessInspector` 的 `/proc` 可见证据校验通过后将其恢复为 `stopped`（对同 UID 不可读的 `/proc/<pid>/cwd` 默认 fail closed，因此部署需使用独立 PID namespace 与专用服务 UID）。

## 5. 运行信任边界

MCS 后端与其启动的 Java 游戏进程默认运行在同一专属非 root 容器中，属于个人使用的同一信任边界，并非针对恶意模组的强安全沙箱；应仅运行可信的服务端与模组。容器不启用 `privileged`，不挂载 Docker socket。
