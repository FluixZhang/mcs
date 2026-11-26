# 服务端基础缓存与 Fabric 安装回退

系统管理 → **服务端基础缓存** 用于浏览按 SHA-256 去重的服务端基础文件；它与「数据管理」下的模组/整合包下载缓存不是同一存储。列表中的字节是唯一对象的逻辑大小，引用数指已索引的验证 seed 路径与受管实例实际使用的基础文件引用总数，不是下载次数。

- 普通实例和整合包安装从 Mojang 元数据取得原版服务端的 SHA-1 和大小，优先从全局基础缓存生成私有副本；未命中时校验下载并尝试写回。不会按文件名或相似游戏版本猜测可用构件。
- Fabric 首选 Meta 的现成 server launcher。只有官方能力拒绝（不支持 unattended server install）才运行完整安装器，沿用用户指定的游戏和 Loader 版本。安装器 JAR 按官方 SHA-256 验证，可以从基础缓存复用。坐标不存在、超时、限流不代表应该切换安装方式。
- 能生成启动器只证明安装完成，不等于该 Loader、游戏和模组组合可以开服，也不表示 Bridge 验证通过。安装不接受额外 EULA，不自动启动游戏。
- 验证专用的快照、运行日志和兼容结论仍归 Bridge；只有可复用的构件池及其索引升级为全局服务。缓存不用于代替备份。

## 存储与升级

相对于 `MCS_DATA_PATH`：

| 路径 | 用途 |
|---|---|
| `server-foundation/library-cache/` | 只读、内容寻址的基础对象 |
| `server-foundation/library-index/` | 派生的 SQLite 索引 |
| `bridge-validation/seeds/` | 已发布验证快照，不作为可写实例 |
| `cache/cas/` | 独立的普通下载缓存 |

升级时在现有 writer lock 下将 `bridge-validation` 下的 `library-cache`、`library-index` 分别原地改名到 `server-foundation`。迁移整个索引目录而非复制打开的 SQLite 文件，保留已有对象的 inode 和 seed 的硬链接。如果同一个目录名在新旧位置都存在，停止排查，不要覆盖或合并。旧版本回滚须先停止 MCS，再将已迁移的两个目录原样移回空缺的旧路径，最后用旧镜像启动。

清空需要管理员确认。清空的是缓存名字和索引记录，不删除实例、验证 seed 或模组包；seed 仍持有硬链接时实际释放的磁盘空间会小于显示的逻辑大小。活动写入冲突时稍后重试。请通过管理页面操作，不要在线手工删除 SQLite 文件或修改缓存对象。

两个目录的移动各自可恢复；中途退出后，重启时只移动仍位于旧位置的目录。升级前应停掉所有旧服务和离线写入程序，保留常规备份。遇到跨文件系统、重定向、不可信权限或目录冲突时，不会退回复制、覆盖或合并。初始化失败会记录错误，管理 API 返回 503 而不是空清单；停写后核对新旧目录和挂载，再修复并重启。

## 系统 API

- `GET /api/system/foundation-cache?offset=0&limit=50&q=...`：需要已认证的管理会话；`limit` 为 1–200，`q` 为可选的全库搜索关键字（按名称/路径/SHA-256/SHA-1/实例 ID 模糊匹配）。返回 `object_count`、`matched_count`、`total_bytes`、`reference_count`、`indexed_at_ms`、`offset`、`limit` 及 `entries`（按 SHA-256 排序）。每项包括 `sha256`、`sha1`、`size`、`reference_count` 和可空的 `example_path`；后者优先取验证 seed 路径，其次取缓存对象记录的展示标签（如 `vanilla/1.21.1/server.jar`、`fabric/installer/...`）或实例相对路径，不提供文件读取接口。
- `POST /api/system/foundation-cache/clear`：需要同源写入请求头和 JSON `{"confirm":true}`，不接受要删除的路径。成功返回 `removed_objects`、`removed_bytes`；`409` 表示写锁正被占用，`503` 表示缓存尚未就绪或不可用。
