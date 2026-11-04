# mcs-backend

Rust 后端子项目，当前仅建立职责与设计边界，尚未初始化 Cargo 工程。

建议技术：Axum、Tokio、SQLite；负责 API/WS、auth session 校验和唯一 admin 授权、实例与 Java 生命周期、日志命令、配置、只读数据、任务、备份和安装。

不维护用户、角色或登录 session 表；不签发本地登录态。审计记录 auth sub。不挂 Docker socket，不提供任意宿主路径访问。

- [架构](../doc/architecture.md)
- [auth 接入](../doc/auth-integration.md)
- [配置与数据](../doc/data-config-design.md)
- [Roadmap](../doc/product-roadmap.md)

待首轮环境验证后补充 Cargo 配置、实际运行与测试命令。
