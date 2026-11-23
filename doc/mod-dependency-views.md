# 已安装模组：只读双向关系

## 问题与修复边界

ATM10 的 `chipped-neoforge-1.21.1-4.0.2.jar` 本地 NeoForge 声明只有 Minecraft、NeoForge、ResourcefulLib，没有 Athena；其精确文件的 Modrinth `eqVowbGc` 与 CurseForge `5813117` 都声明必需 Athena（分别为 `b1ZV3DIJ` / `841890`）。原详情在递归平台依赖图不完整、诊断选择 `jar_fallback` 时仅显示本地依赖，但保留策略仍使用已验证的直接平台关系，造成 Athena 有 Chipped 保留依据、Chipped 详情却看不到 Athena。

修复只增加展示投影，不改诊断兼容性结论、自动停用候选、确认 token、Bridge 保护或任何模组文件。GET 不同步、不请求远程、不扫描新 JAR、不启动游戏。平台发布关系不是加载器强制依赖，也不能单凭匹配断言兼容。

## 重复安装与共享内嵌库

“重复安装”比较的是 `mods/` 下可独立启停的文件：相同 SHA-512 表示文件内容相同；相同的顶层声明 ID 表示不同文件声明了同一模组。`provides` 别名与嵌套 JAR 的 ID 用于依赖匹配，不足以判定外层文件重复。例如 Homestead 中 Bakery 内嵌 Cloth Config（提供别名 `cloth-config2`），后者再内嵌 `cloth-basic-math`；这不是停用 Bakery 或其他同样打包此库的模组的理由。

## 多来源依赖：警告与说明的区别

以 Homestead 的 `letsdocompat-fabric-2.2.4.jar` 为例：它要求 `fabric-api: *`。独立 Fabric API 0.92.12 和 CoroUtil 内嵌的 Fabric API 0.83.0 都符合这条声明。关系面板可把这种情况标为「共享提供」说明，而不是要求删除某个文件。别名（如 `fabric`）也要按实际声明者核对，不能只看字符串相同。

在完整且可核验的 Fabric 本地声明中，区分三种情况：同一库只有一个独立提供文件且内嵌版本也都符合；同一库仅由多个文件内嵌提供且全部符合；同一库的独立版本符合但有内嵌版本明确不符。后两种情况按声明归并提供者证据，不把每个携带库的外层模组列为另一个必需依赖。全部内嵌时不指定实际提供文件；独立版本符合时可以链接独立文件，但要保留不符的文件与版本，不宣称运行时加载结果。涉及多个独立声明者、模组归属不同或版本无法判断的情况不能用此规则降低提示。以上仅用于显示，不是自动停用或删除文件的依据。

例如 Homestead 的 Structures 直接要求 `fabric-resource-loader-v0: *`；这个 ID 应保留在默认列表，七个携带它的文件属于来源证据。Beautify 要求 `cloth-config >=11.1.118`；独立版本 11.1.136 符合而 WilderNature 携带 8.2.88，只说明该副本偏低。不能因此把 Beautify 列为 Farm & Charm 等其他携带者自身的反向依赖。

## 正向关系：直接声明与内嵌组件声明

判断是否折叠，依据是**谁声明依赖**，而不是谁提供依赖。主模组声明的 ID 即使由本包或其他包内嵌提供，也应在默认列表中可见。只有证据足以确认来自内嵌组件、各已知提供者都符合要求的关系，才归入可展开的「内嵌组件依赖」。缺少提供者、版本不符、来源未明或证据不完整等情况不能借折叠隐藏。平台声明不据此折叠。

例如 Homestead 的 `[Let's Do] API` 直接依赖 `terraform-wood-api-v1 >=7.0.1`，而包内 Terraform Wood API 再要求若干 Fabric 子模块。前者与后者不应被平铺成同一层级。本分类只影响关系显示，不改变原始诊断、停用判断或实例文件。旧报告没有逐组件的声明者名称；不为补齐标签在读取页面时重扫 JAR，也不凭 JAR 文件名猜测声明者。

## 运行端与客户端文件依赖

「仅客户端」说明模组在哪一端运行，不说明它的依赖是否缺失。对 Fabric 的客户端模组，直接的本地库依赖使用显式诊断采集的客户端可见提供者证据；不得因为某组件被专用服务端扫描跳过，就把它判为客户端缺少。身份和版本核验针对管理实例现有文件，不代表玩家电脑的文件清单、加载器实际选择的副本或游戏启动成功。服务端的筛选、停用和保留逻辑仍使用独立的服务端事实。

旧报告、文件不一致、预算耗尽等情况下，证据不足时显示客户端文件未核验，不在信息页请求时扫描 JAR。可在模组页显式执行「检查模组」以采集新证据；如果额外的客户端清单使报告超过大小上限，则优先保留完整服务端诊断，而不把截断的客户端清单作为缺失依据。

另外，Fabric `provides` 是标识声明，不是功能等价证明。有唯一、版本匹配的独立主 ID 提供者时，其他组件声明的同名内嵌别名应单列为证据（如 `owo` 与 `owo-sentinel`），不归为多份完整库。若仅有别名、看不到符合条件的本体，则不得据此断言库本体已安装。

## API

认证 `GET /api/instances/:id/mods/information` 的每个 `mods[]` 增加：

```ts
dependency_relations: {
  available: boolean;
  partial: boolean;
  outgoing_partial: boolean;
  incoming_partial: boolean;
  outgoing_issues: string[];
  incoming_issues: string[];
  outgoing_total: number;
  incoming_total: number;
  outgoing: Relation[];
  incoming: Relation[];
}
type Relation = {
  source_file: string;
  target_file: string | null;
  dependency_id: string;
  source: 'file' | 'modrinth' | 'curseforge';
  kind: 'required' | 'optional' | 'incompatible' | 'embedded' | 'tool' | 'include' | 'unknown';
  status: string;
  status_label: string;
  version_range: string | null;
  target_version: string | null;
  evidence: Array<Pick<Relation, 'source' | 'dependency_id' | 'status' | 'status_label' | 'version_range' | 'target_version'>>;
};
```

- 必须先有未过期且与当前目录/缓存版本一致的诊断。没有可用报告则 `available:false`，不把未知说成没有依赖。
- 本地诊断/声明、hash+size 验证的精确平台直接关系并列，平台命名空间不与本地 mod ID 混用。两平台证据独立保留，不被 `jar_fallback` 隐藏。
- 正向/反向由同一组去重边生成，再按声明文件、目标文件、关系类型合并；Chipped 对同一目标的本地/MR/CF 证据只显示一行、多来源徽章。`evidence` 保留各自约束与状态，状态不一致时汇总为 `mixed`，不是默默选一个结果。未匹配目标仅在有上游发布者核实的项目别名时跨来源折叠（例如 MezzConfig 和 MezzConfig GUI 各自的本地、Modrinth、CurseForge 标识）；无可靠映射时按来源+标识分别保留，不凭展示名称推断。折叠只影响展示，不证明模组已安装，也不作为删除或联动操作依据。计数为合并后关系数；不同类型仍不混为一项。
- `target_file:null` 可以是运行环境、未匹配或可能嵌入，不能一律说缺少提供方。匹配目标仍可能停用、版本不满足或未知；反向声明方启停状态从当前完整模组列表取得，不用目标状态推测。
- 反向关系回答「哪些其他 JAR 引用了这个 JAR」。例如 squaremap 自带的 `adventure_platform_neoforge` 和 `cloud`：它们由同一 JAR 提供，分别出现在正向列表，不计入 squaremap 自己的反向列表；若另一个 JAR 引用这些库，仍计入提供方的反向关系。
- 必需、可选、不兼容、嵌入、工具等分类分开。不兼容范围与已安装版本不相交时不应显示冲突。
- Forge/NeoForge 根描述文件中的显式 `side` 作为本地证据展示：双端、仅服务端或仅客户端。平台证据不继承本地适用侧；仅客户端的声明不参与服务端删除联动。旧报告无此字段时不推断，可重新「分析模组依赖」补全，无需重启实例。
- `metadata_assessment.required_by` 仅作为独立保留说明，最多16条，绝不是完整反向索引。旧响应没有新字段时不伪造反向边。

## 预算与不完整性

全局「配置管理」可调整关系展示的六项预算：工作步数（默认 131072）、原始边数（8192）、双向关系数据的字节预算（8 MiB）、每文件每方向条数（100）、名称索引键数（2048）和每个缓存平台依赖图用于名称解析的节点数（64）。原始关系和带证据的分组关系分别按同一字节预算检查，并为正反两方向预留空间；此值不是整个 information 响应、进程内存或模组 JAR 的大小上限。保存后下次请求生效，无须重启或重新扫描。增大预算可能增加响应大小与内存开销。

数量表示预算内已构造的已知边，不承诺完整依赖总数。预算耗尽、字段未知、证据校验失败、缓存中嵌套声明不足或方向截断均保留不完整提示。JAR 解析和外部平台数据校验仍使用各自的安全限制。

显式诊断把各文件实际 `complete/issues/dependencies/provided/parse_error/archive_kind` 写入报告 `local_facts`。同步缓存刻意不遍历服务端嵌套依赖，不能把同步字段为空误判成读取失败。旧报告缺少这些事实时，嵌套状态仍未知，需重新点击「分析模组依赖」，不在 GET 中偷偷重读 JAR。

正向问题仅影响该声明文件；反向若有任意来源未读完，会明确提示来源数量及示例，因为尚未知晓的边可能指向当前模组。全局工作/字节预算耗尽仍影响两方向；各方向超过配置上限时分别提示。前端只显示当前方向的具体原因，不再显示笼统全局告警。关系分页6/8条；证据仅在展开时渲染，每页8条。已删除底部💡平台关系长提示，保留逐项来源。

## 大嵌套归档

诊断的单个嵌套 JAR 上限从8MiB独立为32MiB；描述文件仍限8MiB。累计唯一字节64MiB、读取128MiB、256个唯一归档、512次成员尝试、深度8保持不变。固定声明大小+1分配避免 Vec 几何扩容；失败读取也保守计费，真实超限仍失败。

`oracle_index-neoforge-1.4.0.jar` 的16,430,936字节模型库已通过只读实际检查，13个嵌套条目、3个依赖、无错误。进一步只读审计 ATM10 全部469个已启用 JAR，嵌套读取不完整为0；未启动游戏或写模组文件。旧诊断日志不会被改写，新结果需重新分析生成。

## 显式加载器运行库

ATM10 的 ScalableCatsForce、kotlinforforge、mezz_config 分别在主 Manifest 中声明 `FMLModType: LIBRARY/LIBRARY/GAMELIBRARY`，并非缺少普通模组描述文件。Forge/NeoForge 下仅识别显式 `LIBRARY/GAMELIBRARY/LANGPROVIDER`；不按文件名/平台空依赖推测，不伪造 mod ID，不掩盖存在但损坏的普通描述文件。Manifest ZIP成员仍限8MiB并验证读取；只解释≤64KiB主节，支持续行，拒绝重复角色字段，忽略签名归档的大量具名摘要节。

加载器库的 jarjar 清单必须合法、安全且≤512项，实际嵌套读取继续遵守原字节/成员/深度预算；错误仍为不完整。实际三文件只读检查均 `parse_error:null`、`complete:true`，Kotlin包11个嵌套声明、Mezz包1个；不是简单吞掉警告。无有效新报告时不清除旧未知状态。

有效显式诊断为 information 投影提供 `archive_kind?: 'loader_library'|'mod'|'unknown'` 与最新 `parse_error`，只更新展示而不改写旧同步缓存。前端仅对 `loader_library` 显示「加载器运行库」。解析器缓存版本升至6，下次显式同步重解析旧行；旧诊断需重新「分析模组依赖」，GET 不暗中扫描。全量后端755通过、4忽略，三文件及全部469个ATM10 JAR只读审计证据位于 `/data/srv/mcs/data/verification/nbt-compact-libraries/`。

## 验证

7项隔离投影测试覆盖 ATM10 同结构 `jar_fallback`、双平台对称边、伪造hash、命名空间、可选/冲突、替代提供方/嵌套、停用/版本不满足、版本专用索引、报告不可用及预算；1项认证 HTTP fixture 验证正反一致且 GET 无网络/模组变更。前一轮全量后端736通过，3项忽略，日志位于 `/data/srv/mcs/data/verification/nbt-dependencies/backend-tests.log`。

本次优化增加大嵌套归档、失败读取计费、聚合证据/分歧及按方向完整性回归；全量后端743通过、3忽略。生产只读审计与本轮构建/部署证据位于 `/data/srv/mcs/data/verification/mod-relations-refinement/`。

前端源文件由 `cpa-fluix / gemini-3.8-flash-high` 实际修改，父代理静态审查并交回修复。没有前端单测、TypeScript 检查或浏览器/headless/E2E；部署状态另见该证据目录。
