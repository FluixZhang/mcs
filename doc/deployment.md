# 部署约束与运维

本文档汇总 MCS 的标准部署约束、环境变量配置、容器与健康检查规范、Nginx 反代要求及运维验收清单。

## 1. 数据目录与路径布局

正式部署仅挂载单一持久数据卷（例如 `/data/srv/mcs/data:/data`），容器内路径统一通过 `MCS_DATA_PATH=/data` 派生，无需分别配置子目录：

| 相对 `$MCS_DATA_PATH` 路径 | 用途 |
| --- | --- |
| `state/mcs.sqlite3` | 应用 SQLite 数据库（用户、会话、实例、运行、操作、计划、指标历史） |
| `instances/` | 受管实例根目录（各实例数据及其 `.mcs/` 元数据/日志/备份） |
| `runtimes/java/` | 平台管理的 Java 运行时（不扫描宿主机系统 JVM） |
| `bridge-artifacts/` | Bridge 制品私有仓库与兼容证据库 |
| `bridge-runtime/` | Bridge 每运行私有 UDS 目录 |
| `config/overrides.json` | 系统管理页保存的非默认配置覆盖值 |
| `logs/mcs-backend.log` | 后端自身服务日志（约 10 MiB 轮转，保留最近 4 卷） |

> 源码与构建目录（如 `/data/srv/build/mcs`）禁止作为持久数据目录或运行 `docker compose up`。正式编排与持久数据应独立维护（如 `/data/srv/mcs/docker-compose.yml` 与 `/data/srv/mcs/data`）。

### 环境变量

| 变量 | 默认值 | 说明与约束 |
| --- | --- | --- |
| `MCS_ALLOWED_ORIGIN` | `*` | 可选；默认 `*` 不限制部署域名与 HTTP/HTTPS 协议（按请求协议自动决定 Cookie `Secure` 属性，仍校验 `Origin` 合法性与 `X-MCS-Request: 1`）。如需锁定单一对外域名，可设为精确 `http(s)://host[:port]`（无路径或末尾 `/`） |
| `MCS_DATA_PATH` | `/data` | 容器内绝对数据根目录（禁止包含 `..`） |
| `HOST` | `0.0.0.0` | 监听 IPv4/IPv6 地址文字值（不接受主机名），非法值直接启动失败 |
| `PORT` | `8080` | 监听端口（`0..65535`，`0` 为系统分配），非法值直接启动失败 |
| `RUST_LOG` | `info` | 同时控制标准输出与 `$MCS_DATA_PATH/logs/mcs-backend.log` 的日志级别；禁止记录 Cookie 或凭据 |
| `CURSE_FORGE_API_KEY` | 无 | 可选；访问 CurseForge 官方 API 所需密钥（亦兼容 `CURSEFORGE_API_KEY`），由环境变量注入，不写入配置导出 |
| `MCS_START_INSTANCE` | 无 | 仅维护场景临时使用：服务启动后按常规预检拉起指定实例 ID（审计标记 `system:deployment`），不要长期保留在 Compose 中 |

### 系统配置与日志边界

- 在「系统管理 → 系统配置」修改的参数仅将非默认覆盖值写入 `$MCS_DATA_PATH/config/overrides.json`；容量项支持 `MiB` / `GiB`（`MB` / `GB` 亦按 1024 进位）精确输入。
- 「官方数据源」支持配置 Fabric Meta、Forge Maven、NeoForge Maven、Adoptium API 前缀及 Fabric 安装器版本；只应配置可信源，后端不会向非官方 CurseForge 镜像转发 API Key。
- **区分三类日志**：
  - `$MCS_DATA_PATH/logs/mcs-backend.log`：MCS 后端自身启动、调度与错误日志；
  - `<instance>/.mcs/runs/<log_id>.log`：平台采集的受管游戏进程 stdout/stderr（4 MiB 轮转、每实例保留最新 50 份）；
  - `<instance>/logs/`：Minecraft 与模组自身维护的日志。

## 2. 容器化、健康检查与 Compose 规范

### 标准化多阶段镜像（`Dockerfile`）

根目录 `Dockerfile` 提供完整可复现的多阶段构建：

1. **前端构建阶段（Node）**：编译 `mcs-web/dist`。
2. **后端构建阶段（Rust）**：编译内嵌前端静态资源的 `mcs-backend` 与验证探针 `tools/fake_player`。
3. **运行阶段（`ubuntu:noble`）**：
   - 使用专用非 root 用户 `mcs` 运行，设置 `/app` 与 `/data` 归属；
   - 内置 `HEALTHCHECK`，调用 `GET http://127.0.0.1:${PORT:-8080}/api/health`。

`GET /api/health` 执行真实就绪检查（验证 SQLite 数据库连通性）：健康时返回 `200 OK` 及 `{"status":"ok","app":"mcs-backend","version":"...","checks":{"database":"ok"}}`，异常时返回 `503 Service Unavailable`。该接口用于容器与网关探活，不代表特定游戏实例已启动就绪。

### 独立机器直接 HTTP 部署示例（无需 Nginx / HTTPS / 固定域名）

```yaml
services:
  mcs:
    image: mcs:latest
    container_name: mcs
    restart: unless-stopped
    environment:
      PORT: "8080"
      TZ: "Asia/Shanghai"
      RUST_LOG: "info"
      MCS_DATA_PATH: "/data"
      # MCS_ALLOWED_ORIGIN 默认为 "*"，不限制访问域名、IP 与 HTTP/HTTPS
      # CURSE_FORGE_API_KEY: "..." # 可选，用于访问 CurseForge 社区整合包/模组
    ports:
      - "8080:8080"     # Web 管理面板（直接通过 http://<机器IP>:8080 访问）
      - "25565:25565"   # Minecraft Java 默认游戏端口（按需调整或增加）
    volumes:
      - mcs_data:/data  # 使用命名卷可自动匹配容器内 mcs 用户权限；若改用宿主机目录需确保权限匹配

volumes:
  mcs_data:
```

### 反代场景 Compose 与网络示例

```yaml
services:
  mcs:
    image: mcs:latest
    container_name: mcs
    restart: unless-stopped
    environment:
      HOST: "0.0.0.0"
      PORT: "8080"
      RUST_LOG: "info"
      TZ: "Asia/Shanghai"
      MCS_ALLOWED_ORIGIN: "https://mc.example.test"
      MCS_DATA_PATH: "/data"
      # CURSE_FORGE_API_KEY: "..."
    volumes:
      - /data/srv/mcs/data:/data
    networks:
      - nginx_net
    # 不声明 HTTP ports 映射（含 127.0.0.1），统一由 Nginx 反代

networks:
  nginx_net:
    external: true
```

### 运行约束

- **进程隔离**：默认 `LinuxProcessInspector` 对同 UID 不可读的 `/proc/<pid>/cwd` 采用 fail closed；Compose 必须保持独立 PID namespace（禁用 `pid: host`）并使用专用服务 UID，不挂载 Docker socket，不启用 `privileged`。
- **互斥锁**：后端同时持有数据库旁的 `.supervisor.lock` 与实例根下的 `.mcs-supervisor.lock`，防止多实例后端并发操作同一数据目录。
- **Nginx 反代**：使用 Docker resolver 与 `zone + resolve` 动态跟踪容器 IP；支持 WebSocket Upgrade（`/api/workspace/stream`、`/api/tasks/stream`、`/api/instances/:id/console/stream`、`/api/instances/:id/mods/status/stream` 等）。

## 3. 从共享登录切换到本地登录

如从早期外部共享 SSO 版本升级至本地 SQLite 登录：

1. 停服并完整备份 SQLite 数据库（含 WAL 文件或使用 SQLite 在线备份）。更新镜像后按[本地账号与登录](auth-integration.md)初始化唯一管理员；旧共享 Cookie 不再有效。Compose 中移除旧的 `MCS_AUTH_VERIFY_URL`、`MCS_AUTH_CLIENT_ID`，保留 `MCS_ALLOWED_ORIGIN`。
2. 在容器网络内验证新后端：匿名请求业务 API 返回 `401`，使用本地账号登录后正常访问。
3. 更新 Nginx 站点配置：移除旧的 `/_sso_auth_check`、`auth_request`、`auth_request_set`、`X-Auth-*` 注入及 401/403 SSO 重定向；保留 HTTPS、安全响应头与 `proxy_pass`。
4. 执行 `nginx -t` 确认无警告后平滑 reload，确认未登录浏览器显示本站登录页，登出后 API 恢复 `401`。

## 4. 游戏连接入口说明

Minecraft Java 游戏协议为 TCP（UDP Query、语音模组等另行考虑），不能通过 HTTP `proxy_pass` 代理。若宿主机网关规范仅开放 80/443，公网游戏端口（如 `25565`）须由运维单独审批 TCP 网关或端口映射方案，不应擅自给后端容器开放未授权的宿主机端口。

## 5. 运维与上线验收清单

- **健康与认证**：`/api/health` 返回 `200` 且 `checks.database == "ok"`；匿名请求业务 API 返回 `401`；错误密码被拒；跨源或缺少 `X-MCS-Request: 1` 的写请求返回 `403`。
- **数据备份**：升级前停服备份 `state/mcs.sqlite3`（不可忽略 WAL）；不支持直接用旧版二进制打开更高 schema 版本的数据库。
- **生命周期与恢复**：实例优雅停服、容器重建后不重复拉起 Java；异常残留进程隔离为 `recovery_required`，经管理员核查后通过 `confirm_stopped` 恢复。
- **备份验证**：世界备份须实际执行一次恢复演练并确认存档可正常加载（见[世界备份](world-backups.md)）。
- **CI 验证**：`.github/workflows/ci.yml` 在代码变更时自动运行前端（`npm ci`、`tsc --noEmit`、`test:unit`、`build`）与后端（`cargo test --all-targets`、`cargo clippy --all-targets`）检查。
