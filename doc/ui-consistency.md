# 前端 UI 一致性规范与全站页面/弹层实施清单 (UI Consistency Specification & Implementation Audit)

本文档制定 MCS 前端全站 UI 设计 Token、尺寸语义与排版层级规范，并对全站所有主页面、子页面、抽屉、下拉选单及弹窗（含 WorkspaceDialog 继承与自建弹层）进行逐项盘点与实施记录。

---

## 1. 实际环境与模型确认

- **PI_PROVIDER**: `cpa-fluix`
- **PI_MODEL**: `gemini-3.8-flash-high`（Gemini 3.8 模板模型，确认为本任务实际工作模型，无隐式替换）
- **构建工具**: Vite v8.3.5 / Tailwind CSS v4

---

## 2. MC 深色绿像素设计 Token 与语义系统 (Design Tokens & Semantic Classes)

MCS 前端采用统一的经典 Minecraft 深色绿像素石质主题（Dark Moss / Stone / Minecraft Aesthetic），所有视觉组件通过以下 CSS Token 与语义类进行规范：

### 2.1 色彩与变量系统 (`:root` Tokens)

| Token 变量 | 颜色值 | 用途说明 |
|---|---|---|
| `--mc-bg-canvas` | `#121411` | 页面最底层画布背景，配合 16px 径向微像素噪点点阵 |
| `--mc-bg-panel` | `#242823` | 一级面板 / 弹窗外壳主背景色，已接轨 `.mc-panel` |
| `--mc-bg-panel-sub` | `#1a1e18` | 二级子面板、弹窗 Header / Footer、表格头背景色，已接轨 `.mc-panel-sub` |
| `--mc-bg-panel-dark` | `#151813` | 强调暗区、只读代码区、输入框底色，已接轨 `.mc-card` |
| `--mc-bg-input` | `#121610` | 表单输入控件底色，已接轨 `.mc-input`, `.mc-select` |
| `--mc-bg-hover` | `#2b3327` | 可交互项鼠标悬浮高亮色 |
| `--mc-border-dark` | `#10120f` / `#000000` | 外边框黑线，MC 浮雕外阴影 |
| `--mc-border-light` | `#52594e` / `#4d5448` | MC 浮雕内凸阴影（顶部与左侧浅色线） |
| `--mc-border-shadow` | `#171a16` | MC 浮雕内凹阴影（底部与右侧深色线） |
| `--mc-accent-green` | `#6eb553` / `#55ff55` | 主功能高亮、成功状态、运行中、主保存按钮 |
| `--mc-accent-gold` | `#e5c158` | 像素标题、提示高亮、警告状态、活动选中边框 |
| `--mc-accent-red` | `#ff6b6b` / `#8c3232` | 危险操作按钮、崩溃状态、错误提示红底 |
| `--mc-accent-blue` | `#6cdbf0` / `#79b8ff` | 配置文件标记、Beta发布、信息类高亮 |
| `--mc-text-primary` | `#e8ece1` / `#e8ede3` | 主文本正文字色 |
| `--mc-text-secondary` | `#cad8c2` / `#bdc7b7` | 次级说明文案字色 |
| `--mc-text-muted` | `#8e9988` / `#717d6b` | 辅助标签、元数据、微小说明字色 |

### 2.2 字体排版层级 (Typography Hierarchy)

- **像素字 (`font-pixel` / `'Press Start 2P', monospace`)**：
  - **严格受限使用**：仅用于标题（`mc-section-title`, `mc-dialog-title`，11px~14px）、短动作按钮大写标签（10px~11px）、版本与状态徽标（8px~10px）。
  - **禁止滥用**：严禁用于长篇中文说明、多行表格正文、日志与配置内容。
- **系统正文字体 (`system-ui` / `sans-serif`)**：
  - 用于全站长中文说明、表单描述、弹窗正文提示、折叠面板正文，保持最高阅读可读性。
- **等宽代码字体 (`font-mono-code` / `'JetBrains Mono', monospace`)**：
  - 用于实例 ID、文件路径、哈希值 (SHA-1/SHA-512)、环境变量名/值、JVM 参数、运行日志及终端输出。

### 2.3 共享界面语义类 (Shared UI Semantic Classes)

- `.mc-page-header`：页面顶部主标题栏（带 `flex-wrap: wrap` 防窄屏挤压，石质面板底色与底边黑线）。
- `.mc-section-header`：面板内部分区标题栏（深绿石质底色 + 黑底边线）。
- `.mc-section-title`：区域像素金黄色标题（统一字号与间距）。
- `.mc-card`：次级面板卡片，统一深色石质暗底与黑色边框。
- `.mc-stat-card`：指标与运行度量卡片（用于 HomePanel 核心指标、InstallPipeline 缓存命中等）。
- `.mc-toolbar`：紧凑操作工具栏（带自适应换行与统一间距）。
- `.mc-empty-state`：统一空态容器（居中对齐、等宽字体、协调灰色调）。
- `.mc-form-label`：统一表单字段描述标签。
- `.mc-select`：经典 MC 凹陷下拉框，样式与 `.mc-input` 统一。
- `.mc-pill` (`.mc-pill-green`, `.mc-pill-yellow`, `.mc-pill-red`, `.mc-pill-gray`)：状态徽标药丸。

### 样式层级约定

- 新增页面、工具栏、卡片、标签及弹窗默认样式位于 `@layer components`，允许调用处的 Tailwind 间距、边框、对齐和响应式工具类覆盖。原生 dialog 的隐藏、定位及视口边界保护单独保留优先级。
- 既有 `.mc-input` / `.mc-btn` 不在本轮整体迁移层级；确需覆盖旧默认值的调用点采用局部显式修饰，避免全站连带改变。

---

## 3. 弹层与子页面尺寸语义标准 (Sizing Semantics)

| 语义分类 | 典型宽度 / 高度 | 适用场景 | 布局特性与容器规范 |
|---|---|---|---|
| **Compact (紧凑确认)** | `max-w-md` (~448px) | 删除实例、原始配置覆盖保存、清理缓存 Dry-run、模组启用/停用/删除确认、单项破坏性确认 | 结构紧凑，强调警告信息，底栏右对齐取消/确认；原生 `<dialog>` 在移动端保留两侧边距（`width: calc(100% - 2rem)`） |
| **Default (标准弹窗)** | `max-w-3xl` (~768px) | 桥接模组手动选择、启动参数只读查看、文件上传/重命名/新建操作、任务详情 | 居中显示，包含标准 Header、滚动 Body、标准边距与底部操作栏 |
| **Wide (宽屏对比/列表)** | `max-w-6xl` (~1152px) | 文件比较改动 (Diff View)、服务端版本与本地编辑双栏对比、客户端停用级联列表预览、日志全屏查看器 | 双栏或宽表格并排展示，最大高度自适应屏幕（`max-height: calc(100dvh - 2rem)`） |
| **Detail (大屏拆分详情)** | `max-w-[1440px]`<br>`h-[calc(100dvh-2rem)]` | 社区整合包详情浏览、平台模组浏览详情、模组富文本详细介绍 | 视口大尺寸工作台，左主内容（富文本/版本列表）+ 右侧粘性信息面板（Sticky Sidebar）；同时显式声明 `height` 与 `max-height` 规避 UA 冲突 |
| **Fullscreen (全屏向导/工作台)** | `w-screen h-[100dvh]`<br>`max-w-none` | 新建服务端与整合包安装向导 (`ModpackInstallerModal`)、文件管理器全屏沉浸模式 (`FileManager.tsx`) | 占满全视口（`100vw` / `100dvh`），定制化顶部导航与底栏操作区 |
| **Drawer (侧边抽屉)** | `w-[420px]~[480px]`<br>高度占满 | 后台实时任务抽屉 (`TaskDrawer`) | 固定在工作区右侧，可折叠收起为 40px 紧凑图标边栏，内部支持滚动日志流 |
| **Dropdown (悬浮选单)** | `w-[26rem]` 浮动层 | 实例切换下拉列表 (`InstanceSelector`) | 基于触发按钮定位，点击外部或选项后自动关闭，内部单项高亮与状态光点 |

### 3.1 原生 Dialog 与自建 Overlay 隔离机制说明

- **原生 `<dialog>` 专用规则**：
  - 显式声明 `dialog.mc-dialog-surface:not([open]) { display: none !important; }`，彻底防止 `display: flex` 覆盖浏览器原生 `<dialog>` 在未打开状态下的隐藏机制。
  - 原生 `<dialog>` 保持 `position: fixed; inset: 0; margin: auto;`。
  - 原生 `<dialog>` 在小屏非全屏模式下保留两侧边距（`width: calc(100% - 2rem)`），非全屏模式不霸屏贴边。
  - 内部 Flex 收缩链规范：外壳 `max-h-[calc(100dvh - 2rem)]` -> 内层容器 `flex-1 min-h-0 overflow-hidden` -> 头部 `shrink-0` -> 内容区 `flex-1 min-h-0 overflow-y-auto`，确保长内容下头部与底部操作栏绝不被挤出视口。
- **自建 Overlay 规则**：
  - `div.mc-dialog-surface` 采用 `position: relative`，不触碰内部 Escape/点击冒泡拦截逻辑。
  - 维持自建弹层的遮罩行为，避免擅自增加非预期的背景点击关闭逻辑。

---

## 4. 全站页面、子组件与弹层实施清单 (Implementation Matrix)

| # | 组件 / 文件路径 | 元素 / 功能区 | 尺寸 / 形态 | 实际改动 (Actual Changes Made) | 迁移共享类 / Token 继承 | 保留已有样式 (具体理由) |
|---|---|---|---|---|---|---|
| 1 | `App.tsx` | 全局确认弹窗 (`dialogInfo`) | Compact 弹窗 | 给 `<WorkspaceDialog>` 显式传入 `compact` 与 `danger` 属性，统一红/绿动作按钮 | `WorkspaceDialog` (`compact`, `danger`), `.mc-btn-gray`, `.mc-btn-red` | 保留原有 `dialogInfo.onConfirm` 触发与清空逻辑 |
| 2 | `App.tsx` | 全局 Toast 提示 | 悬浮卡片 | 确认悬浮层位置与像素信息图标协调 | `.mc-panel`, `.font-pixel`, `.mc-scrollbar` | 保留原有右下角固定浮动定位与自动计时消失机制 |
| 3 | `components/layout/InstanceSelector.tsx` | 实例下拉浮动选单 | 悬浮 Dropdown | 检查外壳与列表项，统一列表内实例状态徽标与边框高亮 | `.mc-panel`, `.mc-panel-sub`, `.font-pixel`, `--mc-accent-green` | 保留原有定位绝对布局与基于 useRef/mousedown 的外部点击关闭机制 |
| 4 | `components/layout/InstanceSidebar.tsx` | 实例左侧基本信息栏 | 折叠边栏 | 展开/收起按钮迁移 `.mc-btn-gray !p-1`；整合包信息与运行环境子卡片迁移 `.mc-card` | `.mc-panel`, `.mc-panel-sub`, `.mc-card`, `.mc-btn-gray` | 保留双概念（整合包元数据 vs 实际运行事实）严格拆分渲染的业务结构 |
| 5 | `components/admin/SystemAdminPage.tsx` | 系统管理全屏主界面 | 全屏页面 | 页面 Header 迁移至 `.mc-page-header flex-wrap`，确保小屏响应式自适应换行 | `.mc-page-header`, `.mc-panel-sub`, `.font-pixel` | 保留左侧子导航（`AdminSectionDef`）与 Mini-Auth 身份卡片既有交互 |
| 6 | `components/admin/DataAdminSection.tsx` | 后端全局数据管理主面板 | 面板主视图 | Header 迁移至 `.mc-section-header`；标题迁移至 `.mc-section-title`；工具栏迁移至 `.mc-toolbar`；空态迁移至 `.mc-empty-state` | `.mc-section-header`, `.mc-section-title`, `.mc-toolbar`, `.mc-empty-state`, `.mc-btn` | 保留 Dry-run 试运行统计确认面板原位展开布局与有界截断扫描业务逻辑 |
| 7 | `components/workspace/ConfigPanel.tsx` | 系统全局配置中心 | 面板主视图 | Header 迁移至 `.mc-section-header`；标题迁移至 `.mc-section-title`；搜索栏迁移至 `.mc-toolbar`；枚举下拉迁移至 `.mc-select`；空态迁移至 `.mc-empty-state` | `.mc-section-header`, `.mc-section-title`, `.mc-toolbar`, `.mc-select`, `.mc-empty-state` | 保留基于分组与只读原因的表单分组渲染，未修改脏检查与网络写策略 |
| 8 | `components/workspace/ServiceConfigPanel.tsx` | 实例 server.properties 配置 | 面板主视图 | Header 迁移至 `.mc-section-header flex-wrap`；标题迁移至 `.mc-section-title`；全部配置搜索栏迁移至 `.mc-toolbar`；枚举字段下拉迁移至 `.mc-select` | `.mc-section-header`, `.mc-section-title`, `.mc-toolbar`, `.mc-select` | 保留常用配置/全部配置/原始文件三标签页切换结构与原始行号/字节数统计 |
| 9 | `components/workspace/ServiceConfigPanel.tsx` (1146行) | 原始配置覆盖保存确认 | Compact 弹窗 | 外壳迁移为 `.mc-dialog-overlay` + `.mc-dialog-surface mc-dialog-compact`，结构规范为 Header/Body/Footer；去掉遮罩层非预期 onClick，保留 X 与取消按钮受控 disabled | `.mc-dialog-overlay`, `.mc-dialog-surface`, `.mc-dialog-compact`, `.mc-dialog-header`, `.mc-dialog-body`, `.mc-dialog-footer` | 保留绕过 Schema 校验的警告文本与相同未修改提示 |
| 10 | `components/workspace/JvmParametersPanel.tsx` | JVM 启动参数配置面板 | 面板主视图 | 面板头部迁移至 `.mc-section-header`；标题迁移至 `.mc-section-title`；初始堆/最大堆卡片迁移至 `.mc-card`；底部操作区迁移至 `.mc-toolbar justify-end` | `.mc-section-header`, `.mc-section-title`, `.mc-card`, `.mc-toolbar`, `.mc-btn` | 保留调优参数动态行增删、来源标记、只读锁展示与行内切换推荐 Java 提示框 |
| 11 | `components/workspace/BridgeFilesPanel.tsx` | Bridge 构建文件管理面板 | 面板主视图 | 头部迁移至 `.mc-section-header`；标题迁移至 `.mc-section-title`；过滤栏迁移至 `.mc-toolbar`；空态迁移至 `.mc-empty-state` | `.mc-section-header`, `.mc-section-title`, `.mc-toolbar`, `.mc-empty-state`, `.mc-btn` | 保留行内展开条目详情（多版本列表、SHA-256、大小）与行内删除确认面板 |
| 12 | `components/workspace/HomePanel.tsx` | 实例主页仪表板 | 主控工作区 | 核心指标区、Hero 卡片全面接轨 Token 变量；控制按钮统一 `.mc-btn-green`/`.mc-btn-red`/`.mc-btn-gray` 浮雕语义 | `.mc-panel`, `.mc-panel-sub`, `.mc-btn`, `.font-pixel`, `.font-mono-code` | 保留 TPS/MSPT 双指标展示、JVM 堆内存经验条及多维度方块卡片既有网格响应式排版 |
| 13 | `components/workspace/HomePanel.tsx` (1378行) | 桥接模组选择/更换弹窗 | Default 弹窗 | 外壳迁移为 `.mc-dialog-overlay` + `.mc-dialog-surface mc-dialog-default`，内部结构拆分为 Header/Body/Footer，标题使用 `.mc-dialog-title`，关闭按钮使用 `.mc-btn-gray` | `.mc-dialog-overlay`, `.mc-dialog-surface`, `.mc-dialog-default`, `.mc-dialog-header`, `.mc-dialog-body`, `.mc-dialog-footer` | 保留四格环境参数卡片、工件表格单选及卸载/安装逻辑 |
| 14 | `components/workspace/HomePanel.tsx` (1625行) | 启动参数预览弹窗 | Default 弹窗 | 外壳迁移为 `.mc-dialog-overlay` + `.mc-dialog-surface mc-dialog-default`，规范 Header/Body，底部新增标准 `.mc-dialog-footer` 与关闭按钮 | `.mc-dialog-overlay`, `.mc-dialog-surface`, `.mc-dialog-default`, `.mc-dialog-header`, `.mc-dialog-body`, `.mc-dialog-footer` | 保留只读结构化 JVM 配置与只读环境映射参数展示 |
| 15 | `components/workspace/HomePanel.tsx` (1785行) | 删除实例危险确认弹窗 | Compact 弹窗 | 外壳迁移为 `.mc-dialog-overlay` + `.mc-dialog-surface mc-dialog-compact`，Header 迁移至 `.mc-dialog-header-danger`，标题迁移至 `.mc-dialog-title-danger` | `.mc-dialog-overlay`, `.mc-dialog-surface`, `.mc-dialog-compact`, `.mc-dialog-header-danger`, `.mc-dialog-title-danger` | 保留不可逆高风险警告红框与异步提交 loading 按钮状态 |
| 16 | `components/workspace/ConsolePanel.tsx` | 运行终端主视口 | 终端工作区 | 顶部状态栏迁移至 `.mc-section-header`；标题迁移至 `.mc-section-title`；清屏按钮迁移至 `.mc-btn-gray`；底部输入栏与按钮统一边框与焦点环 | `.mc-section-header`, `.mc-section-title`, `.mc-btn-gray`, `.mc-btn-green`, `.mc-input` | 保留黑底终端等宽字体换行、自动滚动到底部及 Tab 自动补全候选浮层键盘拦截逻辑 |
| 17 | `components/workspace/EventsPanel.tsx` | 运行事件时间线 | 双栏视图 | 头部迁移至 `.mc-section-header flex-wrap`；标题迁移至 `.mc-section-title`；按钮统一 `.mc-btn-gray` | `.mc-section-header`, `.mc-section-title`, `.mc-btn-gray`, `.mc-panel-sub` | 保留左侧事件列表与右侧操作日志/运行日志分栏联动及活动操作轮询机制 |
| 18 | `components/workspace/OperationLog.tsx` | 历史操作日志组件 | 嵌套日志栏 | 头部工具栏与跟随按钮保持紧凑尺寸，内容滚动区对齐 `.mc-scrollbar` | `.mc-btn-gray`, `.mc-scrollbar`, `.font-mono-code` | 保留自动跟随滚动（Auto Follow）与滚动距离阈值计算逻辑 |
| 19 | `components/tasks/TaskDrawer.tsx` | 任务列表右侧抽屉 | 侧边抽屉 | 抽屉容器与折叠条全面接轨 Token 变量，安装进行中会话卡片与微进度条统一 | `.mc-panel`, `.mc-panel-sub`, `.font-pixel`, `.font-mono-code` | 保留折叠为 40px 紧凑侧边栏与展开为 420~480px 抽屉的双态交互 |
| 20 | `components/tasks/TaskDrawer.tsx` (259行) | 任务详情与实时日志弹窗 | Default 弹窗 | 外壳迁移为 `.mc-dialog-overlay` + `.mc-dialog-surface mc-dialog-default`，规范 Header/Body/Footer；新增底部关闭按钮 | `.mc-dialog-overlay`, `.mc-dialog-surface`, `.mc-dialog-default`, `.mc-dialog-header`, `.mc-dialog-body`, `.mc-dialog-footer` | 保留键盘 Escape 监听、焦点记忆恢复（restoreRef）与日志流最新行自动置底 |
| 21 | `components/tasks/ManualModsPanel.tsx` | 人工介入补齐受限模组面板 | 介入告警卡片 | 检查其深琥珀警示卡片设计，按钮统一使用 `.mc-btn-green` 与 `.mc-btn-gray` 浮雕语义 | `.mc-btn-green`, `.mc-btn-gray`, `.font-mono-code` | 保留已处理项折叠、文件校验说明、Modrinth 自动同步及多文件选择上传交互 |
| 22 | `components/tasks/TaskResultView.tsx` | 结构化任务结果展示 | 键值列表视图 | 检查各任务类型（import/installation）结果行排版，空态对齐等宽灰色文本 | `.font-mono-code`, `.font-pixel` | 保留按任务类型分流解析与未知字段兜底渲染的只读视图能力 |
| 23 | `components/installer/BaseLoaderPicker.tsx` | 官方原版与加载器独立选择器 | 双栏向导步骤 | 检查双栏选择列表，当前选中项高亮绿边与 Java 推荐主版本提示保持协调 | `.mc-scrollbar`, `.font-mono-code`, `.font-pixel` | 保留 Mojang 官方源与各 Loader 官方源拉取加载逻辑及切换版本清空机制 |
| 24 | `components/installer/ImportWorkflow.tsx` | 本地整合包导入分析步骤 | 流水线阶段卡片 | 检查上传进度条与后端日志终端视口，按钮统一 `.mc-btn-gray` 与 `.mc-btn-red` | `.mc-btn-gray`, `.mc-btn-red`, `.mc-progress-bar`, `.font-mono-code` | 保留分析状态机（queued/running/blocked/ready/failed/cancelled）流控处理 |
| 25 | `components/installer/InstallConfigForm.tsx` | 实例安装参数确认表单 | 表单卡片 | 表单标签迁移至 `.mc-form-label`；输入框迁移至 `.mc-input`；按钮对齐 `.mc-btn-green` | `.mc-form-label`, `.mc-input`, `.mc-btn-green` | 保留只读服务端检测信息（MC版本/Loader/Java版本）、EULA同意与冲突校验提交流程 |
| 26 | `components/installer/InstallPipelineDashboard.tsx` | 实例部署流水线看板 | 实时仪表板 | CAS 缓存命中、网络流量与流水线状态指标卡片迁移至 `.mc-stat-card` | `.mc-stat-card`, `.mc-progress-bar`, `.font-mono-code`, `.font-pixel` | 保留各步骤状态指示灯（排队/执行/成功/失败）与实时语义日志自动滚动机制 |
| 27 | `components/installer/ModpackInstallerModal.tsx` | 新建服务端与整合包向导 | Fullscreen 向导 | 顶部 Header 与底部 Footer 统一对齐 Token 变量与 `.mc-btn-gray` 浮雕按钮 | `role="dialog"`, `.mc-btn`, `.font-pixel`, `.font-mono-code` | 保留全屏 5 步向导（TYPE/SELECT/ANALYZE/CONFIRM/INSTALL）状态流与后台最小化逻辑 |
| 28 | `components/installer/ModpackDetailModal.tsx` | 整合包详情与版本选择 | Fullscreen 弹窗 | 顶部 Header 迁移至 `.mc-dialog-header`；标题迁移至 `.mc-dialog-title`；关闭按钮迁移至 `.mc-btn-gray` | `.mc-dialog-header`, `.mc-dialog-title`, `.mc-btn-gray`, `.mc-scrollbar` | 保留右侧 Sticky 版本选择侧栏、富文本介绍渲染与包含模组分页搜索布局 |
| 29 | `components/catalog/ModCatalogDialog.tsx` | 平台模组目录主弹窗 | Detail / Fullscreen | 继承 `WorkspaceDialog` (`layout="detail" fullscreen`)，具备完整 Token 体系支持 | `WorkspaceDialog` (`layout="detail" fullscreen`) | 保留多平台切换（CurseForge/Modrinth）、复杂高级条件组及分页查询业务 |
| 30 | `components/catalog/CatalogDetail.tsx` | 模组详情展示弹窗 | Detail / Fullscreen | 继承 `WorkspaceDialog` (`layout="detail" fullscreen`) | `WorkspaceDialog` (`layout="detail" fullscreen`) | 保留模组版本折叠项、依赖模组列表及外部项目链接安全跳转机制 |
| 31 | `components/catalog/CatalogUi.tsx` | 外部链接提示弹窗 | Compact 弹窗 | `<WorkspaceDialog>` 显式赋予 `compact` 属性 | `WorkspaceDialog` (`compact`) | 保留地址只读输入框、点击全选、复制提示与不自动跳转的链接确认交互 |
| 32 | `components/workspace/LogsPanel.tsx` (329行) | 运行日志查看器 | Wide 弹窗 | 继承 `WorkspaceDialog` (`wide`) | `WorkspaceDialog` (`wide`) | 保留运行时间/文件大小元数据栏、刷新操作及等宽日志视口 |
| 33 | `components/workspace/ModsPanel.tsx` | 模组管理中 5 个弹窗 | Compact / Wide / Detail | 客户端停用级联预览赋予 `wide`；单模组操作与清理同步信息赋予 `compact danger`；外部链接赋予 `compact` | `WorkspaceDialog` (`wide`, `compact`, `danger`, `layout="detail"`) | 保留级联停用依赖分析列表、诊断问题过滤器及平台关联模组富文本阅读视图 |
| 34 | `components/workspace/files/FileManager.tsx` | 文件管理系统及 6 个弹窗 | Fullscreen / Wide / Compact | 全屏模式保持 `fullscreen layout="detail"`；改动对比与服务器对比保持 `wide`；未保存离开拦截赋予 `compact danger`；单文件操作按类型适配 `compact`/`danger` | `WorkspaceDialog` (`fullscreen`, `wide`, `compact`, `danger`) | 保留全屏沉浸式工作台、面包屑导航、文件列表、轻量 textarea 编辑与冲突恢复逻辑 |

---

## 5. 工程约束与验证边界说明 (Engineering Constraints & Verification Boundary)

1. **构建验证范围与局限**：
   - 使用 `npm --prefix mcs-web run build` 验证 Vite 生产打包；通过不表示没有体积提示，也不代表经过 TypeScript 类型检查或实际浏览器渲染验收。
   - **明确边界声明**：本项目遵循指令禁止了前端单元测试、TypeScript 严格检查与无头浏览器/E2E 测试。构建通过确认了语法与打包无误，不等于真实的完整端到端无头浏览器测试验收。
2. **零新增虚构功能**：
   - 任务抽屉与日志仅消费后端既有 API 与 SSE/轮询接口，严禁且未新增任何无后端支持的占位按钮或假功能。
3. **严格业务逻辑保护执行**：
   - 绝未修改任何网络请求路径（URL）、HTTP 谓词（GET/POST/PUT/DELETE）、DTO 协议字段或请求 Header（`X-MCS-Request`）。
   - 状态机（安装分析阶段、运行态、中断恢复态）、版本控制 `revision`、防重放保护、文件脏检查（`pendingLeave`）逻辑未作为本轮修改目标；静态复核不能替代运行验证。
   - `mc-bridge` 与 `mcs-backend` 代码完全未受触碰。
