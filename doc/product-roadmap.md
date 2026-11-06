# MCS 产品范围与 Roadmap

状态：核心组件与验证 CLI 已有实现，本轮接入第一阶段真实实例 API、应用实例/run SQLite、在线 session/admin 与 CSRF，见 [第一阶段 API](stage1-api.md)。前端仍为模拟原型，隔离五组合真实服 API 与 115 项自动测试通过，见 [结果](../test-scripts/stage1/results.json) 和 [验收说明](../test-scripts/stage1/README.md)；NeoForge 为既有 runtime 非 fresh install、生产 Mini-Auth SSO 未验收，生产 Compose 未更新、本轮不部署；R0/R1 的完整运维闭环仍未据此全项完成。以下是产品目标与分阶段验收要求，不是已完成功能清单。原始参考为 `reference/t1.pdf`，本文与其他设计文档以用户后续确认的范围为准。

## 1. 已确认与建议范围

### 已确认

- 面向个人使用，优先 NeoForge，不设计多人托管平台。
- MCS 只支持 `admin` 角色；不做用户注册、用户管理、多角色或本地用户表。
- 使用已有 auth 应用的 session；应用角色在 auth 管理。MCS 不另发登录 session。
- 前端使用 Minecraft 风格的控件、按钮等元素。
- 按 `mcs-backend/`、`mcs-web/`、`mc-bridge/`（历史名称 `neoforge-bridge/`）、`doc/` 分子项目。后端、前端与文档统一仓库，Bridge 是独立仓库的固定 commit Git 子模块。
- Rust 后端、Tailwind CSS 前端；通过服务端模组增强游戏内管理。

### 实现建议，待首轮技术试走确认

- Linux、单机；数据模型支持多实例，先用一个实例完成验收。
- Rust 使用 Axum + Tokio + SQLite；前端使用 React + TypeScript + Vite + Tailwind CSS。
- 优先接管已有服务端，再做自动安装；基础运维不依赖 Bridge。
- Bridge 已验证 Minecraft 1.20.4 / NeoForge 20.4.237 / Java 17，精确矩阵与历史证据见 [Bridge 契约](bridge-artifacts-and-protocol.md)；真实整合包与完整平台闭环仍需验收，不能外推其他版本支持。

## 2. 功能边界

| 模块 | 最小能力 | 后续增强 |
| --- | --- | --- |
| 实例与运行环境 | 导入现有服务端、Java 路径、版本、JVM argv | Java 安装、兼容规则 |
| Supervisor | 启停、重启、优雅退出、退出信息、有限重试 | 定时重启、升级切换 |
| 控制台与日志 | stdout/stderr、stdin、WS、日志尾部与滚动保存 | 搜索、诊断 |
| 配置与文件 | 配置发现、源码编辑、properties 表单、校验、diff、冲突检查 | TOML 无损表单、NeoForge Schema |
| 游戏数据 | 世界概览、磁盘占用、玩家数据、通用只读 NBT | Bridge 实时数据、特定 Mod 页面 |
| 备份与恢复 | 停服归档、校验、恢复保护、保留策略 | 热备、S3、快照 |
| 长任务 | 持久化状态、进度、事件、失败与重试 | 断点恢复、阶段性取消 |
| 安装与分发 | 本地服务端包导入和检测 | CurseForge Server Pack、受支持 manifest |
| NeoForge Bridge | 握手、能力协商、心跳、结构化回执 | 玩家、聊天、维度、TPS/MSPT、配置元信息 |
| 性能观测 | Java CPU/RSS、磁盘容量 | JVM、游戏指标、Spark 集成 |
| 认证与审计 | auth session 验证、唯一 admin 角色、关键操作记录 | 不规划本地用户体系或多角色 |

游戏内玩家的 UUID、白名单和封禁属于 Minecraft 领域数据，不是 MCS 登录用户管理。

不纳入当前范围：计费、多租户、细粒度角色、用户管理后台、多节点、Paper Bridge、通用 NBT 写入、自动删区块、全地图渲染。若未来需要，另立需求，不预先建设。

## 3. 实现原则与原 PDF 修正

- CurseForge 不是所有包都能全自动部署。优先关联 Server Pack，其次受支持 manifest，未知包人工确认。
- 尊重下载授权与分发限制，缺失文件进入 WaitingForUser；不绕过限制抓取下载链接。API Key 不进入前端与仓库。
- 客户端 manifest 不保证服务端兼容；`isServerPack` 不是单个 Mod 的环境兼容性标志。
- EULA 必须由管理员明确同意后写入，不默认接受。
- 不自动执行包内脚本；安装器也需要来源校验、最小权限和资源限制。启动使用 executable/argv，不拼接任意 shell 命令。
- 先验证停服备份恢复，再做热备；save-off/save-all flush 不保证模组独立存储一致。
- 指标注明宿主机、容器、Java 或游戏来源；Rust 进程采集不等同 JVM/TPS 数据。
- Bridge 超时表示失联，不自动等同死锁；重试需要退避与熔断。
- 配置保存不等于运行时生效；未知配置默认停服修改。游戏数据首版只读。
- 个人使用仍要防目录穿越、符号链接逃逸、解压炸弹、CSRF、日志/聊天注入。

## 4. 分阶段 Roadmap

### R0：工程基线与真实环境试走

交付：三个子项目边界、auth 接入契约、MC 风格 UI 规范；确定一套真实 MC/NeoForge/Java/整合包组合，验证 Java 生命周期与网络方案。

验收：真实环境可重复启停；auth 有效 admin 放行、无角色拒绝；明确兼容清单与游戏入口。当前已有工程骨架和核心验证，但不代表以上 R0 全项通过；认证和网络等仍需独立验收。

### R1：可接管现有服务器的最小闭环

交付：auth 中间件、实例导入、Supervisor、MC 风格基础布局和控件、控制台、进程指标、任务基础、配置源码与 properties 表单、世界概览、停服备份恢复。

验收：登录 -> 启动 -> 指令 -> 停服改配置 -> 重启 -> 备份 -> 修改世界 -> 恢复并加载；后端重启不重复启动 Java；未登录/非 admin 不能读日志或操作；撤销 session 后持续连接在定义的时限内断开。

### R2：配置与数据浏览完善

交付：TOML 无损编辑、配置来源与模板分组、玩家列表、背包/末影箱只读展示、stats/advancements、通用 NBT。

验收：注释与未知字段保留；外部修改发生冲突；损坏与超大文件受限；标明磁盘数据可能过期；用真实存档覆盖目标 DataVersion。

### R3：NeoForge 运行时联动

交付：Bridge 协议、配置归属与可用 Schema、实时玩家与维度、聊天、TPS/MSPT、结构化命令结果。

验收：当前私有 UDS MVP 使用目录/Socket 权限及版本、run_id 校验，无 secret/token 认证；历史实例级认证目标保留给未来跨信任边界方案，不作为现有协议能力。游戏 API 在线程允许的位置采样；消息有界；断线可降级；运行值与磁盘值不混淆。

### R4：自动安装流水线

交付：本地包 -> CurseForge Server Pack -> 受支持 manifest，提供检测、安装计划、下载校验、授权补文件、Loader 安装、EULA 确认、首次启动诊断。

验收：支持清单内样例可安装；未知脚本不执行；staging 隔离失败，不污染现有世界；每步可追踪。

### R5：日常运维成熟化

交付：定时任务、按一致性等级设计的热备、远端存储、恢复演练、升级回滚、按实际 Mod 需求增加配置适配。

验收：覆盖磁盘满、任务中断、损坏备份、启动失败及回滚；关键操作可追溯。

不在实际兼容矩阵和开发投入明确前承诺工期。先把管理和浏览做实，再自动安装。

## 5. 尚待决定

1. 首批真实整合包与完整闭环验收。当前第一阶段固定矩阵为 Vanilla 1.7.10/1.12.2/1.20.4、NeoForge 1.20.4/20.4.237、Forge 1.12.2/14.23.5.2860，隔离环境验收已通过，NeoForge 为既有 runtime 启动/API 非新装；真实整合包与生产 SSO/入口仍需独立验收。不存在 NeoForge 1.12，也不混同于 Bridge 历史单一组合验收。
2. 首次导入已有服务端的路径及样例存档。
3. 面板正式域名，以及 auth 中 mcs 应用的注册、域名绑定与 admin 授权。
4. 公网游戏连接方案与 TCP/UDP 网关端口授权。
