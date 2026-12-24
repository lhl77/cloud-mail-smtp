//! 网络层公共设施：可切换 TLS 的缓冲连接、TLS 证书加载。

use std::io;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;

/// 统一的流抽象（明文 TCP 或 TLS 流）。
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

/// 带内部缓冲的连接。`read_line` 通过 `read_buf` 实现，具备取消安全性，
/// 可用于 `tokio::select!`（IMAP IDLE 场景）。
pub struct Conn {
    stream: Box<dyn AsyncStream>,
    buf: Vec<u8>,
    max_line: usize,
}

impl Conn {
    pub fn new(stream: Box<dyn AsyncStream>) -> Self {
        Conn {
            stream,
            buf: Vec::with_capacity(4096),
            max_line: 1024 * 1024,
        }
    }

    /// 读取一行（以 `\n` 结束，返回内容不含行尾 `\r\n`）。
    /// 连接关闭时返回 `Ok(None)`。
    pub async fn read_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
                // 去掉行尾 \n 与可选的 \r
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.buf.len() > self.max_line {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
            let n = self.stream.read_buf(&mut self.buf).await?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.buf);
                return Ok(Some(rest));
            }
        }
    }

    /// 读取恰好 `n` 字节（用于 IMAP literal / SMTP DATA）。
    pub async fn read_exact_n(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n.min(1 << 20));
        let take = n.min(self.buf.len());
        if take > 0 {
            out.extend(self.buf.drain(..take));
        }
        while out.len() < n {
            let before = out.len();
            out.resize(n, 0);
            let mut filled = before;
            while filled < n {
                let got = self.stream.read(&mut out[filled..]).await?;
                if got == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unexpected EOF while reading literal",
                    ));
                }
                filled += got;
            }
            break;
        }
        Ok(out)
    }

    pub async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.stream.write_all(data).await
    }

    /// 取出底层流（用于 STARTTLS 升级），缓冲区中若还有数据则丢弃。
    pub fn into_inner(self) -> Box<dyn AsyncStream> {
        self.stream
    }
}

/// 空流：STARTTLS 升级时临时占位（取出旧连接后、新连接就绪前使用）。
struct NullStream;

impl AsyncRead for NullStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for NullStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// 占位连接，仅在替换 Conn 时短暂使用。
pub fn null_conn() -> Conn {
    Conn::new(Box::new(NullStream))
}

/// 加载 PEM 证书与私钥，构造 rustls 服务端配置。
pub fn load_tls_config(
    cert_path: &str,
    key_path: &str,
) -> anyhow::Result<Arc<rustls::ServerConfig>> {
    use anyhow::{anyhow, Context};

    let cert_bytes = std::fs::read(cert_path)
        .with_context(|| format!("读取 TLS_CERT 失败: {}", cert_path))?;
    let key_bytes =
        std::fs::read(key_path).with_context(|| format!("读取 TLS_KEY 失败: {}", key_path))?;

    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_bytes.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .context("解析证书 PEM 失败")?;
    if certs.is_empty() {
        return Err(anyhow!("TLS_CERT 中没有找到证书"));
    }
    let key = rustls_pemfile::private_key(&mut key_bytes.as_slice())
        .context("解析私钥 PEM 失败")?
        .ok_or_else(|| anyhow!("TLS_KEY 中没有找到私钥"))?;

    // ring 作为密码学 provider；默讵 provider 标记为 deprecated（提示无抗量子算法），
    // 本程序仅供内网/自建桥接使用，暂不引入 aws-lc-rs 依赖。
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("初始化 TLS 协议版本失败")?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("证书与私钥不匹配")?;
    Ok(Arc::new(cfg))
}

pub fn tls_acceptor(cfg: Arc<rustls::ServerConfig>) -> TlsAcceptor {
    TlsAcceptor::from(cfg)
}
