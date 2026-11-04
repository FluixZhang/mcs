# MCS 实例管理组件架构与功能设计规范 (Instance Management Component)

## 1. 概述与定位

实例管理组件（`Instance Management Component`）是 MCS (Minecraft Server Manager) 系统的核心业务中枢。它承上对接由安装流水线（`Installer Pipeline`）构建并原子交付的服务端文件集合，向下负责实例运行前的静态巡检、运行时的文件/配置/模组/存档受控管理，以及异常崩溃后的溯源诊断。

本设计紧密围绕**个人与小团队联机开服场景**，优先强化 **NeoForge / Forge / Fabric / Paper** 的实战运维体验，兼顾安全性（目录沙箱隔离、路径防逃逸）、可靠性（非侵入式启用/禁用、快照秒级回滚）与交互友好度（Minecraft 像素风可视化表单、智能排错提示）。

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
               ┌───────────────────────────────┼───────────────────────────────┐
               ▼                               ▼                               ▼
      ┌──────────────────┐            ┌──────────────────┐            ┌──────────────────┐
      │  概览与预飞巡检  │            │  配置可视化引擎  │            │  虚拟文件系统    │
      │  (Pre-flight)    │            │  (Config Engine) │            │  (Scoped VFS)    │
      └────────┬─────────┘            └────────┬─────────┘            └────────┬─────────┘
               │                               │                               │
               ├───────────────────────────────┼───────────────────────────────┤
               ▼                               ▼                               ▼
      ┌──────────────────┐            ┌──────────────────┐            ┌──────────────────┐
      │   模组/插件管理  │            │  存档与快照系统  │            │ 崩溃与日志诊断   │
      │  (Mod Lifecycle) │            │ (World/Snapshot) │            │ (Crash Analyzer) │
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

## 3. 功能模块详细设计

### 3.1 启动前实例概况与预飞巡检 (Pre-flight Inspection)
在启动实例之前，提供全局运行态指标与健康检查，拦截可能导致启动失败的配置冲突。

1. **核心元数据展示**：
   - 实例名称、版本编号、MC 核心版本与 Loader 标识（如 `Minecraft 1.20.1 (NeoForge 20.4.80-beta)`）。
   - 图标识别：展示 Modpack 来源（Modrinth / CurseForge / 自建）与对应 Logo。
   - 运行环境绑定：当前生效的 Java 路径、发行版版本（如 `Adoptium Temurin 21.0.2`）以及架构信息（`x86_64` / `aarch64`）。
   - 启动命令合成预览：根据内存分配（`-Xms`, `-Xmx`）、GC 调优参数（如 `G1GC`, `ZGC`, `Aikar's Flags`）、Loader 参数（`@libraries/.../unix_args.txt` 或 `fabric-server-launch.jar`）实时生成完整的可执行命令供调试核验。

2. **预飞自检清单 (Pre-flight Health Checks)**：
   - **端口冲突检测**：读取 `server.properties` 中的 `server-port` 与 `rcon.port`，扫描系统当前所有正在监听的 TCP 端口以及其他正在运行的 MCS 实例，若冲突立即标红并预警。
   - **EULA 同意确认**：扫描 `eula.txt` 中是否声明 `eula=true`。未同意时提供一键“同意并保存”快捷操作。
   - **核心入口可达性校验**：确认 `server.jar`、`unix_args.txt` 或 `run.sh` 确实存在且非空，规避安装不完整导致的挂死。
   - **宿主机内存余量检查**：比对当前设定的 `-Xmx` 与宿主机实际可用物理内存，当可用内存低于设定值 80% 时给出超配预警。

---

### 3.2 虚拟文件系统与安全沙箱 (Scoped VFS)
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
   - **新建 / 重命名 / 移动 / 批量删除**。
   - **文本预览与编辑**：单次限制加载不超过 5MB 文本；日志类大文件仅逆向读取最新尾部 1,000 行。
   - **流式上传与下载**：
     - 支持大文件断点续传与拖拽上传（单个模组、整合包文件）；
     - 支持指定子目录（如 `world/` 或 `config/`）实时打包为 `.zip` 流式下载。

---

### 3.3 配置文件可视化与智能表单 (Config Engine)
将枯燥、冗长且易错的配置文件转化为 Minecraft 风格的可视化表单与高保真代码编辑器。

1. **`server.properties` 可视化表单**：
   - **网络与连接**：`server-port`（端口）、`online-mode`（正版验证开关）、`max-players`（最大玩家数）、`prevent-proxy-connections`。
   - **游戏机制**：`difficulty`（和平/简单/普通/困难）、`gamemode`（生存/创造/冒险/旁观）、`hardcore`（极限模式）、`pvp`（玩家对战）、`spawn-monsters`（生成怪物）、`enable-command-block`（启用命令方块）。
   - **世界与视距**：`level-name`（主存档名）、`level-seed`（世界种子）、`view-distance`（视距半径，带小团队防卡推荐标尺）、`simulation-distance`（模拟距离）。
   - **MOTD 标语实时渲染**：支持 Minecraft 原生样式代码（如 `§a`, `§l`, `§e`）实时像素预览与双行样式排版。

2. **高级代码编辑器 (Advanced Code Editor)**：
   - 支持主流配置文件语法高亮（JSON, TOML, YAML, INI, Properties, CFG）。
   - **保存前备份与一键版本回滚 (Config Revisions)**：
     - 每次在前端点击保存修改时，服务端在 `.mcs/backups/configs/{filename}.bak.{timestamp}` 自动存档最近 5 个版本；
     - 提供 Diff 差异对比，若因手滑修改导致服务无法开机，支持一键还原。

---

### 3.4 模组与插件生命周期管理 (Mod & Plugin Manager)

针对带有 Loader 的服务端（NeoForge / Forge / Fabric / Paper），提供无损管理与依赖分析。

1. **非侵入式快速“启用 / 禁用”**：
   - 传统删除文件不可逆，MCS 采用标准重命名策略：
     - **禁用**：`mods/create-1.20.1.jar` → `mods/create-1.20.1.jar.disabled`；
     - **启用**：`mods/create-1.20.1.jar.disabled` → `mods/create-1.20.1.jar`；
   - 彻底解决开服调试冲突时需要反复上传/删除模组的痛点，支持全选/反选批量开关。

2. **模组 Jar 元数据解析**：
   - 后端读取 Jar 包内部的元信息清单：
     - **NeoForge / Forge**：读取 `META-INF/neoforge.mods.toml` 或 `META-INF/mods.toml`；
     - **Fabric**：读取 `fabric.mod.json`；
     - **Paper / Bukkit**：读取 `plugin.yml`；
   - 提取并展示：Mod 标题、ID、版本号、作者、简短描述、环境适用性（Server / Client / Both）。

3. **依赖分析与冲突预警**：
   - 根据解析的 `dependencies` 进行拓扑比对：
     - **缺失依赖**：标记黄警提示“缺失前置模组: cloth-config >= 11.0”；
     - **错装客户端模组**：当检测到仅包含客户端渲染类的模组（如 `sodium`, `oculus`, `rubidium`）进入纯服务端目录时，弹出提示“建议禁用（纯客户端模组，可能导致服务端崩溃）”。

4. **在线更新与一键加装**：
   - 针对从 Modrinth / CurseForge 导入的模组，联动 `ArtifactFetcher` 查询远程是否有兼容当前 MC 版本的更新，支持一键升级并留存旧版本备份。

---

### 3.5 存档管理与轻量快照系统 (World & Snapshot Manager)

保护小团队联机时的建筑与劳动成果，提供高频、安全的数据备份手段。

1. **存档元数据解析**：
   - 读取当前生效存档下的 `level.dat`（NBT 格式解析）：
     - 提取地图种子（Seed）；
     - 读取当前游戏内天数（Game Time / Days）；
     - 提取生成器类型（Normal / Flat / LargeBiomes）与默认出生点坐标（X, Y, Z）。

2. **多世界管理与主世界快速切换**：
   - 扫描当前实例目录下所有符合世界特征的目录；
   - 支持一键切换主世界（自动修改 `server.properties` 中的 `level-name`）。

3. **轻量快照与秒级回滚 (Snapshot & Rollback)**：
   - **手动快照**：开服前或尝试高危红石/模组实验前，支持一键生成快照，允许输入快照备注（如“下界要塞探索前”）。
   - **底层优化**：服务停止状态下采用物理硬链接或流式 TarGz 压缩归档至 `.mcs/snapshots/{snapshot_id}/`，兼顾速度与磁盘空间。
   - **一键回滚**：随时可指定快照一键覆盖回滚世界数据，自动保留当前状态作为安全垫（Safety Net）。

4. **子维度独立重置 (Dimension Reset)**：
   - 支持单独重置末地（`world/DIM1`）或地狱（`world/DIM-1`），在不损伤主世界建筑的前提下刷新资源与龙蛋。

---

### 3.6 运行前诊断与崩溃智能分析 (Crash & Log Diagnostic)

开服失败时，免去腐竹在终端漫天翻找堆栈的困扰。

1. **错误定位采集器**：
   - 自动检测并优先读取 `crash-reports/` 目录下最新的崩溃文件；
   - 若未生成 crash report，则逆向扫描 `logs/latest.log` 提取包含 `FATAL`、`ERROR` 及 Java 异常堆栈的错误块。

2. **智能规则知识库匹配**：
   - **Java 版本错配**：匹配 `UnsupportedClassVersionError`，提示“模组编译于高版本 Java，当前 Java 运行时不匹配，请前往概览页面升级 Java”。
   - **内存溢出**：匹配 `OutOfMemoryError: Java heap space`，提示“堆内存耗尽，请增大最大内存参数（-Xmx）”。
   - **端口被占**：匹配 `BindException: Address already in use`，提示具体端口已被占用。
   - **Mixin 注入失败 / 前置缺失**：精准提取导致注入崩溃的目标 Mod ID，提示“模组 A 与模组 B 发生版本不兼容，建议禁用其中之一”。

---

### 3.7 客户端协同分发 (Client Companion Pack Export)

1. **客户端模组列表清单导出**：
   - 一键生成包含当前服务端所有模组（排除服务端专有模组，如 Dynmap、Spark、ChunkPregenerator）的 `modlist.html` 或 `.txt`。
2. **直连配置提示**：
   - 提供一键复制卡片，包含外部连接域名/端口、所需 Loader 版本及推荐 Java 环境，便于分发给开黑队友。

---

## 4. RESTful 数据契约设计 (API Specification)

所有接口统一挂载在 `/api/instances/{instance_id}/` 前缀下：

### 4.1 概况与预飞巡检
- **`GET /api/instances/{id}/overview`**
  - **响应**：
    ```json
    {
      "id": "neoforge_s1",
      "name": "Create+ NeoForge Exploration",
      "state": "stopped",
      "mc_version": "1.20.1",
      "loader": { "kind": "NeoForge", "version": "20.4.80-beta" },
      "java_runtime": {
        "path": "/usr/lib/jvm/java-21-openjdk-amd64/bin/java",
        "version": "21.0.2",
        "vendor": "OpenJDK"
      },
      "jvm_options": {
        "xms": "2048M",
        "xmx": "6144M",
        "custom_flags": ["-XX:+UseZGC"]
      },
      "synthesized_command": "/usr/lib/jvm/java-21-openjdk-amd64/bin/java -Xms2048M -Xmx6144M -XX:+UseZGC @libraries/.../unix_args.txt nogui",
      "origin": { "platform": "Modrinth", "project_name": "Create+", "icon_url": "https://..." }
    }
    ```
- **`GET /api/instances/{id}/preflight`**
  - **响应**：
    ```json
    {
      "passed": true,
      "checks": [
        { "name": "port_available", "status": "pass", "message": "Port 25565 is available" },
        { "name": "eula_agreed", "status": "pass", "message": "EULA is accepted" },
        { "name": "entrypoint_exists", "status": "pass", "message": "unix_args.txt present" },
        { "name": "memory_headroom", "status": "warning", "message": "Host free memory (7.2 GB) is near -Xmx (6.0 GB)" }
      ]
    }
    ```

### 4.2 虚拟文件系统 (VFS)
- **`GET /api/instances/{id}/files?path={relative_path}`**
  - **响应**：文件列表 `[{ "name": "mods", "is_dir": true, "size": 0, "modified_at": 1716000000 }]`
- **`GET /api/instances/{id}/files/content?path={relative_path}`**
  - **响应**：返回文本内容（超限则返回截断说明与只读标记）
- **`POST /api/instances/{id}/files/content`**
  - **请求体**：`{ "path": "server.properties", "content": "..." }`
- **`POST /api/instances/{id}/files/rename`**
  - **请求体**：`{ "from": "mods/a.jar", "to": "mods/a.jar.disabled" }`
- **`POST /api/instances/{id}/files/delete`**
  - **请求体**：`{ "paths": ["logs/old.log"] }`

### 4.3 `server.properties` 可视化表单
- **`GET /api/instances/{id}/configs/server-properties`**
  - **响应**：解析后的强类型键值结构（含注解、取值类型与范围校验）
- **`POST /api/instances/{id}/configs/server-properties`**
  - **请求体**：修改后的属性字典，后端自动归一化写回 `server.properties` 并备份历史版本

### 4.4 模组与插件管理
- **`GET /api/instances/{id}/mods`**
  - **响应**：
    ```json
    {
      "mods": [
        {
          "file_name": "create-1.20.1-0.5.1.f.jar",
          "enabled": true,
          "mod_id": "create",
          "name": "Create",
          "version": "0.5.1.f",
          "loaders": ["NeoForge", "Forge"],
          "dependencies": [{ "mod_id": "flywheel", "required": true, "satisfied": true }],
          "is_client_only": false
        }
      ]
    }
    ```
- **`POST /api/instances/{id}/mods/toggle`**
  - **请求体**：`{ "file_name": "create-1.20.1-0.5.1.f.jar", "enable": false }`

### 4.5 存档与快照系统
- **`GET /api/instances/{id}/worlds`**
  - **响应**：世界存档列表、当前主世界名称、种子、游戏时间与大小
- **`POST /api/instances/{id}/snapshots`**
  - **请求体**：`{ "title": "Before Ender Dragon", "description": "Manual backup" }`
- **`POST /api/instances/{id}/snapshots/{snapshot_id}/restore`**
  - **说明**：原子恢复该快照（仅在服务停止时允许触发）

### 4.6 诊断与排错
- **`GET /api/instances/{id}/diagnostics/latest-crash`**
  - **响应**：分析报告（含归因模块、建议操作、精炼错误摘要与原始日志路径）

---

## 5. 安全准则与边界

1. **沙箱强制校验**：
   任何文件操作必须经过 `validate_subpath(instance_root, requested_path)` 校验，杜绝任何未经授权的越权读写。
2. **实例状态机互斥保护**：
   - 处于 `Running` 或 `Starting` 状态的实例：禁止还原快照、禁止修改主核心文件、禁止直接重命名主世界目录；
   - 处于 `Stopped` 状态的实例：全面开放配置与模组变更。
3. **敏感凭据脱敏**：
   在任何日志或配置导出中，若包含远程 RCON 密码、数据库连接串或外发 Token，自动执行 `[REDACTED]` 掩码替换。
