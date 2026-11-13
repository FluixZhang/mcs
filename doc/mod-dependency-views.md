# 已安装模组：只读双向关系

## 问题与修复边界

ATM10 的 `chipped-neoforge-1.21.1-4.0.2.jar` 本地 NeoForge 声明只有 Minecraft、NeoForge、ResourcefulLib，没有 Athena；其精确文件的 Modrinth `eqVowbGc` 与 CurseForge `5813117` 都声明必需 Athena（分别为 `b1ZV3DIJ` / `841890`）。原详情在递归平台依赖图不完整、诊断选择 `jar_fallback` 时仅显示本地依赖，但保留策略仍使用已验证的直接平台关系，造成 Athena 有 Chipped 保留依据、Chipped 详情却看不到 Athena。

修复只增加展示投影，不改诊断兼容性结论、自动停用候选、确认 token、Bridge 保护或任何模组文件。GET 不同步、不请求远程、不扫描新 JAR、不启动游戏。平台发布关系不是加载器强制依赖，也不能单凭匹配断言兼容。

## API

认证 `GET /api/instances/:id/mods/information` 的每个 `mods[]` 增加：

```ts
dependency_relations: {
  available: boolean;
  partial: boolean;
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
};
```

- 必须先有未过期且与当前目录/缓存版本一致的诊断。没有可用报告则 `available:false`，不把未知说成没有依赖。
- 本地诊断/声明、hash+size 验证的精确平台直接关系并列，平台命名空间不与本地 mod ID 混用。两平台证据独立保留，不被 `jar_fallback` 隐藏。
- 正向/反向由同一组去重边生成。界面计数为**关系条数**而非不同模组个数，同一 Chipped 的两平台证据可能占两条。
- `target_file:null` 可以是运行环境、未匹配或可能嵌入，不能一律说缺少提供方。匹配目标仍可能停用、版本不满足或未知；反向声明方启停状态从当前完整模组列表取得，不用目标状态推测。
- 必需、可选、不兼容、嵌入、工具等分类分开。不兼容范围与已安装版本不相交时不应显示冲突。
- `metadata_assessment.required_by` 仅作为独立保留说明，最多16条，绝不是完整反向索引。旧响应没有新字段时不伪造反向边。

## 预算与不完整性

投影最多131072工作计数、8192边、两方向序列化边数据合计2MiB；每模组每方向最多100条。数量表示预算内已构造的已知边，不承诺完整依赖总数。预算耗尽、字段未知、证据校验失败、缓存中嵌套声明不足或方向截断均保留不完整提示。2MiB并非整个 information 响应或进程内存上限。

诊断的本地/嵌套必需关系可补充展示；原保留图只覆盖启用的服务端参与者，不承诺停用 JAR 的嵌套关系完整。展示不能据此断言没有其他依赖。前端在本地详情和平台详细介绍内复用双向视图，分页6/8条，提供全部/必需/异常待确认筛选。

## 验证

7项隔离投影测试覆盖 ATM10 同结构 `jar_fallback`、双平台对称边、伪造hash、命名空间、可选/冲突、替代提供方/嵌套、停用/版本不满足、版本专用索引、报告不可用及预算；1项认证 HTTP fixture 验证正反一致且 GET 无网络/模组变更。全量后端736通过，3项忽略，日志位于 `/data/srv/mcs/data/verification/nbt-dependencies/backend-tests.log`。

前端源文件由 `cpa-fluix / gemini-3.8-flash-high` 实际修改，父代理静态审查并交回修复。没有前端单测、TypeScript 检查或浏览器/headless/E2E；部署状态另见该证据目录。
