# auth session 接入契约

状态：第一阶段已由 `mcs-backend/src/auth.rs` 实现受保护 API 的在线 session/admin 验证、cookie 隔离与 CSRF；`api.rs` 使用可信 Actor，**不再接受 x-auth-* 身份头作为认证依据**。隔离 mock 上游的协议/拒绝路径自动测试与五组合真实 Minecraft API 验收已通过，见 [结果](../test-scripts/stage1/results.json) 和 [验收说明](../test-scripts/stage1/README.md)；**生产 Mini-Auth 真实 SSO 尚未验收**，不能等同生产部署或真实账号登录通过。配置与 JSON/错误码见 [第一阶段 API](stage1-api.md)。本文历史调研曾核查外部 mini-auth README 与 HandleSessionVerify；外部接口变化仍需重新核对。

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

当前 MCS 解析字段为 `valid`、`sub`、`username`、`roles`；不依赖 displayName/isAdmin。MCS 要求 HTTP 200、valid=true、非空 sub、roles 中明确存在 `admin`；不把“已登录”“允许访问应用”或未经应用限定的全局 admin 当作 MCS 管理员。以 roles 为授权依据，不仅检查 isAdmin。

源码确认：指定业务应用后 roles 来自该应用配置，全局 auth 超管不会隐式映射为该应用角色，因此必须在 auth 中显式配置 mcs 的 admin。

## 3. 错误与会话行为

| 情况 | MCS 行为 |
| --- | --- |
| 无 cookie / session 失效 | API 返回 401；前端提供统一登录入口 |
| 无应用访问或无 admin 角色 | 403，不回退成已登录即管理员 |
| auth 超时、不可用、响应损坏 | 503，拒绝访问；不使用永久缓存放行 |
| session 撤销或角色移除 | 后续请求拒绝，WS 在重新验证后关闭 |

当前所有已注册业务 API 每次直接验证，不持久化/缓存 session。默认调用超时 3 秒、最多 32 并发、响应体上限 64KiB；拒绝重定向，不使用环境代理。上游异常/限额耗尽 fail closed。重复同名、空或非法 session cookie 返回 401。后续若加短时缓存，必须记录 TTL 与撤销窗口，不能悄悄改变契约。

本阶段没有 WebSocket 路由；以下为未来连接生命周期设计（现有中间件已对 Upgrade 要求精确 Origin）：WebSocket 握手验证 session、admin 和 Origin；连接中建议每 30 秒重新验证，auth 失效或故障即关闭，故撤销窗口约为复验周期加请求超时。危险 WS 命令发送前再次验证；长连接不能永久复用握手时身份。

登录导航指向可信配置的 auth 登录地址，使用 URL 编码的本站回跳 URL；只能回跳固定面板源，防开放重定向。API 不把登录 HTML 当作业务 JSON 返回。不提供伪“本地退出”；退出若调用 auth，应明确说明会影响共享 SSO，会话撤销接口待核实后再接入。

## 4. 请求安全

共享域 cookie 的 SameSite 不足以防同站其他子域攻击。当前写请求要求单一精确匹配 `MCS_ALLOWED_ORIGIN` 的 `Origin` 和单一 `X-MCS-Request: 1`；JSON body 接口使用 `Content-Type: application/json`，上传接口同样校验。GET/HEAD 不产生操作副作用；不开放宽泛 credentialed CORS。WebSocket 必须校验精确 Origin。

前端不把 session 复制到 localStorage。静态页面显示与否不构成安全边界，后端所有配置、文件、日志、任务和控制台接口均需认证。Nginx auth_request 可作为额外防线，但仅其 auth-check 的应用访问结果不能代替后端 admin 检查。

## 5. 当前接口与前端后续集成

- `GET /api/me`：验证应用 admin 后返回 `authenticated`、`user_id`（auth sub）、`username`、`role: "admin"`、`app: "mcs"`；不返回 session。`/api/instances` 及所有已注册实例子路由同样受保护，`/api/health` 与静态资产公开。
- 401 页面跳转到统一登录，403 页面说明缺少 mcs admin 授权，503 页面说明认证服务不可用。
- 后台任务创建时记录 actor_sub 与动作；已开始的安全关键清理不因浏览器退出而中断，但新的任务操作必须重新验证。

## 6. 已有证据与仍需验收的范围

当前自动测试入口为 `src/auth/tests.rs` 和 `tests/stage1_api.rs`；后者使用模拟 verify 服务与受控进程。最终自动测试共 115 项通过，另有隔离 Compose 五组合真实 Minecraft 验收通过，认证上游仍是 mock，不等同生产 Mini-Auth 真实 SSO。下列包含未来 WS/真实会话撤销等要求，不是所有场景全部通过声明。

覆盖未登录、有效 admin、仅有其他角色、全局 admin 但无 mcs admin、无应用访问、过期/撤销/禁用、auth 故障、伪造身份头、跨源写请求、WS 握手与撤销。确认数据库和浏览器存储中没有 MCS 自建用户与登录 session。
