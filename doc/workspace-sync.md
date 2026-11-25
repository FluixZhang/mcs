# 工作区实时同步

首页、实例选择器和操作角标共享一份工作区快照。`GET /api/workspace/snapshot[?instance_id=...]` 用于首屏、手动刷新和断线补读；`/api/workspace/stream` 是相同查询参数的同源 WebSocket。连接或重连都会收到完整快照，不使用操作的插入序号作为变更游标。前端以完整帧替换旧视图，而非自行增减计数。

- `instances` 与实例列表使用同一展示结构。`selected_instance_id` 是实际返回详情的实例，选中项不存在时服务端可选择首个实例；无实例时为空。
- `global_activity` / `instance_activity` 是当前用户可见且排除 `run` 的精确计数，不能从分页或首页预览推断；`recent_operations` 是有限的最近历史和需要关注的记录，不是完整历史。`lifecycle_operation` 单列当前关停/重启操作，不依赖预览窗口。后端写接口仍负责最终权限和冲突判断。
- 服务端把持久化行放在同一 SQLite 读事务中读取，不为每次订阅读取触发生命周期核对。相同用户和选择的订阅可共享快照。状态变化时推完整帧；空闲使用协议级心跳，不持续推相同 JSON。会话、同源限制同样适用于 WS。
- 这不是任务、指标或日志的通用总线。安装任务使用 `/api/tasks/stream`，操作历史分页、文件内容、运行指标等保留独立接口。运行中首页的指标按需采样。

## 线上验收

`test-scripts/workspace-live-smoke.cjs` 通过已部署站点运行独立的无头浏览器，记录首页 60 秒 GET 请求和 WS 快照。需要 `MCS_URL`、`MCS_TEST_INSTANCE` 和测试账户的 `MCS_TEST_USERNAME`、`MCS_TEST_PASSWORD`；可设置 `PLAYWRIGHT_PATH`、`CHROMIUM_EXECUTABLE_PATH`。默认只读。设置 `MCS_TEST_LIFECYCLE=1` 后，会检查没有其他实例在运行、通过另外的页面启动选中的已停测试实例、观察首页是否跟随更新，最后请求关停并验证状态。切勿在生产游戏实例上启用此选项。
