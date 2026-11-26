# `.mcs` 存储归属与只读走查

`instances/.mcs` 与 `instances/<id>/.mcs` 不是两份实例数据。前者的 `mod-additions/retention-index.json` 是跨实例的批次保留账本；后者随单个实例管理。不要把前者当作实例枚举，也不要把它复制进实例。

下表路径均相对于 `instances/<id>/.mcs/`。按功能按需创建，不要求每个实例拥有相同的空目录。

| 路径 | 内容与边界 |
| --- | --- |
| `runs/`、`messages/runs/` | 分别是受管进程的原始输出、按运行保存的结构化游戏消息。即使运行 ID 或日志正文相同，读取入口和保留周期也不同。 |
| `operations/` | 按操作类型分子目录存放的操作日志、任务摘要、依赖诊断报告与升级暂存：如 `sync/`（同步模组信息）、`diagnose/`（诊断分析，`report.json` 为最新报告）、`add/`（添加模组）、`delete/`（删除模组）、`disable/`、`enable/`、`clear/`、`upgrade/`（含 `latest.json` 及升级暂存）、`backup/`、`patch/`、`bridge/`、`install/`、`scan/`、`other/`。 |
| `backup/`、`file-editor/`、`file-staging/` | 分别是可选择恢复的世界 ZIP、覆盖文件前的编辑历史、传输用的临时文件。不要混用清理策略。 |
| `mod-metadata/` | 此实例的模组扫描索引、归属及版本标记；`assets/` 与 `provider-cache/` 是索引使用的资源与供应方缓存。SQLite 的 WAL/SHM 是数据库的一部分，不是副本。 |
| `mod-additions/` | 添加模组的批次/收据及暂存文件。暂存目录可能属于未结束的任务。 |
| `mods-state.json`、`mod-provider-hints.json` | 模组状态及来源提示，不是扫描索引的备份。 |
| `bridge-install.json`、`bridge-disabled`、`jvm-parameters.json` | 实例的 Bridge 安装记录、禁用标记、JVM 参数。 |
| `avatars/`、`pack-icon` | 玩家头像缓存与实例整合包图标。 |

### 复核实际重复量

```sh
python3 tools/audit-mcs-storage.py /data/srv/mcs/data/instances
# 列出每组的 SHA-256、单文件大小及全部相对路径
python3 tools/audit-mcs-storage.py /data/srv/mcs/data/instances --details
```

工具只读全局与实例 `.mcs`，不扫世界、全局下载缓存或构建目录。`roots` 按路径统计普通文件逻辑大小；`duplicate_logical_bytes` 按大小与 SHA-256 分组，每组只计第一份之外的字节，硬链接不重复算。这不是可释放的物理空间。在线扫描不是原子快照；有 `warnings` 时退出非零，宜在空闲时复核。

**处置原则：** 即使两个世界 ZIP 字节相同，仍可能是两个独立恢复点；通过备份列表或保留策略删除，而非按哈希删除。跨实例的相同图标也不能直接互相引用，否则清理或删除一个实例会破坏另一个实例。全局 `data/mod-assets`、`data/mod-metadata` 不在本工具范围内，不因与实例内目录相似就删除。
