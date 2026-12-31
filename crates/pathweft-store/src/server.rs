//! HTTP/1.1 server: hyper 1, one request per connection, strict limits and no access log.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap,
    HeaderName, HeaderValue, RANGE, TRANSFER_ENCODING,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use crate::config::Config;
use crate::store::{
    DeleteResult, HEADER_LEN, OBJECT_MAX_BYTES, RequestKind, ReserveError, Store, decode_header,
    hash_delete_token, valid_id,
};

type ResBody = Full<Bytes>;

const RAW_503: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
const UNPARSED_ADDRESS_KEY: &str = "invalid-address";

struct ServerCtx {
    store: Arc<Store>,
    config: Config,
    address_header: HeaderName,
    conn_per_addr: Mutex<HashMap<String, usize>>,
}

impl ServerCtx {
    fn acquire_addr_conn(self: &Arc<Self>, address: &str) -> Option<AddrConnGuard> {
        let mut map = self.conn_per_addr.lock().ok()?;
        let count = map.get(address).copied().unwrap_or(0);
        if count >= self.config.max_connections_per_address {
            return None;
        }
        map.insert(address.to_string(), count + 1);
        Some(AddrConnGuard {
            ctx: Arc::clone(self),
            address: address.to_string(),
        })
    }
}

struct AddrConnGuard {
    ctx: Arc<ServerCtx>,
    address: String,
}

impl Drop for AddrConnGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.ctx.conn_per_addr.lock()
            && let Some(count) = map.get_mut(&self.address)
        {
            if *count <= 1 {
                map.remove(&self.address);
            } else {
                *count -= 1;
            }
        }
    }
}

struct TempGuard {
    path: Option<PathBuf>,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn log_error(message: &str) {
    eprintln!("pathweft-store: error: {message}");
}

fn empty(status: StatusCode) -> Response<ResBody> {
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = status;
    response
}

fn insert_header(response: &mut Response<ResBody>, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        response.headers_mut().insert(name, value);
    }
}

pub fn address_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.to_string();
            }
            let s = v6.segments();
            format!("{}/64", Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
    }
}

pub fn resolve_address(peer: SocketAddr, headers: &HeaderMap, header_name: &HeaderName) -> String {
    if peer.ip().is_loopback()
        && let Some(value) = headers.get(header_name)
    {
        let Ok(text) = value.to_str() else {
            return UNPARSED_ADDRESS_KEY.to_string();
        };
        let first = text.split(',').next().unwrap_or("").trim();
        return match first.parse::<IpAddr>() {
            Ok(ip) => address_key(ip),
            Err(_) => UNPARSED_ADDRESS_KEY.to_string(),
        };
    }
    address_key(peer.ip())
}

/// Parse a single HTTP byte range. `None` means invalid or unsatisfiable.
pub fn parse_range_value(value: &str, len: u64) -> Option<(u64, u64)> {
    let value = value.trim();
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') || spec.is_empty() {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 || len == 0 {
            return None;
        }
        let start = len.saturating_sub(suffix);
        return Some((start, len - 1));
    }
    let start: u64 = start_str.parse().ok()?;
    if len == 0 || start >= len {
        return None;
    }
    if end_str.is_empty() {
        return Some((start, len - 1));
    }
    let end: u64 = end_str.parse().ok()?;
    if start > end {
        return None;
    }
    Some((start, end.min(len - 1)))
}

fn parse_range_header(headers: &HeaderMap, len: u64) -> Result<Option<(u64, u64)>, ()> {
    let mut values = headers.get_all(RANGE).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    let text = first.to_str().map_err(|_| ())?;
    parse_range_value(text, len).map(Some).ok_or(())
}

fn parse_delete_hash(headers: &HeaderMap) -> Option<[u8; 32]> {
    let mut values = headers.get_all("x-delete-hash").iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let text = first.to_str().ok()?.trim();
    if text.len() != 64 {
        return None;
    }
    let bytes = hex::decode(text).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Some(out)
}

fn parse_delete_token_hash(headers: &HeaderMap) -> Option<[u8; 32]> {
    let mut values = headers.get_all("x-delete-token").iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let text = first.to_str().ok()?.trim();
    if text.len() != 32 {
        return None;
    }
    let bytes = hex::decode(text).ok()?;
    if bytes.len() != 16 {
        return None;
    }
    let mut token = [0u8; 16];
    token.copy_from_slice(&bytes);
    Some(hash_delete_token(&token))
}

enum BodyError {
    Timeout,
    TooSlow,
    TooLarge,
    BadLength,
    Io,
}

async fn write_body(
    file: &mut tokio::fs::File,
    mut body: Incoming,
    content_length: u64,
    config: &Config,
) -> Result<(), BodyError> {
    let start = tokio::time::Instant::now();
    let mut total = 0u64;
    loop {
        let elapsed = start.elapsed();
        if elapsed >= config.body_time {
            return Err(BodyError::Timeout);
        }
        let wait = config.idle_time.min(config.body_time - elapsed);
        let frame = match tokio::time::timeout(wait, body.frame()).await {
            Err(_) => return Err(BodyError::Timeout),
            Ok(None) => break,
            Ok(Some(Err(_))) => return Err(BodyError::BadLength),
            Ok(Some(Ok(frame))) => frame,
        };
        if let Ok(data) = frame.into_data() {
            total = total.saturating_add(data.len() as u64);
            if total > content_length || total > OBJECT_MAX_BYTES {
                return Err(BodyError::TooLarge);
            }
            file.write_all(&data).await.map_err(|_| BodyError::Io)?;
            let elapsed = start.elapsed().as_secs_f64();
            if elapsed >= 1.0 && (total as f64) < (config.min_speed_bytes_per_sec as f64) * elapsed
            {
                return Err(BodyError::TooSlow);
            }
        }
    }
    if total != content_length {
        return Err(BodyError::BadLength);
    }
    Ok(())
}

async fn handle_request(
    ctx: Arc<ServerCtx>,
    peer: SocketAddr,
    request: Request<Incoming>,
) -> Response<ResBody> {
    let mut response = handle_request_inner(ctx, peer, request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn handle_request_inner(
    ctx: Arc<ServerCtx>,
    peer: SocketAddr,
    request: Request<Incoming>,
) -> Response<ResBody> {
    let address = resolve_address(peer, request.headers(), &ctx.address_header);
    let _addr_guard = match ctx.acquire_addr_conn(&address) {
        Some(guard) => guard,
        None => return empty(StatusCode::TOO_MANY_REQUESTS),
    };

    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let query = request.uri().query().is_some();
    let kind = if path == "/v1/health" && method == Method::GET {
        RequestKind::Health
    } else if path.starts_with("/v1/o/") {
        match method {
            Method::GET => RequestKind::Get,
            Method::PUT => RequestKind::Put,
            Method::DELETE => RequestKind::Delete,
            _ => RequestKind::Other,
        }
    } else {
        RequestKind::Other
    };
    ctx.store.note_request(kind);

    if query {
        return empty(StatusCode::NOT_FOUND);
    }

    if path == "/v1/health" {
        if method == Method::GET {
            return empty(StatusCode::OK);
        }
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }

    let Some(id) = path.strip_prefix("/v1/o/") else {
        return empty(StatusCode::NOT_FOUND);
    };
    if !valid_id(id) {
        return empty(StatusCode::NOT_FOUND);
    }
    let id = id.to_string();
    let (parts, body) = request.into_parts();

    match method {
        Method::GET => handle_get(&ctx, &id, &parts.headers).await,
        Method::PUT => handle_put(&ctx, &id, parts.headers, body, &address).await,
        Method::DELETE => handle_delete(&ctx, &id, &parts.headers).await,
        _ => empty(StatusCode::METHOD_NOT_ALLOWED),
    }
}

async fn handle_get(ctx: &Arc<ServerCtx>, id: &str, headers: &HeaderMap) -> Response<ResBody> {
    let Some(meta) = ctx.store.get_meta(id) else {
        return empty(StatusCode::NOT_FOUND);
    };
    let range = match parse_range_header(headers, meta.size) {
        Ok(range) => range,
        Err(()) => {
            let mut response = empty(StatusCode::RANGE_NOT_SATISFIABLE);
            insert_header(
                &mut response,
                HeaderName::from_static("content-range"),
                &format!("bytes */{}", meta.size),
            );
            return response;
        }
    };

    let path = ctx.store.object_path(id);
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return empty(StatusCode::NOT_FOUND);
        }
        Err(_) => {
            log_error("storage read failed");
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let mut header = [0u8; HEADER_LEN];
    if file.read_exact(&mut header).await.is_err() {
        log_error("object header read failed");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let Some((expires_at, _)) = decode_header(&header) else {
        log_error("object header invalid");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    };
    if expires_at <= ctx.store.clock().now() {
        return empty(StatusCode::NOT_FOUND);
    }
    let file_len = match file.metadata().await {
        Ok(metadata) => metadata.len(),
        Err(_) => {
            log_error("storage metadata read failed");
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    if file_len != HEADER_LEN as u64 + meta.size {
        log_error("object size mismatch");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }

    let (status, start, end) = match range {
        Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end),
        None => (
            StatusCode::OK,
            0,
            if meta.size == 0 { 0 } else { meta.size - 1 },
        ),
    };
    let response_len = if meta.size == 0 { 0 } else { end - start + 1 };
    let mut bytes = vec![0u8; response_len as usize];
    if response_len > 0
        && (file
            .seek(SeekFrom::Start(HEADER_LEN as u64 + start))
            .await
            .is_err()
            || file.read_exact(&mut bytes).await.is_err())
    {
        log_error("storage read failed");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let body = Bytes::from(bytes);
    let mut response = Response::new(Full::new(body.clone()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_LENGTH, HeaderValue::from(body.len() as u64));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response
        .headers_mut()
        .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if status == StatusCode::PARTIAL_CONTENT {
        insert_header(
            &mut response,
            CONTENT_RANGE,
            &format!("bytes {}-{}/{}", start, end, meta.size),
        );
    }
    ctx.store.add_downloaded(body.len() as u64);
    response
}

async fn handle_put(
    ctx: &Arc<ServerCtx>,
    id: &str,
    headers: HeaderMap,
    body: Incoming,
    address: &str,
) -> Response<ResBody> {
    if ctx.store.uploads_off() {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    if headers.contains_key(TRANSFER_ENCODING) {
        if headers.contains_key(CONTENT_LENGTH) {
            return empty(StatusCode::BAD_REQUEST);
        }
        return empty(StatusCode::LENGTH_REQUIRED);
    }
    let mut content_lengths = headers.get_all(CONTENT_LENGTH).iter();
    let Some(first_length) = content_lengths.next() else {
        return empty(StatusCode::LENGTH_REQUIRED);
    };
    if content_lengths.next().is_some() {
        return empty(StatusCode::BAD_REQUEST);
    }
    let Ok(length_text) = first_length.to_str() else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Ok(length) = length_text.trim().parse::<u64>() else {
        return empty(StatusCode::BAD_REQUEST);
    };
    if length == 0 {
        return empty(StatusCode::BAD_REQUEST);
    }
    if length > OBJECT_MAX_BYTES {
        return empty(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let Some(delete_hash) = parse_delete_hash(&headers) else {
        return empty(StatusCode::BAD_REQUEST);
    };

    let reservation = match ctx.store.reserve_upload(id, length, address, delete_hash) {
        Ok(reservation) => reservation,
        Err(ReserveError::Conflict) => return empty(StatusCode::CONFLICT),
        Err(ReserveError::Full) => return empty(StatusCode::INSUFFICIENT_STORAGE),
        Err(ReserveError::RateLimited) => return empty(StatusCode::TOO_MANY_REQUESTS),
    };
    let (temp_path, mut file) = match ctx.store.create_temp_file() {
        Ok(pair) => pair,
        Err(_) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let mut temp_guard = TempGuard::new(temp_path.clone());
    if file.write_all(&reservation.header_bytes()).await.is_err() {
        log_error("storage write failed");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }

    match write_body(&mut file, body, length, &ctx.config).await {
        Ok(()) => {}
        Err(BodyError::Timeout) | Err(BodyError::TooSlow) => {
            return empty(StatusCode::REQUEST_TIMEOUT);
        }
        Err(BodyError::TooLarge) | Err(BodyError::BadLength) => {
            return empty(StatusCode::BAD_REQUEST);
        }
        Err(BodyError::Io) => {
            log_error("storage write failed");
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    if file.sync_all().await.is_err() {
        log_error("storage sync failed");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }
    drop(file);
    if reservation.commit(&temp_path).is_err() {
        log_error("storage commit failed");
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    }
    temp_guard.disarm();
    if ctx.store.sync_data_dir().await.is_err() {
        log_error("storage directory sync failed");
    }
    ctx.store.add_uploaded(length);
    empty(StatusCode::CREATED)
}

async fn handle_delete(ctx: &Arc<ServerCtx>, id: &str, headers: &HeaderMap) -> Response<ResBody> {
    if ctx.store.get_meta(id).is_none() {
        return empty(StatusCode::NO_CONTENT);
    }
    let Some(token_hash) = parse_delete_token_hash(headers) else {
        return empty(StatusCode::FORBIDDEN);
    };
    match ctx.store.delete_with_token(id, &token_hash) {
        DeleteResult::Forbidden => empty(StatusCode::FORBIDDEN),
        DeleteResult::Gone => empty(StatusCode::NO_CONTENT),
        DeleteResult::Deleted => {
            if ctx.store.sync_data_dir().await.is_err() {
                log_error("storage directory sync failed");
            }
            empty(StatusCode::NO_CONTENT)
        }
    }
}

async fn handle_connection(stream: TcpStream, peer: SocketAddr, ctx: Arc<ServerCtx>) {
    let _ = stream.set_nodelay(true);
    let limit = ctx.config.header_time
        + ctx.config.body_time
        + ctx.config.idle_time
        + Duration::from_secs(5);
    let mut builder = http1::Builder::new();
    builder
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(ctx.config.header_time)
        .max_buf_size(ctx.config.header_bytes.max(8192))
        .max_headers(64);
    let io = TokioIo::new(stream);
    let service_ctx = Arc::clone(&ctx);
    let service = service_fn(move |request| {
        let ctx = Arc::clone(&service_ctx);
        async move {
            let response = handle_request(ctx, peer, request).await;
            Ok::<Response<ResBody>, Infallible>(response)
        }
    });
    let connection = builder.serve_connection(io, service);
    match tokio::time::timeout(limit, connection).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {}
        Err(_) => {}
    }
}

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        if *rx.borrow() {
            return;
        }
    }
}

/// Run the HTTP server until `shutdown` becomes true, then stop accepting, cancel in-flight
/// handlers (their temp files and reservations are cleaned on drop) and persist the clock marker.
pub async fn serve(
    listener: TcpListener,
    store: Arc<Store>,
    mut shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let config = store.config().clone();
    let address_header = HeaderName::from_bytes(config.address_header.as_bytes())
        .unwrap_or_else(|_| HeaderName::from_static("cf-connecting-ip"));
    let ctx = Arc::new(ServerCtx {
        store: Arc::clone(&store),
        config: config.clone(),
        address_header,
        conn_per_addr: Mutex::new(HashMap::new()),
    });
    let semaphore = Arc::new(Semaphore::new(config.max_connections));
    let mut tasks: JoinSet<()> = JoinSet::new();

    let mut sweep_rx = shutdown.clone();
    let sweep_store = Arc::clone(&store);
    let sweep_interval = config.sweep_interval;
    let sweep_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(sweep_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = wait_shutdown(&mut sweep_rx) => break,
                _ = ticker.tick() => {
                    let _ = sweep_store.sweep().await;
                }
            }
        }
    });

    let mut log_rx = shutdown.clone();
    let log_store = Arc::clone(&store);
    let log_task = tokio::spawn(async move {
        let start = tokio::time::Instant::now() + Duration::from_secs(3600);
        let mut ticker = tokio::time::interval_at(start, Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = wait_shutdown(&mut log_rx) => break,
                _ = ticker.tick() => {
                    let line = log_store.hourly_line();
                    eprintln!("{line}");
                }
            }
        }
    });

    loop {
        while let Some(result) = tasks.try_join_next() {
            let _ = result;
        }
        tokio::select! {
            _ = wait_shutdown(&mut shutdown) => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        match Arc::clone(&semaphore).try_acquire_owned() {
                            Ok(permit) => {
                                let ctx = Arc::clone(&ctx);
                                tasks.spawn(async move {
                                    let _permit = permit;
                                    handle_connection(stream, peer, ctx).await;
                                });
                            }
                            Err(_) => {
                                tasks.spawn(async move {
                                    let mut stream = stream;
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(2),
                                        async {
                                            let _ = stream.write_all(RAW_503).await;
                                            let _ = stream.shutdown().await;
                                        },
                                    )
                                    .await;
                                });
                            }
                        }
                    }
                    Err(_) => {
                        log_error("accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }

    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    sweep_task.abort();
    let _ = sweep_task.await;
    log_task.abort();
    let _ = log_task.await;
    store.persist_clock();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_edges() {
        assert_eq!(parse_range_value("bytes=0-0", 10), Some((0, 0)));
        assert_eq!(parse_range_value("bytes=0-9", 10), Some((0, 9)));
        assert_eq!(parse_range_value("bytes=5-99", 10), Some((5, 9)));
        assert_eq!(parse_range_value("bytes=5-", 10), Some((5, 9)));
        assert_eq!(parse_range_value("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_range_value("bytes=-99", 10), Some((0, 9)));
        assert_eq!(parse_range_value("bytes=9-9", 10), Some((9, 9)));
        assert_eq!(parse_range_value("bytes=10-10", 10), None);
        assert_eq!(parse_range_value("bytes=5-4", 10), None);
        assert_eq!(parse_range_value("bytes=-0", 10), None);
        assert_eq!(parse_range_value("bytes=0-1,3-4", 10), None);
        assert_eq!(parse_range_value("bytes=0-0", 0), None);
        assert_eq!(parse_range_value("items=0-1", 10), None);
        assert_eq!(parse_range_value("bytes=a-b", 10), None);
        assert_eq!(parse_range_value("bytes= 0-1", 10), None);
    }

    #[test]
    fn address_header_only_from_loopback() {
        let name = HeaderName::from_static("cf-connecting-ip");
        let mut headers = HeaderMap::new();
        headers.insert(name.clone(), HeaderValue::from_static("203.0.113.9"));
        let loopback: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        assert_eq!(
            resolve_address(loopback, &headers, &name),
            "203.0.113.9".to_string()
        );
        let remote: SocketAddr = "198.51.100.7:1234".parse().unwrap();
        assert_eq!(
            resolve_address(remote, &headers, &name),
            "198.51.100.7".to_string()
        );
        let list = "203.0.113.9, 10.0.0.1";
        headers.insert(name.clone(), HeaderValue::from_static(list));
        assert_eq!(
            resolve_address(loopback, &headers, &name),
            "203.0.113.9".to_string()
        );
        assert_eq!(
            resolve_address(loopback, &HeaderMap::new(), &name),
            "127.0.0.1".to_string()
        );
    }

    #[test]
    fn address_key_groups_ipv6_by_64_and_bad_headers_share_one_key() {
        let name = HeaderName::from_static("cf-connecting-ip");
        let loopback: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(name.clone(), HeaderValue::from_static("2001:db8:1:2::1"));
        let a = resolve_address(loopback, &headers, &name);
        headers.insert(
            name.clone(),
            HeaderValue::from_static("2001:db8:1:2:ffff::2"),
        );
        let b = resolve_address(loopback, &headers, &name);
        assert_eq!(a, b);
        assert_eq!(a, "2001:db8:1:2::/64");
        headers.insert(name.clone(), HeaderValue::from_static("2001:db8:1:3::1"));
        assert_ne!(resolve_address(loopback, &headers, &name), a);
        headers.insert(name.clone(), HeaderValue::from_static("::ffff:203.0.113.9"));
        assert_eq!(
            resolve_address(loopback, &headers, &name),
            "203.0.113.9".to_string()
        );
        headers.insert(name.clone(), HeaderValue::from_static("not-an-address"));
        let bad1 = resolve_address(loopback, &headers, &name);
        headers.insert(name.clone(), HeaderValue::from_static("also bad, 1.2.3.4"));
        let bad2 = resolve_address(loopback, &headers, &name);
        assert_eq!(bad1, bad2);
        assert_eq!(bad1, UNPARSED_ADDRESS_KEY);
        headers.insert(name.clone(), HeaderValue::from_static(""));
        assert_eq!(
            resolve_address(loopback, &headers, &name),
            UNPARSED_ADDRESS_KEY
        );
    }
}
