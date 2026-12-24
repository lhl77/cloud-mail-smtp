//! SMTP 服务端：把客户端投递的邮件翻译为 cloud-mail `POST /api/email/send`。
//!
//! 支持 EHLO/HELO、AUTH PLAIN/LOGIN、MAIL、RCPT、DATA、RSET、NOOP、QUIT、STARTTLS。
//! 投递时：
//! - 解析 RFC 5322 / MIME（mail-parser），提取收发件人、主题、正文、附件
//! - 发件人必须是当前用户的邮箱账号；否则回退到 `DEFAULT_FROM`（或其第一个账号）
//! - `In-Reply-To` 能匹配到库中邮件时，按 cloud-mail 的“回复”语义发送（保留会话）
//! - 不做本地队列，直接调用 cloud-mail 发信接口

use std::io;
use std::sync::Arc;

use mail_parser::MessageParser;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

use crate::api::{SendAttachment, SendPayload};
use crate::net::{null_conn, AsyncStream, Conn};
use crate::registry::Registry;
use crate::store::{LoginMode, Store};
use crate::util::b64_encode;

/// 处理一条 SMTP 连接。`implicit_tls` 为 true 时连接已由监听层完成 TLS 握手。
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
        helo: None,
        authed: false,
        store: None,
        mode: LoginMode::Multi,
        mail_from: None,
        rcpt_to: Vec::new(),
    };
    if let Err(e) = s.run().await {
        debug!("SMTP 会话结束: {}", e);
    }
}

struct Session {
    registry: Arc<Registry>,
    conn: Conn,
    tls: Option<TlsAcceptor>,
    tls_active: bool,
    helo: Option<String>,
    authed: bool,
    /// 认证成功后的用户共享状态
    store: Option<Arc<Store>>,
    /// 登录模式（用户名带 `*` 为单邮箱）
    mode: LoginMode,
    mail_from: Option<String>,
    rcpt_to: Vec<String>,
}

impl Session {
    async fn send(&mut self, s: &str) -> io::Result<()> {
        self.conn.write_all(s.as_bytes()).await
    }

    fn domain(&self) -> String {
        self.registry.cfg().smtp_domain.clone()
    }

    fn reset_transaction(&mut self) {
        self.mail_from = None;
        self.rcpt_to.clear();
    }

    /// 透传登录 cloud-mail 账号（用户名可带 `*` 后缀表示单邮箱模式）。
    async fn do_login(&mut self, user: &str, pass: &str) -> Result<(), String> {
        let (store, mode) = self.registry.login(user, pass).await?;
        self.store = Some(store);
        self.mode = mode;
        self.authed = true;
        Ok(())
    }

    fn clear_auth(&mut self) {
        self.authed = false;
        self.store = None;
        self.mode = LoginMode::Multi;
    }

    async fn run(&mut self) -> io::Result<()> {
        let greeting = format!(
            "220 {} ESMTP cloud-mail-smtp ready\r\n",
            self.domain()
        );
        self.send(&greeting).await?;

        loop {
            let line = match self.conn.read_line().await? {
                Some(l) => l,
                None => return Ok(()),
            };
            let s = String::from_utf8_lossy(&line).to_string();
            let s = s.trim();
            if s.is_empty() {
                continue;
            }
            let (verb, rest) = match s.find(' ') {
                Some(i) => (&s[..i], s[i + 1..].trim()),
                None => (s, ""),
            };
            let verb_up = verb.to_ascii_uppercase();
            match verb_up.as_str() {
                "EHLO" => self.cmd_ehlo(rest).await?,
                "HELO" => {
                    self.helo = Some(rest.to_string());
                    self.clear_auth();
                    self.reset_transaction();
                    let d = self.domain();
                    self.send(&format!("250 {}\r\n", d)).await?;
                }
                "AUTH" => self.cmd_auth(rest).await?,
                "MAIL" => self.cmd_mail(rest).await?,
                "RCPT" => self.cmd_rcpt(rest).await?,
                "DATA" => {
                    if !self.cmd_data().await? {
                        return Ok(());
                    }
                }
                "RSET" => {
                    self.reset_transaction();
                    self.send("250 2.0.0 OK\r\n").await?;
                }
                "NOOP" => self.send("250 2.0.0 OK\r\n").await?,
                "QUIT" => {
                    self.send("221 2.0.0 Bye\r\n").await?;
                    return Ok(());
                }
                "STARTTLS" => self.cmd_starttls().await?,
                "VRFY" => self.send("252 2.5.2 Cannot VRFY user\r\n").await?,
                "HELP" => self.send("214 2.0.0 HELP\r\n").await?,
                _ => {
                    self.send(&format!(
                        "500 5.5.1 Command unrecognized: {}\r\n",
                        sanitize_one_line(verb)
                    ))
                    .await?
                }
            }
        }
    }

    async fn cmd_ehlo(&mut self, rest: &str) -> io::Result<()> {
        self.helo = Some(rest.to_string());
        self.clear_auth();
        self.reset_transaction();
        let d = self.domain();
        let mut lines: Vec<String> = Vec::new();
        lines.push(format!("{d} Hello {}", sanitize_one_line(rest)));
        lines.push(format!("SIZE {}", self.registry.cfg().max_message_size));
        lines.push("8BITMIME".to_string());
        lines.push("AUTH PLAIN LOGIN".to_string());
        if self.tls.is_some() && !self.tls_active {
            lines.push("STARTTLS".to_string());
        }
        lines.push("ENHANCEDSTATUSCODES".to_string());
        lines.push("SMTPUTF8".to_string());
        lines.push("HELP".to_string());

        let last = lines.pop().unwrap_or_default();
        let mut out = String::new();
        for l in lines {
            out.push_str(&format!("250-{}\r\n", l));
        }
        out.push_str(&format!("250 {}\r\n", last));
        self.send(&out).await
    }

    async fn cmd_auth(&mut self, rest: &str) -> io::Result<()> {
        if self.authed {
            return self.send("503 5.5.1 Already authenticated\r\n").await;
        }
        let mut parts = rest.split_whitespace();
        let mech = parts.next().unwrap_or("").to_ascii_uppercase();
        let initial = parts.next().map(|s| s.to_string());

        let creds = match mech.as_str() {
            "PLAIN" => {
                let payload = match initial {
                    Some(ir) if ir == "=" => String::new(),
                    Some(ir) => ir,
                    None => {
                        self.send("334 \r\n").await?;
                        let line = self.conn.read_line().await?.unwrap_or_default();
                        String::from_utf8_lossy(&line).trim().to_string()
                    }
                };
                let raw = crate::util::b64_decode(&payload).unwrap_or_default();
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
                let user = match initial {
                    Some(ir) if ir != "=" => crate::util::b64_decode(&ir)
                        .map(|b| String::from_utf8_lossy(&b).to_string())
                        .unwrap_or_default(),
                    _ => {
                        self.send("334 VXNlcm5hbWU6\r\n").await?;
                        let line = self.conn.read_line().await?.unwrap_or_default();
                        crate::util::b64_decode(String::from_utf8_lossy(&line).trim())
                            .map(|b| String::from_utf8_lossy(&b).to_string())
                            .unwrap_or_default()
                    }
                };
                self.send("334 UGFzc3dvcmQ6\r\n").await?;
                let line = self.conn.read_line().await?.unwrap_or_default();
                let pass = crate::util::b64_decode(String::from_utf8_lossy(&line).trim())
                    .map(|b| String::from_utf8_lossy(&b).to_string())
                    .unwrap_or_default();
                Some((user, pass))
            }
            _ => None,
        };

        match creds {
            Some((u, p)) => match self.do_login(&u, &p).await {
                Ok(()) => {
                    info!("SMTP 认证成功: {}", u);
                    self.send("235 2.7.0 Authentication successful\r\n").await
                }
                Err(msg) => {
                    warn!("SMTP 认证失败: {} — {}", u, sanitize_one_line(&msg));
                    self.send(&format!(
                        "535 5.7.8 Authentication credentials invalid: {}\r\n",
                        sanitize_one_line(&msg)
                    ))
                    .await
                }
            },
            None => {
                self.send("504 5.5.4 Unrecognized authentication type\r\n")
                    .await
            }
        }
    }

    async fn cmd_mail(&mut self, rest: &str) -> io::Result<()> {
        if !self.authed {
            return self.send("530 5.7.0 Authentication required\r\n").await;
        }
        let addr = match parse_path(rest, "FROM:") {
            Some(a) => a,
            None => return self.send("501 5.5.4 Syntax: MAIL FROM:<address>\r\n").await,
        };
        let own = self
            .store
            .as_ref()
            .map(|s| s.is_own_account(&addr))
            .unwrap_or(false);
        if !own {
            // From 不是用户账号时回退（后续 build_payload 里会改写）
            debug!("MAIL FROM {} 不是当前用户的邮箱账号，将回退到默认发件账号", addr);
        }
        self.mail_from = Some(addr);
        self.rcpt_to.clear();
        self.send("250 2.1.0 OK\r\n").await
    }

    async fn cmd_rcpt(&mut self, rest: &str) -> io::Result<()> {
        if self.mail_from.is_none() {
            return self.send("503 5.5.1 Need MAIL command\r\n").await;
        }
        let addr = match parse_path(rest, "TO:") {
            Some(a) => a,
            None => return self.send("501 5.5.4 Syntax: RCPT TO:<address>\r\n").await,
        };
        if addr.is_empty() {
            return self.send("501 5.1.3 Bad recipient address\r\n").await;
        }
        if self.rcpt_to.len() >= 100 {
            return self.send("452 4.5.3 Too many recipients\r\n").await;
        }
        if !self
            .rcpt_to
            .iter()
            .any(|r| r.eq_ignore_ascii_case(&addr))
        {
            self.rcpt_to.push(addr);
        }
        self.send("250 2.1.5 OK\r\n").await
    }

    async fn cmd_starttls(&mut self) -> io::Result<()> {
        if self.tls_active || self.tls.is_none() {
            return self.send("454 4.7.0 TLS not available\r\n").await;
        }
        if self.mail_from.is_some() {
            return self.send("503 5.5.1 STARTTLS not allowed during mail transaction\r\n").await;
        }
        self.send("220 2.0.0 Ready to start TLS\r\n").await?;
        let acceptor = match self.tls.clone() {
            Some(a) => a,
            None => return Ok(()),
        };
        let old = std::mem::replace(&mut self.conn, null_conn());
        let inner = old.into_inner();
        let tls_stream = match acceptor.accept(inner).await {
            Ok(s) => s,
            Err(e) => {
                debug!("SMTP STARTTLS 握手失败: {}", e);
                return Err(io::Error::new(io::ErrorKind::Other, e.to_string()));
            }
        };
        self.conn = Conn::new(Box::new(tls_stream));
        self.tls_active = true;
        self.helo = None;
        self.clear_auth();
        self.reset_transaction();
        Ok(())
    }

    /// 返回 false 表示连接已断开，应结束会话。
    async fn cmd_data(&mut self) -> io::Result<bool> {
        if self.mail_from.is_none() {
            self.send("503 5.5.1 Need MAIL command\r\n").await?;
            return Ok(true);
        }
        if self.rcpt_to.is_empty() {
            self.send("503 5.5.1 Need RCPT command\r\n").await?;
            return Ok(true);
        }
        self.send("354 End data with <CR><LF>.<CR><LF>\r\n").await?;

        let max = self.registry.cfg().max_message_size;
        let mut raw: Vec<u8> = Vec::new();
        let mut too_big = false;
        loop {
            let line = match self.conn.read_line().await? {
                Some(l) => l,
                None => return Ok(false),
            };
            if line == b"." {
                break;
            }
            if too_big {
                continue;
            }
            // 去除 dot-stuffing
            let l: &[u8] = if line.first() == Some(&b'.') {
                &line[1..]
            } else {
                &line
            };
            if raw.len() + l.len() + 2 > max {
                too_big = true;
                raw.clear();
                continue;
            }
            raw.extend_from_slice(l);
            raw.extend_from_slice(b"\r\n");
        }

        if too_big {
            self.reset_transaction();
            return self
                .send("552 5.3.4 Message exceeds maximum size\r\n")
                .await
                .map(|_| true);
        }

        let store = match self.store.clone() {
            Some(s) => s,
            None => {
                self.send("530 5.7.0 Authentication required\r\n").await?;
                return Ok(true);
            }
        };

        match self.build_payload(&raw) {
            Ok(payload) => match store.send_mail(payload).await {
                Ok(emails) => {
                    let id = emails
                        .first()
                        .map(|e| e.email_id.to_string())
                        .unwrap_or_else(|| "-".to_string());
                    info!(
                        "SMTP 发信成功: {} -> {}（cloud-mail emailId={}）",
                        self.mail_from.as_deref().unwrap_or(""),
                        self.rcpt_to.join(","),
                        id
                    );
                    self.send(&format!("250 2.0.0 Ok: queued as {}\r\n", id))
                        .await?;
                }
                Err(e) => {
                    if e.transient() {
                        warn!(
                            "SMTP 发信临时失败（云端临时故障，已返回 451 让客户端重试）: {} -> {} — {}",
                            self.mail_from.as_deref().unwrap_or(""),
                            self.rcpt_to.join(","),
                            sanitize_one_line(&e.message)
                        );
                        self.send(&format!(
                            "451 4.3.0 Temporary failure, please retry: {}\r\n",
                            sanitize_one_line(&e.message)
                        ))
                        .await?;
                    } else {
                        warn!(
                            "SMTP 发信失败（cloud-mail 接口）: {} -> {} — {}",
                            self.mail_from.as_deref().unwrap_or(""),
                            self.rcpt_to.join(","),
                            sanitize_one_line(&e.message)
                        );
                        self.send(&format!(
                            "550 5.0.0 Send failed: {}\r\n",
                            sanitize_one_line(&e.message)
                        ))
                        .await?;
                    }
                }
            },
            Err(msg) => {
                warn!("SMTP 邮件解析/组包失败: {}", sanitize_one_line(&msg));
                self.send(&format!("554 5.6.0 {}\r\n", sanitize_one_line(&msg)))
                    .await?;
            }
        }
        self.reset_transaction();
        Ok(true)
    }

    // ---------- 组装发信请求 ----------

    fn build_payload(&self, raw: &[u8]) -> Result<SendPayload, String> {
        let msg = MessageParser::default()
            .parse(raw)
            .ok_or_else(|| "无法解析邮件内容".to_string())?;

        // 发件人
        let from = msg.from().and_then(|l| l.first());
        let from_addr = from.and_then(|m| m.address()).unwrap_or("").to_string();
        let from_name = from.and_then(|m| m.name()).unwrap_or("").to_string();
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| "未认证".to_string())?;
        let account = store
            .pick_account(&self.mode, &from_addr)
            .ok_or_else(|| "没有可用的发件邮箱账号".to_string())?;

        let collect = |list: Option<mail_parser::AddressList>| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            if let Some(l) = list {
                for m in l.mailboxes() {
                    if let Some(a) = m.address() {
                        let a = a.trim();
                        if !a.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                            out.push(a.to_string());
                        }
                    }
                }
            }
            out
        };

        let mut to = collect(msg.to());
        let mut cc = collect(msg.cc());
        let mut bcc = collect(msg.bcc());

        if to.is_empty() {
            to = self.rcpt_to.clone();
        }
        // 信封收件人中不在 To / Cc / Bcc 的，归入密送
        for r in &self.rcpt_to {
            if !to.iter().any(|x| x.eq_ignore_ascii_case(r))
                && !cc.iter().any(|x| x.eq_ignore_ascii_case(r))
                && !bcc.iter().any(|x| x.eq_ignore_ascii_case(r))
            {
                bcc.push(r.clone());
            }
        }
        cc.retain(|c| !to.iter().any(|x| x.eq_ignore_ascii_case(c)));
        bcc.retain(|b| {
            !to.iter().any(|x| x.eq_ignore_ascii_case(b))
                && !cc.iter().any(|x| x.eq_ignore_ascii_case(b))
        });
        if to.is_empty() {
            return Err("邮件没有收件人".to_string());
        }

        // 正文
        let mut text = String::new();
        for p in msg.text_body() {
            if p.is_content_type("text", "plain") {
                if let Some(t) = p.text() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&t);
                }
            }
        }
        let mut html = String::new();
        for p in msg.html_body() {
            if p.is_content_type("text", "html") {
                if let Some(t) = p.text() {
                    if !html.is_empty() {
                        html.push('\n');
                    }
                    html.push_str(&t);
                }
            }
        }
        let content = if !html.is_empty() {
            html
        } else if !text.is_empty() {
            format!("<pre>{}</pre>", crate::util::escape_html(&text))
        } else {
            String::new()
        };

        // 附件（不区分内嵌图片，统一按普通附件处理）
        let mut attachments: Vec<SendAttachment> = Vec::new();
        for part in msg.attachments() {
            let decoded = part.decoded();
            if decoded.is_empty() {
                continue;
            }
            let filename = part
                .attachment_name()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "attachment".to_string());
            let mime = part
                .content_type()
                .map(|ct| match ct.subtype() {
                    Some(st) if !st.is_empty() => format!("{}/{}", ct.ctype(), st),
                    _ => ct.ctype().to_string(),
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_string());
            attachments.push(SendAttachment {
                filename,
                content: b64_encode(&decoded),
                content_type: mime.clone(),
                size: decoded.len(),
                mime_type: mime,
            });
        }
        if attachments.len() > 10 {
            return Err("附件数量超过 cloud-mail 上限（10 个）".to_string());
        }

        // 回复：In-Reply-To 能匹配到库中邮件时按 reply 语义发送
        let mut send_type = String::new();
        let mut email_id = None;
        if let Some(irt) = msg.in_reply_to().and_then(|l| l.first()) {
            if let Some(id) = store.find_reply_target(irt) {
                send_type = "reply".to_string();
                email_id = Some(id);
            }
        }

        let name = if !from_name.trim().is_empty() {
            from_name.trim().to_string()
        } else if !account.name.trim().is_empty() {
            account.name.clone()
        } else {
            account
                .email
                .split('@')
                .next()
                .unwrap_or("")
                .to_string()
        };

        Ok(SendPayload {
            account_id: account.account_id,
            name,
            receive_email: to,
            cc_email: cc,
            bcc_email: bcc,
            subject: msg.subject().unwrap_or("").to_string(),
            content,
            text,
            send_type,
            email_id,
            attachments,
        })
    }
}

/// 从 `FROM:<a@b.com> SIZE=1` / `TO:<a@b.com>` 这类参数里取出地址。
fn parse_path(arg: &str, prefix: &str) -> Option<String> {
    let up = arg.to_ascii_uppercase();
    let idx = up.find(prefix)?;
    let after = arg[idx + prefix.len()..].trim_start();
    if let Some(stripped) = after.strip_prefix('<') {
        let end = stripped.find('>')?;
        Some(stripped[..end].trim().to_string())
    } else {
        let end = after.find(' ').unwrap_or(after.len());
        let a = after[..end].trim();
        if a.is_empty() {
            None
        } else {
            Some(a.to_string())
        }
    }
}

/// 去掉响应文本中的换行，避免 SMTP 响应被注入。
fn sanitize_one_line(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .take(200)
        .collect();
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_path_forms() {
        assert_eq!(
            parse_path("FROM:<a@b.com> SIZE=10", "FROM:").as_deref(),
            Some("a@b.com")
        );
        assert_eq!(
            parse_path("FROM: <a@b.com>", "FROM:").as_deref(),
            Some("a@b.com")
        );
        assert_eq!(parse_path("FROM:<>", "FROM:").as_deref(), Some(""));
        assert_eq!(parse_path("TO:a@b.com", "TO:").as_deref(), Some("a@b.com"));
        assert_eq!(parse_path("nonsense", "FROM:"), None);
    }

    #[test]
    fn sanitize_newlines() {
        assert_eq!(sanitize_one_line("a\r\nb"), "a  b");
        assert!(!sanitize_one_line("x\ny").contains('\n'));
    }
}
