# auth session 接入契约

状态：目标接入契约，完整 session/admin 授权与在线撤销验收尚未完成。当前 `mcs-backend/src/web.rs` 的 `/api/me` 要求非空 `x-auth-username`/`x-auth-user-id`，缺失或空值返回 401，不再默认 admin/2；但有效身份固定返回 admin，其他路由也未独立验证 session。当前是信任网关的身份头契约，不是完整后端 session/admin 授权：网关须先验证 session 和应用角色，剥离/覆盖客户端身份头，并阻止绕过网关直连后端。后续实现变更须据代码和拒绝路径测试重新核对。本文历史调研核查过主机 `/data/srv/build/mini-auth/README.md` 的 Session 模式及 `controllers/oidc.go` 的 HandleSessionVerify；不是本次重新验收外部 auth 服务，接口变化需重新核对。

## 1. 范围

- 认证、用户、session、应用角色均由现有 auth 服务管理。
- MCS 只有一个角色：`admin`。不维护 users、roles、passwords 或 login_sessions 表，不做注册、找回密码、用户管理页面，不签发自己的登录 cookie/JWT。
- auth 中为 MCS 注册独立 Session 模式应用，建议 client ID 为 `mcs`；关闭自动授予访问，显式授予应用访问和应用内 admin 角色。正式注册由部署步骤执行，本文不代表已创建。
- 游戏内玩家不是面板用户；审计记录外部 actor 的 sub 和显示名快照，不建立本地用户外键。

## 2. 验证链路

```text
浏览器携带 auth_session -> Nginx -> MCS Rust 认证中间件
                                      |
                        GET auth /api/session/verify
                        Cookie: auth_session=<仅该 cookie>
                        X-App-Client-ID: mcs
                                      |
                        valid=true 且 roles 包含 admin
```

已知 auth 共享 cookie 名 `auth_session`，域 `.kczhang.x`，HttpOnly、Secure、SameSite=Lax。面板需部署在可接收该 cookie 的 HTTPS 子域；跨到其他顶级域不会自动共享，不能把 Gitea 域名视为面板域名。

后端从可信配置读取 auth 内部地址（按当前实际容器名与端口核实），通过 nginx_net 服务发现访问，不使用浏览器提供的 auth 地址。不读取 auth 数据库，不在本地验证/复制 auth session 数据。

只转发所需 session cookie，固定 `X-App-Client-ID`，不透传用户指定的 client_id、Host 推断头或 X-Auth-* 身份头。不将 session 放在 URL/query、日志、错误详情或 WebSocket 参数。

当前接口成功返回 valid、sub、username/displayName、roles、isAdmin 等字段。MCS 要求 HTTP 200、valid=true、非空 sub、roles 中明确存在 `admin`；不把“已登录”“允许访问应用”或未经应用限定的全局 admin 当作 MCS 管理员。以 roles 为授权依据，不仅检查 isAdmin。

源码确认：指定业务应用后 roles 来自该应用配置，全局 auth 超管不会隐式映射为该应用角色，因此必须在 auth 中显式配置 mcs 的 admin。

## 3. 错误与会话行为

| 情况 | MCS 行为 |
| --- | --- |
| 无 cookie / session 失效 | API 返回 401；前端提供统一登录入口 |
| 无应用访问或无 admin 角色 | 403，不回退成已登录即管理员 |
| auth 超时、不可用、响应损坏 | 503，拒绝访问；不使用永久缓存放行 |
| session 撤销或角色移除 | 后续请求拒绝，WS 在重新验证后关闭 |

首版普通受保护请求直接验证，不持久化缓存 session。auth 调用需要超时和并发限制。后续若加短时缓存，必须记录 TTL 与撤销窗口，不能悄悄改变契约。

WebSocket 握手验证 session、admin 和 Origin；连接中建议每 30 秒重新验证，auth 失效或故障即关闭，故撤销窗口约为复验周期加请求超时。危险 WS 命令发送前再次验证；长连接不能永久复用握手时身份。

登录导航指向可信配置的 auth 登录地址，使用 URL 编码的本站回跳 URL；只能回跳固定面板源，防开放重定向。API 不把登录 HTML 当作业务 JSON 返回。不提供伪“本地退出”；退出若调用 auth，应明确说明会影响共享 SSO，会话撤销接口待核实后再接入。

## 4. 请求安全

共享域 cookie 的 SameSite 不足以防同站其他子域攻击。写请求要求精确 Origin 校验和非简单自定义头；JSON 接口要求合适的 Content-Type，上传接口同样校验。GET/HEAD 不产生操作副作用；不开放宽泛 credentialed CORS。WebSocket 必须校验精确 Origin。

前端不把 session 复制到 localStorage。静态页面显示与否不构成安全边界，后端所有配置、文件、日志、任务和控制台接口均需认证。Nginx auth_request 可作为额外防线，但仅其 auth-check 的应用访问结果不能代替后端 admin 检查。

## 5. 最小接口建议

- `GET /api/me`：验证 auth 后返回 sub、显示名、固定有效角色 admin；不返回 session。
- 401 页面跳转到统一登录，403 页面说明缺少 mcs admin 授权，503 页面说明认证服务不可用。
- 后台任务创建时记录 actor_sub 与动作；已开始的安全关键清理不因浏览器退出而中断，但新的任务操作必须重新验证。

## 6. 验收

覆盖未登录、有效 admin、仅有其他角色、全局 admin 但无 mcs admin、无应用访问、过期/撤销/禁用、auth 故障、伪造身份头、跨源写请求、WS 握手与撤销。确认数据库和浏览器存储中没有 MCS 自建用户与登录 session。
