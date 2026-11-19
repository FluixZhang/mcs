# 实例操作与事件：验收结果

## 最终工作树复验

父代理在所有实现代理停止修改后独立复验：

| 项目 | 结果 |
| --- | --- |
| 后端隔离库测试 | 1005 passed、0 failed、6 ignored、4 filtered；151.80s |
| Bridge 默认路径敏感测试单独清除环境变量 | 1 passed、0 failed |
| 后端合计实际执行 | **1006 passed、0 failed** |
| 前端 `npm run test:unit` | **26 passed、0 failed** |
| 前端 `npx tsc --noEmit` | 通过 |
| 前端 `npm run build` | 通过；仍有主 bundle 大于 500 kB 的体积警告 |
| `git diff --check` | 通过 |
| 隔离测试服务残留容器 | 无 |

后端测试运行于 `/data/srv/mcs-operation-tests/compose.yml` 定义的临时测试容器，不挂载生产实例，不发布端口，网络隔离。使用最终编译并 strip 的 `/tests/mod-round2-tests`。原始全量证据保存在该服务的 `test-data/takeover-accepted-full.log` 与 `test-data/takeover-accepted-bridge-default.log`；父代理复验结果同时保留在执行会话中。

## 明确未执行的范围

全量库测试排除了以下三个需要外网 provider 的测试：

- `api_modpack::api_modpack_tests::test_mc_versions_endpoint`
- `api_modpack::api_modpack_tests::test_modrinth_search_all_conditions_and_sorting`
- `api_modpack::api_modpack_tests::test_modpack_versions_and_changelog_endpoints`

第四个 filtered 测试 `bridge::ipc::tests::from_store_resolves_runtime_root_from_env_and_rejects_relative` 已单独取消 Compose 注入的 `MCS_BRIDGE_RUNTIME_ROOT` 后通过，因此不计为未验证。

六项既有 ignored 诊断/审计未启用。未执行浏览器 E2E、生产部署或真实实例操作验收；前端结果是单元测试、类型检查和构建结果，不能替代上线后的浏览器体验验收。

## 已纳入自动测试的关键边界

- 运行生命周期同事务关联，一次运行一条操作，不从时间或 PID 猜测关联。
- 统一三态、结果分离、游标、精确活动数量、实例与 owner 隔离。
- 活动统计超过 500 条仍准确，默认排除运行实例。
- 社区批次和本地上传各自贯穿检查、确认与提交；精确 source ID 关联子任务。
- 阻断与取消能力使用原执行器；取消等待写者排空，保留部分发布事实。
- 重启不恢复过期授权；未知 publication 保持 blocked，已知不可续跑短操作显示结果待核实。
- Native 与短模组日志必须独占创建成功后才声明 owned；同 ID 碰撞不得追加或删除原文件。
- 短操作与批量模组结果保留 changed/failed/skipped，提交后警告不误报为未提交。
- Bridge 精确关联专属日志和事件；删除历史不删除已安装 Bridge、receipt、CAS 或 artifact。
- 终态 DELETE 精确清理日志及 batch/local staging，保留正式安装文件、其他 staging、源历史与 journal。
- 符号链接清理失败保留记录，修复后可重试；tombstone 防止迟到写入复活记录。
- 创建实例成功后归档安装结果；未确认注册不借用同名实例，不伪造关联。
- 删除实例不创建统一操作记录。
- 前端能力 URL/方法/请求体、批次和本地任务续办分类、中文结果、列表合并与阻断优先排序的纯函数契约。

## 保留的产品边界

- 注册前的创建/整合包安装继续使用原 actor-owned 全局任务抽屉，尚未变成未绑定的长期 Operation 历史。
- 不可靠的旧事件保留历史事件入口，不强行归组。
- 独立诊断前置同步通过 `depends_on` 关联，安装自有扫描归入安装操作。
- 删除记录不等于撤销业务操作。未知提交结果不允许自动重试或凭 GET 生成恢复权限。

实现说明见 [instance-operations.md](instance-operations.md)，API 与细分测试证据见 `mcs-backend/OPERATIONS.md`。
