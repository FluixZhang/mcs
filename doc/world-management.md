# 世界管理

入口：实例工作台 → 世界管理。地图采用 squaremap；区块索引和编辑器直接读磁盘存档。

## 状态与地图来源

`GET /api/instances/:id/world/status` 按需组合实例状态、Fabric / NeoForge 模组目录中的安装证据、维度目录及已发布数据。**已安装、已启动、可浏览是三个独立事实。** `squaremap_running` 采用三值：确有当前运行的 Bridge `squaremap` 精确命令补全为 `true`，正常停服、已崩溃且不在恢复中为 `false`，其他情况为 `null`。不执行任何控制台命令，不因 Bridge 离线而报告“未启动”。`runtime_evidence` 为 `bridge_command`、`recent_publication`、`stale` 或 `unknown`；发布时间只能说明本次运行期间有产物，不能作为心跳。`data_ready` 独立检查已发布投影和瓦片。维度可有存档而无地图，也可以只有地图发布而无法唯一关联存档。

正式页面不请求 squaremap 内置 HTTP。MCS 只从实例默认 `squaremap/web/tiles/` 读取允许的 PNG、全局和每世界 settings、players 及 markers JSON；不托管该模组的 HTML/JS，不请求远程皮肤或执行地标中的 HTML。新实例写入 `squaremap/config.yml` 时先设置 `settings.internal-webserver.enabled: false`。Fabric 26.3 的存档在 `world/dimensions/<namespace>/<path>/`，包括目前只有 `data/`、还没有 Region 的维度。

## 从地图添加 squaremap

引导安装只针对当前实例的 Fabric / NeoForge 环境。`GET /api/instances/:id/mods/squaremap-release` 查询固定 Modrinth 项目 `PFb7ZqK6`，只推荐同时匹配 MC 版本和加载器的稳定发布。没有匹配版本和平台查询失败分开处理；不跨加载器回退，不在查询时下载文件或创建安装批次。依赖、文件下载和最终写入仍走[添加模组流程](mod-install-selection.md)，不因从地图进入而自动重启实例。

在世界管理工具栏点击「启用地形底图…」进入现有添加模组面板。关闭面板返回原维度。没有稳定兼容版本时保留地图工作区和文件入口；查询失败可以重试，不会创建批次。没有地形发布、但有关联存档时默认显示区块分布。

从这个入口安装 squaremap 时，最后一次确认同时包含地图配置。实例内 `squaremap/config.yml` 不存在则创建；存在则仅将 `settings.debug-mode`、`settings.update-checker` 和 `settings.internal-webserver.enabled` 设为 `false`。已符合的配置不重写。移除 squaremap、取消安装或从普通模组目录安装，均不应用这组设置。

## 区块与 NBT

平移、缩放、回出生点或选择维度后按视口读取瓦片。显示方块/区块坐标和分级网格；选中区块后显示 Region、槽位和磁盘时间戳。这些信息来自磁盘记录，不代表区块当前已加载。没有安装后台定时全盘扫描器。

实例正在运行且 Bridge 确认 squaremap 已生效时，区块详情的「重新渲染区块」可请求更新底图。确认后，服务端向 Bridge 发送所选维度的 `squaremap radiusrender` 命令，范围固定为 `2`，中心方块为 `(区块 X × 16 + 8, 区块 Z × 16 + 8)`。弹窗展示命令回执；命令已处理不表示异步渲染已经完成。

地图把两个层次分开：squaremap 瓦片是地形底图，有底图时默认关闭的「区块分布」则按磁盘 Region 位置表标出每个 16×16 区块。即便一张 PNG 内既有已保存区块又有空槽，两者也要能分辨；PNG 的透明像素不表示该区块没有存档。整个 Region 不存在与 Region 内没有分配槽位，都表示对应区块没有磁盘记录。区块索引正在检查、无法读取、没有可关联的存档或视野太大而未检查时，不能推断区块不存在。关闭「区块分布」可看原始 squaremap 地形。此图层不代表服务器当前加载的区块，也不预读 NBT 负载。

`/world/region?dimension=…&rx=…&rz=…` 由后端解析维度到已授权路径，产生 Region revision。`/world/occupancy` 返回 1024 个槽位的 `present` / `invalid` 两个位图。点 NBT 按钮才读取选中槽位的负载；地图对话框与文件浏览使用同一个有分页的编辑器，不会触发 JVM 加载区块。

区块详情的三个入口分别定位同一维度下 `region/`（地形）、`poi/`（兴趣点）、`entities/`（实体）的 `r.<rx>.<rz>.mca`。三者槽位编号相同，但文件、索引和版本独立；地形不存在并不表示另外两项不存在。点击关联入口按需解析 `storage=poi` 或 `storage=entities`，直接查看目标槽位。对话框标题包含目录、区域文件名和槽位。目标文件缺失、槽位为空或数据不可读时会在弹窗说明，不创建文件或记录。编辑沿用下述世界数据写入条件。

## 编辑世界数据

- **其他数据管理**：地图右上角切换，目录树固定在实例 `world/`，仅导航和选取文件，不提供上传、复制、粘贴、重命名或删除。文本可编辑，图片可预览，NBT 支持按原标签类型修改已有值。
- **实例文件管理**：即使停服，通用文件接口也不能修改 `world/`。其他允许写入的目录可以使用同一 NBT 编辑器。没有通过为 `world` 取消全局保护来实现例外。
- **写入条件**：仅已停止且没有待恢复操作的实例可保存。服务端在生命周期锁内重新核对状态、路径和版本；过期的快照或已变更的文件须重新读取。重要世界仍应预先做完整备份。
- **写入确认**：所有 NBT 修改在提交前显示操作摘要；世界存档额外显示高危警告。选「返回编辑」保留草稿、不写磁盘，只有「确认执行」才会提交。仅选取复制或剪切节点不写文件，实际粘贴时才确认。
- **节点操作**：右键节点（键盘可用 Shift+F10）打开操作菜单。可改值、改名、更换类型、新增子节点、在同级前后插入、删除子树，以及在当前 NBT 快照内复制或剪切并粘贴节点。操作作用于选中的标签，不是磁盘文件或整个 Region。
- **格式约束**：Compound 的子节点有名称，新增或改名不能产生重名。List 元素必须同类型；ByteArray、IntArray 和 LongArray 的元素类型固定。列表或数组元素用下标表示，不能改名；不能删除根 Compound，也不能把容器移动到其子节点。提交后旧快照不能用于下一次粘贴。Region 编辑仅限受支持的内置负载，不重排其他区块。不支持的编码、超预算或不能安全写回的文件拒绝保存。

## 验收和回退

- 已发布 `mcs:world-management-26-3`；回退镜像 `mcs:pre-world-management-26-3`。发布前一致性 SQLite 快照 `/data/srv/mcs/data/backups/pre-world-management.PEjUDwCe/mcs.sqlite3`。最终真实浏览器和托管启停验收目录 `http-smoke.iwgV20sg`；生产容器已验证健康、匿名 API 401、WorldPanel 资源逐字节一致。
- 真实样本：`/data/srv/mcs/data/verification/world-map/`。`fabric-26-3.*` 下有同源读样本、区块覆盖和 SHA-256 对账；`http-smoke.*` 为隔离的真实 HTTP/浏览器验收输出。`test-scripts/world-map-live-smoke.sh` 必须在仅 loopback 的独立网络/PID 命名空间内以普通用户运行，只对临时注册实例和复制的数据使用测试认证。可选 `WORLD_MAP_TEST_RUN=1` 运行真实启动/只读探针/停服流程。
- Fabric 26.3 安装入口是 `mods/squaremap-fabric-mc26.3-1.4.4.jar`，新增 Fabric API `0.166.2+26.3`。安装前备份在 `/data/srv/mcs/data/backups/squaremap-fabric-26-3-20261120T020238Z.qKzMSSco/`。只有静态瓦片和允许的 JSON 从**同一世界**验证过的离线渲染发布，不导回渲染副本的世界存档。停服后仍可查看主世界；这不表示 JVM 在线。
- 回退工作台仅需在所有实例安全停服后切回之前的 MCS 镜像并用 `/data/srv/mcs/docker-compose.yml` 重建。此功能无数据库迁移。移除模组是独立操作，只在停服时进行；不要为移除工作台而恢复/覆盖整个世界。保留之前的 Demo 和原有网关鉴权，无新增端口。
