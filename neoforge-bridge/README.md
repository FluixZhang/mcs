# neoforge-bridge

NeoForge 服务端伴生模组，当前仅建立职责说明，尚未初始化 Gradle 工程或选择游戏版本。

使用 Java/Gradle，针对确定的 MC/NeoForge 版本构建。目标是服务端安装即可使用，需真实验证不存在客户端类依赖。

提供显式、可协商的能力：配置归属/可用规范、运行时玩家和维度、聊天、TPS/MSPT、结构化命令回执。不承担 Java 保活、文件备份和用户认证。

不接收浏览器 auth session；与 Rust 后端使用实例级认证和受限连接。所有游戏数据访问遵守线程约束、时间和容量预算；不提供任意反射或全地图无限扫描。

- [架构与协议边界](../doc/architecture.md)
- [数据与配置](../doc/data-config-design.md)
- [Roadmap](../doc/product-roadmap.md)

待确定 MC/NeoForge/Java 版本后补充实际 MDK、Gradle 配置、构建命令和兼容矩阵。
