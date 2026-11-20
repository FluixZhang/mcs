# 世界管理（只读，Fabric 26.3 首版）

入口：实例工作台 → 世界管理，在模组管理之前。使用实例本来的鉴权和目录授权；本功能没有上传、编辑、删除、安装/配置按钮或世界写 API。独立 `/demo-map/` 不参与正式工作台的数据链路。UI 在无法识别稳定版或低于 1.20 时提示，不把未验证的加载器标为已验证。

## 状态与地图来源

`GET /api/instances/:id/world/status` 按需组合实例状态、已启用 Fabric JAR 中的 `fabric.mod.json`、维度目录及已发布数据。**已安装、已启动、可浏览是三个独立事实。** `squaremap_running` 采用三值：确有当前运行的 Bridge `squaremap` 精确命令补全为 `true`，正常停服、已崩溃且不在恢复中为 `false`，其他情况为 `null`。不执行任何控制台命令，不因 Bridge 离线而报告“未启动”。`runtime_evidence` 为 `bridge_command`、`recent_publication`、`stale` 或 `unknown`；发布时间只能说明本次运行期间有产物，不能作为心跳。`data_ready` 独立检查已发布投影和瓦片。维度可有存档而无地图，也可以只有地图发布而无法唯一关联存档。

正式页面不请求 squaremap 内置 HTTP。MCS 只从实例默认 `squaremap/web/tiles/` 读取允许的 PNG、全局和每世界 settings、players 及 markers JSON；不托管该模组的 HTML/JS，不请求远程皮肤或执行地标中的 HTML。新实例写入 `squaremap/config.yml` 时先设置 `settings.internal-webserver.enabled: false`。Fabric 26.3 的存档在 `world/dimensions/<namespace>/<path>/`，包括目前只有 `data/`、还没有 Region 的维度。

## 区块与 NBT

平移、缩放、回出生点或选择维度后按视口读取瓦片。显示方块/区块坐标和分级网格；选中区块后显示 Region、槽位和磁盘时间戳。这些信息来自磁盘记录，不代表区块当前已加载。没有安装后台定时全盘扫描器。

`/world/region?dimension=…&rx=…&rz=…` 由后端解析维度到已授权路径，产生 Region revision。`/world/occupancy` 返回 1024 个槽位的 `present` / `invalid` 两个十六进制位图。点「查看 NBT」才加载选中槽的负载，在标准 `WorkspaceDialog` 使用实例文件管理的 `NbtPreview`；解析上限和 revision/snapshot 过期处理完全一致。此版只展示磁盘 NBT，不会触发 Minecraft 加载区块或通过 JVM 生成快照。玩家和地标以实际发布数据为准，不另建最后下线位置数据库。

## 验收和回退

- 已发布 `mcs:world-management-26-3`；回退镜像 `mcs:pre-world-management-26-3`。发布前一致性 SQLite 快照 `/data/srv/mcs/data/backups/pre-world-management.PEjUDwCe/mcs.sqlite3`。最终真实浏览器和托管启停验收目录 `http-smoke.iwgV20sg`；生产容器已验证健康、匿名 API 401、WorldPanel 资源逐字节一致。
- 真实样本：`/data/srv/mcs/data/verification/world-map/`。`fabric-26-3.*` 下有同源读样本、区块覆盖和 SHA-256 对账；`http-smoke.*` 为隔离的真实 HTTP/浏览器验收输出。`test-scripts/world-map-live-smoke.sh` 必须在仅 loopback 的独立网络/PID 命名空间内以普通用户运行，只对临时注册实例和复制的数据使用测试认证。可选 `WORLD_MAP_TEST_RUN=1` 运行真实启动/只读探针/停服流程。
- Fabric 26.3 安装入口是 `mods/squaremap-fabric-mc26.3-1.4.4.jar`，新增 Fabric API `0.166.2+26.3`。安装前备份在 `/data/srv/mcs/data/backups/squaremap-fabric-26-3-20261120T020238Z.qKzMSSco/`。只有静态瓦片和允许的 JSON 从**同一世界**验证过的离线渲染发布，不导回渲染副本的世界存档。停服后仍可查看主世界；这不表示 JVM 在线。
- 回退工作台仅需在所有实例安全停服后切回之前的 MCS 镜像并用 `/data/srv/mcs/docker-compose.yml` 重建。此功能无数据库迁移。移除模组是独立操作，只在停服时进行；不要为移除工作台而恢复/覆盖整个世界。保留之前的 Demo 和原有网关鉴权，无新增端口。
