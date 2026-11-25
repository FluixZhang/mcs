# Bridge 工件管理与兼容性验证

原「功能兼容矩阵」按实例菜单展示静态结论。新的管理页只回答 Bridge 自身的兼容问题：**某一份工件在某个精确目标上实际验证了什么？** 文件管理、备份等不依赖 Bridge 的实例功能不再列入此处。

## 操作与结果解释

1. 在验证目录选择 Minecraft 正式版（从 **1.20.2** 开始）。三个加载器目录分别列出所选版本的 NeoForge、Forge、Fabric 构建。这个下限不影响已有实例或历史工件。
2. 点「同步」后，后台分别同步所选 MC 的三条 Loader 版本线；不需要挑选 Loader 或构建号。按来源查看结果：某个来源不可用不等于该版本没有构建，也不影响另外两个来源。同步只发现目标，不会自动执行验证。
3. 在任一加载器仍可用的精确构建上右键选择「验证 Bridge 文件」（也可用行末操作按钮），选择要试验的工件。左侧构建可展开查看记录；右侧显示运行中的验证实例和日志末尾，并提供所选 MC 版本的历史执行记录。切换 MC 不会取消正在执行的任务。只对同一工件 SHA-256 的实际测试作结论。
4. 只解释已执行的断言：Loader 拒载表示这次没能开始测 Bridge；IPC 握手成功表示身份与协议匹配，不表示命令、玩家或事件已通过。无在线测试玩家的运行不能证明玩家信息完整，未触发的事件也不能判为失败。
5. 也可以在精确构建或整个加载器目录上选择「自动匹配」。每个目标最多验证两个推荐工件，一旦有一个工件的全部当前能力通过就停止尝试。目录任务按构建号从高到低处理，跳过已匹配的版本和预发布、测试等非标准构建。任务状态会落盘，服务重启后继续；打开任务明细可逐次查看尝试记录与各阶段日志。

## 准备验证环境

同步只列出构建，不下载服务端。点击「开始验证」后，后台复用该 MC / Loader / 构建的独立环境，或从官方来源准备启动材料。验证进程只在本机回环地址运行，每次新建工作目录和世界；不会读取游戏实例的模组、世界或 JVM 参数。**按管理员授权，系统在验证环境中自动设置 `eula=true`**（[Minecraft EULA](https://aka.ms/MinecraftEULA)），无需逐次勾选，也不修改游戏实例的 EULA。

种子位于 `<data_root>/bridge-validation/seeds/<loader>/<mc>/<loader-build>/`；`java` 必须在后端运行环境可用。启动参数文件相对于种子根目录：

| 加载器 | 精确构建的参数文件 |
| --- | --- |
| Fabric | `libraries/mcs/fabric/<mc>/<loader-build>/unix_args.txt` |
| Forge | `libraries/net/minecraftforge/forge/<mc>-<loader-build>/unix_args.txt` |
| NeoForge | `libraries/net/neoforged/neoforge/<loader-build>/unix_args.txt`（1.20.1 分支使用 `libraries/net/neoforged/forge/<mc>-<loader-build>/unix_args.txt`） |

独立工作目录不是执行未知代码的安全沙箱。启动材料和候选 JAR 都必须来自受信任的来源：不要用玩家上传的整合包、可写实例目录或符号链接填充 `libraries/`。目录中可见的构建不等于后台支持其安装布局，也不表示有可用的 Bridge 工件。环境不受支持、无法准备依赖或没有对应 Java 时，请看运行明细；这些情况不能判为 Bridge 不兼容。

### 隔离真服复测

MC 26.3、Java 25、Bridge 0.1.19 的两组精确复测如下；不是对整个版本范围的承诺。使用已有实验材料，分别运行 `mc-bridge/tests/parity_smoke.py --player` 和 Rust `bridge::manual_validation::tests::live_<loader>`。两组独立探针均通过且 JVM 正常退出。Rust 验证各返回 14 项实测，包括命令、遥测、维度、玩家进出、聊天、死亡和进度事件；无跳过、无失败。此处不把复用种子的运行当作首次下载验收。

| 精确 Loader | Bridge SHA-256 |
| --- | --- |
| Fabric 0.20.1 | `39e80465eb292081f14f197ec09eb8535ad74e00f4992ca147eb9a3230815fa0` |
| Forge 66.1.9 | `448d8b09033e042cf37e8be85e6138514ac211590ad13f03b32feecf1ec57326` |

对 0.1.21 候选包，使用同一套 Rust 探针另做了三次带玩家的隔离真服测试（均为 MC 26.3、Java 25）。每次独立通过 14 项能力检查，零跳过、零失败，JVM 退出码 0。下表只证明对应的精确组合；测试未写入生产工件库或改动实例。

| Loader 构建 | 0.1.21 工件 SHA-256 |
|---|---|
| Fabric 0.20.1 | `4eec1d98293a49596f3574c0e389afbe5b170afff69af7399429cab947959692` |
| Forge 66.1.8 | `4e26a4281273736aa4aba78615306454f7f1ba2489d68041560b3985b12c0556` |
| NeoForge 26.3.0.114 | `9cee6538cbf56d74956f48f58f8d1c5871c81595dab41c53661532091fbd37bb` |

复测 Rust 探针时，在 `mcs-backend/` 设置 `MCS_VALIDATION_TEST_` 前缀的 `MC_VERSION`、`LOADER_VERSION`、`BRIDGE_VERSION`、`JAVA`、`LIBRARIES`、`JAR`、`SHA256`、`WORK_ROOT`，再按加载器运行一项测试，例如 `cargo test --lib bridge::manual_validation::tests::live_fabric -- --exact --ignored --nocapture`。`WORK_ROOT` 使用单独的私有目录；`LIBRARIES` 指向含上表参数文件的种子库目录（不要用生产实例目录）。

## 测试未发布的 JAR

已发布工件直接从现有工件库只读列出。对尚在试验的 JAR，**不要将其导入正式 `bridge-artifacts`**。先在离线构建/管理环境准备 schema 1 的候选 manifest（`artifact_id` 使用唯一的实验标识，`file`、`bridge_version`、`loader`、Java、大小与 SHA-256 填写实际产物，`mc_versions`、`loader_versions` 填构建基线，不是验证结论），然后用已有 CLI 显式指定实验库：

```sh
bridge-artifact --store "$DATA_ROOT/bridge-validation/candidates" import candidate.json "$JAR"
```

`DATA_ROOT` 必须为绝对路径。只有验证页面读取此实验库，安装器不会读取；同一工件 ID 不应同时出现在两个库。导入或在页面试验都不等于正式发布。

## 能力与发布

能力目录在 `mcs-backend/src/bridge/validation_capabilities.rs`。能力使用稳定 ID，新增项在旧运行中默认为未验证；不要合并不同工件的结果来声称存在完全兼容的工件。

**发布边界：** 声明范围决定哪些工件可以尝试，不等于实测。验证记录不改写发布 manifest；安装时优先使用正式库中与精确目标关联的已验证工件。工件文件列表可以反查其验证过的目标；删除工件会撤销对应的可用关系，不影响其他工件的关系。旧 JAR 不会因源码模板放宽而自动更新，也不得把旧摘要的验证结论复制给新产物。发布步骤见[发布验证流程](bridge-compatibility-matrix.md)。

升级时请让服务和 `bridge-artifact` CLI 使用同一版本。新版工件库的 `.artifact-operation-lock` 是常驻文件；进程退出时操作系统释放锁，**不要删除该文件**。若从旧版本异常停机升级且此路径仍是旧式空目录，应先停用所有访问该库的旧进程，确认无操作后才可移除该空目录。
