//! 配置：全部来自环境变量（可配合 docker env-file / systemd EnvironmentFile）。

use std::env;
use std::path::PathBuf;
use std::time::Duration;

/// TLS 证书与私钥（PEM 文件路径）。
#[derive(Debug, Clone)]
pub struct TlsPaths {
    pub cert: String,
    pub key: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// cloud-mail 站点地址，例如 `https://mail.example.com`
    pub base_url: String,
    /// 自动登录用的邮箱与密码（POST /api/login）
    pub login_email: Option<String>,
    pub login_password: Option<String>,
    /// 直接指定 JWT（当站点开启登录人机验证时使用），与自动登录二选一
    pub token: Option<String>,
    /// 域名：用于生成 Message-ID、IMAP/SMTP 问候语
    pub bridge_domain: String,
    /// 客户端登录桥接程序使用的用户名 / 密码
    pub bridge_username: Option<String>,
    pub bridge_password: String,
    /// 发件 From 不在用户账号列表时，回退使用的邮箱地址
    pub default_from: Option<String>,
    /// TLS 证书；不配置则所有监听均为明文（用于本机测试 / 上游 TLS 终止代理）
    pub tls: Option<TlsPaths>,
    /// IMAP 监听：配置 TLS 时为隐式 TLS（993），否则明文
    pub imap_addr: Option<String>,
    /// 额外的 IMAP 明文监听（Fly.io / 本机测试等场景）
    pub imap_plain_addr: Option<String>,
    /// SMTP 监听：配置 TLS 时为隐式 TLS（465），否则明文
    pub smtp_addr: Option<String>,
    /// 额外的 SMTP 监听（始终明文 + 可选 STARTTLS）
    pub smtp_plain_addr: Option<String>,
    /// 提交端口（587）：明文 + STARTTLS（配置 TLS 时）
    pub submission_addr: Option<String>,
    /// 轮询间隔
    pub poll_interval: Duration,
    /// 本地状态文件（记录本地未读覆盖等）
    pub state_file: PathBuf,
    /// 最大邮件大小（字节）
    pub max_message_size: usize,
    /// 可选：附件直链域名（不填则从 /api/setting/websiteConfig 读取 r2Domain）
    pub r2_domain: Option<String>,
}

fn env_opt(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
        _ => None,
    }
}

/// 解析监听地址：`:993` → `0.0.0.0:993`；空值 → 禁用该监听。
fn parse_addr(v: Option<String>) -> Option<String> {
    let v = v?;
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    if v.starts_with(':') {
        Some(format!("0.0.0.0{}", v))
    } else if !v.contains(':') {
        Some(format!("0.0.0.0:{}", v))
    } else {
        Some(v.to_string())
    }
}

/// 读取监听地址环境变量：未设置时用默认值；显式置空（如 `SUBMISSION_ADDR=`）则禁用。
fn env_addr(name: &str, default: &str) -> Option<String> {
    match env::var(name) {
        Ok(v) => parse_addr(Some(v)),
        Err(_) => parse_addr(Some(default.to_string())),
    }
}

/// 解析时长：`30`、`30s`、`5m`、`1h`。
fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last()? {
        's' | 'S' => (&s[..s.len() - 1], 1u64),
        'm' | 'M' => (&s[..s.len() - 1], 60),
        'h' | 'H' => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    let n: u64 = num.trim().parse().ok()?;
    Some(Duration::from_secs(n * mult))
}

impl Config {
    /// 从环境变量加载并校验。
    pub fn from_env() -> Result<Config, String> {
        let base_url = env_opt("CLOUD_MAIL_BASE_URL")
            .ok_or("缺少 CLOUD_MAIL_BASE_URL（例如 https://mail.example.com）")?;
        let base_url = base_url.trim_end_matches('/').to_string();

        let token = env_opt("CLOUD_MAIL_TOKEN");
        let login_email = env_opt("CLOUD_MAIL_EMAIL").or_else(|| env_opt("CLOUD_MAIL_USERNAME"));
        let login_password = env_opt("CLOUD_MAIL_PASSWORD");

        if token.is_none() && (login_email.is_none() || login_password.is_none()) {
            return Err(
                "需要提供 CLOUD_MAIL_TOKEN，或同时提供 CLOUD_MAIL_EMAIL 与 CLOUD_MAIL_PASSWORD".into(),
            );
        }

        let bridge_password = env_opt("BRIDGE_PASSWORD")
            .or_else(|| login_password.clone())
            .ok_or("缺少 BRIDGE_PASSWORD（客户端登录 IMAP/SMTP 使用的密码）")?;
        let bridge_username = env_opt("BRIDGE_USERNAME").or_else(|| env_opt("BRIDGE_USER"));

        let bridge_domain = env_opt("BRIDGE_DOMAIN")
            .or_else(|| {
                // 从 baseUrl 推断主机名
                base_url
                    .split("//")
                    .nth(1)
                    .map(|s| s.split('/').next().unwrap_or("").to_string())
            })
            .unwrap_or_else(|| "localhost".to_string());

        let tls = match (env_opt("TLS_CERT"), env_opt("TLS_KEY")) {
            (Some(cert), Some(key)) => Some(TlsPaths { cert, key }),
            (None, None) => None,
            _ => return Err("TLS_CERT 与 TLS_KEY 必须同时配置".into()),
        };

        let imap_addr = env_addr("IMAP_ADDR", ":993");
        let smtp_addr = env_addr("SMTP_ADDR", ":465");
        let submission_addr = env_addr("SUBMISSION_ADDR", ":587");
        let imap_plain_addr = parse_addr(env_opt("IMAP_PLAIN_ADDR"));
        let smtp_plain_addr = parse_addr(env_opt("SMTP_PLAIN_ADDR"));

        if imap_addr.is_none() && smtp_addr.is_none() && submission_addr.is_none() {
            return Err("至少需要启用一个监听（IMAP_ADDR / SMTP_ADDR / SUBMISSION_ADDR）".into());
        }

        let poll_interval = match env_opt("POLL_INTERVAL") {
            Some(v) => parse_duration(&v).ok_or("POLL_INTERVAL 格式错误（例如 30s / 1m）")?,
            None => Duration::from_secs(30),
        };

        let state_file = env_opt("STATE_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cloud-mail-smtp-state.json"));

        let max_message_size = env_opt("MAX_MESSAGE_SIZE")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(25 * 1024 * 1024);

        Ok(Config {
            base_url,
            login_email,
            login_password,
            token,
            bridge_domain,
            bridge_username,
            bridge_password,
            default_from: env_opt("DEFAULT_FROM"),
            tls,
            imap_addr,
            imap_plain_addr,
            smtp_addr,
            smtp_plain_addr,
            submission_addr,
            poll_interval,
            state_file,
            max_message_size,
            r2_domain: env_opt("R2_DOMAIN"),
        })
    }

    /// 测试用配置。
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn for_test(base_url: &str) -> Config {
        Config {
            base_url: base_url.trim_end_matches('/').to_string(),
            login_email: Some("admin@example.com".into()),
            login_password: Some("password".into()),
            token: None,
            bridge_domain: "mail.example.com".into(),
            bridge_username: Some("bridge".into()),
            bridge_password: "bridge-pass".into(),
            default_from: None,
            tls: None,
            imap_addr: None,
            imap_plain_addr: None,
            smtp_addr: None,
            smtp_plain_addr: None,
            submission_addr: None,
            poll_interval: Duration::from_secs(30),
            state_file: PathBuf::from(""),
            max_message_size: 25 * 1024 * 1024,
            r2_domain: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addr_and_duration() {
        assert_eq!(parse_addr(Some(":993".into())).as_deref(), Some("0.0.0.0:993"));
        assert_eq!(parse_addr(Some("127.0.0.1:1143".into())).as_deref(), Some("127.0.0.1:1143"));
        assert_eq!(parse_addr(Some("993".into())).as_deref(), Some("0.0.0.0:993"));
        assert_eq!(parse_addr(Some("".into())), None);
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("15"), Some(Duration::from_secs(15)));
        assert_eq!(parse_duration("x"), None);
    }
}
