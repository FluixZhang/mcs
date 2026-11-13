# 只读 NBT 与打开方式：接口和实现边界

后端与 Gemini 前端已实现；部署及构建记录见 `/data/srv/mcs/data/verification/nbt-dependencies/`，不能把静态审查或构建通过当作浏览器验收。

## 打开方式

文件列表返回 `default_viewer: text|image|nbt|info` 和 `viewers: [{id, available, reason}]`。扩展名仅用于推荐，不证明内容格式。常见文本（包括 SVG/HTML）进入文本编辑器；PNG/JPEG/GIF/WebP 进入受限图片预览；dat/dat_old/nbt/mca/mcr 进入只读 NBT；其他普通文件默认信息页。用户选择任何非默认模式需要确认，并持续显示手动模式。所有切换仍经过现有草稿离开保护。打开失败保留信息、下载和其他打开方式，不自动重复请求。

文本继续限制 1 MiB/50000 行、严格 UTF-8 和控制字符检查；单行最多 16 KiB，防止极宽行阻塞界面。图片沿用已有 8 MiB/尺寸/帧数预算。不新增执行或 NBT 写接口。

## API 与版本

认证 GET `/api/instances/{id}/files/nbt`：

- 首次：`path, expected_revision`，revision 为目录项元信息 revision，而非文本内容 revision。
- NBT 分页：再带 `snapshot, node, offset, limit`，limit 1–100。
- 区域区块：区域 snapshot 加 `chunk`（0–1023），返回独立 NBT snapshot。
- 共同响应：`kind, snapshot, revision, size, mtime, metadata`。
- NBT：`page: {node, children, offset, total, next_offset}`。
- NodeView：`{id: number|null, name, name_truncated, tag, value: string|null, value_truncated, count}`。标签为 Byte/Short/Int/Long/Float/Double/ByteArray/String/List/Compound/IntArray/LongArray。数组及数值 List（元素标签 1–6）的元素为虚拟节点（id=null，tag 为实际标量类型）；Long 保持十进制字符串；重复 Compound 键保留顺序及独立编号。
- Region：`chunks: [{slot,x,z,timestamp,valid,problem?}]`，仅已占用槽位，最多 1024 个。索引有效不等于其负载已验证。
- metadata：`format, compression?, decoded_bytes?, data_version?, chunk?`；chunk 包含 slot/x/z/world_x?/world_z?/timestamp/external?。world_x/z 是世界**区块**坐标，不是方块坐标；不猜测 MC 版本。

初次读、分页和区块解析均绑定 FD-relative 受保护路径和元信息版本；每次响应前重新核查。标准命名 Region 的外部 .mcc 独立绑定版本；不符合标准命名时不猜测外部路径。409 清空旧树/区域状态后由用户重新读取；410 表示内存快照过期或被淘汰，同样不能合并。客户端不得因失败自动重解析大文件。

## 预算与格式

- Java 大端 NBT 根 Compound、标签 1–12；标准 UTF-8/Java modified UTF-8（含 CESU-8 配对代理）。不接受 Bedrock 小端、负长度、尾随垃圾、非法 End/List、非法 Unicode。
- 单文件/外置压缩输入上限 16 MiB，展开上限 32 MiB；无压缩、GZip、zlib。LZ4/未知压缩明确拒绝，不把任意字节当文本回显。
- 结构仍完整校验，使用固定64帧迭代栈、24字节 preorder 紧凑索引，最多2000000条实际索引；按需、可失败的容量增长，不预分配全部预算。数组与数值 List 不分配逐元素索引，分页时才生成展示值。深度/索引节点数/解码大小/分配失败分别报错。取消检查及每请求3秒工作预算；内核阻塞 I/O 不是可强杀的任务，取消后后台读许可必须保持到真正结束。
- 两个全局 NBT 工作许可；解析快照最多 8 项/估算分配容量 128 MiB，5 分钟滑动过期。缓存预算不是进程 RSS 上限；在途输入、解析和 JSON 临时内存另受并发及单次预算约束。
- mca/mcr 仅先读取 8 KiB 头部，再按需读单区块；检查头部保留扇区、长度、越界、槽位重叠。不得整份加载区域文件。
- 页面最多 100 项，名字 128 Unicode 字符、值 256 字符，带截断标记；序列化响应硬限 256 KiB。
- 前端最多 5000 缓存/展示行、64 个缓存分支；单飞请求到 finally 才释放。Abort、代数和挂载身份保护覆盖 fetch、JSON、catch、finally。每分支固定100项窗口，支持上一页/下一页及整页跳转；成功换页先剪除旧页子孙，再检查5000行预算。失败保留旧页，记录失败偏移，仅显式重试该页。折叠释放子树；过期清空所有快照与元信息。
- 所有 NBT 基础信息/格式/压缩/DataVersion/区块信息放在底部。只展示实际读取的内容，不承诺完整世界检验。

## 验证与恢复

- 全量后端回归：736 通过，2 个库测试和 1 个文档测试忽略；含 NBT 格式/压缩炸弹/深度/精度、懒读取稀疏 Region、外部区块版本、snapshot 作用域、认证/限流/打开方式。测试均为隔离 fixture，不在生产世界写测试文件。
- 所有文件 API 响应（含鉴权、查询提取失败）统一 no-store/nosniff。NBT 运输超时为 4 秒，但后台任务许可保持至读/解析实际结束。
- 初次解析错误结束加载状态，显示错误与显式重读；不自动重试。打开目标元信息查询失败也保留可见目标和重试入口。
- 新前端由 `cpa-fluix / gemini-3.8-flash-high` 直接修改源文件；父代理审查后由同一 Gemini 修复。未运行前端单元测试、TypeScript 检查或浏览器/headless/E2E。
- 紧凑索引/库识别轮次全量后端755通过、4项忽略（含只读审计 opt-in）；另显式执行了真实 `world/level.dat` 只读审计：解码2539289字节、230486逻辑节点、116506索引节点、最大深度19，索引容量131072条，保留分配容量7340080字节。11369项列表的末页偏移11300，返回69项直到 `[11368]`，无需放松32MiB/64层/时间限制。证据：`/data/srv/mcs/data/verification/nbt-compact-libraries/`。

## 参考

浏览 NBTExplorer（MIT，Justin Aquadro）`15b1b2891fcf29b926c9407d87d5e084dda80fa4` 的 NBT/Region 数据节点组织方式。解析器独立实现，不复制其 C# 源码；不引入新依赖。
