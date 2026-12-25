//! 状态层：一个 cloud-mail 用户（登录账号）的邮箱账号、邮件快照缓存、
//! 轮询同步、会话内 `\Deleted` 标记与渲染缓存。
//!
//! 桥接不保存任何本地状态：所有标志以 cloud-mail 为准（已读、星标），
//! `\Deleted` 仅在当前进程内存中记录，`EXPUNGE` 时立即调 cloud-mail 删除。
//!
//! 文件夹（目录）映射由登录模式 `LoginMode` 决定：
//! - `LoginMode::Multi`（登录名 `user@example.com`）：
//!   - `INBOX` / `Sent`：全部邮箱聚合（cloud-mail `allReceive=1`）
//!   - `<邮箱地址>`：单个邮箱的收件（`accountId=<id>` + `allReceive=0`）
//!   - `Sent:<邮箱地址>`：单个邮箱的发件
//! - `LoginMode::Single("user@example.com")`（登录名 `user@example.com*`）：
//!   - 只暴露该邮箱的 `INBOX` / `Sent`

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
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
    /// IMAP 文件夹名（如 `INBOX`、`admin@example.com`、`Sent:admin@example.com`）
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

/// 一块日期区间拉取的结果：完整数据或继续二分的两个子区间。
enum RangeFetch {
    Items(Vec<EmailItem>),
    Split((String, String), (String, String)),
}

/// 日期区间右端点（代表“至今”）。
const FETCH_MAX_END: &str = "9999-12-31 23:59:59";
/// 区间内邮件数超过它就继续二分（约 3 页）。
const RANGE_SPLIT_MIN_ITEMS: u64 = 150;
/// 并行拉取的最大并发请求数。
/// 每个区间会发 count + 多页 select，并发过高会把 cloud-mail 的 D1 打满（code=500
/// Failed query），因此保守取 4，并加随机抖动错开峰值。
const FETCH_CONCURRENCY: usize = 4;

/// 根据区间起点生成 0~250ms 的确定性抖动，错开并发请求。
fn range_jitter(start: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    start.hash(&mut h);
    h.finish() % 250
}

fn fmt_dt(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 把日期闭区间 `[start, end]` 二分（秒级精度）；区间太小时返回 `None`。
fn split_date_range(start: &str, end: &str) -> Option<((String, String), (String, String))> {
    let s = NaiveDateTime::parse_from_str(start.trim(), "%Y-%m-%d %H:%M:%S").ok()?;
    let e = if end == FETCH_MAX_END {
        Utc::now().naive_utc()
    } else {
        NaiveDateTime::parse_from_str(end.trim(), "%Y-%m-%d %H:%M:%S").ok()?
    };
    let s_sec = Utc.from_utc_datetime(&s).timestamp();
    let e_sec = Utc.from_utc_datetime(&e).timestamp();
    if e_sec - s_sec < 600 {
        return None;
    }
    let mid = s_sec + (e_sec - s_sec) / 2;
    let mid_dt = DateTime::from_timestamp(mid, 0)?.naive_utc();
    let right_start = DateTime::from_timestamp(mid + 1, 0)?.naive_utc();
    Some((
        (start.to_string(), fmt_dt(mid_dt)),
        (fmt_dt(right_start), end.to_string()),
    ))
}

fn mark_partial(items: &mut [EmailItem]) {
    for it in items.iter_mut() {
        it.partial = true;
    }
}

/// 一个 cloud-mail 用户的共享状态（同一用户的多个连接复用同一份）。
pub struct Store {
    pub cfg: Config,
    pub api: Arc<ApiClient>,
    accounts: RwLock<Vec<Account>>,
    snapshots: RwLock<HashMap<FolderKey, Arc<Snapshot>>>,
    /// 会话内的 `\Deleted` 标记（不落盘，重启即失效）
    deleted: Mutex<HashSet<u64>>,
    /// 完整渲染缓存（含附件内容，用于 FETCH BODY[]）
    rendered: Mutex<HashMap<u64, Arc<Rendered>>>,
    /// 轻量渲染缓存（不含附件内容，用于 ENVELOPE/BODYSTRUCTURE/RFC822.SIZE）
    meta: Mutex<HashMap<u64, Arc<Rendered>>>,
    /// 完整邮件记录缓存（快照保存的是 `full=0` 摘要，渲染前按 emailId 补齐）
    full_items: Mutex<HashMap<u64, Arc<EmailItem>>>,
    notify: tokio::sync::watch::Sender<u64>,
    refresh_lock: tokio::sync::Mutex<()>,
    r2_domain: RwLock<Option<String>>,
    /// 客户端主动同步（NOOP/CHECK/SELECT/STATUS）的节流：同一文件夹 5 秒内最多拉一次
    sync_throttle: Mutex<HashMap<FolderKey, std::time::Instant>>,
}

impl Store {
    /// 创建用户的共享状态。`token` 由调用方通过 `/api/login` 拿到后用 `api.set_token()` 写入。
    pub fn new(cfg: Config, email: &str, password: &str) -> Arc<Self> {
        let api = ApiClient::new(&cfg.base_url, email, password);
        let r2_domain = cfg.r2_domain.clone();
        let (notify, _rx) = tokio::sync::watch::channel(0u64);
        Arc::new(Store {
            cfg,
            api,
            accounts: RwLock::new(Vec::new()),
            snapshots: RwLock::new(HashMap::new()),
            deleted: Mutex::new(HashSet::new()),
            rendered: Mutex::new(HashMap::new()),
            meta: Mutex::new(HashMap::new()),
            full_items: Mutex::new(HashMap::new()),
            notify,
            refresh_lock: tokio::sync::Mutex::new(()),
            r2_domain: RwLock::new(r2_domain),
            sync_throttle: Mutex::new(HashMap::new()),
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
                // 每个邮箱一个收件夹（`<地址>`）和一个发件夹（`Sent:<地址>`）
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
                        name: format!("Sent:{}", e),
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
    pub async fn ensure_snapshot(
        self: &Arc<Self>,
        key: FolderKey,
    ) -> Result<Arc<Snapshot>, ApiError> {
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

    /// 轻量探测文件夹邮件总数（只取 1 条，不建快照）。
    /// 用于 STATUS 在快照构建失败时兜底，至少能返回 MESSAGES。
    pub async fn probe_total(&self, key: FolderKey) -> Result<u64, ApiError> {
        let resp = self.api.email_list(&self.query(key, 0, 1, 0)).await?;
        Ok(resp.total)
    }

    /// 刷新某个文件夹的快照。返回是否有变化（新增/删除/标志变化）。
    pub async fn refresh_mailbox(
        self: &Arc<Self>,
        key: FolderKey,
        full: bool,
    ) -> Result<bool, ApiError> {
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
            for mut it in newest.list {
                it.partial = true;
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
                    for mut it in resp.list {
                        it.partial = true;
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

    /// 用 `GET /api/email/latest` 增量刷新收件类文件夹。
    ///
    /// `/api/email/list` 每次调用服务端都会做一次 `count(*)`（扫描整个文件夹的邮件行），
    /// 大文件夹轮询一次就是几千行读；而 `latest` 只查「比已知最大 emailId 更大」的新邮件，
    /// 无 count 扫描，静态时几乎零成本。
    /// 代价：不检测删除/标志变化（由轮询器每周期的完整 `refresh_mailbox` 核对负责）。
    pub async fn refresh_inbox_latest(
        self: &Arc<Self>,
        key: FolderKey,
    ) -> Result<bool, ApiError> {
        let _guard = self.refresh_lock.lock().await;
        let prev = match self.snapshot(key) {
            Some(s) => s,
            None => return Ok(false),
        };
        let mut items: Vec<EmailItem> = prev.items.clone();
        let mut cursor = items.last().map(|i| i.email_id).unwrap_or(0);
        let mut changed = false;
        for _ in 0..20 {
            let batch = self.api.email_latest(key.account_id, cursor).await?;
            let n = batch.len();
            if n == 0 {
                break;
            }
            cursor = batch
                .iter()
                .map(|i| i.email_id)
                .max()
                .unwrap_or(cursor);
            for mut it in batch {
                // latest 返回完整字段（同 full=1，含 content/attList）
                it.partial = false;
                if let Ok(idx) = items.binary_search_by_key(&it.email_id, |i| i.email_id) {
                    items[idx] = it;
                } else {
                    items.push(it);
                }
                changed = true;
            }
            if n < 50 {
                break;
            }
        }
        if !changed {
            return Ok(false);
        }
        items.sort_by_key(|i| i.email_id);
        items.dedup_by_key(|i| i.email_id);
        let total = items.len() as u64;
        let new_snap = Arc::new(Snapshot {
            items,
            total,
            uid_validity: prev.uid_validity,
        });
        self.snapshots.write().unwrap().insert(key, new_snap);
        Ok(true)
    }

    /// 客户端主动「同步」时（NOOP / CHECK / SELECT / STATUS）按需拉取最新邮件。
    ///
    /// 收件箱走 `GET /api/email/latest` 增量（无 count 扫表）；其它文件夹（Sent）
    /// 走 `email/list` 最新一页。同一文件夹 5 秒内最多触发一次（避免客户端刷 STATUS
    /// 时打爆云端）；失败只记日志、不阻塞命令。返回是否有变化。
    pub async fn sync_on_demand(self: &Arc<Self>, key: FolderKey) -> bool {
        // 还没快照：交给 ensure_snapshot 做首次全量拉取
        if self.snapshot(key).is_none() {
            return false;
        }
        {
            let mut g = self.sync_throttle.lock().unwrap();
            if let Some(t) = g.get(&key) {
                if t.elapsed() < Duration::from_secs(5) {
                    return false;
                }
            }
            g.insert(key, std::time::Instant::now());
        }
        let res = if key.kind == MailboxKind::Inbox {
            self.refresh_inbox_latest(key).await
        } else {
            self.refresh_mailbox(key, false).await
        };
        match res {
            Ok(changed) => {
                if changed {
                    self.signal();
                }
                changed
            }
            Err(e) => {
                warn!("客户端同步 {} 失败: {}", key.kind.name(), e);
                false
            }
        }
    }

    /// 构造列表查询（默认摘要 `full=0`，大幅降低云端 CPU 与响应体大小）。
    /// `account_id = None` 时聚合全部账号（allReceive=1）。
    fn query(&self, key: FolderKey, email_id: u64, size: u32, time_sort: i32) -> EmailQuery {
        EmailQuery {
            kind: key.kind.kind(),
            account_id: key.account_id,
            time_sort,
            email_id,
            size,
            full: false,
            ..Default::default()
        }
    }

    /// 按 emailId 取完整邮件记录（`full=1`）。
    /// 利用降序游标（`emailId < id+1` 的第一条）定位指定邮件；失败时回退摘要克隆。
    pub async fn full_item(&self, item: &EmailItem) -> Result<Arc<EmailItem>, ApiError> {
        if !item.partial {
            return Ok(Arc::new(item.clone()));
        }
        if let Some(it) = self.full_items.lock().unwrap().get(&item.email_id).cloned() {
            return Ok(it);
        }
        let kind = if item.kind == 1 {
            MailboxKind::Sent
        } else {
            MailboxKind::Inbox
        };
        let key = FolderKey {
            kind,
            account_id: None,
        };
        let mut q = self.query(key, item.email_id.saturating_add(1), 1, 0);
        q.full = true;
        // 关键：/email/list 每次调用服务端都会跑 count(*)。不加日期限制的话，
        // 每补齐一封邮件都要把整个文件夹的邮件行扫一遍（大文件夹 = 几千行读/封）。
        // 用该邮件的 create_time 作为 [起, 止] 区间，把 count 限定到同一秒内（1 行）。
        if !item.create_time.trim().is_empty() {
            q.start_date = Some(item.create_time.clone());
            q.end_date = Some(item.create_time.clone());
        }
        let resp = self.api.email_list(&q).await?;
        let found = resp.list.into_iter().find(|e| e.email_id == item.email_id);
        let full = match found {
            Some(mut it) => {
                it.partial = false;
                Arc::new(it)
            }
            None => {
                // 退化情况（并发删除/游标未命中）：用摘要数据渲染，至少不报错
                warn!(
                    "补齐邮件 {} 的完整记录失败（可能已被删除），改用摘要数据渲染",
                    item.email_id
                );
                return Ok(Arc::new(item.clone()));
            }
        };
        {
            // 避免无限增长：缓存过大时清空重建
            let mut c = self.full_items.lock().unwrap();
            if c.len() >= 3000 {
                c.clear();
            }
            c.insert(item.email_id, full.clone());
        }
        Ok(full)
    }

    /// 并发预取一批邮件的完整记录（IMAP FETCH 前调用，避免逐封串行请求）。
    pub async fn prefetch_full(self: &Arc<Self>, items: &[EmailItem]) {
        let sem = Arc::new(tokio::sync::Semaphore::new(8));
        let mut set = tokio::task::JoinSet::new();
        for it in items {
            if !it.partial {
                continue;
            }
            let me = self.clone();
            let it = it.clone();
            let sem = sem.clone();
            set.spawn(async move {
                let _permit = sem.acquire_owned().await;
                let _ = me.full_item(&it).await;
            });
        }
        while set.join_next().await.is_some() {}
    }

    /// 全量拉取某文件夹全部邮件（摘要），返回 `(列表, total)`。
    /// 大文件夹用“日期区间二分 + 并发”拉取（每行只拉自己区间内的页），
    /// 失败或数量核对不上时自动退回顺序分页。
    async fn fetch_all(self: &Arc<Self>, key: FolderKey) -> Result<(Vec<EmailItem>, u64), ApiError> {
        match self.fetch_all_parallel(key).await {
            Ok(v) => Ok(v),
            Err(e) => {
                warn!("并行分页拉取失败（{}），退回顺序分页", e);
                self.fetch_all_seq(key).await
            }
        }
    }

    /// 顺序分页（兼容/回退用）。
    async fn fetch_all_seq(&self, key: FolderKey) -> Result<(Vec<EmailItem>, u64), ApiError> {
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
            for mut it in resp.list {
                it.partial = true;
                all.push(it);
            }
            if n < 50 {
                break;
            }
        }
        all.sort_by_key(|i| i.email_id);
        Ok((all, total))
    }

    /// 日期区间二分 + 并发拉取。
    async fn fetch_all_parallel(
        self: &Arc<Self>,
        key: FolderKey,
    ) -> Result<(Vec<EmailItem>, u64), ApiError> {
        // 第一页拿到 total（顺带也能拿到最新 50 封，直接复用）
        let first = self.api.email_list(&self.query(key, 0, 50, 0)).await?;
        let total = first.total;
        let mut items: Vec<EmailItem> = first.list;
        if total <= items.len() as u64 {
            mark_partial(&mut items);
            items.sort_by_key(|i| i.email_id);
            return Ok((items, total));
        }

        // 取最旧一封的时间作为区间起点
        let oldest = self.api.email_list(&self.query(key, 0, 1, 1)).await?;
        let start_time = oldest
            .list
            .first()
            .map(|e| e.create_time.clone())
            .filter(|s| !s.trim().is_empty());
        let start_time = match start_time {
            Some(s) => s,
            None => return Err(ApiError::new(500, "无法确定最旧邮件时间")),
        };

        let sem = Arc::new(tokio::sync::Semaphore::new(FETCH_CONCURRENCY));
        let mut set: tokio::task::JoinSet<Result<RangeFetch, ApiError>> = tokio::task::JoinSet::new();
        {
            let me = self.clone();
            let sem = sem.clone();
            let start = start_time.clone();
            let end = FETCH_MAX_END.to_string();
            set.spawn(async move {
                let _permit = sem.acquire_owned().await;
                tokio::time::sleep(Duration::from_millis(range_jitter(&start))).await;
                me.fetch_range(key, start, end).await
            });
        }
        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(RangeFetch::Items(v))) => items.extend(v),
                Ok(Ok(RangeFetch::Split(left, right))) => {
                    for (s, e) in [left, right] {
                        let me = self.clone();
                        let sem = sem.clone();
                        set.spawn(async move {
                            let _permit = sem.acquire_owned().await;
                            tokio::time::sleep(Duration::from_millis(range_jitter(&s))).await;
                            me.fetch_range(key, s, e).await
                        });
                    }
                }
                Ok(Err(e)) => {
                    set.abort_all();
                    return Err(e);
                }
                Err(_) => {
                    set.abort_all();
                    return Err(ApiError::new(500, "分页任务异常"));
                }
            }
        }

        mark_partial(&mut items);
        items.sort_by_key(|i| i.email_id);
        items.dedup_by_key(|i| i.email_id);
        if items.len() as u64 != total {
            return Err(ApiError::new(
                500,
                format!("并行分页数量不一致（{} / total {}）", items.len(), total),
            ));
        }
        Ok((items, total))
    }

    /// 拉取指定日期闭区间 `[start, end]` 内的全部邮件；
    /// 数量超过阈值时返回两个更小的子区间（由调用方继续并发）。
    async fn fetch_range(
        self: &Arc<Self>,
        key: FolderKey,
        start: String,
        end: String,
    ) -> Result<RangeFetch, ApiError> {
        let mut q = self.query(key, 0, 50, 0);
        q.start_date = Some(start.clone());
        q.end_date = Some(end.clone());
        let first = self.api.email_list(&q).await?;
        let total = first.total;
        if total > RANGE_SPLIT_MIN_ITEMS {
            if let Some((left, right)) = split_date_range(&start, &end) {
                return Ok(RangeFetch::Split(left, right));
            }
        }
        let mut items = first.list;
        let mut pages = 1;
        while (items.len() as u64) < total && pages < 200 {
            let cursor = items.last().map(|i| i.email_id).unwrap_or(0);
            if cursor == 0 {
                break;
            }
            let mut q2 = q.clone();
            q2.email_id = cursor;
            let resp = self.api.email_list(&q2).await?;
            let n = resp.list.len();
            if n == 0 {
                break;
            }
            items.extend(resp.list);
            pages += 1;
            if n < 50 {
                break;
            }
        }
        if items.len() as u64 != total {
            return Err(ApiError::new(
                500,
                format!(
                    "区间 {} ~ {} 数量不一致（{} / total {}）",
                    start,
                    end,
                    items.len(),
                    total
                ),
            ));
        }
        Ok(RangeFetch::Items(items))
    }

    // ---------- 标志 ----------

    /// 是否已被当前进程标记为 `\Deleted`（尚未 EXPUNGE）。
    pub fn is_deleted(&self, id: u64) -> bool {
        self.deleted.lock().unwrap().contains(&id)
    }

    /// 是否已读。
    /// 注意：cloud-mail 写入已发送邮件（type=1）时未设置 unread，走列默认值 0（未读），
    /// 这里对客户端统一按已读处理。
    pub fn is_seen(&self, item: &EmailItem) -> bool {
        item.kind == 1 || item.unread == 1
    }

    /// 计算 IMAP FLAGS。只包含 cloud-mail 真实能表达的状态：
    /// `\Seen`（unread）与 `\Flagged`（星标），加上会话内的 `\Deleted`。
    pub fn flags_for(&self, item: &EmailItem) -> Vec<String> {
        let mut f = Vec::new();
        if self.is_seen(item) {
            f.push("\\Seen".to_string());
        }
        if item.is_star == 1 {
            f.push("\\Flagged".to_string());
        }
        if self.is_deleted(item.email_id) {
            f.push("\\Deleted".to_string());
        }
        f
    }

    /// 标记已读（`/api/email/read`）。cloud-mail 没有“标记未读”接口，
    /// 调用方负责在收到清除 `\Seen` 的请求时直接回 NO。
    pub async fn set_seen(self: &Arc<Self>, ids: &[u64]) -> Result<(), ApiError> {
        self.api.mark_read(ids).await?;
        for id in ids {
            self.patch_item_any(*id, |it| it.unread = 1);
        }
        self.signal();
        Ok(())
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
        {
            let mut d = self.deleted.lock().unwrap();
            for id in ids {
                if deleted {
                    d.insert(*id);
                } else {
                    d.remove(id);
                }
            }
        }
        self.signal();
    }

    /// 从快照中移除邮件（用于 EXPUNGE 成功后）。
    pub fn remove_items(&self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        let set: HashSet<u64> = ids.iter().copied().collect();
        {
            let mut d = self.deleted.lock().unwrap();
            for id in ids {
                d.remove(id);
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
    ///
    /// 只有**完整记录**（`!item.partial`，含 text/content）的渲染结果才能读写缓存：
    /// 列表摘要（`full=0`）没有正文，`content` 为空，渲染出来的头部是 `text/plain`、
    /// BODYSTRUCTURE 是单文本分区、RFC822.SIZE 偏小。若把这种残缺结果缓存下来，
    /// 之后即使补齐了完整记录也会命中错误缓存——客户端（如 Geary）拿到的
    /// `RFC822.HEADER` 与 `BODY[TEXT]` 不一致，HTML 邮件会整段显示成原始 MIME。
    pub async fn render_meta(self: &Arc<Self>, item: &EmailItem) -> Arc<Rendered> {
        if !item.partial {
            if let Some(r) = self.meta.lock().unwrap().get(&item.email_id).cloned() {
                return r;
            }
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
        if !item.partial {
            let mut cache = self.meta.lock().unwrap();
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(item.email_id, r.clone());
        }
        r
    }

    /// 渲染（并缓存）整封邮件；附件会按需下载。
    ///
    /// 传入摘要记录（`item.partial`）时先尝试补齐完整记录；补齐失败也绝不写缓存，
    /// 避免残缺报文（无正文/无附件）被永久固定下来。
    pub async fn render(self: &Arc<Self>, item: &EmailItem) -> Arc<Rendered> {
        if let Some(r) = self.rendered.lock().unwrap().get(&item.email_id).cloned() {
            return r;
        }
        let full: Option<Arc<EmailItem>> = if item.partial {
            self.full_item(item).await.ok().filter(|f| !f.partial)
        } else {
            None
        };
        let item: &EmailItem = full.as_deref().unwrap_or(item);
        let cacheable = !item.partial;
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
        if cacheable {
            let mut cache = self.rendered.lock().unwrap();
            if cache.len() >= 256 {
                cache.clear();
            }
            cache.insert(item.email_id, r.clone());
        }
        r
    }

    // ---------- 发信 ----------

    /// 根据 In-Reply-To 查找被回复的邮件 id（用于 cloud-mail 的 reply 语义）。
    pub fn find_reply_target(&self, in_reply_to: &str) -> Option<u64> {
        let key = crate::util::normalize_msgid(in_reply_to);
        if key.is_empty() {
            return None;
        }
        {
            let map = self.snapshots.read().unwrap();
            for snap in map.values() {
                // 从新到旧找（快照是摘要，通常没有 messageId，仅能匹配合成 key）
                if let Some(it) = snap
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.msgid_keys().iter().any(|k| k == &key))
                {
                    return Some(it.email_id);
                }
            }
        }
        // 已补齐的完整记录里找（用户看过原邮件后其 messageId 已在缓存中）
        let cache = self.full_items.lock().unwrap();
        cache
            .values()
            .find(|i| i.msgid_keys().iter().any(|k| k == &key))
            .map(|i| i.email_id)
    }

    /// 调用 `/api/email/send` 发信，随后触发已缓存快照的刷新与通知。
    /// 云端临时故障（5xx / 1102 / 网络错误）时最多重试 2 次；重试前先确认上一次是否其实已成功
    /// （按「主题 + 收件人 + 发信后新出现的已发送记录」判定），避免重复投递。
    pub async fn send_mail(
        self: &Arc<Self>,
        payload: SendPayload,
    ) -> Result<Vec<EmailItem>, ApiError> {
        let before_id = self.latest_sent_id().await.unwrap_or(0);
        let mut last_err: Option<ApiError> = None;
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(600 * attempt as u64)).await;
                if let Some(found) = self.find_sent_match(&payload, before_id).await {
                    warn!(
                        "发信接口上次调用疑似已成功（emailId={}），不重复发送",
                        found.email_id
                    );
                    self.after_send_notify();
                    return Ok(vec![found]);
                }
            }
            match self.api.send(&payload).await {
                Ok(res) => {
                    self.after_send_notify();
                    return Ok(res);
                }
                Err(e) if e.transient() && attempt < 2 => {
                    warn!(
                        "发信临时失败（第 {} 次，准备重试）: {}",
                        attempt + 1,
                        e
                    );
                    last_err = Some(e);
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| ApiError::new(500, "发信失败")))
    }

    /// 发信成功后的通知与缓存刷新。
    fn after_send_notify(self: &Arc<Self>) {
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
    }

    /// 当前最新的已发送邮件 emailId（用于重试去重基准）；失败返回 None。
    async fn latest_sent_id(&self) -> Option<u64> {
        let key = FolderKey {
            kind: MailboxKind::Sent,
            account_id: None,
        };
        let mut q = self.query(key, 0, 1, 0);
        // 只关心最近的发信：限定日期区间，避免 /email/list 的 count(*) 扫整个发件箱
        q.start_date = Some(fmt_dt(
            (Utc::now() - chrono::Duration::hours(1)).naive_utc(),
        ));
        let resp = self.api.email_list(&q).await.ok()?;
        resp.list.first().map(|e| e.email_id)
    }

    /// 在 `before_id` 之后新出现的已发送记录里查找与本次发信匹配的那封（用于判断上次是否已成功）。
    async fn find_sent_match(&self, payload: &SendPayload, before_id: u64) -> Option<EmailItem> {
        let key = FolderKey {
            kind: MailboxKind::Sent,
            account_id: None,
        };
        let mut q = self.query(key, 0, 5, 0);
        q.start_date = Some(fmt_dt(
            (Utc::now() - chrono::Duration::hours(1)).naive_utc(),
        ));
        let resp = self.api.email_list(&q).await.ok()?;
        let now = Utc::now();
        let want_subject = payload.subject.trim();
        let tos: Vec<String> = payload
            .receive_email
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        for e in resp.list.into_iter().take(5) {
            if e.email_id <= before_id {
                continue;
            }
            if e.subject.trim() != want_subject {
                continue;
            }
            // 最近 10 分钟内
            if let Some(t) = crate::util::parse_create_time(&e.create_time) {
                if (now - t).num_seconds() > 600 {
                    continue;
                }
            }
            let rcpts: Vec<String> = crate::model::parse_addr_json(e.recipient.as_ref())
                .into_iter()
                .map(|a| a.address.trim().to_ascii_lowercase())
                .collect();
            if tos.iter().any(|t| rcpts.iter().any(|r| r == t)) {
                return Some(e);
            }
        }
        None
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
            // 每个文件夹最近一次全量拉取的时间（用于 FULL_SYNC_INTERVAL 的整表同步）。
            // 首次见到某个文件夹时视为刚全量过（快照本来就是 ensure_snapshot 全量拉的）。
            let mut last_full: HashMap<FolderKey, tokio::time::Instant> = HashMap::new();
            loop {
                iv.tick().await;
                tick += 1;
                // 每 10 个周期做一次「完整核对」：拉最新一页（含 count）检测删除与最近 50 封的
                // 标志变化；小文件夹（<=200 封）顺便全量重拉。中间周期走便宜的增量接口。
                let reconcile = tick % 10 == 0;
                let keys: Vec<FolderKey> =
                    me.snapshots.read().unwrap().keys().copied().collect();
                let mut errs = 0u32;
                for key in keys {
                    let small = me
                        .snapshot(key)
                        .map(|s| s.items.len() <= 200)
                        .unwrap_or(true);
                    let now = tokio::time::Instant::now();
                    let daily_due = me.cfg.full_sync_interval > Duration::ZERO
                        && match last_full.get(&key) {
                            Some(t) => now.duration_since(*t) >= me.cfg.full_sync_interval,
                            None => false,
                        };
                    if !last_full.contains_key(&key) {
                        last_full.insert(key, now);
                    }
                    // FULL_SYNC_INTERVAL（默认 24h）到期：大文件夹也整表重拉，
                    // 保证与 cloud-mail 完全一致（网页端删除/旧邮件标志变化都能同步回来）。
                    let key_full = (reconcile && small) || daily_due;
                    // 发件文件夹没有增量接口（/email/latest 只支持收件），且变化少
                    // （自己发信后另有主动刷新）：每 5 个周期查一次即可。
                    if key.kind == MailboxKind::Sent && !key_full && !reconcile && tick % 5 != 0 {
                        continue;
                    }
                    let res = if key.kind == MailboxKind::Inbox && !key_full && !reconcile {
                        // 收件：`/email/latest` 增量（无 count 全表扫描）
                        me.refresh_inbox_latest(key).await
                    } else {
                        me.refresh_mailbox(key, key_full).await
                    };
                    match res {
                        Ok(changed) => {
                            if key_full {
                                last_full.insert(key, tokio::time::Instant::now());
                                if daily_due {
                                    info!("{} 每日全量同步完成", key.kind.name());
                                }
                            }
                            if changed {
                                debug!("轮询发现 {} 有变化", key.kind.name());
                                me.signal();
                            }
                        }
                        Err(e) => {
                            warn!("轮询 {} 失败: {}", key.kind.name(), e);
                            errs += 1;
                        }
                    }
                }
                // 云端临时故障（如 Cloudflare 1102/503）时退避，避免持续打扰云端
                if errs > 0 {
                    let secs = (30u64 * 2u64.pow(errs.min(4))).min(300);
                    warn!("本轮轮询 {} 个失败，{} 秒后重试", errs, secs);
                    tokio::time::sleep(Duration::from_secs(secs)).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_range_split() {
        let (left, right) =
            split_date_range("2026-01-01 00:00:00", "2026-12-31 23:59:59").unwrap();
        assert_eq!(left.0, "2026-01-01 00:00:00");
        assert_eq!(right.1, "2026-12-31 23:59:59");
        assert!(left.1 < right.0, "左右区间不能重叠：{} vs {}", left.1, right.0);
        // 太小的区间不可再分
        assert!(split_date_range("2026-01-01 00:00:00", "2026-01-01 00:05:00").is_none());
    }
}
