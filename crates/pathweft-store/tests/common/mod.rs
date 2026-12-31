#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pathweft_store::{Config, Store, server};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct TestServer {
    pub addr: SocketAddr,
    pub dir: PathBuf,
    pub store: Arc<Store>,
    shutdown: watch::Sender<bool>,
    handle: Option<tokio::task::JoinHandle<()>>,
    cleanup: bool,
}

impl TestServer {
    pub async fn start(builder: impl FnOnce(&mut Config), manual_start: Option<u64>) -> Self {
        let dir = unique_dir();
        Self::start_in(dir, builder, manual_start, true).await
    }

    pub async fn start_in(
        dir: PathBuf,
        builder: impl FnOnce(&mut Config),
        manual_start: Option<u64>,
        cleanup: bool,
    ) -> Self {
        let mut config = Config {
            data_dir: dir.clone(),
            min_free_bytes: 0,
            total_bytes: 100_000_000,
            bytes_per_hour: 1_000_000_000,
            per_address_bytes_per_hour: 1_000_000_000,
            max_connections: 256,
            max_connections_per_address: 256,
            header_time: Duration::from_secs(2),
            body_time: Duration::from_secs(5),
            idle_time: Duration::from_secs(2),
            sweep_interval: Duration::from_secs(3600),
            ..Default::default()
        };
        builder(&mut config);
        let store = match manual_start {
            Some(start) => Store::open_manual(config, start),
            None => Store::open(config),
        }
        .expect("open store");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let (tx, rx) = watch::channel(false);
        let task_store = Arc::clone(&store);
        let handle = tokio::spawn(async move {
            let _ = server::serve(listener, task_store, rx).await;
        });
        Self {
            addr,
            dir,
            store,
            shutdown: tx,
            handle: Some(handle),
            cleanup,
        }
    }

    pub async fn stop(mut self) {
        let _ = self.shutdown.send(true);
        if let Some(handle) = self.handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
        }
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn unique_dir() -> PathBuf {
    let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pw-store-test-{}-{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test dir");
    dir
}

pub fn test_id(n: u64) -> String {
    format!("{n:032x}")
}

pub fn test_token(n: u64) -> String {
    format!("{n:032x}")
}

pub fn delete_hash(token_hex: &str) -> String {
    let token = hex::decode(token_hex).expect("token hex");
    let mut hasher = Sha256::new();
    hasher.update(&token);
    hex::encode(hasher.finalize())
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

pub async fn connect(addr: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(addr).await.expect("connect");
    stream.set_nodelay(true).ok();
    stream
}

pub async fn request(addr: SocketAddr, raw: &[u8]) -> HttpResponse {
    let mut stream = connect(addr).await;
    stream.write_all(raw).await.expect("write request");
    read_response(&mut stream).await
}

pub async fn read_response(stream: &mut TcpStream) -> HttpResponse {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subslice(&buffer, b"\r\n\r\n") {
            break pos;
        }
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut temp))
            .await
            .expect("response timeout")
            .expect("read response");
        if n == 0 {
            panic!(
                "connection closed before headers: {:?}",
                String::from_utf8_lossy(&buffer)
            );
        }
        buffer.extend_from_slice(&temp[..n]);
        if buffer.len() > 128 * 1024 {
            panic!("response headers too large");
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("bad status line: {status_line}"));
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    if status == 204 || status == 304 {
        body.clear();
        return HttpResponse {
            status,
            headers,
            body,
        };
    }
    while body.len() < content_length {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut temp))
            .await
            .expect("body timeout")
            .expect("read body");
        if n == 0 {
            break;
        }
        body.extend_from_slice(&temp[..n]);
    }
    body.truncate(content_length);
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub async fn put(addr: SocketAddr, id: &str, token: &str, body: &[u8]) -> HttpResponse {
    let raw = format!(
        "PUT /v1/o/{id} HTTP/1.1\r\nHost: store\r\nContent-Length: {}\r\nX-Delete-Hash: {}\r\nConnection: close\r\n\r\n",
        body.len(),
        delete_hash(token)
    );
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    request(addr, &bytes).await
}

pub async fn put_headers(
    addr: SocketAddr,
    id: &str,
    hash: &str,
    extra: &str,
    body: &[u8],
) -> HttpResponse {
    let raw = format!(
        "PUT /v1/o/{id} HTTP/1.1\r\nHost: store\r\nContent-Length: {}\r\nX-Delete-Hash: {hash}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    request(addr, &bytes).await
}

pub async fn get(addr: SocketAddr, id: &str, range: Option<&str>) -> HttpResponse {
    let range_line = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
    let raw =
        format!("GET /v1/o/{id} HTTP/1.1\r\nHost: store\r\n{range_line}Connection: close\r\n\r\n");
    request(addr, raw.as_bytes()).await
}

pub async fn delete(addr: SocketAddr, id: &str, token: Option<&str>) -> HttpResponse {
    let token_line = token
        .map(|t| format!("X-Delete-Token: {t}\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "DELETE /v1/o/{id} HTTP/1.1\r\nHost: store\r\n{token_line}Connection: close\r\n\r\n"
    );
    request(addr, raw.as_bytes()).await
}

pub async fn health(addr: SocketAddr) -> HttpResponse {
    request(
        addr,
        b"GET /v1/health HTTP/1.1\r\nHost: store\r\nConnection: close\r\n\r\n",
    )
    .await
}
