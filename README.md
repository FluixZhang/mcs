# MCS

面向个人使用、NeoForge 优先（同时支持 Fabric / Forge / Paper / Vanilla）的 Minecraft 服务器管理平台。

目标是提供完整的 **实例创建与导入 → 启停、控制台与游戏消息 → 实时与历史性能监控 → 配置、文件与世界浏览 → 模组生命周期管理 → 定时备份与重启** 闭环，而不只是 Web 启动器。

> 面板通过本地用户名、密码登录。首次使用或从旧版升级时，需要先用主程序初始化唯一管理员，见[本地账号与登录](doc/auth-integration.md)。

`MCS_DATA_PATH` 指定容器内的绝对数据根目录（默认 `/data`）。SQLite、实例、Java 运行时与 Bridge 运行目录分别位于其下的 `state/mcs.sqlite3`、`instances/`、`runtimes/java/` 和 `bridge-runtime/`。部署与环境变量说明见[部署约束与运维](doc/deployment.md)。

## 核心特性与设计原则

- **模块化单体架构**：Rust（Axum / Tokio / SQLite）后端内嵌 React + TypeScript + Vite + Tailwind CSS 前端静态资源（`rust-embed`），单容器部署，不引入微服务、Redis 或外部数据库。
- **本地认证与安全边界**：用户与会话保存在本地 SQLite（`admin` / `normal` 登录后均可使用全部面板功能），通过 `HttpOnly` Cookie 认证；写请求校验精确 `MCS_ALLOWED_ORIGIN` 与 `X-MCS-Request: 1`。
- **Minecraft 风格 UI 与 URL 路由**：方角、像素边框、凹凸按钮与深色石质主题，正文、日志和编辑器以可读性为先；前端采用基于 History API 的 URL 路由（`/instances/:id/:tab`、`/admin`），支持刷新保留上下文与浏览器前进/后退。
- **实时与历史指标监控**：通过 `GET /api/instances/:id/metrics` 提供进程 RSS 与 Bridge 实时遥测（TPS/MSPT、JVM 堆内存、在线玩家与维度），并通过后台采样器与 `GET /api/instances/:id/metrics/history?window=15m|1h|6h|24h` 在首页提供时间序列趋势浏览。
- **实例与世界运维**：支持控制台流式交互、游戏消息归档（`.mcs/messages/`）、实例文件浏览/搜索/编辑与只读 NBT/Region 预览、世界管理（squaremap 地图与区块索引）、定时与手动世界备份、定时/倒计时关停与重启。
- **模组与整合包生态**：外部资源拉取统一收敛到 `ArtifactFetcher`（Vanilla / Paper / Modrinth / CurseForge）及 CAS 磁盘缓存；交付到实例目录时去硬链接以保证实例隔离；支持社区模组浏览、版本升级、依赖诊断、仅客户端模组显式停用与受限模组人工补齐。
- **多加载器伴生 Bridge**：`mc-bridge` 独立子模块提供私有 UDS 协议（无认证、目录/Socket 权限隔离），支持 Fabric / Forge / NeoForge 实测兼容性验证与工件管理；基础运维不依赖 Bridge。
- **标准化容器与健康检查**：多阶段 `Dockerfile`（Node 构建前端 → Rust 构建后端与探针 → `ubuntu:noble` 非 root `mcs` 用户运行时），内置 `HEALTHCHECK` 探测 `GET /api/health`（含 SQLite 连通性就绪检查）；GitHub Actions 工作流（`.github/workflows/ci.yml`）覆盖前端类型检查/单测/构建与后端测试/Clippy，并把镜像发布到 `ghcr.io/fluixzhang/mcs`（main 推 `latest`，tag 推同名标签）。
- **凭据与配置治理**：敏感凭据通过 `secret` 模块由环境变量加载（如 `CURSE_FORGE_API_KEY`），`SecretValue` 自动脱敏为 `[REDACTED]`；非敏感运行参数统一由 `ConfigStore`（`$MCS_DATA_PATH/config/overrides.json`）管理。

## 目录结构

```text
mcs/
├── mcs-backend/       # Rust API、本地认证、Supervisor、SQLite、安装器、模组/世界/文件/监控
├── mcs-web/           # React + TypeScript + Tailwind 前端与 MC 风格组件
├── mc-bridge/         # 服务端伴生模组（Git 子模块：https://github.com/FluixZhang/mc-bridge.git）
├── doc/               # 架构、部署、认证、API 契约与各功能专题文档
├── tools/             # Bridge 发布/验证与运维辅助工具
└── test-scripts/      # 集成与烟测脚本
```

主仓库统一管理 MCS 后端、前端与文档；`mc-bridge` 作为独立 Git 子模块通过固定 commit 引入以保证可复现构建。

## 文档导航

完整索引与维护约定见 [doc/README.md](doc/README.md)，推荐阅读顺序：

1. [产品范围与路线图](doc/product-roadmap.md)
2. [架构与子项目边界](doc/architecture.md)
3. [部署约束、容器与运维](doc/deployment.md)
4. [本地账号与登录](doc/auth-integration.md)
5. [实例工作区、控制台与性能监控](doc/console-workspace.md)
6. [Minecraft 风格 UI 规范](doc/ui-design.md)
7. [后端模块与开发说明](mcs-backend/README.md)
8. [Bridge 协议与兼容性验证](doc/bridge-artifacts-and-protocol.md)

## 本地构建与测试

需要 Node.js / npm 与 Rust / Cargo 1.89+（Unix 环境用于 Bridge IPC）：

```bash
# 1. 前端检查与构建（需先生成 mcs-web/dist 供后端嵌入）
(cd mcs-web && npm ci && npx tsc --noEmit && npm run test:unit && npm run build)

# 2. 后端测试与发布构建
(cd mcs-backend && cargo test --all-targets)
(cd mcs-backend && cargo build --release --bin mcs-backend)
```

容器镜像可通过仓库根目录的 `Dockerfile` 执行多阶段完整构建，也可直接使用 CI 发布的 `ghcr.io/fluixzhang/mcs:latest`。启动前请配置 `MCS_ALLOWED_ORIGIN` 与 `MCS_DATA_PATH`，详见 [mcs-backend/README.md](mcs-backend/README.md) 和 [doc/deployment.md](doc/deployment.md)。

## 凭据与数据安全

禁止向仓库提交 auth cookie、API key、仓库访问令牌、私钥、真实存档或运行数据。Git remote 不携带凭据；所有运行时配置与数据存放在持久数据目录而非源码目录。
