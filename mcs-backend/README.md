# mcs-backend

Rust 后端单体服务。

基于 Axum + Tokio 构建，负责：
- 静态前端 SPA 资产的内嵌（`rust-embed`）与托管（支持 SPA 路由 fallback）；
- 平台 API（`/api/health`, `/api/instances`, `/api/me` 等）；
- 对接 Mini-Auth 网关与 Session 鉴权（`mc.kczhang.x`）；
- 未来负责接入 Supervisor 进程管理、NeoForge Bridge 通信、NBT 与配置文件解析。

## 本地开发与构建

```bash
# 构建 release 二进制 (需预先在 mcs-web 执行 npm run build 生成 dist)
cargo build --release

# 直接运行
./target/release/mcs-backend
```
