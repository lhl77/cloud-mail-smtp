//! cloud-mail-smtp：让 Thunderbird / Foxmail / Apple Mail 等邮件客户端通过 IMAP / SMTP
//! 使用部署在 Cloudflare Workers 上的 cloud-mail。
//!
//! 程序完全无状态：每个 IMAP/SMTP 请求都实时翻译为 cloud-mail 的 HTTP 接口，
//! 只在内存里缓存邮件快照（不写任何本地文件；会话内 `\Deleted` 重启即失效）。

mod api;
mod config;
mod imap;
mod mime;
mod model;
mod net;
mod registry;
mod smtp;
mod store;
mod util;

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::registry::Registry;

/// 监听类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Imap,
    Smtp,
}

/// 监听标签（用于启动日志）。
fn listener_label(kind: Kind, implicit: bool) -> &'static str {
    match (kind, implicit) {
        (Kind::Imap, true) => "IMAP (TLS)",
        (Kind::Imap, false) => "IMAP (明文)",
        (Kind::Smtp, true) => "SMTP (TLS)",
        (Kind::Smtp, false) => "SMTP / Submission (明文 + 可选 STARTTLS)",
    }
}

/// 终端日志时间：本地时间 `HH:MM:SS`（不用 RFC3339 的完整 UTC 时间戳，更短更易读）。
struct LocalTime;

impl FormatTime for LocalTime {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        write!(w, "{}", chrono::Local::now().format("%H:%M:%S"))
    }
}

fn print_help() {
    println!(
        "cloud-mail-smtp {} — cloud-mail 的 IMAP/SMTP 桥接程序\n\
用法:\n  \
  cloud-mail-smtp [选项] [配置文件]\n\n\
选项:\n  \
  -c, --config <FILE>   指定配置文件（默认必须存在当前目录下的 config.env）\n  \
  --no-config           不读取任何配置文件，仅使用环境变量\n  \
  -V, --version         显示版本\n  \
  -h, --help            显示本帮助\n\n\
配置通过环境变量提供，字段见 config.env.example；\
配置文件的优先级低于已存在的环境变量。\n\
默认行为：找不到 ./config.env 则报错退出；端口被占用 / 无法监听也直接报错退出。",
        env!("CARGO_PKG_VERSION")
    );
}

/// 读取 `KEY=VALUE` 形式的环境文件，只设置尚未存在的环境变量（环境变量优先）。
/// 支持 `#` 注释、空行、`export ` 前缀与引号包裹。
fn load_env_file(path: &Path) -> anyhow::Result<usize> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("读取 {} 失败: {}", path.display(), e))?;
    let mut applied = 0usize;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim();
        if val.len() >= 2 {
            let b = val.as_bytes();
            if (b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'') {
                val = &val[1..val.len() - 1];
            }
        }
        // 已存在的环境变量优先
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, val);
            applied += 1;
        }
    }
    Ok(applied)
}

fn main() {
    // 命令行参数：-h/--help、-V/--version、-c/--config <FILE>、或直接传配置文件路径
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config_arg: Option<String> = None;
    let mut no_config = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-V" | "--version" => {
                println!("cloud-mail-smtp {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--no-config" => {
                no_config = true;
            }
            "-c" | "--config" => {
                i += 1;
                match args.get(i) {
                    Some(p) => config_arg = Some(p.clone()),
                    None => {
                        eprintln!("错误：--config 需要一个文件路径");
                        std::process::exit(2);
                    }
                }
            }
            other => {
                if config_arg.is_none() && !other.starts_with('-') && Path::new(other).is_file() {
                    config_arg = Some(other.to_string());
                } else {
                    eprintln!("未知参数: {}\n使用 --help 查看用法", other);
                    std::process::exit(2);
                }
            }
        }
        i += 1;
    }

    // 配置文件：--no-config 则跳过；显式指定 / 默认 ./config.env 均必须存在
    let env_file: Option<PathBuf> = if no_config {
        None
    } else {
        match config_arg {
            Some(p) => Some(PathBuf::from(p)),
            None => {
                let p = PathBuf::from("config.env");
                if !p.is_file() {
                    eprintln!(
                        "错误：未找到配置文件 {}。\n\
                         请将 config.env 放到当前目录，或用 -c <文件> 指定；\n\
                         若希望只使用环境变量，请加 --no-config。",
                        p.display()
                    );
                    std::process::exit(1);
                }
                Some(p)
            }
        }
    };
    if let Some(p) = &env_file {
        if let Err(e) = load_env_file(p) {
            eprintln!("加载配置文件失败: {:#}", e);
            std::process::exit(1);
        }
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("创建 tokio 运行时失败: {}", e);
            std::process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run(env_file)) {
        // 日志已初始化时由 error! 输出（带时间/级别）；这里不再重复打印
        error!("启动失败: {:#}", e);
        std::process::exit(1);
    }
}

async fn run(env_file: Option<PathBuf>) -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // 终端显示：本地时间 HH:MM:SS + 级别 + 消息，无 emoji；
    // 仅在真正的交互式终端输出颜色（重定向 / docker logs / systemd 时为纯文本）。
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(std::io::stdout().is_terminal())
        .with_timer(LocalTime)
        .init();

    if let Some(p) = &env_file {
        info!("已加载配置文件 {}", p.display());
    }

    let cfg = Config::from_env().map_err(|e| anyhow::anyhow!(e))?;

    info!("cloud-mail-smtp {} 启动", env!("CARGO_PKG_VERSION"));
    info!("站点: {}", cfg.base_url);
    info!(
        "域名: bridge={} imap={} smtp={}",
        cfg.bridge_domain, cfg.imap_domain, cfg.smtp_domain
    );
    match &cfg.tls {
        Some(_) => info!("TLS: 已配置证书"),
        None => warn!(
            "TLS: 未配置 TLS_CERT / TLS_KEY，所有监听均为明文（仅适合本机或上游 TLS 终止）"
        ),
    }

    let tls: Option<TlsAcceptor> = match &cfg.tls {
        Some(p) => {
            let server_cfg = net::load_tls_config(&p.cert, &p.key)?;
            Some(net::tls_acceptor(server_cfg))
        }
        None => None,
    };

    // 监听计划：隐式 TLS 监听只在配置了证书时启用
    let mut targets: Vec<(String, Kind, bool)> = Vec::new();
    if let Some(a) = &cfg.imap_addr {
        targets.push((a.clone(), Kind::Imap, tls.is_some()));
    }
    if let Some(a) = &cfg.imap_plain_addr {
        targets.push((a.clone(), Kind::Imap, false));
    }
    if let Some(a) = &cfg.smtp_addr {
        targets.push((a.clone(), Kind::Smtp, tls.is_some()));
    }
    if let Some(a) = &cfg.smtp_plain_addr {
        targets.push((a.clone(), Kind::Smtp, false));
    }
    if let Some(a) = &cfg.submission_addr {
        targets.push((a.clone(), Kind::Smtp, false));
    }

    // 先完成全部监听绑定：任一端口无法绑定（被占用、无权限…）就直接报错退出，
    // 不带着“部分监听”继续运行。
    let mut bound: Vec<(TcpListener, String, Kind, bool)> = Vec::new();
    for (addr, kind, implicit) in targets {
        let listener = TcpListener::bind(&addr).await.map_err(|e| {
            anyhow::anyhow!(
                "监听 {} 失败: {}（端口可能已被占用；请释放端口、修改对应 *_ADDR，或将其置空禁用）",
                addr,
                e
            )
        })?;
        bound.push((listener, addr, kind, implicit));
    }

    let registry = Registry::new(cfg.clone());

    let mut handles = Vec::new();
    for (listener, addr, kind, implicit) in bound {
        info!("监听: {} [{}]", addr, listener_label(kind, implicit));
        let registry = registry.clone();
        let tls = tls.clone();
        handles.push(tokio::spawn(async move {
            serve_listener(listener, addr, registry, tls, kind, implicit).await;
        }));
    }
    info!("启动完成，等待客户端连接（登录请使用 cloud-mail 账号邮箱与密码）");

    // 等待退出信号
    tokio::signal::ctrl_c().await?;
    info!("收到退出信号，正在关闭……");
    for h in handles {
        h.abort();
    }
    Ok(())
}

/// 循环 accept 一个已绑定的监听。`implicit` 为 true 时由监听层完成 TLS 握手。
async fn serve_listener(
    listener: TcpListener,
    addr: String,
    registry: Arc<Registry>,
    tls: Option<TlsAcceptor>,
    kind: Kind,
    implicit: bool,
) {
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                warn!("accept {} 失败: {}", addr, e);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = sock.set_nodelay(true);
        let registry = registry.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            handle_conn(sock, peer, registry, tls, kind, implicit).await;
        });
    }
}

async fn handle_conn(
    sock: TcpStream,
    peer: SocketAddr,
    registry: Arc<Registry>,
    tls: Option<TlsAcceptor>,
    kind: Kind,
    implicit: bool,
) {
    debug!("新连接 {}", peer);
    if implicit {
        let acceptor = match tls.clone() {
            Some(a) => a,
            None => {
                error!("监听要求 TLS 但未加载证书");
                return;
            }
        };
        match acceptor.accept(sock).await {
            Ok(stream) => match kind {
                Kind::Imap => imap::serve(Box::new(stream), registry, tls, true).await,
                Kind::Smtp => smtp::serve(Box::new(stream), registry, tls, true).await,
            },
            Err(e) => debug!("{} TLS 握手失败: {}", peer, e),
        }
    } else {
        match kind {
            Kind::Imap => imap::serve(Box::new(sock), registry, tls, false).await,
            Kind::Smtp => smtp::serve(Box::new(sock), registry, tls, false).await,
        }
    }
}
