# 文档索引与维护约定

## 核心与架构

| 文档 | 内容 |
| --- | --- |
| [product-roadmap.md](product-roadmap.md) | 产品范围、已实现能力、原则与后续路线图 |
| [architecture.md](architecture.md) | 单仓库模块化单体架构、子项目边界、状态机与持久化 |
| [deployment.md](deployment.md) | 环境变量、容器与健康检查、Compose、Nginx、游戏入口与运维验收 |
| [auth-integration.md](auth-integration.md) | 本地 SQLite 用户、唯一管理员初始化/密码重置、Cookie 会话与 CSRF |
| [ui-design.md](ui-design.md) | MC 风格视觉规范、CSS 设计 Token、弹层尺寸语义与可访问性 |
| [config-store-design.md](config-store-design.md) | 全局组件配置中心（`ConfigStore` 强类型 Schema、覆盖文件与容量单位） |
| [instance-storage.md](instance-storage.md) | `.mcs` 实例与全局目录归属、内容重复判定与只读走查 |

## 工作区、运行监控与操作

| 文档 | 内容 |
| --- | --- |
| [console-workspace.md](console-workspace.md) | 实例工作区、URL 路由、后台任务、运行日志、实时与历史指标监控 |
| [workspace-sync.md](workspace-sync.md) | 工作区快照（`GET /api/workspace/snapshot`）与 WebSocket 实时同步 |
| [game-messages.md](game-messages.md) | 基于 Bridge 的游戏内消息流、历史归档与配额管理 |
| [restart-schedule.md](restart-schedule.md) | 实例关停、倒计时广播、重启与每日计划 |
| [instance-operations.md](instance-operations.md) | 统一实例操作与事件模型（三态、结果、阻断续办与清理边界） |
| [instance-deletion.md](instance-deletion.md) | 完整删除实例目录、失败保护、重试与安全边界 |
| [instance-management-design.md](instance-management-design.md) | 实例管理组件架构设计（预飞巡检、VFS、模组与快照） |
| [instance-runtime-and-monitoring-design.md](instance-runtime-and-monitoring-design.md) | 实例启动、实时运行与遥测监控架构设计 |

## 文件、配置、世界与备份

| 文档 | 内容 |
| --- | --- |
| [data-config-design.md](data-config-design.md) | 配置发现与编辑、世界/玩家/NBT 浏览目标设计 |
| [instance-file-manager-design.md](instance-file-manager-design.md) | 实例文件浏览、搜索、图片预览与轻量文本编辑设计 |
| [instance-file-manager-api.md](instance-file-manager-api.md) | 实例文件管理 HTTP API 契约与冲突/只读安全边界 |
| [nbt-preview-design.md](nbt-preview-design.md) | 只读 Java NBT / Region 懒加载、预算与稳定快照 |
| [world-management.md](world-management.md) | 世界管理工作台（squaremap 地图托管、维度状态与区块索引） |
| [world-backups.md](world-backups.md) | 实例世界手动与定时备份、热备刷盘与恢复约束 |

## 模组、整合包、元数据与 JVM

| 文档 | 内容 |
| --- | --- |
| [import-workflow.md](import-workflow.md) | 本地 ZIP / MRPACK 导入与社区整合包安装工作流 |
| [modpack-browse-and-import.md](modpack-browse-and-import.md) | CurseForge / Modrinth 整合包检索与统一元数据模型 |
| [modpack-metadata.md](modpack-metadata.md) | 整合包版本清单与详情接口 |
| [modpack-install-design.md](modpack-install-design.md) | 整合包与服务端安装引擎设计（Vanilla / Paper / NeoForge / Staging） |
| [modpack-fetcher-cache-design.md](modpack-fetcher-cache-design.md) | 资源拉取缓存层架构设计（L1 元数据 + L2 磁盘 CAS + SingleFlight） |
| [manual-mod-acquisition.md](manual-mod-acquisition.md) | 受限模组人工介入、逐项哈希校验上传与阻塞恢复安装 |
| [mod-catalog-design.md](mod-catalog-design.md) | 第三方平台模组只读搜索与筛选设计 |
| [mod-catalog-api-contract.md](mod-catalog-api-contract.md) | 平台模组目录只读 API 契约 |
| [mod-scanner-design.md](mod-scanner-design.md) | 模组扫描器（scanner-core / enrichment / events）与缓存分层 |
| [mod-platform-policy.md](mod-platform-policy.md) | 独立同步与诊断、精确平台事实、客户端模组显式停用与依赖保护 |
| [mod-enrichment-provider-settings.md](mod-enrichment-provider-settings.md) | 模组信息同步远程供方开关与配置 |
| [mod-dependency-views.md](mod-dependency-views.md) | 已安装模组正反向依赖视图与来源证据边界 |
| [mod-install-selection.md](mod-install-selection.md) | 社区模组安装 v2 契约（先选主项与依赖，再获取校验与最终提交） |
| [mod-management-actions.md](mod-management-actions.md) | 模组新增、受管变更、影响预览、风险确认与安装日志 |
| [mod-community-acquisition.md](mod-community-acquisition.md) | 社区模组获取失败诊断、分发限制与独立手动上传 |
| [mod-upgrade.md](mod-upgrade.md) | 文件级模组升级、重复处理与递归依赖确认 |
| [mods-status-stream.md](mods-status-stream.md) | 模组状态变更 WebSocket 协议 |
| [jvm-management-design.md](jvm-management-design.md) | JVM 运行时管理、多版本探测与版本推荐设计 |
| [jvm-parameters.md](jvm-parameters.md) | 实例 JVM 参数控件、参数来源/锁定与精确 Java 主版本修复 |
| [server-foundation-cache.md](server-foundation-cache.md) | 服务端基础文件去重缓存与 Fabric 安装回退 |
| [server-metadata-sync-design.md](server-metadata-sync-design.md) | 服务端元数据同步模块设计（上游版本、依赖与安装器资料） |
| [server-metadata-application-design.md](server-metadata-application-design.md) | 安装页、全局任务与实例安装对服务端元数据的应用设计 |

## Bridge 伴生模组

| 文档 | 内容 |
| --- | --- |
| [bridge-artifacts-and-protocol.md](bridge-artifacts-and-protocol.md) | Bridge 制品管理、私有 UDS 协议与遥测/命令契约 |
| [bridge-compatibility-matrix.md](bridge-compatibility-matrix.md) | MC 1.20–26.x 三加载器兼容性验证方法、通配符策略与自动匹配 |
| [instance-feature-matrix.md](instance-feature-matrix.md) | 系统管理中的 Bridge 工件管理与实测证据边界 |
| [bridge-retirement.md](bridge-retirement.md) | Bridge 历史发布版本离线退役与回滚流程 |

## 维护约定

- **权威优先级**：用户最新确认与当前代码实现 > 专题契约文档 > 历史设计稿。修改核心行为时，应同步更新对应专题文档和索引。
- **不保留一次性流水账**：临时发版窗口记录、一次性迁移手顺、单次测试跑分快照或废弃提案应及时清理，避免误导后续维护者。
- **子项目文档边界**：`mcs-backend/README.md` 与 `mcs-web/README.md` 聚焦各自模块结构、构建与开发说明，不复制整份产品设计；`mc-bridge` 源码与测试文档维护在其独立子模块仓库中。
- **安全红线**：所有凭据、Cookie、API Key 与真实运行数据禁止入库。
