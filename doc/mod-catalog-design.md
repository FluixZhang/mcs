# 模组浏览与搜索设计

状态：只读搜索浏览及扩展筛选已实现并通过回归，提供顶栏入口；没有下载或安装功能。API 详见 [实现契约](mod-catalog-api-contract.md)。下文同时保留最初调研的分期建议，实际交付以本节说明和实现契约为准。

实施更新：用户已要求同时实现只读搜索浏览与扩展筛选，入口位于顶栏「新建实例」左侧的「浏览三方平台模组」。全局浏览默认不限 Minecraft 版本或加载器，不提供下载或安装；实例内的社区模组入口仍按实例环境筛选。点击模组先查看介绍，再按需切换到版本列表。本轮授权只读核验确认 CF class6 模组、52项分类；多分类为AND，多MC/多Loader为OR。证据见 `/data/srv/mcs/data/verification/mod-catalog/provider-search-evidence.md`。下文保留原分期调研记录；交付能力与接口以实现契约及最终验收为准。

## 1. 结论与范围

采用 **统一布局、统一基础条件、平台能力分开** 的双 Tab 浏览器：CurseForge / Modrinth。不合并两平台结果，不做跨平台名称去重，不把不支持的筛选静默忽略。

入口放在实例「模组管理」的「浏览模组」按钮，打开与「添加整合包」一致的大尺寸浏览对话框。已安装模组列表保持原定位：它是真实文件库存，不与远程结果混排。搜索、翻页、详情是只读，不触发同步、诊断、安装或启停。

本阶段优先做目录浏览、搜索和项目/版本详情。真正「添加到实例」需要另立下载、依赖方案、冲突确认和审计任务；不能拿整合包安装器或普通启用操作拼成隐式安装。

## 2. 调研依据与验证边界

核对时间：2026-11-12。

官方文档：

- CurseForge REST API，Search Mods / Get Categories / ModLoaderType / ModsSearchSortField：[docs.curseforge.com/rest-api](https://docs.curseforge.com/rest-api/)。
- Modrinth 搜索及 facets：[Search projects](https://docs.modrinth.com/api/operations/searchprojects/)。
- Modrinth 认证、User-Agent、限流：[API overview](https://docs.modrinth.com/api/)。
- Modrinth 版本筛选：[List project's versions](https://docs.modrinth.com/api/operations/getprojectversions/)。
- 可动态获取的 Modrinth 字典：`https://api.modrinth.com/v2/tag/category`、`/v2/tag/loader`、`/v2/tag/game_version`。

实际只读验证：匿名调用 MR `/v2/search`，用 `project_type:mod` + `versions:1.20.1` + `categories:fabric` 查 `skyboxes`，返回正常；`environment:dedicated_server_only` 查询也正常。响应已经有 `environment[]`，旧 `client_side/server_side` 仍存在但官方已标为 deprecated。读取 categories/loaders 标签确认 mod 分类与 Loader 集合。

没有调用本机 CurseForge 凭据，也没有向生产实例发起操作。CF 参数以官方契约为依据，分类字典、组合条件和多选 AND/OR 的实际服务行为仍须在实施验收中使用授权 key 验证。CF 文档对 `gameVersions` 上限的文字误写为 category ids，按上下文给出 4，但不据此提前开放高级多选。

## 3. 搜索条件对照

### 3.1 基础条件

| 语义 | CurseForge | Modrinth | 建议 |
| --- | --- | --- | --- |
| 关键词 | `searchFilter`；文档为名称、作者自由文本 | `query`，平台全文搜索 | 同一个输入框，不宣称算法/中文分词相同 |
| 项目类型 | `gameId=432` + 模组 `classId` | `project_type:mod` facet | 后端固定，不由前端任意传 class/type |
| MC 版本 | `gameVersion`；另有 `gameVersions` | `versions:<version>` facet | 首期统一单选 |
| Loader | `modLoaderType`，必须与 gameVersion 配对 | `categories:<loader>` facet | 首期统一单选，CF 无 MC 版本时明确要求先选版本 |
| 分类 | `categoryId`；`categoryIds` 覆盖单值 | `categories:<slug>` facet | 共用控件，字典和实际值按平台隔离 |
| 排序 | `sortField` + `sortOrder` | `index` | 共用排序控件，选项按平台声明 |
| 分页 | `index` + `pageSize`，上限 50，index+pageSize<=10000 | `offset` + `limit`，上限 100 | 首期统一每页16，API上限50；保留平台可达上限信息 |

CF 模组 class 常用值为 6，整合包为 4471；实现时应通过 `/v1/categories?gameId=432&classesOnly=true` 核对并做契约回归，不能仅去掉 classId 混搜。类别随后读取该 class 下的分类。gameId/classId 属于提供方协议常量，不是让用户随意修改的“性能配置”。

Loader 枚举：CF Any=0、Forge=1、Cauldron=2、LiteLoader=3、Fabric=4、Quilt=5、NeoForge=6。MCS 首期提供受支持的 Fabric/Forge/NeoForge；Quilt 如允许目录浏览，可单列“仅浏览，当前平台不提供对应运行时安装”，不能混同受支持实例目标。不能把 Forge 自动等同 NeoForge。

MR tag/loader 的 `supported_project_types` 当前包含较宽的跨类型条目，甚至 paper、bukkit、datapack 等也标 mod。不能仅过滤 `includes('mod')` 就把全部作为可安装 Loader；最终选项必须结合 MCS 产品能力。原版实例可以浏览，但不能暗示将 Jar 放入 vanilla mods 目录就能工作。

### 3.2 排序必须语义准确

| 显示意图 | CF | MR | 处理 |
| --- | --- | --- | --- |
| 平台默认 | 不传 sortField，尊重平台默认 | `relevance` 默认 | 可作为统一初始值，不标“共同相关度” |
| 下载最多 | `6 TotalDownloads`，desc | `downloads` | 可统一 |
| 最近更新 | `3 LastUpdated`，desc | `updated` | 可统一用户意图，保留平台实际时间口径 |
| 相关度 | 无独立相关度枚举 | `relevance` | MR 专属；CF 不用 Popularity 冒充 |
| 热门 | `2 Popularity` | 无同义热度参数 | CF 专属 |
| 精选 | `1 Featured` | 无同义精选参数 | CF 专属 |
| 最近发布 / 最新创建 | `11 ReleasedDate` | `newest`（创建时间） | 分别命名，不能同叫“最新创建” |
| 名称 A–Z | `4 Name` + asc | 搜索不提供名称排序 | CF 高级可选，不在本地只排当前页假装全局 |
| 关注最多 | 无对应 follows 排序 | `follows` | MR 专属 |

CF 还声明 Author=5、Category=7、GameVersion=8、EarlyAccess=9、FeaturedReleased=10、Rating=12。首期不全部塞进下拉，实际需求再开放。Rating 是排序能力，不意味着能做统一评分阈值过滤；EarlyAccess 也不是 Release/Beta/Alpha。

平台切换保留关键词、MC版本、共同支持的Loader；分类/排序高级条件每个平台单独保存。第一次切换到另一平台使用其默认专属条件，重新进入可以恢复。页码归零，清楚显示生效 chips；不能留下隐藏生效的另一平台分类。

### 3.3 平台专属条件

**Modrinth** 官方常用 facets：

- `categories`：包含功能分类和 Loader。UI 必须把两者拆成不同字段。
- `versions`、`project_type`、`all_project_types`。
- `environment`：`client_and_server`、`client_only`、`client_only_server_optional`、`singleplayer_only`、`server_only`、`server_only_client_optional`、`dedicated_server_only`、`client_or_server`、`client_or_server_prefers_both`、`unknown`。
- `open_source`。
- `disclosure_types`：AI内容/功能、广告、遥测、付费功能、archived 等。
- 其他明确支持但不宜首期全开放的字段：`license`、`author`、`project_id`、`title`、`downloads`、`follows`、`created_timestamp`、`modified_timestamp`。

推荐首期高级筛选：运行环境（平台原始标签经中文翻译）、仅开源。许可证、作者和披露标签留第二期，不开放任意原始 facet 字符串。

**CurseForge** 附加条件：

- `authorId`：作者是项目成员；`primaryAuthorId`：项目所有者。
- `slug`：与 classId 联合可定位唯一项目。
- `gameVersionTypeId`：文件所标记的游戏平台版本类型 ID，不是 Release/Beta/Alpha，不当作 MC 版本选择器替代。
- `categoryIds` 最多10、`gameVersions`文档上下文最多4、`modLoaderTypes`最多5；它们覆盖对应单值参数。数组须按官方JSON字符串编码，具体跨值逻辑实施验证后再开放。
- 搜索没有与 MR `environment`、`open_source`、`license`、披露标签等价的过滤参数。

首期 CF 高级仅需保留其排序差异；作者 ID/slug 定位可二期加入，不要求用户手动填写晦涩 ID。

### 3.4 分类与逻辑不强行统一

MR 模组分类实测含 adventure、decoration、economy、equipment、food、game-mechanics、library、magic、management、minigame、mobs、optimization、social、storage、technology、transportation、utility、worldgen、cursed。CF 分类由授权分类端点获取，包括其层级/父子关系；不硬编码一份与 MR slug 对照的“统一分类表”。可以统一中文显示风格，但底层保留 provider+ID/slug，翻译缺失回退官方名称。

MR facets 内层 OR、外层 AND：

```json
[
  ["project_type:mod"],
  ["versions:1.20.1"],
  ["categories:fabric"],
  ["categories:technology", "categories:utility"]
]
```

以上是版本AND Loader AND（科技OR工具）。禁止把 Loader 和功能分类塞同一内层数组，否则会变成“Fabric 或工具”。CF 多分类的逻辑尚未在本次授权实测，不承诺与上述 OR 等价。**首期分类、MC、Loader均单选**，避免只为界面看起来统一而提供不可靠多选；二期再按 capabilities 明确组合模式和数量上限。

### 3.5 运行环境与版本约束的陷阱

- MR 搜索 `environment[]` 是项目多个版本的聚合，官方明确建议以具体版本环境信息为准。它只能缩小候选集合，不是当前MC+Loader文件的服务端兼容结论。
- 不将搜索环境筛选命名成“保证服务端可用”，也不默认隐藏未知环境；否则可能把 Athena 这类按依赖需要保留的库从候选里排掉。
- CF 不提供等价搜索条件，切到 CF 时显示“平台不提供运行环境筛选”或隐藏该高级项；不得只对当前一页本地过滤、再沿用平台 total。
- 搜索命中某MC版本和某Loader，不保证它们由同一个文件同时满足；搜索结果里的最新版本也不一定符合当前条件。
- 必须在项目版本列表中验证同一发布文件的 MC+Loader 交集，才可给出“存在匹配版本”；进一步安全安装还须精确校验运行侧/哈希/大小和依赖。
- Release/Beta/Alpha 属于文件/版本选择条件，不假装两平台都支持项目搜索的稳定版筛选。

## 4. 界面设计

沿用 ModpackPicker 的平台Tab、过滤栏、16项响应式卡片、加载/空/错误状态，以及整合包明细的图标摘要hero、正文+300px侧栏；抽通用视觉组件，不复用其整合包类型或安装副作用。

```text
浏览模组                                               [关闭]
目标：Homestead · Minecraft 1.20.1 · Fabric     [使用实例条件]
[ CurseForge ] [ Modrinth ]
[ 输入模组名称或关键词                         ] [搜索]
[MC 1.20.1 ▾] [Fabric ▾] [平台分类 ▾] [排序 ▾] [更多筛选]
生效条件：1.20.1 ×  Fabric ×  ……              [重置]
────────────────────────────────────────────────────────
[图标 名称/作者] [图标 名称/作者] [图标 名称/作者]
[摘要/分类/下载] [摘要/分类/下载] [摘要/分类/下载]
[查看详情]       [查看详情]       [查看详情]
────────────────────────────────────────────────────────
平台返回的总数/可浏览范围                 [上一页] 1 [下一页]
```

- 初始预填实例 MC/Loader，可清除以浏览其他版本；明显标出“已不按目标实例筛选”，不静默回退。
- 运行中的实例仍可浏览；未来安装按钮才受停止/恢复/任务锁限制。
- 点击卡片只看详情，不提前选择安装目标。来源徽标始终明确；`provider + project_id` 为稳定身份，slug仅展示/链接。
- 卡片仅用搜索摘要，不逐卡抓版本列表、依赖树和完整介绍；不显示伪造的版本范围、服务器支持或已安装状态。
- 列表切换采用 AbortController+请求序号，过滤改变归零，失败不伪装为空，不展示上个平台返回的过期结果。
- CF未配置Key时显示明确平台不可用入口，切MR仍可正常使用，不自动切换来源。
- 分类/版本字典失败可以保留可用的基础搜索，并提示不可用筛选；不能悄悄忽略已选择条件。

详情分「介绍」「版本」两个首期Tab；具体版本展开依赖清单与更新日志，避免将项目所有版本依赖混成一份。右侧展示目标环境、当前筛选、版本选择/匹配状态；不在浏览第一期放没有实现的“添加”占位按钮。

## 5. 后端契约建议

新增清晰的远程目录域 `/api/catalog/mods`，不借用 `/api/modpacks`、不与 `/api/instances/:id/mods` 库存接口混淆。

```text
GET /api/catalog/mods/capabilities?provider=modrinth
GET /api/catalog/mods/filters?provider=modrinth
GET /api/catalog/mods/search?provider=modrinth&q=...&game_version=1.20.1&loader=fabric&category=utility&sort=downloads&offset=0&limit=16
GET /api/catalog/mods/:provider/:project_id
GET /api/catalog/mods/:provider/:project_id/versions?game_version=1.20.1&loader=fabric
GET /api/catalog/mods/:provider/:project_id/versions/:version_id
```

provider公开规范为 `curseforge|modrinth`，适配内部 `curse_forge` 只在边界进行一次。关键词长度、offset/limit、分类属主、Loader支持、排序及高级字段做强类型校验；不允许任意上游 URL、原始 facets、任意 game/class ID 或上游访问凭据进入前端。

Capabilities返回可用状态、支持字段、sort id/label、分类单/多选能力、Loader与MC联动要求、分页上限。配置/字典服务统一决定界面与后端验证，不能前端各写一套猜测。unsupported filter 返回400/明确错误，不能降级丢条件后给成功响应。

搜索响应示意：

```json
{
  "provider": "modrinth",
  "applied_filters": {"game_version":"1.20.1","loader":"fabric","sort":"downloads"},
  "pagination": {"offset":0,"limit":16,"returned":16,"total":300,"has_more":true,"max_reachable":null},
  "hits": [{
    "project_id":"stable-id", "slug":"readable-slug", "name":"Mod name",
    "summary":"...", "authors":[{"name":"Author","id":null}],
    "icon_url":"/api/catalog/assets/opaque-key",
    "categories":[{"id":"utility","name":"工具"}],
    "downloads":12345, "updated_at":"...",
    "project_environments":["client_and_server"],
    "compatibility":"not_checked"
  }]
}
```

CF没有的字段返回null/省略，不用0/空数组冒充可用事实。`has_more`和CF最多可达10000项共同决定翻页；MR max_reachable 本次没有查到可靠固定官方数字，不硬编码为无限或猜10000，遇平台结果窗口限制应返回明确可达边界/建议缩小查询。

版本列表必须独立于项目完整详情：不能像旧get_modpack_detail一次拉固定批次文件后冒充全量版本。CF文件端点可按MC/Loader分页；MR版本端点的筛选、完整结果预算和分页策略需适配其真实能力。大列表达到预算必须返回truncated，不谎称没有匹配版本。

## 6. 复用与必须纠正的现有问题

已读现有链路：

- 前端 `components/installer/ModpackPicker.tsx`、`ModpackDetailModal.tsx`、`BaseLoaderPicker.tsx`、`data/remote-versions.ts`、`types/installer.ts`。
- 后端 `api_modpack.rs`、`modpack/types.rs`、`fetcher/{traits,curseforge,modrinth}.rs`。

可抽取：浏览布局、搜索过滤控件、项目卡片、分页、详情外壳、净化富文本、本地安全图标获取、provider请求/缓存基础设施。

不能直接复用：ModpackItem.serverPackKind/isServerPack、服务端包选择、整合包归档分析、onSelectAndInstall、副作用式卡片选择。`resolve_mod_platforms`是现有文件hash识别，不是目录搜索。

现有实现需单独修正并回归后才复用：

1. CF `Newest -> Featured(1)` 错配；`Relevance -> Popularity(2)` 不能标相关度。
2. API/schema接受category，provider适配器未消费，存在静默忽略。
3. Quilt适配不对等；CF Loader缺MC的约束未明确。
4. provider缺省行为/`curse_forge`与`curseforge`别名不一致。
5. MR slug与稳定project_id、作者对象与string[]混用，前端any掩盖契约问题。
6. 搜索竞态、硬编码CF错误文案、`total || hits.length`伪造总数，以及卡片点击副作用。
7. MC版本列表来自Mojang，不等于某平台实际可用版本；保留来源标注，快照可选且不把API失败变成无版本。

不要通过一次巨大通用Browser重写已有安装流程。先抽小型展示组件，两个领域分别提供数据适配器和动作。

## 7. 性能、安全和配置

- 所有CF请求从后端使用已有共享ConfigStore凭据，前端永远不见Key；MR使用可识别User-Agent，遵循其限流响应头（官方当前说明300请求/分钟，不当成永远固定的配额）。
- 建立目录服务自身的有界上游并发/超时/重试/缓存，不让一次浏览批量触发已安装同步；避免多个实例的服务配额相乘后绕过全局目录请求预算。
- 缓存键含provider、完整规范化条件、offset/limit；平台错误不缓存成空结果。字典长TTL，搜索短TTL，429尊重Retry-After并给用户重试时机。
- 建议ConfigStore管理 `catalog_search_cache_ttl_secs`、`catalog_dictionary_cache_ttl_secs`、`catalog_request_timeout_secs`、`catalog_http_concurrency`、`catalog_retry_count`。实施时明确默认/边界和生效方式，安全上限独立命名。
- API固定路由和提供方origin；图片仅从已验证平台响应中的允许CDN地址获取，预算/MIME/hash检查后通过认证本地asset服务，不提供通用URL代理，不直接注入标签API的SVG。
- 项目介绍继续净化HTML/Markdown，外链走统一弹窗；浏览图标缓存不写实例.mod-metadata，不制造“已同步”事实。
- “已安装”标记必须由实例已有精确关联得到，缺同步信息显示未核实；不按名称、slug或跨平台猜测。

## 8. 分期及验收

### 第一期：只读浏览与条件可信

实现双Tab、基础单选筛选、平台真实排序/字典、MR运行环境/开源高级项、项目介绍与版本列表，接实例环境预填，不提供安装占位动作。纠正所复用的旧映射问题。

后端测试：参数到上游URL/facet精准映射、category不丢、CF Loader必须MC、排序差异、未知字段拒绝、provider ID规范、total=0与未知区分、分页边界、错误/限流、MR环境新字段、跨版本聚合不能授权安装、无Key仅CF不可用。

依现有验证限制只执行后端测试、允许的只读API验证和前端生产构建，不运行前端单测/TS/browser。纯静态与构建不能宣称视觉验收。

### 第二期：按需扩展筛选

CF授权实测多分类/多MC/多Loader语义后，按平台capability开放；MR license/作者/披露标签按实际需求增加。无需为了对齐CF而阉割MR，也无需强迫CF伪支持。

### 第三期：添加模组（单独设计）

选定项目的具体版本/文件、预览必需依赖、已安装冲突和运行侧；停止/恢复状态及Bridge保护；精确哈希/大小验证、受限下载人工介入、目录隔离与原子交付、单操作日志/事件。不能默认自动递归安装最新依赖、不能按项目搜索标签自动停用。完成真实文件交付后是否独立同步/诊断按已有工作流显式安排，不把浏览成功当作安装成功。
