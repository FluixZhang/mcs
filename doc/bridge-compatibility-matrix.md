# 如何验证 MC 1.20–26.x 的 Bridge 兼容性

这里的兼容单位是 **MC 正式版 + loader 种类及完整版本 + Java 主版本 + Bridge JAR SHA-256**。服务端能启动、后端能选包、IPC 能握手、所有功能都正常，是四个不同的结论。

| Loader | `mc-bridge` 子模块中的制品与实测记录 |
|---|---|
| Fabric | `mc-bridge/bridge-fabric/AUDIT-PROFILES.md`（三个 Java 分包、loader 上下界及各 MC 真服结果） |
| Forge | `mc-bridge/bridge-forge-srg/README.md`、`mc-bridge/bridge-forge-modern/README.md`、`mc-bridge/bridge-forge-26-runtime/README.md` |
| NeoForge | `mc-bridge/bridge-neoforge-1.20.1/README.md`、`mc-bridge/bridge-neoforge-chat/README.md`、`mc-bridge/bridge-neoforge-runtime/README.md` |

## 通配符加载与实测准入分离（0.3.1+ 策略）

模组内的运行时版本约束与面板的安装准入分离：**模组可以被加载器尝试加载，但面板只为实际验证通过的精确目标安装。** `*` 不代表验证过全部版本：

| 模组格式 | 模组内的运行时版本要求 |
| --- | --- |
| Fabric | `fabricloader`、`minecraft`、`java` 均为 `"*"` |
| Forge / NeoForge（TOML） | `loaderVersion`、Loader 与 Minecraft 的 `versionRange` 使用无缺口的 Maven 区间并集 `"(,1),[1,)"`（避免部分加载器 Maven 解析器拒绝 `"(,)"`） |
| 旧 Forge 1.7.10 / 1.12.2 | 使用 `(,1),[1,)`，不限制具体版本 |

构建和复验说明见 `mc-bridge/release/README.md` 与 [tools/bridge-wildcard-release.md](../tools/bridge-wildcard-release.md)。只有最终 JAR 的 SHA-256、目标组合与当前能力检查修订相符且所有必需检查均通过时，才构成安装依据；无法准备服务端依赖属于「未测试」，而非不兼容结论。

### 本次验收（2026-11-21，正式版 1.20 至 26.3）

| Loader | 上游有候选的 MC 正式版 | 至少一个可选包的 MC 正式版 | 可选的精确 MC/loader 组合 |
|---|---:|---:|---:|
| Fabric | 24 | 24 | 590 |
| Forge | 22 | 22 | 32 |
| NeoForge | 23 | 23 | 404 |

`--require-each` 通过：69 个有上游候选的 MC/loader 行均有制品。另 3 行是 MC 1.20 的 NeoForge、1.20.5 和 1.21.2 的 Forge；对应官方目录没有可统计的发行版。此次扫描 6,484 个候选组合，使用已编译的检查器约 21 秒，不含下载目录和构建时间；六份统一真服报告均匹配到最终选包的哈希。

这些数字不是全功能实测次数。Forge 的 32 个精确组合都有玩家实测；例如 1.21.9 只接纳正常关闭的 59.0.4，不接纳退出挂起的 59.0.5。Fabric 的三个 Java 分包在全 24 个 MC 版本上做过真服测试，但其中有无玩家的基础测试。NeoForge 同时有精确包和范围包；例如 1.20.2 的 0.1.19 虽能构建却在握手前崩溃，修复后的 0.1.20 已在 20.2.86、20.2.93 两端通过，不能据此声称中间每个版本、每种事件或第三方模组组合都已实测。

## 按 MC 选择 Forge bridge（0.1.20 范围包）

Project Infinity 的启动参数是 `1.20.1 / Forge 47.4.28`。旧包的 `mods.toml` 写的是 `[47.3.0]`（恰好等于），而不是 `[47.3.0,)`（至少）。不需要为这个报错降级整合包。新包仍限定精确 MC 和 Java，只把 **Forge** 改成有上下界的闭区间。以下是对上面 24 个正式版的逐行判断；不同 MC 即使 Forge 主版本相同，也不要交换 JAR。

把新 JAR 加入临时制品库、重跑同一份上游目录后，Forge 可选组合由 **32/796 增至 412/796**，涉及 12 个 MC 版本的范围包。Fabric（590/3,768）与 NeoForge（404/1,920）不变。这个增量是选包覆盖面，不是新增 380 次真服测试。

| MC | Forge 区间或保留的精确点 | 判断 |
|---|---|---|
| 1.20 | 46.0.14 | 46.0.1 测试服离线安装时缺少 Mojang 映射，未完成验证，保留精确包 |
| **1.20.1** | **47.3.0–47.4.28** | 同一 JAR 在 47.3.0、47.4.0、47.4.28 都通过了带玩家的真服测试 |
| 1.20.2 | 48.1.0 | 48.0.0 同样未完成测试服安装，保留精确包，不判为 ABI 不兼容 |
| 1.20.3 | 49.0.1–49.0.2 | 不与 1.20.4 共包 |
| 1.20.4 | 49.0.3–49.2.13 | 同 MC 的 SRG 范围包，不与 1.20.3 共包 |
| 1.20.5、1.21.2 | — | 目录无 Forge 正式版候选 |
| 1.20.6 | 50.1.0–50.2.15 | Java 21 范围包 |
| 1.21 | 51.0.33 | 保留精确包 |
| 1.21.1 | 52.0.0–52.1.20 | Java 21 范围包 |
| 1.21.3、1.21.4、1.21.5 | 分别为 53.1.16、54.1.22、55.1.18 | 各自保留精确包 |
| 1.21.6、1.21.7 | 分别为 56.0.9、57.0.3 | 各自保留精确包 |
| 1.21.8 | 58.0.0–58.1.26 | Java 21 范围包 |
| 1.21.9 | 59.0.4 | 59.0.5 有退出挂起记录，不放宽 |
| 1.21.10 | 60.1.18 | 保留精确包 |
| 1.21.11 | 61.0.0–61.2.4 | Java 21 范围包 |
| 26.1、26.1.1 | 分别为 62.0.0–62.0.9、63.0.0–63.0.2 | Java 25，每个 MC 一个包 |
| 26.1.2、26.2、26.3 | 分别为 64.0.0–64.1.6、65.0.0–65.1.6、66.0.0–66.1.9 | Java 25，每个 MC 一个包 |

保留精确点表示没有把同一 JAR 的行为验证到另一端，不代表相邻版本一定不能用。旧版 1.7.10、1.12.2 不在这次 24 行扫描内；各自的 Java 8 制品本来就有范围（10.13.0.1150–10.13.4.1614、14.23.5.2768–14.23.5.2864），保持不动。

Fabric 也不是单点包：MC 1.20–1.20.4 的 loader 范围是 0.14.21–0.20.1，1.20.5–1.21.11 是 0.16.14–0.20.1，26.x 是 0.18.4–0.20.1。NeoForge 的 1.20.2、1.20.4、1.20.6、1.21.1 已有范围；其余行保留既有精确包或无候选。不同 JAR 各通过一次，不能算同一个 JAR 的两端测试。

新包与历史精确包分开发行。构建方法及各范围的证据见 `mc-bridge/bridge-forge-ranges/`。区间内未经真服抽测的点只表示允许选用，不能当作逐版实测。测试没有加载 Project Infinity 的其它模组，也没有改实例。

## 先快速筛选：不启动游戏

从 MCS 仓库根目录执行（Python 3、curl、Rust，以及已经构建的 JAR 和对应的 `manifest.json`）：

```bash
mkdir -p .test-data/compat
python3 tools/bridge-release-catalog.py > .test-data/compat/catalog.new.json && \
  mv .test-data/compat/catalog{.new,}.json
# 在干净的构建输出上运行；覆盖普通模块、Fabric 的 Java 分包，以及按 loader 构建的模块。
shopt -s nullglob
manifests=(mc-bridge/bridge-*/build/libs/manifest.json
           mc-bridge/bridge-fabric/build/libs/java*/manifest.json
           mc-bridge/bridge-*/build/*/libs/manifest.json)
cargo run --locked --manifest-path mcs-backend/Cargo.toml --example bridge_matrix -- \
  .test-data/compat/catalog.json --require-each --parity-dir mc-bridge/tests/parity-evidence-ranges \
  "${manifests[@]}" > .test-data/compat/selection.json
```

第一步按 Mojang 正式版取 Fabric Meta、Forge Maven、NeoForge Maven（含 1.20.1 的旧 `forge` 坐标），去重并按数字版本排序。它只统计数字版本和 `-alpha`、`-beta`、`-rc`（可带 `.N`），排除 `+snapshot` 等坐标。Fabric Meta 给的是**候选 loader**，不是 Mojang/Fabric 测试过的组合。保留 `catalog.json` 可以离线复现，新增正式版本后再刷新。若官方没有相应的 loader，不拿相邻 MC 的 loader 凑行。

第二步把指定发布清单和真实 JAR 导入**临时**库，校验其身份、大小和摘要，调用与实例相同的 `select_preferred`，不会访问线上制品库或改动实例。指定的是磁盘上已构建的产物，并不证明它们对应当前源码；验收发布时应传本次构建的清单，不要混入陈旧的 build 目录。有多个参数化构建时，将每次生成的 manifest/JAR 成对留在不同目录，再将这些 manifest 一并传入。歧义、坏包和缺失文件会导致命令失败。

可选的 `--parity-dir` 会逐份核对统一真服探针保存的结果：必须通过且正常退出、握手中的 MC/loader 在目录中、实际选出的 Bridge 版本和 JAR SHA-256 与该运行相同。匹配结果写入 `matched_parity_evidence`。换包后不能沿用旧哈希；要测试新包时，先针对那个组合生成新证据。此步骤是离线核对而非再次开服。
`parity-evidence-ranges` 包含 0.1.20 在 Forge 47.4.28、50.2.15、66.1.9 上的三份统一探针报告；只有最后一份在这个探针里带玩家，另外的玩家测试见范围包证据。要重现 2026-11-21 基线，去掉范围包清单，并使用 `mc-bridge/tests/parity-evidence` 的六份旧报告。
已有线上库可能还留有兼容范围更宽的历史包；若新包不匹配，`select_preferred` 仍可能选到旧包。验收时核对返回的 `artifact_id` 和 SHA-256，不要把“选到了某个旧包”当作本次发布已覆盖。此流程不删除旧包、不替换实例收据。

每个 MC/loader 的 `segments` 按上游版本顺序分段。`artifact: null` 是**后端没有包可选**，空 `segments` 是**没有纳入统计的上游版本**；两者都不是通过。非空 artifact 是**可选包，不是真服验证**。`samples` 是该段首、中、尾的实际发布版本，不是通过插值得到的版本号。报告含每个 JAR 的摘要。可直接列出候选却完全无包可选的行：

```bash
jq -r '.rows[] | select(.published_candidates > 0 and all(.segments[]; .artifact == null)) | [.mc,.loader] | @tsv' .test-data/compat/selection.json
```
需要 CI 拦截缺口时，在 `catalog.json` 后、清单列表前传 `--require-each`：它仍会输出完整 JSON，但只要某一行有上游候选却没有一个可选包，就返回非零。此门槛不等于全区间通过。

## 再验证行为

对每个有包的 MC/loader，优先试每段的首尾，以及 Java、映射、事件总线或 loader ABI 发生变化的点；特别长的段再测中间点。测试应使用已接受 EULA 的一次性、仅回环监听的服务端，复用只读依赖；不要在生产世界中测试。按精确组合和 JAR 摘要保留结果，源码、依赖或产物改变后不能沿用旧结果。

最低验收包括版本身份、IPC、实际命令执行/反馈、补全、有效的 TPS/MSPT、玩家和维度；聊天/系统消息、登录退出、死亡、进度等应按事件族另测实际触发和去重，不能只看 advertised capabilities。`mc-bridge/bridge-fabric/tests/` 和 `mc-bridge/bridge-neoforge-chat/tests/` 有相应的专用探针。没有玩家客户端/事件夹具时，应把相应项目保留为未验证，不能记作全功能通过。

三种 loader 共用的真服验收命令见 `mc-bridge/tests/PARITY-SMOKE.md`，逐帧结果位于 `mc-bridge/tests/parity-evidence/`（记录 JAR 摘要、Java 版本和是否有真实协议客户端）。先跑一个精确组合；26.x 可加 `--player` 验证有玩家时的事件和隐私过滤。

## 服务中的精确验证关联

受保护的 `GET /api/instances/:id/bridge/recommendations` 返回 `artifacts`，按实例的精确 MC、加载器构建及实际 JVM 排序。安装页与自动验证共用排序：完整通过当前能力目录及其修订的精确关联优先，其次为清单匹配、仅 MC 匹配、仅加载器匹配；未完整通过的实测候选排在最后。同档按 Bridge 版本降序、工件 ID 升序。自动安装只使用完整通过或清单匹配的生产工件，不把探索性候选当作已验证。没有实证时若最高声明版本并列，仍须显式选包。

管理员可请求 `GET /api/admin/bridge-validation/artifacts/:artifact_id/targets` 查看该文件完整通过的精确目标；目录 `targets[].verified_artifact_ids` 列出反向关联的当前生产工件。两个方向使用制品私有库的同一份 `compatibility.sqlite3`，绑定工件 ID、SHA-256 与能力目录修订。实验室候选的证据保存在实验室库，不转为生产推荐。删除工件会删除它的全部关联，不会抹去历史运行日志，也不修改已安装的实例。

**升级时需要重新验证。** 旧版日志属于隔离实验，不曾授权影响实例选包；早期记录可能没有来源，且没有完整的退役／重新导入历史。不会仅凭旧 `completed` 日志自动推广关联。对希望作为已验证安装候选的工件，在当前版本重跑手动验证或自动匹配即可。

### 自动匹配的停止条件与取消

`POST /api/admin/bridge-validation/auto-match` 只在已同步的版本目录中匹配工件，不拉取新的加载器版本。未指定 `loader_version` 时，按稳定构建从高到低检查，每个构建最多尝试两个候选。新任务默认 `stop_on_unmatched: true`：第一个未匹配的构建使任务进入 `stopped`，`stop_reason` 为 `unmatched`，`stopped_version` 给出该构建。传 `false` 可继续检查后续构建。升级前已经排队或运行的任务保持原有的继续策略。

| 操作（管理员 POST，无请求体） | 接受取消后的行为 |
| --- | --- |
| `/api/admin/bridge-validation/auto-match/:id/cancel` | 200 返回任务。无在途探测时立即 `cancelled`；否则先 `cancelling`，不再启动下一个候选或构建。已开始提交的实测结果仍可保存。 |
| `/api/admin/bridge-validation/runs/:id/cancel` | 仅用于独立的手动验证，200 返回运行记录。`cancelling` 表示等待当前准备或探测阶段安全结束，然后 `cancelled`；不会发布该次证据，也不撤销先前证据。如果结果已开始提交，或属于自动匹配，返回 409。 |

取消不是强杀：进行中的种子准备（预算 20 分钟）或当前 JVM 探测可以按各自已有的超时和清理流程结束；验证槽位在清理期间不会释放。通过 `/api/admin/bridge-validation/activity` 轮询状态。重复取消已取消的同一任务返回其当前状态；其他已结束状态返回 409，未知 ID 返回 404。已确认的取消跨重启有效，不会恢复尝试。
