# 设计一：维护 Minecraft 服务端元数据

**状态：拟议设计。** 本模块只回答“上游发布者声明了什么”。例如：Forge 47.3.0 声明依赖哪个 Minecraft？安装器的官方路径和校验值是什么？Fabric Loader 0.16.10 是什么时候发布的？它不回答“安装页应该给用户看哪几项”或“这次应该用哪个安装器”。后两个问题由[应用层设计](server-metadata-application-design.md)回答。

## 一、职责边界与范围

判断一个字段该不该留在元数据模块，只看一个标准：**换一个消费页面，或者管理员明天调整展示/筛选规则，这个值会不会变？** Mojang 的版本类型、Forge 的精确依赖、Fabric 的 `stable` 标记属于上游事实，应该保存；MCS 对“是否非标”“是否默认列出”“首选哪一版 installer”的判断属于业务策略，不写回元数据库。

本期纳入维护的组件标识（Component UID）共 6 项：`net.minecraft`、`net.minecraftforge`、`net.neoforged`、`net.fabricmc.fabric-loader`、`net.fabricmc.intermediary` 与 `net.fabricmc.fabric-installer`。Paper、Quilt 与自带自定义服务端的整合包不在本期范围。

| 模块做 | 模块不做 |
|---|---|
| 同步发布者的版本、发布时间、原始类型、依赖与文件说明，并标注每条事实的来源 | 不丢弃快照、测试版、缺时间或不认识的版本号，不做“只看正式版”筛选 |
| 区分“发布者明确未提供”“尚未查询”“查询暂失败”“多源信息冲突” | 不因某条业务规则用不了就删除版本，不把业务结论写成官方兼容声明 |
| 持久化并按需单飞补查 Fabric 的 MC 候选列表与版本对服务端说明 | 不按 MC 发布时间加 120 小时过滤，不挑选最新 installer，不执行安装验证 |
| 提供同步触发、取消、进度回报与一致性快照查询 | 不创建用户任务、不管权限或任务抽屉，不直接暴露 HTTP 路由，不下载或执行游戏 JAR |

因此本模块应可独立测试：传入上游响应夹具与空 SQLite 路径，不启动 Web 路由、任务系统、基础缓存、JVM 或实例管理器，即可完成同步并读出全部版本事实。

## 二、四类上游资料怎么采、怎么存？

所有来源遵循同一原则：原始文档（按内容去重）与结构化提取结果共同保留，来源 URL、检查时间与校验值可追溯；某历史版本缺一项字段不妨碍其余字段被查询；不同上游记录冲突时并存差异，不静默覆盖。

### 1. Minecraft（Prism + Mojang）

- 读取 Prism `net.minecraft/index.json` 及版本详情，按**精确版本串**与 [Mojang 版本总清单](https://piston-meta.mojang.com/mc/game/version_manifest_v2.json)及其版本详情关联。分别记录来源；单侧独有条目照样保留并标明缺失侧，不用相近版本补配。
- 保存版本号、发布者原始 `type`、`releaseTime`（原文与归一化的 UTC 时间戳）。Mojang 清单中的 `time`（详情更新时间）和本地同步时间**绝不能**冒充 `releaseTime`。
- 校验 Mojang 清单给出的详情 `sha1` 后，再解析 `javaVersion.majorVersion` 与 `downloads.server.{url,sha1,size}`。Prism 的 `compatibleJavaMajors` 另存为辅助列表，不覆写 Mojang 字段；Prism 的 `mainJar` 指向客户端，绝不补入服务端字段。
- 明确区分“已验明完整详情、确认无 `downloads.server`”与“尚未成功读取详情”。旧版缺少 `javaVersion` 时留空，不在此层运行 `jvm/rule_engine.rs`。
- **首次全量与断点复用：** Mojang 清单包含上千条历史与快照版本；详情 JSON 按 `sha1` 增量落盘到 `raw_blob` 并在本轮内复用。若首次同步中途失败或取消，已校验的 Mojang 详情在下轮同步中直接命中复用，避免重复拉取。

### 2. Forge 与 NeoForge（Prism + 官方 Maven）

- 分别读取 Prism `net.minecraftforge` 与 `net.neoforged`。保存完整版本串、发布时间、原始类型及有序 `requires` 列表（`target_uid`、约束种类 `equals`/`suggests`/`present_only`、目标版本）。**只有明确声明 `equals net.minecraft` 的记录才形成“明确依赖 MC X”的精确关系**，`suggests` 或版本前缀相近都不算。
- 从 `mavenFiles` 提取用途为 `installer` 的构件，保存 `groupId`、`artifactId`、完整版本、分类器（如 `installer`）、官方仓库相对路径、下载地址、校验算法/值与大小。Prism 详情已给出完整路径与校验时直接采纳；仅给 Maven 坐标时按坐标从对应官方 Maven 补齐校验值；既无 `installer` 构件（如极早期 Forge）又无可靠坐标的条目保留缺项，不按短版本号拼接猜测。
- **客户端库边界：** Prism 面向客户端启动器，其版本详情中的 `libraries` 属于客户端运行依赖，**不能**当作服务端依赖清单；服务端实际库清单由应用层在安装阶段解析安装器内的 `install_profile.json` 获得。
- 以下三类真实路径差异必须完全由元数据驱动，调用方不得再硬编码拼接特例：

| 组件与展示版本 | 明确要求的 MC | 官方仓库内 installer 相对路径 |
|---|---|---|
| [Forge 47.3.0](https://meta.prismlauncher.org/v1/net.minecraftforge/47.3.0.json) | `1.20.1` | `net/minecraftforge/forge/1.20.1-47.3.0/forge-1.20.1-47.3.0-installer.jar` |
| [NeoForge 21.1.1](https://meta.prismlauncher.org/v1/net.neoforged/21.1.1.json) | `1.21.1` | `net/neoforged/neoforge/21.1.1/neoforge-21.1.1-installer.jar` |
| [NeoForge 47.1.106](https://meta.prismlauncher.org/v1/net.neoforged/47.1.106.json) | `1.20.1` | `net/neoforged/forge/1.20.1-47.1.106/forge-1.20.1-47.1.106-installer.jar` |

### 3. Fabric（三份独立资料，不做笛卡尔积）

1. **Loader 本体（`net.fabricmc.fabric-loader`）与 Intermediary（`net.fabricmc.intermediary`）：** 从 Prism 读取 Loader 版本、发布时间与依赖，按精确版本串关联 [Fabric 官方 Loader 列表](https://meta.fabricmc.net/v2/versions/loader)中的 `stable` 与 Maven 坐标。Loader 仅存一份，不设 MC 外键。需要明确：**Fabric Meta 的 `/v2/versions/loader` 不包含发布时间，`releaseTime` 来自 Prism 归档**；因此刚发布但尚未进入 Prism 的新 Loader 暂时缺时间属正常现象，原样记为空。`net.fabricmc.intermediary` 作为上游事实与诊断参考独立保存，不替代官方候选列表。
2. **Fabric 按 MC / 版本对的官方答复（`provider_answer`）：** `/v2/versions/loader/{mc}` 给出该 MC 的官方 Loader 候选列表；`/v2/versions/loader/{mc}/{loader}/server/json` 给出具体版本对的服务端说明。每条记录保存查询条件、答复正文、检查时间、有效期与最近错误，明确区分“官方已列出”“官方明确返回空/不支持”“尚未查询”“查询暂失败”。同一查询条件并发补查做 SingleFlight 去重。**严禁**用 MC 列表和 Loader 列表直接相乘伪造兼容关系。
3. **Installer 清单（`net.fabricmc.fabric-installer`）：** 完整维护 [Fabric installer 清单](https://meta.fabricmc.net/v2/versions/installer)的全部条目（版本号、`stable`、官方 JAR 地址、Maven 坐标），不局限于配置文件中的单个默认版本。由于 Fabric Meta 清单本身不含文件哈希，官方 SHA-256 需从 Fabric Maven 对应的 `<url>.sha256` 取得并持久化（可随清单增量补齐或按版本懒补齐并缓存）。服务端预打包 launcher 地址为 `/v2/versions/loader/{mc}/{loader}/{installer}/server/jar`，本模块只提供定位信息，不预先下载所有组合，也不背书可成功开服。

## 三、同步流水线与故障安全

1. **检查上游变更。** Prism 数据源使用成品仓库 [`PrismLauncher/meta-launcher@master`](https://github.com/PrismLauncher/meta-launcher/tree/master)（而非生成器源码 `PrismLauncher/meta`），上游地址支持通过 `ConfigStore` 覆盖。先请求 `https://api.github.com/repos/PrismLauncher/meta-launcher/commits/master` 获取提交 SHA，对相同 URL 与 `Accept` 头携带上次成功保存的 `If-None-Match`（GitHub 对 304 响应不计入未认证配额）。若返回 304 且本地当前代次完整，或 200 但 SHA 未变，均跳过归档下载；若本地尚无有效目录却收到 304，则去掉条件头重查一次。
2. **下载固定提交与凭据隔离。** 仅在 SHA 变化时下载 `https://codeload.github.com/PrismLauncher/meta-launcher/tar.gz/<sha>`，不使用浮动分支名，避免查到 A 却下成 B。若部署方通过 `SecretStore` 配置了可选 GitHub 访问凭据，仅发往 `api.github.com` 原始同源，**绝不**发给 `codeload.github.com` 或任何跨源重定向目标（沿用 `fetcher/sources.rs` 的安全跳转原则）。遇到 403/429 限流按 `Retry-After` / `X-RateLimit-Reset` 退避，失败时保持既有成功游标不变。
3. **流式边下边解与有界背压。** 不把整包 `.tar.gz` 落盘，也不展开成零散 JSON 目录。结合当前 `mcs-backend/Cargo.toml` 已内置 `flate2` 与 `tar`（且 `rusqlite` 为同步写库）的现实，推荐采用：**异步 `reqwest::bytes_stream` 经固定容量有界通道向 `spawn_blocking` 线程供流 → `flate2::read::GzDecoder` → `tar::Archive` → `rusqlite` 分批事务写入**（每约 250 条或 4 MiB 提交一次）；写库变慢时通道自然形成端到端背压，无需新增异步 tar 依赖（若后续统一引入 `async-compression` / `tokio-tar`，须维持同等背压与限额）。解压时只剥离一层顶层目录名（不硬编码仓库目录前缀），拒绝绝对路径、`..` 越界、符号链接/硬链接、重复路径、损坏或截断的压缩流。未选组件可跳过解析，但其解压字节仍计入预算。初始安全上限：压缩流 256 MiB、展开总量 2 GiB、单文件 16 MiB、20 万条目（按真实归档实测微调）。
4. **顺序无关的两段校验。** tar 条目顺序不可假定：流式阶段先将原文按内容 SHA-256 写入 `raw_blob` 并在新建的 `staging` 代次记下 `entry`；归档流完整结束后，再执行校验 pass——先查根 `index.json` 对各组件 `<uid>/index.json` 的 SHA-256，再按组件索引核对每份 `<uid>/<version>.json` 的原始字节 SHA-256，并确认路径与正文内的 `uid`/`version` 及格式版本一致。注意这里的 SHA-256 校验的是 **JSON 文档**而非游戏 JAR。任一核心索引缺失、条目批量蒸发或摘要不符，均中止发布，绝不当作上游正常下架。
5. **补齐其他全量源。** Prism 返回 304 不代表 Mojang 或 Fabric 未更新。每轮同步独立检查 Mojang 总清单（详情 `sha1` 未变直接复用）以及 Fabric 的全局 Loader、Installer 列表；单站点并发上限建议 4 个请求。若仅 Mojang 或 Fabric 全局列表变化而 Prism 未变，应基于上一代已核实的 Prism 结构化行发布新代次，**不重复下载 Prism tar**。单条非核心详情暂时失败时可按上次校验通过的同输入旧数据复用并保留其检查时间，或记明缺项原因后继续。
6. **原子切换代次与崩溃清理。** 假设第 12 代正在对外服务，本轮全量更新全部写入 `status='staging'` 的第 13 代。核对通过后，在单个 SQLite 事务内同时更新：当前活跃代次指向 13、第 13 代状态置为 `active`、各来源成功标记（SHA / ETag / 检查时间）与本次 `sync_run` 结果。任意时刻断电都不会出现“游标已前移但目录不完整”的半状态。同一来源同时仅允许运行一个同步任务；取消仅在最终切换事务之前生效，一旦提交成功必须返回已提交事实。**重启恢复：** 服务启动或下次同步前，若发现未提交的 `staging` 代次，标记为 `aborted` 并回收其未引用记录，绝不损坏既有 `active` 代次。

> **重要区分：** 全量源（Prism、Mojang 清单、Fabric 全局 Loader/Installer 列表）的更新通过发布新 `generation` 保证快照一致；而按具体 MC 或版本对发起的按需 Fabric 补查仅原子写入 `provider_answer` 表，**不触发整库复制或创建新 `generation`**，避免多用户浏览不同 MC 版本时造成代次抖动与游标失效。

## 四、存储设计（独立 SQLite）

使用独立的 `MCS_DATA_PATH/server-metadata/catalog.sqlite`（JAR 文件绝不入库）。目录与文件沿用 `foundation_cache/library_index.rs` 的安全规范：目录权限 `0o700`、打开时禁止跟随符号链接（`SQLITE_OPEN_NOFOLLOW`）、启动开启 `PRAGMA foreign_keys = ON`、`journal_mode = WAL`、`synchronous = NORMAL` 与合理的 `busy_timeout`。读查询在写入新代次期间继续读旧代次；**绝不在等待网络响应期间持有 SQLite 写事务**。

| 表 | 一条记录代表什么；关键设计约束 |
|---|---|
| `source_state` | 各全量来源（Prism、Mojang、Fabric Loader/Installer）的最近成功 SHA/ETag、检查时间与限流退避截止时间 |
| `generation` | 一份全量目录快照的自增编号（非 Prism SHA）、源提交/摘要指纹、解析器版本、状态（`staging` / `active` / `retired` / `aborted`）与发布时间 |
| `raw_blob`、`entry` | 原始 JSON 按内容 SHA-256 去重存放；`entry` 以 `(generation_id, entry_key)` 映射到对应 `raw_blob` |
| `release` | `(generation_id, component_uid, version)` 唯一。记录原始 `type`、官方 `stable`（若有）、`release_time_raw`、`release_time_utc` 与来源标记。**无 MCS 业务字段**（无 `nonstandard` / 推荐结论） |
| `requirement` | 某 `release` 的一条有序依赖，含 `target_uid`、约束种类、目标版本与原始证据；对 `(generation_id, target_uid, constraint_kind, target_version)` 建索引 |
| `mc_detail` | 某代次下 MC 版本对应的 Mojang 详情 URL/SHA-1、详情拉取状态（`ok` / `absent` / `fetch_failed`）、官方 `java_major`、`server_asset_id` 及缺失原因 |
| `asset`、`release_asset` | 发布者声明的文件标识、用途（如 `server_jar` / `installer`）、Maven 坐标与相对路径、官方 URL、校验算法/值与大小，以及关联的 `release`；记录“官方声明的文件”而非本机缓存文件 |
| `provider_answer` | 独立于全量 `generation` 的按需补查表。以 `(provider, query_kind, query_key)` 为主键（如 `fabric / mc_loaders / 1.20.1` 或 `fabric / server_json / 1.20.1+0.16.10`），保存单调递增 `answer_rev`、状态（`listed` / `empty_or_unsupported` / `fetch_failed`）、载荷、输入指纹、`checked_at`、`expires_at` 与退避时间 |
| `sync_run` | 本模块一次全量同步的 `run_id`、阶段、已读字节/条目、补查统计、错误摘要与最终发布的 `generation_id`；不存用户、权限、任务抽屉状态或实例 ID |

**代次保留与回收：** 至少保留当前 `active` 代次与上一代 `retired` 代次，并对近期（如 15 分钟内）曾被活跃查询/分页游标引用的旧代次延迟回收，避免滚动翻页中途失效。上游撤回某版本后，新代次不再包含该条目，已发布代次只读不改。`raw_blob` 与 `asset` 仅在无任何保留代次或 `provider_answer` 引用后由后台清理。修改应用层筛选规则不触发数据库迁移，也不重下上游归档。应用层积累的安装成败经验数据存放在应用侧数据库，不写入本库。

## 五、对外内部接口与独立验收

本模块位于 `mcs-backend/src/server_metadata/`，仅提供 Rust 内部接口（非 HTTP 路由），由上层注入数据目录、HTTP 客户端（或 `ConfigStore`/`SecretStore` 读取器）。

| 内部能力 | 语义与返回 |
|---|---|
| 同步控制与观测 | 启动同步（同源单飞，返回新建或复用中的 `run_id`）、查询 `run_id` 状态与最近同步摘要、取消未提交的同步、订阅结构化进度事件（不依赖前端连接） |
| 快照打开与目录遍历 | 打开当前或指定 `generation`（过期返回明确错误）；按 `component_uid` 分页遍历版本或查精确版本。**允许不指定 MC 读取全部 Loader**，且不夹带任何正式版/五天过滤，供应用层、Bridge 验证与审计直接复用 |
| 依赖与构件查询 | 按 `(generation, target_uid, equals_version)` 查声明依赖某 MC 的版本列表；读取单个版本的完整 `requires`、`mc_detail` 与 `asset` 列表 |
| 按需答复读写与补查 | 读取本地 `provider_answer` 及新鲜度；显式触发单条 Fabric 补查（带 SingleFlight 去重与退避），绝不在普通列表遍历中隐式触发海量外网请求 |

**独立验收用例（无需启动安装或 Web 业务）：**
- 固定归档夹具首次全量同步 → 二次 304 跳过下载 → 同 Prism SHA 但 Fabric installer 清单更新时仅发新代次不重下 tar；
- tar 条目乱序、JSON 摘要不符、路径穿越/符号链接、流截断、超限归档均能安全拒绝且不污染当前 `active` 代次；
- 同步途中取消与模拟断电重启后，残留 `staging` 代次被清理，旧 `active` 代次完整可读；
- Mojang 详情中途中断后重跑可按 `sha1` 复用已落盘详情；GitHub Token 不会在重定向或下载 `codeload` 时泄漏；
- 核对上表 Forge 47.3.0、NeoForge 21.1.1、NeoForge 47.1.106 三个精确 installer 路径；
- 验证快照、非标、缺时间版本均可原样查询；验证单个 Fabric Loader 不会因被多个 MC 候选列表引用而被重复存储；验证并发按需补查同一 MC 的 Fabric 列表只发一次请求且不产生新 `generation`。

任务中心集成、正式版过滤、Fabric 120 小时列表规则与实例安装验收见[应用层设计](server-metadata-application-design.md)。
