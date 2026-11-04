# mcs-web

MCS 前端单页应用（SPA）。

基于 React 19 + TypeScript + Tailwind CSS 构建，提供沉浸式的 Minecraft 像素视觉风格体验：
- 经典 MC 3D 浮雕凹凸按钮（Green 草方块主要动作、Red 红石危险操作、Gray 石质中性操作）；
- 经典物品槽位（Item Slot）与 3x9 玩家背包网格；
- 原生 MC 悬浮 Tooltip（紫色边框与渐变底色）；
- 服务器控制台 ANSI 日志流、配置中心（表单与 Monaco 源码切换）、世界数据与玩家详情面板。

## 本地开发与构建

```bash
# 安装依赖
npm install

# 启动开发服务器 (支持 HMR 热更新)
npm run dev

# 编译生产产物 (输出至 dist/，供 mcs-backend 编译嵌入)
npm run build
```
