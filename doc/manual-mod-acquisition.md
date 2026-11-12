# 受限模组：人工介入与恢复安装

## 状态与职责

安装器已有 `JobStatus::Blocked` / `BlockerDetail::AwaitingRestrictedMods` 基础类型；现在也接入对外持久化安装任务（`/api/tasks`、`/api/installations/:id`）。

- `running → blocked`：CurseForge 清单中必需文件存在平台元数据，但平台未提供下载 URL。阶段为 `awaiting_restricted_mods`，不算失败，不注册实例。
- `blocked → blocked`：逐项上传；只有服务端大小及 SHA-1 均匹配，才把相应 `manual_mods[].uploaded` 标为 `true`。错误文件不进入实例目录、不更新通过状态。
- `blocked → running`：用户补齐所有文件后显式点击“全部已补齐，继续安装”。恢复同一个任务 ID，重新建立隔离安装目录，利用 CAS 获取已下载文件，并重新校验人工上传文件。
- `running → succeeded`：完整安装及持久化注册完成后才报告成功。
- `running → failed`：真正的网络下载失败、元数据缺失、installer 非零退出、超时、无加载器入口、注册失败等仍为失败，不伪装成人工等待或成功。
- `blocked → cancelled`：用户二次确认取消，清理该任务的上传文件并释放原导入包引用。

等待时释放全局安装执行锁，其他整合包可继续安装；等待任务及原始导入包不会被常规 TTL / 容量淘汰删除。取消或结束后重新适用既有清理策略。服务重启保留 `blocked` 及已上传状态，重建原始导入包引用，不自动开始执行。运行中重启仍按现有中断失败策略处理，不伪造进程恢复。

## 待办清单

`manual_mods` 中每条记录包含平台项目/文件 ID、模组项目名称、准确文件名、官方指定版本下载链接、限制原因、SHA-1、预期大小以及上传完成标记。项目名称与 slug 通过 CurseForge `/mods` 批量查询，不从文件名推测。下载链接格式为 `https://www.curseforge.com/minecraft/mc-mods/<slug>/download/<file_id>`，如 `entityculling/download/9100266`；取不到 slug 时留空并提示刷新，不把数字项目 ID 当 slug 拼接。可选且受限的文件保留跳过警告，不阻塞必需文件安装。

## API

均使用现有在线鉴权、任务所有者隔离及 Origin / `X-MCS-Request: 1` 写保护：

- `GET /api/installations/:id`：查看等待清单及逐项状态。
- `POST /api/installations/:id/manual-mods`：全局上传入口，请求体为原始文件字节，`Content-Type: application/octet-stream`，可选 `X-File-Name`（URL 编码，仅用于展示）。不传模组 ID/目标路径；后端按 SHA-1 与大小自动匹配待办项，返回 `{ task, upload: { status, matched_file_ids, message } }`。状态区分 `accepted`、`already_uploaded`、`unmatched`；未匹配不写盘、不更新清单。
- `POST /api/installations/:id/manual-mods/sync-modrinth`：返回 **202** 和任务快照，后台逐个按待补齐文件的 SHA-1 查询 Modrinth `/version_file/<sha1>?algorithm=sha1`；匹配原始大小与哈希后只从官方 CDN 下载，有界读取并二次校验。每个文件独立通过校验后立即提交到任务私有缓存，复用上传配额和任务锁，不等全部文件结束才保存。未收录或异常写入该项 `modrinth_hint`，仍保留官方手动下载路径。
- 同步期间任务仍为 `blocked`，持久化 `modrinth_sync: { running, completed, total }`，通过既有任务流/轮询显示进度。重复同步、同步未结束时恢复安装返回 **409**；允许同时人工上传，后台逐项合并最新状态，不覆盖中途上传成功的结果。任务日志实时记录每个文件的查询、元数据匹配、下载进度、大小/SHA-1 校验和保存结果。
- 后端重启会清除已中断的 `running` 标记并写入中断日志；已验证文件和平台关联保留，用户可再次同步剩余文件。
- 全局按钮一次选择多个文件后逐文件提交，便于保留已通过文件、逐项报告错误；部分文件错误不会丢弃本批其它已通过文件。
- `POST /api/installations/:id/manual-mods/refresh`：刷新官方项目名称和 slug，更新下载链接，不改变原始文件 ID、大小、哈希及上传状态。旧任务中的数字项目链接可通过此接口更新。
- 兼容保留 `POST /api/installations/:id/manual-mods/:file_id` 的指定槽位校验接口，但界面不再使用。
- `POST /api/installations/:id/resume`：仅允许所有必需文件均通过校验且当前任务确实在等待。安装执行锁忙时返回 409，可稍后重试。
- `DELETE /api/installations/:id`：只取消处于人工等待的空闲安装任务；不删除/停止已注册实例。

全局接口对可解析但不匹配的文件返回 `upload.status=unmatched`（HTTP 200，便于逐文件汇总）；指定槽位接口校验不通过返回 422。不属于本任务的文件 ID 或其它用户任务返回 404；非等待态写入/提前恢复返回 409。

## 存储与校验

数据位于服务数据根下：

```text
imports/<安装任务 ID>/
  job.json
  installer/manual-mods/<平台文件 ID>.jar
  installer/manual-mods/<平台文件 ID>.modrinth.json  # 同步取得的精确项目/版本/哈希/运行侧
```

目录私有、文件 0600；先写临时文件并同步，再原子改名，再提交任务快照。上传不直接触碰任何已注册实例的 `mods/`。恢复安装时，校验通过的文件才进入新的隔离沙箱，并与其它文件一起原子交付。即使磁盘文件被外部移除或篡改，恢复时也会再次进入等待，而不是盲信 `uploaded` 标记。

缺少有效平台 SHA-1 的文件拒绝接纳，不能只靠文件名通过校验。任务条目最多 1024 个。文件/存储限制通过 Config Store 的 `installer` 命名空间配置，单位均为 **MB**（1 MB = 1024 × 1024 字节），例如单文件上限可设置为 `100 MB`：

| 配置键 | 默认值 | 用途 |
|---|---:|---|
| `manual_mod_file_limit_mb` | 128 MB | 人工上传与 Modrinth 同步单文件 |
| `manual_mod_task_limit_mb` | 2048 MB | 单个人工介入任务声明的文件总量 |
| `import_archive_limit_mb` | 2048 MB | 上传/远程获取的整合包归档 |
| `retained_import_limit_mb` | 8192 MB | 原始导入包与人工上传文件共享缓存总量 |
| `modrinth_metadata_limit_mb` | 1 MB | Modrinth 精确文件查询响应 |

新请求即时读取配置；人工上传在分配完整请求体之前即执行有界读取，同步下载也在查询/读取文件前检查限额。进行中的请求不承诺追随配置变更。

## 桌面界面

安装向导和任务详情共用 `ManualModsPanel`：清晰区分「待处理项」（默认展开）与「已处理项」（默认折叠，已通过校验）。顶部包含「从 Modrinth 同步」按钮、「刷新下载链接」以及全局「上传模组（可多选）」按钮。同步成功的项目自动移动到已处理项；未收录或同步异常在对应待处理项内清晰提示原因，保留官方下载直链。一次选择多个文件后自动提交、匹配并展示本批结果（通过/未接纳及原因）；重复文件会重新验证且不重复计数。未补齐前禁用继续按钮。无需一直打开向导，可以在任务列表中重新打开详情继续。

旧版已失败任务不会被自动改写为等待任务：若缺少可恢复请求等信息，需要重新提交安装，不伪造旧任务的可恢复性。

## 安装时跨平台运行侧补查

CurseForge 不提供完整的客户端/服务端运行侧信息，且 Jar 自身可能错误声明 `environment: "*"`。安装器在隔离 staging 内按精确文件哈希批量查询 Modrinth 与 CurseForge，保存每个成功取得的平台关联及详情；已知原平台不会被另一个平台覆盖。Modrinth 精确版本的 `environment` 优先于项目级 `server_side`；明确 client-only 的文件保留为 `.client-only-disabled`，之后继续既有依赖剪除。未知/网络错误不会按文件名猜测，也不会直接删除文件。

受限文件通过 Modrinth 同步取得的精确项目/版本/运行侧另存私有 sidecar。恢复安装重新验证原始 CurseForge 要求及 sidecar 的 SHA-1/大小，再带入两个平台的关联；即使此时网络不可用，已取得的运行侧也不会丢失。模组列表与信息窗口显示全部已关联的平台标签。

已只读核查 Homestead 的 Colorwheel Patcher `1.0.5+mc1.20.1`：SHA-1 `7476a6e3670e3490a43e343c3be77752e86337c5`，CurseForge 项目/文件 `1285475/7924939`，Modrinth 项目/版本 `KPsw5jDu/Y2YtN7G7`。Jar 声明 `*`，但 Modrinth 该版本明确为 `client_only`，项目 `server_side=unsupported`；已有启动日志在该模组入口加载 `ClientLifecycleEvents` 时抛出 SERVER 环境错误。这是运行侧信息缺失，不是 Fabric 版本被认成 Forge。本次没有修改或启动现有实例；新的过滤逻辑应用于后续安装/恢复的隔离目录。

## 验证

- 后端回归覆盖：哈希/大小拒绝、非清单文件、跨用户访问、上传后重启恢复、原始包保留、逐项独立状态、未补齐禁止恢复、取消清理、恢复后真实错误仍为失败。
- 新增回归覆盖：异步 202、防重复/恢复互斥、逐项日志、部分成功独立保存、错误 SHA-1 不接纳、同步关联跨任务恢复、Config Store MB 请求体限额、客户端元数据覆盖 Jar `*`、双平台关联保留、错误 sidecar 哈希拒绝。
- 安装器测试覆盖：缺少文件进入等待、错误文件不能恢复、正确文件进入最终实例、加载器版本保持。
- 早期逐项上传界面曾用 Chrome 桌面测试夹具验收。最终改为全局多文件上传后的真实端到端测试按用户要求交由用户执行；本轮保证基础单元、接口测试与前端类型/构建检查，不将旧截图当作新版交互的验收证据。
