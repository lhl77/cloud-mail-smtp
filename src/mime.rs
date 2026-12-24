//! 把 cloud-mail 的邮件记录渲染为 RFC 5322 / MIME 报文（供 IMAP FETCH 使用），
//! 同时计算 ENVELOPE 与 BODYSTRUCTURE。
//!
//! 我们只生成固定结构（multipart/mixed → multipart/alternative → text/plain + text/html，
//! 以及 base64 附件），因此 BODYSTRUCTURE 直接按构造时的结构生成，保证与 BODY[] 一致。

use std::collections::HashMap;
use std::ops::Range;

use chrono::{DateTime, Utc};

use crate::model::{Addr, EmailItem};
use crate::util::*;

/// 附件内容（已从 cloud-mail 下载的原始字节）。
#[derive(Debug, Clone)]
pub struct AttData {
    pub filename: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// 附件元信息（不含内容），用于不下载附件时计算大小与 BODYSTRUCTURE。
#[derive(Debug, Clone)]
pub struct AttMeta {
    pub filename: String,
    pub mime: String,
    pub size: usize,
}

/// 内部统一的附件描述：`data` 存在表示已下载内容，`None` 表示仅知道长度。
struct AttSpec<'a> {
    filename: String,
    mime: String,
    data: Option<&'a [u8]>,
    size: usize,
}

/// 计算 `b64_wrap(data)` 的字节长度（与 `b64_wrap` 的分行规则一致）。
fn b64_wrapped_len(n: usize) -> usize {
    let b64 = ((n + 2) / 3) * 4;
    if b64 == 0 {
        return 0;
    }
    let lines = (b64 + 75) / 76;
    b64 + 2 * lines
}

/// 渲染后的邮件。
#[derive(Debug, Clone)]
pub struct Rendered {
    /// 完整 RFC 5322 报文
    pub raw: Vec<u8>,
    /// 头部长度（`raw[..header_len]` 即 BODY[HEADER]）
    pub header_len: usize,
    pub envelope: String,
    pub bodystructure: String,
    pub internal_date: DateTime<Utc>,
    pub size: usize,
    /// 各 MIME 分区的字节范围（key 为 IMAP section-part 路径，如 `[1, 2]`）：
    /// `(MIME 头范围（含结尾空行）, 正文范围)`，供 `BODY[1.2]` / `BODY[1.2.MIME]` 切片。
    spans: HashMap<Vec<usize>, (Range<usize>, Range<usize>)>,
}

impl Rendered {
    /// BODY[HEADER]（含结尾空行）
    pub fn header(&self) -> &[u8] {
        &self.raw[..self.header_len]
    }

    /// BODY[TEXT]（头部之后的部分）
    pub fn text(&self) -> &[u8] {
        &self.raw[self.header_len..]
    }

    /// 按 IMAP section-part 路径取 `(MIME 头, 正文)`。
    /// 非 multipart 消息时 `BODY[1]` 即整封正文；其余路径不存在时返回 `None`。
    pub fn part(&self, path: &[usize]) -> Option<(&[u8], &[u8])> {
        if let Some((h, b)) = self.spans.get(path) {
            return Some((&self.raw[h.clone()], &self.raw[b.clone()]));
        }
        if self.spans.is_empty() && path == [1] {
            return Some((self.header(), self.text()));
        }
        None
    }
}

enum Part {
    Text {
        subtype: &'static str, // "PLAIN" / "HTML"
        payload: Vec<u8>,
        lines: usize,
    },
    Att {
        typ: String,
        subtype: String,
        filename: String,
        /// base64 数据（76 列 CRLF）；轻量渲染时为 `None`（不下载附件）
        payload: Option<Vec<u8>>,
        /// base64 数据的字节长度（与 payload 存在时一致）
        payload_len: usize,
    },
    Multi {
        subtype: &'static str, // "MIXED" / "ALTERNATIVE"
        boundary: String,
        children: Vec<Part>,
    },
}

impl Part {
    /// 轻量渲染时没有写出正文的附件字节数（完整渲染时为 0），
    /// 用于让 RFC822.SIZE 与真实 BODY[] 长度一致。
    fn missing_bytes(&self) -> usize {
        match self {
            Part::Att {
                payload, payload_len, ..
            } => {
                if payload.is_none() {
                    *payload_len
                } else {
                    0
                }
            }
            Part::Multi { children, .. } => children.iter().map(|c| c.missing_bytes()).sum(),
            _ => 0,
        }
    }

    fn content_type_header(&self) -> String {
        match self {
            Part::Text { subtype, .. } => {
                format!(
                    "Content-Type: text/{}; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable",
                    subtype.to_ascii_lowercase()
                )
            }
            Part::Att {
                typ,
                subtype,
                filename,
                ..
            } => {
                let disp = disposition_value(filename);
                // `name=` 仅在纯 ASCII 时输出，否则用 `name*`（RFC 2231）
                let name_param = if filename.is_ascii() {
                    format!("; name=\"{}\"", ascii_filename(filename))
                } else {
                    format!("; name*=UTF-8''{}", rfc2231_encode(filename))
                };
                format!(
                    "Content-Type: {}/{}{}\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; {}",
                    typ.to_ascii_lowercase(),
                    subtype.to_ascii_lowercase(),
                    name_param,
                    disp
                )
            }
            Part::Multi { subtype, boundary, .. } => format!(
                "Content-Type: multipart/{}; boundary=\"{}\"",
                subtype.to_ascii_lowercase(),
                boundary
            ),
        }
    }

    /// 写正文部分（multipart 会展开子 MIME 分片，含各自的头），同时记录每个分区的字节范围。
    ///
    /// 路径编址按 RFC 3501：multipart 的子项顺序编号 1..n，嵌套则继续追加（如 `1.2`）。
    fn write_body(
        &self,
        out: &mut Vec<u8>,
        path: &mut Vec<usize>,
        spans: &mut HashMap<Vec<usize>, (Range<usize>, Range<usize>)>,
    ) {
        match self {
            Part::Text { payload, .. } => out.extend_from_slice(payload),
            Part::Att { payload, .. } => {
                if let Some(p) = payload {
                    out.extend_from_slice(p);
                }
            }
            Part::Multi {
                boundary, children, ..
            } => {
                for (i, child) in children.iter().enumerate() {
                    path.push(i + 1);
                    out.extend_from_slice(b"--");
                    out.extend_from_slice(boundary.as_bytes());
                    out.extend_from_slice(b"\r\n");
                    let h_start = out.len();
                    out.extend_from_slice(child.content_type_header().as_bytes());
                    out.extend_from_slice(b"\r\n\r\n");
                    let b_start = out.len();
                    child.write_body(out, path, spans);
                    let b_end = out.len();
                    spans.insert(path.clone(), (h_start..b_start, b_start..b_end));
                    path.pop();
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(b"--");
                out.extend_from_slice(boundary.as_bytes());
                out.extend_from_slice(b"--\r\n");
            }
        }
    }

    /// BODYSTRUCTURE（RFC 3501 基本形式，不含扩展字段的 multipart 部分）。
    fn bodystructure(&self) -> String {
        match self {
            Part::Text {
                subtype,
                payload,
                lines,
            } => format!(
                "(\"TEXT\" \"{}\" (\"CHARSET\" \"UTF-8\") NIL NIL \"QUOTED-PRINTABLE\" {} {})",
                subtype,
                payload.len(),
                lines
            ),
            Part::Att {
                typ,
                subtype,
                filename,
                payload_len,
                ..
            } => format!(
                "(\"{}\" \"{}\" (\"NAME\" {}) NIL NIL \"BASE64\" {} (\"ATTACHMENT\" (\"FILENAME\" {})) NIL NIL)",
                typ.to_ascii_uppercase(),
                subtype.to_ascii_uppercase(),
                bs_param(filename),
                payload_len,
                bs_param(filename),
            ),
            Part::Multi {
                subtype,
                boundary,
                children,
            } => {
                let mut s = String::from("(");
                for c in children {
                    s.push_str(&c.bodystructure());
                }
                s.push_str(&format!(
                    " \"{}\" (\"BOUNDARY\" {})",
                    subtype,
                    imap_quoted(boundary)
                ));
                s.push(')');
                s
            }
        }
    }
}

/// BODYSTRUCTURE 里的字符串参数：纯 ASCII 用 quoted-string；
/// 含非 ASCII 时用 literal（UTF-8 字节）——quoted-string 不允许 8 位字节。
fn bs_param(value: &str) -> String {
    if value.is_ascii() {
        imap_quoted(value)
    } else {
        format!("{{{}}}\r\n{}", value.len(), value)
    }
}

/// `filename"a"` 或 `filename*=UTF-8''...` 参数（非 ASCII 时只给 RFC 2231 形式，
/// 避免客户端优先采用被替换成下划线的 ASCII 回退名）。
fn disposition_value(filename: &str) -> String {
    if filename.is_ascii() {
        format!("filename=\"{}\"", ascii_filename(filename))
    } else {
        format!("filename*=UTF-8''{}", rfc2231_encode(filename))
    }
}

/// 构造 RFC 5322 头部地址值。
fn format_addr(a: &Addr) -> String {
    if a.address.is_empty() {
        return String::new();
    }
    if a.name.trim().is_empty() {
        format!("<{}>", a.address)
    } else {
        let name = encode_header_value(a.name.trim());
        if name.starts_with("=?") || name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
            format!("{} <{}>", name, a.address)
        } else {
            format!("\"{}\" <{}>", name.replace('"', "'"), a.address)
        }
    }
}

fn format_addrs(list: &[Addr]) -> String {
    list.iter()
        .filter(|a| !a.address.is_empty())
        .map(format_addr)
        .collect::<Vec<_>>()
        .join(", ")
}

/// ENVELOPE 中的地址列表：`((name adl mailbox host)(...))`。
fn envelope_addrs(list: &[Addr]) -> String {
    let list: Vec<&Addr> = list.iter().filter(|a| !a.address.is_empty()).collect();
    if list.is_empty() {
        return "NIL".to_string();
    }
    let mut out = String::from("(");
    for a in list {
        let (mailbox, host) = match a.address.rsplit_once('@') {
            Some((m, h)) => (m.to_string(), h.to_string()),
            None => (a.address.clone(), String::new()),
        };
        let name = if a.name.trim().is_empty() {
            "NIL".to_string()
        } else {
            imap_quoted(&encode_header_value(a.name.trim()))
        };
        out.push('(');
        out.push_str(&name);
        out.push_str(" NIL ");
        out.push_str(&imap_quoted(&mailbox));
        out.push(' ');
        out.push_str(&imap_quoted(&host));
        out.push(')');
    }
    out.push(')');
    out
}

/// 渲染 ENVELOPE（用于 IMAP FETCH ENVELOPE）。
pub fn envelope(item: &EmailItem, bridge_domain: &str) -> String {
    let date = item.date().map(format_rfc2822);
    let subject = if item.subject.is_empty() {
        None
    } else {
        Some(encode_header_value(&item.subject))
    };
    let from = item.from_addrs();
    let to = item.to_addrs();
    let cc = item.cc_addrs();
    let bcc = if item.kind == 1 {
        item.bcc_addrs()
    } else {
        Vec::new()
    };
    let in_reply_to = if item.in_reply_to.trim().is_empty() {
        None
    } else {
        Some(format!("<{}>", normalize_msgid(&item.in_reply_to)))
    };
    let msgid = Some(item.message_id_header(bridge_domain));
    format!(
        "({} {} {} {} {} {} {} {} {} {})",
        imap_nstring(date.as_deref()),
        imap_nstring(subject.as_deref()),
        envelope_addrs(&from),
        envelope_addrs(&from),
        envelope_addrs(&from), // reply-to 与 from 相同
        envelope_addrs(&to),
        envelope_addrs(&cc),
        envelope_addrs(&bcc),
        imap_nstring(in_reply_to.as_deref()),
        imap_nstring(msgid.as_deref()),
    )
}

/// 渲染整封邮件（含附件内容）。
pub fn render(item: &EmailItem, atts: &[AttData], bridge_domain: &str) -> Rendered {
    let specs: Vec<AttSpec> = atts
        .iter()
        .map(|a| AttSpec {
            filename: a.filename.clone(),
            mime: a.mime.clone(),
            data: Some(a.data.as_slice()),
            size: a.data.len(),
        })
        .collect();
    build(item, &specs, bridge_domain)
}

/// 轻量渲染：不下载附件内容，只计算大小、ENVELOPE 与 BODYSTRUCTURE。
/// 生成的 `raw` 在附件部分为空，不能直接作为 BODY[] 返回。
pub fn render_meta(item: &EmailItem, atts: &[AttMeta], bridge_domain: &str) -> Rendered {
    let specs: Vec<AttSpec> = atts
        .iter()
        .map(|a| AttSpec {
            filename: a.filename.clone(),
            mime: a.mime.clone(),
            data: None,
            size: a.size,
        })
        .collect();
    build(item, &specs, bridge_domain)
}

fn build(item: &EmailItem, atts: &[AttSpec], bridge_domain: &str) -> Rendered {
    let date = item.date().unwrap_or_else(Utc::now);
    let has_html = !item.content.trim().is_empty();
    let has_text = !item.text.trim().is_empty();

    // 纯文本正文：优先 text，其次从 HTML 粗略提取
    let plain = if has_text {
        item.text.clone()
    } else if has_html {
        html_to_text(&item.content)
    } else {
        String::new()
    };
    let (plain_payload, plain_lines) = qp_encode(plain.as_bytes());

    let mut body: Part;
    if has_html {
        let (html_payload, html_lines) = qp_encode(item.content.as_bytes());
        let html_part = Part::Text {
            subtype: "HTML",
            payload: html_payload,
            lines: html_lines,
        };
        if !plain.is_empty() {
            let text_part = Part::Text {
                subtype: "PLAIN",
                payload: plain_payload,
                lines: plain_lines,
            };
            body = Part::Multi {
                subtype: "ALTERNATIVE",
                boundary: format!("=_cm_{}_alt", item.email_id),
                children: vec![text_part, html_part],
            };
        } else {
            body = html_part;
        }
    } else {
        body = Part::Text {
            subtype: "PLAIN",
            payload: plain_payload,
            lines: plain_lines,
        };
    }

    if !atts.is_empty() {
        let mut children = vec![body];
        for a in atts {
            let mime = if a.mime.trim().is_empty() {
                "application/octet-stream".to_string()
            } else {
                a.mime.trim().to_string()
            };
            let (typ, subtype) = match mime.split_once('/') {
                Some((t, s)) => (
                    t.to_ascii_uppercase(),
                    s.split(';').next().unwrap_or("octet-stream").trim().to_ascii_uppercase(),
                ),
                None => ("APPLICATION".to_string(), "OCTET-STREAM".to_string()),
            };
            children.push(Part::Att {
                typ,
                subtype,
                filename: if a.filename.trim().is_empty() {
                    "attachment".to_string()
                } else {
                    a.filename.clone()
                },
                payload: a.data.map(b64_wrap),
                payload_len: b64_wrapped_len(a.size),
            });
        }
        body = Part::Multi {
            subtype: "MIXED",
            boundary: format!("=_cm_{}_mix", item.email_id),
            children,
        };
    }

    // 组装头部
    let mut headers = String::new();
    headers.push_str(&format!("Date: {}\r\n", format_rfc2822(date)));
    let from = format_addrs(&item.from_addrs());
    if !from.is_empty() {
        headers.push_str(&format!("From: {}\r\n", from));
    }
    let to = format_addrs(&item.to_addrs());
    if !to.is_empty() {
        headers.push_str(&format!("To: {}\r\n", to));
    }
    let cc = format_addrs(&item.cc_addrs());
    if !cc.is_empty() {
        headers.push_str(&format!("Cc: {}\r\n", cc));
    }
    if item.kind == 1 {
        let bcc = format_addrs(&item.bcc_addrs());
        if !bcc.is_empty() {
            headers.push_str(&format!("Bcc: {}\r\n", bcc));
        }
    }
    headers.push_str(&format!(
        "Subject: {}\r\n",
        encode_header_value(&item.subject)
    ));
    headers.push_str(&format!(
        "Message-ID: {}\r\n",
        item.message_id_header(bridge_domain)
    ));
    if !item.in_reply_to.trim().is_empty() {
        headers.push_str(&format!(
            "In-Reply-To: <{}>\r\n",
            normalize_msgid(&item.in_reply_to)
        ));
    }
    if !item.relation.trim().is_empty() {
        headers.push_str(&format!(
            "References: <{}>\r\n",
            normalize_msgid(&item.relation)
        ));
    }
    headers.push_str("MIME-Version: 1.0\r\n");
    headers.push_str(&body.content_type_header());
    headers.push_str("\r\n\r\n");

    let header_len = headers.len();
    let mut raw = headers.into_bytes();
    let mut spans: HashMap<Vec<usize>, (Range<usize>, Range<usize>)> = HashMap::new();
    body.write_body(&mut raw, &mut Vec::new(), &mut spans);

    let bodystructure = body.bodystructure();
    // 轻量渲染（未下载附件）时补齐缺失的附件字节，保证 RFC822.SIZE == BODY[] 长度
    let size = raw.len() + body.missing_bytes();

    Rendered {
        raw,
        header_len,
        envelope: envelope(item, bridge_domain),
        bodystructure,
        internal_date: date,
        size,
        spans,
    }
}

/// 按 `BODY[HEADER.FIELDS (...)]` 过滤头部。
pub fn filter_headers(header: &[u8], names: &[String], invert: bool) -> Vec<u8> {
    let wanted: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut cur_name = String::new();

    let flush = |cur: &mut Vec<u8>, cur_name: &str, out: &mut Vec<u8>| {
        if cur.is_empty() {
            return;
        }
        let hit = wanted.iter().any(|w| w == cur_name);
        if hit != invert {
            out.extend_from_slice(cur);
        }
        cur.clear();
    };

    // 按行扫描，支持折叠续行
    let mut i = 0;
    while i < header.len() {
        // 找到行尾
        let start = i;
        while i < header.len() && header[i] != b'\n' {
            i += 1;
        }
        if i < header.len() {
            i += 1; // 含 \n
        }
        let line = &header[start..i];
        let trimmed = trim_crlf(line);
        if trimmed.is_empty() {
            break; // 头部结束
        }
        if line[0] == b' ' || line[0] == b'\t' {
            // 续行
            cur.extend_from_slice(trim_crlf(line));
            cur.extend_from_slice(b"\r\n");
            continue;
        }
        flush(&mut cur, &cur_name, &mut out);
        cur_name = trimmed
            .iter()
            .take_while(|&&b| b != b':')
            .map(|&b| (b as char).to_ascii_lowercase())
            .collect();
        cur.extend_from_slice(trimmed);
        cur.extend_from_slice(b"\r\n");
    }
    flush(&mut cur, &cur_name, &mut out);
    out.extend_from_slice(b"\r\n");
    out
}

fn trim_crlf(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && (line[end - 1] == b'\n' || line[end - 1] == b'\r') {
        end -= 1;
    }
    &line[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::EmailItem;

    fn sample_item() -> EmailItem {
        let mut item = EmailItem::default();
        item.email_id = 42;
        item.send_email = "hello@example.com".into();
        item.name = "hello".into();
        item.to_email = "admin@example.com".into();
        item.subject = "你好 Hello".into();
        item.text = "plain body".into();
        item.content = "<div>html body</div>".into();
        item.create_time = "2026-12-24 01:02:03".into();
        item
    }

    #[test]
    fn render_text_html_and_bodystructure() {
        let r = render(&sample_item(), &[], "mail.example.com");
        let s = String::from_utf8_lossy(&r.raw);
        assert!(s.starts_with("Date: Thu, 24 Dec 2026 01:02:03 +0000\r\n"));
        assert!(s.contains("From: hello <hello@example.com>\r\n"));
        assert!(s.contains("To: <admin@example.com>\r\n"));
        assert!(s.contains("Message-ID: <cloudmail.42@mail.example.com>\r\n"));
        assert!(s.contains("Content-Type: multipart/alternative; boundary=\"=_cm_42_alt\""));
        assert!(s.contains("Content-Type: text/plain; charset=utf-8"));
        assert!(s.contains("Content-Type: text/html; charset=utf-8"));
        assert!(r.bodystructure.starts_with("((\"TEXT\" \"PLAIN\""));
        assert!(r.bodystructure.contains("\"ALTERNATIVE\" (\"BOUNDARY\" \"=_cm_42_alt\")"));
        assert!(r.header_len < r.raw.len());
        assert!(r.envelope.contains("\"<cloudmail.42@mail.example.com>\""));
    }

    #[test]
    fn render_with_attachment() {
        let att = AttData {
            filename: "说明.txt".into(),
            mime: "text/plain".into(),
            data: b"hello attachment".to_vec(),
        };
        let r = render(&sample_item(), &[att], "mail.example.com");
        let s = String::from_utf8_lossy(&r.raw);
        assert!(s.contains("Content-Type: multipart/mixed; boundary=\"=_cm_42_mix\""));
        assert!(s.contains("Content-Disposition: attachment; filename*=UTF-8''%E8%AF%B4%E6%98%8E.txt"));
        assert!(!s.contains("filename=\"__"));
        assert!(s.contains("Content-Transfer-Encoding: base64"));
        assert!(r.bodystructure.contains("\"MIXED\""));
        // 非 ASCII 文件名在 BODYSTRUCTURE 中用 literal（UTF-8 字节数）
        assert!(r.bodystructure.contains("(\"ATTACHMENT\" (\"FILENAME\" {10}\r\n说明.txt))"));
    }

    #[test]
    fn meta_size_matches_full_render_with_attachment() {
        let data = b"hello attachment".to_vec();
        let meta = AttMeta {
            filename: "a.txt".into(),
            mime: "text/plain".into(),
            size: data.len(),
        };
        let rmeta = render_meta(&sample_item(), &[meta], "mail.example.com");
        let full = AttData {
            filename: "a.txt".into(),
            mime: "text/plain".into(),
            data,
        };
        let rfull = render(&sample_item(), &[full], "mail.example.com");
        assert_eq!(rmeta.size, rfull.raw.len());
        assert_eq!(rmeta.bodystructure, rfull.bodystructure);
    }

    #[test]
    fn ascii_attachment_keeps_plain_filename() {
        let att = AttData {
            filename: "report.pdf".into(),
            mime: "application/pdf".into(),
            data: b"x".to_vec(),
        };
        let r = render(&sample_item(), &[att], "mail.example.com");
        let s = String::from_utf8_lossy(&r.raw);
        assert!(s.contains("Content-Disposition: attachment; filename=\"report.pdf\""));
        assert!(s.contains("name=\"report.pdf\""));
        assert!(r.bodystructure.contains("(\"FILENAME\" \"report.pdf\")"));
    }

    #[test]
    fn body_part_sections() {
        let att = AttData {
            filename: "report.txt".into(),
            mime: "text/plain".into(),
            data: b"report body\n".to_vec(),
        };
        let r = render(&sample_item(), &[att], "mail.example.com");
        // mixed(alternative(1.1 text, 1.2 html), 2 att)
        let (_, p11) = r.part(&[1, 1]).unwrap();
        assert!(String::from_utf8_lossy(p11).contains("plain body"));
        let (_, p12) = r.part(&[1, 2]).unwrap();
        assert!(String::from_utf8_lossy(p12).contains("html body"));
        let (h2, b2) = r.part(&[2]).unwrap();
        assert!(String::from_utf8_lossy(h2).contains("Content-Disposition: attachment"));
        assert!(String::from_utf8_lossy(b2).contains("cmVwb3J0IGJvZHkK"));
        assert!(r.part(&[9]).is_none());

        // 无附件时是 alternative：1 = text/plain，2 = text/html
        let r2 = render(&sample_item(), &[], "mail.example.com");
        let (_, p1) = r2.part(&[1]).unwrap();
        assert!(String::from_utf8_lossy(p1).contains("plain body"));
        let (_, p2) = r2.part(&[2]).unwrap();
        assert!(String::from_utf8_lossy(p2).contains("html body"));
    }

    #[test]
    fn header_filtering() {
        let r = render(&sample_item(), &[], "mail.example.com");
        let out = filter_headers(
            r.header(),
            &["from".into(), "subject".into()],
            false,
        );
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("From: hello <hello@example.com>"));
        assert!(s.contains("Subject:"));
        assert!(!s.contains("Date:"));
        assert!(s.ends_with("\r\n\r\n"));
    }

    #[test]
    fn html_only_message() {
        let mut item = sample_item();
        item.text.clear();
        let r = render(&item, &[], "mail.example.com");
        assert!(r.bodystructure.starts_with("((\"TEXT\" \"PLAIN\""));
        // 只有一个 text 时不会被 alt 多包裹：这里 text 由 html 提取，因此仍是 alternative
        assert!(r.bodystructure.contains("ALTERNATIVE"));
    }
}
