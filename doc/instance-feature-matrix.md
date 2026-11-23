# 实例功能兼容矩阵

系统管理 → 功能兼容矩阵是供选型使用的发布快照，不读取当前实例，也不随本机制品库变化。下拉选择 MC 正式版，按实例菜单逐项对比 Forge、Fabric、NeoForge；点击状态查看前提。连续正式版仅在全部格子的状态相同时额外提供合并选项，仍可单独查看。

- **支持**：平台有不依赖 loader 的实现，或给定组合有能支撑该功能的证据。适用条件见单元格说明，不保证所有 loader 小版本或任意模组组合。
- **未验证**：资料不足以判断这个组合的这项功能。没看到错误不代表支持；没有测试也不等于不支持。
- **不支持**：有明确限制，或该 MC 正式版没有该 loader 的发行版，无法建立这种实例。

## 更新快照

1. 新增或调整实例菜单时，同步更新 `mcs-web/src/data/compatibilityMatrix.ts` 的功能清单。输出与补全、实时指标与玩家信息等可独立失效的功能应分行。
2. 更新 `mcs-web/src/data/compatibilityEvidence.ts` 的版本目录及证据，注明精确 loader 版本、前提与来源。用[兼容性验收流程](bridge-compatibility-matrix.md)核对上游和真服结论；不能把整个版本范围、可选制品或单次握手直接升级为功能支持。
3. 在 `mcs-web` 下运行 `npm run test:unit`、`node --test test/compatibility-browser/compatibility.test.mjs` 和 `npm run build`。浏览器测试使用项目已有的 Playwright / Chromium 测试环境。
