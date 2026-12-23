# MCS 产品范围与路线图

本文说明 MCS 的产品定位、设计原则、当前已实现的核心能力与后续演进方向。

## 1. 产品定位与已确认原则

- **个人使用，NeoForge 优先**：同时支持 Fabric、Forge、Paper 与 Vanilla；不设计多人商业托管、计费或多租户后台。
- **本地认证与单一信任边界**：使用本地 SQLite 用户表与 `HttpOnly` Cookie 会话（见[本地账号与登录](auth-integration.md)），仅允许存在一个 `admin` 与若干 `normal` 账号，已登录用户均可访问全部功能，不依赖外部 SSO 服务。
- **单仓库模块化单体**：按 `mcs-backend/`、`mcs-web/`、`mc-bridge/`（独立 Git 子模块）、`doc/` 组织代码；前端编译产物通过 `rust-embed` 嵌入后端二进制，单容器运行。
- **Minecraft 风格 UI**：方角、像素边框、凹凸按钮与深色石质主题；正文、日志和编辑器以可读性为先（见[UI 规范](ui-design.md)）。
- **基础运维不依赖 Bridge**：启停、日志、文件、配置、世界备份和模组管理在无 Bridge 时均可独立工作；安装并连接 `mc-bridge` 后额外解锁实时遥测、命令补全、游戏内消息流与在线玩家快照。

### 安全与工程底线

- 尊重第三方平台下载授权与分发限制，受限文件进入人工补齐流程（`Blocked` / `AwaitingRestrictedMods`），不绕过限制抓取链接；API Key 仅由后端环境变量管理，绝不暴露到前端或仓库。
- EULA 必须由管理员明确同意后写入；不自动执行整合包内附带脚本；Java 启动使用结构化 `executable + argv`，不拼接任意 shell 命令。
- 严格防范目录穿越、符号链接逃逸、解压炸弹、CSRF 与日志注入；实例文件交付时彻底去硬链接，避免污染全局 CAS 缓存。
- 指标明确标注来源（进程 `/proc` RSS vs Bridge JVM `MemoryMXBean` / TPS / MSPT），不将缺失数据伪造为 `0` 或 `20`。

## 2. 当前能力矩阵

| 模块 | 已实现能力 | 后续演进方向 |
| --- | --- | --- |
| 实例与运行环境 | 导入现有服务端、新建原版/加载器/整合包实例、多版本 JVM 探测与参数管理、实例删除保护与重试 | 更多 Loader 版本与 Java 运行时自动化治理 |
| Supervisor 与恢复 | 启停、优雅关停、倒计时广播重启、每日定时重启、重启隔离与管理员显式 `confirm_stopped` 恢复、双排他锁 | 可选崩溃退避与看门狗策略 |
| 控制台、日志与消息 | 流式 WebSocket 控制台、按次运行独立日志（`.mcs/runs/`）、基于 Bridge 的游戏消息流与历史归档 | 更丰富的日志检索与诊断辅助 |
| 实时与历史监控 | `GET /api/instances/:id/metrics` 实时遥测与进程 RSS、`GET /api/instances/:id/metrics/history` SQLite 时间序列采样与首页趋势图表 | 更长周期归档与高级性能诊断（如 Spark 联动） |
| 配置与文件管理 | `server.properties` 结构化表单与源码编辑、实例文件树/搜索/图片预览/轻量文本编辑、冲突检测、只读 NBT/Region 预览 | TOML 无损结构化表单与 NeoForge Schema 增强 |
| 世界与备份 | 世界管理工作台（squaremap 托管地图与维度/区块索引）、手动与定时世界备份（运行中公告+刷盘热备） | 远端存储（如 S3）与恢复演练增强 |
| 模组与整合包 | CurseForge / Modrinth 整合包与模组浏览、本地 ZIP/MRPACK 导入、社区模组安装 v2、文件级升级、依赖视图与诊断、仅客户端模组显式停用、受限模组人工上传 | 持续跟进上游平台协议与元数据同步 |
| 统一操作与工作区 | 统一操作与事件记录、工作区快照与 WebSocket 实时同步、History API URL 路由（`/instances/:id/:tab`、`/admin`） | 进一步细化长任务可观测性与清理体验 |
| Bridge 与兼容性 | 私有 UDS 协议、Fabric / Forge / NeoForge 多加载器适配、系统管理内实测兼容性验证与自动匹配 | 持续扩展新 MC / Loader 版本实测覆盖 |
| 部署与工程化 | 本地认证与 CSRF、多阶段非 root `Dockerfile`、`/api/health` SQLite 就绪检查、GitHub Actions 工作流 | 独立公网游戏 TCP/UDP 网关方案（按实际部署环境审批） |

## 3. 明确排除项

以下功能不在当前产品范围内；若未来需要，应另立需求，不预先建设：

- 多租户、计费、细粒度 RBAC 权限管理与多节点集群调度。
- 通用 NBT 在线写入、自动删区块或全地图离线渲染。
- 在业务容器内挂载 Docker socket 或以特权模式运行。
- 自动绕过 CurseForge 等平台的第三方分发限制。
