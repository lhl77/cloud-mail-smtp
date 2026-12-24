//! cloud-mail-smtp：让 Thunderbird / Foxmail / Apple Mail 等邮件客户端通过 IMAP / SMTP
//! 使用部署在 Cloudflare Workers 上的 cloud-mail。
//!
//! 程序不做本地存储与队列：每个 IMAP/SMTP 请求都实时翻译为 cloud-mail 的 HTTP 接口，
//! 只在内存里缓存邮件快照，并把“本地标记未读”之类的少量状态保存到状态文件。

mod api;
mod config;
mod imap;
mod mime;
mod model;
mod net;
mod smtp;
mod store;
mod util;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::Config;
use crate::store::Store;

/// 监听类型。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Imap,
    Smtp,
}

fn main() {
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
    if let Err(e) = rt.block_on(run()) {
        error!("启动失败: {:#}", e);
        eprintln!("启动失败: {:#}", e);
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    let cfg = Config::from_env().map_err(|e| anyhow::anyhow!(e))?;

    info!("cloud-mail-smtp {} 启动", env!("CARGO_PKG_VERSION"));
    info!("cloud-mail 地址: {}", cfg.base_url);
    info!("桥接域名: {}", cfg.bridge_domain);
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

    let store = Store::new(cfg.clone());
    store.init().await?;
    info!("初始化完成，等待客户端连接");

    let _poller = store.spawn_poller();

    let mut handles = Vec::new();
    for (addr, kind, implicit) in targets {
        let store = store.clone();
        let tls = tls.clone();
        handles.push(tokio::spawn(async move {
            listen(addr, store, tls, kind, implicit).await;
        }));
    }

    // 等待退出信号
    tokio::signal::ctrl_c().await?;
    info!("收到退出信号，正在关闭……");
    for h in handles {
        h.abort();
    }
    Ok(())
}

/// 监听某个地址并循环 accept。`implicit` 为 true 时由监听层完成 TLS 握手。
async fn listen(
    addr: String,
    store: Arc<Store>,
    tls: Option<TlsAcceptor>,
    kind: Kind,
    implicit: bool,
) {
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            error!("监听 {} 失败: {}", addr, e);
            return;
        }
    };
    let label = match (kind, implicit) {
        (Kind::Imap, true) => "IMAP (TLS)",
        (Kind::Imap, false) => "IMAP (明文)",
        (Kind::Smtp, true) => "SMTP (TLS)",
        (Kind::Smtp, false) => "SMTP / Submission (明文 + 可选 STARTTLS)",
    };
    info!("已监听 {} [{}]", addr, label);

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
        let store = store.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            handle_conn(sock, peer, store, tls, kind, implicit).await;
        });
    }
}

async fn handle_conn(
    sock: TcpStream,
    peer: SocketAddr,
    store: Arc<Store>,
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
                Kind::Imap => imap::serve(Box::new(stream), store, tls, true).await,
                Kind::Smtp => smtp::serve(Box::new(stream), store, tls, true).await,
            },
            Err(e) => debug!("{} TLS 握手失败: {}", peer, e),
        }
    } else {
        match kind {
            Kind::Imap => imap::serve(Box::new(sock), store, tls, false).await,
            Kind::Smtp => smtp::serve(Box::new(sock), store, tls, false).await,
        }
    }
}
