# 第一阶段应用层：实例 API、认证与恢复契约

状态：本轮已实现应用层与 HTTP 接入；**隔离 Compose 环境五组合真实服 API 验收通过，自动测试 115 项通过（100 lib + 5 binary + 10 API）**。认证上游为隔离 mock，未验收生产 Mini-Auth 真实 SSO；未部署生产。真实服结果与限制见 [results.json](../test-scripts/stage1/results.json) 和 [验收 README](../test-scripts/stage1/README.md)。本文以 `mcs-backend/src/{api,auth,main,web}.rs`、`src/application/` 和实例核心代码为依据；未来设计仍见其他专题。

## 1. 阶段边界

- 真实接口：注册已有本地实例、列表、详情、预飞检查、启动、停止、运行记录、显式恢复，以及在线 session/admin 鉴权。
- `Application` 持有可替换的 `Arc<dyn ApplicationStore>`；启动入口装配 `SqliteStore`、实例核心管理器与周期对账。SQLite **只持久化本阶段应用实例和运行记录**，不是 ConfigStore、JVM、Fetcher、Installer、备份、任务等所有核心存储均已迁移。
- 子进程所有权仍由 `ModpackInstanceManager` 持有，不由数据库 PID 决定。应用不执行任意 shell、不接受任意 argv/env、不自动下载安装服务端、不替管理员接受 EULA。
- 本阶段无受管 Bridge 安装/启用 API。普通启动的 `running` **只表示成功 spawn 受管进程，不表示 Minecraft 游戏 ready、端口可连接、世界已加载或 Bridge 在线**。
- Web 仍是模拟交互原型，本轮不改前端。配置/NBT/备份/安装/控制台 WS 等核心能力不因此自动变成已接入的 HTTP 功能。
- 默认 `LinuxProcessInspector` 使用 Linux `/proc` 的可见进程证据；同 UID 的 `/proc/<pid>/cwd` 无权读取时 fail closed，不以“看不见”推断已停止。部署需独立 PID namespace（Compose 默认，不使用 `pid: host`）与专用服务 UID，避免共享宿主/CI 同 UID 的不透明进程影响检查。测试通过代码注入 `ProcessInspector` 隔离无关 CI 进程，**不是环境变量后门**，生产入口始终装配默认检查器。
- 恢复依赖管理员显式确认与可见进程证据，不保证识别换 cwd 且未记录身份的未知孤儿或管理其后代；实例树须由本服务独占管理，不宣传完整进程树隔离或跨平台恢复。生产 Compose 尚未适配本轮配置，**本轮不部署生产**。

## 2. 启动配置

本轮启动配置清单必须同时考虑 auth 三项和管理员数据路径，不能只设置 `PORT` 后运行。服务配置应维护在 **`/data/srv/mcs/docker-compose.yml` 专用编排文件**，禁止在源码/build 目录直接运行宿主后端二进制或启动服务。下例仅为待审核合并的 Compose environment/network 片段，地址为占位值，不是完整可部署配置；生产 Compose 尚未更新，本轮不部署。

```yaml
services:
  backend:
    environment:
      HOST: "0.0.0.0"
      PORT: "8080"
      RUST_LOG: "info"
      MCS_AUTH_VERIFY_URL: "http://mini-auth:8080/api/session/verify"
      MCS_AUTH_CLIENT_ID: "mcs"
      MCS_ALLOWED_ORIGIN: "https://mc.example.test"
      MCS_DATABASE_PATH: "/data/srv/mcs/data/state/mcs.sqlite3"
      MCS_INSTANCES_ROOT: "/data/srv/mcs/data/instances"
      MCS_JAVA_ROOTS: "/data/srv/mcs/data/runtimes/java:/usr/lib/jvm"
    networks:
      - nginx_net
    # 不声明 ports，包括 127.0.0.1 映射；入口由 Nginx 反代。
networks:
  nginx_net:
    external: true
```

片段未包含镜像、专用 UID、Java、持久卷等完整运行要求；数据路径必须对应实际容器挂载，示例并不自动创建挂载。正式部署规则见 [部署约束](deployment.md)，隔离验收统一入口与 EULA 要求见 [stage1 README](../test-scripts/stage1/README.md) 的 `run.sh`；测试 runner 不是生产部署命令。

| 变量 | 当前行为/约束 |
| --- | --- |
| `MCS_AUTH_VERIFY_URL` | 必填；可信服务端指定的 http(s) verify URL；拒绝用户名、密码、query、fragment；内部地址按实际网络核实 |
| `MCS_AUTH_CLIENT_ID` | 必填、非空、无首尾空白，禁止 `auth`（其代表全局角色）；必须是独立业务应用，如 `mcs` |
| `MCS_ALLOWED_ORIGIN` | 必填，精确 http(s) origin，如 `https://mc.example.test`；无路径或末尾 `/`，不支持通配符 |
| `MCS_DATABASE_PATH` | 绝对 SQLite 文件路径；当前代码未设置时默认 `/data/srv/mcs/data/state/mcs.sqlite3`，显式空值错误；应在运行配置中明确设置 |
| `MCS_INSTANCES_ROOT` | 绝对实例根；当前未设置默认 `/data/srv/mcs/data/instances`，显式空值错误；每个实例必须严格位于根目录内，不能使用根本身 |
| `MCS_JAVA_ROOTS` | 用系统路径分隔符分隔的绝对目录；Linux 使用 `:`；当前未设置默认 `/data/srv/mcs/data/runtimes/java` 与 `/usr/lib/jvm`，不接受空列表/相对路径；按隔离运行环境显式配置 |
| `HOST` / `PORT` | 默认 `0.0.0.0` / `8080`；HOST 为 IP 文字值，PORT 为 `0..65535`，无效/空设置启动报错；0 表示系统分配端口 |
| `RUST_LOG` | 日志过滤配置；禁止记录 session/cookie，排障不应开启泄露凭据的自定义 HTTP 日志 |

数据路径的默认值是当前实现事实，不等于已满足生产挂载。容器内必须配置**容器可见路径**，不能照抄仅宿主可见的绝对路径。数据库须位于实例树外；其父目录按需创建。实例目录和 Java/入口文件必须预先存在，具有服务用户所需权限。根目录不是恶意模组隔离边界，仅运行可信服务端与模组。

启动顺序：解析监听与 auth 配置 → 构建在线认证客户端 → 读取应用路径 → 打开/迁移 SQLite → 获取两个 supervisor 排他锁并恢复实例元数据 → 绑定 HTTP → 启动约 100ms 周期对账。启动失败不降级为演示数据或无认证 API。锁分别位于 **canonical 数据库路径**替换扩展名后的 `.supervisor.lock` 和 **canonical instances root** 下的 `.mcs-supervisor.lock`；同数据库的路径别名、以及不同数据库共用同实例根均不能绕过互斥。它们不是不同根/不同数据库之间的全局进程树隔离机制。

SQLite 使用 schema `user_version=1`、WAL、外键、5 秒 busy timeout，数据库操作在 blocking pool 执行；拒绝高于当前支持的 schema。实例与运行状态通过事务更新。注册时 canonicalize 实例目录并固定 canonical_dir；后续更新要求目录字符串与注册值完全一致，不能通过更新迁移实例目录。状态更新不重新访问磁盘或依赖实例目录仍存在，避免丢失挂载/目录后无法持久化崩溃及停止信息；但 start/preflight/recover 仍有各自路径有效性检查。不要只复制运行中的单个 `.sqlite3` 文件而忽略 WAL；生产备份迁移策略另行验收。

## 3. 在线鉴权与 CSRF

公开端点为 `GET /api/health` 和静态 SPA。下表全部业务端点（包括 `/api/me`）都经过 `auth.rs`：

1. 从 Cookie 中仅取一个非空合法 `auth_session`；缺失、空、非法值或重复同名 session cookie 返回 401。
2. 写请求要求**恰好一个**精确匹配 `MCS_ALLOWED_ORIGIN` 的 `Origin`，以及**恰好一个** `X-MCS-Request: 1`；错误或缺失返回 403。GET/HEAD/OPTIONS 不要求该写请求头；未来 WebSocket upgrade 也要求 Origin，但本阶段没有 WS 路由。
3. 每次业务请求在线 GET 配置的 verify URL，仅发送 `Cookie: auth_session=<值>` 与服务端固定的 `X-App-Client-ID`。不转发其他 cookie、客户端身份头或客户端指定应用范围。
4. 只接受 HTTP 200、合法 JSON、`valid=true`、非空 `sub` 且 `roles` 包含精确 `admin`。不以全局 `isAdmin` 或“已登录”替代应用角色；null/缺失 roles 拒绝。
5. 通过后将可信 `Actor {sub, username}` 放入 request extension，并移除客户端 `x-auth-*` 头。**不信任网关身份头**；Nginx auth_request 仅可作为额外防线。

客户端超时默认 3 秒、并发上限 32、响应体上限 64KiB；不跟随重定向、不使用环境代理、不持久化或缓存 session。auth HTTP 401/403 分别对应 401/403；其他上游状态、超时、过大/损坏响应或并发耗尽为 503。会话撤销后的新业务请求重新验证，已开始的受管生命周期变更不会因 HTTP 断连自动取消。CSRF 拒绝发生在调用 auth 之前，故跨源请求可能优先得到 403。

JSON body 使用 `Content-Type: application/json`。无需 body 的 start/stop 也必须带两个写请求头。CSRF 是精确 Origin 与非简单头防护，不是另发本地登录/CSRF cookie。当前不提供登录、登出或宽泛 credentialed CORS。

## 4. 接口清单

`{id}` 为实例 ID；下表路径中的花括号是文档记法。除 health 外均需有效应用 admin session。成功响应为 JSON，不重定向到登录 HTML。

| 方法与路径 | 成功 | 请求/响应 |
| --- | --- | --- |
| `GET /api/health` | 200 | `{ "status": "ok", "app": "mcs-backend", "version": "<Cargo包版本>" }`；不是游戏就绪探针 |
| `GET /api/me` | 200 | `{ "authenticated": true, "user_id": "<auth sub>", "username": "<auth username>", "role": "admin", "app": "mcs" }` |
| `POST /api/instances` | 201 | 注册 JSON → `StoredInstance`；不自动启动 |
| `GET /api/instances` | 200 | `StoredInstance[]`，SQLite 按 ID 排序，无分页 |
| `GET /api/instances/{id}` | 200 | 单个 `StoredInstance` |
| `GET /api/instances/{id}/preflight` | 200 | `PreflightReport`；检查失败仍可 200 且 `passed=false` |
| `GET /api/instances/{id}/runs` | 200 | 最近最多 100 条 `RunRecord[]`；按 started_at 倒序、ID 倒序打破同值，无分页参数 |
| `POST /api/instances/{id}/start` | 200 | 无需 body → 当前 `StoredInstance`；预飞失败 422 |
| `POST /api/instances/{id}/stop` | 200 | 无需 body → 当前 `StoredInstance`；已 stopped 时幂等 |
| `POST /api/instances/{id}/recover` | 200 | `{ "confirm_stopped": true }` → `StoredInstance`；不负责杀进程 |

业务请求体上限 64KiB。注册与 recover 拒绝未知 JSON 字段。无删除、更新参数、日志下载、命令执行、上传、Bridge 管理或自动安装 API；未知 `/api`、`/api/*` 返回 JSON 404，不回退 SPA。方法不匹配等路由层错误不保证与业务错误相同 JSON 形状。

### 4.1 注册与入口

注册已有 Vanilla 1.20.4 服务端示例（目录、Java 与 JAR 已由管理员准备）：

```json
{
  "id": "vanilla-1_20_4",
  "name": "Vanilla 1.20.4 隔离测试",
  "mc_version": "1.20.4",
  "loader": null,
  "instance_dir": "/data/srv/mcs/data/instances/vanilla-1.20.4",
  "java_path": "/data/srv/mcs/data/runtimes/java/temurin-17/bin/java",
  "entrypoint": { "kind": "jar", "path": "server.jar" },
  "min_memory_mb": 512,
  "max_memory_mb": 1024
}
```

- ID：1..64 字节 ASCII 字母、数字、`-`、`_`；唯一。名称非空、最多 256 字节、无控制字符。
- MC 版本：`1.x` 或 `1.x.y` 数字正式版本格式；不是 snapshot/任意字符串。
- `loader` 为 null/省略表示无 Loader（Vanilla）；枚举序列化为 `neoforge`、`forge`、`fabric`、`quilt`，**不是 `vanilla` 字符串**。枚举可解析不等于所有组合均已验收。NeoForge 不支持旧版 MC；1.12.2 应使用 Forge，不存在 NeoForge 1.12。
- `instance_dir` canonicalize 后严格位于配置根内；拒绝重复/父子嵌套实例树。注册/启动会检查有无进程 cwd 使用实例树；不要在目标树内启动排障 shell 后调用这些操作。
- `java_path` canonicalize 后须为 Java 根内名为 `java` 的文件；注册时实际执行限时 Java 版本探测并校验兼容规则。规则允许的更高 Java 不等于对应整合包已经实测。
- 入口只能是实例内相对常规路径，无绝对路径、`.`/`..`、控制字符或链接逃逸。`kind=jar` 合成为 `java -Xms... -Xmx... -jar <path> nogui`；`kind=args_file` 合成为 `java -Xms... -Xmx... @<path> nogui`，要求 Java 9+。
- 内存默认 min=512、max=1024 MiB；约束 `128 <= min <= max <= 65536`。
- 不接受客户端自定义 `argv`/`env`/shell。args file 及其引用的库仍须由管理员信任和准备，不能因路径验证而视为恶意文件执行沙箱。
- 本 API 没有 `loader_version` 字段，不执行官方版本真实性认证；确切 Loader 版本取决于管理员准备的入口与依赖、制品锁和验收日志。

NeoForge 1.20.4 / 20.4.237 的入口替换示例：

```json
{
  "id": "neoforge-1_20_4",
  "name": "NeoForge 20.4.237 隔离测试",
  "mc_version": "1.20.4",
  "loader": "neoforge",
  "instance_dir": "/data/srv/mcs/data/instances/neoforge-1.20.4",
  "java_path": "/data/srv/mcs/data/runtimes/java/temurin-17/bin/java",
  "entrypoint": {
    "kind": "args_file",
    "path": "libraries/net/neoforged/neoforge/20.4.237/unix_args.txt"
  }
}
```

Forge 1.12.2 / 14.23.5.2860 使用 Java 8、`loader: "forge"` 与实际安装的可启动 Forge JAR（如 `forge-1.12.2-14.23.5.2860.jar`），不是 Java 8 不支持的 `@args_file`。Vanilla 1.7.10、1.12.2 同样使用 Java 8 与各自 `server.jar`。包内脚本不会由 API 执行。

### 4.2 响应模型

`StoredInstance` 示例（时间是当前实现的 **20 位补零 Unix epoch 毫秒字符串，不是 ISO 8601**）：

```json
{
  "metadata": {
    "id": "vanilla-1_20_4",
    "name": "Vanilla 1.20.4 隔离测试",
    "mc_version": "1.20.4",
    "loader": null,
    "instance_dir": "/data/srv/mcs/data/instances/vanilla-1.20.4",
    "launch_spec": {
      "working_dir": "/data/srv/mcs/data/instances/vanilla-1.20.4",
      "java_path": "/data/srv/mcs/data/runtimes/java/temurin-17/bin/java",
      "jvm_args": ["-Xms512M", "-Xmx1024M", "-jar", "server.jar", "nogui"],
      "env": {}
    },
    "jvm_options": null,
    "state": "stopped",
    "pid": null,
    "modpack_info": null,
    "created_at": "00000001762110400000",
    "updated_at": "00000001762110400000"
  },
  "last_error": null,
  "recovery_required": false
}
```

`RunRecord` 记录发起 start 的可信 `actor_sub`，不保存 cookie：

```json
{
  "id": "0123456789abcdef0123456789abcdef",
  "instance_id": "vanilla-1_20_4",
  "actor_sub": "user:example",
  "started_at": "00000001762110400000",
  "ended_at": "00000001762110420000",
  "pid": 12345,
  "process_identity": "<boot-id>:12345:<proc-starttime>",
  "outcome": "stopped",
  "error": null,
  "exit_code": 0
}
```

`pid`/`process_identity` 可为空，是运行历史和身份比对线索，不是可恢复的 stdin/进程句柄或允许 kill 的授权。outcome 当前包括 `starting`、`running`、`spawn_failed`、`stopped`、`crashed`、`interrupted`；有结束时间不代表一定正常退出，强制停止也可能没有数值退出码。不是全量操作审计表。

预飞读取 `eula.txt` / `server.properties` 使用固定目录描述符相对打开、nofollow 和链接数必须为 1 的普通文件校验，拒绝 symlink、硬链接、FIFO 等不安全文件；文件须为 UTF-8、最大 64KiB，每次文件读取等待上限 1 秒。预飞总等待上限 10 秒，超时返回 `passed=false` 与 `preflight_timeout` failed 项，start 因此返回 422。这些限额不是完整文件系统/进程沙箱。

核心 stdout/stderr 写入实例 `logs/mcs-process.log`：按目录组件 nofollow 打开并固定 dirfd，相对操作日志及轮转，拒绝多硬链接或非普通日志文件；每份上限 4MiB，轮转保留 `mcs-process.log.1`。已有活动日志超限会拒绝打开，不无条件截断任意文件。这是本地受限日志，不代表已经提供 HTTP/WS 日志接口。

预飞报告包含 `passed`、`instance_id`、`checks[]`；每项有 `name/title/status/message/detail`，status 为 `pass/warning/failed`。目前检查主 TCP 端口、EULA、入口、Java 兼容性、内存余量；不把注释里的 RCON 检查当成已实现保证。`passed` 允许 warning，要求无 failed。端口检查是瞬时探测，不为后续 spawn 预留端口；即使预飞通过，游戏仍可能因 Mod/世界/依赖等失败。

### 4.3 请求示例

使用受保护的本地 cookie jar（如通过合法 auth 流程准备、权限 0600 的 `/run/user/<uid>/mcs.cookies`），不在脚本或文档写真实 session：

```bash
BASE=https://mc.example.test
COOKIE_JAR=/run/user/1000/mcs.cookies
curl --fail-with-body -b "$COOKIE_JAR" "$BASE/api/me"
curl --fail-with-body -b "$COOKIE_JAR" "$BASE/api/instances"
curl --fail-with-body -b "$COOKIE_JAR" \
  -H "Origin: $BASE" -H 'X-MCS-Request: 1' \
  -H 'Content-Type: application/json' \
  --data-binary @register-instance.json "$BASE/api/instances"
curl --fail-with-body -b "$COOKIE_JAR" \
  "$BASE/api/instances/vanilla-1_20_4/preflight"
curl --fail-with-body -b "$COOKIE_JAR" -X POST \
  -H "Origin: $BASE" -H 'X-MCS-Request: 1' \
  "$BASE/api/instances/vanilla-1_20_4/start"
curl --fail-with-body -b "$COOKIE_JAR" \
  "$BASE/api/instances/vanilla-1_20_4/runs"
curl --fail-with-body -b "$COOKIE_JAR" -X POST \
  -H "Origin: $BASE" -H 'X-MCS-Request: 1' \
  "$BASE/api/instances/vanilla-1_20_4/stop"
```

先查看详情/运行记录确认结果；网络断连不等于操作未执行，不要盲目重试 start。上述 JSON 是形状示例，不是本次真实服务器响应或成功证据。

## 5. 错误码

| HTTP | `error` | 主要情况 |
| --- | --- | --- |
| 400 | `invalid_request` | JSON 拒绝（含过大 body/未知字段等由 handler 映射的 JSON rejection）、路径/版本/Java/内存/入口错误、`confirm_stopped` 缺失/false；当前部分核心 spawn/IO 错误也映射此码 |
| 401 | `unauthorized` | 缺失/非法/重复 session、上游 401、valid=false、空 sub |
| 403 | `forbidden` | 应用无 admin、上游 403、Origin 或 X-MCS-Request 不匹配 |
| 404 | `not_found` | 实例不存在或未知 API 路径 |
| 409 | `state_conflict` | 重复 ID/目录或重叠实例树、非 stopped 启动、崩溃待恢复、外部进程仍在使用实例树 |
| 422 | `preflight_failed` | start 预飞失败；附 `preflight` 报告 |
| 503 | `auth_unavailable` | 在线认证服务/响应异常、限流或超时，fail closed |
| 503 | `application_unavailable` | 应用存储、监督或关闭状态不可用 |

认证错误只保证 `{ "error": "..." }`；业务错误含 `message`，预飞错误再附 `preflight`。不依赖 message 文本分支，也不假定所有错误都有请求 ID。

```json
{
  "error": "preflight_failed",
  "message": "Preflight checks failed",
  "preflight": {
    "passed": false,
    "instance_id": "vanilla-1_20_4",
    "checks": [
      { "name": "eula_agreed", "title": "Minecraft EULA 协议确认", "status": "failed", "message": "EULA 尚未同意", "detail": null }
    ]
  }
}
```

## 6. 状态机、停止与恢复

```text
register -> stopped
stopped --start + preflight + durable begin_run--> starting
starting --spawn succeeded--> running       # 非游戏 ready
starting --spawn failed--> 无活动进程；run=spawn_failed（查看当前详情）
running --stop--> stopping --owned child reaped--> stopped
running --unexpected exit--> crashed
stopped/starting/running/stopping + 未完成run或存储PID
    --supervisor重新初始化发现不确定所有权--> crashed + recovery_required=true
crashed --管理员确认停止 + 无进程检查 + recover--> stopped
```

- 生命周期决策由应用 gate 串行化；HTTP mutation 在独立受管任务继续执行，不因调用者断连而中断持久化/回收。`begin_run` 先持久化 Starting 与运行记录，之后才 spawn。spawn 后持久化失败会尝试停止**当前持有**的子进程，避免确认一个无法跟踪的成功启动。
- spawn 失败终态（含 run=spawn_failed）与 recover 成功后的 stopped 状态先进入内存 pending commit，再尝试写库；写库失败保留 pending，后续对账优先重试。存储恢复后可补齐终态，避免核心管理器与应用存储永久分裂；未刷入时依赖对账的查询/变更 fail closed，不能把错误响应当成“核心状态一定未改变”。pending 不是跨进程持久队列，进程再次异常退出仍按数据库残留状态执行保守恢复。
- 正常 stop 仅控制本 supervisor 持有的 child，先通过 stdin 请求 `stop`，超时再终止并 wait 回收。stopped 上 stop 幂等；crashed 或 recovery_required 不会借 stop 向历史 PID 发信号。意外退出经对账写入退出码/错误与结束时间；没有自动崩溃重启。
- 启动初始化发现存储 PID、starting/running/stopping 或未结束 run 时，将实例隔离为 crashed，清除元数据 PID、置 `recovery_required=true`，未结束 run 标记 interrupted。**不自动收养、重拉起或 kill 存储 PID**，即使 PID 看似存在也不等于拥有进程。
- 管理员先在 MCS 外核查并停止遗留进程；不得根据数据库 PID 不加身份确认直接 kill，注意 PID 复用。默认检查器使用可见实例树 cwd 与历史 boot-id/PID/starttime 做保守冲突检查；同 UID cwd 无法读取时 fail closed。若实例树仍被使用或历史相同进程身份仍存活，返回 409（检查不可用可 503）。这只是管理员确认的辅助证据：未记录身份且已换 cwd 的未知孤儿可能无法识别，不保证发现/收养/清理后代进程，也不提供完整进程树隔离；生产依赖专用 UID、独立 PID namespace 与独占管理实例树。
- 管理员在确认已经停止后，才提交：

```http
POST /api/instances/vanilla-1_20_4/recover
Origin: https://mc.example.test
X-MCS-Request: 1
Content-Type: application/json
Cookie: auth_session=<仅示意，不要把真实值写入日志>

{"confirm_stopped":true}
```

recover 仅允许 crashed；`confirm_stopped` 是必要的管理员确认，不是关闭进程命令。成功回到 stopped 并清除 recovery_required，不自动 start；历史 interrupted run 不改写成成功恢复。正常退出后端时会停止当前持有的子进程并对账，异常强杀/断电仍可能产生不确定进程，必须走上述恢复流程。

## 7. 固定验收矩阵与证据状态

| 类型 | Minecraft | Loader 版本 | 验收 Java | 本轮真实服结果 |
| --- | --- | --- | --- | --- |
| Vanilla | 1.7.10 | 无 | 8 | 通过，Java 8.0.504+1 |
| Vanilla | 1.12.2 | 无 | 8 | 通过，Java 8.0.504+1 |
| Vanilla | 1.20.4 | 无 | 17 | 通过，Java 17.0.21+9 |
| NeoForge | 1.20.4 | 20.4.237 | 17 | 既有 runtime 真实启动/API 通过，非 fresh install；Java 17.0.21+9 |
| Forge | 1.12.2 | 14.23.5.2860 | 8 | 通过，Java 8.0.504+1 |

**NeoForge 不存在 1.12 系列，不能将 Forge 1.12.2 写为 NeoForge 1.12。** 固定矩阵不因通用枚举/Java 推荐规则而扩展。以前的 Bridge 单组合历史验收不替代本轮 API→auth→Application→SQLite→真实进程验收。

### 最终证据与通过范围

- [results.json](../test-scripts/stage1/results.json) 的顶层及五个 matrix 项均为 `passed=true`；[stage1 README](../test-scripts/stage1/README.md) 记录隔离环境、统一 runner、EULA、制品来源与复现限制。[fixtures.lock.json](../test-scripts/stage1/fixtures.lock.json) 固定版本/上游摘要。它们是测试资产，不是生产 Compose。
- 验收二进制 SHA-256：`0ccc8388507e05dea4ffdfe4f83d25215fe8ca52e850758855bfb4c016764d76`，与最终 release 及测试服务实际使用的二进制一致；运行时镜像 ID 与 fixture lock 摘要另见 results。该记录不是生产服务部署证明。
- 五组合均完成注册/预检、真实启动、**新产生的 Done 日志 + 经容器服务名连接 TCP 25565**、stop 清除 PID 并结束 run。并发 start 返回 200+409；`running` 自身仍不是 ready 证明。
- 正常停止后删除/重建 backend 容器，注册与历史 run 保留。真实 Vanilla 运行期间 SIGKILL backend、删除/重建后，实例隔离并拒绝 start（409），`confirm_stopped=false` 拒绝（400）；管理员显式 recover 后新启动产生新 Done+TCP 就绪并成功 stop。
- 最终自动测试为 **100 lib + 5 binary + 10 API = 115 项通过**。`mcs-backend/tests/stage1_api.rs` 使用模拟 verify 服务与受控进程，不是 Minecraft 真实服测试；上述 Compose 矩阵另外启动真实 Minecraft。两类证据不可混为同一次测试。
- 专用项目 `mcs-stage1` 已执行 down，results 的 `remaining_project_containers=[]`，无宿主端口映射；生产 Compose/服务未改动、未重建或重启。大日志和数据库保留在 `/data/srv/mcs/data/integration-stage1/evidence`，摘要列明 `api-matrix.json`、`api-retention.json`、`api-crash-start.json`、`api-recovery.json`。

### 未验收与复现限制

- **生产 Mini-Auth 真实 SSO 未验收**：Compose 上游是隔离 auth mock。在线协议、应用范围、cookie 隔离与认证/CSRF 拒绝路径有自动测试覆盖，不能据此声称已接通生产 auth、真实账号或共享域登录。
- **NeoForge fresh install 未通过/不作通过声明**：官方 20.4.237 安装流程在容器出网的 `DOWNLOAD_MOJMAPS` 阶段失败；实际使用既有 20.4.237 runtime，115 个库文件的 SHA-256 inventory 为复用来源证据，既有 runtime 的真实启动/API 测试通过。[inventory](../test-scripts/stage1/reused-libraries.sha256.json) 的摘要为 `97ea356ad84873c31cafaf4c238d650edabc1c98a9a969cdeb564fbfc52fad8c`。新环境没有这些本地库时仍需可用的容器 HTTPS，不能仅凭清单声称可完全复现新装。
- 容器 HTTPS 超时；Forge 依赖在宿主按上游校验和预取后，官方安装器在 Compose 中运行。宿主仅做下载/校验/编排，不直接运行 Java/后端服务。
- 未测试在线玩家玩法、公网入口；`online-mode=false` 仅限隔离 fixture。Ubuntu base 固定 digest，但 apt 仓库非 snapshot，镜像记录为实际 image ID，不承诺 apt 重建逐字节相同。其他工具/环境限制以 results 与验收 README 为准。
- 五组合通过不扩展为所有 Loader/Java/Mod 版本支持，不消除管理员恢复确认、可见进程证据及独占管理实例树等安全边界。
