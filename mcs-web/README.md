# mcs-web

MCS 前端单页应用（SPA）。

基于 React 19 + TypeScript + Vite + Tailwind CSS 构建的**交互原型**（`src/App.tsx`）。当前未调用后端 API，也未建立 WebSocket；实例、指标、身份、日志、配置、玩家、备份与任务均为本地演示数据，按钮仅改变 React 状态或显示提示，不执行真实服务器操作。

`src/demo-data.ts` 集中定义日志、配置和背包演示数据及其类型；`App.tsx` 保留页面与本地交互，演示值不是运行时服务配置。

已包含的视觉与布局原型：
- 经典 MC 3D 浮雕凹凸按钮（Green 草方块主要动作、Red 红石危险操作、Gray 石质中性操作）；
- 经典物品槽位（Item Slot）与 3x9 玩家背包网格；
- 原生 MC 悬浮 Tooltip（紫色边框与渐变底色）；
- 控制台样式日志列表、配置表单/源码展示切换、玩家背包展示、备份与任务列表。

页面中的 “WebSocket Connected”“NeoForge Bridge Ready”、保存成功/快照提示等是演示文案，不能作为已接入或已持久化的证据。源码模式实际使用 `<pre>` 展示，尚未集成 Monaco；ANSI 解析、真实文件保存、NBT 数据读取与认证授权也未由此原型实现。相关目标保留在 [UI 规范](../doc/ui-design.md) 与专题设计中。

## 本地开发与构建

```bash
# 安装依赖
npm ci

# 启动开发服务器 (支持 HMR 热更新)
npm run dev

# 编译生产产物 (输出至 dist/，供 mcs-backend 编译嵌入)
npm run build
```

以上命令在 `mcs-web/` 下执行。Vite 开发服务默认监听 `0.0.0.0:3000`（`vite.config.ts`），目前没有 `/api` 开发代理。`npm run build` 是 Vite 打包，不包含独立 TypeScript 类型检查；需要时执行 `npx tsc --noEmit`。生产资产更新后须重新构建后端 release 二进制才能更新内嵌页面。
