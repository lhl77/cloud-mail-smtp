//! 登录注册表：把 IMAP/SMTP 的用户名（cloud-mail 账号邮箱，可带 `*` 后缀）转换为
//! 对应 cloud-mail 用户的共享状态 `Store`。
//!
//! 登录方式为“透传”：直接用客户端提供的邮箱 + 密码调用 cloud-mail `POST /api/login`
//! 完成校验并换取 JWT，不再使用独立的桥接账号密码。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use tokio::sync::Mutex as AsyncMutex;
use tracing::info;

use crate::api;
use crate::config::Config;
use crate::store::{LocalFlags, LoginMode, Store};

pub struct Registry {
    cfg: Config,
    http: reqwest::Client,
    /// 所有用户共享的本地标志（按全局唯一的 emailId 索引）
    local: Arc<Mutex<LocalFlags>>,
    /// key：小写登录邮箱
    users: RwLock<HashMap<String, Arc<Store>>>,
    login_lock: AsyncMutex<()>,
}

impl Registry {
    pub fn new(cfg: Config) -> Arc<Self> {
        let local = LocalFlags::load(&cfg.state_file);
        Arc::new(Registry {
            cfg,
            http: api::build_http_client(),
            local: Arc::new(Mutex::new(local)),
            users: RwLock::new(HashMap::new()),
            login_lock: AsyncMutex::new(()),
        })
    }

    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    /// 解析 IMAP/SMTP 用户名：
    /// - `user@example.com` → 多邮箱模式（`Multi`）
    /// - `user@example.com*` → 单邮箱模式（`Single("user@example.com")`）
    pub fn parse_username(username: &str) -> Result<(String, LoginMode), String> {
        let raw = username.trim();
        if raw.is_empty() {
            return Err("用户名不能为空".to_string());
        }
        // 末尾 `*` 表示“仅登录该单个邮箱”
        let (email, single) = match raw.strip_suffix('*') {
            Some(e) => (e.trim(), true),
            None => (raw, false),
        };
        let mut parts = email.split('@');
        let local = parts.next().unwrap_or("");
        let domain = parts.next().unwrap_or("");
        if local.is_empty() || domain.is_empty() || parts.next().is_some() {
            return Err(
                "用户名格式错误：应为 `邮箱` 或 `邮箱*`（例如 user@example.com 或 user@example.com*）"
                    .to_string(),
            );
        }
        if !is_valid_local(local) || !is_valid_domain(domain) {
            return Err(format!("用户名格式错误：{} 不是合法的邮箱地址", email));
        }
        let email = format!("{}@{}", local, domain);
        let mode = if single {
            LoginMode::Single(email.to_ascii_lowercase())
        } else {
            LoginMode::Multi
        };
        Ok((email, mode))
    }

    /// 透传登录。成功返回该用户的共享 `Store` 与会话模式。
    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(Arc<Store>, LoginMode), String> {
        let (email, mode) = Self::parse_username(username)?;
        if password.is_empty() {
            return Err("密码不能为空".to_string());
        }
        let key = email.to_ascii_lowercase();

        let _guard = self.login_lock.lock().await;

        // 已有该用户的共享状态：密码一致则直接复用，
        // 避免每次客户端重连都调用 `/api/login` 挤掉 Web 端登录 token（cloud-mail 每用户最多 10 个）。
        let existing = self.users.read().unwrap().get(&key).cloned();
        if let Some(store) = existing {
            if store.api.password_matches(password).await {
                return Ok((store, mode));
            }
            // 密码与缓存不一致（可能用户改过密码）：重新走一次登录校验
            let token = api::api_login(&self.http, &self.cfg.base_url, &email, password)
                .await
                .map_err(|e| e.message)?;
            store
                .api
                .replace_credentials(password.to_string(), token)
                .await;
            info!("账号 {} 密码已更新，重新登录成功", email);
            return Ok((store, mode));
        }

        // 首次登录：透传 cloud-mail 账号密码
        let token = api::api_login(&self.http, &self.cfg.base_url, &email, password)
            .await
            .map_err(|e| e.message)?;

        let store = Store::new(self.cfg.clone(), &email, password, self.local.clone());
        store.api.set_token(token).await;
        store.init().await.map_err(|e| e.to_string())?;

        // 单邮箱模式：确认该邮箱属于此账号
        if let LoginMode::Single(addr) = &mode {
            if !store.has_account(addr) {
                return Err(format!("账号下不存在邮箱 {}（或已被删除）", addr));
            }
        }

        let _poller = store.spawn_poller();
        self.users.write().unwrap().insert(key, store.clone());
        info!(
            "账号 {} 登录成功（{} 个邮箱）",
            email,
            store.accounts().len()
        );
        Ok((store, mode))
    }
}

/// 邮箱本地部分合法性检查（宽松：排除空白、控制字符与常见分隔符）。
fn is_valid_local(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().all(|c| {
            !c.is_whitespace()
                && !c.is_control()
                && !matches!(c, '@' | '<' | '>' | '*' | '/' | '\\')
        })
}

/// 域名部分合法性检查：必须是含 `.` 的普通域名形式。
fn is_valid_domain(s: &str) -> bool {
    if s.is_empty() || s.len() > 255 || !s.contains('.') {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !s.starts_with('.')
        && !s.ends_with('.')
        && !s.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_parsing() {
        let (e, m) = Registry::parse_username("Admin@Example.com").unwrap();
        assert_eq!(e, "Admin@Example.com");
        assert_eq!(m, LoginMode::Multi);

        let (e, m) = Registry::parse_username("admin@example.com*").unwrap();
        assert_eq!(e, "admin@example.com");
        assert_eq!(m, LoginMode::Single("admin@example.com".into()));

        // 非法格式
        assert!(Registry::parse_username("").is_err());
        assert!(Registry::parse_username("notanemail").is_err());
        assert!(Registry::parse_username("a@b").is_err());
        assert!(Registry::parse_username("a@b@c.com").is_err());
        assert!(Registry::parse_username("@example.com").is_err());
        assert!(Registry::parse_username("user@").is_err());
        assert!(Registry::parse_username("us er@example.com").is_err());
        assert!(Registry::parse_username("user@example.com**").is_err());
        assert!(Registry::parse_username("*").is_err());
        assert!(Registry::parse_username("a*b@example.com").is_err());
    }
}
