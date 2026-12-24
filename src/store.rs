//! 状态层：一个 cloud-mail 用户（登录账号）的邮箱账号、邮件快照缓存、
//! 轮询同步、本地标志（未读覆盖 / 星标 / 删除）与渲染缓存。
//!
//! 文件夹（目录）映射由登录模式 `LoginMode` 决定：
//! - `LoginMode::Multi`（登录名 `user@example.com`）：
//!   - `INBOX` / `Sent`：全部邮箱聚合（cloud-mail `allReceive=1`）
//!   - `<邮箱地址>` / `<邮箱地址>/Sent`：单个邮箱（cloud-mail `accountId=<id>` + `allReceive=0`）
//! - `LoginMode::Single("user@example.com")`（登录名 `user@example.com*`）：
//!   - 只暴露该邮箱的 `INBOX` / `Sent`

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::api::{ApiClient, ApiError, EmailQuery, SendPayload};
use crate::config::Config;
use crate::mime::{self, AttData, AttMeta, Rendered};
use crate::model::{Account, EmailItem};

/// 邮箱类型（对应 cloud-mail `email.type`：0 收件，1 发件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MailboxKind {
    Inbox,
    Sent,
}

impl MailboxKind {
    /// cloud-mail `email.type`：0 收件，1 发件
    pub fn kind(&self) -> i32 {
        match self {
            MailboxKind::Inbox => 0,
            MailboxKind::Sent => 1,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            MailboxKind::Inbox => "INBOX",
            MailboxKind::Sent => "Sent",
        }
    }
}

/// 快照键：邮箱类型 + 账号过滤（`None` = 聚合全部账号，`Some(id)` = 单个邮箱）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FolderKey {
    pub kind: MailboxKind,
    pub account_id: Option<u64>,
}

/// 对客户端可见的 IMAP 文件夹。
#[derive(Debug, Clone)]
pub struct Folder {
    /// IMAP 文件夹名（如 `INBOX`、`admin@example.com`、`admin@example.com/Sent`）
    pub name: String,
    pub key: FolderKey,
}

/// 登录模式，由 IMAP/SMTP 登录用户名决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginMode {
    /// `user@example.com`：多邮箱，按文件夹形式展示每个邮箱
    Multi,
    /// `user@example.com*`：只登录该单个邮箱（小写邮箱地址）
    Single(String),
}

/// 邮箱快照。
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// 按 emailId 升序（IMAP 序号 = 下标 + 1，UID = emailId）
    pub items: Vec<EmailItem>,
    pub total: u64,
    pub uid_validity: u32,
}

/// 本地标志（cloud-mail 没有“标记未读”接口，只能本地覆盖）。
/// 多个用户的 Store 共享同一份（按全局唯一的 emailId 索引），由 Registry 统一持有。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalFlags {
    /// 本地强制未读的 emailId（Web 端已读但 IMAP 端标记为未读）
    #[serde(default)]
    unread: HashSet<u64>,
    #[serde(default)]
    answered: HashSet<u64>,
    /// `\Deleted` 标记（仅内存，不落盘）
    #[serde(skip)]
    deleted: HashSet<u64>,
}

impl LocalFlags {
    pub fn load(path: &Path) -> LocalFlags {
        if path.as_os_str().is_empty() {
            return LocalFlags::default();
        }
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<LocalFlags>(&bytes).unwrap_or_default(),
            Err(_) => LocalFlags::default(),
        }
    }

    fn save(&self, cfg: &Config) {
        if cfg.state_file.as_os_str().is_empty() {
            return;
        }
        #[derive(Serialize)]
        struct Persist<'a> {
            unread: &'a HashSet<u64>,
            answered: &'a HashSet<u64>,
        }
        let data = Persist {
            unread: &self.unread,
            answered: &self.answered,
        };
        match serde_json::to_vec_pretty(&data) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&cfg.state_file, bytes) {
                    warn!("写入状态文件 {} 失败: {}", cfg.state_file.display(), e);
                }
            }
            Err(e) => warn!("序列化状态失败: {}", e),
        }
    }
}

/// 一个 cloud-mail 用户的共享状态（同一用户的多个连接复用同一份）。
pub struct Store {
    pub cfg: Config,
    pub api: Arc<ApiClient>,
    accounts: RwLock<Vec<Account>>,
    snapshots: RwLock<HashMap<FolderKey, Arc<Snapshot>>>,
    local: Arc<Mutex<LocalFlags>>,
    /// 完整渲染缓存（含附件内容，用于 FETCH BODY[]）
    rendered: Mutex<HashMap<u64, Arc<Rendered>>>,
    /// 轻量渲染缓存（不含附件内容，用于 ENVELOPE/BODYSTRUCTURE/RFC822.SIZE）
    meta: Mutex<HashMap<u64, Arc<Rendered>>>,
    notify: tokio::sync::watch::Sender<u64>,
    refresh_lock: tokio::sync::Mutex<()>,
    r2_domain: RwLock<Option<String>>,
}

impl Store {
    /// 创建用户的共享状态。`token` 由调用方通过 `/api/login` 拿到后用 `api.set_token()` 写入。
    pub fn new(
        cfg: Config,
        email: &str,
        password: &str,
        local: Arc<Mutex<LocalFlags>>,
    ) -> Arc<Self> {
        let api = ApiClient::new(&cfg.base_url, email, password);
        let r2_domain = cfg.r2_domain.clone();
        let (notify, _rx) = tokio::sync::watch::channel(0u64);
        Arc::new(Store {
            cfg,
            api,
            accounts: RwLock::new(Vec::new()),
            snapshots: RwLock::new(HashMap::new()),
            local,
            rendered: Mutex::new(HashMap::new()),
            meta: Mutex::new(HashMap::new()),
            notify,
            refresh_lock: tokio::sync::Mutex::new(()),
            r2_domain: RwLock::new(r2_domain),
        })
    }

    /// 初始化：加载账号列表与站点配置（快照按需拉取，避免多邮箱时无谓请求）。
    pub async fn init(self: &Arc<Self>) -> anyhow::Result<()> {
        let accounts = self
            .api
            .accounts()
            .await
            .map_err(|e| anyhow::anyhow!("拉取邮箱账号失败: {}", e))?;
        info!("已加载 {} 个邮箱账号", accounts.len());
        for a in &accounts {
            debug!("  account {} -> {}", a.account_id, a.email);
        }
        *self.accounts.write().unwrap() = accounts;

        // r2Domain（公开配置，失败不影响使用）
        if self.r2_domain.read().unwrap().is_none() {
            match self.api.website_config().await {
                Ok(v) => {
                    if let Some(d) = v.get("r2Domain").and_then(|x| x.as_str()) {
                        if !d.trim().is_empty() {
                            *self.r2_domain.write().unwrap() = Some(d.trim().to_string());
                        }
                    }
                }
                Err(e) => warn!("读取 websiteConfig 失败（附件将使用站点自身地址）: {}", e),
            }
        }
        Ok(())
    }

    // ---------- 账号 ----------

    pub fn accounts(&self) -> Vec<Account> {
        self.accounts.read().unwrap().clone()
    }

    /// 判断地址是否属于当前用户的邮箱账号。
    pub fn has_account(&self, email: &str) -> bool {
        let e = email.trim().to_ascii_lowercase();
        self.accounts
            .read()
            .unwrap()
            .iter()
            .any(|a| a.email.to_ascii_lowercase() == e)
    }

    pub fn is_own_account(&self, email: &str) -> bool {
        self.has_account(email)
    }

    /// 选择发件账号：
    /// - 单邮箱模式（登录名 `邮箱*`）：只能使用该邮箱
    /// - 多邮箱模式：先精确匹配 From；否则用 DEFAULT_FROM；再否则用第一个账号
    pub fn pick_account(&self, mode: &LoginMode, from: &str) -> Option<Account> {
        let accounts = self.accounts();
        if accounts.is_empty() {
            return None;
        }
        if let LoginMode::Single(addr) = mode {
            let a = addr.to_ascii_lowercase();
            return accounts
                .into_iter()
                .find(|x| x.email.to_ascii_lowercase() == a);
        }
        let from_lc = from.trim().to_ascii_lowercase();
        if !from_lc.is_empty() {
            if let Some(a) = accounts
                .iter()
                .find(|a| a.email.to_ascii_lowercase() == from_lc)
            {
                return Some(a.clone());
            }
        }
        if let Some(def) = &self.cfg.default_from {
            let d = def.to_ascii_lowercase();
            if let Some(a) = accounts.iter().find(|a| a.email.to_ascii_lowercase() == d) {
                return Some(a.clone());
            }
        }
        accounts.first().cloned()
    }

    // ---------- 文件夹 ----------

    /// 当前登录模式下对客户端可见的文件夹列表。
    pub fn folders(&self, mode: &LoginMode) -> Vec<Folder> {
        let mut out = Vec::new();
        match mode {
            LoginMode::Single(addr) => {
                if let Some(a) = self
                    .accounts()
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(addr))
                {
                    out.push(Folder {
                        name: "INBOX".to_string(),
                        key: FolderKey {
                            kind: MailboxKind::Inbox,
                            account_id: Some(a.account_id),
                        },
                    });
                    out.push(Folder {
                        name: "Sent".to_string(),
                        key: FolderKey {
                            kind: MailboxKind::Sent,
                            account_id: Some(a.account_id),
                        },
                    });
                }
            }
            LoginMode::Multi => {
                // 聚合视图
                out.push(Folder {
                    name: "INBOX".to_string(),
                    key: FolderKey {
                        kind: MailboxKind::Inbox,
                        account_id: None,
                    },
                });
                out.push(Folder {
                    name: "Sent".to_string(),
                    key: FolderKey {
                        kind: MailboxKind::Sent,
                        account_id: None,
                    },
                });
                // 每个邮箱一个文件夹（`<地址>` 收件 + `<地址>/Sent` 发件）
                let mut accs = self.accounts();
                accs.sort_by_key(|a| a.account_id);
                for a in accs {
                    let e = a.email.trim().to_string();
                    if e.is_empty() {
                        continue;
                    }
                    out.push(Folder {
                        name: e.clone(),
                        key: FolderKey {
                            kind: MailboxKind::Inbox,
                            account_id: Some(a.account_id),
                        },
                    });
                    out.push(Folder {
                        name: format!("{}/Sent", e),
                        key: FolderKey {
                            kind: MailboxKind::Sent,
                            account_id: Some(a.account_id),
                        },
                    });
                }
            }
        }
        out
    }

    /// 按名称查找文件夹（大小写不敏感）。
    pub fn find_folder(&self, mode: &LoginMode, name: &str) -> Option<Folder> {
        let n = name.trim();
        self.folders(mode)
            .into_iter()
            .find(|f| f.name.eq_ignore_ascii_case(n))
    }

    // ---------- 快照 ----------

    pub fn snapshot(&self, key: FolderKey) -> Option<Arc<Snapshot>> {
        self.snapshots.read().unwrap().get(&key).cloned()
    }

    /// 取快照（没有则先刷新）。
    pub async fn ensure_snapshot(&self, key: FolderKey) -> Result<Arc<Snapshot>, ApiError> {
        if let Some(s) = self.snapshot(key) {
            return Ok(s);
        }
        self.refresh_mailbox(key, true).await?;
        Ok(self.snapshot(key).unwrap_or_else(|| {
            Arc::new(Snapshot {
                items: Vec::new(),
                total: 0,
                uid_validity: 1,
            })
        }))
    }

    /// 刷新某个文件夹的快照。返回是否有变化（新增/删除/标志变化）。
    pub async fn refresh_mailbox(&self, key: FolderKey, full: bool) -> Result<bool, ApiError> {
        let _guard = self.refresh_lock.lock().await;

        let prev = self.snapshot(key);
        let mut items: Vec<EmailItem> = prev
            .as_ref()
            .map(|s| s.items.clone())
            .unwrap_or_default();

        let mut total: u64;

        if full || items.is_empty() {
            let (all, t) = self.fetch_all(key).await?;
            items = all;
            total = t;
        } else {
            // 1) 同步最新一页：刷新已读/星标等标志变化，并获取 total
            let newest = self
                .api
                .email_list(&self.query(key, 0, 50, 0))
                .await?;
            total = newest.total;
            for it in newest.list {
                upsert_item(&mut items, it);
            }

            // 2) 有新邮件：从当前最大 emailId 起按升序增量拉取
            if total > items.len() as u64 {
                let mut cursor = items.last().map(|i| i.email_id).unwrap_or(0);
                for _ in 0..20 {
                    let resp = self.api.email_list(&self.query(key, cursor, 50, 1)).await?;
                    let n = resp.list.len();
                    if n == 0 {
                        break;
                    }
                    cursor = resp.list.last().map(|i| i.email_id).unwrap_or(cursor);
                    for it in resp.list {
                        upsert_item(&mut items, it);
                    }
                    if n < 50 {
                        break;
                    }
                }
            }

            // 3) 数量对不上（例如 Web 端删除了旧邮件）→ 全量重建
            if total != items.len() as u64 {
                let (all, t) = self.fetch_all(key).await?;
                items = all;
                total = t;
            }
        }

        items.sort_by_key(|i| i.email_id);
        items.dedup_by_key(|i| i.email_id);

        let new_snap = Arc::new(Snapshot {
            items,
            total,
            uid_validity: 1,
        });

        let changed = match &prev {
            None => true,
            Some(p) => snapshot_changed(p, &new_snap),
        };

        self.snapshots.write().unwrap().insert(key, new_snap);
        Ok(changed)
    }

    /// 构造列表查询：`account_id = None` 时聚合全部账号（allReceive=1）。
    fn query(&self, key: FolderKey, email_id: u64, size: u32, time_sort: i32) -> EmailQuery {
        EmailQuery {
            kind: key.kind.kind(),
            account_id: key.account_id,
            time_sort,
            email_id,
            size,
            full: true,
            ..Default::default()
        }
    }

    /// 全量拉取某文件夹全部邮件（50 封一页，desc 游标分页），返回 `(列表, total)`。
    async fn fetch_all(&self, key: FolderKey) -> Result<(Vec<EmailItem>, u64), ApiError> {
        let mut all: Vec<EmailItem> = Vec::new();
        let mut cursor: u64 = 0;
        let mut total: u64 = 0;
        for _ in 0..200 {
            let resp = self.api.email_list(&self.query(key, cursor, 50, 0)).await?;
            total = resp.total;
            if resp.list.is_empty() {
                break;
            }
            let n = resp.list.len();
            cursor = resp.list.last().map(|i| i.email_id).unwrap_or(cursor);
            all.extend(resp.list);
            if n < 50 {
                break;
            }
        }
        all.sort_by_key(|i| i.email_id);
        Ok((all, total))
    }

    // ---------- 标志 ----------

    /// 是否已被当前进程标记为 `\Deleted`（尚未 EXPUNGE）。
    pub fn is_deleted(&self, id: u64) -> bool {
        self.local.lock().unwrap().deleted.contains(&id)
    }

    /// 是否已读。
    /// 注意：cloud-mail 写入已发送邮件（type=1）时未设置 unread，走列默认值 0（未读），
    /// 这里对客户端统一按已读处理；本地“强制未读”优先。
    pub fn is_seen(&self, item: &EmailItem) -> bool {
        let l = self.local.lock().unwrap();
        if l.unread.contains(&item.email_id) {
            return false;
        }
        item.kind == 1 || item.unread == 1
    }

    /// 计算 IMAP FLAGS。
    pub fn flags_for(&self, item: &EmailItem) -> Vec<String> {
        let l = self.local.lock().unwrap();
        let mut f = Vec::new();
        let seen = !l.unread.contains(&item.email_id) && (item.kind == 1 || item.unread == 1);
        if seen {
            f.push("\\Seen".to_string());
        }
        if item.is_star == 1 {
            f.push("\\Flagged".to_string());
        }
        if l.deleted.contains(&item.email_id) {
            f.push("\\Deleted".to_string());
        }
        if l.answered.contains(&item.email_id) {
            f.push("\\Answered".to_string());
        }
        f
    }

    /// 标记已读 / 未读。已读走 `/api/email/read`；未读仅本地覆盖。
    pub async fn set_seen(self: &Arc<Self>, ids: &[u64], seen: bool) -> Result<(), ApiError> {
        if seen {
            self.api.mark_read(ids).await?;
        }
        {
            let mut l = self.local.lock().unwrap();
            for id in ids {
                if seen {
                    l.unread.remove(id);
                } else {
                    l.unread.insert(*id);
                }
            }
            l.save(&self.cfg);
        }
        for id in ids {
            self.patch_item_any(*id, |it| it.unread = if seen { 1 } else { 0 });
        }
        self.signal();
        Ok(())
    }

    pub async fn set_answered(self: &Arc<Self>, ids: &[u64], answered: bool) {
        {
            let mut l = self.local.lock().unwrap();
            for id in ids {
                if answered {
                    l.answered.insert(*id);
                } else {
                    l.answered.remove(id);
                }
            }
            l.save(&self.cfg);
        }
        self.signal();
    }

    pub async fn set_flagged(self: &Arc<Self>, id: u64, flagged: bool) -> Result<(), ApiError> {
        if flagged {
            self.api.star_add(id).await?;
        } else {
            self.api.star_cancel(id).await?;
        }
        self.patch_item_any(id, |it| it.is_star = if flagged { 1 } else { 0 });
        self.signal();
        Ok(())
    }

    pub fn set_deleted(&self, ids: &[u64], deleted: bool) {
        let mut l = self.local.lock().unwrap();
        for id in ids {
            if deleted {
                l.deleted.insert(*id);
            } else {
                l.deleted.remove(id);
            }
        }
        drop(l);
        self.signal();
    }

    /// 从快照中移除邮件（用于 EXPUNGE 成功后）。
    pub fn remove_items(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let set: HashSet<u64> = ids.iter().copied().collect();
        {
            let mut l = self.local.lock().unwrap();
            for id in ids {
                l.deleted.remove(id);
            }
        }
        let mut map = self.snapshots.write().unwrap();
        for (_, snap) in map.iter_mut() {
            let removed = snap
                .items
                .iter()
                .filter(|i| set.contains(&i.email_id))
                .count();
            if removed == 0 {
                continue;
            }
            let mut s = (**snap).clone();
            s.items.retain(|i| !set.contains(&i.email_id));
            s.total = s.total.saturating_sub(removed as u64);
            *snap = Arc::new(s);
        }
    }

    fn patch_item_any(&self, id: u64, f: impl Fn(&mut EmailItem)) {
        let mut map = self.snapshots.write().unwrap();
        for (_, snap) in map.iter_mut() {
            if !snap.items.iter().any(|i| i.email_id == id) {
                continue;
            }
            let mut s = (**snap).clone();
            for it in s.items.iter_mut().filter(|i| i.email_id == id) {
                f(it);
            }
            *snap = Arc::new(s);
        }
    }

    // ---------- 渲染 / 附件 ----------

    /// 附件下载地址：`key` 已是完整 URL 则直接用；否则拼 r2Domain 或站点地址。
    pub async fn attachment_url(&self, key: &str) -> String {
        let key = key.trim().trim_start_matches('/');
        if key.starts_with("http://") || key.starts_with("https://") {
            return key.to_string();
        }
        let r2 = self.r2_domain.read().unwrap().clone();
        if let Some(d) = r2 {
            let d = d.trim_end_matches('/');
            if d.starts_with("http") {
                return format!("{}/{}", d, key);
            }
            return format!("https://{}/{}", d, key);
        }
        format!("{}/{}", self.cfg.base_url, key)
    }

    /// 轻量渲染（不下载附件内容）：用于 ENVELOPE / BODYSTRUCTURE / RFC822.SIZE 与头部。
    pub async fn render_meta(self: &Arc<Self>, item: &EmailItem) -> Arc<Rendered> {
        if let Some(r) = self.meta.lock().unwrap().get(&item.email_id).cloned() {
            return r;
        }
        let metas: Vec<AttMeta> = item
            .regular_attachments()
            .iter()
            .map(|a| AttMeta {
                filename: if a.filename.trim().is_empty() {
                    "attachment".to_string()
                } else {
                    a.filename.clone()
                },
                mime: a
                    .mime_type
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "application/octet-stream".to_string()),
                size: a.size.max(0) as usize,
            })
            .collect();
        let r = Arc::new(mime::render_meta(item, &metas, &self.cfg.bridge_domain));
        let mut cache = self.meta.lock().unwrap();
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(item.email_id, r.clone());
        r
    }

    /// 渲染（并缓存）整封邮件；附件会按需下载。
    pub async fn render(self: &Arc<Self>, item: &EmailItem) -> Arc<Rendered> {
        if let Some(r) = self.rendered.lock().unwrap().get(&item.email_id).cloned() {
            return r;
        }
        let mut atts: Vec<AttData> = Vec::new();
        for a in item.regular_attachments() {
            let url = self.attachment_url(&a.key).await;
            match self.api.download(&url).await {
                Ok((data, ctype)) => {
                    let mime = a
                        .mime_type
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or(ctype)
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    atts.push(AttData {
                        filename: if a.filename.trim().is_empty() {
                            "attachment".to_string()
                        } else {
                            a.filename.clone()
                        },
                        mime,
                        data,
                    });
                }
                Err(e) => warn!(
                    "下载附件失败 email={} key={} : {}",
                    item.email_id, a.key, e
                ),
            }
        }
        let r = Arc::new(mime::render(item, &atts, &self.cfg.bridge_domain));
        let mut cache = self.rendered.lock().unwrap();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(item.email_id, r.clone());
        r
    }

    // ---------- 发信 ----------

    /// 根据 In-Reply-To 查找被回复的邮件 id（用于 cloud-mail 的 reply 语义）。
    pub fn find_reply_target(&self, in_reply_to: &str) -> Option<u64> {
        let key = crate::util::normalize_msgid(in_reply_to);
        if key.is_empty() {
            return None;
        }
        let map = self.snapshots.read().unwrap();
        for snap in map.values() {
            // 从新到旧找
            if let Some(it) = snap
                .items
                .iter()
                .rev()
                .find(|i| i.msgid_keys().iter().any(|k| k == &key))
            {
                return Some(it.email_id);
            }
        }
        None
    }

    /// 调用 `/api/email/send` 发信，随后触发已缓存快照的刷新与通知。
    pub async fn send_mail(
        self: &Arc<Self>,
        payload: SendPayload,
    ) -> Result<Vec<EmailItem>, ApiError> {
        let res = self.api.send(&payload).await?;
        self.signal();
        let me = self.clone();
        tokio::spawn(async move {
            let keys: Vec<FolderKey> = me.snapshots.read().unwrap().keys().copied().collect();
            for key in keys {
                if let Err(e) = me.refresh_mailbox(key, false).await {
                    debug!("发信后刷新 {} 失败: {}", key.kind.name(), e);
                }
            }
            me.signal();
        });
        Ok(res)
    }

    // ---------- 通知 / 轮询 ----------

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.notify.subscribe()
    }

    /// 递增通知代次，唤醒 IDLE 中的会话。
    pub fn signal(&self) {
        self.notify.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// 启动后台轮询任务。
    /// 只轮询已经有快照（被 SELECT / STATUS 打开过）的文件夹，避免多邮箱时产生大量无谓请求。
    pub fn spawn_poller(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(me.cfg.poll_interval.max(Duration::from_secs(5)));
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv.tick().await; // 第一次 tick 立即返回，跳过
            let mut tick: u64 = 0;
            loop {
                iv.tick().await;
                tick += 1;
                let full = tick % 10 == 0;
                let keys: Vec<FolderKey> =
                    me.snapshots.read().unwrap().keys().copied().collect();
                for key in keys {
                    match me.refresh_mailbox(key, full).await {
                        Ok(true) => {
                            debug!("轮询发现 {} 有变化", key.kind.name());
                            me.signal();
                        }
                        Ok(false) => {}
                        Err(e) => warn!("轮询 {} 失败: {}", key.kind.name(), e),
                    }
                }
            }
        })
    }
}

/// 把邮件插入/更新到按 emailId 升序的列表。
fn upsert_item(items: &mut Vec<EmailItem>, item: EmailItem) {
    match items.binary_search_by_key(&item.email_id, |i| i.email_id) {
        Ok(idx) => items[idx] = item,
        Err(idx) => items.insert(idx, item),
    }
}

/// 比较两个快照是否有客户端可见的变化（数量或标志变化）。
fn snapshot_changed(a: &Snapshot, b: &Snapshot) -> bool {
    if a.items.len() != b.items.len() || a.total != b.total {
        return true;
    }
    for (x, y) in a.items.iter().zip(b.items.iter()) {
        if x.email_id != y.email_id || x.unread != y.unread || x.is_star != y.is_star {
            return true;
        }
    }
    false
}
