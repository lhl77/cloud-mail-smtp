# cloud-mail-smtp

用 **Rust** 写的 IMAP / SMTP 桥接程序：让 Thunderbird、Foxmail、Apple Mail（macOS / iOS）等标准邮件客户端，
通过常规的 **IMAP + SMTP** 协议使用部署在 Cloudflare Workers 上的 [cloud-mail](https://github.com/maillab/cloud-mail)。

```
┌────────────────────┐   IMAP 993 / SMTP 465·587   ┌────────────────────┐   HTTPS /api/*   ┌──────────────────────────┐
│  邮件客户端         │ ───────────────────────────► │  cloud-mail-smtp   │ ───────────────► │  cloud-mail (CF Workers) │
│  Thunderbird 等     │ ◄─────────────────────────── │  (本程序, 单二进制)  │ ◄─────────────── │  D1 / KV / R2            │
└────────────────────┘                             └────────────────────┘                  └──────────────────────────┘
```

Cloudflare Workers 不能监听公网 TCP 端口（`cloudflare:sockets` 的 `connect()` 只能**出站**；入站 TCP 需要
Spectrum / Workers 付费方案，且 Pro/Business 的 Spectrum 不终止 TLS），因此协议翻译交给部署在你自己的机器
（或免费 VPS / 树莓派）上的这个桥接程序完成。

程序**不做本地存储与队列**：每个 IMAP/SMTP 操作都实时翻译为 cloud-mail 的 HTTP 接口
（接口文档：<https://docs.skymail.ink/api/api-doc>，字段以 cloud-mail 源码 `mail-worker/src/api/*.js` 为准），
只在内存中缓存邮件快照，并把 cloud-mail 无法表达的少量状态（如“标记未读”、`\Answered`）写入本地状态文件。

---

## 功能

### IMAP（`IMAP4rev1`）

- 认证：`LOGIN`、`AUTHENTICATE PLAIN`、`AUTHENTICATE LOGIN`、`STARTTLS`
- 邮箱：`INBOX`（聚合当前用户**全部**账号的收件）、`Sent`（聚合全部账号的发件）
- 指令：`CAPABILITY` / `NOOP` / `LOGOUT` / `ID` / `ENABLE` / `NAMESPACE` /
  `SELECT` / `EXAMINE` / `STATUS` / `LIST` / `LSUB` / `SUBSCRIBE` / `UNSUBSCRIBE` /
  `CHECK` / `CLOSE` / `EXPUNGE` / `FETCH` / `SEARCH` / `STORE` / `UID` / `IDLE`
- `FETCH` 数据项：`FLAGS`、`UID`、`INTERNALDATE`、`RFC822.SIZE`、`ENVELOPE`、`BODYSTRUCTURE`、`BODY[]`（及 `HEADER` /
  `TEXT` / `HEADER.FIELDS` / `HEADER.FIELDS.NOT` / `<offset.count>` 部分读取与 `PEEK`）、
  `RFC822` / `RFC822.HEADER` / `RFC822.TEXT`，以及 `ALL` / `FAST` / `FULL` 宏
- `SEARCH` 关键字：`ALL`、`SEEN`/`UNSEEN`、`FLAGGED`/`UNFLAGGED`、`ANSWERED`/`UNANSWERED`、`DELETED`/`UNDELETED`、
  `DRAFT`/`UNDRAFT`、`FROM`/`TO`/`CC`/`BCC`/`SUBJECT`/`BODY`/`TEXT`/`HEADER`、`LARGER`/`SMALLER`、
  `BEFORE`/`ON`/`SINCE`（含 `SENT*` 同义词）、`UID`、序列号集合、`NOT`、`OR`、括号分组
- `IDLE`：本地有变更（轮询发现新邮件、其他连接改标志、成功发信）时立即推送 `EXISTS` / `EXPUNGE` / `FETCH (FLAGS)`
- 不支持：文件夹操作（`CREATE` / `DELETE` / `RENAME` / `COPY` / `MOVE` / `APPEND`）——cloud-mail 没有文件夹与
  服务端草稿；`CONDSTORE` / `QRESYNC` 等扩展

### SMTP

- `EHLO` / `HELO`、`AUTH PLAIN`、`AUTH LOGIN`、`MAIL`、`RCPT`、`DATA`、`RSET`、`NOOP`、`VRFY`、`HELP`、`QUIT`、`STARTTLS`
- 支持隐式 TLS（465）与 STARTTLS（587）
- 用 `mail-parser` 完整解析 MIME：收发件人、`Cc`、`Bcc`（信封收件人里未出现在 `To`/`Cc`/`Bcc` 的地址归入密送）、
  主题（RFC 2047 自动解码）、纯文本 / HTML 正文、附件（支持 base64 / quoted-printable / 8bit 等传输编码）
- 发信直接调用 cloud-mail `POST /api/email/send`，复用其权限校验、发件次数限制、敏感词、站内直投 / Cloudflare
  Email Sending / Resend 渠道选择，不绕过任何限制
- `In-Reply-To` 能匹配到库中邮件时，按 cloud-mail 的“回复”语义发送（`sendType=reply` + 原邮件 id），保留会话头
- 发件人（`From`）不是当前用户的邮箱账号时，回退到 `DEFAULT_FROM`（不填则回退到用户的第一个邮箱账号）

---

## 快速开始

### 1. 构建

需要 Rust 1.75+（stable）：

```bash
cargo build --release
# 产物：target/release/cloud-mail-smtp（单文件二进制，可拷到任意 Linux 机器运行）
```

#### 已构建产物（`dist/`）

仓库里已经构建好两份可直接运行的二进制（`dist/` 不入 git，可用 `scripts/build-dist.sh` 重新生成）：

| 文件 | 适用环境 |
| --- | --- |
| `cloud-mail-smtp-v<版本>-x86_64-linux-gnu` | 常规 Linux（需 glibc ≥ 2.34：Debian 12 / Ubuntu 22.04+ / RHEL 9+） |
| `cloud-mail-smtp-v<版本>-x86_64-linux-musl` | 静态链接（static-pie），任意 x86_64 Linux 直接运行（含 Alpine） |
| `SHA256SUMS` | 两份文件的 SHA-256 校验和 |

```bash
./scripts/build-dist.sh   # 重新构建（检测到 podman/docker 时一并产出静态版本）
chmod +x dist/cloud-mail-smtp-* && ./dist/cloud-mail-smtp-v0.1.0-x86_64-linux-musl
```

> 如需入库分发可执行文件：`git add -f dist` 即可（默认被 `.gitignore` 忽略）。

交叉编译示例（在 x86_64 机器上编 aarch64，用于树莓派 / ARM VPS）：

```bash
rustup target add aarch64-unknown-linux-musl
cargo build --release --target aarch64-unknown-linux-musl
```

### 2. 配置

```bash
cp config.env.example config.env
$EDITOR config.env        # 至少填 CLOUD_MAIL_BASE_URL / 登录凭据 / BRIDGE_PASSWORD
```

全部配置项见 [config.env.example](config.env.example)，均为环境变量：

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
| `TLS_CERT` / `TLS_KEY` |  | PEM 证书与私钥文件路径；不填则所有监听为明文 |
| `POLL_INTERVAL` |  | 轮询 cloud-mail 新邮件的间隔，默认 `30s`（内部最小 5s） |
| `STATE_FILE` |  | 本地状态文件，默认 `./cloud-mail-smtp-state.json` |
| `MAX_MESSAGE_SIZE` |  | 单封邮件上限，默认 25MB |
| `R2_DOMAIN` |  | 附件直链域名；不填自动读取 `/api/setting/websiteConfig` 的 `r2Domain` |
| `RUST_LOG` |  | 日志级别，默认 `info` |

### 3. 运行

```bash
# 本机（读 config.env）
set -a && . ./config.env && set +a
./target/release/cloud-mail-smtp

# Docker
docker build -t cloud-mail-smtp:local .
docker run -d --name cloud-mail-smtp --restart unless-stopped \
  --env-file config.env \
  -v /etc/letsencrypt:/certs:ro \
  -v cloud-mail-smtp-data:/data \
  -p 993:993 -p 465:465 -p 587:587 \
  cloud-mail-smtp:local
```

systemd 示例（`/etc/systemd/system/cloud-mail-smtp.service`）：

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

### 4. TLS 证书

需要一个覆盖 `imap.你的域名`（以及 `smtp.你的域名`）的证书，Let's Encrypt 即可：

```bash
certbot certonly --standalone -d imap.example.com -d smtp.example.com
# 然后设置：
# TLS_CERT=/etc/letsencrypt/live/imap.example.com/fullchain.pem
# TLS_KEY=/etc/letsencrypt/live/imap.example.com/privkey.pem
```

> DNS 只需新增 `imap.你的域名` / `smtp.你的域名` 的 A 记录指向运行桥接程序的主机；
> **MX 记录保持 Cloudflare Email Routing 不变**（收信仍走 Worker 的 `email()` 处理器）。

### 5. 客户端配置

| 客户端 | 收件服务器（IMAP） | 发件服务器（SMTP） | 认证 |
| --- | --- | --- | --- |
| Thunderbird | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465，SSL/TLS（或 587，STARTTLS） | 普通密码：`BRIDGE_USERNAME` / `BRIDGE_PASSWORD` |
| Apple Mail (macOS) | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 同上 |
| iOS 邮件 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 同上 |
| Foxmail / 其他 | `imap.你的域名`，993，SSL/TLS | `smtp.你的域名`，465 或 587 | 同上 |
| 本机调试 | `127.0.0.1`，`IMAP_ADDR` 对应端口（明文，无证书时） | `127.0.0.1`，`SUBMISSION_ADDR` 对应端口 | 同上 |

> 客户端里的“用户名”填 `BRIDGE_USERNAME` 即可（**不是** cloud-mail 账号邮箱）；
> 桥接程序面向的是 `CLOUD_MAIL_EMAIL` 那一个 cloud-mail 用户的**全部**邮箱账号。

---

## 行为说明与限制

1. **只有两个虚拟邮箱**：`INBOX`（全部账号收件）与 `Sent`（全部账号发件）。没有文件夹、服务端草稿、`APPEND`。
   在客户端里“保存到草稿”或“移动到文件夹”会失败（客户端通常会退回本地草稿）。
2. **不是真正的推送**：没有 IDLE 长连接，靠 `POLL_INTERVAL`（默认 30s）轮询 cloud-mail
   `GET /api/email/list`；轮询发现变化（以及同进程内发信成功、其他 IMAP 连接改标志）时，会立刻通过
   IDLE 推送给客户端。
3. **未读状态**：cloud-mail 只有“标记已读”（`PUT /api/email/read`）接口，没有“标记未读”。
   因此 `\Seen` 的**清除**只在本地生效（记在 `STATE_FILE`），Web 端仍显示已读。
4. **星标**：映射到 `/api/star/add`、`/api/star/cancel`，与 Web 端一致。
5. **删除是服务端删除**：`EXPUNGE` 调用 `DELETE /api/email/delete`。cloud-mail 默认是软删（`isDel`），
   但如果管理员开启了“同步删除”，则是**永久删除**，Web 端也无法恢复——请留意。
6. **发件人改写**：`From` 不在当前用户的邮箱账号里时，会被改写为 `DEFAULT_FROM`（未设置则为第一个账号），
   并在日志里提示。cloud-mail 会拒绝以他人身份发信（`sendEmailNotCurUser`），所以无法绕过。
7. **附件**：单封最多 10 个附件（cloud-mail 的 `attLimit`），超出时 SMTP 返回 `554`。
   收件方向的内嵌图片（`cid:`）按普通附件呈现，不做 HTML 内联替换。
8. **单套凭据**：`BRIDGE_USERNAME` / `BRIDGE_PASSWORD` 面向一个 cloud-mail 用户；此用户下的多个邮箱别名聚合在一个
   `INBOX` 里（对应 cloud-mail 的 `allReceive=1`）。
9. **排序**：IMAP 序号按 cloud-mail 的 `emailId` 升序（UID 即 `emailId`），`UIDVALIDITY` 固定为 1。
10. **只读命令之外的“草稿/已发送副本”**：回复发信时 `Sent` 会由 cloud-mail 自动记录（`type=1`），无需客户端再 `APPEND`。

### 多用户场景的改造方向

当前一个进程对应一个 cloud-mail 用户。需要服务多个用户时有两条路：

- **每人一个实例**：最简单，每套进程独立端口 / 独立 TLS（可用 SNI 或不同端口复用一台机器）。
- **按登录用户名映射**：把 `BRIDGE_USERNAME` 改为“用户 → cloud-mail 凭据”的映射表（例如配置文件或数据库），
  连接建立后按登录用户名创建各自的 `Store` 并按用户名复用；再配合每个用户自己的 API token（若服务端后续提供）。
  `Store` 已经封装成一个 `Arc<Store>`，改造点集中在 `main.rs` 的会话分发与配置结构。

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

- 有 HTML 正文时：`multipart/alternative`（`text/plain` + `text/html`），两者都使用 quoted-printable
- 只有 HTML 时：`text/plain` 由 HTML 粗略提取后与 HTML 组成 alternative
- 有附件时：外层包一层 `multipart/mixed`，附件以 base64 + RFC 2231（`filename*=UTF-8''...`）编码
- `BODYSTRUCTURE` 按实际渲染结构生成，保证与 `BODY[]` 一致；`ENVELOPE` 从记录字段直接拼装
- `Message-ID` 缺失时合成 `<cloudmail.<emailId>@<BRIDGE_DOMAIN>>`
- 列表 / 元数据阶段使用**轻量渲染**（不下载附件内容即可算出 `RFC822.SIZE`、`BODYSTRUCTURE`），
  只有真正读取正文（`BODY[]` / `BODY[TEXT]` / `RFC822`）时才下载附件

---

## 开发与测试

```bash
cargo test              # 单元测试（协议解析、MIME 渲染、工具函数）
cargo build --release   # 发布构建（LTO + strip，单文件二进制）
# 可选：cargo clippy -- -D warnings（需已安装 clippy 组件）
```

目录结构：

```
src/
  main.rs      启动、配置加载、TCP 监听与 TLS 握手、优雅退出
  config.rs    环境变量配置
  api.rs       cloud-mail HTTP 客户端（JWT 自动登录/刷新、接口封装）
  model.rs     cloud-mail 返回的数据结构（email / account / att）
  store.rs     账号、邮件快照、轮询、本地标志、渲染缓存、发信
  mime.rs      把邮件记录渲染为 RFC 5322 / MIME，构造 ENVELOPE / BODYSTRUCTURE
  imap.rs      IMAP4rev1 服务端（词法分析、指令分发、IDLE）
  smtp.rs      SMTP 服务端（AUTH、DATA 解析、发信）
  net.rs       带缓冲的连接抽象、TLS 证书加载
  util.rs      base64 / 日期 / 序列号集合 / quoted-printable 等工具
```

本地联调（不需要真实 cloud-mail）：`dev/` 目录提供了极简 mock 后端与协议层测试脚本：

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

# 3) 跑协议测试（IMAP 全流程 / IDLE / SMTP 发信 / 附件 / 回复语义）
python3 dev/e2e_test.py 1143 1250

# 4) 用标准库 imaplib / smtplib 做兼容性冒烟（需桥接程序带证书启动，见脚本头部注释）
python3 dev/stdlib_test.py
```

`cargo test` 覆盖纯逻辑部分（词法分析、FETCH/SEARCH 解析、MIME 渲染、序列号集合、quoted-printable 等）；
协议层最终仍建议用真实客户端（Thunderbird / Apple Mail）联调一次。

---

## 许可

MIT
