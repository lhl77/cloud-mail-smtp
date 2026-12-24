# Cloud Mail for Cloudflare 桥接

用 Rust 编写的 **IMAP / SMTP 桥接程序**：让 Thunderbird、Foxmail、Apple Mail（macOS / iOS）等标准邮件客户端，
通过常规的 IMAP + SMTP 协议使用部署在 Cloudflare Workers 上的 [cloud-mail](https://github.com/maillab/cloud-mail)。

<!-- PROJECT SHIELDS -->

[![Contributors][contributors-shield]][contributors-url]
[![Forks][forks-shield]][forks-url]
[![Stargazers][stars-shield]][stars-url]
[![Issues][issues-shield]][issues-url]
[![MIT License][license-shield]][license-url]
[![Release][release-shield]][release-url]


## 目录

- [工作方式](#工作方式)
- [上手指南](#上手指南)
  - [开发前的配置要求](#开发前的配置要求)
  - [安装步骤](#安装步骤)
    - [方式一：下载 Release 二进制（推荐）](#方式一下载-release-二进制推荐)
    - [方式二：Docker](#方式二docker)
    - [方式三：从源码构建](#方式三从源码构建)
  - [配置](#配置)
    - [配置项](#配置项)
    - [最小可用配置](#最小可用配置)
    - [默认监听端口](#默认监听端口)
  - [登录与邮箱文件夹](#登录与邮箱文件夹)
    - [两种模式](#两种模式)
- [部署](#部署)
  - [systemd](#systemd)
  - [Docker](#docker)
  - [可选：Fly.io](#可选flyio)
  - [TLS 与 DNS](#tls-与-dns)
    - [用宝塔面板申请证书](#用宝塔面板申请证书)
    - [用 nginx 反代（TLS 终止在 nginx）](#用-nginx-反代tls-终止在-nginx)
- [不支持的能力](#不支持的能力)
- [作者](#作者)

---

## 工作方式

```text
+-----------------+  IMAP 993 / SMTP 465/587   +------------------+   HTTPS /api/*   +------------------------+
|  Mail clients   | -------------------------> |  cloud-mail-smtp | ---------------> |  cloud-mail (Workers)  |
|  Thunderbird    | <------------------------- |  (this program)  | <--------------- |  D1 / KV / R2          |
+-----------------+                            +------------------+                  +------------------------+
```

## 上手指南

### 开发前的配置要求

1. 一个已部署的 [cloud-mail](https://github.com/maillab/cloud-mail) 站点（Cloudflare Workers + D1 + KV + R2），
   以及可登录的 cloud-mail 账号（邮箱 + 密码）
2. 一台能运行本程序的机器（本机 / VPS / 树莓派 / Docker / Fly.io），并能放行监听端口
3. 公网使用时还需要：
   - 指向运行主机的域名（如 `imap.example.com`、`smtp.example.com`）
   - 覆盖这两个域名的 TLS 证书（Let's Encrypt 即可）
4. 从源码构建需要 Rust 1.75+
5. **不需要** cloud-mail 的 API Key：IMAP / SMTP 登录密码就是 cloud-mail 登录密码

项目特性：

- **账号透传**：客户端直接用 cloud-mail 账号邮箱 + 密码登录，不再单独设置桥接账号
- **单邮箱 / 多邮箱文件夹**：用户名 `user@example.com*` 只登录该单个邮箱；`user@example.com` 则按“文件夹”展示账号下的全部邮箱
- **下载即用**：单文件静态二进制（musl），无运行时依赖；同包附带 `config.env.example`配置文件
- **协议完整**：IMAP4rev1（`FETCH` / `SEARCH` / `STORE` / `EXPUNGE` / `IDLE`）+ SMTP（465 隐式 TLS、587 STARTTLS）
- **不绕过 cloud-mail 限制**：发信走 `/api/email/send`，复用权限、发件次数、站内 / Cloudflare Email Sending / Resend 渠道

### 安装步骤

#### 方式一：下载 Release 二进制（推荐）

从 GitHub Releases 下载压缩包，解压后得到 `cloud-mail-smtp` 和 `config.env.example`：

> 校验：`curl -LO $BASE/SHA256SUMS && sha256sum -c SHA256SUMS --ignore-missing`

#### 方式二：Docker

```bash
git clone https://github.com/lhl77/cloud-mail-smtp.git && cd cloud-mail-smtp
cp config.env.example config.env && vi config.env

docker build -t cloud-mail-smtp:local .
docker run -d --name cloud-mail-smtp --restart unless-stopped \
  --env-file config.env \
  -v /etc/letsencrypt:/certs:ro \
  -p 993:993 -p 465:465 -p 587:587 \
  cloud-mail-smtp:local --no-config
```

#### 方式三：从源码构建

需要 Rust 1.75+：

```bash
cargo build --release            # 产物 target/release/cloud-mail-smtp
./scripts/build-dist.sh          # 用 podman/docker 构建静态 musl 版到 dist/
```

### 配置

配置来源优先级（高 → 低）：

1. 进程已有的环境变量（文件不会覆盖已有变量）
2. 命令行指定的配置文件：`-c / --config <文件>`（必须存在，否则报错退出）
3. 当前目录下的 `config.env`（默认必须存在，否则报错退出）

> 如果确实不用任何配置文件（Docker `--env-file`、systemd `EnvironmentFile`、Fly secrets 等纯环境变量部署），
> 加 `--no-config` 跳过文件检查。

命令行用法：

```text
cloud-mail-smtp [-c, --config <FILE>] [--no-config] [-V, --version] [-h, --help]
```

`config.env` 为 `KEY=VALUE` 文本，支持 `#` 注释、空行、`export ` 前缀与引号包裹。

> 找不到配置文件、或任一监听端口无法绑定（被占用 / 无权限），程序都会**直接报错并以退出码 1 退出**。
> 启动时会先绑定全部监听端口，不会带着“部分监听”继续跑。

#### 配置项

登录账号不在配置文件里：客户端直接使用 cloud-mail 账号邮箱 + 密码（见 [登录与邮箱文件夹](#登录与邮箱文件夹)）。

| 变量 | 必填 | 说明 |
| --- | --- | --- |
| `CLOUD_MAIL_BASE_URL` | 是 | cloud-mail 站点地址，如 `https://mail.example.com` |
| `DEFAULT_FROM` |  | `From` 不是用户账号时的回退账号（单邮箱模式固定用该邮箱） |
| `BRIDGE_DOMAIN` |  | 通用域名：生成缺失 `Message-ID`；默认取站点主机名，也是 `IMAP_DOMAIN` / `SMTP_DOMAIN` 的默认值 |
| `IMAP_DOMAIN` |  | IMAP 对外域名（问候语 `* OK ... <域名> IMAP4rev1` 中自称的主机名）；默认 = `BRIDGE_DOMAIN` |
| `SMTP_DOMAIN` |  | SMTP 对外域名（`220 <域名> ESMTP` Banner 与 `EHLO` 回应首行）；默认 = `BRIDGE_DOMAIN` |
| `IMAP_ADDR` |  | IMAP 监听，默认 `:993`；有证书时为隐式 TLS，否则明文；置空禁用 |
| `SMTP_ADDR` |  | SMTP 监听，默认 `:465`，同上 |
| `SUBMISSION_ADDR` |  | 提交端口，默认 `:587`，始终为「明文 + STARTTLS（有证书时）」；置空禁用 |
| `IMAP_PLAIN_ADDR` / `SMTP_PLAIN_ADDR` |  | 额外的明文监听（带 STARTTLS 能力），用于 Fly.io / 反代等场景 |
| `TLS_CERT` / `TLS_KEY` |  | PEM 证书与私钥路径；不填则所有监听为明文 |
| `POLL_INTERVAL` |  | 轮询 cloud-mail 新邮件的间隔，默认 `60s`（内部最小 5s）；若 D1 配额紧张可调到 `2m`～`5m` |
| `FULL_SYNC_INTERVAL` |  | 全量同步间隔，默认 `24h`：到期后**大文件夹也整表重拉**（保证网页端删除 / 旧邮件标志变化都同步）；`0` 关闭；支持 `s/m/h/d` |
| `MAX_MESSAGE_SIZE` |  | 单封邮件上限，默认 25MB |
| `R2_DOMAIN` |  | 附件直链域名；不填自动读取 `/api/setting/websiteConfig` 的 `r2Domain` |
| `RUST_LOG` |  | 日志级别，默认 `info`。日志格式为 `HH:MM:SS LEVEL 消息`（本地时间，无 emoji）；仅在交互式终端输出 ANSI 颜色，重定向 / docker / systemd 下为纯文本 |

#### 最小可用配置

```ini
CLOUD_MAIL_BASE_URL=https://mail.example.com
BRIDGE_DOMAIN=mail.example.com
```

（登录用 cloud-mail 账号；其余均为可选）

#### 默认监听端口

不做任何 `*_ADDR` 配置时，程序会占用以下 3 个端口（均绑定 `0.0.0.0`）：

| 变量 | 默认值 | 绑定地址 | 协议 |
| --- | --- | --- | --- |
| `IMAP_ADDR` | `:993` | `0.0.0.0:993` | 未配证书：明文 IMAP；配了 `TLS_CERT` / `TLS_KEY`：隐式 TLS |
| `SMTP_ADDR` | `:465` | `0.0.0.0:465` | 同上（SMTP） |
| `SUBMISSION_ADDR` | `:587` | `0.0.0.0:587` | 始终明文；配了证书时支持 `STARTTLS` |

`IMAP_PLAIN_ADDR` / `SMTP_PLAIN_ADDR` 默认不设置，不占端口（需要时再显式配置）。
把某个变量置空（如 `SMTP_ADDR=`）即可禁用对应监听。程序无 HTTP 管理端口 / 指标端口，也不发起任何入站以外的连接。

**端口被占用时（如 993 / 465 / 587 已被其他服务监听）程序会报错并退出**，例如：

```text
启动失败: 监听 0.0.0.0:993 失败: Address already in use (os error 98)（端口可能已被占用；……）
```

排查：`ss -lntp | grep -E ':(993|465|587)\b'`，释放占用进程或修改对应 `*_ADDR` / 将其置空。

### 登录与邮箱文件夹

IMAP / SMTP 的认证直接透传给 cloud-mail（`POST /api/login`）：

| 项 | 值 |
| --- | --- |
| 用户名 | cloud-mail 登录邮箱，如 `admin@example.com`；末尾加 `*` 为单邮箱模式 |
| 密码 | cloud-mail 登录密码 |

用户名格式会校验：必须是一个合法邮箱（`local@domain`，域名至少含 `.`），最多一个 `*` 且只能在末尾。

#### 两种模式

| 登录名 | 模式 | 文件夹 |
| --- | --- | --- |
| `admin@example.com*` | 单邮箱 | `INBOX`、`Sent`（仅该邮箱） |
| `admin@example.com` | 多邮箱（文件夹） | `INBOX`、`Sent`（全部邮箱聚合）<br>`admin@example.com`、`Sent:admin@example.com`<br>`alias@example.com`、`Sent:alias@example.com` …每个邮箱一组 |

> 注意：若 cloud-mail 后台开启了「登录人机验证（Turnstile）」，`/api/login` 需要 `token`，
> 桥接程序无法代为完成，这种站点需先关闭登录验证。

---

## 部署

### systemd

`/etc/systemd/system/cloud-mail-smtp.service`：

```ini
[Unit]
Description=cloud-mail IMAP/SMTP bridge
After=network-online.target
Wants=network-online.target

[Service]
EnvironmentFile=/etc/cloud-mail-smtp/config.env
ExecStart=/usr/local/bin/cloud-mail-smtp --no-config
Restart=always
RestartSec=5
User=cloudmail
AmbientCapabilities=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
```

```bash
sudo cp dist/cloud-mail-smtp /usr/local/bin/cloud-mail-smtp
sudo chmod +x /usr/local/bin/cloud-mail-smtp
sudo install -d /etc/cloud-mail-smtp
sudo cp config.env.example /etc/cloud-mail-smtp/config.env && sudo vi /etc/cloud-mail-smtp/config.env
sudo systemctl daemon-reload && sudo systemctl enable --now cloud-mail-smtp
```

### Docker

见[上手指南 · 方式二：Docker](#方式二docker)。

### 可选：Fly.io

Fly.io 的 `tls` handler 会在边缘终止 TLS 再以明文转发，因此需要额外开启明文监听（配 `IMAP_PLAIN_ADDR` /
`SMTP_PLAIN_ADDR` 或 `SUBMISSION_ADDR`），不要在 Fly 上配置 `TLS_CERT` / `TLS_KEY`：

```toml
# fly.toml 关键片段
[[services]]
  internal_port = 1143
  protocol = "tcp"
  [[services.ports]]
    port = 993
    handlers = ["tls", "proxy_proto"]   # 需按 Fly 文档补齐 proxy_proto 处理

[[services]]
  internal_port = 1587
  protocol = "tcp"
  [[services.ports]]
    port = 587
    handlers = ["tls"]
```

```ini
IMAP_ADDR=
SMTP_ADDR=
IMAP_PLAIN_ADDR=:1143
SUBMISSION_ADDR=:1587
```

（Fly 上用 secrets / env 注入配置，启动参数加 `--no-config`，或在镜像里放一份 `config.env`）

### TLS 与 DNS

需要一个覆盖 `imap.你的域名`（及 `smtp.你的域名`）的证书，Let's Encrypt 即可：

```bash
certbot certonly --standalone -d imap.example.com -d smtp.example.com
```

```ini
TLS_CERT=/etc/letsencrypt/live/imap.example.com/fullchain.pem
TLS_KEY=/etc/letsencrypt/live/imap.example.com/privkey.pem
```

DNS 配置：

- 新增 `imap.你的域名` / `smtp.你的域名` 的 **A / AAAA 记录**指向运行桥接程序的主机
- **MX 记录保持 Cloudflare Email Routing 不变**（收信仍由 Worker 的 `email()` 处理器接收）

未配置 `TLS_CERT` / `TLS_KEY` 时所有监听均为明文，仅适合本机或上游已有 TLS 终止代理的场景。

#### 用宝塔面板申请证书

可以。宝塔的「SSL → Let's Encrypt」申请到的就是标准 PEM 证书，直接给桥接用：

1. **先把两个域名解析到服务器**：在 DNS 里把 `imap.你的域名`、`smtp.你的域名` 的 A / AAAA 记录指向运行桥接的主机
   （不要改 MX 记录，收信仍由 Cloudflare Email Routing 负责）。
2. **申请证书**（二选一）：
   - 在宝塔「网站」里建两个站点（如 `imap.example.com`、`smtp.example.com`，不需要 PHP/数据库），
     分别进「设置 → SSL → Let's Encrypt → 文件验证」申请；
   - 或者用 DNS 验证（域名接在 Cloudflare 且有 API Token 时最方便）申请**一张多域名/泛域名证书**，
     把 `imap.example.com` 和 `smtp.example.com` 一起写进证书，这样一个证书就能同时被 993/465/587 使用。
3. **抄下证书路径**（宝塔默认在站点目录下）：

   ```text
   /www/server/panel/vhost/cert/imap.example.com/fullchain.pem   → TLS_CERT
   /www/server/panel/vhost/cert/imap.example.com/privkey.pem     → TLS_KEY
   ```

   （两个域名各申请了一张证书的话，二选一即可——桥接只加载一张证书；要么就用第 2 步的多域名证书。）
4. **给配置填上路径**（建议复制到自己的目录，避免宝塔站点变更时路径变化）：

   ```bash
   sudo install -d -m 750 /etc/cloud-mail-smtp
   sudo cp /www/server/panel/vhost/cert/imap.example.com/fullchain.pem /etc/cloud-mail-smtp/fullchain.pem
   sudo cp /www/server/panel/vhost/cert/imap.example.com/privkey.pem   /etc/cloud-mail-smtp/privkey.pem
   sudo chown -R cloudmail:cloudmail /etc/cloud-mail-smtp
   sudo chmod 640 /etc/cloud-mail-smtp/privkey.pem
   ```

   ```ini
   IMAP_DOMAIN=imap.example.com
   SMTP_DOMAIN=smtp.example.com
   TLS_CERT=/etc/cloud-mail-smtp/fullchain.pem
   TLS_KEY=/etc/cloud-mail-smtp/privkey.pem
   ```

   注意：运行用户（systemd 的 `User=cloudmail`，或容器用户）必须能读到这两个文件，否则启动时报读取失败；
   证书的 SAN 需包含客户端实际连接的域名（`imap.*` 和 `smtp.*`，否则客户端会报证书域名不匹配）。
5. **放行防火墙/安全组**：`993/tcp`、`465/tcp`、`587/tcp`（云服务器安全组 + 宝塔「安全」里都要放行）。
6. **续期**：宝塔的 Let's Encrypt 会自动续期并覆盖证书文件，但桥接程序在启动时加载证书、**不会热重载**，
   续期后需要重启：`systemctl restart cloud-mail-smtp`（可在宝塔「计划任务」里加一个续期后执行的 shell，
   或改用 certbot 的 `--deploy-hook "systemctl restart cloud-mail-smtp"`）。

#### 用 nginx 反代（TLS 终止在 nginx）

也可以让 nginx 的 `stream` 模块做 TLS 终止，桥接只在 `127.0.0.1` 上跑明文，证书完全交给宝塔/nginx 管理
（续期后 nginx reload 即生效，桥接不用重启）。

桥接配置（不配 `TLS_CERT` / `TLS_KEY`）：

```ini
IMAP_ADDR=127.0.0.1:1143
SMTP_ADDR=127.0.0.1:1465
SUBMISSION_ADDR=
```

nginx 需要带 `stream` 模块：`nginx -V 2>&1 | grep -o with-stream`。在 `/www/server/nginx/conf/nginx.conf`
顶层（与 `http { }` 并列，不要写在 `http {}` 里）加：

```nginx
stream {
    log_format cmstream '$remote_addr [$time_local] $protocol $status $bytes_sent $bytes_received $session_time "$upstream_addr"';
    access_log /www/wwwlogs/mail_stream.log cmstream;

    upstream cm_imap { server 127.0.0.1:1143; }
    upstream cm_smtp { server 127.0.0.1:1465; }

    server {
        listen 993 ssl;
        ssl_certificate     /www/server/panel/vhost/cert/mail.lhl.one/fullchain.pem;
        ssl_certificate_key /www/server/panel/vhost/cert/mail.lhl.one/privkey.pem;
        proxy_pass cm_imap;
        proxy_connect_timeout 5s;
        proxy_timeout 1h;          # IDLE 长连接别被 nginx 掐断
    }

    server {
        listen 465 ssl;
        ssl_certificate     /www/server/panel/vhost/cert/mail.lhl.one/fullchain.pem;
        ssl_certificate_key /www/server/panel/vhost/cert/mail.lhl.one/privkey.pem;
        proxy_pass cm_smtp;
        proxy_connect_timeout 5s;
        proxy_timeout 1h;
    }
}
```

注意点：

- **只支持隐式 TLS 的端口（993、465）**。587 的 `STARTTLS` 是在 SMTP 会话里升级 TLS 的，nginx `stream`
  无法在连接中途升级，所以 **587 必须由桥接自己监听**（那就仍需给桥接配 `TLS_CERT` / `TLS_KEY`），
  或者干脆只用 465 发信（推荐，Thunderbird / Apple Mail / Foxmail 都支持 465 隐式 TLS）。
- 桥接监听 `127.0.0.1` 明文，**不要再对外暴露 1143/1465**，否则等于明文收发。
- 证书的 SAN 必须包含客户端实际连接的域名（`imap.*` 与 `smtp.*`，或一张同时含两者的证书）。
- nginx 看到的来源地址都是 `127.0.0.1`（桥接日志里的客户端 IP 也是它），不影响功能。
- 宝塔里直接改 `/www/server/nginx/conf/nginx.conf` 属于手工修改，升级 nginx 时需要确认配置仍保留。
- 如果 nginx 没编 `stream` 模块，不能用这个方案；直接用桥接自己加载证书（前一小节）即可。

---

## 不支持的能力

以下能力 cloud-mail 后端本身没有，桥接**不假装支持**（不做本地抵销、不落盘），对应指令直接失败：

| 能力 | 对应操作 | 实际行为 |
| --- | --- | --- |
| 标记未读（清除 `\Seen`） | `STORE -FLAGS (\Seen)`、`STORE FLAGS (...)` 不含 `\Seen` | 返回 `NO [UNSUPPORTED] cloud-mail cannot mark messages unread` |
| `\Answered`（已回复） | `STORE +FLAGS (\Answered)`、`STORE FLAGS (... \Answered ...)` | 返回 `NO [UNSUPPORTED] cloud-mail does not support \Answered`；`SEARCH ANSWERED` 始终无匹配 |
| 草稿 | `\Draft`、`Drafts` 文件夹、`APPEND` | 无 `\Draft` 标志；`APPEND` 返回 `NO`；客户端只能退回本地草稿 |
| 自定义标签 / 关键词 | `STORE +FLAGS ($label)` | 忽略（不保存、不回显） |
| 文件夹操作 | `CREATE` / `DELETE` / `RENAME` / `COPY` / `MOVE` | 返回 `NO`；文件夹是 cloud-mail 邮箱账号的虚拟视图 |
| 回收站 / 恢复 | `Trash` 文件夹、恢复已删邮件 | 无 `Trash` 视图；`EXPUNGE` 即调 `DELETE /api/email/delete`（软删或管理员开启“同步删除”后永久删） |
| `\Recent` | `SELECT` / `STATUS` 的 `RECENT` | 恒为 `0` |
| `CONDSTORE` / `QRESYNC` | — | 不支持 |

---

## 作者

lhl77
- Blog: [https://blog.lhl.one](https://blog.lhl.one)
- GitHub: [@lhl77](https://github.com/lhl77)
- 项目地址: [lhl77/cloud-mail-smtp](https://github.com/lhl77/cloud-mail-smtp)

您也可以在[贡献者名单](https://github.com/lhl77/cloud-mail-smtp/graphs/contributors)中参看所有参与该项目的开发者。


<!-- links -->

[contributors-shield]: https://img.shields.io/github/contributors/lhl77/cloud-mail-smtp.svg?style=flat-square
[contributors-url]: https://github.com/lhl77/cloud-mail-smtp/graphs/contributors
[forks-shield]: https://img.shields.io/github/forks/lhl77/cloud-mail-smtp.svg?style=flat-square
[forks-url]: https://github.com/lhl77/cloud-mail-smtp/network/members
[stars-shield]: https://img.shields.io/github/stars/lhl77/cloud-mail-smtp.svg?style=flat-square
[stars-url]: https://github.com/lhl77/cloud-mail-smtp/stargazers
[issues-shield]: https://img.shields.io/github/issues/lhl77/cloud-mail-smtp.svg?style=flat-square
[issues-url]: https://github.com/lhl77/cloud-mail-smtp/issues
[license-shield]: https://img.shields.io/badge/license-MIT-blue.svg?style=flat-square
[license-url]: https://github.com/lhl77/cloud-mail-smtp#版权说明
[release-shield]: https://img.shields.io/github/v/release/lhl77/cloud-mail-smtp.svg?style=flat-square
[release-url]: https://github.com/lhl77/cloud-mail-smtp/releases
