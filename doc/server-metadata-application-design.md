# 设计二：安装页、全局任务和实例安装怎样使用元数据

**状态：拟议设计。** 本文依赖[元数据维护模块](server-metadata-sync-design.md)。元数据模块只记录“上游发布了哪些版本、依赖和文件”；应用层负责回答“针对用户这次选择，列什么、怎么解释、用什么安装、怎样向全局任务汇报”。例如元数据库存有 100 条 Fabric Loader，用户选了某个 Minecraft 后安装页只看到其中 8 条，这是正常的视图过滤结果，那 92 条不会被修改或删除。

本期适用范围为普通基础服与整合包中的 `vanilla`、`forge`、`neoforge`、`fabric`。Paper、Quilt 与自带自定义服务端可执行文件的整合包不强制纳入本套目录安装流程。

## 一、安装页交互与版本分类规则

1. **先选 Minecraft，再选 Loader。** 打开安装页时，“只显示正式版”默认开启，前端带该参数请求 MC 列表；**筛选必须在后端执行**，不是把全表发给浏览器再隐藏。关闭开关后后端返回全部版本，界面可展示“快照”“测试版”“非标编号”“类型未知”等标记。
2. **未选 MC 不查 Loader。** 未选中 Minecraft 时前端不发 Loader 请求；安装页后端接口同样不允许省略 `mc` 来拉取不分游戏版本的 Loader 清单。切换 MC 时清空原 Loader 选择并丢弃上一 MC 的迟到响应。Loader 的“只显示正式版”同样由后端执行。
3. **移除前端直连兜底。** 改造 `mcs-web/src/data/remote-versions.ts` 及 `BaseLoaderPicker.tsx`，移除后端失败时浏览器直连 Mojang / Fabric / NeoForge 的降级路径，也不得将网络/服务错误吞成空数组 `[]`。后端是版本列表与规则的唯一口径，避免绕过正式版过滤与 Fabric 日期规则，确保页面清晰区分“真无可用版本”与“拉取失败可重试”。
4. **用户不手选 Fabric installer。** 用户只需选 Loader 类型和版本。Forge / NeoForge 的安装器由元数据中的构件记录唯一确定；Fabric installer 由后台自动选择，不增加第三个下拉框，在任务详情与安装日志中透明展示实际使用的 installer 版本与方式。

### 应用层如何判定“正式”与“非标”？

读取目录快照后，应用层按组件为当次响应计算 `channel`（`release` / `preview` / `unknown`）、`nonstandard`（布尔）与简短 `reason`。这些字段仅属于**本次查询结果**，不写回 `catalog.sqlite`。判定逻辑集中在后端单一模块中，避免创建页、整合包选择器与旧接口各自猜测；后续若放宽某特殊版本号判定，只需调整应用规则，无需重同步。

> **常规数字编号定义：** 2 至 4 段纯非负整数、以 `.` 分隔且不含预发布/构建后缀（如 `26.1`、`1.20.1`、`47.3.0`、`14.23.5.2860`）。包含 `-alpha`、`-beta`、`-rc`、`-pre`、`snapshot`、`+snapshot` 或 `24w14a` 这类周快照的编号均视为非正式或非标。

| 组件 | 判定顺序与规则 |
|---|---|
| Minecraft | 以 Mojang 原始 `type` 为准：`release` 为正式候选；`snapshot`、`old_alpha`、`old_beta` 归为 `preview`；缺失或不认识归为 `unknown`。独立检查版本串是否为常规数字编号，不符则 `nonstandard=true`。两者分别解释，不能只因长得像数字就冒充官方 `release`。 |
| Fabric Loader | 注意 Fabric Meta 的 `stable` 布尔值仅标注**当前唯一推荐最新版**（历史正式版均为 `false`），因此不能把 `stable=false` 当作预览版。含预发布后缀（`-alpha`/`-beta`/`-rc`/`-pre`/`snapshot`）归为 `preview`；常规 2–4 段纯数字版本号归为 `release`（其中 `stable=true` 标注为当前推荐最新）；早期 `+build.N` 等非标准编号标为 `nonstandard=true`（开启“只显示正式版”时不列出）。 |
| Forge / NeoForge | 优先看发布者明确类型，再看**组件自己的展示版本**（而非带 MC 前缀的 Maven 坐标）。含 `-beta`、`-alpha`、`-rc`、`-pre`、`snapshot` 等明确归为 `preview`。官方未提供类型时，若为常规纯数字分段编号可归为 `release` 并注明“按编号判断”；不认识的后缀记 `nonstandard=true`、`channel=unknown`，不默认放行。是否官方推荐（recommended）与是否正式是两件事。 |

“只显示正式版”的准入条件为 `channel == release && !nonstandard`。关闭开关只放开该条件，**绝不**放开 MC 精确依赖约束或 Fabric 的 120 小时日期限制。

## 二、给定 MC，后端如何计算候选 Loader 与接口契约？

### 1. 候选计算规则

- **Forge / NeoForge：** 从当前 `generation` 查询明确声明 `equals net.minecraft == 所选版本` 的条目，按请求的 Loader 类型过滤，再套用正式版开关。例如选 `1.20.1` 可列出 Forge `47.3.0`、NeoForge `47.1.106`，绝不列出要求 `1.21.1` 的 NeoForge `21.1.1`；由此彻底取代现存 `neoforge_release_prefix` 前缀推断与 Maven XML 字符串拼接。若依赖关系明确但缺少受支持的 installer（如极早期版本），新接口带 `installable=false` 及原因返回（前端禁点安装）；旧字符串数组接口无法表达原因，仅返回 `installable=true` 的项。
- **Fabric：** Loader 不专属于单个 MC，按以下固定顺序计算：
  1. 读取 `provider_answer` 中该 MC 对应的 Fabric 官方候选列表（`/v2/versions/loader/{mc}`），与当前 `generation` 中具有完整身份的 Loader 关联。若本地未查过或已过新鲜期，触发元数据模块按需单飞补查（**不创建新全量 `generation`**）；上游暂不可达且无有效缓存答复时返回 `503` 可重试错误，绝不伪装成空列表。Prism `net.fabricmc.intermediary` 仅作辅助诊断参考，不替代官方列表。
  2. 将所选 MC 与各候选 Loader 的 `release_time_utc` 统一到 UTC 比较，计算 `cutoff = mc_release_time_utc + 120h`，**严格只保留 `loader_release_time_utc > cutoff` 的项**（既非“最近 5 天”，亦非“相差 5 天以内”，也不与当前时间比较）。例如 MC 于 6 月 1 日 12:00:00 UTC 发布，6 月 6 日 11:59:59 与 **12:00:00** 发布的 Loader 均不列出，12:00:01 发布的才符合条件。
  3. 缺失时间处理：MC 缺 `release_time_utc` 时无法计算截止线，返回 **`422 Unprocessable Entity`**（错误码 `mc_release_time_unknown`）；单个 Loader 缺时间（例如刚发布尚未进入 Prism 归档，因 Fabric Meta 不提供发布时间）则排除该项并在响应汇总中说明被排除数量，**绝不**拿同步时间或 installer 发布时间补算。
  4. 最后应用正式版筛选、排序与分页。新 MC 发布后前 5 天内列表为空属预期结果，页面应明确提示“需等待该版本发布 5 天后发布的 Fabric Loader”，不误写成官方不兼容。

**交互式提交复核与整合包例外：**
- 通过 `POST /api/installations/base` 提交创建时，后端须基于当前目录重查所选 `(mc, loader, loader_version)` 是否仍符合上述规则；若目录更新导致不再可选，返回 **`409 Conflict`**（如 `selection_stale`）要求前端刷新，绝不暗中替用户换版。
- 整合包（CurseForge / Modrinth）明确指定的历史 Loader 属于既定依赖而非安装页推荐列表，不因 120 小时规则或正式版开关改写作者版本；安装前仍须校验实际服务端元数据与文件。

### 2. 新 HTTP 接口与分页契约

| 接口 | 参数与返回 |
|---|---|
| `GET /api/server-versions/minecraft` | 查询参数：`release_only`（默认 `true`）、`limit`（默认 50，范围 1–200）、`cursor`（可选不透明游标）。返回 `{generation, items, next_cursor}`；每项含版本号、发布时间、`raw_type`、`channel`/`nonstandard`/`reason`、Java 信息（含依据 `mojang`/`rule_fallback`/`unknown`）及是否有官方服务端文件。 |
| `GET /api/server-versions/loaders` | 查询参数：`mc`（必填）、`loader`（可选：`forge`/`neoforge`/`fabric`；省略时按该 MC 返回各类型条目并标明类型）、`release_only`（默认 `true`）、`limit`（默认 50，范围 1–200）、`cursor`。返回 `{generation, answer_rev, items, next_cursor, meta}`；每项含 `loader`、`version`、`release_time`、分类结果、`installable` 及原因；Fabric 在 `meta` 中附 `cutoff_utc` 与 `excluded_missing_time_count` 等说明。不返回 installer 下拉选项。 |

- **过滤、排序与游标：** 先过滤再排序和分页。排序为 `release_time_utc DESC NULLS LAST`，同时间按组件名、常规数字分段版本降序及原始版本串打破平局，保证确定性。`cursor` 编码绑定 `(generation, answer_rev, 查询条件指纹, 末项键)`；若跨页时对应 `generation` 已被回收，返回 `409 Conflict`（`catalog_generation_expired`）提示前端从第一页刷新。
- **状态码约定：** 缺 `mc`/空 `mc`/未知 `loader`/非法布尔或 `limit`/非法游标 → `400`；指定 `mc` 不在当前目录中 → `404`；MC 缺少 `release_time_utc` 导致 Fabric 截止时间无法计算 → `422`（`mc_release_time_unknown`）；首次同步未完成或上游按需补查暂不可达 → `503` 并附原因。只有在资料充分且筛选结果确实为零时才返回 `200` 空列表。

### 3. 兼容旧接口与隔离 Bridge 验证

- **保留旧接口返回形状：** `api_modpack.rs` 的 `/api/mc/versions`（同时被 `ModpackPicker.tsx` 使用）、`/api/mc/versions/:id/java`、`/api/loaders/:loader/:mc_version` 维持原 JSON 形状。旧 MC 接口保持默认正式版及 Mojang URL；旧 Loader 接口继续返回字符串数组，底层复用同一份 MC 精确依赖与 Fabric 120 小时应用代码（未传正式版开关时维持原先包含预览版的行为；安装页要“只显示正式版”须显式传参或迁至新接口）。
- **统一 Java 判定收口：** 将目前分散在 `api_modpack.rs` 与 `api_imports/worker.rs::resolve_java_major` 的两套在线拉取逻辑收口到同一应用服务：优先读取本地目录中的 Mojang 官方 `javaVersion.majorVersion`；**仅在已核实 Mojang 详情且确认不含该字段时**才调用 `jvm/rule_engine.rs` 并标注 `rule_fallback`，绝不在上游不可达或目录未就绪时静默回退（修复当前 `worker.rs` 网络失败静默回退的问题）。
- **Bridge 兼容验证树形目录对齐：** `api_bridge_validation/sync_jobs.rs`、目录展示接口与管理端 `BridgeValidationTree.tsx` 与应用层目录规则保持一致（仅包含标准正式版、MC 精确依赖与 Fabric 120 小时截止约束，不展示非标构建及超约束旧版 Fabric Loader）；如管理员需验证未列出的特定版本，仍可通过页面中的“手动验证未列出的加载器版本”表单显式提交。

## 三、Fabric Installer 自动选择与有限降版

默认由应用层自动挑选稳定版 Fabric installer，不再将 `sources::FABRIC_INSTALLER`（当前默认 `"1.0.1"`）当作所有安装永久锁死的唯一版本。

- **配置迁移与排障固定：** 当前 `config/validator.rs` 要求 `fabric_installer_version` 非空。迁移时扩展为支持 `"auto"`（或拆出独立可选固定项并更新校验器），并将历史未改动的内置默认值 `"1.0.1"` 迁移为自动模式，仅在确认由管理员显式改写为非默认值时保留为固定覆盖，避免升级后无意冻结自动选新。显式固定版本时跳过自动换版。
- **候选排序：** 从当前 `generation` 读取 `net.fabricmc.fabric-installer` 全部记录，剔除预发布/非标准版本号、缺少可信官方地址或已知不支持当前组合的版本（注：Fabric Meta 仅对最新一版标 `stable=true`，历史正式 installer 均为 `stable=false`），再按 `stable=true` 优先、语义/数字分段版本号降序排列（`1.10` 优先于 `1.9`，不按字典序，也不套用 Loader 的 120 小时规则），保证默认选最新且有限降版时有历史正式 installer 可用。

以 MC `1.20.1` + Fabric Loader `0.16.10` 为例，安装尝试步骤如下：

1. **首选官方预打包 launcher：** 核对该版本对的服务端说明，选出最新符合条件的稳定 installer，将 `(mc, loader, installer)` 三元组记入本次尝试。优先请求 `/v2/versions/loader/1.20.1/0.16.10/<installer>/server/jar`。官方提供校验值则严格比对；生成的 launcher 无发布者校验值时，仅限认可的官方 HTTPS 地址、限制大小、验证为有效 JAR 并记录本机实测 SHA-256（不冒充官方签名），无可靠新鲜来源标记时不按 URL 永久复用，也不转发镜像。
2. **明确能力拒绝时换同版完整 installer：** 仅当上游返回与现有 `installer/fabric.rs::requires_full_installer` 一致的明确能力拒绝（HTTP 400 说明该 Loader 不支持 unattended launcher）时，改用**同一版本**完整 Fabric installer：优先使用目录已存的官方 SHA-256 直查基础缓存（缺失时再从官方 Fabric Maven 取 `.sha256` 并校验），在私有工作目录执行 `java -jar <installer> server -dir . -mcversion 1.20.1 -loader 0.16.10`，核对生成了非空的 `fabric-server-launch.jar`。该 400 表示安装方式不适用，**不是**降版 installer 的理由。
3. **极严格条件下的有限降版：** 仅当权威说明或可识别、可重复的错误**明确指向 installer 版本与该组合不兼容**时，才允许考察下一个稳定 installer；单次任务最多尝试 2 个 installer 版本，每次使用全新私有工作目录并记明降版原因。若应用侧历史记录中存在该组合曾验证成功且文件未变的较旧稳定版，优先作为第二次尝试。网络超时、限流、普通 404、校验不符、磁盘满、Java 版本错误或含糊的非零退出**均不得**触发降版，应直接报错或按原版本重试并保留诊断。
4. **记录与重试不变版：** 成功后将 MC、Loader、installer、Java、安装方式与实际文件摘要记入安装记录；对同一已确定清单的重试沿用记录版本，仅新建实例重新挑最新。应用层积累的成功/不兼容经验存放在应用数据库，**绝不**写回 `catalog.sqlite`，也不冒充 Fabric 官方声明。无可用候选或尝试耗尽时明确失败，绝不偷偷修改用户的 MC 或 Loader。

“尽量保证成功”指严密检查输入、校验构件与产物，不代表承诺未经测试的组合能正常开服。安装阶段**不替用户擅自接受 EULA**（仅在请求显式勾选 `agree_eula=true` 时写入 `eula.txt`，与既有接口一致），不自动启动游戏，也不替代 Bridge 兼容验证。

## 四、确定版本后的实例准备流程

普通基础服与整合包共用以下五步；元数据模块至此只提供只读资料，不触碰实例或缓存文件系统。

1. **生成文件清单。** 基于同一 `generation` 锁定 MC、Loader、Java 与安装方式，为原版 `server.jar`、installer/launcher 及可预知的服务端库列出官方来源、预期大小、校验值与目标相对路径。Forge / NeoForge 的服务端依赖隐藏在安装器内的 `install_profile.json`（及内置 version JSON）中：先下载并校验安装器，只读解包说明、不执行 Java，补全适用于服务端与当前平台的库项；客户端图形库不拉取，安装器运行期生成的补丁产物不列为下载项。
2. **先入基础缓存，再私密复制。** 复用[服务端基础缓存](server-foundation-cache.md)（`server-foundation/library-cache`），不另建游戏 JAR 仓库，也不占用模组 `cache/cas/`。按摘要与大小寻址，不按 `server.jar` 文件名查缓存；未命中时只下载一次，校验完整写入缓存后才向实例提供副本。
   - **并发去重与写失败策略（对现有代码的明确改造）：** 为基础缓存下载引入**按摘要的 SingleFlight**，两台实例同时需要同一文件时后者等待同一次下载，并区分短暂锁竞争与致命 I/O 错误（不再沿用当前 `foundation_cache::writer_lock` 的非阻塞 `try_lock()` 遇忙即降级重复下载）。当缓存盘满或写回失败时**直接报告错误并中止，不继续运行安装器**——这是对当前 `vanilla.rs::place_base` 和 `fabric.rs::install` 吞掉 `store_verified` 错误行为的明确改造。
3. **单一私有沙箱装配。** 始终在 `StagingGuard` 创建的私有工作目录中完成全部基础服与 Loader 安装，复制或 reflink 为独立可写普通文件（绝不将缓存对象以可写硬链接暴露给实例）。**同步改造 `api_imports/worker.rs::run_base_install`：** 将目前“先提交原版到 `target_dir`、再原地跑 `LoaderInstaller`”改为原版与 Loader 在同一 `StagingGuard` 内全部验证通过后再原子提交，失败则整沙箱清理，不留半成品实例目录。若旧版需要 `minecraft_server.<mc>.jar` 等特定路径，将同一已校验文件复制到指定位置；拒绝越界路径与符号链接跳转。整合包自带文件经校验一致可复用，冲突时点名报错，不盲目覆盖。
4. **执行安装器与精确产物验收。**
   - 原版：仅登记 `-jar server.jar`。
   - Forge / NeoForge：使用匹配 Java 在私有目录执行官方安装器 `--installServer`，核对退出码及与**所选确切坐标一致**的启动产物——现代版本须存在对应坐标的 `libraries/.../unix_args.txt`（含 NeoForge 1.20.1 的 `libraries/net/neoforged/forge/1.20.1-<ver>/unix_args.txt`），旧版须存在对应的服务端 Loader JAR，绝不因原版 `server.jar` 仍在就判 Forge 成功。
   - Fabric：同时就位原版 `server.jar` 与 `fabric-server-launch.jar`，开服目标为后者。
   - 安装失败清理私有工作目录，不删除已入库的合格基础缓存对象。
5. **落盘安装记录与离线边界。** 移交实例管理器前记录实际文件摘要、启动目标及尚未提前解析的联网步骤。部分安装器或 Fabric 首次开服仍可能联网补库，不因主 JAR 命中缓存就承诺全程离线。实例运行期独立于基础缓存，清空缓存不得影响已创建实例。

**镜像扩展预留：** 将“应获取的官方构件身份（坐标、大小、校验值、目标路径）”与“本次下载 URL 解析”解耦；本期后者仅返回现有认可官方源，未来增加镜像只替换下载源解析，不改版本、摘要与目标路径。本期不实现镜像选择、竞速或自动切换。

## 五、同步怎样接入全局任务中心？

**定时、权限与任务投影完全归应用层负责。** 应用启动后安排首次检查，此后默认每 6 小时带随机抖动巡检；管理员也可在面板触发“立即同步”。应用层负责分配或复用全局 `task_id`，持久化发起方（用户或 `system`）、`task_id` 与元数据模块 `run_id` 的映射，并将模块输出的阶段事件（下载中、已读条目、补查进度、已发布 `generation`）翻译为任务抽屉进度。并发触发返回同一活跃任务（`joined=true`）；进程重启后按 `run_id` 与元数据模块对账，将中断任务收敛为终态，不遗留僵尸运行中任务。

### 权限、可见性与任务通道（对齐现有 `auth.rs` 与 `api_imports.rs`）

- **认证与写保护：** 所有 `/api/system/server-metadata/*` 路由挂载在 `auth::protected_router` 下，写请求沿用精确 `Origin` 与 `X-MCS-Request: 1` 同源保护。当前 MCS 面板会话为单一管理权限模型（所有已登录会话共享面板权限，仅 `users.usertype` 区分 CLI 管理的唯一管理员）；若后续引入多角色普通用户，则系统同步的写接口与任务可见性须进一步限定为管理员角色。
- **独立系统任务通道：** 现有 `api_imports.rs` 的 `/api/tasks` 与 `/api/tasks/stream` 严格按 `record.owner == actor.sub` 过滤和广播，且共用 `MAX_JOBS=16` 容量池。接入 `kind = "server_metadata_sync"` 时，在任务聚合与 WebSocket 广播中增加**独立的系统任务作用域**（与调用者自己的 `import`/`installation` 任务合并返回与推送），并为其保留独立槽位（不挤占用户导入/安装配额，也不被导入任务淘汰）。这样定时系统同步和手动同步均可在任务抽屉实时可见，同时**绝不跨用户暴露他人的私有导入或安装任务**。
- **HTTP 接口与状态码：**
  - `POST /api/system/server-metadata/sync` → `202 Accepted {task_id, joined}`；
  - `GET /api/system/server-metadata/status` → 返回最近成功时间、当前 `generation`、活跃 `task_id` 及各上游来源摘要；
  - `POST /api/system/server-metadata/sync/:task_id/cancel` → 仅在提交新代次前生效：`200`（已受理或幂等已取消）、`404`（未知任务）、`409`（已提交或已终态）。
- **任务抽屉体验：** 前端 `components/tasks/` 新增 `server_metadata_sync` 渲染，显示“同步服务端版本信息”；304 无更新同样留下一条成功检查记录。关闭页面不取消任务，断线重连通过同一鉴权校验恢复快照。不借假实例 ID 写入 `api_operations.rs`，也不把 Bridge 兼容验证或开服结论混入元数据同步。

## 六、分阶段接入次序、开关与验收

| 阶段与涉及位置 | 实施内容与关键验收 |
|---|---|
| 1. 元数据同步与全局任务（`server_metadata/`、`Application`、`api_imports.rs`、`components/tasks/`） | 先接同步模块、状态页与全局任务，不改动安装逻辑。验收首次同步、304、限流、取消（含提交后 `409`）、重启对账、WS 断线续接、系统任务独立配额且不泄露他人私有任务。元数据模块单测不依赖上述任何上层代码。 |
| 2. 版本查询与展示规则（`api_modpack.rs`、`api_imports/worker.rs`、`remote-versions.ts`、`BaseLoaderPicker.tsx`、`ModpackPicker.tsx`） | 集中版本分类与 Java 解析逻辑，上线 `/api/server-versions/*`，移除前端直连降级并区分空列表与错误。用固定目录测试开关开/关、非标与未知类型、筛选后分页、过期游标 `409`、旧接口返回形状；改分类规则即刻生效且不触发同步。 |
| 3. Loader 精确查询与验证隔离（`server_metadata` 查询服务、`api_imports.rs::install_base`、`api_bridge_validation/sync_jobs.rs`） | 验收缺 `mc` 返回 `400`、未知 `mc` 返回 `404`、缺时间返回 `422`；Forge/NeoForge 精确依赖；Fabric 截止前一秒、正好截止、截止后一秒、单条缺时间、上游未列出、上游超时 `503`；关闭正式版开关仍受 120 小时限制；提交 `install_base` 遇过期选项返回 `409`；确认 Bridge 验证同步不受 120 小时和正式版过滤影响。 |
| 4. 安装器与基础缓存改造（`installer/{service,vanilla,loader,fabric,curseforge,modrinth}.rs`、`api_imports/worker.rs`、`foundation_cache/`、`config/validator.rs`） | 替换重复在线选版与 URL 拼接；改造 `run_base_install` 进入单一 `StagingGuard`；为基础缓存加摘要级 SingleFlight 并让 `place_base` / `fabric::install` 在写回失败时中止；支持 `FABRIC_INSTALLER` 自动模式与平滑迁移。验收首下缓存、二次复用、双任务同文件等待、改私有 JAR 不污染缓存、磁盘满中止、Forge 失败不回退原版、Fabric 自动选新与有限降版规则。 |
| 5. 灰度发布与退回（`ConfigStore`） | 在 `ConfigStore` 中分别控制三个开关：`server_metadata.sync_enabled`（启停同步）、`server_metadata.use_local_catalog`（版本查询读本地目录）、`server_metadata.use_manifest_installer`（按清单安装）。异常时由管理员显式切回旧流程，绝不因校验失败自动绕过；退回不删除 `catalog.sqlite`、基础缓存或既有实例。 |
