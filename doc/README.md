# 文档索引与维护约定

| 文档 | 内容 |
| --- | --- |
| [product-roadmap.md](product-roadmap.md) | 确认范围、排除项、阶段与验收 |
| [architecture.md](architecture.md) | 子项目边界、状态、数据与协议建议 |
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

## 状态与优先级

- 已确认：个人使用、NeoForge 优先、auth session、仅 admin、无本地用户体系、MC 风格控件、三子项目与 doc 目录。
- 已有实现：Axum/Tokio HTTP 与静态资源骨架，React/TypeScript/Vite/Tailwind 交互原型，以及 ConfigStore、Secret、JVM、Fetcher、Installer、Instance、Bridge 核心库与验证 CLI。代码入口见 `mcs-backend/src/lib.rs`、`src/main.rs`、`src/web.rs`、`src/listen_config.rs`、`src/bin/` 与 `mcs-web/src/App.tsx`。
- 当前边界：前端使用本地模拟数据；核心库能力不等于已接入 HTTP API。SQLite 持久化、完整认证闭环、生产 Supervisor/WS/备份等仍须按专题和真实验收核对，不以页面或设计图作为交付证据。
- 设计建议：单机多实例模型、阶段顺序、未落地内部接口与部署细节。各专题保留历史设计，标题下的现状说明优先用于判断实现边界。
- 待定：真实整合包、auth 应用注册与站点验收、游戏端口授权。Bridge 已验证的版本组合见 Bridge 契约，不能外推其他版本。

发生冲突时按“用户最新确认 > 当前设计 > 原始 PDF”处理，修改需求应同步 Roadmap、相关专题和子项目说明，避免只改一处。子项目 README 不复制整份设计。

构建/测试命令见子项目 README；Bridge 版本矩阵与协议 Schema 见专门契约。更新实现时同步现状说明与证据；不要把历史测试数量当成当前自动通过保证，也不要声称支持未测试版本。

原始 PDF 保留在 [reference/t1.pdf](../reference/t1.pdf) 供追溯；临时提取文本和解析工具不纳入版本控制。所有凭据和真实运行数据禁止入库。
