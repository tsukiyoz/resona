# Resona Linux 部署包

`deploy/` 保存可复用的服务端打包源码；`make deploy` 仅在本地生成部署包与 `.tar.gz` 压缩包，上传与重启需手动执行或由 `activate.sh` 完成。

在仓库根目录执行，默认读取根目录 `VERSION` 并添加 `v` 前缀。临时覆盖仍可传 `VERSION=v0.1.1-test`，不会修改文件：

```sh
make deploy
make deploy DEPLOY_ARCH=arm64
```

默认架构为 amd64，与构建机器架构无关。产物在 `build/deploy/resona-server-版本-linux-架构/`，旁边有同名 `.tar.gz`。包包含静态 Linux 二进制、预编译 Dockerfile、受限构建上下文、升级脚本、许可证和 Go 构建元数据，并如实记录当前仓库的 dirty 状态。

打包只复制公共二进制和模板文件，不涉及本机部署数据、私钥、密码或认领码。`make clean` 会删除新的 `build/deploy/`，不要在那里存放持久数据；旧 `build/deploy-*` 目录若含历史备份请自行保留或清理。

## 在目标机器构建镜像

上传并解压与目标 CPU 匹配的 tar.gz，进入解压目录：

```sh
docker build -t resona-server:v0.1.1 .
docker run --rm resona-server:v0.1.1 --version
```

目标机器只需要 Docker，不需要 Go、Rust 或仓库源码。镜像基于 scratch，默认以 UID/GID 10001 运行，没有 shell。上传地址不写死在脚本内。

## 更新已有 data/access 部署

`activate.sh IMAGE` 用于已有的独立 Docker 容器，数据布局为：

```text
/opt/resona/
  data/noise.key
  access/              # 旧 JSON（仅迁移读取）和运行锁
    chat/              # JetStream 聊天、管理资源/私有认证 KV，必须完整备份
  backups/             # 升级时在本地生成，包含敏感数据，妥善私密保管
```

保持 data/access 的现有权限，容器 UID 10001 必须可读私钥、可写 access。执行前，核对下面的目录、容器名及公网绑定。脚本默认绑定 127.0.0.1；公网部署显式使用 0.0.0.0：

```sh
RESONA_ROOT=/opt/resona \
RESONA_CONTAINER=resona-server \
RESONA_BIND_IP=0.0.0.0 RESONA_PORT=9988 \
sh ./activate.sh resona-server:v0.1.1
```

脚本要求旧容器正在运行、新镜像已存在。它保存旧容器的环境变量到私有备份目录，停止旧容器后备份 data/access，再保留旧容器并启动新镜像。环境可能包含连接密码，备份目录/环境文件分别使用 0700/0600 权限，不打印环境内容。其他 Docker 参数由脚本明确指定，不复制任意旧容器的网络、挂载或启动参数；有自定义布局时先调整部署配置，不直接套用。

备份或启动失败会尝试重新启动旧容器并提示人工排查；成功后会保留旧容器与数据备份以便回退。脚本启动检查只确认容器两秒后仍运行，业务握手与语音收发仍需客户端实测确认。新旧容器共用 `access` 目录，回滚容器时不会还原已写入的数据；跨数据格式版本回退请先停服，再从备份目录恢复。

首次安装可沿用仓库的 `compose.yaml` 和 `deploy/server-entrypoint.sh` 初始化流程；本升级脚本不创建或覆盖身份和 owner。命名卷 Compose 布局不直接适用此脚本。

连接密码保存在私有认证 KV，不再由 `serve` 参数或环境变量提供。停服后对同一
access/chat 目录运行 `password set --password-stdin`，或 `password reset` 生成并
仅控制台展示一次；owner claim 同样只有显式 `owner init`/`reset-claim` 的一次性
输出。命名卷 Compose 首次设置可使用 `docker compose run --rm --no-deps server
password reset`，默认数据目录与正式服务相同，执行前必须停服。不默认创建
`owner-claim` 或 `server-password` 明文文件。旧文件密码部署需先备份、显式导入，
再移除旧输入；完整数据备份仍含认证密钥，须私密保管。
`activate.sh` 检测到旧密码参数或非空密码环境变量会在停服前拒绝升级，避免漏导入后
意外开放公开访问。这种部署需要按上述流程显式停服导入并更新容器启动配置。

服务器使用显式子命令，启动参数以 `serve` 开头（源码镜像的默认 CMD 和 `activate.sh` 已包含该参数，自定义 systemd 或 Compose 启动配置时也需加上）。帮助、版本等只读命令只查看显式参数，不会初始化私钥。

## 可选的 API 文档端口

启用管理后台后，可额外传入 `--admin-docs-listen 127.0.0.1:9990`。文档默认关闭，
启用后根路径显示只读 Swagger UI，`/openapi.json` 提供规范。文档端口不要求后台登录，
只提供接口结构和静态资源；管理后台端口不提供文档。

使用 Docker 时，在容器内传入 `--admin-docs-listen 0.0.0.0:9990`，单独使用
`-p 127.0.0.1:9990:9990/tcp` 映射到宿主机回环地址。公网反代可只代理后台端口，
文档通过 `ssh -N -L 127.0.0.1:9990:127.0.0.1:9990 <host>` 单独访问。
