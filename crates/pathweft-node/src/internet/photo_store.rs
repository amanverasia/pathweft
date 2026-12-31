//! Strict HTTPS client for the encrypted photo store (E-134, decision 3).
//!
//! One fixed host (`store.pathweft.com`, port 443), HTTP/1.1, one request per
//! connection, no redirects, no chunking or compression, exact lengths. No
//! answer text, identifier or token is ever put in a log, error or Debug.

use super::{
    connector::{self, ConnectorMode},
    relay_pool::Generation,
    url_policy::resolve_global,
};
use rustls::pki_types::ServerName;
use sha2::{Digest, Sha256};
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::TlsConnector;
use zeroize::Zeroizing;

const HOST: &str = "store.pathweft.com";
const PORT: u16 = 443;
/// A sealed object is at most 212 KiB of pieces plus framing.
const MAX_OBJECT_BYTES: usize = 217_088;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_CONTROL_BODY_BYTES: usize = 1024;
const RETRY_AFTER_CAP_SECS: u64 = 3600;

#[derive(Clone, Copy)]
struct Limits {
    connect: Duration,
    idle: Duration,
    total: Duration,
    min_speed_grace: Duration,
    min_speed_bps: u64,
}
const LIMITS: Limits = Limits {
    connect: Duration::from_secs(15),
    idle: Duration::from_secs(20),
    total: Duration::from_secs(120),
    min_speed_grace: Duration::from_secs(10),
    min_speed_bps: 1024,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fail {
    BadServer,
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    Exists,
    Full,
    SlowDown(Option<Duration>),
    UploadsOff,
    BadServer,
    Offline,
    NotAllowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetOutcome {
    Fetched,
    Gone,
    BadServer,
    Offline,
    NotAllowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The object is gone (204, also when it was already gone).
    Gone,
    WrongToken,
    BadServer,
    Offline,
    NotAllowed,
}

/// Object id: 16 random bytes, written as 32 lower-case hex digits.
// Intentionally no Debug: identifiers never appear in debug output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ObjectId([u8; 16]);
impl ObjectId {
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
    pub fn parse(s: &str) -> Option<Self> {
        parse_hex::<16>(s).map(Self)
    }
    fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// SHA-256 of the 16-byte delete token, written as 64 lower-case hex digits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeleteHash([u8; 32]);
impl DeleteHash {
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    pub fn parse(s: &str) -> Option<Self> {
        parse_hex::<32>(s).map(Self)
    }
    pub fn of_token(token: &DeleteToken) -> Self {
        let digest = Sha256::digest(token.0.as_ref());
        Self(digest.into())
    }
    fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 16 random bytes; the local copy is zeroed on drop and never printed.
pub struct DeleteToken(Zeroizing<[u8; 16]>);
impl DeleteToken {
    pub fn new(bytes: [u8; 16]) -> Self {
        Self(Zeroizing::new(bytes))
    }
    pub fn parse(s: &str) -> Option<Self> {
        parse_hex::<16>(s).map(|b| Self(Zeroizing::new(b)))
    }
    fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// Inclusive byte range, aligned by the caller to sealed-piece boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}
impl ByteRange {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }
}

fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; N];
    for (i, &b) in bytes.iter().enumerate() {
        let nibble = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => return None,
        };
        let slot = &mut out[i / 2];
        if i % 2 == 0 {
            *slot = nibble << 4;
        } else {
            *slot |= nibble;
        }
    }
    Some(out)
}

fn push_hex(out: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0f) as usize]);
    }
}

#[derive(Clone, Copy)]
enum Endpoint {
    Host,
    #[cfg(any(test, feature = "test-support"))]
    Loopback(u16),
}

/// Small client for one fixed host. The production constructor always uses
/// `store.pathweft.com:443`; the loopback target exists only in tests.
#[derive(Clone, Copy)]
pub struct PhotoStore {
    endpoint: Endpoint,
    limits: Limits,
}
impl Default for PhotoStore {
    fn default() -> Self {
        Self::new()
    }
}
impl PhotoStore {
    pub const fn new() -> Self {
        Self {
            endpoint: Endpoint::Host,
            limits: LIMITS,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub const fn lab(port: u16) -> Self {
        Self {
            endpoint: Endpoint::Loopback(port),
            limits: LIMITS,
        }
    }
    pub async fn put(
        &self,
        policy: &Generation,
        id: ObjectId,
        delete_hash: DeleteHash,
        body: &[u8],
    ) -> PutOutcome {
        guarded(
            policy,
            PutOutcome::NotAllowed,
            self.put_transfer(id, delete_hash, body),
            PutOutcome::BadServer,
            PutOutcome::Offline,
        )
        .await
    }
    pub async fn get(
        &self,
        policy: &Generation,
        id: ObjectId,
        range: Option<ByteRange>,
        expected_total: usize,
        out: &mut Vec<u8>,
    ) -> GetOutcome {
        out.clear();
        let outcome = guarded(
            policy,
            GetOutcome::NotAllowed,
            self.get_transfer(id, range, expected_total, out),
            GetOutcome::BadServer,
            GetOutcome::Offline,
        )
        .await;
        if outcome != GetOutcome::Fetched {
            out.clear();
        }
        outcome
    }
    pub async fn delete(
        &self,
        policy: &Generation,
        id: ObjectId,
        token: &DeleteToken,
    ) -> DeleteOutcome {
        guarded(
            policy,
            DeleteOutcome::NotAllowed,
            self.delete_transfer(id, token),
            DeleteOutcome::BadServer,
            DeleteOutcome::Offline,
        )
        .await
    }

    async fn put_transfer(
        &self,
        id: ObjectId,
        delete_hash: DeleteHash,
        body: &[u8],
    ) -> Result<PutOutcome, Fail> {
        if body.len() > MAX_OBJECT_BYTES {
            return Err(Fail::BadServer);
        }
        let limits = self.limits;
        let deadline = Instant::now() + limits.total;
        let result = timeout_at(deadline, async {
            let mut stream = self.connect().await?;
            let mut head = Zeroizing::new(Vec::with_capacity(192));
            head.extend_from_slice(b"PUT /v1/o/");
            push_hex(&mut head, id.as_bytes());
            head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
            head.extend_from_slice(HOST.as_bytes());
            head.extend_from_slice(
                b"\r\nUser-Agent: Pathweft\r\nConnection: close\r\nContent-Length: ",
            );
            head.extend_from_slice(body.len().to_string().as_bytes());
            head.extend_from_slice(b"\r\nX-Delete-Hash: ");
            push_hex(&mut head, delete_hash.as_bytes());
            head.extend_from_slice(b"\r\n\r\n");
            let mut send = Phase::new();
            write_timed(&mut stream, &head, &limits, deadline, &mut send).await?;
            if !body.is_empty() {
                write_timed(&mut stream, body, &limits, deadline, &mut send).await?;
            }
            let mut recv = Phase::new();
            let resp = read_head(&mut stream, &limits, deadline, &mut recv).await?;
            let outcome = match resp.status {
                201 => PutOutcome::Stored,
                409 => PutOutcome::Exists,
                507 => PutOutcome::Full,
                503 => PutOutcome::UploadsOff,
                429 => PutOutcome::SlowDown(
                    resp.retry_after
                        .map(|secs| Duration::from_secs(secs.min(RETRY_AFTER_CAP_SECS))),
                ),
                411 | 413 => return Err(Fail::BadServer),
                _ => return Err(Fail::BadServer),
            };
            if resp.content_length > MAX_CONTROL_BODY_BYTES {
                return Err(Fail::BadServer);
            }
            finish_body(
                &mut stream,
                resp.body,
                resp.content_length,
                &limits,
                deadline,
                &mut recv,
                None,
            )
            .await?;
            Ok(outcome)
        })
        .await;
        match result {
            Ok(r) => r,
            Err(_) => Err(Fail::BadServer),
        }
    }

    async fn delete_transfer(
        &self,
        id: ObjectId,
        token: &DeleteToken,
    ) -> Result<DeleteOutcome, Fail> {
        let limits = self.limits;
        let deadline = Instant::now() + limits.total;
        let result = timeout_at(deadline, async {
            let mut stream = self.connect().await?;
            let mut head = Zeroizing::new(Vec::with_capacity(192));
            head.extend_from_slice(b"DELETE /v1/o/");
            push_hex(&mut head, id.as_bytes());
            head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
            head.extend_from_slice(HOST.as_bytes());
            head.extend_from_slice(
                b"\r\nUser-Agent: Pathweft\r\nConnection: close\r\nX-Delete-Token: ",
            );
            push_hex(&mut head, token.as_bytes());
            head.extend_from_slice(b"\r\n\r\n");
            let mut send = Phase::new();
            write_timed(&mut stream, &head, &limits, deadline, &mut send).await?;
            let mut recv = Phase::new();
            let resp = read_head(&mut stream, &limits, deadline, &mut recv).await?;
            let outcome = match resp.status {
                204 => DeleteOutcome::Gone,
                403 => DeleteOutcome::WrongToken,
                _ => return Err(Fail::BadServer),
            };
            if resp.content_length > MAX_CONTROL_BODY_BYTES {
                return Err(Fail::BadServer);
            }
            finish_body(
                &mut stream,
                resp.body,
                resp.content_length,
                &limits,
                deadline,
                &mut recv,
                None,
            )
            .await?;
            Ok(outcome)
        })
        .await;
        match result {
            Ok(r) => r,
            Err(_) => Err(Fail::BadServer),
        }
    }

    async fn get_transfer(
        &self,
        id: ObjectId,
        range: Option<ByteRange>,
        expected_total: usize,
        out: &mut Vec<u8>,
    ) -> Result<GetOutcome, Fail> {
        if expected_total > MAX_OBJECT_BYTES {
            return Err(Fail::BadServer);
        }
        if let Some(r) = range
            && (expected_total == 0
                || r.start > r.end
                || r.end >= expected_total as u64
                || r.end - r.start + 1 > MAX_OBJECT_BYTES as u64)
        {
            return Err(Fail::BadServer);
        }
        let limits = self.limits;
        let deadline = Instant::now() + limits.total;
        let result = timeout_at(deadline, async {
            let mut stream = self.connect().await?;
            let mut head = Zeroizing::new(Vec::with_capacity(192));
            head.extend_from_slice(b"GET /v1/o/");
            push_hex(&mut head, id.as_bytes());
            head.extend_from_slice(b" HTTP/1.1\r\nHost: ");
            head.extend_from_slice(HOST.as_bytes());
            head.extend_from_slice(b"\r\nUser-Agent: Pathweft\r\nConnection: close\r\n");
            if let Some(r) = range {
                head.extend_from_slice(b"Range: bytes=");
                head.extend_from_slice(r.start.to_string().as_bytes());
                head.push(b'-');
                head.extend_from_slice(r.end.to_string().as_bytes());
                head.extend_from_slice(b"\r\n");
            }
            head.extend_from_slice(b"\r\n");
            let mut send = Phase::new();
            write_timed(&mut stream, &head, &limits, deadline, &mut send).await?;
            let mut recv = Phase::new();
            let resp = read_head(&mut stream, &limits, deadline, &mut recv).await?;
            match resp.status {
                404 => {
                    if resp.content_length > MAX_CONTROL_BODY_BYTES {
                        return Err(Fail::BadServer);
                    }
                    finish_body(
                        &mut stream,
                        resp.body,
                        resp.content_length,
                        &limits,
                        deadline,
                        &mut recv,
                        None,
                    )
                    .await?;
                    Ok(GetOutcome::Gone)
                }
                416 => Err(Fail::BadServer),
                200 => {
                    if range.is_some() || resp.content_range.is_some() {
                        return Err(Fail::BadServer);
                    }
                    if resp.content_length != expected_total {
                        return Err(Fail::BadServer);
                    }
                    finish_body(
                        &mut stream,
                        resp.body,
                        resp.content_length,
                        &limits,
                        deadline,
                        &mut recv,
                        Some(out),
                    )
                    .await?;
                    Ok(GetOutcome::Fetched)
                }
                206 => {
                    let Some(r) = range else {
                        return Err(Fail::BadServer);
                    };
                    let want = (r.start, r.end, expected_total as u64);
                    if resp.content_range != Some(want) {
                        return Err(Fail::BadServer);
                    }
                    let len = (r.end - r.start + 1) as usize;
                    if resp.content_length != len {
                        return Err(Fail::BadServer);
                    }
                    finish_body(
                        &mut stream,
                        resp.body,
                        resp.content_length,
                        &limits,
                        deadline,
                        &mut recv,
                        Some(out),
                    )
                    .await?;
                    Ok(GetOutcome::Fetched)
                }
                _ => Err(Fail::BadServer),
            }
        })
        .await;
        match result {
            Ok(r) => r,
            Err(_) => Err(Fail::BadServer),
        }
    }

    async fn connect(&self) -> Result<Stream, Fail> {
        let limits = self.limits;
        let work = async {
            match self.endpoint {
                Endpoint::Host => {
                    let addr = resolve_global(HOST, PORT)
                        .await
                        .map_err(|_| Fail::Offline)?;
                    let tcp = connector::connect_pinned(addr)
                        .await
                        .map_err(|_| Fail::Offline)?;
                    let config = connector::webpki_tls_config().map_err(|_| Fail::Offline)?;
                    let name = ServerName::try_from(HOST)
                        .map_err(|_| Fail::Offline)?
                        .to_owned();
                    let tls = TlsConnector::from(config)
                        .connect(name, tcp)
                        .await
                        .map_err(|_| Fail::Offline)?;
                    Ok(Stream::Tls(Box::new(tls)))
                }
                #[cfg(any(test, feature = "test-support"))]
                Endpoint::Loopback(port) => {
                    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                    let tcp = connector::connect_pinned(addr)
                        .await
                        .map_err(|_| Fail::Offline)?;
                    Ok(Stream::Plain(tcp))
                }
            }
        };
        match timeout(limits.connect, work).await {
            Ok(r) => r,
            Err(_) => Err(Fail::Offline),
        }
    }
}

fn policy_allowed(policy: &Generation) -> bool {
    policy.current() && policy.mode == ConnectorMode::Direct && !policy.network.is_empty()
}

async fn guarded<T: Copy>(
    policy: &Generation,
    not_allowed: T,
    fut: impl Future<Output = Result<T, Fail>>,
    bad_server: T,
    offline: T,
) -> T {
    if !policy_allowed(policy) {
        return not_allowed;
    }
    let mut token = policy.clone();
    tokio::select! {
        biased;
        _ = token.cancelled() => not_allowed,
        res = fut => match res {
            Ok(v) => v,
            Err(Fail::BadServer) => bad_server,
            Err(Fail::Offline) => offline,
        },
    }
}

enum Stream {
    Tls(Box<tokio_rustls::client::TlsStream<TcpStream>>),
    #[cfg(any(test, feature = "test-support"))]
    Plain(TcpStream),
}
impl Stream {
    async fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Stream::Tls(s) => s.write_all(buf).await,
            #[cfg(any(test, feature = "test-support"))]
            Stream::Plain(s) => s.write_all(buf).await,
        }
    }
    async fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Tls(s) => s.flush().await,
            #[cfg(any(test, feature = "test-support"))]
            Stream::Plain(s) => s.flush().await,
        }
    }
    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tls(s) => s.read(buf).await,
            #[cfg(any(test, feature = "test-support"))]
            Stream::Plain(s) => s.read(buf).await,
        }
    }
}

struct Phase {
    start: Instant,
    bytes: u64,
}
impl Phase {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            bytes: 0,
        }
    }
    fn add(&mut self, n: usize, limits: &Limits) -> Result<(), Fail> {
        self.bytes = self.bytes.saturating_add(n as u64);
        let elapsed = self.start.elapsed();
        if elapsed >= limits.min_speed_grace {
            let need = (limits.min_speed_bps as u128) * elapsed.as_millis();
            if (self.bytes as u128) * 1000 < need {
                return Err(Fail::BadServer);
            }
        }
        Ok(())
    }
}

fn idle_deadline(deadline: Instant, idle: Duration) -> Instant {
    deadline.min(Instant::now() + idle)
}

async fn write_timed(
    stream: &mut Stream,
    bytes: &[u8],
    limits: &Limits,
    deadline: Instant,
    phase: &mut Phase,
) -> Result<(), Fail> {
    for chunk in bytes.chunks(8192) {
        timeout_at(
            idle_deadline(deadline, limits.idle),
            stream.write_all(chunk),
        )
        .await
        .map_err(|_| Fail::BadServer)?
        .map_err(|_| Fail::BadServer)?;
        phase.add(chunk.len(), limits)?;
    }
    timeout_at(idle_deadline(deadline, limits.idle), stream.flush())
        .await
        .map_err(|_| Fail::BadServer)?
        .map_err(|_| Fail::BadServer)?;
    Ok(())
}

async fn read_timed(
    stream: &mut Stream,
    buf: &mut [u8],
    limits: &Limits,
    deadline: Instant,
    phase: &mut Phase,
) -> Result<usize, Fail> {
    let n = timeout_at(idle_deadline(deadline, limits.idle), stream.read(buf))
        .await
        .map_err(|_| Fail::BadServer)?
        .map_err(|_| Fail::BadServer)?;
    phase.add(n, limits)?;
    Ok(n)
}

struct Head {
    status: u16,
    content_length: usize,
    content_range: Option<(u64, u64, u64)>,
    retry_after: Option<u64>,
    body: Vec<u8>,
}

async fn read_head(
    stream: &mut Stream,
    limits: &Limits,
    deadline: Instant,
    phase: &mut Phase,
) -> Result<Head, Fail> {
    let mut buf = Vec::with_capacity(512);
    loop {
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut headers);
        match resp.parse(&buf) {
            Ok(httparse::Status::Complete(n)) => {
                if n > MAX_HEADER_BYTES {
                    return Err(Fail::BadServer);
                }
                return parse_head(&resp, n, &buf);
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() >= MAX_HEADER_BYTES {
                    return Err(Fail::BadServer);
                }
            }
            Err(_) => return Err(Fail::BadServer),
        }
        let mut tmp = [0u8; 4096];
        let n = read_timed(stream, &mut tmp, limits, deadline, phase).await?;
        if n == 0 {
            return Err(Fail::BadServer);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn trim_ows(mut v: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = v {
        if matches!(*first, b' ' | b'\t') {
            v = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = v {
        if matches!(*last, b' ' | b'\t') {
            v = rest;
        } else {
            break;
        }
    }
    v
}

fn parse_content_range(value: &[u8]) -> Result<(u64, u64, u64), Fail> {
    let value = trim_ows(value);
    if value.len() < 7 || !value[..6].eq_ignore_ascii_case(b"bytes ") {
        return Err(Fail::BadServer);
    }
    let text = std::str::from_utf8(&value[6..]).map_err(|_| Fail::BadServer)?;
    let (range, total) = text.split_once('/').ok_or(Fail::BadServer)?;
    let (start, end) = range.split_once('-').ok_or(Fail::BadServer)?;
    let number = |s: &str| -> Result<u64, Fail> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Fail::BadServer);
        }
        s.parse::<u64>().map_err(|_| Fail::BadServer)
    };
    let start = number(start)?;
    let end = number(end)?;
    let total = number(total)?;
    if start > end {
        return Err(Fail::BadServer);
    }
    Ok((start, end, total))
}

fn parse_retry_after(value: &[u8]) -> Option<u64> {
    let value = trim_ows(value);
    if value.is_empty() || !value.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let text = std::str::from_utf8(value).ok()?;
    let secs = text.parse::<u64>().ok()?;
    Some(secs.min(RETRY_AFTER_CAP_SECS))
}

fn parse_head(resp: &httparse::Response<'_, '_>, n: usize, buf: &[u8]) -> Result<Head, Fail> {
    if resp.version != Some(1) {
        return Err(Fail::BadServer);
    }
    let status = resp.code.ok_or(Fail::BadServer)?;
    let mut content_length = None;
    let mut content_range = None;
    let mut retry_after = None;
    for header in resp.headers.iter() {
        let name = header.name;
        let value = header.value;
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(Fail::BadServer);
            }
            let v = trim_ows(value);
            if v.is_empty() || !v.iter().all(|b| b.is_ascii_digit()) {
                return Err(Fail::BadServer);
            }
            let text = std::str::from_utf8(v).map_err(|_| Fail::BadServer)?;
            let len = text.parse::<usize>().map_err(|_| Fail::BadServer)?;
            if len > MAX_OBJECT_BYTES {
                return Err(Fail::BadServer);
            }
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("content-range") {
            if content_range.is_some() {
                return Err(Fail::BadServer);
            }
            content_range = Some(parse_content_range(value)?);
        } else if name.eq_ignore_ascii_case("retry-after") {
            if retry_after.is_none() {
                retry_after = parse_retry_after(value);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            || name.eq_ignore_ascii_case("content-encoding")
        {
            return Err(Fail::BadServer);
        }
    }
    let content_length = match content_length {
        Some(len) => {
            if status == 204 && len != 0 {
                return Err(Fail::BadServer);
            }
            len
        }
        // A bare 204 from the real store has no Content-Length at all.
        None if status == 204 => 0,
        None => return Err(Fail::BadServer),
    };
    Ok(Head {
        status,
        content_length,
        content_range,
        retry_after,
        body: buf[n..].to_vec(),
    })
}

async fn finish_body(
    stream: &mut Stream,
    body: Vec<u8>,
    expected: usize,
    limits: &Limits,
    deadline: Instant,
    phase: &mut Phase,
    mut out: Option<&mut Vec<u8>>,
) -> Result<(), Fail> {
    if body.len() > expected {
        return Err(Fail::BadServer);
    }
    if let Some(out) = out.as_deref_mut() {
        out.extend_from_slice(&body);
    }
    let mut remaining = expected - body.len();
    let mut tmp = [0u8; 8192];
    while remaining > 0 {
        let want = remaining.min(tmp.len());
        let n = read_timed(stream, &mut tmp[..want], limits, deadline, phase).await?;
        if n == 0 {
            return Err(Fail::BadServer);
        }
        if let Some(out) = out.as_deref_mut() {
            out.extend_from_slice(&tmp[..n]);
        }
        remaining -= n;
    }
    expect_closed(stream, limits, deadline).await
}

async fn expect_closed(
    stream: &mut Stream,
    limits: &Limits,
    deadline: Instant,
) -> Result<(), Fail> {
    let mut b = [0u8; 1];
    loop {
        match timeout_at(idle_deadline(deadline, limits.idle), stream.read(&mut b)).await {
            Err(_) => return Err(Fail::BadServer),
            Ok(Ok(0)) => return Ok(()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(Err(_)) => return Err(Fail::BadServer),
            Ok(Ok(_)) => return Err(Fail::BadServer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internet::relay_pool::RelayPool;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    const ID_BYTES: [u8; 16] = [0xab; 16];
    const TOKEN_BYTES: [u8; 16] = [0xcd; 16];
    const ID_HEX: &str = "abababababababababababababababab";

    fn id() -> ObjectId {
        ObjectId::new(ID_BYTES)
    }
    fn token() -> DeleteToken {
        DeleteToken::new(TOKEN_BYTES)
    }
    fn hash() -> DeleteHash {
        DeleteHash::of_token(&token())
    }
    fn policy(mode: ConnectorMode, network: &str) -> (RelayPool, Generation) {
        let pool = RelayPool::new(mode, 1, network.into());
        let token = pool.token();
        (pool, token)
    }
    fn fast() -> Limits {
        Limits {
            connect: Duration::from_secs(1),
            idle: Duration::from_millis(150),
            total: Duration::from_secs(2),
            min_speed_grace: Duration::from_millis(40),
            min_speed_bps: 4096,
        }
    }
    fn store(port: u16, limits: Limits) -> PhotoStore {
        PhotoStore {
            endpoint: Endpoint::Loopback(port),
            limits,
        }
    }
    fn resp(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut v = format!("HTTP/1.1 {status}\r\n").into_bytes();
        for (k, val) in headers {
            v.extend_from_slice(format!("{k}: {val}\r\n").as_bytes());
        }
        v.extend_from_slice(b"\r\n");
        v.extend_from_slice(body);
        v
    }

    #[derive(Clone)]
    struct Req {
        line: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }
    impl Req {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    async fn read_request(stream: &mut TcpStream) -> Req {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                panic!("request closed early");
            }
            buf.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        let mut lines = head.split("\r\n");
        let line = lines.next().unwrap().to_string();
        let mut headers = Vec::new();
        let mut content_length = 0usize;
        for l in lines {
            let (k, v) = match l.split_once(':') {
                Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                None => panic!("bad request header"),
            };
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap();
            }
            headers.push((k, v));
        }
        let mut body = buf[end + 4..].to_vec();
        while body.len() < content_length {
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        Req {
            line,
            headers,
            body,
        }
    }

    async fn server<F, Fut>(handler: F) -> (u16, JoinHandle<Req>)
    where
        F: FnOnce(TcpStream, Req) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req = read_request(&mut stream).await;
            let ret = req.clone();
            handler(stream, req).await;
            ret
        });
        (port, task)
    }

    async fn raw_server(response: Vec<u8>) -> (u16, JoinHandle<Req>) {
        server(move |mut stream, _req| async move {
            let _ = stream.write_all(&response).await;
        })
        .await
    }

    async fn put_at(store: &PhotoStore, policy: &Generation, body: &[u8]) -> PutOutcome {
        store.put(policy, id(), hash(), body).await
    }

    #[tokio::test]
    async fn put_statuses_and_request_shape() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        for (status, expected) in [
            ("201 Created", PutOutcome::Stored),
            ("409 Conflict", PutOutcome::Exists),
            ("507 Insufficient Storage", PutOutcome::Full),
            ("503 Service Unavailable", PutOutcome::UploadsOff),
        ] {
            let (port, task) = raw_server(resp(status, &[("Content-Length", "0")], b"")).await;
            let body = b"sealed-bytes";
            let out = put_at(&store(port, LIMITS), &pol, body).await;
            assert_eq!(out, expected);
            let req = task.await.unwrap();
            assert_eq!(req.line, format!("PUT /v1/o/{ID_HEX} HTTP/1.1"));
            assert_eq!(req.header("Host"), Some(HOST));
            assert_eq!(req.header("User-Agent"), Some("Pathweft"));
            assert_eq!(req.header("Connection"), Some("close"));
            let expected_hash = hash_hex();
            assert_eq!(
                req.headers,
                vec![
                    ("Host".into(), HOST.into()),
                    ("User-Agent".into(), "Pathweft".into()),
                    ("Connection".into(), "close".into()),
                    ("Content-Length".into(), "12".into()),
                    ("X-Delete-Hash".into(), expected_hash),
                ]
            );
            assert_eq!(req.body, body);
        }
    }

    fn hash_hex() -> String {
        let mut out = Vec::new();
        push_hex(&mut out, hash().as_bytes());
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn put_slow_down_wait_is_bounded() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        for (value, expected) in [
            ("5", Some(Duration::from_secs(5))),
            ("999999", Some(Duration::from_secs(RETRY_AFTER_CAP_SECS))),
            ("Mon, 01 Jan 2027 00:00:00 GMT", None),
        ] {
            let headers = [("Content-Length", "0"), ("Retry-After", value)];
            let (port, _task) = raw_server(resp("429 Too Many Requests", &headers, b"")).await;
            let out = put_at(&store(port, LIMITS), &pol, b"x").await;
            assert_eq!(out, PutOutcome::SlowDown(expected));
        }
    }

    #[tokio::test]
    async fn put_control_body_limit_and_bad_statuses() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let big = vec![b'x'; MAX_CONTROL_BODY_BYTES + 1];
        let big_cl = big.len().to_string();
        let (port, _task) =
            raw_server(resp("201 Created", &[("Content-Length", &big_cl)], &big)).await;
        assert_eq!(
            put_at(&store(port, LIMITS), &pol, b"x").await,
            PutOutcome::BadServer
        );
        for status in [
            "302 Found",
            "411 Length Required",
            "413 Content Too Large",
            "418 Teapot",
        ] {
            let (port, _task) = raw_server(resp(status, &[("Content-Length", "0")], b"")).await;
            assert_eq!(
                put_at(&store(port, LIMITS), &pol, b"x").await,
                PutOutcome::BadServer
            );
        }
    }

    #[tokio::test]
    async fn get_fetches_full_and_range() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let body = b"0123456789abcdefghij";
        let (port, task) = raw_server(resp("200 OK", &[("Content-Length", "20")], body)).await;
        let mut out = vec![9; 100];
        let res = store(port, LIMITS)
            .get(&pol, id(), None, 20, &mut out)
            .await;
        assert_eq!(res, GetOutcome::Fetched);
        assert_eq!(out, body);
        let req = task.await.unwrap();
        assert_eq!(req.line, format!("GET /v1/o/{ID_HEX} HTTP/1.1"));
        assert_eq!(
            req.headers,
            vec![
                ("Host".into(), HOST.into()),
                ("User-Agent".into(), "Pathweft".into()),
                ("Connection".into(), "close".into()),
            ]
        );

        let part = b"abcdefghij";
        let headers = [
            ("Content-Length", "10"),
            ("Content-Range", "bytes 10-19/20"),
        ];
        let (port, task) = raw_server(resp("206 Partial Content", &headers, part)).await;
        let mut out = Vec::new();
        let res = store(port, LIMITS)
            .get(&pol, id(), Some(ByteRange::new(10, 19)), 20, &mut out)
            .await;
        assert_eq!(res, GetOutcome::Fetched);
        assert_eq!(out, part);
        let req = task.await.unwrap();
        assert_eq!(req.line, format!("GET /v1/o/{ID_HEX} HTTP/1.1"));
        assert_eq!(
            req.headers,
            vec![
                ("Host".into(), HOST.into()),
                ("User-Agent".into(), "Pathweft".into()),
                ("Connection".into(), "close".into()),
                ("Range".into(), "bytes=10-19".into()),
            ]
        );
    }

    #[tokio::test]
    async fn get_gone_and_bad_range() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let (port, _task) =
            raw_server(resp("404 Not Found", &[("Content-Length", "0")], b"")).await;
        let mut out = vec![1; 4];
        let res = store(port, LIMITS)
            .get(&pol, id(), None, 20, &mut out)
            .await;
        assert_eq!(res, GetOutcome::Gone);
        assert!(out.is_empty());

        for headers in [
            vec![
                ("Content-Length", "10"),
                ("Content-Range", "bytes 11-19/20"),
            ],
            vec![
                ("Content-Length", "10"),
                ("Content-Range", "bytes 10-19/21"),
            ],
            vec![("Content-Length", "10")],
        ] {
            let (port, _task) =
                raw_server(resp("206 Partial Content", &headers, b"abcdefghij")).await;
            let mut out = Vec::new();
            let res = store(port, LIMITS)
                .get(&pol, id(), Some(ByteRange::new(10, 19)), 20, &mut out)
                .await;
            assert_eq!(res, GetOutcome::BadServer);
            assert!(out.is_empty());
        }
        let (port, _task) = raw_server(resp(
            "416 Range Not Satisfiable",
            &[("Content-Length", "0")],
            b"",
        ))
        .await;
        let mut out = Vec::new();
        assert_eq!(
            store(port, LIMITS)
                .get(&pol, id(), Some(ByteRange::new(10, 19)), 20, &mut out)
                .await,
            GetOutcome::BadServer
        );
    }

    #[tokio::test]
    async fn delete_outcomes_and_body_discarded() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let expected_token = token_hex();
        let expected_headers = vec![
            ("Host".to_string(), HOST.to_string()),
            ("User-Agent".to_string(), "Pathweft".to_string()),
            ("Connection".to_string(), "close".to_string()),
            ("X-Delete-Token".to_string(), expected_token),
        ];
        // The real store's 204 has no Content-Length at all.
        let (port, task) = raw_server(resp("204 No Content", &[], b"")).await;
        let out = store(port, LIMITS).delete(&pol, id(), &token()).await;
        assert_eq!(out, DeleteOutcome::Gone);
        let req = task.await.unwrap();
        assert_eq!(req.line, format!("DELETE /v1/o/{ID_HEX} HTTP/1.1"));
        assert_eq!(req.headers, expected_headers);

        let (port, _task) =
            raw_server(resp("204 No Content", &[("Content-Length", "0")], b"")).await;
        assert_eq!(
            store(port, LIMITS).delete(&pol, id(), &token()).await,
            DeleteOutcome::Gone
        );
        let (port, _task) =
            raw_server(resp("403 Forbidden", &[("Content-Length", "0")], b"")).await;
        assert_eq!(
            store(port, LIMITS).delete(&pol, id(), &token()).await,
            DeleteOutcome::WrongToken
        );
        for raw in [
            // 204 with any nonzero length or any body byte stays refused.
            resp("204 No Content", &[("Content-Length", "2")], b"ok"),
            resp("204 No Content", &[], b"ok"),
            resp("204 No Content", &[("Content-Length", "0")], b"ok"),
            {
                let mut v = resp("204 No Content", &[], b"");
                v.extend_from_slice(b"ok");
                v
            },
        ] {
            let (port, _task) = raw_server(raw).await;
            assert_eq!(
                store(port, LIMITS).delete(&pol, id(), &token()).await,
                DeleteOutcome::BadServer
            );
        }
        let big = vec![b'x'; MAX_CONTROL_BODY_BYTES + 1];
        let big_cl = big.len().to_string();
        let (port, _task) =
            raw_server(resp("204 No Content", &[("Content-Length", &big_cl)], &big)).await;
        assert_eq!(
            store(port, LIMITS).delete(&pol, id(), &token()).await,
            DeleteOutcome::BadServer
        );
    }

    fn token_hex() -> String {
        let mut out = Vec::new();
        push_hex(&mut out, token().as_bytes());
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn protocol_abuse_is_bad_server() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let body = b"hello";
        let cases: Vec<(Vec<u8>, usize)> = vec![
            // redirect
            (
                resp(
                    "302 Found",
                    &[
                        ("Content-Length", "0"),
                        ("Location", "https://evil.example/"),
                    ],
                    b"",
                ),
                5,
            ),
            // chunked
            (
                {
                    let mut v = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                    v.extend_from_slice(b"5\r\nhello\r\n0\r\n\r\n");
                    v
                },
                5,
            ),
            // gzip
            (
                resp(
                    "200 OK",
                    &[("Content-Length", "5"), ("Content-Encoding", "gzip")],
                    body,
                ),
                5,
            ),
            // missing Content-Length
            (resp("200 OK", &[], body), 5),
            // duplicate Content-Length
            (
                resp(
                    "200 OK",
                    &[("Content-Length", "5"), ("Content-Length", "5")],
                    body,
                ),
                5,
            ),
            // wrong length: extra bytes beyond the declared length
            (resp("200 OK", &[("Content-Length", "5")], b"hello!"), 5),
            // wrong length: fewer bytes than declared, closed in the middle
            (resp("200 OK", &[("Content-Length", "10")], b"hello"), 10),
            // shorter body than Content-Length even though it matches the total
            (resp("200 OK", &[("Content-Length", "5")], b"hi"), 5),
            // two answers
            (
                {
                    let mut v = resp("200 OK", &[("Content-Length", "5")], body);
                    v.extend_from_slice(&resp("200 OK", &[("Content-Length", "5")], body));
                    v
                },
                5,
            ),
            // too long for the expected total
            (resp("200 OK", &[("Content-Length", "5")], body), 4),
            // too short for the expected total
            (resp("200 OK", &[("Content-Length", "5")], body), 6),
        ];
        for (raw, expected) in cases {
            let (port, _task) = raw_server(raw).await;
            let mut out = Vec::new();
            let res = store(port, LIMITS)
                .get(&pol, id(), None, expected, &mut out)
                .await;
            assert_eq!(res, GetOutcome::BadServer);
            assert!(out.is_empty());
        }

        // huge header
        let mut huge = b"HTTP/1.1 200 OK\r\nX-Fill: ".to_vec();
        huge.extend(std::iter::repeat_n(b'a', MAX_HEADER_BYTES));
        huge.extend_from_slice(b"\r\nContent-Length: 0\r\n\r\n");
        let (port, _task) = raw_server(huge).await;
        let mut out = Vec::new();
        assert_eq!(
            store(port, LIMITS).get(&pol, id(), None, 0, &mut out).await,
            GetOutcome::BadServer
        );
    }

    #[tokio::test]
    async fn slow_silent_and_timeouts() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        // silent: connection open, no answer
        let (port, task) = server(|_stream, _req| async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
        })
        .await;
        let mut out = Vec::new();
        let res = store(port, fast()).get(&pol, id(), None, 5, &mut out).await;
        assert_eq!(res, GetOutcome::BadServer);
        task.abort();

        // slow trickle below the minimum speed
        let (port, _task) = server(|mut stream, _req| async move {
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n";
            if stream.write_all(head).await.is_err() {
                return;
            }
            for _ in 0..100 {
                if stream.write_all(b"x").await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await;
        let mut out = Vec::new();
        let res = store(port, fast())
            .get(&pol, id(), None, 100, &mut out)
            .await;
        assert_eq!(res, GetOutcome::BadServer);

        // slow upload (server reads the answer-side only after a delay)
        let (port, _task) = server(|_stream, _req| async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
        })
        .await;
        let body = vec![1u8; 64 * 1024];
        let res = put_at(&store(port, fast()), &pol, &body).await;
        assert_eq!(res, PutOutcome::BadServer);
    }

    #[tokio::test]
    async fn offline_and_policy_refusals() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "lab");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = listener.local_addr().unwrap().port();
        drop(listener);
        assert_eq!(
            put_at(&store(closed, LIMITS), &pol, b"x").await,
            PutOutcome::Offline
        );
        let mut out = Vec::new();
        assert_eq!(
            store(closed, LIMITS)
                .get(&pol, id(), None, 1, &mut out)
                .await,
            GetOutcome::Offline
        );
        assert_eq!(
            store(closed, LIMITS).delete(&pol, id(), &token()).await,
            DeleteOutcome::Offline
        );

        let (_tor, tor) = policy(ConnectorMode::TorRequired, "lab");
        assert_eq!(
            put_at(&store(1, LIMITS), &tor, b"x").await,
            PutOutcome::NotAllowed
        );
        let (_empty, empty) = policy(ConnectorMode::Direct, "");
        assert_eq!(
            store(1, LIMITS).delete(&empty, id(), &token()).await,
            DeleteOutcome::NotAllowed
        );
        let (port, _task) = raw_server(resp("200 OK", &[("Content-Length", "1")], b"x")).await;
        let (mut pool, pol) = policy(ConnectorMode::Direct, "lab");
        pool.reset(ConnectorMode::Direct, 2, "lab".into()).await;
        let mut out = Vec::new();
        assert_eq!(
            store(port, LIMITS).get(&pol, id(), None, 1, &mut out).await,
            GetOutcome::NotAllowed
        );
    }

    async fn read_headers_only(stream: &mut TcpStream) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                return;
            }
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    #[tokio::test]
    async fn policy_stops_running_upload_and_download() {
        // Upload: server holds the connection and never answers.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (started_tx, started_rx) = oneshot::channel();
        let upload_server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_headers_only(&mut stream).await;
            let _ = started_tx.send(());
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let (mut pool, pol) = policy(ConnectorMode::Direct, "lab");
        let body = vec![7u8; MAX_OBJECT_BYTES];
        let upload =
            tokio::spawn(async move { store(port, LIMITS).put(&pol, id(), hash(), &body).await });
        started_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let start = Instant::now();
        pool.reset(ConnectorMode::Direct, 2, "lab".into()).await;
        assert_eq!(upload.await.unwrap(), PutOutcome::NotAllowed);
        assert!(start.elapsed() < Duration::from_millis(500));
        upload_server.abort();

        // Download: server sends headers and a few bytes, then stalls.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (started_tx, started_rx) = oneshot::channel();
        let download_server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut stream).await;
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n0123456789";
            let _ = stream.write_all(head).await;
            let _ = started_tx.send(());
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let (mut pool, pol) = policy(ConnectorMode::Direct, "lab");
        let download = tokio::spawn(async move {
            let mut out = vec![9u8; 10];
            let res = store(port, LIMITS)
                .get(&pol, id(), None, 1000, &mut out)
                .await;
            (res, out)
        });
        started_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let start = Instant::now();
        pool.reset(ConnectorMode::Direct, 2, "lab".into()).await;
        let (res, out) = download.await.unwrap();
        assert_eq!(res, GetOutcome::NotAllowed);
        assert!(out.is_empty());
        assert!(start.elapsed() < Duration::from_millis(500));
        download_server.abort();
    }

    #[test]
    fn debug_output_has_no_id_token_or_answer_text() {
        let token_hex = token_hex();
        let hash_hex = hash_hex();
        let outcomes = [
            format!("{:?}", PutOutcome::Stored),
            format!("{:?}", PutOutcome::Exists),
            format!("{:?}", PutOutcome::Full),
            format!("{:?}", PutOutcome::SlowDown(Some(Duration::from_secs(1)))),
            format!("{:?}", PutOutcome::UploadsOff),
            format!("{:?}", PutOutcome::BadServer),
            format!("{:?}", PutOutcome::Offline),
            format!("{:?}", PutOutcome::NotAllowed),
            format!("{:?}", GetOutcome::Fetched),
            format!("{:?}", GetOutcome::Gone),
            format!("{:?}", GetOutcome::BadServer),
            format!("{:?}", GetOutcome::Offline),
            format!("{:?}", GetOutcome::NotAllowed),
            format!("{:?}", DeleteOutcome::Gone),
            format!("{:?}", DeleteOutcome::WrongToken),
            format!("{:?}", DeleteOutcome::BadServer),
            format!("{:?}", DeleteOutcome::Offline),
            format!("{:?}", DeleteOutcome::NotAllowed),
        ];
        for text in outcomes {
            assert!(!text.contains(ID_HEX));
            assert!(!text.contains(&token_hex));
            assert!(!text.contains(&hash_hex));
            assert!(!text.contains("answer-secret"));
        }
    }

    #[test]
    fn type_constructors_and_parsing() {
        assert!(ObjectId::parse(ID_HEX).is_some());
        assert!(ObjectId::parse(&ID_HEX.to_uppercase()).is_none());
        assert!(ObjectId::parse(&ID_HEX[..31]).is_none());
        assert!(DeleteToken::parse(&token_hex()).is_some());
        assert!(DeleteHash::parse(&hash_hex()).is_some());
        assert!(DeleteHash::of_token(&token()) == hash());
        assert_eq!(parse_retry_after(b" 7\t"), Some(7));
        assert_eq!(parse_retry_after(b"0"), Some(0));
        assert_eq!(parse_retry_after(b"999999"), Some(RETRY_AFTER_CAP_SECS));
        assert_eq!(parse_retry_after(b"tomorrow"), None);
        assert!(parse_content_range(b"bytes 0-9/10").is_ok());
        assert!(parse_content_range(b"bytes 9-0/10").is_err());
        assert!(parse_content_range(b"bytes */10").is_err());
    }

    #[tokio::test]
    #[ignore = "contacts store.pathweft.com once by hand; made-up data only"]
    async fn live_store_round_trip() {
        let (_pool, pol) = policy(ConnectorMode::Direct, "live");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let made_up = |label: &str| -> [u8; 16] {
            let mut h = Sha256::new();
            h.update(label.as_bytes());
            let d = h.finalize();
            let mut out = [0u8; 16];
            out.copy_from_slice(&d[..16]);
            out
        };
        let id = ObjectId::new(made_up(&format!("pathweft-live-id-{nanos}")));
        let token = DeleteToken::new(made_up(&format!("pathweft-live-token-{nanos}")));
        let wrong = DeleteToken::new(made_up(&format!("pathweft-live-wrong-{nanos}")));
        let hash = DeleteHash::of_token(&token);
        let mut body = Vec::with_capacity(210_000);
        let mut block = 0u64;
        while body.len() < 210_000 {
            let mut h = Sha256::new();
            h.update(b"pathweft-live-made-up-bytes");
            h.update(block.to_le_bytes());
            let d = h.finalize();
            let take = (210_000 - body.len()).min(d.len());
            body.extend_from_slice(&d[..take]);
            block += 1;
        }
        let store = PhotoStore::new();
        assert_eq!(store.put(&pol, id, hash, &body).await, PutOutcome::Stored);
        assert_eq!(store.put(&pol, id, hash, &body).await, PutOutcome::Exists);
        let mut whole = Vec::new();
        assert_eq!(
            store.get(&pol, id, None, body.len(), &mut whole).await,
            GetOutcome::Fetched
        );
        assert_eq!(whole, body);
        let range = ByteRange::new(3_088, 6_175);
        let mut part = Vec::new();
        assert_eq!(
            store
                .get(&pol, id, Some(range), body.len(), &mut part)
                .await,
            GetOutcome::Fetched
        );
        assert_eq!(part, &body[3_088..=6_175]);
        assert_eq!(
            store.delete(&pol, id, &wrong).await,
            DeleteOutcome::WrongToken
        );
        assert_eq!(store.delete(&pol, id, &token).await, DeleteOutcome::Gone);
        let mut gone = Vec::new();
        assert_eq!(
            store.get(&pol, id, None, body.len(), &mut gone).await,
            GetOutcome::Gone
        );
        assert!(gone.is_empty());
        assert_eq!(store.delete(&pol, id, &token).await, DeleteOutcome::Gone);
    }

    #[test]
    fn loopback_code_is_cfg_gated_for_release() {
        let source = include_str!("photo_store.rs");
        let production = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        let lines: Vec<&str> = production.lines().collect();
        let cfg = "#[cfg(any(test, feature = \"test-support\"))]";
        for (i, line) in lines.iter().enumerate() {
            if line.contains("Loopback")
                || line.contains("pub const fn lab")
                || line.contains("127, 0, 0, 1")
            {
                let guarded = (i.saturating_sub(5)..i).any(|j| lines[j].trim() == cfg);
                assert!(guarded, "ungated test address line {i}: {line}");
            }
        }
    }
}
