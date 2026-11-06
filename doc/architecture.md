# 架构与子项目边界

状态：目标架构与阶段实现并存。本轮 `application/`、`api.rs`、`auth.rs` 已将真实实例生命周期、应用 SQLite 与在线 session/admin 鉴权接入 HTTP；main 装配与恢复，前端仍为模拟原型。具体接口/状态机以 [第一阶段 API](stage1-api.md) 为准，隔离五组合真实服证据见 [results](../test-scripts/stage1/results.json) 与 [验收说明](../test-scripts/stage1/README.md)，NeoForge 为既有 runtime 非 fresh install，生产 SSO 未验收。下图包含未来 WS/任务/备份等目标关系，不代表全部交付或生产部署。

## 1. 单仓库、模块化单体

三个子项目分别承担职责，不因为目录拆分而引入微服务、Redis 或独立数据库。

```text
Browser / mcs-web
       | HTTPS / WebSocket，auth_session
     Nginx
       |
mcs-backend ---- auth /api/session/verify（mcs admin）
       |
       +-- InstanceService / Supervisor ---- Java + neoforge-bridge
       +-- Config / World / Player / NBT                |
       +-- JobRunner / Installer / Backup <--- Bridge 协议
       +-- SQLite / 实例文件 / 备份
```

前端只访问同源 MCS API；不直连 auth 内部接口、Java、Bridge 或宿主文件系统。

## 2. 子项目职责

### mcs-backend

Rust API 与 WS；auth 验证与 admin 授权；实例状态机、Java 进程生命周期；日志与命令；受限文件访问；配置无损编辑；只读世界/玩家/NBT；持久化任务；备份恢复；安装器；Bridge 连接与指标聚合。

当前应用分层：`api.rs` 处理 HTTP，`auth.rs` 负责在线认证与 CSRF，`application/` 串行化业务生命周期并通过 `ApplicationStore` 持久化，`instance/` 核心保有 child。未来 console、files、data、jobs、backup、metrics、audit 等 HTTP 接入按阶段建设，不先创建空 crate 树。

### mcs-web

已采用 React + TypeScript + Vite + Tailwind；当前为本地交互原型，尚未接入真实业务 API。维护统一 MC 风格控件、实例导航、控制台、配置与数据浏览、备份任务页。前端权限显示只改善体验，最终授权在后端。

### mc-bridge（历史名称 neoforge-bridge）

Java/Gradle NeoForge 服务端模组，针对明确的 MC/NeoForge 版本构建；无需客户端安装是设计目标，必须验证没有客户端类依赖。只暴露显式能力，不提供任意反射、任意文件读写或未授权命令通道。不承担外部进程保活与备份压缩。

## 3. 契约建议

- Web API：按 instances、console、configs、data、jobs、backups、metrics 组织；错误含稳定错误码、可读信息和请求 ID，不带凭据。
- 长任务独立持久化：Running、Blocked（等待用户输入）、Succeeded、Failed、Cancelled；采用单任务独占模型（不设排队状态，并发冲突直接拒绝）；服务重启需协调，不假设所有任务可从任意位置续跑。
- Bridge 当前 MVP：Unix Domain Socket、私有 per-run 目录，精确版本与 run_id 校验；不携带浏览器 auth session，也不签发/验证 secret/token。以 [Bridge 契约](bridge-artifacts-and-protocol.md) 为准，不能假设其他 Java/操作系统组合均支持。
- 历史扩展设计曾要求实例级凭据、capabilities、事件序号和重连策略；凭据认证不是当前 MVP 能力或前提。未来若支持远程/跨信任边界传输，需重新设计认证、授权与协议版本，不能直接复用当前无认证 IPC。
- 世界 API 访问遵守游戏线程模型；有界 DTO 快照与异步传输；不每秒扫全地图。
- 数据响应标注 source、sampled_at、DataVersion/文件哈希、stale、truncated 与只读/可编辑能力。

## 4. 状态与存储

建议实体：Instance、LaunchSpec、Installation、Artifact、Job、JobEvent、Backup、AuditEvent。没有本地 User/Role/Session 实体。audit 用 auth sub 和显示名快照记录 actor，不存 cookie。

LaunchSpec：executable、argv、cwd、受控 env。启动参数不拼接 shell。分别管理 desired_state、process_state、game_readiness、bridge_state，避免把 Java 活着、游戏就绪和 Bridge 在线混成同一状态。

SQLite 已通过 `application/sqlite.rs` 持久化应用实例和运行记录（包括 start actor_sub）；事务更新状态，WAL、schema v1，存储接口可替换。这不是所有 Config/JVM/Fetcher/Installer/Job/Backup 存储迁移，也不是完整审计系统。任务和审计的全面持久化仍是后续目标。游戏文件留在实例目录，日志轮转，备份另存。文件索引可重建，不能让元数据库成为世界存档的唯一副本。

当前普通 running 只表示 spawn，非游戏 ready。初始化发现 PID/活跃状态/未结束 run 会隔离为 crashed+recovery_required，历史 run 标记 interrupted；不根据数据库 PID 自动收养、kill 或重复拉起，不声称可接管 stdin。管理员在外部核查停止后提交 confirm_stopped=true，且进程身份/cwd 检查通过才恢复 stopped；本轮正常容器重建保留注册/run、真实 Vanilla SIGKILL 后隔离及显式恢复再启动/停止已有通过证据；不扩展为完整故障矩阵、生产 SSO 或生产部署验收。当前 canonical DB 与 canonical 实例根双锁互斥；spawn_failed/recover 终态写库失败保留 pending 并在进程内重试，SQLite 状态更新不依赖实例目录仍存在且不得改变注册目录。默认 LinuxProcessInspector 对同 UID 不透明 cwd fail closed，部署需专用 UID 与独立 PID namespace。恢复仅依据管理员确认及可见进程证据，不能保证识别换 cwd 的未知孤儿或管理后代，独占管理实例树而非完整进程树隔离；详见第一阶段契约。

## 5. 初期运行边界

建议初期 MCS 后端及其 Java 子进程运行在同一专属服务容器；这是个人使用的同一信任边界，不是恶意模组隔离。模组代码本身有进程权限，应只运行可信整合包。容器非 root、无 Docker socket、无需 privileged。网络和挂载遵循部署规范。

后续若要将 Java 拆为独立容器或远程执行器，需要单独设计生命周期与权限，不通过挂 Docker socket 快速绕过边界。
