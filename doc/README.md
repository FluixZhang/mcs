# 文档索引与维护约定

| 文档 | 内容 |
| --- | --- |
| [product-roadmap.md](product-roadmap.md) | 确认范围、排除项、阶段与验收 |
| [architecture.md](architecture.md) | 子项目边界、状态、数据与协议建议 |
| [stage1-api.md](stage1-api.md) | 第一阶段真实实例 API、在线鉴权、应用 SQLite、启动配置、JSON、错误码与恢复语义 |
| [auth-integration.md](auth-integration.md) | 本地用户、唯一管理员初始化/密码重置、Cookie 登录与退出 |
| [ui-design.md](ui-design.md) | MC 风格组件、页面、可访问性 |
| [data-config-design.md](data-config-design.md) | 配置发现与编辑、世界/玩家/NBT 浏览 |
| [deployment.md](deployment.md) | 路径、Compose、Nginx、游戏入口与验收 |
| [instance-storage.md](instance-storage.md) | `.mcs` 实例与全局目录的归属、内容重复的判定及只读走查命令 |
| [modpack-browse-and-import.md](modpack-browse-and-import.md) | CurseForge / Modrinth 整合包检索、服务端包判定与统一元数据模型 |
| [jvm-management-design.md](jvm-management-design.md) | JVM 运行时管理、多版本探测、版本推荐匹配与环境抽象设计 |
| [jvm-parameters.md](jvm-parameters.md) | JVM 参数实际管理接口、来源/锁定/内存控件、安全探测与精确 Java 主版本修复 |
| [mod-platform-policy.md](mod-platform-policy.md) | 独立同步与诊断、精确平台事实、确认停用与必需依赖保护 |
| [mod-dependency-views.md](mod-dependency-views.md) | 已安装模组只读正反向关系、来源证据与 ATM10 Athena/Chipped 展示修复 |
| [mod-upgrade.md](mod-upgrade.md) | 文件级升级、重复模组、递归依赖抉择和中断核对 |
| [mod-dependency-labels.md](mod-dependency-labels.md) | 依赖名称、自然状态文案、Angel Ring 可选项目及展示与兼容性证据边界 |
| [mod-language-evidence.md](mod-language-evidence.md) | 语言加载器检查退役后的风险确认规则与安装日志位置 |
| [mod-community-acquisition.md](mod-community-acquisition.md) | 社区候选下载准入、分发限制与地址缺失区分、官方页面及独立手动上传 |
| [mod-install-selection.md](mod-install-selection.md) | 社区安装 v2 合同：先选主项与依赖，再获取冻结文件、精确补齐及独立最终提交（交付状态见文首） |
| [mod-catalog-design.md](mod-catalog-design.md) | 模组只读浏览：CF/MR 搜索条件、平台差异、扩展筛选与 API 边界 |
| [instance-file-manager-design.md](instance-file-manager-design.md) | 实例文件浏览、搜索和文本编辑设计：交互、文件能力、冲突检测与安全边界（含首期实施说明） |
| [instance-file-manager-api.md](instance-file-manager-api.md) | 实例文件管理接口与操作边界：上传下载、创建、编辑、删除、移动及冲突语义 |
| [nbt-preview-design.md](nbt-preview-design.md) | 只读 Java NBT/Region 懒加载、预算、稳定快照与显式打开方式 |
| [instance-deletion.md](instance-deletion.md) | 完整删除实例目录、失败保护、重试和安全边界 |
| [instance-operations.md](instance-operations.md) | 实例操作与事件：三态、结果、阻断续办、首页提示、安全删除与兼容边界 |
| [instance-operations-acceptance.md](instance-operations-acceptance.md) | 统一操作自动验收结果、未执行范围及后端/前端验证命令 |
| [modpack-install-design.md](modpack-install-design.md) | 整合包与服务端安装引擎详细设计 (Vanilla/Paper/NeoForge/Staging沙箱) |
| [modpack-fetcher-cache-design.md](modpack-fetcher-cache-design.md) | ModpackFetcher 缓存层架构设计 (L1 TTL元数据 + L2 磁盘CAS内容寻址 + SingleFlight) |
| [server-foundation-cache.md](server-foundation-cache.md) | 服务端安装与验证共用的基础缓存、Fabric 自动回退和升级回滚说明 |
| [server-metadata-sync-design.md](server-metadata-sync-design.md) | 设计一：独立维护版本、依赖、发布时间及服务端文件资料，不决定业务筛选规则 |
| [server-metadata-application-design.md](server-metadata-application-design.md) | 设计二：安装页如何按 MC 查询 Loader、筛选正式版、选择 Fabric installer，以及接入全局任务和实例安装 |
| [config-store-design.md](config-store-design.md) | 组件配置中心设计 (ConfigStore 强类型校验、自描述 Schema 与 Fetcher 完整配置规约) |
| [instance-management-design.md](instance-management-design.md) | 实例管理组件架构与功能设计规范 (启动前预飞巡检、Scoped VFS、配置可视化表单、模组生命周期、快照秒级回滚与崩溃诊断) |
| [instance-runtime-and-monitoring-design.md](instance-runtime-and-monitoring-design.md) | 实例启动、实时运行与监控架构设计规范 (分 Loader 专有启动设计、双向流式控制台、三轨日志、3秒性能采样与看门狗) |
| [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md) | 已验证的 Bridge MVP 制品、无认证私有 UDS 协议、版本矩阵与历史验收证据 |
| [bridge-compatibility-matrix.md](bridge-compatibility-matrix.md) | MC 1.20 至 26.x：按官方版本目录快速检查三种 loader 的选包覆盖、识别缺口，再用真服验证功能 |
| [instance-feature-matrix.md](instance-feature-matrix.md) | 系统管理中的 Bridge 兼容验证：版本树、工件验证与证据边界 |
| [mod-scanner-design.md](mod-scanner-design.md) | 模组扫描器（scanner-core/enrichment/events/ui）实际接口、派生缓存与审计分层、安装器平台提示契约，以及设计 vs 已实现差距 |
| [manual-mod-acquisition.md](manual-mod-acquisition.md) | 受限模组人工介入、逐项哈希校验上传、持久化等待任务与恢复安装 |

## 状态与优先级

- 已确认：个人使用、NeoForge 优先、auth session、仅 admin、无本地用户体系、MC 风格控件、三子项目与 doc 目录。
- 已有实现：Axum/Tokio HTTP 与静态资源骨架，React/TypeScript/Vite/Tailwind 交互原型，以及 ConfigStore、Secret、JVM、Fetcher、Installer、Instance、Bridge 核心库与验证 CLI。代码入口见 `mcs-backend/src/lib.rs`、`src/main.rs`、`src/web.rs`、`src/listen_config.rs`、`src/bin/` 与 `mcs-web/src/App.tsx`。
- 本轮新增：`application/`、`api.rs`、`auth.rs` 接入真实注册/查询/启停/预飞/runs/recover、可替换 ApplicationStore 与应用实例/运行记录 SQLite、在线 session/admin 鉴权和 CSRF；main 装配与恢复。具体边界以 [第一阶段 API](stage1-api.md) 为准。
- 当前边界：前端仍使用本地模拟数据；本阶段 running=spawn 非游戏 ready，未知进程不自动收养/kill，恢复需要管理员 confirm_stopped。其他核心存储未全部迁移 SQLite，完整 WS/备份等仍须按专题推进；隔离 Compose 固定五组合真实服验收及 115 项自动测试通过，见 [结果](../test-scripts/stage1/results.json) 和 [验收说明](../test-scripts/stage1/README.md)。NeoForge 为既有 runtime 验收，不是 fresh install；生产 Mini-Auth SSO 未验收（上游为隔离 mock），生产 Compose 未更新、本轮未部署。
- 设计建议：单机多实例模型、阶段顺序、未落地内部接口与部署细节。各专题保留历史设计，标题下的现状说明优先用于判断实现边界。
- 模组工作流已装配真实认证 API：安装不执行模组诊断/自动停用；信息同步与诊断各自单飞、可取消，有独立事件及日志。双平台信息按实际 hash 查询，无递归远程依赖树；批量停用需有效报告和确认清单 token，必需依赖级联及 Bridge 保护由后端复核。详细边界见 [模组策略](mod-platform-policy.md) 和 [工作流契约](mod-workflow-redesign.md)。
- 待定：真实整合包、auth 应用注册与站点验收、游戏端口授权。Bridge 已验证的版本组合见 Bridge 契约，不能外推其他版本。

发生冲突时按“用户最新确认 > 当前设计 > 原始 PDF”处理，修改需求应同步 Roadmap、相关专题和子项目说明，避免只改一处。子项目 README 不复制整份设计。

构建/测试命令见子项目 README；Bridge 版本矩阵与协议 Schema 见专门契约。更新实现时同步现状说明与证据；不要把历史测试数量当成当前自动通过保证，也不要声称支持未测试版本。

原始 PDF 保留在 [reference/t1.pdf](../reference/t1.pdf) 供追溯；临时提取文本和解析工具不纳入版本控制。所有凭据和真实运行数据禁止入库。
