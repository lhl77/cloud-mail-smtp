//! IMAP4rev1 服务端：把 cloud-mail 的收件 / 发件记录翻译为 IMAP 协议。
//!
//! 登录透传 cloud-mail 账号：用户名为 cloud-mail 登录邮箱，密码为 cloud-mail 密码。
//! 邮箱（文件夹）映射：
//! - `user@example.com`（多邮箱）：`INBOX` / `Sent`（全部邮箱聚合）
//!   + 每个邮箱 `<邮箱地址>`（收件）/ `Sent:<邮箱地址>`（发件）
//! - `user@example.com*`（单邮箱）：只暴露该邮箱的 `INBOX` / `Sent`
//!
//! 支持的指令：CAPABILITY / NOOP / LOGOUT / ID / LOGIN / AUTHENTICATE / STARTTLS /
//! SELECT / EXAMINE / STATUS / LIST / LSUB / SUBSCRIBE / UNSUBSCRIBE / CHECK /
//! CLOSE / EXPUNGE / FETCH / SEARCH / STORE / UID / IDLE / NAMESPACE / ENABLE。
//!
//! 不支持（不本地抵销、不落盘，指令直接失败）：文件夹操作（CREATE/DELETE/RENAME/COPY/MOVE/APPEND）、
//! 清除 `\Seen`（cloud-mail 无“标记未读”接口）、`\Answered`、草稿、自定义关键词、CONDSTORE / QRESYNC。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::mime;
use crate::model::EmailItem;
use crate::net::{null_conn, AsyncStream, Conn};
use crate::registry::Registry;
use crate::store::{Folder, LoginMode, Store};
use crate::util::*;

// ---------- 入口 ----------

/// 处理一条 IMAP 连接。`implicit_tls` 为 true 时连接已由监听层完成 TLS 握手。
pub async fn serve(
    stream: Box<dyn AsyncStream>,
    registry: Arc<Registry>,
    tls: Option<TlsAcceptor>,
    implicit_tls: bool,
) {
    let conn = Conn::new(stream);
    let mut s = Session {
        registry,
        conn,
        tls,
        tls_active: implicit_tls,
        authed: false,
        store: None,
        mode: LoginMode::Multi,
        selected: None,
        read_only: false,
        known: Vec::new(),
        known_flags: HashMap::new(),
    };
    if let Err(e) = s.run().await {
        debug!("IMAP 会话结束: {}", e);
    }
}

// ---------- 词法分析 ----------

/// 解析后的命令参数：原子、字符串（quoted / literal）、括号列表。
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Atom(String),
    Str(String),
    List(Vec<Tok>),
}

impl Tok {
    fn atom(&self) -> Option<&str> {
        match self {
            Tok::Atom(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// 取字符串值（原子或字符串都视作字符串）。
    fn string(&self) -> Option<String> {
        match self {
            Tok::Atom(s) | Tok::Str(s) => Some(s.clone()),
            Tok::List(_) => None,
        }
    }
}

fn skip_ws(c: &[char], pos: &mut usize) {
    while *pos < c.len() && (c[*pos] == ' ' || c[*pos] == '\t') {
        *pos += 1;
    }
}

fn tokenize(input: &[u8]) -> Option<Vec<Tok>> {
    let s = String::from_utf8_lossy(input);
    let chars: Vec<char> = s.chars().collect();
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        skip_ws(&chars, &mut pos);
        if pos >= chars.len() {
            break;
        }
        if chars[pos] == ')' {
            pos += 1;
            continue;
        }
        out.push(parse_tok(&chars, &mut pos)?);
    }
    Some(out)
}

fn parse_tok(c: &[char], pos: &mut usize) -> Option<Tok> {
    skip_ws(c, pos);
    if *pos >= c.len() {
        return None;
    }
    match c[*pos] {
        '(' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws(c, pos);
                if *pos >= c.len() {
                    return None;
                }
                if c[*pos] == ')' {
                    *pos += 1;
                    break;
                }
                items.push(parse_tok(c, pos)?);
            }
            Some(Tok::List(items))
        }
        '"' => {
            *pos += 1;
            let mut s = String::new();
            while *pos < c.len() {
                let ch = c[*pos];
                if ch == '\\' && *pos + 1 < c.len() {
                    s.push(c[*pos + 1]);
                    *pos += 2;
                    continue;
                }
                if ch == '"' {
                    *pos += 1;
                    break;
                }
                s.push(ch);
                *pos += 1;
            }
            Some(Tok::Str(s))
        }
        _ => {
            // 原子：`[ ... ]` 内部允许空格与括号（如 BODY[HEADER.FIELDS (FROM TO)]）
            let mut s = String::new();
            let mut bracket = 0i32;
            while *pos < c.len() {
                let ch = c[*pos];
                if ch == '[' {
                    bracket += 1;
                } else if ch == ']' {
                    bracket -= 1;
                }
                if bracket <= 0 && (ch == ' ' || ch == '\t' || ch == '(' || ch == ')') {
                    break;
                }
                s.push(ch);
                *pos += 1;
            }
            if s.is_empty() {
                return None;
            }
            Some(Tok::Atom(s))
        }
    }
}

fn io_err(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::Other, e.to_string())
}

/// 去掉 IMAP 响应文本中的换行，避免响应被注入。
fn sanitize_text(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .take(200)
        .collect()
}

// ---------- 会话 ----------

struct Session {
    registry: Arc<Registry>,
    conn: Conn,
    tls: Option<TlsAcceptor>,
    /// 当前连接是否已处于 TLS 之下
    tls_active: bool,
    authed: bool,
    /// 认证成功后的用户共享状态
    store: Option<Arc<Store>>,
    /// 登录模式（用户名带 `*` 为单邮箱）
    mode: LoginMode,
    selected: Option<Folder>,
    read_only: bool,
    /// 客户端视角下的邮箱内容（按 emailId 升序），下标+1 即 IMAP 序号
    known: Vec<u64>,
    /// 上次告知客户端的标志（用于增量发送 FETCH FLAGS）
    known_flags: HashMap<u64, Vec<String>>,
}

impl Session {
    async fn send(&mut self, s: &str) -> io::Result<()> {
        self.conn.write_all(s.as_bytes()).await
    }

    async fn ok(&mut self, tag: &str, text: &str) -> io::Result<()> {
        self.send(&format!("{} OK {}\r\n", tag, text)).await
    }

    async fn no(&mut self, tag: &str, text: &str) -> io::Result<()> {
        self.send(&format!("{} NO {}\r\n", tag, text)).await
    }

    async fn bad(&mut self, tag: &str, text: &str) -> io::Result<()> {
        self.send(&format!("{} BAD {}\r\n", tag, text)).await
    }

    fn capabilities(&self) -> String {
        let mut v = vec!["IMAP4rev1", "AUTH=PLAIN", "IDLE", "NAMESPACE", "ID"];
        if self.tls.is_some() && !self.tls_active {
            v.push("STARTTLS");
        }
        v.join(" ")
    }

    /// 已认证会话的共享状态。
    fn st(&self) -> &Arc<Store> {
        self.store.as_ref().expect("authenticated session has store")
    }

    /// 透传登录 cloud-mail 账号（用户名可带 `*` 后缀表示单邮箱模式）。
    async fn do_login(&mut self, user: &str, pass: &str) -> Result<(), String> {
        let (store, mode) = match self.registry.login(user, pass).await {
            Ok(v) => v,
            Err(e) => {
                warn!("IMAP 认证失败: {} — {}", user, sanitize_text(&e));
                return Err(e);
            }
        };
        info!("IMAP 认证成功: {}", user);
        self.store = Some(store);
        self.mode = mode;
        self.authed = true;
        self.selected = None;
        self.known.clear();
        self.known_flags.clear();
        Ok(())
    }

    async fn greeting(&mut self) -> io::Result<()> {
        let caps = self.capabilities();
        let domain = self.registry.cfg().imap_domain.clone();
        self.send(&format!(
            "* OK [CAPABILITY {}] {} IMAP4rev1 cloud-mail-smtp ready\r\n",
            caps, domain
        ))
        .await
    }

    async fn run(&mut self) -> io::Result<()> {
        self.greeting().await?;
        loop {
            let line = match self.conn.read_line().await? {
                Some(l) => l,
                None => return Ok(()),
            };
            if line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            let full = self.read_full_command(line).await?;
            let toks = match tokenize(&full) {
                Some(t) => t,
                None => {
                    self.send("* BAD Invalid command\r\n").await?;
                    continue;
                }
            };
            let tag = toks
                .first()
                .and_then(|t| t.atom())
                .unwrap_or("*")
                .to_string();
            if toks.len() < 2 {
                self.bad(&tag, "Missing command").await?;
                continue;
            }
            let cmd = toks[1].atom().unwrap_or("").to_ascii_uppercase();
            let args = if toks.len() > 2 { &toks[2..] } else { &[][..] };

            // 执行命令前先把邮箱变化推给客户端（IDLE 内部自己同步）
            if self.authed
                && self.selected.is_some()
                && !matches!(cmd.as_str(), "IDLE" | "LOGOUT" | "CLOSE")
            {
                self.sync_view().await?;
            }

            let quit = self.dispatch(&tag, &cmd, args).await?;
            if quit {
                return Ok(());
            }
        }
    }

    /// 读取完整命令：把 `{n}` 字面量读入并转成 quoted 字符串，便于后续词法分析。
    async fn read_full_command(&mut self, mut line: Vec<u8>) -> io::Result<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        loop {
            let s = String::from_utf8_lossy(&line).to_string();
            let trimmed = s.trim_end();
            let mut continued = false;
            if trimmed.ends_with('}') {
                if let Some(open) = trimmed.rfind('{') {
                    let inner = trimmed[open + 1..trimmed.len() - 1].trim_end_matches('+');
                    if let Ok(n) = inner.parse::<usize>() {
                        // 限制 16MB，防止恶意超大 literal
                        if n <= 16 * 1024 * 1024 {
                            out.extend_from_slice(trimmed[..open].as_bytes());
                            let lit = self.conn.read_exact_n(n).await?;
                            out.push(b'"');
                            for &b in &lit {
                                match b {
                                    b'"' | b'\\' => {
                                        out.push(b'\\');
                                        out.push(b);
                                    }
                                    b'\r' | b'\n' => out.push(b' '),
                                    _ => out.push(b),
                                }
                            }
                            out.push(b'"');
                            line = self.conn.read_line().await?.unwrap_or_default();
                            continued = true;
                        }
                    }
                }
            }
            if !continued {
                out.extend_from_slice(trimmed.as_bytes());
                break;
            }
        }
        Ok(out)
    }

    // ---------- 命令分发 ----------

    async fn dispatch(&mut self, tag: &str, cmd: &str, args: &[Tok]) -> io::Result<bool> {
        let needs_auth = !matches!(
            cmd,
            "CAPABILITY"
                | "NOOP"
                | "LOGOUT"
                | "ID"
                | "LOGIN"
                | "AUTHENTICATE"
                | "STARTTLS"
                | "ENABLE"
        );
        if needs_auth && !self.authed {
            self.no(tag, "[AUTHENTICATIONFAILED] Please authenticate first")
                .await?;
            return Ok(false);
        }

        match cmd {
            "CAPABILITY" => {
                let caps = self.capabilities();
                self.send(&format!("* CAPABILITY {}\r\n", caps)).await?;
                self.ok(tag, "CAPABILITY completed").await?;
            }
            "NOOP" => {
                // 客户端主动同步（部分客户端的「刷新/获取新邮件」）：立即拉取最新邮件
                self.sync_selected().await?;
                self.ok(tag, "NOOP completed").await?;
            }
            "CHECK" => {
                self.sync_selected().await?;
                self.ok(tag, "CHECK completed").await?;
            }
            "LOGOUT" => {
                self.send("* BYE cloud-mail-smtp logging out\r\n").await?;
                self.ok(tag, "LOGOUT completed").await?;
                return Ok(true);
            }
            "ID" => {
                self.send("* ID NIL\r\n").await?;
                self.ok(tag, "ID completed").await?;
            }
            "ENABLE" => {
                self.send("* ENABLED\r\n").await?;
                self.ok(tag, "ENABLE completed").await?;
            }
            "LOGIN" => {
                let user = args
                    .first()
                    .and_then(|t| t.string())
                    .unwrap_or_default();
                let pass = args.get(1).and_then(|t| t.string()).unwrap_or_default();
                if self.authed {
                    self.ok(tag, "LOGIN completed").await?;
                } else {
                    match self.do_login(&user, &pass).await {
                        Ok(()) => {
                            let caps = self.capabilities();
                            self.send(&format!(
                                "{} OK [CAPABILITY {}] LOGIN completed\r\n",
                                tag, caps
                            ))
                            .await?;
                        }
                        Err(msg) => {
                            self.no(tag, &format!("[AUTHENTICATIONFAILED] {}", sanitize_text(&msg)))
                                .await?;
                        }
                    }
                }
            }
            "AUTHENTICATE" => self.cmd_authenticate(tag, args).await?,
            "STARTTLS" => {
                if self.tls_active || self.tls.is_none() {
                    self.no(tag, "STARTTLS not available").await?;
                } else {
                    self.send(&format!("{} OK Begin TLS negotiation now\r\n", tag))
                        .await?;
                    self.upgrade_tls().await?;
                    // RFC 3501：STARTTLS 后必须重新开始（清空认证与选中状态）
                    self.authed = false;
                    self.store = None;
                    self.mode = LoginMode::Multi;
                    self.selected = None;
                    self.known.clear();
                    self.known_flags.clear();
                }
            }
            "NAMESPACE" => {
                self.send("* NAMESPACE ((\"\" \"/\")) NIL NIL\r\n").await?;
                self.ok(tag, "NAMESPACE completed").await?;
            }
            "SELECT" => self.cmd_select(tag, false, args).await?,
            "EXAMINE" => self.cmd_select(tag, true, args).await?,
            "STATUS" => self.cmd_status(tag, args).await?,
            "LIST" | "LSUB" => self.cmd_list(tag, args, cmd == "LSUB").await?,
            "SUBSCRIBE" | "UNSUBSCRIBE" => self.ok(tag, &format!("{} completed", cmd)).await?,
            "CREATE" | "DELETE" | "RENAME" | "APPEND" | "COPY" | "MOVE" => {
                self.no(
                    tag,
                    &format!("{} not supported (cloud-mail has no folders)", cmd),
                )
                .await?
            }
            "CLOSE" => self.cmd_close(tag).await?,
            "EXPUNGE" => self.cmd_expunge(tag, false, None).await?,
            "FETCH" => self.cmd_fetch(tag, false, args).await?,
            "SEARCH" => self.cmd_search(tag, false, args).await?,
            "STORE" => self.cmd_store(tag, false, args).await?,
            "UID" => {
                let sub = args
                    .first()
                    .and_then(|t| t.atom())
                    .unwrap_or("")
                    .to_ascii_uppercase();
                let rest = if args.len() > 1 { &args[1..] } else { &[][..] };
                match sub.as_str() {
                    "FETCH" => self.cmd_fetch(tag, true, rest).await?,
                    "SEARCH" => self.cmd_search(tag, true, rest).await?,
                    "STORE" => self.cmd_store(tag, true, rest).await?,
                    "EXPUNGE" => {
                        let set = rest.first().and_then(|t| t.string());
                        self.cmd_expunge(tag, true, set.as_deref()).await?
                    }
                    "COPY" | "MOVE" => {
                        self.no(
                            tag,
                            &format!("UID {} not supported (no folders)", sub),
                        )
                        .await?
                    }
                    _ => self.bad(tag, "Unknown UID subcommand").await?,
                }
            }
            "IDLE" => return self.cmd_idle(tag).await,
            _ => self.bad(tag, &format!("Unknown command {}", cmd)).await?,
        }
        Ok(false)
    }

    async fn cmd_authenticate(&mut self, tag: &str, args: &[Tok]) -> io::Result<()> {
        let mech = args
            .first()
            .and_then(|t| t.atom())
            .unwrap_or("")
            .to_ascii_uppercase();
        let creds = match mech.as_str() {
            "PLAIN" => {
                let payload = match args.get(1).and_then(|t| t.string()) {
                    Some(ir) if ir == "=" => String::new(),
                    Some(ir) => ir,
                    None => {
                        self.send("+ \r\n").await?;
                        let line = self.conn.read_line().await?.unwrap_or_default();
                        String::from_utf8_lossy(&line).to_string()
                    }
                };
                let raw = b64_decode(payload.trim()).unwrap_or_default();
                let parts: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
                let (u, p) = match parts.len() {
                    3 => (
                        String::from_utf8_lossy(parts[1]).to_string(),
                        String::from_utf8_lossy(parts[2]).to_string(),
                    ),
                    2 => (
                        String::from_utf8_lossy(parts[0]).to_string(),
                        String::from_utf8_lossy(parts[1]).to_string(),
                    ),
                    _ => (String::new(), String::new()),
                };
                Some((u, p))
            }
            "LOGIN" => {
                self.send("+ VXNlcm5hbWU6\r\n").await?;
                let u = self.conn.read_line().await?.unwrap_or_default();
                let u = b64_decode(String::from_utf8_lossy(&u).trim())
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .unwrap_or_default();
                self.send("+ UGFzc3dvcmQ6\r\n").await?;
                let p = self.conn.read_line().await?.unwrap_or_default();
                let p = b64_decode(String::from_utf8_lossy(&p).trim())
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .unwrap_or_default();
                Some((u, p))
            }
            _ => None,
        };

        match creds {
            Some((u, p)) => match self.do_login(&u, &p).await {
                Ok(()) => {
                    let caps = self.capabilities();
                    self.send(&format!(
                        "{} OK [CAPABILITY {}] AUTHENTICATE completed\r\n",
                        tag, caps
                    ))
                    .await
                }
                Err(msg) => {
                    self.no(tag, &format!("[AUTHENTICATIONFAILED] {}", sanitize_text(&msg)))
                        .await
                }
            },
            None => {
                self.no(tag, "Unsupported authentication mechanism")
                    .await
            }
        }
    }

    async fn upgrade_tls(&mut self) -> io::Result<()> {
        let acceptor = match self.tls.clone() {
            Some(a) => a,
            None => return Ok(()),
        };
        let old = std::mem::replace(&mut self.conn, null_conn());
        let inner = old.into_inner();
        let tls_stream = acceptor.accept(inner).await.map_err(io_err)?;
        self.conn = Conn::new(Box::new(tls_stream));
        self.tls_active = true;
        Ok(())
    }

    // ---------- SELECT / STATUS / LIST ----------

    /// 客户端主动同步时拉取当前选中文件夹的最新邮件，并在仅追加新邮件时推送 `* N EXISTS`。
    /// （节流 5 秒，失败不报错；删除/重排不在这里改序号，等下次 SELECT。）
    async fn sync_selected(&mut self) -> io::Result<()> {
        if !self.authed {
            return Ok(());
        }
        let key = match &self.selected {
            Some(f) => f.key,
            None => return Ok(()),
        };
        let store = self.st().clone();
        if !store.sync_on_demand(key).await {
            return Ok(());
        }
        if let Some(snap) = store.snapshot(key) {
            let ids: Vec<u64> = snap.items.iter().map(|i| i.email_id).collect();
            // 只在原有序号前缀不变（纯追加新邮件）时更新，避免序号错位
            if ids.len() > self.known.len() && ids[..self.known.len()] == self.known[..] {
                self.known = ids;
                self.send(&format!("* {} EXISTS\r\n", self.known.len()))
                    .await?;
            }
        }
        Ok(())
    }

    async fn cmd_select(&mut self, tag: &str, readonly: bool, args: &[Tok]) -> io::Result<()> {
        let name = match args.first().and_then(|t| t.string()) {
            Some(n) => n,
            None => return self.bad(tag, "Missing mailbox name").await,
        };
        let store = self.st().clone();
        let folder = match store.find_folder(&self.mode, &name) {
            Some(f) => f,
            None => return self.no(tag, "Mailbox does not exist").await,
        };
        // 客户端 SELECT 也算一次同步：先抄一下最新邮件（节流 5 秒；无快照时交给 ensure_snapshot 全量拉）
        store.sync_on_demand(folder.key).await;
        let snap = match store.ensure_snapshot(folder.key).await {
            Ok(s) => s,
            Err(e) => return self.no(tag, &format!("Cannot open mailbox: {}", e)).await,
        };
        self.selected = Some(folder);
        self.read_only = readonly;
        self.known = snap.items.iter().map(|i| i.email_id).collect();
        self.known_flags.clear();
        for it in &snap.items {
            self.known_flags.insert(it.email_id, store.flags_for(it));
        }
        let uidnext = self.known.last().copied().unwrap_or(0) + 1;
        let uidvalidity = snap.uid_validity;
        let resp = format!(
            "* {} EXISTS\r\n\
             * 0 RECENT\r\n\
             * OK [UIDVALIDITY {}] UIDs valid\r\n\
             * OK [UIDNEXT {}] Predicted next UID\r\n\
             * FLAGS (\\Seen \\Flagged \\Deleted)\r\n\
             * OK [PERMANENTFLAGS (\\Seen \\Flagged \\Deleted)] Flags permitted\r\n\
             {} OK [{}] {} completed\r\n",
            self.known.len(),
            uidvalidity,
            uidnext,
            tag,
            if readonly { "READ-ONLY" } else { "READ-WRITE" },
            if readonly { "EXAMINE" } else { "SELECT" }
        );
        self.send(&resp).await
    }

    async fn cmd_status(&mut self, tag: &str, args: &[Tok]) -> io::Result<()> {
        let name = args.first().and_then(|t| t.string()).unwrap_or_default();
        let store = self.st().clone();
        let folder = match store.find_folder(&self.mode, &name) {
            Some(f) => f,
            None => return self.no(tag, "Mailbox does not exist").await,
        };
        // RFC 3501 规定状态项用括号包裹 `(MESSAGES UNSEEN ...)`，但少数客户端会省略括号
        // 直接跟项目列表（`STATUS INBOX MESSAGES`），两种写法都接受，避免返回空 `()`。
        let want: Vec<String> = match args.get(1) {
            Some(Tok::List(l)) => l
                .iter()
                .filter_map(|t| t.atom())
                .map(|s| s.to_ascii_uppercase())
                .collect(),
            Some(_) => args[1..]
                .iter()
                .filter_map(|t| t.atom())
                .map(|s| s.to_ascii_uppercase())
                .collect(),
            None => Vec::new(),
        };
        // 客户端 STATUS 也是同步：先抄一下最新邮件（节流 5 秒）
        store.sync_on_demand(folder.key).await;
        let (messages, unseen, uidnext, uidvalidity, sizes) =
            match store.ensure_snapshot(folder.key).await {
                Ok(s) => (
                    s.items.len(),
                    s.items.iter().filter(|i| !store.is_seen(i)).count(),
                    s.items.last().map(|i| i.email_id + 1).unwrap_or(1),
                    s.uid_validity,
                    s.items.iter().map(|i| i.approx_size()).sum::<u64>(),
                ),
                Err(e) => {
                    // 快照抓取失败（云端瞬时故障等）时退化为一次轻量探测，
                    // 至少返回邮件总数，而不是直接 NO 导致客户端显示不出收件箱总数。
                    warn!("STATUS {} 快照失败（{}），改轻量探测总数", folder.name, e);
                    match store.probe_total(folder.key).await {
                        Ok(total) => (total as usize, 0, 1, 1, 0),
                        Err(e2) => {
                            return self
                                .no(tag, &format!("Cannot open mailbox: {}", e2))
                                .await
                        }
                    }
                }
            };
        let mut parts = Vec::new();
        for w in &want {
            match w.as_str() {
                "MESSAGES" => parts.push(format!("MESSAGES {}", messages)),
                "UNSEEN" => parts.push(format!("UNSEEN {}", unseen)),
                "UIDNEXT" => parts.push(format!("UIDNEXT {}", uidnext)),
                "UIDVALIDITY" => parts.push(format!("UIDVALIDITY {}", uidvalidity)),
                "RECENT" => parts.push("RECENT 0".to_string()),
                "SIZE" => parts.push(format!("SIZE {}", sizes)),
                _ => {}
            }
        }
        // 回显客户端发来的邮箱名（保留大小写），严格按原字符串比对 STATUS 响应的客户端
        // 也能识别出这是它请求的邮箱。
        let echo = if name.is_empty() { folder.name.clone() } else { name };
        self.send(&format!(
            "* STATUS {} ({})\r\n",
            imap_quoted(&echo),
            parts.join(" ")
        ))
        .await?;
        self.ok(tag, "STATUS completed").await
    }

    async fn cmd_list(&mut self, tag: &str, args: &[Tok], lsub: bool) -> io::Result<()> {
        let pattern = args
            .get(1)
            .and_then(|t| t.string())
            .unwrap_or_else(|| "*".to_string());
        let verb = if lsub { "LSUB" } else { "LIST" };
        if pattern.is_empty() {
            self.send(&format!("* {} (\\Noselect) \"/\" \"\"\r\n", verb))
                .await?;
            return self.ok(tag, &format!("{} completed", verb)).await;
        }
        let store = self.st().clone();
        let folders = store.folders(&self.mode);
        let upper = pattern.to_ascii_uppercase();
        for f in &folders {
            let name = &f.name;
            if imap_wildcard_match(&pattern, name, '/') || imap_wildcard_match(&upper, name, '/') {
                // 当前文件夹命名是扁平的（`<地址>` / `Sent:<地址>`），保留子文件夹判断以兼容嵌套名
                let prefix = format!("{}/", name);
                let has_children = folders
                    .iter()
                    .any(|c| c.name.len() > prefix.len() && c.name.starts_with(&prefix));
                self.send(&format!(
                    "* {} ({}) \"/\" {}\r\n",
                    verb,
                    if has_children {
                        "\\HasChildren"
                    } else {
                        "\\HasNoChildren"
                    },
                    imap_quoted(name)
                ))
                .await?;
            }
        }
        self.ok(tag, &format!("{} completed", verb)).await
    }

    // ---------- 视图同步 ----------

    /// 对比客户端已知快照与最新快照，发送 EXPUNGE / EXISTS / FETCH FLAGS。
    async fn sync_view(&mut self) -> io::Result<()> {
        let key = match &self.selected {
            Some(f) => f.key,
            None => return Ok(()),
        };
        let store = self.st().clone();
        let snap = match store.snapshot(key) {
            Some(s) => s,
            None => return Ok(()),
        };
        let new_uids: Vec<u64> = snap.items.iter().map(|i| i.email_id).collect();

        // 1) 已移除的邮件 → EXPUNGE
        let new_set: HashSet<u64> = new_uids.iter().copied().collect();
        let mut i = 0;
        while i < self.known.len() {
            if !new_set.contains(&self.known[i]) {
                let uid = self.known[i];
                self.send(&format!("* {} EXPUNGE\r\n", i + 1)).await?;
                self.known.remove(i);
                self.known_flags.remove(&uid);
            } else {
                i += 1;
            }
        }

        // 2) 新增的邮件 → EXISTS
        let known_set: HashSet<u64> = self.known.iter().copied().collect();
        let mut added = 0usize;
        for uid in &new_uids {
            if !known_set.contains(uid) {
                self.known.push(*uid);
                added += 1;
            }
        }
        if added > 0 {
            self.known.sort_unstable();
            let n = self.known.len();
            self.send(&format!("* {} EXISTS\r\n", n)).await?;
        }

        // 3) 标志变化 → FETCH FLAGS
        for it in &snap.items {
            let seq = match self.known.binary_search(&it.email_id) {
                Ok(idx) => idx + 1,
                Err(_) => continue,
            };
            let cur = store.flags_for(it);
            let cur_s = cur.join(" ");
            let old_s = self
                .known_flags
                .get(&it.email_id)
                .map(|v| v.join(" "))
                .unwrap_or_default();
            if old_s != cur_s {
                self.known_flags.insert(it.email_id, cur);
                self.send(&format!(
                    "* {} FETCH (UID {} FLAGS ({}))\r\n",
                    seq, it.email_id, cur_s
                ))
                .await?;
            }
        }
        Ok(())
    }

    /// 把 IMAP 序列号 / UID 集合解析为 `(序号, uid)` 列表。
    fn resolve_set(&self, set: &str, uid_mode: bool) -> Option<Vec<(u32, u64)>> {
        let mut out = Vec::new();
        if uid_mode {
            let max = self.known.last().copied().unwrap_or(0);
            let ids = parse_id_set(set, max)?;
            for id in ids {
                if let Ok(idx) = self.known.binary_search(&id) {
                    out.push(((idx + 1) as u32, id));
                }
            }
        } else {
            let max = self.known.len() as u64;
            let seqs = parse_id_set(set, max)?;
            for s in seqs {
                if s >= 1 && (s as usize) <= self.known.len() {
                    out.push((s as u32, self.known[(s - 1) as usize]));
                }
            }
        }
        Some(out)
    }

    // ---------- FETCH ----------

    async fn cmd_fetch(&mut self, tag: &str, uid_mode: bool, args: &[Tok]) -> io::Result<()> {
        let set = match args.first().and_then(|t| t.string()) {
            Some(s) => s,
            None => return self.bad(tag, "Missing sequence set").await,
        };
        let items = match parse_fetch_items(args.get(1)) {
            Some(v) if !v.is_empty() => v,
            _ => return self.bad(tag, "Invalid fetch items").await,
        };
        let entries = match self.resolve_set(&set, uid_mode) {
            Some(e) => e,
            None => return self.bad(tag, "Invalid sequence set").await,
        };
        let key = match &self.selected {
            Some(f) => f.key,
            None => return self.bad(tag, "No mailbox selected").await,
        };
        let store = self.st().clone();
        let snap = match store.snapshot(key) {
            Some(s) => s,
            None => return self.ok(tag, "FETCH completed").await,
        };

        // 需要正文（而非仅头部）时才下载附件
        let need_full = items.iter().any(|i| match i {
            FetchItem::Body { section, .. } => !section.is_header_only(),
            FetchItem::Rfc822 | FetchItem::Rfc822Text => true,
            _ => false,
        });
        // 非 PEEK 的正文读取会把邮件标记为已读
        let mark_seen = items.iter().any(|i| match i {
            FetchItem::Body {
                peek,
                section,
                partial: _,
            } => !*peek && !section.is_header_only(),
            FetchItem::Rfc822 | FetchItem::Rfc822Text => true,
            _ => false,
        });
        // 快照里是摘要（full=0）；若本次 FETCH 需要 BODYSTRUCTURE/SIZE/正文/头，
        // 先并发预取所有涉及的完整记录（FLAGS/UID/INTERNALDATE 不会发云端请求）。
        //
        // 注意：ENVELOPE **不**在此列。ENVELOPE 需要的日期/主题/收件人/发件人摘要里都有，
        // 缺的只有真实的 Message-ID / In-Reply-To（摘要接口不返回）→ 用稳定的合成
        // Message-ID `cloudmail.<emailId>@<域>` 代替（与 `msgid_keys` 一致，回复仍能匹配）。
        // 否则客户端列举邮箱（如 Thunderbird 打开文件夹）会为每封邮件发一次 full=1 请求，
        // 而 /email/list 每次调用服务端都要 count(*) 扫全表，读取量爆炸。
        let need_full_item = items.iter().any(|it| {
            matches!(
                it,
                FetchItem::BodyStructure
                    | FetchItem::Rfc822Size
                    | FetchItem::Body { .. }
                    | FetchItem::Rfc822
                    | FetchItem::Rfc822Header
                    | FetchItem::Rfc822Text
            )
        });
        if need_full_item {
            let mut want: Vec<EmailItem> = Vec::new();
            for (_, uid) in &entries {
                if let Ok(idx) = snap.items.binary_search_by_key(uid, |i| i.email_id) {
                    let it = &snap.items[idx];
                    if it.partial {
                        want.push(it.clone());
                    }
                }
            }
            if !want.is_empty() {
                store.prefetch_full(&want).await;
            }
        }

        for (seq, uid) in entries {
            let item = match snap.items.binary_search_by_key(&uid, |i| i.email_id) {
                Ok(idx) => snap.items[idx].clone(),
                Err(_) => continue,
            };
            if mark_seen {
                let _ = store.set_seen(&[uid]).await;
            }
            // 需要元数据/正文时用完整记录渲染（已在上面并发预取，命中缓存很快）
            let full_item: Option<Arc<EmailItem>> = if need_full_item {
                match store.full_item(&item).await {
                    Ok(f) => Some(f),
                    Err(e) => {
                        warn!("补齐邮件 {} 完整记录失败（{}），使用摘要渲染", uid, e);
                        None
                    }
                }
            } else {
                None
            };
            let src: &EmailItem = full_item.as_deref().unwrap_or(&item);
            let rendered = if need_full {
                store.render(src).await
            } else {
                store.render_meta(src).await
            };

            let mut out: Vec<u8> = Vec::with_capacity(512);
            out.extend_from_slice(format!("* {} FETCH (", seq).as_bytes());
            let mut first = true;
            // RFC 3501 §6.4.8：UID FETCH 的响应必须始终隐含返回 UID 数据项，
            // 即使客户端没有显式请求。Geary 等客户端靠它建立邮件标识，
            // 缺失时会丢弃整批结果（表现为连上后不显示邮件）。
            if uid_mode && !items.iter().any(|it| matches!(it, FetchItem::Uid)) {
                push_atom(&mut out, &mut first, &format!("UID {}", uid));
            }
            for it in &items {
                match it {
                    FetchItem::Flags => {
                        let mut flags = store.flags_for(&item);
                        if mark_seen && !has_flag(&flags, "\\Seen") {
                            flags.insert(0, "\\Seen".to_string());
                        }
                        push_atom(
                            &mut out,
                            &mut first,
                            &format!("FLAGS ({})", flags.join(" ")),
                        );
                    }
                    FetchItem::Uid => push_atom(&mut out, &mut first, &format!("UID {}", uid)),
                    FetchItem::InternalDate => push_atom(
                        &mut out,
                        &mut first,
                        &format!(
                            "INTERNALDATE \"{}\"",
                            format_imap_datetime(rendered.internal_date)
                        ),
                    ),
                    FetchItem::Rfc822Size => push_atom(
                        &mut out,
                        &mut first,
                        &format!("RFC822.SIZE {}", rendered.size),
                    ),
                    FetchItem::Envelope => push_atom(
                        &mut out,
                        &mut first,
                        &format!("ENVELOPE {}", rendered.envelope),
                    ),
                    FetchItem::BodyStructure => push_atom(
                        &mut out,
                        &mut first,
                        &format!("BODYSTRUCTURE {}", rendered.bodystructure),
                    ),
                    FetchItem::Body {
                        section, partial, ..
                    } => {
                        let data = section_data(&rendered, section);
                        let mut key = format!("BODY[{}]", section.name());
                        let bytes: &[u8] = match partial {
                            Some((off, cnt)) => {
                                let start = (*off).min(data.len());
                                let end = match cnt {
                                    Some(c) => (start + c).min(data.len()),
                                    None => data.len(),
                                };
                                key.push_str(&format!("<{}>", off));
                                &data[start..end]
                            }
                            None => &data[..],
                        };
                        push_literal(&mut out, &mut first, &key, bytes);
                    }
                    FetchItem::Rfc822 => {
                        push_literal(&mut out, &mut first, "RFC822", &rendered.raw)
                    }
                    FetchItem::Rfc822Header => {
                        push_literal(&mut out, &mut first, "RFC822.HEADER", rendered.header())
                    }
                    FetchItem::Rfc822Text => {
                        push_literal(&mut out, &mut first, "RFC822.TEXT", rendered.text())
                    }
                }
            }
            out.extend_from_slice(b")\r\n");
            self.conn.write_all(&out).await?;
        }
        self.ok(
            tag,
            if uid_mode {
                "UID FETCH completed"
            } else {
                "FETCH completed"
            },
        )
        .await
    }

    // ---------- STORE ----------

    async fn cmd_store(&mut self, tag: &str, uid_mode: bool, args: &[Tok]) -> io::Result<()> {
        let set = match args.first().and_then(|t| t.string()) {
            Some(s) => s,
            None => return self.bad(tag, "Missing sequence set").await,
        };
        let mode = args
            .get(1)
            .and_then(|t| t.atom())
            .unwrap_or("")
            .to_ascii_uppercase();
        let silent = mode.ends_with(".SILENT");
        let op = mode.trim_end_matches(".SILENT").to_string();
        if !matches!(op.as_str(), "FLAGS" | "+FLAGS" | "-FLAGS") {
            return self.bad(tag, "Invalid STORE item").await;
        }

        let mut requested: Vec<String> = Vec::new();
        match args.get(2) {
            Some(Tok::List(l)) => {
                for t in l {
                    if let Some(a) = t.atom() {
                        requested.push(a.to_ascii_uppercase());
                    }
                }
            }
            Some(Tok::Atom(a)) => requested.push(a.to_ascii_uppercase()),
            _ => return self.bad(tag, "Missing flags").await,
        }

        // cloud-mail 不具备的状态直接拒绝，不假装成功：
        // 1) 无“标记未读”（不能清除 \Seen）；2) 无“已回复”（不支持 \Answered）。
        if requested.iter().any(|f| f == "\\ANSWERED") {
            return self
                .no(tag, "[UNSUPPORTED] cloud-mail does not support \\Answered")
                .await;
        }
        let has_seen = requested.iter().any(|f| f == "\\SEEN");
        let clears_seen = match op.as_str() {
            "-FLAGS" => has_seen,
            "FLAGS" => !has_seen,
            _ => false,
        };
        if clears_seen {
            return self
                .no(tag, "[UNSUPPORTED] cloud-mail cannot mark messages unread")
                .await;
        }

        let entries = match self.resolve_set(&set, uid_mode) {
            Some(e) => e,
            None => return self.bad(tag, "Invalid sequence set").await,
        };
        let key = match &self.selected {
            Some(f) => f.key,
            None => return self.bad(tag, "No mailbox selected").await,
        };
        let store = self.st().clone();
        let snap = match store.snapshot(key) {
            Some(s) => s,
            None => return self.ok(tag, "STORE completed").await,
        };

        let want = |f: &str| requested.iter().any(|r| r.eq_ignore_ascii_case(f));

        for (seq, uid) in entries {
            let item = match snap.items.binary_search_by_key(&uid, |i| i.email_id) {
                Ok(idx) => snap.items[idx].clone(),
                Err(_) => continue,
            };
            let cur = store.flags_for(&item);
            let cur_seen = has_flag(&cur, "\\Seen");
            let cur_flagged = has_flag(&cur, "\\Flagged");
            let cur_deleted = store.is_deleted(uid);

            let (new_seen, new_flagged, new_deleted) = match op.as_str() {
                "FLAGS" => (want("\\SEEN"), want("\\FLAGGED"), want("\\DELETED")),
                "+FLAGS" => (
                    cur_seen || want("\\SEEN"),
                    cur_flagged || want("\\FLAGGED"),
                    cur_deleted || want("\\DELETED"),
                ),
                _ => (
                    cur_seen && !want("\\SEEN"),
                    cur_flagged && !want("\\FLAGGED"),
                    cur_deleted && !want("\\DELETED"),
                ),
            };

            // 清空 \Seen 的路径已在上面拒绝，这里只会是“标记已读”
            if new_seen && !cur_seen {
                let _ = store.set_seen(&[uid]).await;
            }
            if new_flagged != cur_flagged {
                let _ = store.set_flagged(uid, new_flagged).await;
            }
            if new_deleted != cur_deleted {
                store.set_deleted(&[uid], new_deleted);
            }

            // 关键词（自定义标签）cloud-mail 无法保存，同样忽略不回报
            let mut flags: Vec<String> = Vec::new();
            if new_seen {
                flags.push("\\Seen".to_string());
            }
            if new_flagged {
                flags.push("\\Flagged".to_string());
            }
            if new_deleted {
                flags.push("\\Deleted".to_string());
            }
            self.known_flags.insert(uid, flags.clone());
            if !silent {
                self.send(&format!(
                    "* {} FETCH (UID {} FLAGS ({}))\r\n",
                    seq,
                    uid,
                    flags.join(" ")
                ))
                .await?;
            }
        }
        self.ok(
            tag,
            if uid_mode {
                "UID STORE completed"
            } else {
                "STORE completed"
            },
        )
        .await
    }

    // ---------- SEARCH ----------

    async fn cmd_search(&mut self, tag: &str, uid_mode: bool, args: &[Tok]) -> io::Result<()> {
        let mut p = SearchParser { toks: args, pos: 0 };
        let mut keys = Vec::new();
        while p.pos < p.toks.len() {
            match p.parse_key() {
                Some(k) => keys.push(k),
                None => return self.bad(tag, "Invalid search criteria").await,
            }
        }
        if keys.is_empty() {
            keys.push(SearchKey::All);
        }

        let key = match &self.selected {
            Some(f) => f.key,
            None => return self.bad(tag, "No mailbox selected").await,
        };
        let store = self.st().clone();
        let snap = match store.snapshot(key) {
            Some(s) => s,
            None => return self.ok(tag, "SEARCH completed").await,
        };

        let seq_max = snap.items.len() as u64;
        let uid_max = snap.items.last().map(|i| i.email_id).unwrap_or(0);
        let mut hits: Vec<u64> = Vec::new();
        for (idx, item) in snap.items.iter().enumerate() {
            let ctx = SearchCtx {
                seq: (idx + 1) as u64,
                uid: item.email_id,
                item,
                store: &store,
                seq_max,
                uid_max,
            };
            if keys.iter().all(|k| eval_search(k, &ctx)) {
                hits.push(if uid_mode { item.email_id } else { (idx + 1) as u64 });
            }
        }

        if hits.is_empty() {
            self.send("* SEARCH\r\n").await?;
        } else {
            let list = hits
                .iter()
                .map(|h| h.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            self.send(&format!("* SEARCH {}\r\n", list)).await?;
        }
        self.ok(
            tag,
            if uid_mode {
                "UID SEARCH completed"
            } else {
                "SEARCH completed"
            },
        )
        .await
    }

    // ---------- EXPUNGE / CLOSE ----------

    async fn cmd_expunge(
        &mut self,
        tag: &str,
        uid_mode: bool,
        uid_set: Option<&str>,
    ) -> io::Result<()> {
        if self.read_only {
            return self.no(tag, "Mailbox is read-only").await;
        }
        let key = match &self.selected {
            Some(f) => f.key,
            None => return self.bad(tag, "No mailbox selected").await,
        };
        let store = self.st().clone();
        let snap = match store.snapshot(key) {
            Some(s) => s,
            None => return self.ok(tag, "EXPUNGE completed").await,
        };
        // 仅限 UID EXPUNGE 指定的范围
        let filter: HashSet<u64> = match (uid_mode, uid_set) {
            (true, Some(s)) => {
                let max = self.known.last().copied().unwrap_or(0);
                parse_id_set(s, max)
                    .map(|v| v.into_iter().collect())
                    .unwrap_or_default()
            }
            _ => self.known.iter().copied().collect(),
        };

        let ids: Vec<u64> = snap
            .items
            .iter()
            .filter(|i| store.is_deleted(i.email_id) && filter.contains(&i.email_id))
            .map(|i| i.email_id)
            .collect();
        if ids.is_empty() {
            return self.ok(tag, "EXPUNGE completed").await;
        }
        if let Err(e) = store.api.delete(&ids).await {
            return self.no(tag, &format!("Delete failed: {}", e)).await;
        }
        store.remove_items(&ids);

        let set: HashSet<u64> = ids.into_iter().collect();
        let mut i = 0;
        while i < self.known.len() {
            let uid = self.known[i];
            if set.contains(&uid) {
                self.send(&format!("* {} EXPUNGE\r\n", i + 1)).await?;
                self.known.remove(i);
                self.known_flags.remove(&uid);
            } else {
                i += 1;
            }
        }
        self.ok(tag, "EXPUNGE completed").await
    }

    async fn cmd_close(&mut self, tag: &str) -> io::Result<()> {
        let key = match &self.selected {
            Some(f) => f.key,
            None => return self.bad(tag, "No mailbox selected").await,
        };
        let store = self.st().clone();
        if !self.read_only {
            if let Some(snap) = store.snapshot(key) {
                let ids: Vec<u64> = snap
                    .items
                    .iter()
                    .filter(|i| store.is_deleted(i.email_id))
                    .map(|i| i.email_id)
                    .collect();
                if !ids.is_empty() {
                    let _ = store.api.delete(&ids).await;
                    store.remove_items(&ids);
                }
            }
        }
        self.selected = None;
        self.read_only = false;
        self.known.clear();
        self.known_flags.clear();
        self.ok(tag, "CLOSE completed").await
    }

    // ---------- IDLE ----------

    async fn cmd_idle(&mut self, tag: &str) -> io::Result<bool> {
        self.send("+ idling\r\n").await?;
        let mut rx = self.st().subscribe();
        self.sync_view().await?;

        loop {
            tokio::select! {
                r = rx.changed() => {
                    if r.is_err() { break; }
                    self.sync_view().await?;
                }
                line = self.conn.read_line() => {
                    match line? {
                        None => return Ok(true),
                        Some(l) => {
                            let s = String::from_utf8_lossy(&l).trim().to_ascii_uppercase();
                            if s == "DONE" { break; }
                            if s.is_empty() { continue; }
                            self.send("* BAD Expected DONE\r\n").await?;
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(25 * 60)) => {
                    // 每 25 分钟提醒一次，避免连接被中间设备静默断开
                    self.send("* OK Still here\r\n").await?;
                }
            }
        }
        self.ok(tag, "IDLE terminated").await?;
        Ok(false)
    }
}

// ---------- FETCH 数据项解析 ----------

#[derive(Debug, Clone, PartialEq)]
enum Section {
    Full,
    Header,
    Text,
    HeaderFields(Vec<String>),
    HeaderFieldsNot(Vec<String>),
    /// `BODY[1]` / `BODY[1.2]` / `BODY[1.2.MIME]` 之类的数字分区寻址
    Part { path: Vec<usize>, sub: PartSub },
    Other,
}

/// 数字分区后的后缀（`BODY[1.1.xxx]` 中的 `xxx`）。
#[derive(Debug, Clone, PartialEq)]
enum PartSub {
    /// 直接取分区正文（`BODY[1.1]`）
    Data,
    /// `BODY[1.MIME]`：该分区的 MIME 头
    Mime,
    /// `BODY[1.TEXT]`：该分区的正文
    Text,
    /// `BODY[1.HEADER]`：该分区的 MIME 头
    Header,
    HeaderFields(Vec<String>),
    HeaderFieldsNot(Vec<String>),
}

impl PartSub {
    fn suffix(&self) -> String {
        match self {
            PartSub::Data => String::new(),
            PartSub::Mime => ".MIME".to_string(),
            PartSub::Text => ".TEXT".to_string(),
            PartSub::Header => ".HEADER".to_string(),
            PartSub::HeaderFields(n) => format!(".HEADER.FIELDS ({})", n.join(" ")),
            PartSub::HeaderFieldsNot(n) => format!(".HEADER.FIELDS.NOT ({})", n.join(" ")),
        }
    }

    fn header_only(&self) -> bool {
        matches!(
            self,
            PartSub::Mime | PartSub::Header | PartSub::HeaderFields(_) | PartSub::HeaderFieldsNot(_)
        )
    }
}

impl Section {
    fn name(&self) -> String {
        match self {
            Section::Full | Section::Other => String::new(),
            Section::Header => "HEADER".to_string(),
            Section::Text => "TEXT".to_string(),
            Section::HeaderFields(n) => format!("HEADER.FIELDS ({})", n.join(" ")),
            Section::HeaderFieldsNot(n) => format!("HEADER.FIELDS.NOT ({})", n.join(" ")),
            Section::Part { path, sub } => {
                let p = path
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(".");
                format!("{}{}", p, sub.suffix())
            }
        }
    }

    fn is_header_only(&self) -> bool {
        match self {
            Section::Header | Section::HeaderFields(_) | Section::HeaderFieldsNot(_) => true,
            Section::Part { sub, .. } => sub.header_only(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
enum FetchItem {
    Flags,
    Uid,
    InternalDate,
    Rfc822Size,
    Envelope,
    BodyStructure,
    Body {
        peek: bool,
        section: Section,
        partial: Option<(usize, Option<usize>)>,
    },
    Rfc822,
    Rfc822Header,
    Rfc822Text,
}

fn parse_fetch_items(tok: Option<&Tok>) -> Option<Vec<FetchItem>> {
    let tok = tok?;
    match tok {
        Tok::List(list) => {
            let mut out = Vec::new();
            for t in list {
                let a = t.atom()?;
                out.extend(parse_fetch_atom(a)?);
            }
            Some(out)
        }
        Tok::Atom(a) => parse_fetch_atom(a),
        Tok::Str(_) => None,
    }
}

fn parse_fetch_atom(a: &str) -> Option<Vec<FetchItem>> {
    let up = a.to_ascii_uppercase();
    let simple = |it: FetchItem| Some(vec![it]);
    match up.as_str() {
        "FLAGS" => simple(FetchItem::Flags),
        "UID" => simple(FetchItem::Uid),
        "INTERNALDATE" => simple(FetchItem::InternalDate),
        "RFC822.SIZE" => simple(FetchItem::Rfc822Size),
        "ENVELOPE" => simple(FetchItem::Envelope),
        "BODYSTRUCTURE" => simple(FetchItem::BodyStructure),
        "RFC822" => simple(FetchItem::Rfc822),
        "RFC822.HEADER" => simple(FetchItem::Rfc822Header),
        "RFC822.TEXT" => simple(FetchItem::Rfc822Text),
        "BODY" => simple(FetchItem::Body {
            peek: false,
            section: Section::Full,
            partial: None,
        }),
        "BODY.PEEK" => simple(FetchItem::Body {
            peek: true,
            section: Section::Full,
            partial: None,
        }),
        "ALL" => Some(vec![
            FetchItem::Flags,
            FetchItem::InternalDate,
            FetchItem::Rfc822Size,
            FetchItem::Envelope,
        ]),
        "FAST" => Some(vec![
            FetchItem::Flags,
            FetchItem::InternalDate,
            FetchItem::Rfc822Size,
        ]),
        "FULL" => Some(vec![
            FetchItem::Flags,
            FetchItem::InternalDate,
            FetchItem::Rfc822Size,
            FetchItem::Envelope,
            FetchItem::BodyStructure,
        ]),
        _ => {
            let (peek, rest) = if let Some(r) = up.strip_prefix("BODY.PEEK[") {
                (true, r)
            } else if let Some(r) = up.strip_prefix("BODY[") {
                (false, r)
            } else {
                return None;
            };
            let end = rest.rfind(']')?;
            let inner = &rest[..end];
            let tail = &rest[end + 1..];
            let section = parse_section(inner);
            let partial = if tail.starts_with('<') && tail.ends_with('>') {
                let t = &tail[1..tail.len() - 1];
                match t.split_once('.') {
                    Some((off, cnt)) => {
                        let off: usize = off.parse().ok()?;
                        let cnt: Option<usize> = if cnt.is_empty() {
                            None
                        } else {
                            Some(cnt.parse().ok()?)
                        };
                        Some((off, cnt))
                    }
                    None => Some((t.parse().ok()?, None)),
                }
            } else {
                None
            };
            Some(vec![FetchItem::Body {
                peek,
                section,
                partial,
            }])
        }
    }
}

fn parse_section(inner: &str) -> Section {
    let t = inner.trim();
    if t.is_empty() {
        return Section::Full;
    }
    if t.eq_ignore_ascii_case("HEADER") {
        return Section::Header;
    }
    if t.eq_ignore_ascii_case("TEXT") {
        return Section::Text;
    }
    if let Some(rest) = strip_prefix_nocase(t, "HEADER.FIELDS.NOT") {
        return Section::HeaderFieldsNot(parse_field_list(rest));
    }
    if let Some(rest) = strip_prefix_nocase(t, "HEADER.FIELDS") {
        return Section::HeaderFields(parse_field_list(rest));
    }
    // 数字路径：`1`、`1.2`、`1.2.MIME`、`2.TEXT`、`1.1.HEADER.FIELDS (FROM)`
    let mut path: Vec<usize> = Vec::new();
    let mut rest = t;
    loop {
        let end = rest.find('.').unwrap_or(rest.len());
        let head = &rest[..end];
        match head.parse::<usize>() {
            Ok(n) if n > 0 => {
                path.push(n);
                if end == rest.len() {
                    return Section::Part {
                        path,
                        sub: PartSub::Data,
                    };
                }
                rest = &rest[end + 1..];
            }
            _ => break,
        }
    }
    if path.is_empty() {
        return Section::Other;
    }
    let sub = if rest.eq_ignore_ascii_case("MIME") {
        PartSub::Mime
    } else if rest.eq_ignore_ascii_case("TEXT") {
        PartSub::Text
    } else if rest.eq_ignore_ascii_case("HEADER") {
        PartSub::Header
    } else if let Some(r) = strip_prefix_nocase(rest, "HEADER.FIELDS.NOT") {
        PartSub::HeaderFieldsNot(parse_field_list(r))
    } else if let Some(r) = strip_prefix_nocase(rest, "HEADER.FIELDS") {
        PartSub::HeaderFields(parse_field_list(r))
    } else {
        return Section::Other;
    };
    Section::Part { path, sub }
}

/// 忽略大小写去前缀。
fn strip_prefix_nocase<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_field_list(s: &str) -> Vec<String> {
    let s = s.trim();
    let s = s.strip_prefix('(').unwrap_or(s);
    let s = s.strip_suffix(')').unwrap_or(s);
    s.split_whitespace().map(|x| x.to_string()).collect()
}

fn section_data<'a>(rendered: &'a mime::Rendered, section: &Section) -> Cow<'a, [u8]> {
    match section {
        Section::Full => Cow::Borrowed(rendered.raw.as_slice()),
        Section::Header => Cow::Borrowed(rendered.header()),
        Section::Text => Cow::Borrowed(rendered.text()),
        Section::HeaderFields(n) => Cow::Owned(mime::filter_headers(rendered.header(), n, false)),
        Section::HeaderFieldsNot(n) => Cow::Owned(mime::filter_headers(rendered.header(), n, true)),
        Section::Part { path, sub } => match rendered.part(path) {
            None => Cow::Owned(Vec::new()),
            Some((hdr, body)) => match sub {
                PartSub::Data | PartSub::Text => Cow::Borrowed(body),
                PartSub::Mime | PartSub::Header => Cow::Borrowed(hdr),
                PartSub::HeaderFields(n) => Cow::Owned(mime::filter_headers(hdr, n, false)),
                PartSub::HeaderFieldsNot(n) => {
                    Cow::Owned(mime::filter_headers(hdr, n, true))
                }
            },
        },
        Section::Other => Cow::Owned(Vec::new()),
    }
}

fn push_atom(out: &mut Vec<u8>, first: &mut bool, s: &str) {
    if !*first {
        out.extend_from_slice(b" ");
    }
    *first = false;
    out.extend_from_slice(s.as_bytes());
}

fn push_literal(out: &mut Vec<u8>, first: &mut bool, key: &str, data: &[u8]) {
    if !*first {
        out.extend_from_slice(b" ");
    }
    *first = false;
    out.extend_from_slice(key.as_bytes());
    out.extend_from_slice(format!(" {{{}}}\r\n", data.len()).as_bytes());
    out.extend_from_slice(data);
}

fn has_flag(flags: &[String], f: &str) -> bool {
    flags.iter().any(|x| x.eq_ignore_ascii_case(f))
}

// ---------- SEARCH ----------

enum SearchKey {
    All,
    Seen(bool),
    Flagged(bool),
    Answered(bool),
    Deleted(bool),
    Draft(bool),
    Recent,
    New,
    Old,
    Header(String, String),
    Body(String),
    Text(String),
    RawHeader(String, String),
    Larger(u64),
    Smaller(u64),
    Before(chrono::NaiveDate),
    On(chrono::NaiveDate),
    Since(chrono::NaiveDate),
    Seq(String),
    Uid(String),
    Not(Box<SearchKey>),
    Or(Box<SearchKey>, Box<SearchKey>),
    And(Vec<SearchKey>),
}

struct SearchParser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> SearchParser<'a> {
    fn next_string(&mut self) -> Option<String> {
        let t = self.toks.get(self.pos)?;
        let s = t.string()?;
        self.pos += 1;
        Some(s)
    }

    fn parse_key(&mut self) -> Option<SearchKey> {
        let tok = self.toks.get(self.pos)?;
        match tok {
            Tok::List(items) => {
                self.pos += 1;
                let mut inner = SearchParser {
                    toks: items,
                    pos: 0,
                };
                let mut keys = Vec::new();
                while inner.pos < inner.toks.len() {
                    keys.push(inner.parse_key()?);
                }
                if keys.len() == 1 {
                    Some(keys.remove(0))
                } else {
                    Some(SearchKey::And(keys))
                }
            }
            Tok::Atom(a) => {
                let up = a.to_ascii_uppercase();
                self.pos += 1; // 先消费关键词本身
                let key = match up.as_str() {
                    "ALL" => SearchKey::All,
                    "SEEN" => SearchKey::Seen(true),
                    "UNSEEN" => SearchKey::Seen(false),
                    "FLAGGED" => SearchKey::Flagged(true),
                    "UNFLAGGED" => SearchKey::Flagged(false),
                    "ANSWERED" => SearchKey::Answered(true),
                    "UNANSWERED" => SearchKey::Answered(false),
                    "DELETED" => SearchKey::Deleted(true),
                    "UNDELETED" => SearchKey::Deleted(false),
                    "DRAFT" => SearchKey::Draft(true),
                    "UNDRAFT" => SearchKey::Draft(false),
                    "RECENT" => SearchKey::Recent,
                    "NEW" => SearchKey::New,
                    "OLD" => SearchKey::Old,
                    "FROM" | "TO" | "CC" | "BCC" | "SUBJECT" => {
                        let v = self.next_string()?;
                        SearchKey::Header(up.clone(), v)
                    }
                    "BODY" => SearchKey::Body(self.next_string()?),
                    "TEXT" => SearchKey::Text(self.next_string()?),
                    "HEADER" => {
                        let name = self.next_string()?;
                        let v = self.next_string()?;
                        SearchKey::RawHeader(name, v)
                    }
                    "LARGER" => SearchKey::Larger(self.next_string()?.parse().ok()?),
                    "SMALLER" => SearchKey::Smaller(self.next_string()?.parse().ok()?),
                    "BEFORE" | "ON" | "SINCE" | "SENTBEFORE" | "SENTON" | "SENTSINCE" => {
                        let d = parse_imap_date(&self.next_string()?)?;
                        match up.as_str() {
                            "BEFORE" | "SENTBEFORE" => SearchKey::Before(d),
                            "ON" | "SENTON" => SearchKey::On(d),
                            _ => SearchKey::Since(d),
                        }
                    }
                    "UID" => SearchKey::Uid(self.next_string()?),
                    "NOT" => SearchKey::Not(Box::new(self.parse_key()?)),
                    "OR" => {
                        let a = self.parse_key()?;
                        let b = self.parse_key()?;
                        SearchKey::Or(Box::new(a), Box::new(b))
                    }
                    _ => {
                        // 其余视为序列号集合（如 `1:10`）
                        SearchKey::Seq(a.clone())
                    }
                };
                Some(key)
            }
            Tok::Str(s) => {
                let key = SearchKey::Seq(s.clone());
                self.pos += 1;
                Some(key)
            }
        }
    }
}

struct SearchCtx<'a> {
    seq: u64,
    uid: u64,
    item: &'a EmailItem,
    store: &'a Store,
    seq_max: u64,
    uid_max: u64,
}

fn eval_search(k: &SearchKey, c: &SearchCtx) -> bool {
    match k {
        SearchKey::All => true,
        SearchKey::Seen(v) => {
            let f = c.store.flags_for(c.item);
            has_flag(&f, "\\Seen") == *v
        }
        SearchKey::Flagged(v) => has_flag(&c.store.flags_for(c.item), "\\Flagged") == *v,
        SearchKey::Answered(v) => has_flag(&c.store.flags_for(c.item), "\\Answered") == *v,
        SearchKey::Deleted(v) => c.store.is_deleted(c.uid) == *v,
        SearchKey::Draft(v) => !*v,
        SearchKey::Recent => false,
        SearchKey::New => false,
        SearchKey::Old => true,
        SearchKey::Header(name, value) => header_text(c.item, name)
            .to_ascii_lowercase()
            .contains(&value.to_ascii_lowercase()),
        SearchKey::RawHeader(name, value) => header_text(c.item, name)
            .to_ascii_lowercase()
            .contains(&value.to_ascii_lowercase()),
        SearchKey::Body(v) => {
            let hay = format!("{}\n{}", c.item.text, c.item.content).to_ascii_lowercase();
            hay.contains(&v.to_ascii_lowercase())
        }
        SearchKey::Text(v) => {
            let hay = format!(
                "{}\n{}\n{}\n{}",
                c.item.subject,
                c.item.text,
                c.item.content,
                header_text(c.item, "FROM")
            )
            .to_ascii_lowercase();
            hay.contains(&v.to_ascii_lowercase())
        }
        SearchKey::Larger(n) => c.item.approx_size() > *n,
        SearchKey::Smaller(n) => c.item.approx_size() < *n,
        SearchKey::Before(d) => c
            .item
            .date()
            .map(|dt| dt.date_naive() < *d)
            .unwrap_or(false),
        SearchKey::On(d) => c.item.date().map(|dt| dt.date_naive() == *d).unwrap_or(false),
        SearchKey::Since(d) => c
            .item
            .date()
            .map(|dt| dt.date_naive() >= *d)
            .unwrap_or(false),
        SearchKey::Seq(set) => parse_id_set(set, c.seq_max)
            .map(|v| v.contains(&c.seq))
            .unwrap_or(false),
        SearchKey::Uid(set) => parse_id_set(set, c.uid_max)
            .map(|v| v.contains(&c.uid))
            .unwrap_or(false),
        SearchKey::Not(inner) => !eval_search(inner, c),
        SearchKey::Or(a, b) => eval_search(a, c) || eval_search(b, c),
        SearchKey::And(list) => list.iter().all(|x| eval_search(x, c)),
    }
}

/// 用于 SEARCH 的“头字段”文本（从邮件记录拼装）。
fn header_text(item: &EmailItem, name: &str) -> String {
    let n = name.to_ascii_uppercase();
    let join = |v: Vec<crate::model::Addr>| {
        v.into_iter()
            .map(|a| format!("{} {}", a.name, a.address))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match n.as_str() {
        "FROM" | "SENDER" => join(item.from_addrs()),
        "TO" => join(item.to_addrs()),
        "CC" => join(item.cc_addrs()),
        "BCC" => join(item.bcc_addrs()),
        "SUBJECT" => item.subject.clone(),
        "MESSAGE-ID" => item.message_id.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_basic() {
        let t = tokenize(b"a1 SELECT \"INBOX\"").unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].atom(), Some("a1"));
        assert_eq!(t[2].string().as_deref(), Some("INBOX"));
    }

    #[test]
    fn tokenize_fetch_items_with_brackets() {
        let t = tokenize(b"a2 FETCH 1:* (FLAGS BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)]<0.1000>)").unwrap();
        let list = match &t[3] {
            Tok::List(l) => l,
            _ => panic!("expected list"),
        };
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].atom(), Some("FLAGS"));
        assert_eq!(
            list[1].atom(),
            Some("BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)]<0.1000>")
        );
    }

    #[test]
    fn parse_fetch_body_partial() {
        let items = parse_fetch_atom("BODY.PEEK[HEADER.FIELDS (FROM SUBJECT)]<0.1000>").unwrap();
        assert_eq!(items.len(), 1);
        match &items[0] {
            FetchItem::Body {
                peek,
                section,
                partial,
            } => {
                assert!(*peek);
                assert_eq!(
                    section,
                    &Section::HeaderFields(vec!["FROM".into(), "SUBJECT".into()])
                );
                assert_eq!(*partial, Some((0, Some(1000))));
            }
            _ => panic!("expected body"),
        }
    }

    #[test]
    fn parse_fetch_numbered_sections() {
        let cases = [
            ("BODY[1]", vec![1usize], PartSub::Data, "1"),
            ("BODY[1.1]", vec![1, 1], PartSub::Data, "1.1"),
            ("BODY[1.2]", vec![1, 2], PartSub::Data, "1.2"),
            ("BODY.PEEK[2.MIME]", vec![2], PartSub::Mime, "2.MIME"),
            ("BODY[1.TEXT]", vec![1], PartSub::Text, "1.TEXT"),
        ];
        for (atom, path, sub, name) in cases {
            let items = parse_fetch_atom(atom).unwrap();
            match &items[0] {
                FetchItem::Body { section, .. } => {
                    assert_eq!(
                        section,
                        &Section::Part {
                            path: path.clone(),
                            sub: sub.clone()
                        },
                        "{atom}"
                    );
                    assert_eq!(section.name(), name, "{atom}");
                }
                _ => panic!("expected body for {atom}"),
            }
        }
    }

    #[test]
    fn parse_fetch_macros_and_attachments() {
        let items = parse_fetch_atom("FULL").unwrap();
        assert!(items.iter().any(|i| matches!(i, FetchItem::BodyStructure)));

        let items = parse_fetch_atom("BODY[TEXT]").unwrap();
        match &items[0] {
            FetchItem::Body { peek, section, .. } => {
                assert!(!*peek);
                assert_eq!(section, &Section::Text);
            }
            _ => panic!("expected body"),
        }
    }

    #[test]
    fn search_parse_simple() {
        let toks = tokenize(b"UNSEEN FROM \"a@b.com\" NOT DELETED").unwrap();
        let mut p = SearchParser { toks: &toks, pos: 0 };
        let mut keys = Vec::new();
        while p.pos < p.toks.len() {
            keys.push(p.parse_key().unwrap());
        }
        assert_eq!(keys.len(), 3);
        assert!(matches!(keys[0], SearchKey::Seen(false)));
        match &keys[1] {
            SearchKey::Header(name, v) => {
                assert_eq!(name, "FROM");
                assert_eq!(v, "a@b.com");
            }
            _ => panic!("expected header"),
        }
    }
}
