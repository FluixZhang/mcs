# MCS 实例管理组件架构与功能设计规范 (Instance Management Component)

> **现状与范围**：`mcs-backend/src/instance/` 已有内存实例注册、启动/停止与命令、JVM 参数、预飞检查、Scoped VFS、Mod 管理、世界扫描及 tar.gz 备份恢复核心方法，并已接入后端 Bridge 核心服务。本轮 `application/` 与 `api.rs` 已接入注册/查询/启停/预飞/运行记录/恢复，应用实例与 run 存入 SQLite；完整契约以 [第一阶段 API](stage1-api.md) 为准。running=spawn 非游戏 ready，不收养/kill 存储 PID，恢复须管理员 confirm_stopped。无损可视化配置、秒级快照回滚、完整崩溃诊断、WS 与真实 Web 闭环仍是目标设计，隔离五组合真实服通过证据见 [第一阶段验收](stage1-api.md#7-固定验收矩阵与证据状态)（NeoForge 既有 runtime、非 fresh install；生产 SSO 未验收）。以下多 Loader 与“小团队”场景是技术背景，不改变当前个人使用、NeoForge 优先、单一 admin 的产品范围，也不构成兼容矩阵。

## 1. 概述与定位

实例管理组件（`Instance Management Component`）是 MCS (Minecraft Server Manager) 系统的核心业务中枢。它承上对接由安装流水线（`Installer Pipeline`）构建并原子交付的服务端目录，向下负责实例运行前的静态巡检、运行环境与参数定制、运行时的文件/配置/模组/存档受控管理，以及异常崩溃后的排障诊断。

本设计紧密围绕**个人与小团队联机开服场景**，优先强化 **NeoForge / Forge / Fabric / Paper** 的实战运维体验，严格落实**状态互斥机制（编辑与变更仅在实例停止状态允许）**、**参数源职责分工**、**模组兼容性检查**、**统一的世界备份与回滚**以及**模组自定义维度支持**。

---

## 2. 总体架构与数据流

```text
                        ┌──────────────────────────────────────────────┐
                        │            MCS Web UI (Minecraft 风格)       │
                        └──────────────────────┬───────────────────────┘
                                               │ HTTP REST / WebSocket
                        ┌──────────────────────▼───────────────────────┐
                        │             Axum Instance Router             │
                        │        (/api/instances/{instance_id}/...)   │
                        └──────────────────────┬───────────────────────┘
                                               │
                        ┌──────────────────────▼───────────────────────┐
                        │    [Guard] 状态互斥拦截器 (State Guard)       │
                        │   (非 Stopped 状态严格拒绝任何写与编辑操作) │
                        └──────────────────────┬───────────────────────┘
                                               │
               ┌───────────────────────────────┼───────────────────────────────┐
               ▼                               ▼                               ▼
      ┌──────────────────┐            ┌──────────────────┐            ┌──────────────────┐
      │  运行环境与参数  │            │  配置可视化引擎  │            │  虚拟文件系统    │
      │  (JVM & Args)    │            │  (Config Engine) │            │  (Scoped VFS)    │
      └────────┬─────────┘            └────────┬─────────┘            └────────┬─────────┘
               │                               │                               │
               ├───────────────────────────────┼───────────────────────────────┤
               ▼                               ▼                               ▼
      ┌──────────────────┐            ┌──────────────────┐            ┌──────────────────┐
      │  模组与兼容性    │            │ 存档与统一备份   │            │ 崩溃与日志诊断   │
      │ (Mod Management) │            │ (World & Backup) │            │ (Crash Analyzer) │
      └────────┬─────────┘            └────────┬─────────┘            └────────┬─────────┘
               │                               │                               │
               └───────────────────────────────┼───────────────────────────────┘
                                               ▼
      ┌──────────────────────────────────────────────────────────────────────────────────┐
      │                     底座存储与隔离沙箱 (Strict File Sandbox)                     │
      │           /instances/{instance_id}/ (canonicalized path, symlink safe)           │
      └──────────────────────────────────────────────────────────────────────────────────┘
```

---

## 3. 运行环境与启动参数定制设计

针对用户可定制的 Java 运行时以及启动命令参数，需要严格界定 Loader 生成的 `unix_args.txt` 与服务层参数的权责关系。

### 3.1 `unix_args.txt` 的定位与职责划分
- **权责分工**：
  - `libraries/.../unix_args.txt` 由 Loader（NeoForge / Forge 官方安装器）生成，内部包含了复杂的模块路径（Module Path）、引导主类与数百个类路径 Jar 依赖。该文件**作为由安装器管理的只读依赖配置源**，MCS 服务端不直接篡改或覆写该文件，避免 Loader 升级、校验或重装时产生脏数据或启动失败。
  - 用户自定义的启动参数（如 `-Xms`, `-Xmx`, `-XX:+UseG1GC`, `-D...` 系统属性）由 MCS 统一在实例元数据（`InstanceMetadata.jvm_options`）中集中维护，或同步持久化到标准规范文件（如 `user_jvm_args.txt`）。
- **命令行动态合成规则**：
  启动实例时，由 MCS 运行器统一拼装各部分参数：
  ```bash
  {java_path} {user_jvm_flags} @{loader_unix_args_path} {game_args}
  ```
  例如 NeoForge：
  ```bash
  /data/runtimes/java/temurin-21/bin/java -Xms2048M -Xmx6144M -XX:+UseG1GC @libraries/net/neoforged/neoforge/20.4.80/unix_args.txt nogui
  ```
  对于 Fabric 或 Vanilla（无 `unix_args.txt`）：
  ```bash
  /data/runtimes/java/temurin-17/bin/java -Xms2048M -Xmx4096M -jar fabric-server-launch.jar nogui
  ```
- **配置与修改支持**：
  - 允许在实例概览中自由切换已探测到的系统/托管 Java 运行时（Java 8/17/21 等）；
  - 允许修改最小堆内存（`-Xms`）、最大堆内存（`-Xmx`）、额外 JVM 参数与游戏端参数（如 `nogui`）；
  - 支持直接在前端“只读查看”由 Loader 生成的原始 `unix_args.txt` 内容，方便排查类路径依赖；
  - **状态限制**：**仅在实例处于 `Stopped` 状态时允许保存修改**。

---

## 4. 严格的状态互斥准则 (State Guard)

为了保证游戏服务器数据的一致性与防止文件写冲突，系统确立以下刚性状态约束：

1. **写操作强互斥**：
   - 只要实例处于 `Starting`、`Running` 或 `Stopping` 状态，**后端拦截器一律拒绝以下编辑与写操作**（返回 `HTTP 409 Conflict / InstanceNotStopped`）：
     - 切换 Java 运行时或修改 JVM 堆内存与命令行参数；
     - 修改、覆盖、重命名或删除任何配置文件（如 `server.properties` 等）；
     - 上传、安装、删除、启用或禁用模组（Mods）；
     - 回滚世界存档（Restore Backup）、切换主世界目录或重置维度；
     - 虚拟文件系统（VFS）中的文件重命名、删除、覆盖写入与上传。
2. **只读操作始终开放**：
   - 即使实例正在运行，仍允许：实时控制台输出流查看、运行状态监测、文件内容预览（只读）、日志查看与统一世界备份创建。

---

## 5. 功能模块详细设计

### 5.1 启动前实例概况与预飞巡检 (Pre-flight Inspection)
在启动实例之前，提供全局运行态指标与健康检查，拦截可能导致启动失败的配置冲突。

1. **核心元数据展示**：
   - 实例名称、版本编号、MC 核心版本与 Loader 标识（如 `Minecraft 1.20.1 (NeoForge 20.4.80-beta)`）。
   - 图标识别：展示 Modpack 来源（Modrinth / CurseForge / 自建）与对应 Logo。
   - 运行环境绑定：展示当前绑定的 Java 路径、发行版版本（如 `Adoptium Temurin 21.0.2`）以及架构信息（`x86_64` / `aarch64`），支持一键下拉切换已注册的合法 Java 环境。
   - 启动命令合成预览：根据内存分配（`-Xms`, `-Xmx`）、GC 调优参数、Loader 参数实时生成完整的可执行命令供调试核验。

2. **预飞自检清单 (Pre-flight Health Checks)**：
   - **端口冲突检测**：读取 `server.properties` 中的 `server-port` 与 `rcon.port`，扫描系统当前所有正在监听的 TCP 端口以及其他正在运行的 MCS 实例，若冲突立即标红并预警。
   - **EULA 同意确认**：扫描 `eula.txt` 中是否声明 `eula=true`。未同意时提供一键“同意并保存”快捷操作。
   - **核心入口可达性校验**：确认 `server.jar`、`unix_args.txt` 或引导 jar 确实存在且非空，规避安装不完整导致的挂死。
   - **宿主机内存余量检查**：比对当前设定的 `-Xmx` 与宿主机实际可用物理内存，当可用内存低于设定值 80% 时给出超配预警。

---

### 5.2 虚拟文件系统与安全沙箱 (Scoped VFS)
提供针对实例工作目录的受控文件浏览与操作功能，严格防范越权与误操作。

1. **目录沙箱与防逃逸 (Path Traversal & Symlink Defense)**：
   - 所有文件操作请求参数（`relative_path`）必须通过严密的安全审计：
     - 禁止包含 `..` 或任何形式的跨目录序列；
     - 必须使用绝对路径规范化：`canonicalize(&root.join(relative_path))`；
     - 规范化后的目标路径必须前缀匹配实例根路径 `canonicalized_root`；
     - 拒绝解析指向实例根目录外部的软链接（Symlink Escape），防止逃逸读取宿主机敏感文件（如 `/etc/passwd`）。
   - 禁止删除或移动受保护的内部系统管理文件（如 `.mcs/` 状态锁文件）。

2. **核心文件操作支持**：
   - **浏览**：分页或分层获取当前目录结构，附带元数据（文件大小、最后修改时间、MIME 识别、是否只读）。
   - **检索与过滤**：支持文件名模式搜索（如 `*.log`, `*.toml`, `*.jar`）。
   - **新建 / 重命名 / 移动 / 批量删除**（仅限 `Stopped` 状态）。
   - **文本预览与编辑**：单次限制加载不超过 5MB 文本；日志类大文件仅逆向读取最新尾部 1,000 行。
   - **流式上传与下载**：支持大文件断点续传与拖拽上传；支持指定子目录实时打包为 `.zip` 流式下载。

---

### 5.3 配置文件可视化与智能表单 (Config Engine)
将枯燥、冗长且易错的配置文件转化为 Minecraft 风格的可视化表单与高保真代码编辑器。

1. **`server.properties` 可视化表单**（仅在 `Stopped` 状态允许保存）：
   - **网络与连接**：`server-port`（端口）、`online-mode`（正版验证开关）、`max-players`（最大玩家数）、`prevent-proxy-connections`。
   - **游戏机制**：`difficulty`（和平/简单/普通/困难）、`gamemode`（生存/创造/冒险/旁观）、`hardcore`（极限模式）、`pvp`（玩家对战）、`spawn-monsters`（生成怪物）、`enable-command-block`（启用命令方块）。
   - **世界与视距**：`level-name`（主存档名）、`level-seed`（世界种子）、`view-distance`（视距半径，带小团队防卡推荐标尺）、`simulation-distance`（模拟距离）。
   - **MOTD 标语实时渲染**：支持 Minecraft 原生样式代码（如 `§a`, `§l`, `§e`）实时像素预览与双行样式排版。

2. **高级代码编辑器 (Advanced Code Editor)**：
   - 支持主流配置文件语法高亮（JSON, TOML, YAML, INI, Properties, CFG）。
   - **保存前备份与一键版本回滚 (Config Revisions)**：
     - 文件编辑器在覆盖文件前将原始内容和版本清单一起写入 `.mcs/file-editor/*.bak`，每个路径最多 3 个版本、每个实例合计最多 20 MiB。它与世界归档目录 `.mcs/backup/` 的内容和保留策略不同；
     - 提供 Diff 差异对比，若因手滑修改导致服务无法开机，支持一键还原。

---

### 5.4 模组管理与基本兼容性检查 (Mod Lifecycle & Compatibility Guard)

支持**从远程平台（Modrinth / CurseForge）在线安装模组**与**本地上传模组 Jar**，并支持启用、禁用与物理删除。

1. **基本兼容性检查（Compatibility Guard）**：
   无论模组来自远程检索安装还是本地拖拽上传，在落盘前均执行轻量静态检查：
   - **格式合法性**：校验是否为合法的 Zip/Jar 归档；
   - **元数据与 Loader 匹配**：
     - 读取 Jar 包内清单（`META-INF/neoforge.mods.toml`、`META-INF/mods.toml`、`mcmod.info` 或 `fabric.mod.json`）；
     - 比对当前实例的 Loader 类型：例如若当前实例为 `Fabric`，上传了仅含 `neoforge.mods.toml` 的 Forge 模组，立即拦截并报错 `IncompatibleLoader: Mod requires NeoForge/Forge, but current instance is Fabric`；
   - **Minecraft 版本匹配**：比对清单内声明的兼容 MC 版本区间（如 `[1.20.1]`）；
   - **依赖（Dependencies）缺失检测**：
     - 提取清单中声明的必须前置（`mandatory = true` 或 `depends`）；
     - 检查当前 `mods/` 目录下是否已有对应 Mod ID；若缺失，允许用户选择“继续安装并提示缺失依赖”或“从平台联动安装前置”。

2. **模组状态与文件管理**：
   - **启用 / 禁用开关**：采用标准 `.jar` ↔ `.jar.disabled` 原子重命名无损切换；
   - **彻底删除**：将选中的模组从 `mods/` 目录彻底清理；
   - **在线检索加装**：基于已构建的 `ArtifactFetcher`，在管理界面直接按关键字检索 Modrinth / CurseForge 适合当前 MC 与 Loader 版本的模组一键装入。

---

### 5.5 存档管理、模组维度浏览与统一备份体系 (World & Unified Backup System)

摒弃复杂快照链，采用清晰可靠的**世界管理、模组维度识别、统一备份与安全回滚**机制。

1. **主世界与模组自定义维度浏览 (Dimension Inspector)**：
   - **主世界信息提取**：
     - 解析主世界（由 `server.properties` 中的 `level-name` 指定）根目录下的 `level.dat`（NBT 格式）；
     - 读取地图种子（Seed）、游戏时间与天数（Game Time / Days）、出生点坐标（X, Y, Z）；
   - **多维度与模组自定义维度扫描**：
     - 原版维度：主世界（`world/region`）、下界（`world/DIM-1`）、末地（`world/DIM1`）；
     - **模组自定义维度支持**：
       - 现代 MC (1.16+ / 1.20+)：自动递归扫描 `world/dimensions/{namespace}/{dimension_name}/`（如暮色森林 `dimensions/twilightforest/twilight_forest`、天境等）；
       - 传统 MC (1.12.2)：自动扫描 `world/DIM*`（如 `DIM7`, `DIM-42` 等）；
     - **维度管理指标**：展示各维度的名称、区块文件数量（`.mca` 计数）与磁盘占用体积；
     - **独立维度重置**：支持在实例停止状态下单键重置指定维度（如地狱、末地或模组维度），在不损坏主世界建筑资产的前提下刷新探索资源。

2. **统一备份体系 (Unified Backup Pipeline)**：
   **静态备份与运行时备份保持高度逻辑一致性**，产物统一为带有清晰元数据的压缩归档 `backups/backup-{timestamp}.tar.gz`：
   - **停止状态下备份 (Cold Backup)**：
     - 实例处于 `Stopped` 状态，直接将世界目录及关键配置打包；
   - **运行状态下备份 (Live Backup)**：
     - 实例处于 `Running` 状态时，通过 RCON / 标准控制台依序执行安全落盘协议：
       1. 发送 `save-off`（暂停自动异步写盘）；
       2. 发送 `save-all flush`（强制将内存中所有区块数据完全冲刷到磁盘）；
       3. 执行世界目录打包并写入 `backups/`；
       4. 发送 `save-on`（恢复正常自动存盘）；
   - **统一归档元数据 (`backup_meta.json`)**：
     - 记录备份时间戳、MC 版本、备份触发模式（冷备 / 热备）、世界种子、备份体积与自定义备注。

3. **安全回滚逻辑 (Restore Pipeline)**：
   - **严格状态限制**：**仅在实例处于 `Stopped` 状态下允许执行回滚**；
   - **回滚前自动安全防线**：在用备份包覆写世界前，自动对当前世界执行一次临终保底快照，防止误回滚导致数据永久丢失。

---

### 5.6 运行诊断与排错架构归属说明
运行期日志处理、崩溃报告捕获与智能特征诊断已全面内聚并升级归属于 [instance-runtime-and-monitoring-design.md](instance-runtime-and-monitoring-design.md) 第 7 节（涵盖 FML / Fabric / JVM OOM / 端口冲突知识库与一键自愈建议）。

---

## 6. RESTful 数据契约设计 (API Specification)

> 以下为历史完整功能设计草案，并非当前已注册路由清单。本轮真实路由、JSON 字段与错误语义见 [第一阶段 API](stage1-api.md)，未列入该契约的端点不因本节存在而视为已实现。

所有接口统一挂载在 `/api/instances/{instance_id}/` 前缀下：

### 6.1 概况、环境与启动参数
- **`GET /api/instances/{id}/overview`**：获取基本信息、当前 Java 绑定、启动命令预览、当前运行状态；
- **`GET /api/instances/{id}/preflight`**：执行端口、EULA、核心入口与内存巡检；
- **`POST /api/instances/{id}/jvm-options`**（**需 Stopped**）：
  - **请求体**：
    ```json
    {
      "java_path": "/data/runtimes/java/java-21-openjdk-amd64/bin/java",
      "xms": "2048M",
      "xmx": "6144M",
      "custom_flags": ["-XX:+UseG1GC"]
    }
    ```
- **`GET /api/instances/{id}/unix-args`**：查看 Loader 原始 `unix_args.txt` 内容（只读）。

### 6.2 虚拟文件系统 (VFS)
- **`GET /api/instances/{id}/files?path={relative_path}`**：浏览目录；
- **`GET /api/instances/{id}/files/content?path={relative_path}`**：读取文本文件；
- **`POST /api/instances/{id}/files/content`**（**需 Stopped**）：写入文件内容；
- **`POST /api/instances/{id}/files/rename`**（**需 Stopped**）：文件重命名；
- **`POST /api/instances/{id}/files/delete`**（**需 Stopped**）：删除文件/目录；
- **`POST /api/instances/{id}/files/upload`**（**需 Stopped**）：上传文件（流式）。

### 6.3 `server.properties` 可视化表单
- **`GET /api/instances/{id}/configs/server-properties`**：获取解析后的配置键值；
- **`POST /api/instances/{id}/configs/server-properties`**（**需 Stopped**）：保存配置并自动备份旧版本。

### 6.4 模组管理与兼容性检查
- **`GET /api/instances/{id}/mods`**：列出已安装模组及启用状态、元数据与依赖；
- **`POST /api/instances/{id}/mods/toggle`**（**需 Stopped**）：`{ "file_name": "create.jar", "enable": false }`；
- **`POST /api/instances/{id}/mods/delete`**（**需 Stopped**）：`{ "file_names": ["bad_mod.jar"] }`；
- **`POST /api/instances/{id}/mods/install-remote`**（**需 Stopped**）：
  - **请求体**：`{ "platform": "Modrinth", "project_id": "create", "version_id": "..." }`；
  - **行为**：下载前执行兼容性验证，合规后置入 `mods/`；
- **`POST /api/instances/{id}/mods/upload`**（**需 Stopped**）：上传本地模组 Jar 并执行兼容性校验。

### 6.5 存档、维度与统一备份
- **`GET /api/instances/{id}/worlds`**：获取主世界信息与模组自定义维度列表（包含子维度路径、区块文件数、占用大小）；
- **`POST /api/instances/{id}/worlds/reset-dimension`**（**需 Stopped**）：
  - **请求体**：`{ "dimension_path": "dimensions/twilightforest/twilight_forest" }`；
- **`GET /api/instances/{id}/backups`**：列出所有归档备份（时间、类型、大小、种子）；
- **`POST /api/instances/{id}/backups`**：创建备份（支持运行时热备与停服冷备）；
- **`POST /api/instances/{id}/backups/{backup_id}/restore`**（**需 Stopped**）：原子安全回滚。

### 6.6 诊断与排错
运行时日志与崩溃诊断端点已统一由运行监控网关承载，见 `GET /api/instances/{id}/runtime/diagnostics/latest-crash`。
