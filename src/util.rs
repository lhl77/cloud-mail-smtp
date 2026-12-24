//! 通用工具函数：base64、日期格式化、IMAP 协议字符串处理、quoted-printable 编码等。

use base64::Engine;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};

/// 标准 base64 编码（不换行）。
pub fn b64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// base64 解码，容忍空白字符。
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    let engine = base64::engine::general_purpose::STANDARD;
    engine
        .decode(&cleaned)
        .ok()
        .or_else(|| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&cleaned).ok())
        .or_else(|| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(cleaned.trim_end_matches('='))
                .ok()
        })
}

/// 解析 IMAP 序列号集合，例如 `1:5,7,9:*`。`max` 用于展开 `*`。
/// 返回升序去重的序列号列表（不超出 1..=max）。
#[cfg(test)]
pub fn parse_seq_set(input: &str, max: u32) -> Option<Vec<u32>> {
    let mut nums: Vec<u32> = Vec::new();
    for part in input.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let parse_num = |s: &str| -> Option<u32> {
            if s == "*" {
                Some(max)
            } else {
                s.parse::<u32>().ok()
            }
        };
        if let Some((a, b)) = part.split_once(':') {
            let start = parse_num(a)?;
            let end = parse_num(b)?;
            let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
            let hi = hi.min(max);
            // 防止 `1:4294967295` 这类恶意区间导致内存爆炸
            if hi > lo.saturating_add(100_000) {
                return None;
            }
            for n in lo..=hi {
                if n >= 1 {
                    nums.push(n);
                }
            }
        } else {
            let n = parse_num(part)?;
            if n >= 1 && n <= max {
                nums.push(n);
            }
        }
    }
    nums.sort_unstable();
    nums.dedup();
    Some(nums)
}

/// IMAP INTERNALDATE 格式：`24-Dec-2026 10:00:00 +0000`。
pub fn format_imap_datetime(dt: DateTime<Utc>) -> String {
    dt.format("%d-%b-%Y %H:%M:%S +0000").to_string()
}

/// RFC 2822 日期头格式：`Thu, 24 Dec 2026 10:00:00 +0000`。
pub fn format_rfc2822(dt: DateTime<Utc>) -> String {
    dt.format("%a, %d %b %Y %H:%M:%S +0000").to_string()
}

/// cloud-mail 的 `createTime` 为 UTC 的 `YYYY-MM-DD HH:mm:ss`。
pub fn parse_create_time(s: &str) -> Option<DateTime<Utc>> {
    let naive = NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S").ok()?;
    Some(Utc.from_utc_datetime(&naive))
}

/// 解析 IMAP SEARCH 日期：`01-Jan-2026`。
pub fn parse_imap_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%d-%b-%Y").ok()
}

/// IMAP quoted string（转义 `"` 与 `\`，控制字符替换为空格）。
pub fn imap_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\r' | '\n' | '\0' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// IMAP nstring：Some → quoted，None → NIL。
pub fn imap_nstring(s: Option<&str>) -> String {
    match s {
        Some(v) => imap_quoted(v),
        None => "NIL".to_string(),
    }
}

/// 归一化 Message-ID（去掉 `<>` 与首尾空白），用于 In-Reply-To 匹配。
pub fn normalize_msgid(s: &str) -> String {
    s.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_string()
}

/// 把可能含非 ASCII 的头部值编码为 RFC 2047 encoded-word（必要时）。
pub fn encode_header_value(s: &str) -> String {
    if s.chars().all(|c| (32..127).contains(&(c as u32))) {
        return s.to_string();
    }
    let mut out = String::new();
    let mut chunk = String::new();
    let flush = |out: &mut String, chunk: &mut String| {
        if chunk.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str("=?UTF-8?B?");
        out.push_str(&b64_encode(chunk.as_bytes()));
        out.push_str("?=");
        chunk.clear();
    };
    for ch in s.chars() {
        // 每个 encoded-word 控制在 75 字符内（base64 约 45 字节原文）
        if chunk.len() + ch.len_utf8() > 39 {
            flush(&mut out, &mut chunk);
        }
        chunk.push(ch);
    }
    flush(&mut out, &mut chunk);
    out
}

/// RFC 2231 参数编码（用于 filename*=UTF-8''...）。
pub fn rfc2231_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 生成 ASCII 安全的文件名回退值（非 ASCII / 控制字符替换为 `_`）。
pub fn ascii_filename(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// quoted-printable 编码，输出使用 CRLF 行尾并做 76 列折行。
/// 返回 `(编码后的字节, 行数)`。
pub fn qp_encode(input: &[u8]) -> (Vec<u8>, usize) {
    // 先按 CRLF / LF / CR 切分为逻辑行
    let mut lines: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while i < input.len() {
        match input[i] {
            b'\r' => {
                lines.push(std::mem::take(&mut cur));
                if i + 1 < input.len() && input[i + 1] == b'\n' {
                    i += 1;
                }
            }
            b'\n' => lines.push(std::mem::take(&mut cur)),
            b => cur.push(b),
        }
        i += 1;
    }
    let trailing_newline = cur.is_empty() && !lines.is_empty();
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }

    let mut out: Vec<u8> = Vec::with_capacity(input.len() + input.len() / 4 + 16);
    let mut col = 0usize;

    for (li, line) in lines.iter().enumerate() {
        for (bi, &b) in line.iter().enumerate() {
            let token: [u8; 3];
            let token: &[u8] = if b == b'=' || (b < 32 && b != b'\t') || b > 126 {
                token = [b'=', hex_upper(b >> 4), hex_upper(b & 0xf)];
                &token
            } else if (b == b' ' || b == b'\t') && bi + 1 == line.len() {
                // 行尾空白必须编码，避免传输中被吞掉
                token = [b'=', hex_upper(b >> 4), hex_upper(b & 0xf)];
                &token
            } else {
                token = [b, 0, 0];
                &token[..1]
            };
            if col + token.len() > 75 {
                out.extend_from_slice(b"=\r\n");
                col = 0;
            }
            out.extend_from_slice(token);
            col += token.len();
        }
        let need_crlf = li + 1 < lines.len() || trailing_newline;
        if need_crlf {
            out.extend_from_slice(b"\r\n");
            col = 0;
        }
    }

    let crlf_count = out.windows(2).filter(|w| w == b"\r\n").count();
    let line_count = if out.is_empty() {
        0
    } else if out.ends_with(b"\r\n") {
        crlf_count
    } else {
        crlf_count + 1
    };
    (out, line_count)
}

fn hex_upper(v: u8) -> u8 {
    match v {
        0..=9 => b'0' + v,
        _ => b'A' + (v - 10),
    }
}

/// 把 base64 数据按 76 列加 CRLF 折行（用于 MIME base64 正文）。
pub fn b64_wrap(data: &[u8]) -> Vec<u8> {
    let encoded = b64_encode(data);
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 76 * 2 + 2);
    for chunk in bytes.chunks(76) {
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// 解析 64 位 ID 集合（UID 集合），语法同 `sequence-set`（`1:5,7,9:*`）。
/// 返回升序去重后的 ID 列表（不超出 1..=max）。
pub fn parse_id_set(input: &str, max: u64) -> Option<Vec<u64>> {
    let mut nums: Vec<u64> = Vec::new();
    for part in input.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let parse_num = |s: &str| -> Option<u64> {
            if s == "*" {
                Some(max)
            } else {
                s.parse::<u64>().ok()
            }
        };
        if let Some((a, b)) = part.split_once(':') {
            let start = parse_num(a)?;
            let end = parse_num(b)?;
            let (lo, hi) = if start <= end { (start, end) } else { (end, start) };
            let hi = hi.min(max);
            // 防止超大区间导致内存爆炸
            if hi > lo.saturating_add(100_000) {
                return None;
            }
            for n in lo..=hi {
                if n >= 1 {
                    nums.push(n);
                }
            }
        } else {
            let n = parse_num(part)?;
            if n >= 1 && n <= max {
                nums.push(n);
            }
        }
    }
    nums.sort_unstable();
    nums.dedup();
    Some(nums)
}

/// 把升序 ID 列表压缩为 IMAP sequence-set 形式（`1:3,5`）。
#[cfg(test)]
pub fn format_seq_set(values: &[u64]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < values.len() {
        let start = values[i];
        let mut end = start;
        while i + 1 < values.len() && values[i + 1] == end + 1 {
            i += 1;
            end = values[i];
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{}:{}", start, end));
        }
        i += 1;
    }
    out
}

/// IMAP LIST 通配符匹配：`*` 任意字符，`%` 除分隔符外的任意字符。
pub fn imap_wildcard_match(pattern: &str, name: &str, delimiter: char) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    fn go(p: &[char], n: &[char], delimiter: char) -> bool {
        if p.is_empty() {
            return n.is_empty();
        }
        match p[0] {
            '*' => {
                for k in 0..=n.len() {
                    if go(&p[1..], &n[k..], delimiter) {
                        return true;
                    }
                }
                false
            }
            '%' => {
                for k in 0..=n.len() {
                    if go(&p[1..], &n[k..], delimiter) {
                        return true;
                    }
                    if k < n.len() && n[k] == delimiter {
                        break;
                    }
                }
                false
            }
            c => !n.is_empty() && n[0] == c && go(&p[1..], &n[1..], delimiter),
        }
    }
    go(&p, &n, delimiter)
}

/// HTML 转义（纯文本转 HTML 时使用）。
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// 从 HTML 粗略提取纯文本（用于无纯文本正文时生成 text/plain 部分）。
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut last_space = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => {
                if c.is_whitespace() {
                    if !last_space {
                        out.push(' ');
                        last_space = true;
                    }
                } else {
                    out.push(c);
                    last_space = false;
                }
            }
            _ => {}
        }
    }
    out.trim()
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seq_set_basic() {
        assert_eq!(parse_seq_set("1,3,5:7", 10).unwrap(), vec![1, 3, 5, 6, 7]);
        assert_eq!(parse_seq_set("2:*", 5).unwrap(), vec![2, 3, 4, 5]);
        assert_eq!(parse_seq_set("9:3", 10).unwrap(), vec![3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(parse_seq_set("*", 7).unwrap(), vec![7]);
        assert!(parse_seq_set("abc", 7).is_none());
    }

    #[test]
    fn qp_basic() {
        let (out, lines) = qp_encode(b"hello world");
        assert_eq!(out, b"hello world");
        assert_eq!(lines, 1);

        let (out, lines) = qp_encode("你好\n世界\n".as_bytes());
        assert_eq!(lines, 2);
        assert!(out.starts_with(b"=E4=BD=A0=E5=A5=BD\r\n"));
        assert!(out.ends_with(b"\r\n"));
    }

    #[test]
    fn qp_line_wrap_and_trailing_space() {
        let (out, lines) = qp_encode(format!("{} \n{}", "a".repeat(80), "b").as_bytes());
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("=\r\n"));
        assert!(s.contains("=20\r\n"));
        assert_eq!(lines, 3); // 折行 2 + 原文本 2 行（含软换行）→ 计数按实际 CRLF
    }

    #[test]
    fn id_set_and_format() {
        assert_eq!(parse_id_set("1,3,5:7", 10).unwrap(), vec![1, 3, 5, 6, 7]);
        assert_eq!(parse_id_set("2:*", 5).unwrap(), vec![2, 3, 4, 5]);
        assert_eq!(parse_id_set("9:3", 10).unwrap(), vec![3, 4, 5, 6, 7, 8, 9]);
        assert!(parse_id_set("abc", 7).is_none());
        assert_eq!(format_seq_set(&[1, 2, 3, 5, 7, 8]), "1:3,5,7:8");
        assert_eq!(format_seq_set(&[]), "");
    }

    #[test]
    fn wildcard() {
        assert!(imap_wildcard_match("*", "INBOX", '/'));
        assert!(imap_wildcard_match("IN%", "INBOX", '/'));
        assert!(imap_wildcard_match("in*", "INBOX", '/') == false);
        assert!(imap_wildcard_match("%", "", '/'));
    }

    #[test]
    fn header_encoding() {
        assert_eq!(encode_header_value("Hello"), "Hello");
        let e = encode_header_value("你好");
        assert!(e.starts_with("=?UTF-8?B?"));
    }

    #[test]
    fn datetime() {
        let dt = parse_create_time("2099-12-30 23:59:59").unwrap();
        assert_eq!(format_imap_datetime(dt), "30-Dec-2099 23:59:59 +0000");
        assert_eq!(format_rfc2822(dt), "Wed, 30 Dec 2099 23:59:59 +0000");
    }
}
