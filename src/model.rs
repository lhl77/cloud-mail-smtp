//! cloud-mail 接口返回的数据结构（与 `mail-worker/src/entity/*.js` 字段保持一致）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::util::{normalize_msgid, parse_create_time};

/// 反序列化时把 `null` 当默认值（cloud-mail 部分字段（如 `text`、`content`、`message`）可能为 null）。
fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// 附件表（attachments）行。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttRow {
    #[serde(default, deserialize_with = "null_as_default")]
    pub att_id: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub email_id: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub user_id: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub account_id: i64,
    /// R2 对象 key，例如 `attachments/xxxx.txt`
    #[serde(default, deserialize_with = "null_as_default")]
    pub key: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub filename: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub size: i64,
    /// 0 普通附件，1 正文内嵌
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub att_type: i32,
    #[serde(default)]
    pub content_id: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub status: i32,
}

/// 邮件表（email）行。`GET /api/email/list` 的列表项即为该结构（full=1 时含正文与附件）。
#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailItem {
    #[serde(default, deserialize_with = "null_as_default")]
    pub email_id: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub send_email: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub to_email: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub to_name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub account_id: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub user_id: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub subject: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub code: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub text: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub content: String,
    /// 收件人列表（仅发件记录有值），JSON 字符串
    #[serde(default)]
    pub recipient: Option<Value>,
    /// 抄送，JSON 字符串
    #[serde(default)]
    pub cc: Option<Value>,
    /// 密送，JSON 字符串
    #[serde(default)]
    pub bcc: Option<Value>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub message_id: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub in_reply_to: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub relation: String,
    /// 0 收件，1 发件
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub kind: i32,
    /// 0 收件中，1 已发送，2 已送达，3 退信，4 投诉，5 延迟，6 保存中，7 无人收件，8 失败
    #[serde(default, deserialize_with = "null_as_default")]
    pub status: i32,
    #[serde(default)]
    pub message: Option<String>,
    /// 0 未读，1 已读
    #[serde(default, deserialize_with = "null_as_default")]
    pub unread: i32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_del: i32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_star: i32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub create_time: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub att_list: Vec<AttRow>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub list_text: String,
    /// 是否为列表摘要（`full=0`）数据：渲染前需按 emailId 补齐完整记录；不参与反序列化
    #[serde(skip)]
    pub partial: bool,
}

/// 地址项（`recipient`/`cc`/`bcc` JSON 中的元素）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Addr {
    #[serde(default, deserialize_with = "null_as_default")]
    pub address: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
}

/// 邮箱账号（account 表）。
#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    #[serde(default, deserialize_with = "null_as_default")]
    pub account_id: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub email: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub user_id: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub all_receive: i32,
    #[serde(default, deserialize_with = "null_as_default")]
    pub sort: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub is_del: i32,
}

/// `GET /api/email/list` 的返回体。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailListData {
    #[serde(default, deserialize_with = "null_as_default")]
    pub list: Vec<EmailItem>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub total: u64,
}

/// 解析 cloud-mail 里以 JSON 字符串存储的地址列表（也兼容直接返回数组的情况）。
pub fn parse_addr_json(v: Option<&Value>) -> Vec<Addr> {
    match v {
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.is_empty() {
                return Vec::new();
            }
            serde_json::from_str::<Vec<Addr>>(s).unwrap_or_default()
        }
        Some(Value::Array(_)) => v
            .cloned()
            .and_then(|vv| serde_json::from_value::<Vec<Addr>>(vv).ok())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

impl EmailItem {
    /// 发件人（含显示名）。
    pub fn from_addrs(&self) -> Vec<Addr> {
        if self.send_email.is_empty() {
            Vec::new()
        } else {
            vec![Addr {
                address: self.send_email.clone(),
                name: self.name.clone(),
            }]
        }
    }

    /// 收件人：收件用 `toEmail`，发件用 `recipient` JSON。
    pub fn to_addrs(&self) -> Vec<Addr> {
        if self.kind == 1 {
            parse_addr_json(self.recipient.as_ref())
        } else if self.to_email.is_empty() {
            Vec::new()
        } else {
            vec![Addr {
                address: self.to_email.clone(),
                name: self.to_name.clone(),
            }]
        }
    }

    pub fn cc_addrs(&self) -> Vec<Addr> {
        parse_addr_json(self.cc.as_ref())
    }

    pub fn bcc_addrs(&self) -> Vec<Addr> {
        parse_addr_json(self.bcc.as_ref())
    }

    /// 邮件时间（UTC）。
    pub fn date(&self) -> Option<DateTime<Utc>> {
        parse_create_time(&self.create_time)
    }

    /// 该邮件在 IMAP 中使用的 Message-ID 头值（`<...>` 完整形式）。
    /// 若库里没有 messageId，则用 `cloudmail.<emailId>@<domain>` 合成。
    pub fn message_id_header(&self, bridge_domain: &str) -> String {
        let base = if self.message_id.trim().is_empty() {
            format!("cloudmail.{}@{}", self.email_id, bridge_domain)
        } else {
            normalize_msgid(&self.message_id)
        };
        format!("<{}>", base)
    }

    /// 该邮件所有 message-id 归一化值，用于 In-Reply-To 匹配。
    pub fn msgid_keys(&self) -> Vec<String> {
        let mut v = Vec::new();
        if !self.message_id.trim().is_empty() {
            v.push(normalize_msgid(&self.message_id));
        }
        v.push(format!("cloudmail.{}", self.email_id));
        v
    }

    /// 普通附件（type=0）。
    pub fn regular_attachments(&self) -> Vec<&AttRow> {
        self.att_list
            .iter()
            .filter(|a| a.att_type == 0)
            .collect()
    }

    /// 估算邮件大小（用于 SEARCH LARGER/SMALLER，未渲染前的近似值）。
    pub fn approx_size(&self) -> u64 {
        let mut n = (self.subject.len()
            + self.text.len()
            + self.content.len()
            + self.send_email.len()
            + 512) as u64;
        for a in &self.att_list {
            n += a.size.max(0) as u64;
        }
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn null_fields_become_default() {
        // 真实 cloud-mail 数据里 text / message / content 等字段可能为 null
        let v = json!({
            "emailId": 5,
            "sendEmail": null,
            "name": null,
            "subject": null,
            "text": null,
            "content": null,
            "message": null,
            "messageId": null,
            "inReplyTo": null,
            "relation": null,
            "createTime": null,
            "unread": null,
            "isStar": null,
            "attList": null,
            "resendEmailId": null,
            "starId": null,
        });
        let it: EmailItem = serde_json::from_value(v).expect("null 字段不应导致反序列化失败");
        assert_eq!(it.email_id, 5);
        assert!(it.text.is_empty() && it.content.is_empty() && it.subject.is_empty());
        assert!(it.att_list.is_empty());
    }

    #[test]
    fn parse_email_item_from_api_json() {
        let v = json!({
            "emailId": 12,
            "sendEmail": "hello@example.com",
            "name": "hello",
            "subject": "Hi",
            "toEmail": "admin@example.com",
            "accountId": 1,
            "type": 0,
            "unread": 0,
            "isDel": 0,
            "isStar": 1,
            "createTime": "2026-12-24 01:02:03",
            "content": "<div>Hi</div>",
            "text": "Hi",
            "cc": "[]",
            "bcc": "[]",
            "attList": [{"attId": 1, "key": "attachments/a.txt", "filename": "a.txt", "mimeType": "text/plain", "size": 5, "type": 0}]
        });
        let item: EmailItem = serde_json::from_value(v).unwrap();
        assert_eq!(item.email_id, 12);
        assert_eq!(item.kind, 0);
        assert_eq!(item.att_list.len(), 1);
        assert_eq!(item.att_list[0].key, "attachments/a.txt");
        assert_eq!(item.regular_attachments().len(), 1);
        assert!(item.cc_addrs().is_empty());
        assert_eq!(item.to_addrs()[0].address, "admin@example.com");
        assert_eq!(item.date().unwrap().to_rfc3339(), "2026-12-24T01:02:03+00:00");
    }

    #[test]
    fn parse_sent_recipients() {
        let mut item = EmailItem::default();
        item.kind = 1;
        item.recipient = Some(json!(r#"[{"address":"a@b.com","name":""},{"address":"c@d.com","name":"C"}]"#));
        item.cc = Some(json!(r#"[{"address":"cc@d.com","name":""}]"#));
        assert_eq!(item.to_addrs().len(), 2);
        assert_eq!(item.cc_addrs()[0].address, "cc@d.com");
        assert_eq!(item.message_id_header("example.com"), "<cloudmail.0@example.com>");
    }
}
