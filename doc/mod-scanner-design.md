# 模组扫描器设计（Mods Scanner）

> 本文对齐「用户最终澄清」与**当前落盘的实际接口**，不是纯设想稿。
> **核心目标：始终面向本地最新的 jar 元数据与本地图标**——`mods/` 目录是唯一事实，
> 列表读我们自己的缓存，jar 只在内容真正变化时重新解析，上游信息按 TTL 复核。
>
> 阅读约定：每个接口/行为都标注状态。
> `[已实现]` = 代码已落盘（给出文件与符号）；`[未编译/未接线]` = 代码已写但未注册/未装配；
> `[剩余]` = 尚未实现（设计意图）。**不要把 `[剩余]` 当成已完成。**
>
> 先读 §11「设计 vs 已实现」可直接看差距。

---

## 0. 接口清单（四个切面）

| 切面 | 主要文件 | 状态 |
|---|---|---|
| **scanner-core** | `mcs-backend/src/mod_scanner.rs` | `[已实现]` 且已注册（`lib.rs`） |
| **scanner-enrichment** | `mcs-backend/src/mod_enrichment.rs` | `[未编译/未接线]`：文件存在，但**未** `pub mod`、未装配 |
| **scanner-events** | `application/model.rs`、`application/service.rs`、`api_events.rs`、`api_scan_logs.rs`、`mcs-web/src/components/workspace/EventsPanel.tsx` | 读侧 `[已实现]`；**扫描器尚未调用**，且日志路径/路由在 core ↔ events ↔ UI 之间存在分歧（§5.3、§11.C3） |
| **scanner-ui** | `mcs-web/src/components/workspace/ModsPanel.tsx`（前端）、`mcs-backend/src/api_mods.rs`（HTTP 面） | 前端 `[已实现]`；HTTP 面部分 `[已实现]`，扫描/刷新/图标路由 `[剩余]` |
| 传入提示（安装器→扫描器） | `mcs-backend/src/installer/staging.rs` | `[已实现]`（`mod-provider-hints.json`）；**尚未被消费** |

---

## 1. 目标与非目标

### 目标（用户澄清）
1. **本地事实优先**：列表/详情来自本地缓存；jar 元数据始终是磁盘上最新解析结果。
2. **按变化扫描目录**：监听对象是 `mods/` **目录内容**，逐条 `stat`（`name+size+mtime_ns+ctime+inode`），
   **不信任目录自身 mtime**，这样就地覆盖（in-place）也能被发现。
3. **哈希决定是否重解析/重新拉取**：`stat` 变了才读文件算哈希；`sha512` 未变则只刷新 stat（L1），
   内容变了才重解析（L2）。
4. **TTL 复核上游**：内容哈希不变时，上游元数据/图标按 TTL 复核，而不是每次重新查。
5. **手动全量/增量 + 单模组强制刷新**：两者都产生事件与扫描日志。
6. **本地图标**：图标存本地内容寻址目录，由我们自己服务（不直连外部 CDN）；
   远端图必须 SSRF 防护 + 有界校验；本地（jar 内嵌）图标作为回退。
7. **不编造**：解析失败标 `parse_error`；上游失败留空并记 `fetch_error`；查不到就不显示。

### 非目标 / 已从早期设计移除
- **移除「上传者/来源」分类学**：不再有 `source = platform|pack|manual` / uploader 之类的来源徽标。
- **移除 `mods-state.json` v2（内容哈希主键）迁移**：用户未要求；保留现有**按文件名键的 v1**
  禁用原因/状态记录。
- 不做文件系统 inotify 实时监听（用「读取时逐条 stat 判定陈旧」替代；后续可加）。
- 不引入独立扫描子进程。

---

## 2. 数据分层（生命周期不同，绝不混存）

| 类别 | 位置 | 可重建 | 内容 |
|---|---|---|---|
| **事实** | `<instance>/mods/` | — | jar、`.disabled` / `.client-only-disabled` 后缀、stat |
| **用户意图** | `<instance>/.mcs/mods-state.json` (v1，按文件名) | 否 | 禁用 `{by, reason, detail, at_ms}` |
| **派生缓存（可重建）** | `mods-scanner.sqlite3` | **是** | 每文件元数据/哈希/依赖/富化结果、`mod_scan_run`、图标索引、generation |
| **派生资源（可重建）** | `<data_root>/mod-assets/…` | **是** | 内容寻址的图标字节 |
| **上游富化缓存（可重建）** | `<data_root>/mod-metadata/enrichment-cache.json` | **是** | 内容哈希键的上游元数据 |
| **审计（**不可**随手清）** | SQLite `instance_events`（既有） + `<instance>/.mcs/scan-logs/` | 否 | 每次扫描/刷新的事件与日志 |

> **关键约束**：清空派生缓存/资源只允许「丢失可重建信息」，**绝不能销毁审计**。
> 因此扫描事件/扫描日志必须与 `mods-scanner.sqlite3`、`mod-assets/`、`enrichment-cache.json` **分开存放**。

---

## 3. scanner-core 契约（`mod_scanner.rs`，`[已实现]`）

独立 SQLite：`<MCS_DATABASE_PATH 的目录>/mods-scanner.sqlite3`（`MCS_MODS_SCANNER_DB` 可覆盖，WAL）。
所有读写走阻塞池；同实例扫描/刷新串行（per-instance async mutex），全实例共享有界全局 IO 许可。

### 3.1 变更检测（三层，从便宜到贵）
| 层 | 依据 | 命中结果 |
|---|---|---|
| L0 / stat | `size+mtime_ns+ctime_ns+inode` 与缓存行一致且 `parser_version` 匹配 | 不开文件，标 `unchanged` |
| L1 / hash | stat 变了 → 读文件算四哈希；`sha512` 与缓存一致 | `hash_same`：只刷新 stat，不重解析 |
| L2 / parse | 内容哈希变化 | 重新解析元数据并重跑富化 |

- 文件在**两次 stat 之间**哈希；读取期间 stat 变化 → 视为不稳定，**保留原缓存行**（半成品写入不会污染缓存）。
- 一次读取同时算出 `sha1/sha256/sha512/murmur2`（CF 用 `murmur2`，含去 BOM + 去空白预处理）。

### 3.2 全量 / 增量
- **增量**：`new/changed/moved` 才 hash/parse；未变命中 L0/L1 复用缓存。
- **全量**：对目录内每个文件强制 `hash + parse`（`force: true`），即「重建索引/修复漂移」。
- **移动/改名**：先按 `(size,mtime,inode)` 识别改名，再按 `sha512` 识别移动，复用旧行（含富化），只更新路径。

### 3.3 发布与缺失回收（绝不误删）
- 每次扫描使用新的 `generation`。**只有枚举成功、且每个在场文件都处理完之后**，才把本代未见的行标 `missing_ms`。
- 枚举失败（目录不可读/被替换）→ **整次发布跳过**，缓存原样保留；返回 `error`。
- `missing` 只是标记，不删除；列表只返回 `missing_ms IS NULL` 的行。

### 3.4 刷新（单模组强制）
`run_refresh` 对单文件强制 `hash + parse + enrich(force=true)`，写一行、记一条 `mod_refresh`。
与扫描同一个 per-instance 锁；**扫描/刷新只读 `mods/`**，不受实例启停状态限制。

### 3.5 陈旧判定
`ModScanner::stale()` 枚举目录并**逐条比较 stat**（非目录 mtime），返回 `{stale, reason}`：
「发现尚未扫描的文件」/「文件已在磁盘上变化」/「缓存中的文件已从磁盘移除」。

### 3.6 数据模型（schema v1）
- `mod_file(instance_id, path, enabled_name, dir_state, size, mtime_ns, ctime_ns, inode, sha1, sha256, sha512, murmur2, metadata_json, provided_json, enrichment_json, is_bridge, parser_version, first_seen_ms, last_seen_ms, last_generation, missing_ms)`，主键 `(instance_id,path)`。
- `mod_scan_run(run_id, instance_id, mode, trigger, status, started_ms, finished_ms, counts_json, error, log_id, parser_version)`。
- `instance_scan_state(instance_id, generation, last_status, last_log_id, last_finished_ms)`。
- `mod_asset(asset_key, content_sha256, mime, rel_path, size, source_url, fetched_ms, fail_count, last_error)`。
- `PARSER_VERSION` 升级即令旧解析行失效重解析。

### 3.7 扫描器对外边界（trait，供接线替换）
- 富化：`trait ModEnrichment { async fn enrich_file(EnrichmentInput) -> Result<EnrichmentOutput,String> }`
  （默认 `NoEnrichment` 无网络；`EnrichmentInput` 目前含 `sha1/sha512/murmur2` + `preferred_name/mod_id_hint/version_hint/force`，**无平台提示字段**）。
- 事件：`trait ScanEventSink { async fn record(ScanEvent) }`（默认 `TracingScanEventSink` 仅 `tracing`）。
  `ScanEvent { instance_id, kind, message, log_id, details }`；`emit_event` 按触发器区分 `mod_scan` / `mod_refresh`。
- 资源读取：`get_asset(key)`；常量 `ASSET_ROUTE_PREFIX = "/api/mod-assets/"`；`icon_route(key)`。
- 配置：`ScannerConfig::from_database_path`（见 §9）。

### 3.8 已实现但需修正/接线（见 §11）
- **日志路径不一致**：core 的 `write_log` 写入 `<instance>/logs/scans/<log_id>.log`，
  而 scanner-events 的读侧期望 `<instance>/.mcs/scan-logs/<scan_id>.log`（§5）。**需统一到 `.mcs/scan-logs/` 并改走 `Application` 的日志助手。**
- 未调用 `Application::record_mod_event`（默认只走 tracing）。
- 未读取安装器平台提示（§8）。

---

## 4. scanner-enrichment 契约（`mod_enrichment.rs`，`[未编译/未接线]`）

自包含模块（只依赖外部 crate），**不**触碰 `api_mods`/`mod_scanner`/HTTP。
> 注意：该文件当前**未在 `lib.rs` 注册**，因此未被编译；下述为已写好的接口。

### 4.1 匹配规则（不可协商）
- **只用精确内容哈希**，绝不做文件名/名称模糊匹配。
- 安装器记录的**平台提示**只决定「优先平台」，不压制另一平台的已验证匹配。
- CF `murmur2` 是「去空白后」的指纹，可能碰撞：当 CF 命中项同时给出 `sha1` 且本地有 `sha1` 时，二者必须一致，否则丢弃（不当作匹配）。

### 4.2 上游与端点（实际使用）
- Modrinth `POST {base}/version_files`（`sha512`/`sha1`，批量）+ `GET {base}/project/{id}` 取详情/图标。
- CurseForge `POST {base}/mods/fingerprints`（`murmur2`，批量）+ 详情；密钥经 `x-api-key` 头，
  从 `CURSE_FORGE_API_KEY` / `CURSEFORGE_API_KEY` 读取（`EnvApiKeyProvider`），**绝不落盘/入日志**。
- 基址：`DEFAULT_MODRINTH_BASE_URL` / `DEFAULT_CURSEFORGE_BASE_URL`。
- `DEFAULT_MAX_BATCH = 100` 是**本模块自选的保守批上限**，代码注释也如此描述；
  **不是**上游已验证的硬性限额，文档不得把它写成平台限制。

### 4.3 缓存（内容哈希键，TTL 行为）
`EnrichmentService` 持久化到 `<data_root>/mod-metadata/enrichment-cache.json`（schema 1，原子写）。
- 正缓存 TTL：`ttl_days = 30`；命中且未过期 → **直接服务、零网络**。
- 负缓存（权威 no-match）TTL：`notfound_ttl_hours = 6`。
- 错误退避：`error_backoff_secs = 120`；超时/传输错误**绝不覆盖已有好数据**，
  继续服务旧数据但置 `stale=true` 并带 `fetch_error`。
- `force=true` 绕过所有 TTL 与条件请求。

### 4.4 图标资源（内容寻址 + SSRF）
- 落盘：`<data_root>/mod-assets/<前两位>/<sha256>.<ext>`（`0755/0644`、`rename` 原子）。
- 只接受 PNG/JPEG/WebP/GIF（magic byte 校验），SVG/HTML 拒绝；单图上限 `512 KiB`。
- SSRF：仅 HTTPS、主机在允许列表、无 userinfo/fragment、默认端口；**逐跳**校验重定向（`max_redirects = 3`）；
  每个主机做 DNS 解析并拒绝 loopback/private/link-local/ULA（DNS rebinding 防护）。
- 图标解析优先级：**首选平台 → 另一平台 → 调用方提供的 jar 内嵌图标 → 占位**（`resolve_icon`）。

### 4.5 与 scanner-core 的适配
`impl crate::mod_scanner::ModEnrichment for EnrichmentService`（`to_scanner_enrichment` 把富结果映射到 core 的单行 `Enrichment`）。
**已知缺口**：适配层把 `platform_hint` 写死为 `None`（安装器提示未接入）；图标回退调用 `resolve_icon(enrichment, None)`，
即**内嵌图标分支实际未被使用**，且没有从 jar 抽取内嵌图标的解析器（`modmeta` 无 icon/logo 字段）。

### 4.6 配置
`EnrichmentConfig::new/from_env`；环境变量 `MCS_MODS_ENRICH`、`MCS_MODS_ENRICH_TTL_DAYS`、
`MCS_MODS_ASSET_MAX_KB`、`MCS_MODS_ASSET_CACHE_DAYS`、`MCS_MODS_ASSET_ROOT`（非法值忽略，用默认）。

---

## 5. scanner-events 契约（`[已实现]`，扫描器尚未调用）

### 5.1 事件种类与日志归属（`application/model.rs`）
```rust
pub mod event_kind { pub const MOD_SCAN: &str = "mod_scan"; pub const MOD_REFRESH: &str = "mod_refresh"; }
pub mod log_kind   { pub const RUN: &str = "run";       pub const SCAN: &str = "scan"; }
pub const SCAN_LOG_DIR: &str = ".mcs";
pub const SCAN_LOG_SUBDIR: &str = "scan-logs";
pub const SCAN_LOG_LIMIT: u64 = 4 * 1024 * 1024;   // 单文件上限
pub const SCAN_LOG_RETENTION: usize = 50;          // 每实例保留数
pub fn valid_scan_log_id(id: &str) -> bool;        // `<prefix>-<digits>-<digits>`，不含路径字节
```

### 5.2 持久化助手（`application/service.rs`）
- `record_mod_event(instance_id, kind, message, log_id, details) -> Result<(),AppError>`：先校验实例存在，再写 `InstanceEvent`（**返回错误**，调用方可拒绝「假成功」）。
- `begin_scan_log` / `append_scan_log` / `finish_scan_log`：写 `<instance>/.mcs/scan-logs/<scan_id>.log`，
  `0700` 目录 / `0600` 文件，`O_NOFOLLOW` 逐段打开、仅接受单链接常规文件；`begin` 对已存在 scan_id **报错不截断**；
  `finish` 追加并做保留裁剪。

### 5.3 读侧
- `api_events.rs`：`EventView.log_kind` —— `mod_scan`/`mod_refresh` 标记为 `"scan"`；其它保持历史 run-log 链接；`details.log_kind` 显式优先。
- `api_scan_logs.rs`：`GET /api/instances/:id/mod-scans/:scan_id/log?tail=N`（默认 2000、上限 10000 行），
  返回 `{scan_id, lines, truncated, size_bytes}`；scan_id 非法 → 400，找不到 → 404。已在 `web.rs` 挂载。

> **明确结论**：事件页**不会自动**显示扫描日志。必须多打一面：
> (a) 扫描器把日志写到事件约定的目录并调用 `record_mod_event`；(b) 读侧用同一 `scan_id` 解析。
> 当前三方路径/路由**尚未对齐**（见下）。
>
> **路径/路由分歧（必须先统一）**：
> - scanner-core `write_log` 写：`<instance>/logs/scans/<log_id>.log`。
> - scanner-events 后端约定/服务：`<instance>/.mcs/scan-logs/<scan_id>.log`，路由 `GET /api/instances/:id/mod-scans/:scan_id/log`，
>   并在事件中给出 `log_kind:"scan"`。
> - scanner-events 前端 `EventsPanel.tsx` 却依次尝试 `GET /api/instances/:id/scan-logs/:logId` 与
>   `GET /api/instances/:id/mods/scan/logs/:logId`，且注释认为日志在 `logs/scans/`，**不使用 `log_kind`**。
> - 结论：两端候选路由与后端实际路由不一致，core 写入目录也不一致。必须先选定唯一契约（推荐后端 `model.rs` 的
>   `.mcs/scan-logs/` + `log_kind=scan` + `/mod-scans/:scan_id/log`），三方同步后才能声称「事件页可看扫描日志」。

---

## 6. scanner-ui 契约（`ModsPanel.tsx`，`[已实现]`）

前端已按「扫描器就绪」的契约实现（对后端字段做防御式解析，缺失时降级显示）：
- 列表：`GET /api/instances/:id/mods` → `ModsResponse`，可内嵌 `scan` 块；字段含
  `scanning`、`stale`、`stale_reason`、`last_scan`、`has_completed_scan`、`counts`、`mods[]`。
- 状态轮询：`GET /api/instances/:id/mods/scan`（1.5s 轮询至 `running=false`）。
- 启动扫描：`POST /api/instances/:id/mods/scan` body `{mode:"incremental"|"full"}` → `{task_id, scan_id}`。
- 单模组刷新：`POST /api/instances/:id/mods/:file/refresh` → `{task_id, scan_id}`。
- 图标：使用 `mod.icon_url`（**应为我方内容寻址路由**，本地服务）。
- 禁用/启用/删除：`POST …/disable`、`POST …/enable {force}`、`DELETE …/:file`（写规则不变，§10）。
- 每个模组行含 `disabled_reason[_label]/disabled_by/disabled_detail/disabled_at_ms` 与依赖状态；`has_completed_scan===false`
  且列表为空时显示「正在建立索引」并自动触发一次增量扫描。

---

## 7. HTTP 契约（后端实现现状）

| 方法/路径 | 期望（scanner-ui） | 后端现状 |
|---|---|---|
| `GET /api/instances/:id/mods` | 读缓存 + scan/stale 字段 | `[已实现]` 但**每次请求遍历并哈希每个 jar**、无 scan 字段、provider 字段恒为 null |
| `GET /api/instances/:id/mods/:file` | 同一行 | `[已实现]`（同上，实时扫描） |
| `POST …/mods/:file/disable` / `enable` / `DELETE` | 不变，写需 `Stopped/Crashed` | `[已实现]` |
| `POST …/mods/scan` | 启动全量/增量扫描 | `[剩余]`（`api_mods.rs` 已 import 但未挂路由） |
| `GET …/mods/scan` | 最近一次 + running + stale | `[剩余]` |
| `POST …/mods/:file/refresh` | 单文件强制刷新 | `[剩余]` |
| `GET /api/mod-assets/:key` | 内容寻址本地图标 | `[剩余]`（core 有 `get_asset/icon_route`，无 axum 路由） |
| `GET /api/instances/:id/mod-scans/:scan_id/log` | 扫描日志尾部 | `[已实现]`（`api_scan_logs.rs`） |
| `GET /api/instances/:id/events` | `log_kind=scan` 指引 | `[已实现]` |

沿用既有约定：写操作需 `Origin` + `X-MCS-Request: 1`；扫描/刷新**只读** `mods/`，故不受启停状态限制，
但与安装任务、彼此之间在同一实例锁上互斥。

---

## 8. 安装器 → 扫描器提示（`installer/staging.rs`，`[已实现]`，尚未被消费）

安装器对**它实际下载并校验过**的文件记录 `<instance>/.mcs/mod-provider-hints.json`（schema `v:1`）：
```json
{ "v":1, "generated_at_ms":0,
  "hints": { "<sha1|sha512>:<lowerhex>": {
      "provider":"curseforge|modrinth", "project_id":"…", "file_id":"…",
      "filename":"…", "path":"mods/<name>.jar", "expected":{"sha1":"…","sha512":"…"} } },
  "by_path": { "mods/<name>.jar": "<hash_kind>:<hex>" } }
```
- **定位**：这只是「检索提示 / 首选平台」，**不是来源徽标**：扫描器/富化只拿它做平台偏好，
  匹配仍以精确内容哈希为准；不记录上传者、不记录整合包来源分类。
- 只登记 top-level `mods/<name>.jar`；只接受 sha1(40)/sha512(128)；同哈希首写优先；
  哈希不一致时不猜测；`by_path` 支持「按逻辑路径查（去掉禁用后缀）」，避免再次哈希。
- **消费方**：文档字符串明确面向 `/scanner-core`、`/scanner-enrichment`，但两者**尚未接入**（§11）。

---

## 9. 配置（环境变量）

| 变量 | 默认 | 归属 |
|---|---|---|
| `MCS_MODS_SCANNER_DB` | `<state>/mods-scanner.sqlite3` | core |
| `MCS_MODS_ASSET_ROOT` | `<data_root>/mod-assets` | core / enrichment 共享 |
| `MCS_MODS_SCAN_CONCURRENCY` | 4（1..32） | core 解析并发 |
| `MCS_MODS_SCAN_GLOBAL_CONCURRENCY` | 2（1..16） | core 全局 IO 并发 |
| `MCS_MODS_ENRICH` | true | core / enrichment 开关 |
| `MCS_MODS_ASSET_MAX_KB` | 512 | core / enrichment 图标上限 |
| `MCS_MODS_ENRICH_TTL_DAYS` | 30 | enrichment 正缓存 |
| `MCS_MODS_ASSET_CACHE_DAYS` | 180 | enrichment 图标 TTL |
| `CURSE_FORGE_API_KEY` / `CURSEFORGE_API_KEY` | 无 | enrichment 密钥（仅环境变量） |

> enrichment 另有代码内默认（非环境变量）：`notfound_ttl_hours=6`、`error_backoff_secs=120`、
> `request_timeout=30s`、`max_retries=2`、`concurrency=4`、`max_redirects=3`、`max_batch=100`。这些是**本实现自选值**。

---

## 10. 安全与正确性（不可妥协）

1. 不跟随符号链接；枚举跳过符号链接/隐藏/非 jar；`:file` 参数拒绝 `/`、`\`、`..`、空、隐藏。
2. 有界读取：jar 元数据条目上限（`modmeta` 8 MiB）、图标上限（512 KiB）、scan log 上限（4 MiB）。
3. **bridge 安全**：`mcs-bridge-companion.jar` 只报告、永不修改/删除（与来源/分类学无关）。
4. 失败不误删：枚举失败或读取不稳定 → 保留原缓存；**失败扫描绝不 GC 未见文件**。
5. 网络失败保留原缓存元数据；上游 no-match 与传输错误区别对待（§4.3）。
6. 可重建缓存损坏可由全量扫描修复；审计（事件/日志）单独存放，清缓存不丢审计。
7. 密钥仅环境变量；不出现在响应/日志。
8. 列表/详情永不阻塞于网络：只服务缓存（可标 `stale`），扫描在后台任务进行。

---

## 11. 设计 vs 已实现：差距清单（务必逐条核对）

### A. 已实现且可用
- `mod_scanner.rs`：三层变更检测、全量/增量、移动/改名、generation 发布、缺失标记、刷新、stale、SQLite schema、单元测试。**已注册 `lib.rs`，`cargo check` 通过（含既有告警）。**
- `application/model.rs` + `service.rs`：`MOD_SCAN`/`MOD_REFRESH`、`log_kind::SCAN`、`record_mod_event`、`begin/append/finish_scan_log`（`O_NOFOLLOW` 安全）。
- `api_events.rs`（`log_kind` 解析）、`api_scan_logs.rs`（扫描日志路由，已挂载）。
- `api_mods.rs`：`GET /mods`、`GET /mods/:file`、`disable`/`enable`/`delete`。
- `ModsPanel.tsx`：完整 UI（列表/详情/扫描/刷新/图标/禁用/依赖/对账式字段解析）。
- `installer/staging.rs`：`mod-provider-hints.json` 记录与查询。

### B. 已写但未编译/未接线
- `mod_enrichment.rs`：未 `pub mod mod_enrichment;`，未装配。（需先注册再 `cargo check`。）

### C. 剩余实现（设计意图，尚未落地）
1. **装配**：`lib.rs` 注册 `mod_enrichment`；在 `main`/`Application` 用 `EnrichmentService` 与事件 sink 构建 `ModScanner`。
2. **扫描 HTTP 面**（`api_mods.rs`）：`POST/GET /mods/scan`、`POST /mods/:file/refresh`、
   `GET /api/mod-assets/:key`；`GET /mods` 改为**读缓存**并返回 `scanning/stale/stale_reason/last_scan/has_completed_scan`。
3. **事件+日志接线（含一处三方分歧）**：core 改用 `Application::begin/append/finish_scan_log` 写 `.mcs/scan-logs/<scan_id>.log`，
   并实现调用 `record_mod_event` 的 `ScanEventSink`。**必须先统一路径/路由**：core 当前写 `logs/scans/`，
   `EventsPanel.tsx` 尝试 `/scan-logs/:logId` 与 `/mods/scan/logs/:logId`，而后端实际只服务
   `/mod-scans/:scan_id/log`（§5.3）。在对齐前**不得宣称事件页能自动打开扫描日志**。
4. **消费安装器提示**：core/enrichment 读取 `mod-provider-hints.json`，把 `platform_hint` 传入富化（当前写死 `None`），实现「首选平台」。
5. **内嵌图标回退**：`modmeta` 抽取 jar 内嵌图标（如 fabric `icon` / forge `logoFile`），经 `store_embedded_icon` 入库，并让 `resolve_icon` 真正走内嵌分支。
6. **去掉来源分类学**：`ModEntry.source`（`platform|pack|manual`）与 pack/uploader 相关字段删除；保留禁用原因/状态与 bridge 安全。
7. **枚举状态的真实来源**：扫描器需要 `instance_scan_state.last_status` 之外的「从未扫描」信号（当前用 `has_completed_scan` 语义）在 API 层对齐。
8. **清理**：core 中遗留的调试 `eprintln!("DEBUG …")`；`file_still_matches` 死代码；`note_rename` 暴露 `pub(crate) FileState` 的可见性告警。

---

## 12. 验收要点

- 无变化时**增量扫描不读取任何 jar**（`hashed=0, parsed=0`）；全量扫描每次强制 `hash+parse`。
- 同大小不同内容、纯 `touch`、改名/移动、删除、目录枚举失败各自行为正确（core 已有单元测试覆盖）。
- 断网时扫描成功、富化留空/标 `stale`，**原缓存元数据保留**。
- 清空 `mod-assets/`、`enrichment-cache.json`、`mods-scanner.sqlite3` 后，全量扫描可重建；**事件与 `.mcs/scan-logs/` 审计仍在**。
- 事件页对 `mod_scan`/`mod_refresh` 返回 `log_kind:"scan"`，`/mod-scans/:scan_id/log` 可读回同一 `scan_id` 的日志。

---

## 13. 更新与维护约定

- 本文与 `api_mods.rs`/`mod_scanner.rs`/`mod_enrichment.rs` 的公开符号、`application/model.rs` 的常量保持同步。
- 状态标注必须随实现更新：落地后把 `[剩余]`/`[未编译]` 改为 `[已实现]`，并删除对应差距条目。
- 不复制子项目 README 全文；构建/测试命令见子项目 README。
- 发生冲突时按「用户最新确认 > 当前设计 > 原始 PDF」处理；不要把未测版本/未验证上游限额写成既成事实。
