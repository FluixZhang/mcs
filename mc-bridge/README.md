# mc-bridge - MCS 统一服务端伴生桥接工程

`mc-bridge` 是 MCS 架构中运行在 Minecraft JVM 服务端内部的**统一伴生插件/模组工程**。

原 `neoforge-bridge` 升级为此统一项目，旨在抹平不同 Loader（Vanilla / Paper / NeoForge / Forge / Fabric）之间的能力断层与异构命令差异，向宿主机 MCS 后端暴露**标准统一的 IPC 接口协议与一致的观测/控制能力**。

---

## 1. 架构定位与设计目标

- **统一协议契约 (Unified Protocol Contract)**：无论底层是哪个 Loader，对外（向 MCS 后端）全部通过统一的 IPC 协议（Unix Domain Socket 或本地 Loopback TCP）交换结构化 JSON 数据。
- **一致的能力矩阵 (Consistent Capabilities)**：
  - 高精度实时 TPS 与毫秒级 MSPT（不依赖第三方模组）；
  - 全球各维度实时活跃区块数与实体分布拆分；
  - 精确在线玩家详情（UUID、延迟 Ping、所在维度、坐标）；
  - 结构化控制台命令执行与回执通道；
  - 维度重置前的安全卸载（Unload & Flush）握手。
- **最大化代码复用 (Code Reuse)**：采用分层多项目架构（`bridge-common` 核心抽象 + 各 Loader 适配子项目）。
- **跨版本兼容设计 (Version Abstraction Layer)**：将版本变动与混淆反射隔离在底层，核心业务协议跨版本保持稳定。

---

## 2. 工程模块划分

```text
mc-bridge/
├── bridge-common/      # 核心跨平台逻辑、协议编解码、环形缓冲区、IPC 通信端
├── bridge-bukkit/      # Paper / Purpur / Spigot 插件适配端
├── bridge-neoforge/    # NeoForge 模组适配端 (基于 NeoForge EventBus)
├── bridge-forge/       # Forge 模组适配端 (基于 Forge EventBus)
├── bridge-fabric/      # Fabric 模组适配端 (基于 Fabric API / Mixin)
└── bridge-vanilla/     # 原版 Java Agent 注入适配端 (零侵入支持纯净原版)
```

详细架构与协议设计规范参见：
- [统一伴生桥接工程架构与协议规范 (doc/instance-runtime-and-monitoring-design.md)](../doc/instance-runtime-and-monitoring-design.md)
- [架构与协议边界](../doc/architecture.md)
