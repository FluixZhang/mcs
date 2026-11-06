# 整合包导入与安装工作流

## 边界

- 社区整合包与从 ZIP / MRPACK 导入是最外层的两个入口。
- 浏览器不解压压缩包、不推断 Java / Loader 构建，不指定端口或 JVM 内存；仅上传、展示服务端分析日志、确认包信息和修改实例显示名称 / ID。
- 名称允许修改。ID 由后端生成建议值，浏览器可编辑，但最终安装必须由后端重新校验格式、唯一性及目标目录，不能覆盖已有实例。
- 分析不启动 Java、Minecraft 或上传包内的脚本。真实 Loader 安装只在用户确认安装后、服务容器内执行。

## API

以下接口使用 Mini-Auth 在线管理员鉴权。写请求需要同源 `Origin` 和 `X-MCS-Request: 1`，任务按用户隔离。

| 接口 | 用途 |
| --- | --- |
| `POST /api/imports` | 二进制上传 ZIP / MRPACK；文件名通过 `X-MCS-Filename` 传递，仅作显示提示 |
| `POST /api/imports/remote` | 按 provider、project_id、version_id 下载指定远程文件并进入同一分析流程 |
| `GET /api/imports/:id` | 读取阶段、进度、日志和分析结果 |
| `DELETE /api/imports/:id` | 取消或丢弃导入；正在安装的输入不可删除 |
| `POST /api/installations` | 使用 import_id、name、instance_id 提交真实安装 |
| `GET /api/installations/:id` | 读取真实安装进度、日志及最终持久化实例 |

初始响应返回任务 ID，随后轮询状态。任务不因浏览器一次连接中断而被伪装成成功；取消、失败、服务重启中断必须明确呈现。

## 复用现有模块

- `installer/curseforge.rs` 与 `installer/modrinth.rs`：复用格式清单类型与物化流程。
- `installer/service.rs`：通过 `LocalArchive` 目标将已上传 / 已下载文件送入同一安装器。
- `jvm`：后端识别并选择运行时；预览首先读取 Mojang 版本元数据的 Java 要求，老版本有依据地使用后端兼容规则。
- `Application::register_install_result`：将安装产物写入生产实例仓库，保存 LaunchSpec、版本和来源；未持久化注册前不得宣告安装成功。

本地文件与远程下载使用相同安装产物和实例注册路径，不另造一套“导入实例”模型。

## 来源匹配

上传包的名称、版本字符串和依赖 Mod ID 都不足以证明所属整合包。

- Modrinth：以整包哈希查询并核验版本 / 项目关系。
- CurseForge：名称搜索只用于收窄候选，通过发布文件哈希验证精确文件后才关联来源。
- 无法验证来源时明确保持本地来源；不得把名称相似当作已匹配。

## 服务端资源优先

CurseForge 发布文件通过 `serverPackFileId` 关联配套服务端资源；资源还提供 `isServerPack`、`parentProjectFileId`。发布版本与实际安装的文件是两个身份，必须分别保留。版本页展示默认文件和服务端文件，不能把服务端文件当作另一条无关发布版本，也不能用占位文件名或零大小代替其元数据。

Modrinth 的版本 `files[]` 提供 `primary`、文件名、大小和哈希；不能把文件名包含 `server` 当作平台的服务端标记。MRPACK 通过 `env.server` 和 `server-overrides` 表达服务端适配。没有明确独立服务端资源时使用默认主文件，并按服务端规则物化。

平台的服务端标记不是“可直接启动”的证明：例如 CurseForge `396246 / 8211462` 关联的 `8211493` 实际包含 PrismLauncher 结构（`mmc-pack.json`、`instance.cfg`、`minecraft/`）。必须检查真实启动制品，必要时按有依据的 MC / Loader 信息构建官方服务端基础环境，不能硬编码 `1.20.1 + Forge` 或执行上传的启动脚本猜版本。

## 临时文件与安全

所有导入、检查及安装临时数据必须位于服务的数据目录，不能使用源码树作为运行目录。应限制上传体积、文件数、解压实际字节数、单文件大小和清单大小，拒绝目录逃逸、重复路径、符号链接和特殊文件；不能保留压缩包内的危险权限。清单内的 overrides / 文件路径还要独立校验。

任务和日志有保留上限与过期清理；取消后的旧请求不能恢复已清空的向导状态。只有经过服务端路径和唯一性检查的全新目录可以交付实例。

## 验收样包

按用户授权从 CurseForge 下载的真实样包：

- Fabulously Optimized，项目 `396246`，文件 `8211462`。
- `5.13.0 for 1.20.6`，发布文件大小 `399906` 字节。
- 服务侧测试文件：`/data/srv/build/mcs/test-data/integration-import/fabulously-optimized-5.13.0.zip`。

下载样包本身不代表解析、安装或实例交付已验收。实际结果须以任务状态、日志、持久化实例和浏览器回归证据为准，且不自动启动 Minecraft。
