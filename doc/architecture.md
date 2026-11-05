# 架构与子项目边界

状态：目标架构与部分核心实现并存。`mcs-backend/src/lib.rs` 已包含 JVM、Fetcher、Installer、Instance、Bridge 等模块；`src/main.rs`/`src/web.rs`/`src/listen_config.rs` 仍是启动、HTTP/静态资源骨架，`mcs-web/src/App.tsx` 为模拟数据原型。下图描述目标联通关系，不代表认证、SQLite、备份、WS 等已全链路交付。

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

建议模块：auth、instances、supervisor、console、files、config、data、jobs、backup、installer、bridge、metrics、audit。具体 crate 切分随代码规模决定，不先创建空 crate 树。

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

目标是由 SQLite 保存事务性元数据、任务和审计；当前尚未接入 SQLite（`Cargo.toml` 无对应依赖，Config/Instance/Install 等有内存实现）。游戏文件留在实例目录，日志轮转，备份另存。文件索引可重建，不能让元数据库成为世界存档的唯一副本。

进程恢复策略必须在 MVP 实测：PID 复用、孤儿进程、父进程退出与重建、容器重建、Java 退出码和优雅关闭；不能仅凭数据库中的 Running 重复拉起或声称可自动接管 stdin。

## 5. 初期运行边界

建议初期 MCS 后端及其 Java 子进程运行在同一专属服务容器；这是个人使用的同一信任边界，不是恶意模组隔离。模组代码本身有进程权限，应只运行可信整合包。容器非 root、无 Docker socket、无需 privileged。网络和挂载遵循部署规范。

后续若要将 Java 拆为独立容器或远程执行器，需要单独设计生命周期与权限，不通过挂 Docker socket 快速绕过边界。
