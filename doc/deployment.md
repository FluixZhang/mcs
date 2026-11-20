# 部署约束与验收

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

本轮 main 启动需 auth 三项配置 `MCS_AUTH_VERIFY_URL`、`MCS_AUTH_CLIENT_ID`、`MCS_ALLOWED_ORIGIN`，还须按挂载明确核对 `MCS_DATABASE_PATH`、`MCS_INSTANCES_ROOT`、`MCS_JAVA_ROOTS`。完整变量/默认值见 [第一阶段 API](stage1-api.md)；容器内路径不可照抄宿主路径。SQLite 只保存应用实例与运行记录，数据库须在实例树外。supervisor 同时锁定 canonical 数据库旁的 `.supervisor.lock` 与 canonical 实例根下的 `.mcs-supervisor.lock`，禁止路径别名或不同数据库绕过同根互斥。新 API 不信任网关身份头，每次由后端验证 session/admin；写请求需精确 Origin 与 X-MCS-Request。

进程检查默认使用 `LinuxProcessInspector`，对同 UID 无权读取的 `/proc/<pid>/cwd` fail closed。部署必须使用独立 PID namespace（Compose 默认，不使用 `pid: host`）和专用 UID，不与共享宿主/CI 的无关同 UID 进程混用。测试的 ProcessInspector 是代码依赖注入，不是可以通过环境关闭生产检查的后门。恢复只有管理员确认与可见进程证据，不保证识别换 cwd 的未知孤儿或控制全部后代；独占管理实例树，不宣传完整进程树隔离。

核心日志使用固定 dirfd/nofollow、链接数必须为 1 的普通文件校验及 4MiB 轮转；EULA/properties 最大 64KiB、单次文件读取等待 1 秒，预飞整体等待 10 秒。限额和保护不替代生产权限/挂载验证，详见第一阶段契约。

Nginx 使用 Docker resolver、zone + resolve 上游跟踪 IP，不直接依赖启动时解析一次的容器名。站点使用 listen 443 ssl 与 http2 on，不使用已弃用写法。

## 3. auth 前提

按 [auth 接入契约](auth-integration.md) 注册 mcs 应用、绑定正式面板子域、授权应用内 admin。面板需能接收现有共享 session cookie，不能随意选不同 cookie 域的站点。auth 的真实服务名、端口、超时与登录地址在部署时核实；不提交真实 session。

## 4. 游戏连接入口是独立待授权项

Minecraft Java 游戏协议是 TCP，不是 HTTP；UDP Query、语音等也需独立考虑。现行规范只允许 Nginx 对外映射 80/443，不包含 25565。因此上线前必须由用户批准专门的 TCP 网关/端口方案或其他明确网络例外。

不能直接给 MCS/Java 添加 ports，不能声称 HTTP proxy_pass 可以代理游戏协议。未获授权时先在 Docker 内部网络验收；不得把该测试描述为公网开服成功。

## 5. 运维与验收

- 确认源码和持久文件位置、Compose 配置、容器名称、时区和网络。
- auth admin、非 admin、失效 session、auth 故障与 WS 撤销验收。
- Java 优雅停止、后端/容器重启无重复进程；本阶段不自动崩溃重试、不收养或 kill 存储 PID，恢复需管理员确认停止。崩溃退避/熔断仍是后续目标。
- 日志轮转、文件操作限额、磁盘满处理；备份必须真实恢复并验证世界可加载。
- 配置和 NBT 浏览以实际版本和 Mod 存档验收，不以 mock 页面代替。
- 若采宿主机监控，宿主挂载必须只读，同时覆盖系统盘 `/` 与数据盘 `/data`；容器指标不冒充宿主指标。
- 站点修改先执行 `docker exec nginx nginx -c /data/srv/nginx/conf/nginx.conf -t`，无警告后平滑 reload。
- 只清理本项目明确无用的构建缓存/镜像，不执行无差别全局 prune。
