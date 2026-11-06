# 文档索引与维护约定

| 文档 | 内容 |
| --- | --- |
| [product-roadmap.md](product-roadmap.md) | 确认范围、排除项、阶段与验收 |
| [architecture.md](architecture.md) | 子项目边界、状态、数据与协议建议 |
| [stage1-api.md](stage1-api.md) | 第一阶段真实实例 API、在线鉴权、应用 SQLite、启动配置、JSON、错误码与恢复语义 |
| [auth-integration.md](auth-integration.md) | 现有 auth session、唯一 admin、无本地用户表 |
| [ui-design.md](ui-design.md) | MC 风格组件、页面、可访问性 |
| [data-config-design.md](data-config-design.md) | 配置发现与编辑、世界/玩家/NBT 浏览 |
| [deployment.md](deployment.md) | 路径、Compose、Nginx、游戏入口与验收 |
| [modpack-browse-and-import.md](modpack-browse-and-import.md) | CurseForge / Modrinth 整合包检索、服务端包判定与统一元数据模型 |
| [jvm-management-design.md](jvm-management-design.md) | JVM 运行时管理、多版本探测、版本推荐匹配与环境抽象设计 |
| [modpack-install-design.md](modpack-install-design.md) | 整合包与服务端安装引擎详细设计 (Vanilla/Paper/NeoForge/Staging沙箱) |
| [modpack-fetcher-cache-design.md](modpack-fetcher-cache-design.md) | ModpackFetcher 缓存层架构设计 (L1 TTL元数据 + L2 磁盘CAS内容寻址 + SingleFlight) |
| [config-store-design.md](config-store-design.md) | 组件配置中心设计 (ConfigStore 强类型校验、自描述 Schema 与 Fetcher 完整配置规约) |
| [instance-management-design.md](instance-management-design.md) | 实例管理组件架构与功能设计规范 (启动前预飞巡检、Scoped VFS、配置可视化表单、模组生命周期、快照秒级回滚与崩溃诊断) |
| [instance-runtime-and-monitoring-design.md](instance-runtime-and-monitoring-design.md) | 实例启动、实时运行与监控架构设计规范 (分 Loader 专有启动设计、双向流式控制台、三轨日志、3秒性能采样与看门狗) |
| [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md) | 已验证的 Bridge MVP 制品、无认证私有 UDS 协议、版本矩阵与历史验收证据 |
| [mod-scanner-design.md](mod-scanner-design.md) | 模组扫描器（scanner-core/enrichment/events/ui）实际接口、派生缓存与审计分层、安装器平台提示契约，以及设计 vs 已实现差距 |

## 状态与优先级

- 已确认：个人使用、NeoForge 优先、auth session、仅 admin、无本地用户体系、MC 风格控件、三子项目与 doc 目录。
- 已有实现：Axum/Tokio HTTP 与静态资源骨架，React/TypeScript/Vite/Tailwind 交互原型，以及 ConfigStore、Secret、JVM、Fetcher、Installer、Instance、Bridge 核心库与验证 CLI。代码入口见 `mcs-backend/src/lib.rs`、`src/main.rs`、`src/web.rs`、`src/listen_config.rs`、`src/bin/` 与 `mcs-web/src/App.tsx`。
- 本轮新增：`application/`、`api.rs`、`auth.rs` 接入真实注册/查询/启停/预飞/runs/recover、可替换 ApplicationStore 与应用实例/运行记录 SQLite、在线 session/admin 鉴权和 CSRF；main 装配与恢复。具体边界以 [第一阶段 API](stage1-api.md) 为准。
- 当前边界：前端仍使用本地模拟数据；本阶段 running=spawn 非游戏 ready，未知进程不自动收养/kill，恢复需要管理员 confirm_stopped。其他核心存储未全部迁移 SQLite，完整 WS/备份等仍须按专题推进；隔离 Compose 固定五组合真实服验收及 115 项自动测试通过，见 [结果](../test-scripts/stage1/results.json) 和 [验收说明](../test-scripts/stage1/README.md)。NeoForge 为既有 runtime 验收，不是 fresh install；生产 Mini-Auth SSO 未验收（上游为隔离 mock），生产 Compose 未更新、本轮未部署。
- 设计建议：单机多实例模型、阶段顺序、未落地内部接口与部署细节。各专题保留历史设计，标题下的现状说明优先用于判断实现边界。
- 模组扫描器：`mod_scanner.rs`（派生缓存、三层变更检测、单元测试）已编译；`mod_enrichment.rs` 已写但未在 `lib.rs` 注册/未装配；扫描/刷新/图标 HTTP 路由与「事件 + 审计日志」接线尚未完成。以 [模组扫描器设计](mod-scanner-design.md) 的「设计 vs 已实现」为准。
- 待定：真实整合包、auth 应用注册与站点验收、游戏端口授权。Bridge 已验证的版本组合见 Bridge 契约，不能外推其他版本。

发生冲突时按“用户最新确认 > 当前设计 > 原始 PDF”处理，修改需求应同步 Roadmap、相关专题和子项目说明，避免只改一处。子项目 README 不复制整份设计。

构建/测试命令见子项目 README；Bridge 版本矩阵与协议 Schema 见专门契约。更新实现时同步现状说明与证据；不要把历史测试数量当成当前自动通过保证，也不要声称支持未测试版本。

原始 PDF 保留在 [reference/t1.pdf](../reference/t1.pdf) 供追溯；临时提取文本和解析工具不纳入版本控制。所有凭据和真实运行数据禁止入库。
