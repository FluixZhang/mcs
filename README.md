# MCS

面向个人使用、NeoForge 优先的 Minecraft 服务器管理平台。

目标是连接 **实例导入 → 启停与控制台 → 配置和数据浏览 → 备份恢复 → 自动安装**，而不只是提供 Web 启动器。

> 当前阶段：后端核心组件与验证 CLI 已实现；mc-bridge 已验证 Minecraft 1.20.4 / NeoForge 20.4.237 / Java 17。前端及生产 HTTP 路由的完整串联仍分阶段推进，具体边界以设计文档和测试证据为准。

## 已确定的设计

- 已采用 Rust/Axum/Tokio 与 React/TypeScript/Vite/Tailwind CSS；SQLite 是持久化设计目标，当前核心存储实现主要为内存/文件，不能视为已接入 SQLite。
- 使用已有 auth 应用的 `auth_session`，只支持应用内 `admin` 角色；不维护本地用户表、密码或登录 session。
- Minecraft 风格方角、像素边框、凹凸按钮与物品槽；正文、日志和编辑器以可读性为先。
- 配置采用源码兜底、无损结构编辑与 NeoForge Schema 增强；游戏数据第一版只读。
- 先接管真实已有实例，再扩展 Bridge 和自动安装；基础运维不依赖 Bridge。
- 外部网络资源统一收敛：所有资源拉取与检索必须统一走 `ArtifactFetcher` 门面及子组件（Vanilla, Paper, Modrinth, CurseForge），严禁各业务模块私自发起裸 HTTP 请求。
- 配置治理目标：外部端点 URL、API 超时与默认参数统一收敛到 `ConfigStore`；当前已有组件 Schema 与内存配置实现，尚非全局配置迁移完成的保证。
- 实例物理文件独立原则：缓存采用 CAS 内容寻址与阶段性硬链接加速，但交付到实例目录时彻底去硬链接，防止全局缓存池被污染。
- 机密与凭据治理：`secret` 模块提供环境变量加载（如 `CURSE_FORGE_API_KEY`，亦兼容 `CURSEFORGE_API_KEY`）和显式测试覆写；请求缺失机密时返回错误。现有 Fetcher 仍兼容优先读取 ConfigStore 中的 `curseforge_api_key`；生产应使用环境机密并避免将明文写入普通配置导出。`SecretValue` 的 Debug/Display 自动显示 `[REDACTED]`，但显式取值及普通配置值不具备同等保护，禁止向代码库或日志写入明文凭据。
- 关注点分离（UI 渲染与 Installer 核心解耦）：下载进度条（终端进度条、Web 端像素进度条）由应用层（CMD 消费者、WebSocket 订阅者）接收细粒度事件 `InstallProgressEvent` 后独立渲染；Installer 核心只输出语义化阶段日志，避免终端控制符污染持久化数据库。

## 目录

```text
mcs/
├── mcs-backend/       # Rust API、认证、Supervisor、配置/数据、备份与任务
├── mcs-web/           # Web 前端和 MC 风格组件
├── mc-bridge/         # 服务端伴生模组（Git 子模块：https://gitea.fluix.site/fluix/mc-bridge.git）
├── doc/              # 产品、架构、接入、UI、配置数据与部署设计
└── reference/        # 原始讨论 PDF
```

主仓库统一管理 MCS 后端、前端与文档；`mc-bridge` 服务端伴生项目作为独立的 Git 子模块（`https://gitea.fluix.site/fluix/mc-bridge.git`）引入，通过固定 commit 保证构建可复现。各子项目独立构建。

## 文档导航

建议按以下顺序阅读：

1. [产品范围与 Roadmap](doc/product-roadmap.md)
2. [架构与子项目边界](doc/architecture.md)
3. [auth session 接入契约](doc/auth-integration.md)
4. [MC 风格 UI 规范](doc/ui-design.md)
5. [数据与配置浏览设计](doc/data-config-design.md)
6. [部署约束与验收](doc/deployment.md)
7. [文档维护约定](doc/README.md)

原始参考：[t1.pdf](reference/t1.pdf)。原始讨论不等于实施承诺，有冲突时以当前确认范围及设计文档为准。

## 本地构建与当前边界

```bash
(cd mcs-web && npm ci && npm run build)
(cd mcs-backend && cargo test --all-targets)
(cd mcs-backend && cargo build --release --bin mcs-backend)
```

先生成前端 `dist/` 再编译后端；具体运行参数见 [后端 README](mcs-backend/README.md)。Web 目前是本地模拟交互原型，HTTP 实例列表也是演示数据，不能据页面上的成功提示判断真实启停、备份或认证已完成。

Bridge 已验证的 MC/NeoForge/Java 组合见 [制品与协议契约](doc/bridge-artifacts-and-protocol.md)。正式整合包与存档样例、面板域名及 auth 应用授权、游戏 TCP/UDP 入口仍需确定与验收，详见 Roadmap。

## 凭据与数据

禁止提交 auth cookie、API key、Gitea token、私钥、真实存档及运行数据。Git remote 不携带凭据；运行时配置与数据存放在服务目录而非源码目录。
