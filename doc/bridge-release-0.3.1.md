# Bridge 0.3.1：允许尝试，不凭通配符安装

0.3.0 按清单中的 Loader 版本范围推断能否安装。0.3.1 把这两件事分开：**模组可以被加载器尝试加载，面板只为实际验证通过的目标安装。** `*` 不代表验证过全部版本。

| 模组格式 | 模组内的运行时版本要求 |
| --- | --- |
| Fabric | `fabricloader`、`minecraft`、`java` 均为 `"*"` |
| Forge / NeoForge（TOML） | `loaderVersion`、Loader 与 Minecraft 的 `versionRange` 使用无缺口的 Maven 区间并集 `"(,1),[1,)"`。部分加载器自带的 Maven 解析器拒绝 `"(,)"`，不能直接写 `*` |
| 旧 Forge 1.7.10 / 1.12.2 | 两个老解析器都拒绝 `(,)`。使用 `(,1),[1,)`（所有低于 1 的版本，加上所有大于等于 1 的版本）；不限制具体版本 |

模组自己的版本号 `0.3.1` 和通信协议号仍然保留。编译时也仍需要具体 Minecraft、加载器 API 和 Java 工具链。不同适配器并未合并为一个万能 JAR。

**怎么判断能用：** 管理员选择对应 Minecraft、加载器类型和 Java 版本的适配器，对准确的 Loader 构建发起验证。程序在临时服务器中运行，不借用玩家世界。只有最终 JAR 的 SHA-256、目标组合和当前能力检查修订相符，且所有必需检查均通过时，才有安装依据。老 SHA 的通过记录、相邻版本的通过记录、只握手成功或跳过检查都不能代替。还未取得服务端依赖、无法准备环境属于“未测试”，不是对模组作出的不兼容结论。

构建和复验见 [`mc-bridge/release/README.md`](../mc-bridge/release/README.md) 和 [`tools/bridge-wildcard-release.md`](../tools/bridge-wildcard-release.md)。
