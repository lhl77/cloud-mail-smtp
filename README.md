# cloud-mail-smtp

用 Rust 编写的 **IMAP / SMTP 桥接程序**：让 Thunderbird、Foxmail、Apple Mail（macOS / iOS）等标准邮件客户端，
通过常规的 IMAP + SMTP 协议使用部署在 Cloudflare Workers 上的 [cloud-mail](https://github.com/maillab/cloud-mail)。

- **下载即用**：单文件静态二进制（musl），无运行时依赖；同包附带 `config.env.example`
- **协议完整**：IMAP4rev1（`INBOX` / `Sent`、`FETCH` / `SEARCH` / `STORE` / `EXPUNGE` / `IDLE`）+ SMTP（465 隐式 TLS、587 STARTTLS）
- **不绕过 cloud-mail 限制**：发信走 `/api/email/send`，复用权限、发件次数、站内 / Cloudflare Email Sending / Resend 渠道
- **无本地数据库**：实时翻译为 cloud-mail HTTP 接口，仅内存快照 + 少量本地状态文件

## 目录

- [快速开始](#快速开始)
- [工作方式](#工作方式)
- [配置](#配置)
- [客户端配置](#客户端配置)
- [TLS 与 DNS](#tls-与-dns)
- [部署](#部署)
- [支持的功能](#支持的功能)
- [限制与注意事项](#限制与注意事项)
- [与 cloud-mail 接口的映射](#与-cloud-mail-接口的映射)
- [开发与发布](#开发与发布)

---

## 快速开始

### 方式一：下载 Release 二进制（推荐）

从 GitHub Releases 下载对应平台的压缩包，解压后得到 `cloud-mail-smtp` 和 `config.env.example`：

| 平台 | Release 资产 | 说明 |
| --- | --- | --- |
| Linux x86_64 | `cloud-mail-smtp-v<版本>-x86_64-linux-musl.tar.gz` | 静态链接，任意 x86_64 Linux 直接运行（**推荐**） |
| Linux x86_64 | `cloud-mail-smtp-v<版本>-x86_64-linux-gnu.tar.gz` | 动态链接 glibc（Ubuntu 22.04+ / Debian 12+ / RHEL 9+） |
| Linux arm64 | `cloud-mail-smtp-v<版本>-aarch64-linux-musl.tar.gz` | 静态链接，树莓派 / ARM VPS |
| macOS arm64 | `cloud-mail-smtp-v<版本>-aarch64-apple-darwin.tar.gz` | Apple Silicon |
| 通用 | `config.env.example`、`SHA256SUMS` | 配置模板与全部资产的 SHA-256 校验和 |

每个平台同时提供**裸二进制**（如 `cloud-mail-smtp-v<版本>-x86_64-linux-musl`），可直接下载运行。

```bash
VERSION=0.1.0
TARGET=x86_64-linux-musl
BASE=https://github.com/<owner>/cloud-mail-smtp/releases/download/v$VERSION

curl -LO $BASE/cloud-mail-smtp-v$VERSION-$TARGET.tar.gz
tar -xzf cloud-mail-smtp-v$VERSION-$TARGET.tar.gz     # 解压出 cloud-mail-smtp 与 config.env.example
chmod +x cloud-mail-smtp

cp config.env.example config.env
vi config.env     # 至少填 CLOUD_MAIL_BASE_URL、CLOUD_MAIL_EMAIL/PASSWORD、BRIDGE_PASSWORD

./cloud-mail-smtp   # 自动读取同目录下的 config.env
```

> 校验：`curl -LO $BASE/SHA256SUMS && sha256sum -c SHA256SUMS --ignore-missing`

本机已构建的产物在 `dist/`（不入 git，与 Release 资产同名同结构）：`cloud-mail-smtp-v<版本>-<target>`、
`...-<target>.tar.gz`、`config.env.example`、`SHA256SUMS`。

### 方式二：Docker

```bash
git clone https://github.com/<owner>/cloud-mail-smtp.git && cd cloud-mail-smtp
cp config.env.example config.env && vi config.env

docker build -t cloud-mail-smtp:local .
docker run -d --name cloud-mail-smtp --restart unless-stopped \
  --env-file config.env \
  -v /etc/letsencrypt:/certs:ro \
  -v cloud-mail-smtp-data:/data \
  -p 993:993 -p 465:465 -p 587:587 \
  cloud-mail-smtp:local
```

### 方式三：从源码构建

需要 Rust 1.75+：

```bash
cargo build --release            # 产物 target/release/cloud-mail-smtp
./scripts/build-dist.sh          # 生成 dist/（检测到 podman/docker 时同时构建静态 musl 版）
```

---

## 工作方式

```
┌────────────────────┐   IMAP 993 / SMTP 465·587   ┌────────────────────┐   HTTPS /api/*   ┌──────────────────────────┐
│  邮件客户端         │ ───────────────────────────► │  cloud-mail-smtp   │ ───────────────► │  cloud-mail (CF Workers) │
│  Thunderbird 等     │ ◄─────────────────────────── │  (本程序, 单二进制)  │ ◄─────────────── │  D1 / KV / R2            │
└────────────────────┘                             └────────────────────┘                  └──────────────────────────┘
```

Cloudflare Workers 不能监听公网 TCP 端口（`cloudflare:sockets` 的 `connect()` 只能**出站**；入站 TCP 需要
Spectrum / Workers 付费方案，且 Pro/Business 的 Spectrum 不终止 TLS），因此协议翻译交给部署在你自己的机器
（或免费 VPS / 树莓派）上的这个桥接程序完成。

程序不做本地存储与队列：每个 IMAP/SMTP 操作实时翻译为 cloud-mail 的 HTTP 接口
（接口文档：<https://docs.skymail.ink/api/api-doc>，字段以 cloud-mail 源码 `mail-worker/src/api/*.js` 为准），
只在内存中缓存邮件快照，并把 cloud-mail 无法表达的少量状态（如“标记未读”、`\Answered`）写入本地状态文件。

---

## 配置

配置来源优先级（高 → 低）：

1. 进程已有的环境变量（文件不会覆盖已有变量）
2. 命令行指定的配置文件：`-c / --config <文件>`（显式指定时必须存在）
3. 自动读取当前目录下存在的 `config.env`

命令行用法：

```text
cloud-mail-smtp [-c, --config <FILE>] [-V, --version] [-h, --help]
```

`config.env` 为 `KEY=VALUE` 文本，支持 `#` 注释、空行、`export ` 前缀与引号包裹。

### 配置项

| 变量 | 必填 | 说明 |
| --- | --- | --- |
| `CLOUD_MAIL_BASE_URL` | ✅ | cloud-mail 站点地址，如 `https://mail.example.com` |
| `CLOUD_MAIL_EMAIL` + `CLOUD_MAIL_PASSWORD` | ✅（二选一） | 自动调用 `/api/login` 获取 JWT，401 时自动重新登录 |
| `CLOUD_MAIL_TOKEN` | ✅（二选一） | 直接指定 JWT（站点开启 Turnstile 人机验证时用） |
| `BRIDGE_PASSWORD` | ✅ | 客户端登录 IMAP/SMTP 使用的密码 |
| `BRIDGE_USERNAME` |  | 客户端登录用户名；不填则任意用户名都可登录 |
| `DEFAULT_FROM` |  | `From` 不是用户账号时的回退账号 |
| `BRIDGE_DOMAIN` |  | 生成缺失 `Message-ID` 与问候语用；默认取站点主机名 |
| `IMAP_ADDR` |  | IMAP 监听，默认 `:993`；有证书时为隐式 TLS，否则明文；置空禁用 |
| `SMTP_ADDR` |  | SMTP 监听，默认 `:465`，同上 |
| `SUBMISSION_ADDR` |  | 提交端口，默认 `:587`，始终为「明文 + STARTTLS（有证书时）」；置空禁用 |
| `IMAP_PLAIN_ADDR` / `SMTP_PLAIN_ADDR` |  | 额外的明文监听（带 STARTTLS 能力），用于 Fly.io / 反代等场景 |
| `TLS_CERT` / `TLS_KEY` |  | PEM 证书与私钥路径；不填则所有监听为明文 |
| `POLL_INTERVAL` |  | 轮询 cloud-mail 新邮件的间隔，默认 `30s`（内部最小 5s） |
| `STATE_FILE` |  | 本地状态文件，默认 `./cloud-mail-smtp-state.json` |
| `MAX_MESSAGE_SIZE` |  | 单封邮件上限，默认 25MB |
| `R2_DOMAIN` |  | 附件直链域名；不填自动读取 `/api/setting/websiteConfig` 的 `r2Domain` |
| `RUST_LOG` |  | 日志级别，默认 `info` |

### 最小可用配置

```ini
CLOUD_MAIL_BASE_URL=https://mail.example.com
CLOUD_MAIL_EMAIL=admin@example.com
CLOUD_MAIL_PASSWORD=your-password
BRIDGE_USERNAME=bridge
BRIDGE_PASSWORD=change-me-to-a-strong-password
BRIDGE_DOMAIN=mail.example.com
```

---

## 客户端配置

| 客户端 | 收件服务器（IMAP） | 发件服务器（SMTP） | 认证 |
| --- | --- | --- | --- |
| Thunderbird | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465，SSL/TLS（或 587，STARTTLS） | 普通密码 |
| Apple Mail (macOS) | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| iOS 邮件 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| Foxmail / 其他 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 普通密码 |
| 本机调试 | `127.0.0.1:1143`（无证书时为明文） | `127.0.0.1:1250` | 普通密码 |

- 用户名：填 `BRIDGE_USERNAME`（**不是** cloud-mail 账号邮箱）
- 密码：填 `BRIDGE_PASSWORD`
- 桥接程序面向的是 `CLOUD_MAIL_EMAIL` 那一个 cloud-mail 用户的**全部**邮箱账号（聚合在 `INBOX`）

---

## TLS 与 DNS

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
ExecStart=/usr/local/bin/cloud-mail-smtp
Restart=always
RestartSec=5
User=cloudmail
AmbientCapabilities=CAP_NET_BIND_SERVICE
StateDirectory=cloud-mail-smtp
Environment=STATE_FILE=/var/lib/cloud-mail-smtp/state.json

[Install]
WantedBy=multi-user.target
```

```bash
sudo cp dist/cloud-mail-smtp-v0.1.0-x86_64-linux-musl /usr/local/bin/cloud-mail-smtp
sudo chmod +x /usr/local/bin/cloud-mail-smtp
sudo install -d /etc/cloud-mail-smtp
sudo cp config.env.example /etc/cloud-mail-smtp/config.env && sudo vi /etc/cloud-mail-smtp/config.env
sudo systemctl daemon-reload && sudo systemctl enable --now cloud-mail-smtp
```

### Docker

见[快速开始 · 方式二](#方式二docker)。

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

---

## 支持的功能

### IMAP（`IMAP4rev1`）

- 认证：`LOGIN`、`AUTHENTICATE PLAIN`、`AUTHENTICATE LOGIN`、`STARTTLS`
- 邮箱：`INBOX`（当前用户**全部**账号的收件）、`Sent`（全部账号的发件）
- 指令：`CAPABILITY` / `NOOP` / `LOGOUT` / `ID` / `ENABLE` / `NAMESPACE` /
  `SELECT` / `EXAMINE` / `STATUS` / `LIST` / `LSUB` / `SUBSCRIBE` / `UNSUBSCRIBE` /
  `CHECK` / `CLOSE` / `EXPUNGE` / `FETCH` / `SEARCH` / `STORE` / `UID` / `IDLE`
- `FETCH` 数据项：`FLAGS`、`UID`、`INTERNALDATE`、`RFC822.SIZE`、`ENVELOPE`、`BODYSTRUCTURE`、
  `BODY[]`（含 `HEADER` / `TEXT` / `HEADER.FIELDS` / `HEADER.FIELDS.NOT` / `<offset.count>` / `PEEK`）、
  `RFC822` / `RFC822.HEADER` / `RFC822.TEXT`，以及 `ALL` / `FAST` / `FULL` 宏
- `SEARCH` 关键字：`ALL`、`SEEN` / `UNSEEN`、`FLAGGED` / `UNFLAGGED`、`ANSWERED` / `UNANSWERED`、
  `DELETED` / `UNDELETED`、`DRAFT` / `UNDRAFT`、`FROM` / `TO` / `CC` / `BCC` / `SUBJECT` / `BODY` / `TEXT` / `HEADER`、
  `LARGER` / `SMALLER`、`BEFORE` / `ON` / `SINCE`（含 `SENT*` 同义词）、`UID`、序列号集合、`NOT`、`OR`、括号分组
- `IDLE`：轮询发现新邮件、其他连接改标志、发信成功后立即推送 `EXISTS` / `EXPUNGE` / `FETCH (FLAGS)`
- 不支持：文件夹操作（`CREATE` / `DELETE` / `RENAME` / `COPY` / `MOVE` / `APPEND`）、`CONDSTORE` / `QRESYNC`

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

## 限制与注意事项

1. **只有两个虚拟邮箱**：`INBOX`（全部账号收件）与 `Sent`（全部账号发件）。没有文件夹、服务端草稿、`APPEND`；
   客户端“保存到草稿 / 移动到文件夹”会失败（通常退回本地草稿）。
2. **不是真正的推送**：靠 `POLL_INTERVAL`（默认 30s）轮询 `GET /api/email/list`；变化会通过 `IDLE` 立即推给客户端。
3. **未读状态**：cloud-mail 只有“标记已读”（`PUT /api/email/read`），没有“标记未读”。清除 `\Seen` 只在本地生效
   （记在 `STATE_FILE`），Web 端仍显示已读。
4. **星标**：映射到 `/api/star/add`、`/api/star/cancel`，与 Web 端一致。
5. **删除是服务端删除**：`EXPUNGE` 调用 `DELETE /api/email/delete`。cloud-mail 默认软删（`isDel`）；若管理员开启
   “同步删除”，则是**永久删除**，Web 端也无法恢复。
6. **发件人改写**：`From` 不属于当前用户时改写为 `DEFAULT_FROM`（或第一个账号）。cloud-mail 会拒绝他人身份发信
   （`sendEmailNotCurUser`），无法绕过。
7. **附件**：单封最多 10 个（cloud-mail 的 `attLimit`），超出时 SMTP 返回 `554`；内嵌图片（`cid:`）按普通附件呈现。
8. **单套凭据**：`BRIDGE_USERNAME` / `BRIDGE_PASSWORD` 面向一个 cloud-mail 用户，其下多个邮箱别名聚合在一个 `INBOX`
   （对应 cloud-mail 的 `allReceive=1`）。
9. **序号规则**：IMAP 序号按 `emailId` 升序，UID 即 `emailId`，`UIDVALIDITY` 固定为 1。
10. **已发送副本**：回复/发信时 cloud-mail 会自动记录 `Sent`（`type=1`），客户端无需 `APPEND`。

### 多用户场景

当前一个进程对应一个 cloud-mail 用户。需要服务多用户时：

- **每人一个实例**：最简单，各实例独立端口 / 独立证书
- **按登录用户名映射**：把 `BRIDGE_USERNAME` 改为“用户 → cloud-mail 凭据”的映射表，按登录用户名创建并复用各自的
  `Store`；改造点集中在 `main.rs` 的会话分发与配置结构（`Store` 已是独立 `Arc<Store>`）

---

## 与 cloud-mail 接口的映射

| IMAP / SMTP 行为 | cloud-mail 接口 |
| --- | --- |
| 登录 | `POST /api/login`（或 `CLOUD_MAIL_TOKEN`） |
| 邮箱账号列表 | `GET /api/account/list` |
| `SELECT` / `STATUS` / `FETCH` / 轮询 | `GET /api/email/list`（`type`、`timeSort`、`emailId` 游标、`size≤50`、`full=1`、`allReceive=1`） |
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
- 有附件时：外层 `multipart/mixed`，附件以 base64 + RFC 2231（`filename*=UTF-8''...`）编码
- `BODYSTRUCTURE` 按实际渲染结构生成，保证与 `BODY[]` 一致；`ENVELOPE` 从记录字段拼装
- `Message-ID` 缺失时合成 `<cloudmail.<emailId>@<BRIDGE_DOMAIN>>`
- 列表 / 元数据阶段使用**轻量渲染**（不下载附件即可算出 `RFC822.SIZE`、`BODYSTRUCTURE`），
  只有真正读取正文（`BODY[]` / `BODY[TEXT]` / `RFC822`）才下载附件

---

## 开发与发布

```bash
cargo test              # 单元测试（协议解析、MIME 渲染、工具函数）
cargo build --release   # 发布构建（LTO + strip，单文件二进制）
./scripts/build-dist.sh # 生成本地 dist/（与 Release 资产同名同结构）
```

目录结构：

```
src/
  main.rs      启动、命令行参数 / config.env 加载、TCP 监听与 TLS 握手、优雅退出
  config.rs    环境变量配置
  api.rs       cloud-mail HTTP 客户端（JWT 自动登录/刷新、接口封装）
  model.rs     cloud-mail 返回的数据结构（email / account / att）
  store.rs     账号、邮件快照、轮询、本地标志、渲染缓存、发信
  mime.rs      把邮件记录渲染为 RFC 5322 / MIME，构造 ENVELOPE / BODYSTRUCTURE
  imap.rs      IMAP4rev1 服务端（词法分析、指令分发、IDLE）
  smtp.rs      SMTP 服务端（AUTH、DATA 解析、发信）
  net.rs       带缓冲的连接抽象、TLS 证书加载
  util.rs      base64 / 日期 / 序列号集合 / quoted-printable 等工具
dev/           极简 mock cloud-mail 后端与协议层测试脚本
scripts/       build-dist.sh（本地打包 dist/）
.github/       release.yml（推送 v* 标签时自动构建并发布 GitHub Release）
```

### 本地联调（不需要真实 cloud-mail）

```bash
# 1) 启动 mock cloud-mail（模拟 /api/login、/api/email/list、/api/email/send 等）
python3 dev/cm_mock.py 8899 &

# 2) 以明文模式启动桥接程序
env CLOUD_MAIL_BASE_URL=http://127.0.0.1:8899 \
    CLOUD_MAIL_EMAIL=admin@example.com CLOUD_MAIL_PASSWORD=secret \
    BRIDGE_USERNAME=bridge BRIDGE_PASSWORD=s3cret \
    IMAP_ADDR=:1143 SMTP_ADDR= SUBMISSION_ADDR=:1250 \
    POLL_INTERVAL=5s STATE_FILE=/tmp/cm-smtp-state.json \
    ./target/debug/cloud-mail-smtp &

# 3) IMAP 全流程 / IDLE / SMTP 发信 / 附件 / 回复语义
python3 dev/e2e_test.py 1143 1250

# 4) 标准库 imaplib / smtplib 兼容性冒烟（需桥接程序带证书启动，见脚本头部注释）
python3 dev/stdlib_test.py
```

### 发布 Release

`.github/workflows/release.yml` 在推送 `v*` 标签时自动构建并创建 GitHub Release：

```bash
git tag v0.1.0
git push origin main --tags
```

产物（自动上传到 Release）：各平台 `tar.gz` + 裸二进制、`config.env.example`、`SHA256SUMS`。
也可在 Actions 页面手动触发（只构建、不发布）。

---

## 许可

MIT
