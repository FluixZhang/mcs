# 部署约束与验收

## 数据目录与验证产物（2026-11-23）

正式 Compose 仅挂载 `/data/srv/mcs/data:/data`，路径配置只有 `MCS_DATA_PATH=/data`。SQLite、实例、Java 和 Bridge 运行目录分别为根目录下的 `state/mcs.sqlite3`、`instances/`、`runtimes/java/`、`bridge-runtime/`，无需搬迁现有实例。Java 不扫描系统 JVM。

### 系统配置与后端日志（新版）

- 在「系统管理 → 系统配置」修改设置；仅非默认覆盖值写入 `$MCS_DATA_PATH/config/overrides.json`。归档单文件、解压总量、Bridge JAR、缓存配额等容量项可以直接输入 `512 MiB`、`1.5 GiB`。`MB` / `GB` 也按 1024 进位。保存时必须能精确表示成原字段单位且在允许范围内；不会四舍五入。旧整数 API 和已有覆盖文件无需迁移。
- 「官方数据源」增加 Fabric Meta、Forge Maven、NeoForge Maven、Adoptium API 前缀以及 Fabric 安装器版本。镜像前缀应包含服务所需的版本路径（如 Fabric 的 `/v2`、Adoptium 的 `/v3`），不要填成具体 JAR 下载链接。只配置可信源；切换镜像不会把镜像域名加入用户提交下载链接的允许名单。CurseForge 镜像需自行处理认证，后端不会向非官方源转发部署密钥。
- Bridge JAR 上限在服务重启后对运行中的制品管理器生效；CAS 配额调整则影响后续缓存写入，调低上限不会删除已有文件。
- 「模组目录监测」的检查间隔默认 5 秒，可调为 1–300 秒，下次检查时生效。调大可减少扫描磁盘的频率，也会推迟发现外部变更；这不是关闭变更校验。
- **面板服务日志**：新版启动后会创建 `$MCS_DATA_PATH/logs/mcs-backend.log`，同时保留标准输出。按正式挂载，宿主查看 `tail -F /data/srv/mcs/data/logs/mcs-backend.log`；也可用 `docker compose -f /data/srv/mcs/docker-compose.yml logs -f`。两路都受 `RUST_LOG` 控制，例如 `RUST_LOG=info`（环境变量变更需重建容器）。重启追加而非覆盖，约 10 MiB 一卷，保留最近 4 个归档。不回填旧容器日志。
- **不要混淆日志来源**：服务日志是后端自身的启动、调度和错误信息，不是 HTTP 访问日志，也不是游戏控制台。Minecraft 自身日志在实例的 `logs/`，面板托管的游戏进程输出在实例的 `.mcs/runs/`。

生产数据不作为测试输出目录。历史文档中的 `/data/srv/mcs/data/verification/` 已退役；保留的报告及 Bridge 编译所需的 NeoForge 运行库位于构建工作区 `.test-data/verification/`，一次性测试实例、临时运行及部分烟测输出已清理。

## 整合包 Patch（2026-11-20）

- 镜像：`mcs:modpack-patch-20261120`（`mcs:latest`）；回退镜像 `mcs:pre-modpack-patch-20261120`。本次不更改 SQLite schema（v6）、Compose、网关或端口。
- 部署前备份：`/data/srv/mcs/data/backups/pre-modpack-patch-20261120/mcs.sqlite3`。工作区：`/data/srv/mcs/data/state/patch-workspaces/`，部署后为空。回退镜像不撤销已复制的实例文件。
- 验收：后端完整测试及 Patch HTTP 测试、文件管理浏览器测试、前端生产构建通过。通过 Compose 重建后服务健康，匿名请求 Patch API 为 401，入口与 Patch 资源哈希匹配，数据库 quick_check 通过，6 个现有实例保持停服。写入、冲突处理和依赖报告测试使用隔离实例，不修改现有整合包。

## 世界备份管理（2026-11-19）

生产镜像 `mcs:world-backups-20261119`（同时标记 `mcs:latest`），运行入口仍为 `/data/srv/mcs/docker-compose.yml`。SQLite v5 → v6 增加备份计划，迁移后 quick_check、外键检查通过；原有 6 个实例仍停服，未开启自动备份。首页与备份页资源哈希和本次构建一致，未登录请求备份接口返回 401。

- 升级前数据库（停服快照）：`/data/srv/mcs/data/backups/pre-world-backups-20261119/mcs-predeploy.sqlite3`。回退版本 `mcs:pre-world-backups-20261119` 使用 v5；回退前停服并另存最新数据库，再恢复快照及对应镜像。不要用 v5 程序直接打开 v6 数据库。
- 功能与真实游戏回归命令：[世界备份](world-backups.md)。本次 Vanilla 1.20.6 和 NeoForge 20.6.144 真实回归日志：`/data/srv/mcs/data/verification/world-backups/live-final.log`。
## 待部署变更：托管进程日志目录

新版本将托管 stdout/stderr 日志从 `logs/runs` 改为 `.mcs/runs`，不移动 Minecraft 自身的 `logs/latest.log` 或归档。**必须在首次启动新版本前停服迁移历史目录**；没有旧路径读取回退。迁移工具、拒绝条件、验证和回退步骤见 [运行日志离线迁移](run-log-migration.md)。此说明不表示生产迁移已执行。

## 当前部署：实例操作与事件（2026-11-18）

已通过 `/data/srv/mcs/docker-compose.yml` 更新生产服务，新镜像为 `mcs:operations-v4-20261118T140422Z`（同时标记 `mcs:latest`）。SQLite 已由 v2 升级至 v4，完整性及外键检查通过；5 个实例保持停止状态，6 条历史运行已归入统一操作。

- 停服后最终数据库备份：`/data/srv/mcs/data/backups/operations-v4-20261118T140422Z/mcs-predeploy.sqlite3`。
- 回退镜像：`mcs:pre-operations-v4-20261118T140422Z`。旧版本不支持 v4，回退须在停服并保存新快照后恢复 v2 数据库，不可只换镜像。
- 部署详情：同备份目录下 `DEPLOYMENT.md`。
- 服务根页面 200；新 API 未登录返回 401；静态资源哈希与构建一致；容器零重启，nginx 配置无警告。
- 站点沿用私有 CA，指定已配置证书后 HTTPS 校验成功、正常跳转 SSO。未改证书、网关或鉴权，也未执行真实用户浏览器变更验收。
- 保留规范批准的游戏端口 `25565`；HTTP `8080` 不映射宿主机。当前实际约束以 `/data/srv/AGENTS.MD` 为准。

**以下第 1–5 节保留早期部署规划与历史限制，不代表上面这次部署仍未完成。**

## 1. 路径

- 源码与镜像构建：`/data/srv/build/mcs`，禁止在此 `docker compose up`。
- 正式编排：`/data/srv/mcs/docker-compose.yml`。
- 持久数据：`/data/srv/mcs/{data,conf,logs}`；实例、备份、任务临时文件均在本服务目录内。
- Nginx 配置与证书使用 `/data/srv/nginx` 统一维护，不散落到源码目录。

## 2. Compose 与网络

正式编排目标：使用 Docker Compose V2；每个服务声明 container_name、restart: unless-stopped、TZ=Asia/Shanghai。需要反代及内部通信的容器加入外部 nginx_net；后端无宿主机 ports 映射，包括 127.0.0.1 映射。非 root、无 privileged、不挂 Docker socket。

当前构建采用 `rust-embed` 将 `mcs-web/dist` 嵌入后端；先 `npm ci && npm run build`，再 `cargo build --release --bin mcs-backend`，最后从仓库根执行 `docker build`。独立 Web 容器是可选后续方案，子项目边界不强制对应独立容器。目标对外同源，API 与 WS 统一反代（当前尚无完整 WS 路由）。

维护部署时，如需在面板启动后拉起某个已停止的实例，可仅为该次进程启动设置 `MCS_START_INSTANCE=<实例 ID>`。它走常规预检和托管启动流程，审计标记为 `system:deployment`，失败不会阻止面板提供服务。默认不启动实例；不要把该变量长期写入 Compose，除非需要每次容器重启均尝试启动该实例。

现有 Dockerfile 未设置非 root USER，也未安装 Java；不能把下述非 root/Java 生命周期约束视为镜像已满足。正式运行业务实例前须补齐用户权限、JVM、持久卷和认证验证；不得将未完成部署验收的 API 直接对公网开放。

配置面板对外的精确 `MCS_ALLOWED_ORIGIN`，并挂载持久数据目录。`MCS_DATA_PATH` 指定容器内的绝对数据根目录。SQLite、实例与 Java 运行时分别位于其下的 `state/mcs.sqlite3`、`instances/` 和 `runtimes/java/`；例如数据根为 `/data` 时，实例使用 `/data/runtimes/java/temurin-17/bin/java`。更换挂载或运行时布局前先停服并备份；核对数据库内已注册的实例目录和 Java 绝对路径，避免误用空数据库或失效的启动路径。supervisor 同时锁定数据库旁的 `.supervisor.lock` 与实例根下的 `.mcs-supervisor.lock`。业务 API 由后端验证本地会话；写请求需精确 Origin 与 `X-MCS-Request: 1`。

进程检查默认使用 `LinuxProcessInspector`，对同 UID 无权读取的 `/proc/<pid>/cwd` fail closed。部署必须使用独立 PID namespace（Compose 默认，不使用 `pid: host`）和专用 UID，不与共享宿主/CI 的无关同 UID 进程混用。测试的 ProcessInspector 是代码依赖注入，不是可以通过环境关闭生产检查的后门。恢复只有管理员确认与可见进程证据，不保证识别换 cwd 的未知孤儿或控制全部后代；独占管理实例树，不宣传完整进程树隔离。

核心日志使用固定 dirfd/nofollow、链接数必须为 1 的普通文件校验及 4MiB 轮转；EULA/properties 最大 64KiB、单次文件读取等待 1 秒，预飞整体等待 10 秒。限额和保护不替代生产权限/挂载验证，详见第一阶段契约。

Nginx 使用 Docker resolver、zone + resolve 上游跟踪 IP，不直接依赖启动时解析一次的容器名。站点使用 listen 443 ssl 与 http2 on，不使用已弃用写法。

## 3. 从共享登录切换到本地登录

1. 备份 SQLite 数据库（含尚未 checkpoint 的 WAL，或使用 SQLite 在线备份）。更新镜像后按[账号与登录](auth-integration.md)初始化管理员；旧共享 Cookie 不能用于新版本。Compose 中移除 `MCS_AUTH_VERIFY_URL`、`MCS_AUTH_CLIENT_ID`，保留 `MCS_ALLOWED_ORIGIN`。
2. 先在容器网络验证新后端：匿名读取业务 API 得到 401，本地账号登录后才能操作。再修改 `/data/srv/nginx/conf/conf.d/mc.kczhang.x.conf`：移除 `/_sso_auth_check`、401/403 SSO 重定向、`auth_request`、`auth_request_set` 和 `X-Auth-*` 注入；保留 HTTPS、安全规则及 `proxy_pass http://mcs_http`。不要修改其他站点的登录策略。
3. 执行 `nginx -t` 并平滑 reload（命令见下方），确认未登录浏览器显示本站登录页，退出后 API 恢复 401。回退时恢复与旧镜像配套的数据库备份和网关配置。

## 4. 游戏连接入口是独立待授权项

Minecraft Java 游戏协议是 TCP，不是 HTTP；UDP Query、语音等也需独立考虑。现行规范只允许 Nginx 对外映射 80/443，不包含 25565。因此上线前必须由用户批准专门的 TCP 网关/端口方案或其他明确网络例外。

不能直接给 MCS/Java 添加 ports，不能声称 HTTP proxy_pass 可以代理游戏协议。未获授权时先在 Docker 内部网络验收；不得把该测试描述为公网开服成功。

## 5. 运维与验收

- 确认源码和持久文件位置、Compose 配置、容器名称、时区和网络。
- 验证匿名拒绝、错误密码、登录/退出、密码重置后旧凭据失效，以及跨源写请求被拒绝。
- Java 优雅停止、后端/容器重启无重复进程；本阶段不自动崩溃重试、不收养或 kill 存储 PID，恢复需管理员确认停止。崩溃退避/熔断仍是后续目标。
- 日志轮转、文件操作限额、磁盘满处理；备份必须真实恢复并验证世界可加载。
- 配置和 NBT 浏览以实际版本和 Mod 存档验收，不以 mock 页面代替。
- 若采宿主机监控，宿主挂载必须只读，同时覆盖系统盘 `/` 与数据盘 `/data`；容器指标不冒充宿主指标。
- 站点修改先执行 `docker exec nginx nginx -c /data/srv/nginx/conf/nginx.conf -t`，无警告后平滑 reload。
- 只清理本项目明确无用的构建缓存/镜像，不执行无差别全局 prune。
