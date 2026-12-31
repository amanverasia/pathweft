use super::relay_pool::Generation;
use super::{FRAME, url_policy::ApprovedRelay};
use anyhow::{Result, anyhow, bail, ensure};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Error as WsError, http::HeaderMap, protocol::WebSocketConfig},
};

pub(super) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
/// A relay refused the WebSocket handshake with a status that asks us to wait.
/// Only the status and a whole-second Retry-After are kept, never header text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeRefused {
    pub status: u16,
    pub retry_after: Option<u64>,
}
impl std::fmt::Display for HandshakeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "handshake http {}", self.status)
    }
}
impl std::error::Error for HandshakeRefused {}
fn handshake_error(e: WsError) -> anyhow::Error {
    let WsError::Http(response) = e else {
        return anyhow!("handshake");
    };
    let status = response.status().as_u16();
    if !matches!(status, 429 | 503) {
        // A test-support build names the status, still as a plain error: only
        // 429 and 503 are typed refusals. A normal build keeps the bare text.
        #[cfg(any(test, feature = "test-support"))]
        return anyhow!("handshake http {status}");
        #[cfg(not(any(test, feature = "test-support")))]
        return anyhow!("handshake");
    }
    HandshakeRefused {
        status,
        retry_after: retry_after(response.headers()),
    }
    .into()
}
/// Retry-After is either whole seconds or an HTTP date. Dates (and anything
/// else that is not a plain number) are ignored.
fn retry_after(headers: &HeaderMap) -> Option<u64> {
    let value = headers.get("retry-after")?.to_str().ok()?.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ConnectorMode {
    Direct,
    TorRequired,
}
/// Only this module can mint a handle for a completed, approved handshake.
pub struct Connection {
    socket: Socket,
    url: String,
    scope: [u8; 32],
    policy: Generation,
}
impl Connection {
    pub(super) fn into_parts(self) -> (Socket, String, [u8; 32], Generation) {
        (self.socket, self.url, self.scope, self.policy)
    }
}
pub trait RelayConnector {
    fn connect(
        &self,
        r: &ApprovedRelay,
        scope: [u8; 32],
        policy: Generation,
    ) -> impl Future<Output = Result<Connection>> + Send;
}
pub struct DirectConnector;
pub struct TorRequiredConnector;
impl RelayConnector for TorRequiredConnector {
    async fn connect(&self, _: &ApprovedRelay, _: [u8; 32], _: Generation) -> Result<Connection> {
        bail!("WaitingForTor")
    }
}
pub(super) async fn connect_pinned(addr: SocketAddr) -> Result<TcpStream> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|_| anyhow!("connect"))?;
    ensure!(tcp.peer_addr()? == addr, "peer");
    Ok(tcp)
}
async fn pinned(r: &ApprovedRelay) -> Result<TcpStream> {
    connect_pinned(r.resolve().await?).await
}
impl RelayConnector for DirectConnector {
    async fn connect(
        &self,
        r: &ApprovedRelay,
        scope: [u8; 32],
        policy: Generation,
    ) -> Result<Connection> {
        ensure!(
            policy.current() && policy.mode == ConnectorMode::Direct && policy.network == r.network,
            "policy"
        );
        timeout(Duration::from_secs(10), async {
            let _ = provider().install_default();
            let cfg = WebSocketConfig::default()
                .max_frame_size(Some(FRAME))
                .max_message_size(Some(FRAME));
            #[cfg(any(test, feature = "test-support"))]
            let handshake = r.handshake_url();
            #[cfg(not(any(test, feature = "test-support")))]
            let handshake = r.url.clone();
            let (socket, response) =
                client_async_tls_with_config(&handshake[..], pinned(r).await?, Some(cfg), None)
                    .await
                    .map_err(handshake_error)?;
            ensure!(
                !response.headers().contains_key("sec-websocket-extensions"),
                "extensions"
            );
            Ok(Connection {
                socket,
                url: r.url.clone(),
                scope,
                policy,
            })
        })
        .await?
    }
}
impl DirectConnector {
    /// Caller supplies trusted roots for HTTPS. Use HTTP/1.0 and require a
    /// length-delimited response. No redirects, content coding or chunking.
    pub async fn nip11(
        &self,
        r: &ApprovedRelay,
        roots: rustls::RootCertStore,
    ) -> Result<serde_json::Value> {
        timeout(Duration::from_secs(10), Self::fetch(r, roots)).await?
    }
    async fn fetch(r: &ApprovedRelay, roots: rustls::RootCertStore) -> Result<serde_json::Value> {
        use std::io::{Read, Write};
        let cfg = rustls::ClientConfig::builder_with_provider(provider().into())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut tls = rustls::ClientConnection::new(cfg.into(), r.host.clone().try_into()?)?;
        let mut tcp = pinned(r).await?;
        let (authority, path) = r
            .url
            .strip_prefix("wss://")
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| anyhow!("scheme"))?;
        write!(
            tls.writer(),
            "GET /{path} HTTP/1.0\r\nHost: {authority}\r\nAccept: application/nostr+json\r\nConnection: close\r\n\r\n"
        )?;
        let mut response = Vec::new();
        let mut buf = [0; 8192];
        loop {
            while tls.wants_write() {
                let mut out = Vec::new();
                tls.write_tls(&mut out)?;
                tcp.write_all(&out).await?;
            }
            let n = tcp.read(&mut buf).await?;
            ensure!(n > 0, "incomplete response");
            let mut input = &buf[..n];
            while !input.is_empty() {
                ensure!(tls.read_tls(&mut input)? > 0, "TLS");
                tls.process_new_packets().map_err(|_| anyhow!("TLS"))?;
                let mut plain = [0; 8192];
                while let Ok(n) = tls.reader().read(&mut plain) {
                    if n == 0 {
                        break;
                    }
                    response.extend_from_slice(&plain[..n]);
                    ensure!(response.len() <= FRAME + 8192, "metadata limit");
                }
            }
            if let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") {
                ensure!(end <= 8192, "headers");
                let mut lines = std::str::from_utf8(&response[..end])?.lines();
                ensure!(
                    lines.next().is_some_and(
                        |l| l.starts_with("HTTP/1.0 200 ") || l.starts_with("HTTP/1.1 200 ")
                    ),
                    "status"
                );
                let mut length = None;
                for line in lines {
                    let (k, v) = line.split_once(':').ok_or_else(|| anyhow!("header"))?;
                    match k.to_ascii_lowercase().as_str() {
                        "content-length" if length.is_none() => {
                            length = Some(v.trim().parse::<usize>()?)
                        }
                        "transfer-encoding" | "content-encoding" | "content-length" => {
                            bail!("encoding")
                        }
                        _ => {}
                    }
                }
                let len = length.ok_or_else(|| anyhow!("length"))?;
                let body = &response[end + 4..];
                ensure!(body.len() <= len && len <= FRAME, "length");
                if len == body.len() {
                    return super::relay_session::parse(body);
                }
            } else {
                ensure!(response.len() <= 8192, "headers");
            }
        }
    }
}

// Phase 1 deliberately selects ring for the Android build, without AWS-LC.
#[expect(deprecated, reason = "ring does not provide post-quantum algorithms")]
pub(super) fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// The relay TLS settings: ring provider, safe default versions, webpki roots.
pub(super) fn webpki_tls_config() -> Result<std::sync::Arc<rustls::ClientConfig>> {
    let _ = provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder_with_provider(provider().into())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(std::sync::Arc::new(cfg))
}
