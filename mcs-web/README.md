# mcs-web

Web 前端子项目，当前仅建立职责与视觉规范，尚未初始化 npm/Vite 工程。

建议技术：React、TypeScript、Vite、Tailwind CSS。提供 MC 风格控件、实例概览、控制台、配置和数据浏览、文件、备份、任务页面。

只使用已有 auth session，不设计本地登录/注册、用户管理或多角色页面。API 同源，后端负责最终授权。像素风用于控件和短标题，不牺牲日志、代码和中文正文可读性。

- [UI 规范](../doc/ui-design.md)
- [auth 接入](../doc/auth-integration.md)
- [配置与数据](../doc/data-config-design.md)

先建立组件展示页验证交互状态，再落业务页；实际构建命令随实现补充。
