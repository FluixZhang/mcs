# 模组语言加载器约束与操作日志修复

## 两种风险的区别

- `loader_language_version_unknown`：当前静态证据不足以确定语言加载器版本，或版本约束无法判定；不等于已经证明模组不兼容。
- `installed_language_requirements_unknown`：旧完整分析结果没有保留已安装 JAR 的 `modLoader` / `loaderVersion` 声明；不能用缓存中的空白代替“无约束”。

完整事实现在保留根描述符语言约束、根与声明嵌套 JAR 的服务端语言约束，以及可能的自定义语言 provider。`None` 表示旧数据或未知；只有当前实际解析才能产生表示无声明的 `Some([])`。解析器版本由 6 升至 7。

新 prepare/upload 沿用现有的必要 Sync/Diagnose 协调来补齐旧事实，不要求使用者手动安排同步和分析顺序。select/commit 不会刷新旧确认依据；升级或环境变化后应重新准备，而不是重试旧确认令牌。

## NeoForge 版本证据

NeoForge 发行版本不是 JavaFML 版本；JAR 的 `Implementation-Version` 也未必是语言版本。

已核实的 FML 3 实现中，JavaFML/LowCode provider 经 `BuiltInLanguageLoader` / `JarVersionLookupHandler` 使用 `ModuleDescriptor.rawVersion()`。对应 SecureJarHandler 的自动模块版本来自 Maven 路径坐标。对所查 NeoForge 20.6.144 运行库，语言模块版本是 **3.0.45**，不是发行版本 20.6.144，也不是 manifest 中的 3.0。

识别仅适用于已核实的标准启动形态：选中的启动参数、原始实例 root、provider 与模块版本构造实现的内容指纹，以及相关运行库必须一致。不扫描 libraries 目录挑选“最新”文件。自定义/重复 provider、不同实现、未支持的 FML 版本或无法确定的启动方式继续保留 unknown，不猜测兼容。

这是静态版本证据，不是游戏试运行、恶意代码扫描或完整运行兼容性认证。读取有数量、字节和归档边界；文件逐组件 nofollow，最终文件 NONBLOCK 打开后校验单链接普通文件。相关参数和运行库证据变化会使旧确认失效。GET 任务接口不读取、哈希这些运行库，也不启动扫描。

## 减少重复提示

已安装模组的语言约束按语言、范围和判定分组，整批只提示一次，不再按每个候选与每个已安装文件交叉复制。提示保留受影响数量和有限示例；完整来源在诊断报告的 `local_facts.metadata.server_language_requirements` 中。真实不兼容仍然是不能通过勾选跳过的 blocker，真正未知仍需明确确认。

## 安装日志

安装、上传检查、准备、同步和诊断的日志均位于 `.mcs/scan-logs/`，与托管进程的 `.mcs/runs/` 和 Minecraft 自身的 `logs/` 分开。

新增/安装事件曾漏写 `log_kind`，导致“日志与事件”误用游戏运行日志接口。新事件在公共记录入口补齐标记；历史 mod 事件根据已知操作 ID 命名空间进行只读分类。显式类型优先，普通运行日志、未知 ID 和非法路径不被重新解释。无需重写历史事件、重装模组或迁移日志文件。

## 验证边界

隔离测试覆盖真实操作日志读取及认证、历史不重写、语言约束持久化、旧事实补齐、版本匹配/不匹配/未知、自定义 provider、文件安全、旧确认失效及大清单提示预算。

执行日志和最终发布状态分别保存在服务验证目录 `mod-install-logs/` 与 `mod-language-facts/`。未执行浏览器验收、生产模组安装或游戏启动；具体回归数量与部署版本以发布记录为准。
