# cloud-mail-smtp

用 Rust 编写的 **IMAP / SMTP 桥接程序**：让 Thunderbird、Foxmail、Apple Mail（macOS / iOS）等标准邮件客户端，
通过常规的 IMAP + SMTP 协议使用部署在 Cloudflare Workers 上的 [cloud-mail](https://github.com/maillab/cloud-mail)。

<!-- PROJECT SHIELDS -->

[![Contributors][contributors-shield]][contributors-url]
[![Forks][forks-shield]][forks-url]
[![Stargazers][stars-shield]][stars-url]
[![Issues][issues-shield]][issues-url]
[![MIT License][license-shield]][license-url]
[![Release][release-shield]][release-url]

<!-- PROJECT HEADER -->

<br />

<p align="center">
  <h3 align="center">cloud-mail-smtp</h3>
  <p align="center">
    cloud-mail 的 IMAP / SMTP 桥接：单文件、无状态、下载即用
    <br />
    <a href="https://github.com/lhl77/cloud-mail-smtp#上手指南"><strong>探索本项目的文档 »</strong></a>
    <br />
    <br />
    <a href="https://github.com/lhl77/cloud-mail-smtp/releases">查看 Releases</a>
    ·
    <a href="https://github.com/lhl77/cloud-mail-smtp/issues">报告 Bug</a>
    ·
    <a href="https://github.com/lhl77/cloud-mail-smtp/issues">提出新特性</a>
  </p>
</p>

本篇 README.md 面向开发者（部署者 / 使用者 / 贡献者）。只想赶快用起来的话，直接跳到 [上手指南](#上手指南)。

## 目录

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
  - [客户端配置](#客户端配置)
- [文件目录说明](#文件目录说明)
- [开发的架构](#开发的架构)
  - [工作方式](#工作方式)
- [部署](#部署)
  - [systemd](#systemd)
  - [Docker](#docker)
  - [可选：Fly.io](#可选flyio)
  - [TLS 与 DNS](#tls-与-dns)
    - [用宝塔面板申请证书](#用宝塔面板申请证书)
    - [用 nginx 反代（TLS 终止在 nginx）](#用-nginx-反代tls-终止在-nginx)
- [支持的功能](#支持的功能)
  - [IMAP（IMAP4rev1）](#imapimap4rev1)
  - [SMTP](#smtp)
- [不支持的能力](#不支持的能力)
- [限制与注意事项](#限制与注意事项)
- [与 cloud-mail 接口的映射](#与-cloud-mail-接口的映射)
  - [报文渲染](#报文渲染)
- [使用到的框架](#使用到的框架)
- [贡献者](#贡献者)
  - [如何参与开源项目](#如何参与开源项目)
  - [本地联调（不需要真实 cloud-mail）](#本地联调不需要真实-cloud-mail)
- [版本控制](#版本控制)
  - [发布 Release](#发布-release)
- [作者](#作者)
- [版权说明](#版权说明)
- [鸣谢](#鸣谢)

---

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
- **下载即用**：单文件静态二进制（musl），无运行时依赖；同包附带 `config.env.example`
- **协议完整**：IMAP4rev1（`FETCH` / `SEARCH` / `STORE` / `EXPUNGE` / `IDLE`）+ SMTP（465 隐式 TLS、587 STARTTLS）
- **不绕过 cloud-mail 限制**：发信走 `/api/email/send`，复用权限、发件次数、站内 / Cloudflare Email Sending / Resend 渠道
- **完全无状态**：实时翻译为 cloud-mail HTTP 接口，不写任何本地文件 / 数据库，仅内存快照

### 安装步骤

#### 方式一：下载 Release 二进制（推荐）

从 GitHub Releases 下载对应平台的压缩包，解压后得到 `cloud-mail-smtp` 和 `config.env.example`：

| 平台 | Release 资产 | 说明 |
| --- | --- | --- |
| Linux x86_64 | `cloud-mail-smtp-x86_64-unknown-linux-musl.tar.gz` | 静态链接，任意 x86_64 Linux 直接运行 |
| Linux arm64 | `cloud-mail-smtp-aarch64-unknown-linux-musl.tar.gz` | 静态链接，树莓派 / ARM VPS |
| macOS arm64 | `cloud-mail-smtp-aarch64-apple-darwin.tar.gz` | Apple Silicon |
| 通用 | `config.env.example`、`SHA256SUMS` | 配置模板与全部资产的 SHA-256 校验和 |

每个平台同时提供**裸二进制**（如 `cloud-mail-smtp-x86_64-unknown-linux-musl`），可直接下载运行。
压缩包内的可执行文件名称统一为 `cloud-mail-smtp`。

```bash
# 资产名不带版本号，版本由 Release 标签体现
TARGET=x86_64-unknown-linux-musl
BASE=https://github.com/lhl77/cloud-mail-smtp/releases/latest/download

curl -LO $BASE/cloud-mail-smtp-$TARGET.tar.gz
tar -xzf cloud-mail-smtp-$TARGET.tar.gz     # 解压出 cloud-mail-smtp 与 config.env.example
chmod +x cloud-mail-smtp

cp config.env.example config.env
vi config.env     # 一般只需填 CLOUD_MAIL_BASE_URL；登录用 cloud-mail 账号，无需在此配置

./cloud-mail-smtp   # 自动读取同目录下的 config.env
```

> 校验：`curl -LO $BASE/SHA256SUMS && sha256sum -c SHA256SUMS --ignore-missing`

本机用 `scripts/build-dist.sh` 构建的产物在 `dist/`（不入 git，与 Release 同名同结构）：
`cloud-mail-smtp`（裸二进制）、`cloud-mail-smtp.tar.gz`、`config.env.example`、`SHA256SUMS`。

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

- 收件夹直接以邮箱地址命名；发件夹统一带邮箱后缀（`Sent:<邮箱地址>`），
  一眼就能看出属于哪个邮箱（单邮箱模式下只有 `Sent`）
- **`INBOX` / `Sent` 是“全部邮箱”的汇总视图**：同一封邮件会同时出现在 `INBOX` 与它所属的
  `<邮箱地址>` 文件夹里（以及 `Sent` 与 `Sent:<邮箱地址>`），**UID 相同**（都等于 cloud-mail 的
  `emailId`），不是两份数据、也不会冲突；在任意一处标记已读 / 星标 / 删除，另一处看到的状态同步变化。
  只想看单个邮箱时直接选对应文件夹即可
- 单邮箱模式下，`admin@example.com*` 对应的邮箱必须属于该账号，否则登录被拒
- SMTP 发件时：单邮箱模式强制使用 `*` 前的邮箱（`From` 不一致会被改写成它）；
  多邮箱模式优先用 `From` 对应的邮箱，否则 `DEFAULT_FROM`，再否则第一个邮箱
- 同一账号的多个连接共享一份状态缓存（一个轮询器）；登录只在首次（或密码变更）时调用 `/api/login`，
  不会因为客户端重连就把 Web 端登录 token 挤出（cloud-mail 每用户最多 10 个 token）

> 注意：若 cloud-mail 后台开启了「登录人机验证（Turnstile）」，`/api/login` 需要 `token`，
> 桥接程序无法代为完成，这种站点需先关闭登录验证。

### 客户端配置

| 客户端 | 收件服务器（IMAP） | 发件服务器（SMTP） | 认证 |
| --- | --- | --- | --- |
| Thunderbird | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465，SSL/TLS（或 587，STARTTLS） | 普通密码 |
| Apple Mail (macOS) | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| iOS 邮件 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| Foxmail / 其他 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| 本机调试 | `127.0.0.1:1143`（无证书时为明文） | `127.0.0.1:1250` | 普通密码 |

- 用户名：cloud-mail 登录邮箱（如 `admin@example.com`）；末尾加 `*` 则只用该单邮箱
- 密码：cloud-mail 登录密码
- 不加 `*` 时，LIST 里会看到 `INBOX` / `Sent`（聚合）以及每个邮箱的 `<地址>` / `Sent:<地址>` 文件夹

---

## 文件目录说明

```text
filetree
├── Cargo.toml / Cargo.lock        工程与依赖锁定（release：LTO + strip）
├── Dockerfile / .dockerignore    多阶段构建，运行期仅含二进制
├── config.env.example            配置模板（KEY=VALUE）
├── README.md                     本文档
├── .github/workflows/release.yml 推送 v* 标签自动构建并发布 GitHub Release
├── scripts/
│   └── build-dist.sh             用 podman/docker 构建静态 musl 版到 dist/
├── dev/
│   ├── cm_mock.py                极简 mock cloud-mail 后端（本地联调）
│   ├── e2e_test.py               协议层端到端测试（IMAP / SMTP 全流程）
│   └── stdlib_test.py            imaplib / smtplib 兼容性冒烟
├── src/
│   ├── main.rs                   启动、命令行参数 / config.env 加载、TCP 监听与 TLS 握手、优雅退出
│   ├── config.rs                 环境变量配置
│   ├── api.rs                    cloud-mail HTTP 客户端（JWT 自动登录 / 刷新、接口封装）
│   ├── model.rs                  cloud-mail 返回的数据结构（email / account / att）
│   ├── store.rs                  账号、邮件快照、轮询、会话内 \Deleted、渲染缓存、发信
│   ├── mime.rs                   把邮件记录渲染为 RFC 5322 / MIME，构造 ENVELOPE / BODYSTRUCTURE
│   ├── imap.rs                   IMAP4rev1 服务端（词法分析、指令分发、IDLE）
│   ├── smtp.rs                   SMTP 服务端（AUTH、DATA 解析、发信）
│   ├── net.rs                    带缓冲的连接抽象、TLS 证书加载
│   └── util.rs                   base64 / 日期 / 序列号集合 / quoted-printable 等工具
└── dist/                         本机打包产物（不入 git，与 Release 同名同结构）
```

---

## 开发的架构

### 工作方式

```text
┌────────────────────┐   IMAP 993 / SMTP 465·587   ┌────────────────────┐   HTTPS /api/*   ┌──────────────────────────┐
│  邮件客户端         │ ───────────────────────────► │  cloud-mail-smtp   │ ───────────────► │  cloud-mail (CF Workers) │
│  Thunderbird 等     │ ◄─────────────────────────── │  (本程序, 单二进制)  │ ◄─────────────── │  D1 / KV / R2            │
└────────────────────┘                             └────────────────────┘                  └──────────────────────────┘
```

Cloudflare Workers 不能监听公网 TCP 端口（`cloudflare:sockets` 的 `connect()` 只能**出站**；入站 TCP 需要
Spectrum / Workers 付费方案，且 Pro/Business 的 Spectrum 不终止 TLS），因此协议翻译交给部署在你自己的机器
（或免费 VPS / 树莓派）上的这个桥接程序完成。

程序**完全无状态**：不做本地存储，不写任何状态文件，不需要挂载持久化卷（重启即丢的只有会话内
`\Deleted` 标记）。每个 IMAP/SMTP 操作实时翻译为 cloud-mail 的 HTTP 接口
（接口文档：<https://docs.skymail.ink/api/api-doc>，字段以 cloud-mail 源码 `mail-worker/src/api/*.js` 为准），
只在内存中缓存邮件快照。

模块划分见[文件目录说明](#文件目录说明)：`main.rs` 负责监听与连接分发，`imap.rs` / `smtp.rs` 是协议层，
`store.rs` 是状态与缓存（快照、轮询、`\Deleted`、渲染缓存、发信），`mime.rs` 负责把 cloud-mail 的记录
重新渲染成 RFC 5322 / MIME，`api.rs` 是对 cloud-mail HTTP 接口的封装（登录、401 自动重登、5xx 退避重试）。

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

## 支持的功能

### IMAP（`IMAP4rev1`）

- 认证：`LOGIN`、`AUTHENTICATE PLAIN`、`AUTHENTICATE LOGIN`、`STARTTLS`（透传 cloud-mail 账号）
- 邮箱：多邮箱模式下为 `INBOX` / `Sent`（聚合）+ 每个邮箱的 `<地址>` / `Sent:<地址>`；
  单邮箱模式（用户名 `邮箱*`）下只有 `INBOX` / `Sent`
- 指令：`CAPABILITY` / `NOOP` / `LOGOUT` / `ID` / `ENABLE` / `NAMESPACE` /
  `SELECT` / `EXAMINE` / `STATUS` / `LIST` / `LSUB` / `SUBSCRIBE` / `UNSUBSCRIBE` /
  `CHECK` / `CLOSE` / `EXPUNGE` / `FETCH` / `SEARCH` / `STORE` / `UID` / `IDLE`
- `FETCH` 数据项：`FLAGS`、`UID`、`INTERNALDATE`、`RFC822.SIZE`、`ENVELOPE`、`BODYSTRUCTURE`、
  `BODY[]`（含 `HEADER` / `TEXT` / `HEADER.FIELDS` / `HEADER.FIELDS.NOT` / `<offset.count>` / `PEEK`），
  以及数字分区寻址 `BODY[1]` / `BODY[1.2]` / `BODY[1.2.MIME]` / `BODY[1.2.TEXT]` / `BODY[2.HEADER.FIELDS (...)]`（含 `<offset.count>`）、
  `RFC822` / `RFC822.HEADER` / `RFC822.TEXT`，以及 `ALL` / `FAST` / `FULL` 宏
- `SEARCH` 关键字：`ALL`、`SEEN` / `UNSEEN`、`FLAGGED` / `UNFLAGGED`、`DELETED` / `UNDELETED`、
  `FROM` / `TO` / `CC` / `BCC` / `SUBJECT` / `BODY` / `TEXT` / `HEADER`、
  `LARGER` / `SMALLER`、`BEFORE` / `ON` / `SINCE`（含 `SENT*` 同义词）、`UID`、序列号集合、`NOT`、`OR`、括号分组
  （`ANSWERED` / `DRAFT` 类关键字始终无匹配，见下方“不支持的能力”）
- `IDLE`：轮询发现新邮件、其他连接改标志、发信成功后立即推送 `EXISTS` / `EXPUNGE` / `FETCH (FLAGS)`
- `SELECT` 声明的 `FLAGS` / `PERMANENTFLAGS` 仅有 `\Seen` `\Flagged` `\Deleted`

### SMTP

- `EHLO` / `HELO`、`AUTH PLAIN`、`AUTH LOGIN`、`MAIL`、`RCPT`、`DATA`、`RSET`、`NOOP`、`VRFY`、`HELP`、`QUIT`、`STARTTLS`
- 隐式 TLS（465）与 STARTTLS（587）
- 用 `mail-parser` 解析 MIME：收发件人、`Cc`、`Bcc`（信封收件人里未出现在 `To` / `Cc` / `Bcc` 的地址归入密送）、
  主题（RFC 2047 自动解码）、纯文本 / HTML 正文、附件（base64 / quoted-printable / 8bit 等传输编码）
- 发信调用 `POST /api/email/send`，复用 cloud-mail 的权限校验、发件次数限制、敏感词与站内 / Cloudflare
  Email Sending / Resend 渠道选择，不绕过任何限制
- `In-Reply-To` 匹配到库中邮件时，按 cloud-mail 的“回复”语义发送（`sendType=reply` + 原邮件 id）
- `From` 不是当前用户的邮箱账号时，回退到 `DEFAULT_FROM`（未设置则为第一个账号）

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

## 限制与注意事项

1. **文件夹是虚拟的**：文件夹对应 cloud-mail 的邮箱（账号）视图，没有新建 / 删除 / 重命名 / 移动 / `APPEND`；
   服务端也没有草稿箱，客户端“保存到草稿 / 移动到文件夹”会失败（通常退回本地草稿）。
2. **不是真正的推送**：靠 `POLL_INTERVAL`（默认 60s）轮询新邮件；变化会通过 `IDLE` 立即推给客户端。
   客户端主动同步（`NOOP` / `CHECK` / `SELECT` / `STATUS`）也会当场拉取最新邮件。
3. **未读状态**：cloud-mail 只有“标记已读”（`PUT /api/email/read`），没有“标记未读”——桥接也不保留本地未读
   状态，清除 `\Seen` 直接返回 `NO`（见 [不支持的能力](#不支持的能力)）。已发送邮件（`type=1`）在 cloud-mail 里
   `unread` 默认为 0，桥接在 IMAP 侧统一按已读（`\Seen`）呈现。
4. **星标**：映射到 `/api/star/add`、`/api/star/cancel`，与 Web 端一致。
5. **删除是服务端删除**：`EXPUNGE` 调用 `DELETE /api/email/delete`。cloud-mail 默认软删（`isDel`）；若管理员开启
   “同步删除”，则是**永久删除**，Web 端也无法恢复。
6. **发件人改写**：单邮箱模式固定用 `邮箱*` 的邮箱；多邮箱模式按 `From` → `DEFAULT_FROM` → 第一个邮箱回退。
   cloud-mail 会拒绝他人身份发信（`sendEmailNotCurUser`），无法绕过。
7. **附件**：单封最多 10 个（cloud-mail 的 `attLimit`），超出时 SMTP 返回 `554`；内嵌图片（`cid:`）按普通附件呈现。
8. **多用户**：同一进程可服务多个 cloud-mail 账号，按登录邮箱分别缓存各自的状态（登录透传）。
   桥接**不写任何状态文件**，重启后重新从 cloud-mail 拉取；未 `EXPUNGE` 的 `\Deleted` 标记随之丢弃。
9. **轮询范围**：只轮询已被 `SELECT` / `STATUS` 打开过的文件夹，避免多邮箱时产生大量无谓请求。
10. **序号规则**：IMAP 序号按 `emailId` 升序，UID 即 `emailId`，`UIDVALIDITY` 固定为 1。
11. **已发送副本**：回复/发信时 cloud-mail 会自动记录 `Sent`（`type=1`），客户端无需 `APPEND`。
12. **Turnstile**：站点开启登录人机验证时，`/api/login` 会要求 `token`，透传登录不可用，需先关闭登录验证。
13. **大邮箱与云端限流（`error code: 1102` / D1 `code=500`）**：列表快照用摘要接口（`full=0`，每页 50 封），
    正文/附件元信息在 `FETCH` 时才按 `emailId` 并发补齐（带缓存）。首次拉大文件夹时按**日期区间二分 + 4 并发 + 随机抖动**分页拉取
    （每块 ≤3 页，数量核对不上/出错自动退回顺序分页）：实测聚合收件箱 2100+ 封首次 `STATUS`/`SELECT`
    从 ~15 秒降到 **~3 秒**。但 cloud-mail 后端仍会间歇出错：
    - Cloudflare `503 / error code: 1102`（超出 Worker 资源限制，实测 `full=1` 约 1.9MB/页时常见）；
    - D1 `code=500: Failed query: select …`（并发查询/大表 count 过载）。

    桥接的处理：
    - 非发信接口遇到 **所有 `code≥500`（含 D1 `code=500`）/ HTTP 5xx / 网络错误** 都退避重试（最多 5 次，300ms→3s，日志 `…ms 后重试`）；
    - 并行分页并发系数降为 4 并加 0～250ms 抖动，避免把 D1 打满；
    - `/api/login` 也带 3 次退避重试；
    - 发信遇云端临时故障（`code≥500` / 5xx / 1102 / 网络错误）**先核对是否已发出（主题+收件人+新出现记录）再重试**，最多重试 2 次；
      仍失败时返回 SMTP `451 4.3.0`，客户端会自动重试/存入发件箱；永久性业务拒绝仍为 `550`；
    - 轮询对大文件夹（>200 封）**不再每 5 分钟全量重拉**，只做「最新一页 + 增量」同步，数量对不上才全量重建，
      大幅减少 D1 行读取（这是触发 `code=500` / 配额耗尽的主因）；默认轮询间隔 60s；
    - 轮询遇错退避（60s→300s）；
    - 错误日志里的超长 SQL 会被压缩并截断到 ~300 字符，便于阅读。

    **减少 D1 行读取的具体做法**（重要：cloud-mail 的 `/api/email/list` 每次调用服务端都要跑一次
    `count(*)`，大文件夹下一次就是几千行读，即使只要 1 封）：
    - **收件箱轮询改用 `GET /api/email/latest`**：只查比已知最大 `emailId` 更大的新邮件，**没有 count 扫描**，
      无新邮件时几乎零成本（因此轮询收件箱不再产生全表扫描）；
    - **定期完整核对**：每 10 个轮询周期（10 分钟）才做一次 `email/list` 核对，检测网页端删除与最近 50 封的
      标志变化；`Sent` 文件夹没有增量接口，每 5 个周期查一次（自己发信后另有主动刷新）；
    - **每日全量同步**：`FULL_SYNC_INTERVAL`（默认 `24h`，`0` 关闭）到期后对**每个已打开过的文件夹整表重拉**
      （大文件夹也重拉，约 3～5 秒/个大文件夹），保证与 cloud-mail 完全一致；刚启动/刚打开文件夹时
      快照本来就是全量的，所以计时从首次见到该文件夹开始；
    - **`ENVELOPE` 直接用摘要渲染**：摘要里已有时间/主题/地址，不再为每封邮件发 `full=1`；
      缺的真实 Message-ID 用稳定的 `cloudmail.<emailId>@<域>` 代替（回复时仍能正确匹配 reply 语义）。
      实测 `FETCH 1:100 (UID FLAGS ENVELOPE)` 由 17 秒（100 次 full=1，每次都带全表 count）降到 **0.01 秒**；
    - **单封补齐限定日期区间**：按需取 `full=1`（`RFC822.SIZE`/`BODYSTRUCTURE`/正文）时，
      附上该邮件的 `startDate=endDate=createTime`，把 `count(*)` 从全文件夹缩到同一秒（实测 20 封 `RFC822.SIZE` 仅 0.65 秒）；
    - **发信相关查询限定最近 1 小时**（`latest_sent_id` / 去重匹配）；
    - `BODYSTRUCTURE`/`RFC822.SIZE`/正文仍会按需 `full=1`（需要附件元信息/正文才能准确），但有缓存且已很便宜；
    - **客户端主动同步立即拉取最新**：客户端的 `NOOP` / `CHECK` / `SELECT` / `EXAMINE` / `STATUS`
      会当场触发一次增量同步（收件箱走 `/email/latest`，其它文件夹拉最新一页；同一文件夹 5 秒内最多一次）；
      `NOOP`/`CHECK` 若发现纯新增邮件还会推 `* N EXISTS`。实测真实环境 `NOOP` 约 0.1 秒（无新邮件则空响应）；
      删除/序号重排不在此处理，仍由定期核对与每日全量负责。

    > 如果**连网页端登录**也报 `code=500: Failed query: …`，那是 cloud-mail 服务端 D1 数据库本身的问题
    > （常见于 D1 日配额用尽/数据库故障，免费版每天 500 万行读 / 10 万行写）。请到 Cloudflare 后台
    > D1 → 指标里看读写量；桥接会持续退避重试，服务恢复后自动恢复，无需重启。
    `SEARCH BODY/TEXT` 仅匹配摘要里的正文前 300 字符（要全文搜索请用 Web 端）。
14. **网页版与 IMAP/SMTP 同时登录**：cloud-mail 的登录态存在 KV 里（每用户最多保留 11 个 token，
   且 KV 最终一致），网页登录 / 多设备登录可能把桥接的 token 挤掉。桥接遇到 401 会先用原 token
    短暂重试、再自动重新登录并重试（最多 3 轮，日志会打印 `登录态失效（401）…`），**无需重启**；
    期间个别操作可能需要重试一次。反复出现顶部“登录失效”多半是 token 被挤出，等几秒重新操作即可。

---

## 与 cloud-mail 接口的映射

| IMAP / SMTP 行为 | cloud-mail 接口 |
| --- | --- |
| 登录（IMAP/SMTP 透传） | `POST /api/login`（用户名 = cloud-mail 邮箱；`邮箱*` 仅桥接层去掉 `*`） |
| 邮箱账号列表 | `GET /api/account/list` |
| `SELECT` / `STATUS` / `FETCH` / 轮询 | `GET /api/email/list`（`type`、`timeSort`、`emailId` 游标、`size≤50`；列表/轮询用 `full=0` 摘要，`FETCH` 渲染时按 id 用 `full=1` 单条补齐；聚合文件夹 `allReceive=1`，单邮箱文件夹 `accountId=<id>&allReceive=0`） |
| 客户端同步（`NOOP` / `CHECK` / `SELECT` / `STATUS`） | 收件：`GET /api/email/latest` 增量（无 `count` 扫描）；发件：`GET /api/email/list` 最新一页；同一文件夹 5 秒内最多一次 |
| 标记已读 / `STORE +FLAGS (\Seen)` | `PUT /api/email/read` |
| 星标 `\Flagged` | `POST /api/star/add`、`DELETE /api/star/cancel` |
| `EXPUNGE` / `CLOSE` | `DELETE /api/email/delete` |
| 附件内容 | `GET /<r2Domain>/<key>` 或 `GET <site>/<key>` |
| SMTP `DATA` | `POST /api/email/send` |
| 站点配置（`r2Domain`） | `GET /api/setting/websiteConfig` |

响应统一为 `{ code, message, data }`，`code == 200` 视为成功；`code/HTTP 401` 时自动重新登录重试一次。

### 报文渲染

`EmailItem`（cloud-mail 的 `email` 表行）没有原始 MIME，本程序按固定结构**重新渲染**为 RFC 5322 / MIME：

- 有 HTML 正文时：`multipart/alternative`（`text/plain` + `text/html`），均使用 quoted-printable
- 只有 HTML 时：`text/plain` 由 HTML 粗略提取后与 HTML 组成 alternative
- 有附件时：外层 `multipart/mixed`，附件以 base64 编码；非 ASCII 附件名用 RFC 2231
  （`filename*=UTF-8''...`，不再输出被替换成下划线的 ASCII 回退名），`BODYSTRUCTURE` 里用 UTF-8 literal 输出
- `BODYSTRUCTURE` 按实际渲染结构生成，保证与 `BODY[]` 一致；`ENVELOPE` 从记录字段拼装
- `Message-ID` 缺失时合成 `<cloudmail.<emailId>@<BRIDGE_DOMAIN>>`
- 列表 / 元数据阶段使用**轻量渲染**（不下载附件即可算出 `RFC822.SIZE`、`BODYSTRUCTURE`），
  只有真正读取正文（`BODY[]` / `BODY[TEXT]` / `RFC822`）才下载附件

---

## 使用到的框架

- [Rust](https://www.rust-lang.org/)（2021 edition，rust-version 1.75）—— 单文件静态二进制（musl），无运行时依赖
- [tokio](https://tokio.rs/) —— 异步运行时（TCP / TLS 监听、IMAP / SMTP 会话、轮询、并发分页）
- [reqwest](https://docs.rs/reqwest/)（rustls）—— cloud-mail HTTP API 客户端
- [serde](https://serde.rs/) / [serde_json](https://docs.rs/serde_json/) —— 数据结构与 JSON 解析
- [chrono](https://docs.rs/chrono/) —— 日期时间解析与格式化
- [mail-parser](https://docs.rs/mail-parser/) —— 解析客户端提交的 MIME 邮件
- [rustls](https://github.com/rustls/rustls) / [tokio-rustls](https://docs.rs/tokio-rustls/) / rustls-pemfile —— TLS（隐式 TLS 与 STARTTLS）
- [tracing](https://docs.rs/tracing/) / [tracing-subscriber](https://docs.rs/tracing-subscriber/) —— 日志（本地时间、无 emoji、终端着色可选）
- [anyhow](https://docs.rs/anyhow/) / [thiserror](https://docs.rs/thiserror/) —— 错误处理
- [base64](https://docs.rs/base64/) 与自实现的 quoted-printable / IMAP 解析工具（见 `src/util.rs`）
- 上游服务：[cloud-mail](https://github.com/maillab/cloud-mail)（Cloudflare Workers + D1 / KV / R2）
- 开发测试：[Python 标准库](https://docs.python.org/3/library/)（`imaplib` / `smtplib` / `http.server`）编写 `dev/` 下的 mock 与测试

---

## 贡献者

本项目由 [lhl77](https://github.com/lhl77) 维护。欢迎提交 Issue 与 Pull Request；
所有参与过本项目的人都记录在 GitHub 的[贡献者名单](https://github.com/lhl77/cloud-mail-smtp/graphs/contributors)中。

### 如何参与开源项目

贡献使开源社区成为一个学习、激励和创造的绝佳场所。你所作的任何贡献都是**非常感谢**的。

1. Fork the Project
2. Create your Feature Branch (`git checkout -b feature/AmazingFeature`)
3. Commit your Changes (`git commit -m 'Add some AmazingFeature'`)
4. Push to the Branch (`git push origin feature/AmazingFeature`)
5. Open a Pull Request

提交前请先跑通 `cargo test` 与 `dev/` 下的端到端测试（见下方「本地联调」）。

### 本地联调（不需要真实 cloud-mail）

```bash
# 1) 启动 mock cloud-mail（模拟 /api/login、/api/email/list、/api/email/latest、/api/email/send 等）
#    CM_MOCK_LOG=1 可打印每个请求（用于确认轮询只走 /email/latest）；
#    POST /__push {"subject":"..."} 可注入一封新收件（e2e 的增量轮询测试用它）
python3 dev/cm_mock.py 8899 &

# 2) 以明文模式启动桥接程序（无需配置任何账号密码）
env CLOUD_MAIL_BASE_URL=http://127.0.0.1:8899 \
    BRIDGE_DOMAIN=mail.example.com \
    IMAP_ADDR=:1143 SMTP_ADDR= SUBMISSION_ADDR=:1250 \
    POLL_INTERVAL=5s \
    ./target/debug/cloud-mail-smtp --no-config &

# 3) 以 mock 账号 admin@example.com / secret 登录：IMAP 全流程、多邮箱文件夹、单邮箱、SMTP、IDLE
python3 dev/e2e_test.py 1143 1250

# 4) 标准库 imaplib / smtplib 兼容性冒烟（需桥接程序带证书启动，见脚本头部注释）
python3 dev/stdlib_test.py
```

其他常用命令：

```bash
cargo test              # 单元测试（协议解析、MIME 渲染、工具函数）
cargo build --release   # 发布构建（LTO + strip，单文件二进制）
./scripts/build-dist.sh # 生成本地 dist/（与 Release 资产同名同结构）
```

---

## 版本控制

该项目使用 Git 进行版本管理，版本号遵循语义化版本（SemVer），以 `v*` 标签发布
（当前版本 `v1.0.0`）。您可以在 [Releases](https://github.com/lhl77/cloud-mail-smtp/releases)
参看当前可用版本与历史变更。

### 发布 Release

`.github/workflows/release.yml` 在推送 `v*` 标签时自动构建并创建 GitHub Release：

```bash
git tag v1.0.0
git push origin main --tags
```

产物（自动上传到 Release）：各平台 `tar.gz` + 裸二进制、`config.env.example`、`SHA256SUMS`。
也可在 Actions 页面手动触发（只构建、不发布）。

---

## 作者

lhl77

- GitHub: [@lhl77](https://github.com/lhl77)
- 项目地址: [lhl77/cloud-mail-smtp](https://github.com/lhl77/cloud-mail-smtp)

您也可以在[贡献者名单](https://github.com/lhl77/cloud-mail-smtp/graphs/contributors)中参看所有参与该项目的开发者。

## 版权说明

该项目签署了 MIT 授权许可，详情请参阅 [LICENSE](https://github.com/lhl77/cloud-mail-smtp/blob/main/LICENSE)（`Cargo.toml` 中声明 `license = "MIT"`）。

> 上游 [cloud-mail](https://github.com/maillab/cloud-mail) 与其接口文档归其各自作者所有；本项目只是协议翻译层。

## 鸣谢

- [cloud-mail](https://github.com/maillab/cloud-mail) —— 提供邮件后端与 HTTP 接口
- [Best_README_template](https://github.com/shaojintian/Best_README_template) —— 本 README 的结构模板
- [othneildrew/Best-README-Template](https://github.com/othneildrew/Best-README-Template) —— 原版模板
- [Img Shields](https://shields.io)
- [Choose an Open Source License](https://choosealicense.com)
- [Rust](https://www.rust-lang.org/) / [tokio](https://tokio.rs/) / [reqwest](https://docs.rs/reqwest/) / [mail-parser](https://docs.rs/mail-parser/) / [rustls](https://github.com/rustls/rustls) 等开源项目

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
