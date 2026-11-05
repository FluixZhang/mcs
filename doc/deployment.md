# 部署约束与验收

状态：本文是部署约束与验收规划，不是生产部署状态证明。仓库已有 `Dockerfile`，将预构建且内嵌前端的 Rust release 二进制复制到 Ubuntu noble；仓库内没有 Compose 或 Nginx 站点文件，宿主机服务是否已部署需单独核查。Bridge 文档记录的是独立核心/真实服验证，不代表 HTTP 管理平台已上线。

## 1. 路径

- 源码与镜像构建：`/data/srv/build/mcs`，禁止在此 `docker compose up`。
- 正式编排：`/data/srv/mcs/docker-compose.yml`。
- 持久数据：`/data/srv/mcs/{data,conf,logs}`；实例、备份、任务临时文件均在本服务目录内。
- Nginx 配置与证书使用 `/data/srv/nginx` 统一维护，不散落到源码目录。

## 2. Compose 与网络

正式编排目标：使用 Docker Compose V2；每个服务声明 container_name、restart: unless-stopped、TZ=Asia/Shanghai。需要反代及内部通信的容器加入外部 nginx_net；后端无宿主机 ports 映射，包括 127.0.0.1 映射。非 root、无 privileged、不挂 Docker socket。

当前构建采用 `rust-embed` 将 `mcs-web/dist` 嵌入后端；先 `npm ci && npm run build`，再 `cargo build --release --bin mcs-backend`，最后从仓库根执行 `docker build`。独立 Web 容器是可选后续方案，子项目边界不强制对应独立容器。目标对外同源，API 与 WS 统一反代（当前尚无完整 WS 路由）。

现有 Dockerfile 未设置非 root USER，也未安装 Java；不能把下述非 root/Java 生命周期约束视为镜像已满足。正式运行业务实例前须补齐用户权限、JVM、持久卷和认证验证；HTTP 演示接口不应直接对公网开放。

Nginx 使用 Docker resolver、zone + resolve 上游跟踪 IP，不直接依赖启动时解析一次的容器名。站点使用 listen 443 ssl 与 http2 on，不使用已弃用写法。

## 3. auth 前提

按 [auth 接入契约](auth-integration.md) 注册 mcs 应用、绑定正式面板子域、授权应用内 admin。面板需能接收现有共享 session cookie，不能随意选不同 cookie 域的站点。auth 的真实服务名、端口、超时与登录地址在部署时核实；不提交真实 session。

## 4. 游戏连接入口是独立待授权项

Minecraft Java 游戏协议是 TCP，不是 HTTP；UDP Query、语音等也需独立考虑。现行规范只允许 Nginx 对外映射 80/443，不包含 25565。因此上线前必须由用户批准专门的 TCP 网关/端口方案或其他明确网络例外。

不能直接给 MCS/Java 添加 ports，不能声称 HTTP proxy_pass 可以代理游戏协议。未获授权时先在 Docker 内部网络验收；不得把该测试描述为公网开服成功。

## 5. 运维与验收

- 确认源码和持久文件位置、Compose 配置、容器名称、时区和网络。
- auth admin、非 admin、失效 session、auth 故障与 WS 撤销验收。
- Java 优雅停止、崩溃重试熔断、后端/容器重启无重复进程。
- 日志轮转、文件操作限额、磁盘满处理；备份必须真实恢复并验证世界可加载。
- 配置和 NBT 浏览以实际版本和 Mod 存档验收，不以 mock 页面代替。
- 若采宿主机监控，宿主挂载必须只读，同时覆盖系统盘 `/` 与数据盘 `/data`；容器指标不冒充宿主指标。
- 站点修改先执行 `docker exec nginx nginx -c /data/srv/nginx/conf/nginx.conf -t`，无警告后平滑 reload。
- 只清理本项目明确无用的构建缓存/镜像，不执行无差别全局 prune。
