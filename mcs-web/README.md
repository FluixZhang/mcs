# mcs-web

MCS 前端单页应用（SPA）。

前端使用 React、TypeScript、Vite 与 Tailwind CSS，通过同源 API 连接 MCS 后端。启动时先检查 `GET /api/auth/me`；未登录时显示本地用户名和密码表单，登录成功后才加载工作区数据。右上角的「退出登录」调用后端撤销当前登录。页面不保存密码或会话令牌，不提供用户或会话管理。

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
