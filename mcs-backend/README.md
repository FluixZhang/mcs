# mcs-backend

Rust 后端单体服务。

基于 Axum + Tokio 构建，分为 HTTP 入口与可独立验证的核心库：

- `src/main.rs` 负责启动；`src/listen_config.rs` 解析监听配置；`src/web.rs` 内嵌 `mcs-web/dist` 的静态 SPA，提供 `/api/health`、`/api/instances`、`/api/me`。健康信息版本取自 Cargo 包元数据；实例列表为硬编码演示数据，不代表真实运行状态。
- `src/lib.rs`：导出 `config`、`secret`、`jvm`、`fetcher`、`installer`、`instance` 与 Unix 平台的 `bridge`。已有 JVM 探测/下载、制品拉取、安装流水线、受限文件操作、实例进程管理及 Bridge 制品与 IPC 核心实现，不再是全待开发。
- `src/bin/`：`verify-jvm`、`verify-fetcher`、`verify-installer`、`bridge-artifact`、`verify-bridge` 等验证/操作 CLI。CLI 与库能力尚未完整接入 HTTP，不能据此声称 Web 已可管理真实服务器。

认证目标是现有 Mini-Auth session 与应用内 admin（见 [接入契约](../doc/auth-integration.md)）；`/api/me` 要求非空的 `x-auth-username` 与 `x-auth-user-id`，缺失/空值返回 401；有效身份仍固定返回 admin，身份头读取不等于 session 验证或角色授权。必须仅信任完成认证授权且覆盖客户端身份头的网关，不能让客户端直连后端伪造身份。`instance/world_manager.rs` 已有世界扫描、基础 level.dat 提取及 tar.gz 备份恢复核心方法；这不等于 Web 页面中的完整备份闭环已经交付。SQLite 持久化、完整 WebSocket 控制台、通用 NBT 浏览仍是设计/后续集成项。Bridge 已验证组合与历史证据见 [Bridge 契约](../doc/bridge-artifacts-and-protocol.md)。

## 本地开发与构建

从仓库根目录执行（需 Node/npm、Rust/Cargo；Bridge IPC 使用 Unix）：

```bash
(cd mcs-web && npm ci && npm run build)
cd mcs-backend
cargo test --all-targets
cargo build --release --bin mcs-backend
PORT=8080 ./target/release/mcs-backend
```

`HOST` 默认 `0.0.0.0`，只接受 IPv4/IPv6 地址文字值（不接受主机名）；`PORT` 默认 `8080`，允许 `0..65535`（`0` 由系统分配端口）。无效或空设置导致启动报错，不静默回退。`RUST_LOG` 控制日志级别。前端需先构建，release 编译才会嵌入新资产。当前 HTTP 入口不自动初始化所有核心服务，也不读取一份通用持久化 ConfigStore 配置文件。

验证 CLI 的参数与副作用先查对应 `src/bin/` 源码及 [Bridge 契约](../doc/bridge-artifacts-and-protocol.md)，不要假设均支持 `--help`；涉及下载、Java 启动或实例写入的验证须使用专用测试数据目录，不在生产实例上盲跑。测试数量及真实服兼容性以对应执行日志为准。
