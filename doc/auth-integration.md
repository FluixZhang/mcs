# 本地账号与登录

MCS 使用自己的 SQLite 用户表，不请求外部认证服务。`usertype` 可为 `admin` 或 `normal`，只允许存在一个管理员。用户类型不参与功能授权：能登录就能使用全部面板功能。页面不展示账号信息，也没有用户或会话管理入口。

数据库升级至 schema v7，`users` 包含 `id`、唯一 `username`、`password_hash`、`usertype`、`created_at`、`updated_at`。密码以带随机盐的 PBKDF2-HMAC-SHA256 存储；会话表仅存令牌摘要，不存可直接用于登录的 Cookie。

## 首次初始化与密码重置

更新到支持本地登录的镜像后，在私密终端运行以下命令。命令通过服务的 `MCS_DATA_PATH` 打开同一份 `state/mcs.sqlite3`，不会启动第二个面板进程：

```sh
# 首次初始化（已有管理员时拒绝覆盖）
docker compose -f /data/srv/mcs/docker-compose.yml exec mcs /app/mcs-backend --init-admin

# 丢失密码时使用：保留原用户名，更换密码并撤销该管理员的既有会话
docker compose -f /data/srv/mcs/docker-compose.yml exec mcs /app/mcs-backend --reset-admin
```

无需传入用户名或密码。初始化生成 `admin-…` 随机用户名；两条命令都会在成功后打印管理员用户名和新生成的强密码。请立即存入密码管理器，不要在共享终端、CI 日志或工单中执行或粘贴输出。没有默认密码；常规启动不创建管理员。旧版共享登录账号、角色和 Cookie 不会导入。

## 浏览器与 API

- 访问面板时，匿名用户看到本站登录页；退出时撤销当前会话并返回登录页。
- `POST /api/auth/login` 接受 JSON `{"username":"…","password":"…"}`。成功后服务通过 `Set-Cookie` 设置 `mcs_session`，不需要将令牌写入浏览器存储。
- `GET /api/auth/me` 检查当前会话；`POST /api/auth/logout` 退出。无有效会话访问业务 API 返回 `401`，不会重定向到第三方站点。
- Cookie 为本站专用，`Path=/`、`HttpOnly`、`SameSite=Strict`，有效期 12 小时；当通过 HTTPS 访问（或 `MCS_ALLOWED_ORIGIN` 设为 `https://...`）时自动附带 `Secure`，直接通过 HTTP 访问时不带 `Secure` 以便浏览器正常登录。`MCS_ALLOWED_ORIGIN` 默认为 `*`（不限制部署域名与 HTTP/HTTPS），生产固定域名部署时可按需设为精确 origin（不带末尾 `/`）。
- 登录、退出和其他写操作都需要同源 `Origin` 和 `X-MCS-Request: 1`；登录请求使用 `Content-Type: application/json`。Cookie 与密码均不应记录到访问日志。

从旧网关切换时，请同步移除**本站**的 SSO 拦截与重定向，见[部署说明](deployment.md#3-从共享登录切换到本地登录)。
