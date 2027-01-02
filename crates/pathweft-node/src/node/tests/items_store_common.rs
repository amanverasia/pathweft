//! Shared loopback test helper for the E-134 photo store tests: an HTTP/1.1 fake
//! store (never a real server), two peers with the internet chat harness and
//! helpers to build sealed photo objects and offers.
#![allow(dead_code)]
use super::*;
use crate::internet::service::InternetService;
use crate::internet::service::chat_relay::{Mock, settings};
use crate::items::{AcceptIncoming, IncomingRow, Row, StoredMeta};
use crate::node::items::{ItemOfferMsg, item_now_ms};
use crate::node::tests::internet_chat::{now, services_at};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use pathweft_core::{ITEM_PIECE_BYTES, Inner, ItemKind, PhotoMeta, StorePlace};
use sha2::Digest;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

type GetRanges = Vec<(Option<(u64, u64)>, [u8; 16])>;

// ----- fake store (HTTP/1.1 loopback) -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PutAction {
    Normal,
    Full,
    UploadsOff,
    SlowDown(Option<u64>),
    BadServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeleteAction {
    Normal,
    BadServer,
    WrongToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GetAction {
    Normal,
    Status(u16),
    ShortBody,
    LongBody,
    WrongRange,
    BadContentRange,
}

pub(super) struct FakeObject {
    pub(super) delete_hash: [u8; 32],
    pub(super) body: Vec<u8>,
}

#[derive(Clone, Debug)]
pub(super) struct RecordedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

#[derive(Default)]
pub(super) struct FakeInner {
    pub(super) objects: HashMap<[u8; 16], FakeObject>,
    pub(super) put_script: VecDeque<PutAction>,
    pub(super) delete_script: VecDeque<DeleteAction>,
    pub(super) get_script: VecDeque<GetAction>,
    pub(super) puts: usize,
    pub(super) put_bodies: Vec<([u8; 16], Vec<u8>)>,
    pub(super) deletes: Vec<[u8; 16]>,
    pub(super) gets: usize,
    pub(super) get_ranges: GetRanges,
    pub(super) requests: Vec<RecordedRequest>,
    pub(super) active: usize,
    pub(super) max_active: usize,
    pub(super) hold_next_put: Option<Arc<Semaphore>>,
    pub(super) hold_after_store: Option<Arc<Semaphore>>,
    pub(super) hold_next_get: Option<Arc<Semaphore>>,
    pub(super) hold_next_delete: Option<Arc<Semaphore>>,
    pub(super) put_delay_ms: u64,
}

#[derive(Clone)]
pub(super) struct FakeStore {
    pub(super) port: u16,
    pub(super) addr: SocketAddr,
    pub(super) inner: Arc<std::sync::Mutex<FakeInner>>,
}

impl FakeStore {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();
        let inner = Arc::new(std::sync::Mutex::new(FakeInner::default()));
        let serve_inner = Arc::clone(&inner);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let inner = Arc::clone(&serve_inner);
                tokio::spawn(async move {
                    fake_handle(stream, inner).await;
                });
            }
        });
        Self { port, addr, inner }
    }
    pub(super) fn puts(&self) -> usize {
        self.inner.lock().unwrap().puts
    }
    pub(super) fn put_bodies(&self) -> Vec<([u8; 16], Vec<u8>)> {
        self.inner.lock().unwrap().put_bodies.clone()
    }
    pub(super) fn deletes(&self) -> Vec<[u8; 16]> {
        self.inner.lock().unwrap().deletes.clone()
    }
    pub(super) fn gets(&self) -> usize {
        self.inner.lock().unwrap().gets
    }
    pub(super) fn get_ranges(&self) -> GetRanges {
        self.inner.lock().unwrap().get_ranges.clone()
    }
    pub(super) fn gets_for(&self, id: [u8; 16]) -> usize {
        self.inner
            .lock()
            .unwrap()
            .get_ranges
            .iter()
            .filter(|(_, got)| *got == id)
            .count()
    }
    pub(super) fn requests(&self) -> Vec<RecordedRequest> {
        self.inner.lock().unwrap().requests.clone()
    }
    pub(super) fn max_active(&self) -> usize {
        self.inner.lock().unwrap().max_active
    }
    pub(super) fn push_put(&self, action: PutAction) {
        self.inner.lock().unwrap().put_script.push_back(action);
    }
    pub(super) fn push_delete(&self, action: DeleteAction) {
        self.inner.lock().unwrap().delete_script.push_back(action);
    }
    pub(super) fn push_get(&self, action: GetAction) {
        self.inner.lock().unwrap().get_script.push_back(action);
    }
    pub(super) fn clear_put_script(&self) {
        self.inner.lock().unwrap().put_script.clear();
    }
    pub(super) fn clear_get_script(&self) {
        self.inner.lock().unwrap().get_script.clear();
    }
    pub(super) fn hold_next_put(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_next_put = Some(Arc::clone(&sem));
        sem
    }
    pub(super) fn hold_next_put_after_store(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_after_store = Some(Arc::clone(&sem));
        sem
    }
    pub(super) fn hold_next_get(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_next_get = Some(Arc::clone(&sem));
        sem
    }
    pub(super) fn hold_next_delete(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_next_delete = Some(Arc::clone(&sem));
        sem
    }
    pub(super) fn set_put_delay(&self, ms: u64) {
        self.inner.lock().unwrap().put_delay_ms = ms;
    }
    pub(super) fn insert_object(&self, id: [u8; 16], token: [u8; 16], body: Vec<u8>) {
        let delete_hash: [u8; 32] = sha2::Sha256::digest(token).into();
        self.inner
            .lock()
            .unwrap()
            .objects
            .insert(id, FakeObject { delete_hash, body });
    }
    pub(super) fn remove_object(&self, id: [u8; 16]) {
        self.inner.lock().unwrap().objects.remove(&id);
    }
    pub(super) fn object_body(&self, id: [u8; 16]) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .objects
            .get(&id)
            .map(|o| o.body.clone())
    }
    pub(super) fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().objects.is_empty()
    }
    pub(super) fn object_count(&self) -> usize {
        self.inner.lock().unwrap().objects.len()
    }
}

pub(super) struct FakeReq {
    pub(super) line: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl FakeReq {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

async fn fake_read_request(stream: &mut TcpStream) -> Option<FakeReq> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8(buf[..end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let line = lines.next()?.to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let mut body = buf[end + 4..].to_vec();
    let length: usize = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    while body.len() < length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(length);
    Some(FakeReq {
        line,
        headers,
        body,
    })
}

fn decode_hex16(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    hex::decode_to_slice(text, &mut out).ok()?;
    Some(out)
}

fn decode_hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(text, &mut out).ok()?;
    Some(out)
}

fn respond(status: &str, headers: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n").into_bytes();
    if status == "204 No Content" {
        out.extend_from_slice(b"\r\n");
        return out;
    }
    for (name, value) in headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
}

fn respond_length(
    status: &str,
    headers: &[(&str, String)],
    declared: usize,
    body: &[u8],
) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n").into_bytes();
    for (name, value) in headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(format!("Content-Length: {declared}\r\n\r\n").as_bytes());
    out.extend_from_slice(body);
    out
}

fn parse_range(header: &str) -> Option<(u64, u64)> {
    let text = header.strip_prefix("bytes=")?;
    let (a, b) = text.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

async fn fake_handle(mut stream: TcpStream, inner: Arc<std::sync::Mutex<FakeInner>>) {
    let Some(req) = fake_read_request(&mut stream).await else {
        return;
    };
    let mut parts = req.line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let id = path
        .strip_prefix("/v1/o/")
        .and_then(decode_hex16)
        .unwrap_or([0; 16]);
    inner.lock().unwrap().requests.push(RecordedRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers: req.headers.clone(),
        body: req.body.clone(),
    });
    let hold = {
        let mut state = inner.lock().unwrap();
        state.active += 1;
        state.max_active = state.max_active.max(state.active);
        match method {
            "PUT" => state.hold_next_put.take(),
            "DELETE" => state.hold_next_delete.take(),
            "GET" => state.hold_next_get.take(),
            _ => None,
        }
    };
    let mut delay_ms = 0;
    let mut hold_after: Option<Arc<Semaphore>> = None;
    let (put_action, delete_action, get_action) = {
        let mut state = inner.lock().unwrap();
        let put = if method == "PUT" {
            state.puts += 1;
            state.put_bodies.push((id, req.body.clone()));
            delay_ms = state.put_delay_ms;
            let action = state.put_script.pop_front().unwrap_or(PutAction::Normal);
            if action == PutAction::Normal {
                hold_after = state.hold_after_store.take();
            }
            Some(action)
        } else {
            None
        };
        let delete = if method == "DELETE" {
            state.deletes.push(id);
            Some(
                state
                    .delete_script
                    .pop_front()
                    .unwrap_or(DeleteAction::Normal),
            )
        } else {
            None
        };
        let get = if method == "GET" {
            state.gets += 1;
            let range = req.header("Range").and_then(parse_range);
            state.get_ranges.push((range, id));
            Some(state.get_script.pop_front().unwrap_or(GetAction::Normal))
        } else {
            None
        };
        (put, delete, get)
    };
    if let Some(sem) = hold {
        let _permit = sem.acquire().await;
    }
    if delay_ms > 0 {
        sleep(Duration::from_millis(delay_ms)).await;
    }
    let response = match method {
        "PUT" => match put_action.unwrap_or(PutAction::Normal) {
            PutAction::BadServer => respond("500 Internal Server Error", &[], &[]),
            PutAction::Full => respond("507 Insufficient Storage", &[], &[]),
            PutAction::UploadsOff => respond("503 Service Unavailable", &[], &[]),
            PutAction::SlowDown(retry) => {
                let headers: Vec<(&str, String)> = retry
                    .map(|secs| ("Retry-After", secs.to_string()))
                    .into_iter()
                    .collect();
                respond("429 Too Many Requests", &headers, &[])
            }
            PutAction::Normal => {
                let mut state = inner.lock().unwrap();
                if let std::collections::hash_map::Entry::Vacant(entry) = state.objects.entry(id) {
                    let delete_hash = req
                        .header("X-Delete-Hash")
                        .and_then(decode_hex32)
                        .unwrap_or([0; 32]);
                    entry.insert(FakeObject {
                        delete_hash,
                        body: req.body.clone(),
                    });
                    respond("201 Created", &[], &[])
                } else {
                    respond("409 Conflict", &[], &[])
                }
            }
        },
        "DELETE" => match delete_action.unwrap_or(DeleteAction::Normal) {
            DeleteAction::BadServer => respond("500 Internal Server Error", &[], &[]),
            DeleteAction::WrongToken => respond("403 Forbidden", &[], &[]),
            DeleteAction::Normal => {
                let mut state = inner.lock().unwrap();
                let token = req
                    .header("X-Delete-Token")
                    .and_then(decode_hex16)
                    .unwrap_or([0; 16]);
                let hash: [u8; 32] = sha2::Sha256::digest(token).into();
                match state.objects.get(&id) {
                    Some(object) if object.delete_hash != hash => {
                        respond("403 Forbidden", &[], &[])
                    }
                    Some(_) => {
                        state.objects.remove(&id);
                        respond("204 No Content", &[], &[])
                    }
                    None => respond("204 No Content", &[], &[]),
                }
            }
        },
        "GET" => {
            let action = get_action.unwrap_or(GetAction::Normal);
            if let GetAction::Status(code) = action {
                let text = match code {
                    404 => "404 Not Found",
                    416 => "416 Range Not Satisfiable",
                    429 => "429 Too Many Requests",
                    _ => "500 Internal Server Error",
                };
                respond(text, &[], &[])
            } else {
                let object = {
                    let state = inner.lock().unwrap();
                    state.objects.get(&id).map(|o| o.body.clone())
                };
                if let Some(body) = object {
                    let range = req.header("Range").and_then(parse_range);
                    match range {
                        None => {
                            let headers =
                                vec![("Content-Type", "application/octet-stream".to_string())];
                            match action {
                                GetAction::ShortBody => {
                                    let short = &body[..body.len().saturating_sub(1)];
                                    respond_length("200 OK", &headers, body.len(), short)
                                }
                                GetAction::LongBody => {
                                    respond_length("200 OK", &headers, body.len() + 1, &body)
                                }
                                GetAction::WrongRange | GetAction::BadContentRange => {
                                    let headers = vec![(
                                        "Content-Range",
                                        format!(
                                            "bytes 0-{}/{}",
                                            body.len().saturating_sub(1),
                                            body.len() + 1
                                        ),
                                    )];
                                    respond_length("200 OK", &headers, body.len(), &body)
                                }
                                _ => respond_length("200 OK", &headers, body.len(), &body),
                            }
                        }
                        Some((a, b)) => {
                            let total = body.len() as u64;
                            if a > b || b >= total {
                                respond("416 Range Not Satisfiable", &[], &[])
                            } else {
                                let len = (b - a + 1) as usize;
                                let slice = &body[a as usize..=(b as usize)];
                                let cr = match action {
                                    GetAction::WrongRange => {
                                        format!("bytes {}-{}/{}", a + 1, b, total)
                                    }
                                    GetAction::BadContentRange => {
                                        format!("bytes {}-{}/{}", a, b, total + 1)
                                    }
                                    _ => format!("bytes {}-{}/{}", a, b, total),
                                };
                                let headers = vec![("Content-Range", cr)];
                                match action {
                                    GetAction::ShortBody => {
                                        let short = &slice[..len.saturating_sub(1)];
                                        respond_length("206 Partial Content", &headers, len, short)
                                    }
                                    GetAction::LongBody => respond_length(
                                        "206 Partial Content",
                                        &headers,
                                        len + 1,
                                        slice,
                                    ),
                                    _ => {
                                        respond_length("206 Partial Content", &headers, len, slice)
                                    }
                                }
                            }
                        }
                    }
                } else {
                    respond("404 Not Found", &[], &[])
                }
            }
        }
        _ => respond("405 Method Not Allowed", &[], &[]),
    };
    if let Some(sem) = hold_after {
        let _permit = sem.acquire().await;
    }
    let _ = stream.write_all(&response).await;
    let _ = stream.flush().await;
    let mut state = inner.lock().unwrap();
    state.active = state.active.saturating_sub(1);
}

// ----- photo object and offer builders -----

pub(super) fn jpeg(total: usize) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02,
    ];
    bytes.resize(total.saturating_sub(2), 0x40);
    bytes.push(0xFF);
    bytes.push(0xD9);
    bytes
}

fn random16() -> [u8; 16] {
    loop {
        let bytes = *Uuid::new_v4().as_bytes();
        if bytes != [0; 16] {
            return bytes;
        }
    }
}

pub(super) struct TestItem {
    pub(super) wire: Uuid,
    pub(super) key: [u8; 32],
    pub(super) plain: Vec<u8>,
    pub(super) body: Vec<u8>,
    pub(super) hash: [u8; 32],
    pub(super) total_len: u32,
    pub(super) piece_count: u16,
    pub(super) thumbnail_len: u32,
    pub(super) pieces: Vec<Vec<u8>>,
    pub(super) object_id: [u8; 16],
    pub(super) delete_token: [u8; 16],
}

impl TestItem {
    pub(super) fn new(data_len: usize) -> Self {
        Self::with_hash(data_len, None)
    }

    /// `offer_hash`: pieces are sealed under this hash, so the tags open but
    /// the whole item's SHA-256 then differs (wrong hash completion test).
    pub(super) fn with_hash(data_len: usize, offer_hash: Option<[u8; 32]>) -> Self {
        let wire = Uuid::new_v4();
        let thumbnail_len = 512usize;
        let mut plain = jpeg(thumbnail_len);
        plain.extend_from_slice(&jpeg(data_len));
        let real_hash = pathweft_core::item_hash(&plain);
        let hash = offer_hash.unwrap_or(real_hash);
        let total_len = plain.len();
        let total_len_u32 = u32::try_from(total_len).unwrap();
        let piece_count = total_len.div_ceil(ITEM_PIECE_BYTES) as u16;
        let key = [7u8; 32];
        let mut pieces = Vec::new();
        let mut body = Vec::new();
        for index in 0..u32::from(piece_count) {
            let start = index as usize * ITEM_PIECE_BYTES;
            let end = (start + ITEM_PIECE_BYTES).min(total_len);
            let sealed = pathweft_core::seal_item_piece(
                &key,
                &wire,
                index,
                piece_count,
                total_len_u32,
                &hash,
                &plain[start..end],
            )
            .unwrap();
            body.extend_from_slice(&sealed);
            pieces.push(sealed);
        }
        Self {
            wire,
            key,
            plain,
            body,
            hash,
            total_len: total_len_u32,
            piece_count,
            thumbnail_len: thumbnail_len as u32,
            pieces,
            object_id: random16(),
            delete_token: random16(),
        }
    }

    pub(super) fn with_places(&self, object_id: [u8; 16], delete_token: [u8; 16]) -> Self {
        Self {
            wire: self.wire,
            key: self.key,
            plain: self.plain.clone(),
            body: self.body.clone(),
            hash: self.hash,
            total_len: self.total_len,
            piece_count: self.piece_count,
            thumbnail_len: self.thumbnail_len,
            pieces: self.pieces.clone(),
            object_id,
            delete_token,
        }
    }

    pub(super) fn place(&self) -> StorePlace {
        StorePlace {
            object_id: self.object_id,
            delete_token: self.delete_token,
        }
    }

    pub(super) fn insert(&self, store: &FakeStore) {
        store.insert_object(self.object_id, self.delete_token, self.body.clone());
    }

    pub(super) fn inner_offer(&self, store: Option<StorePlace>) -> Inner {
        Inner::ItemOffer {
            item_id: self.wire,
            item_kind: ItemKind::Photo,
            group_id: None,
            total_len: self.total_len,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: self.piece_count,
            hash: self.hash,
            expiry_ms: item_now_ms() + 86_400_000,
            sent_at_ms: item_now_ms(),
            key: self.key,
            photo: Some(PhotoMeta {
                thumbnail_len: self.thumbnail_len,
                width: 2,
                height: 2,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store,
        }
    }

    pub(super) fn offer_msg(&self, store: Option<StorePlace>) -> ItemOfferMsg {
        ItemOfferMsg {
            item_id: self.wire,
            kind: ItemKind::Photo,
            group_id: None,
            total_len: self.total_len,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: self.piece_count,
            hash: self.hash,
            expiry_ms: item_now_ms() + 86_400_000,
            sent_at_ms: item_now_ms(),
            key: self.key,
            photo: Some(PhotoMeta {
                thumbnail_len: self.thumbnail_len,
                width: 2,
                height: 2,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store,
        }
    }

    pub(super) fn accept_incoming(&self, sender: NodeId, group: Option<NodeId>) -> AcceptIncoming {
        AcceptIncoming {
            item_id: self.wire,
            sender,
            group_id: group,
            kind: ItemKind::Photo,
            meta: StoredMeta::Photo {
                thumbnail_len: self.thumbnail_len,
                width: 2,
                height: 2,
                caption: None,
            },
            total_len: self.total_len,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: self.piece_count,
            hash: self.hash,
            expiry_ms: item_now_ms() + 86_400_000,
            key: self.key,
            created_ms: item_now_ms(),
            sent_at_ms: item_now_ms(),
            store: Some(self.place()),
        }
    }
}

pub(super) async fn sealed_inner(from: &Peer, to: &Peer, inner: Inner) -> pathweft_core::Envelope {
    let sessions = from.node().state.sessions.as_ref().unwrap();
    let sealed = {
        let guard = sessions.lock(to.id).await.unwrap();
        from.node()
            .state
            .ensure_session_locked(sessions, &guard, to.id, to.key, outbox::now_ms().unwrap())
            .unwrap();
        sessions
            .encrypt_locked(&guard, &inner.to_bytes().unwrap())
            .unwrap()
    };
    from.node()
        .state
        .identity
        .seal(to.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap()
}

pub(super) async fn send_offer_internet(from: &Peer, to: &Peer, inner: Inner) {
    let packet = sealed_inner(from, to, inner).await;
    assert!(
        from.node().state.queue_internet_direct(packet),
        "offer was not queued for the internet"
    );
}

pub(super) async fn deliver_offer_nearby(from: &Peer, to: &Peer, inner: Inner) {
    let packet = sealed_inner(from, to, inner).await;
    let _ = to.node().state.received(packet).await;
}

pub(super) async fn deliver_piece_nearby(from: &Peer, to: &Peer, item: &TestItem, index: u32) {
    let sealed = item.pieces[index as usize].clone();
    let packet = from
        .node()
        .state
        .identity
        .seal(
            to.key,
            Payload::ItemPiece {
                item_id: item.wire,
                index,
                data: pathweft_core::encode_item_piece(&sealed),
            },
        )
        .unwrap();
    let _ = to.node().state.received(packet).await;
}

/// Call the receiving offer handler as if the offer arrived over the internet.
pub(super) async fn receive_offer_over_internet(
    to: &Peer,
    from_key: PublicKey,
    from_id: NodeId,
    offer: ItemOfferMsg,
    scope: Option<NodeId>,
) {
    let state = &to.node().state;
    internet::as_internet(state.item_offer_received(from_key, from_id, scope, offer)).await;
}

// ----- peers with internet chat -----

pub(super) struct Lab {
    pub(super) a: Peer,
    pub(super) b: Peer,
    pub(super) store: FakeStore,
    pub(super) relays: Vec<Mock>,
    pub(super) sa: InternetService,
    pub(super) sb: InternetService,
}

impl Lab {
    pub(super) async fn stop(mut self) {
        self.sa.stop().await;
        self.sb.stop().await;
        self.a.stop().await;
        self.b.stop().await;
    }
}

pub(super) async fn start_internet(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
) -> (InternetService, InternetService) {
    start_internet_generation(a, b, relays, 1).await
}

pub(super) async fn start_internet_generation(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    generation: u64,
) -> (InternetService, InternetService) {
    let (mut sa, mut sb) = services_at(a, b, relays, now, 2);
    let mut s = settings(relays, Default::default());
    s.generation = generation;
    sa.enable(s.clone()).await.unwrap();
    sb.enable(s).await.unwrap();
    wait_until(
        || {
            a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
                && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
        },
        "hellos over the internet",
    )
    .await;
    let id = queue_text(a.node(), b.id).await;
    wait_until(
        || owner_state(a.node(), id) == "delivered",
        "a text over the internet",
    )
    .await;
    let id = queue_text(b.node(), a.id).await;
    wait_until(
        || owner_state(b.node(), id) == "delivered",
        "a text back over the internet",
    )
    .await;
    (sa, sb)
}

/// Enable both internet services without waiting for new hellos: used after a
/// restart when the ratchet sessions already exist.
pub(super) async fn start_internet_quiet(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    generation: u64,
) -> (InternetService, InternetService) {
    enable_internet_version(a, b, relays, generation, 2).await
}

pub(super) async fn enable_internet_version(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    generation: u64,
    version: u64,
) -> (InternetService, InternetService) {
    let (mut sa, mut sb) = services_at(a, b, relays, now, version);
    let mut s = settings(relays, Default::default());
    s.generation = generation;
    sa.enable(s.clone()).await.unwrap();
    sb.enable(s).await.unwrap();
    wait_until(
        || sa.status().enabled && sb.status().enabled,
        "internet services enabled",
    )
    .await;
    (sa, sb)
}

pub(super) async fn lab(names: (&str, &str)) -> Lab {
    let store = FakeStore::start().await;
    let (mut a, mut b) = (Peer::new(names.0), Peer::new(names.1));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    a.node().state.item_store_use_lab(store.port);
    b.node().state.item_store_use_lab(store.port);
    let relays = vec![Mock::new().await];
    let (sa, sb) = start_internet(&a, &b, &relays).await;
    Lab {
        a,
        b,
        store,
        relays,
        sa,
        sb,
    }
}

/// Restart the receiver on the same folder with the same lab store, and bring
/// both internet services up again.
pub(super) async fn restart_receiver(lab: &mut Lab) {
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.b.stop().await;
    lab.b.start_custom(vec![lab.a.key], vec![], true).await;
    lab.b.node().state.item_store_use_lab(lab.store.port);
    let (sa, sb) = start_internet_quiet(&lab.a, &lab.b, &lab.relays, 2).await;
    lab.sa = sa;
    lab.sb = sb;
}

pub(super) async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    timeout(Duration::from_secs(20), async {
        while !check() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

pub(super) async fn wait_async<F, Fut>(mut check: F, what: &str)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(20), async {
        while !check().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

pub(super) async fn incoming_rows(peer: &Peer) -> Vec<IncomingRow> {
    peer.node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            Row::Incoming(row) => Some(row),
            _ => None,
        })
        .collect()
}

pub(super) async fn find_incoming(peer: &Peer, id: Uuid) -> Option<IncomingRow> {
    incoming_rows(peer)
        .await
        .into_iter()
        .find(|row| row.item_id == id)
}

pub(super) async fn wait_incoming<F: Fn(&IncomingRow) -> bool>(
    peer: &Peer,
    id: Uuid,
    check: F,
    what: &str,
) -> IncomingRow {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Some(row) = find_incoming(peer, id).await
                && check(&row)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

pub(super) async fn list_row(peer: &Peer, contact: NodeId, id: Uuid) -> Option<Value> {
    let response = peer
        .node()
        .request(Request::ItemList {
            contact: Some(contact),
            group: None,
            start: 0,
            limit: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let list = response.result.unwrap();
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"].as_str() == Some(id.to_string().as_str()))
        .cloned()
}

pub(super) async fn read_all(peer: &Peer, id: Uuid, part: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let response = peer
            .node()
            .request(Request::ItemRead {
                id,
                part: part.into(),
                offset,
                max: None,
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
        let page = response.result.unwrap();
        let bytes = B64.decode(page["bytes"].as_str().unwrap()).unwrap();
        offset += bytes.len();
        out.extend(bytes);
        if page["more"].as_bool() != Some(true) {
            assert_eq!(offset as u64, page["total"].as_u64().unwrap());
            return out;
        }
    }
}

pub(super) async fn set_nearby(peer: &Peer, to: &Peer, on: bool) {
    let state = &peer.node().state;
    if on {
        let response = peer
            .node()
            .request(Request::Route {
                to: to.id,
                via: to.addr,
                expected_peer: None,
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
    } else {
        let owner = state.identity.id();
        *state.router.lock().unwrap() = pathweft_core::Router::new(owner, false);
        state.item_route_found();
        state.item_wake();
    }
}

pub(super) async fn wait_store_empty(store: &FakeStore, what: &str) {
    let store = store.clone();
    wait_until(move || store.is_empty(), what).await;
}
