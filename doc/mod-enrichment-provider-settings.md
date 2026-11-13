# 模组信息同步：远程供方策略

真实 `ConfigStore` namespace 为 `fetcher`。以下键已注册为 Boolean，默认均为 `true`：

| 键 | EnrichmentConfig 字段 | 含义 |
|---|---|---|
| `mods_modrinth_enabled` | `modrinth_enabled` | 是否查询 Modrinth 模组元数据 |
| `mods_curseforge_enabled` | `curseforge_enabled` | 是否查询 CurseForge 模组元数据 |

设置使用 JSON 布尔值 `true` / `false`，不是字符串。配置由 `EnrichmentConfig::apply_store` 读取；每实例 metadata service 缓存配置，**修改后需重启服务生效**。本文不要求、不授权修改生产配置或重启生产。

## 可选策略

- 兼容旧行为：两个键均为 `true`。启用的 CF 缺 key 仍严格失败。
- Modrinth-only：`mods_modrinth_enabled=true`，`mods_curseforge_enabled=false`。不需要 CF key。
- 本地-only：两个键均为 `false`。仍解析本地 JAR 描述符、读取实际文件、计算真实哈希；不生成远程平台匹配，也不声称已验证任何禁用供方。
- 原总开关 `MCS_MODS_ENRICH` / `EnrichmentConfig.enabled` 保留；总开关关闭时，两个远程供方均不查询。

这些开关控制 enrichment（包括其供方描述和图标请求），**不修改 catalog、安装器、additions 或依赖 impact 策略**。

## 失败与缓存

禁用供方不会执行元数据/描述/图标 HTTP，不读取其必需凭据，也不计入同步失败。显式请求禁用供方的远程描述会返回 disabled 错误，而不是访问远端。

启用供方 HTTP/凭据失败仍会令同步失败、文件保持 pending，并阻止依赖该同步的 diagnosis；另一个供方成功不能掩盖失败。供方全禁用时，本地同步及后续本地 diagnosis 可运行，远程事实保持未知。

provider cache 与 scanner snapshot 保存有效策略标记。标记只表示本次尝试的配置范围，**不是查询成功或匹配证明**。旧缓存缺标记、或启用范围发生变化时，下次同步会重新补查，即使文件内容未变化、旧结果为未匹配或仅单平台匹配。禁用 CF 不表示以后永远不必查询 CF。部分成功伴随失败的 provider cache 按错误 backoff 重试，而非等到正缓存 TTL 结束。

## 验证边界

定向自动化回归使用临时目录、真实本地 JAR/哈希和注入 HTTP transport；不是在线供方验证。不使用任何生产 key。没有 CF 凭据时 `CF_live=not_run`。实际执行结果及完整日志由本次任务报告列出，本文本身不是测试完成证据。
