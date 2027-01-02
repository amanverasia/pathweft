//! Sending side of photos over the internet (E-134): loopback fake store through the
//! client's lab endpoint, two nodes with the internet chat harness, and a tiny helper
//! playing the receiving end that answers done/refused over the internet path.
#![allow(dead_code)]
use super::*;
use crate::internet::service::InternetService;
use crate::internet::service::chat_relay::{Mock, settings};
use crate::items::{OutgoingFailReason, OutgoingRow, OutgoingState, Row, StoreRef};
use crate::node::items::item_now_ms;
use crate::node::tests::internet_chat::{now, services_at};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use pathweft_core::{ItemRefuseReason, ItemWantStatus};
use sha2::Digest;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

// ----- fake store (HTTP/1.1 loopback, never a real server) -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PutAction {
    Normal,
    Full,
    UploadsOff,
    SlowDown(Option<u64>),
    BadServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeleteAction {
    Normal,
    BadServer,
}

struct FakeObject {
    delete_hash: [u8; 32],
    body: Vec<u8>,
}

#[derive(Default)]
struct FakeInner {
    objects: HashMap<[u8; 16], FakeObject>,
    put_script: VecDeque<PutAction>,
    delete_script: VecDeque<DeleteAction>,
    puts: usize,
    put_bodies: Vec<([u8; 16], Vec<u8>)>,
    deletes: Vec<[u8; 16]>,
    active: usize,
    max_active: usize,
    hold_next_put: Option<Arc<Semaphore>>,
    hold_after_store: Option<Arc<Semaphore>>,
    put_delay_ms: u64,
}

#[derive(Clone)]
struct FakeStore {
    port: u16,
    addr: SocketAddr,
    inner: Arc<std::sync::Mutex<FakeInner>>,
}

impl FakeStore {
    async fn start() -> Self {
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
    fn puts(&self) -> usize {
        self.inner.lock().unwrap().puts
    }
    fn put_bodies(&self) -> Vec<([u8; 16], Vec<u8>)> {
        self.inner.lock().unwrap().put_bodies.clone()
    }
    fn deletes(&self) -> Vec<[u8; 16]> {
        self.inner.lock().unwrap().deletes.clone()
    }
    fn max_active(&self) -> usize {
        self.inner.lock().unwrap().max_active
    }
    fn push_put(&self, action: PutAction) {
        self.inner.lock().unwrap().put_script.push_back(action);
    }
    fn push_delete(&self, action: DeleteAction) {
        self.inner.lock().unwrap().delete_script.push_back(action);
    }
    fn hold_next_put(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_next_put = Some(Arc::clone(&sem));
        sem
    }
    /// Store the object first, then hold the response (crash after the server committed).
    fn hold_next_put_after_store(&self) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        self.inner.lock().unwrap().hold_after_store = Some(Arc::clone(&sem));
        sem
    }
    fn set_put_delay(&self, ms: u64) {
        self.inner.lock().unwrap().put_delay_ms = ms;
    }
    fn insert_object(&self, id: [u8; 16], token: [u8; 16], body: Vec<u8>) {
        let delete_hash: [u8; 32] = sha2::Sha256::digest(token).into();
        self.inner
            .lock()
            .unwrap()
            .objects
            .insert(id, FakeObject { delete_hash, body });
    }
    fn object_body(&self, id: [u8; 16]) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .objects
            .get(&id)
            .map(|o| o.body.clone())
    }
}

struct FakeReq {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FakeReq {
    fn header(&self, name: &str) -> Option<&str> {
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
    let mut content_length = 0usize;
    for l in lines {
        let (k, v) = l.split_once(':')?;
        if k.eq_ignore_ascii_case("content-length") {
            content_length = v.trim().parse().ok()?;
        }
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let mut body = buf[end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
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

fn respond(status: &str, retry_after: Option<u64>) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n").into_bytes();
    if status == "204 No Content" {
        out.extend_from_slice(b"\r\n");
    } else {
        out.extend_from_slice(b"Content-Length: 0\r\n\r\n");
    }
    if let Some(secs) = retry_after {
        let insert = format!("Retry-After: {secs}\r\n");
        let at = out.windows(2).position(|w| w == b"\r\n").unwrap() + 2;
        out.splice(at..at, insert.into_bytes());
    }
    out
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
    let hold = {
        let mut state = inner.lock().unwrap();
        state.active += 1;
        state.max_active = state.max_active.max(state.active);
        if method == "PUT" {
            state.hold_next_put.take()
        } else {
            None
        }
    };
    let mut delay_ms = 0;
    let mut hold_after: Option<Arc<Semaphore>> = None;
    let (put_action, delete_action) = {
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
        (put, delete)
    };
    if method == "PUT"
        && let Some(sem) = hold
    {
        let _permit = sem.acquire().await;
    }
    if delay_ms > 0 {
        sleep(Duration::from_millis(delay_ms)).await;
    }
    let response = match method {
        "PUT" => match put_action.unwrap_or(PutAction::Normal) {
            PutAction::BadServer => respond("500 Internal Server Error", None),
            PutAction::Full => respond("507 Insufficient Storage", None),
            PutAction::UploadsOff => respond("503 Service Unavailable", None),
            PutAction::SlowDown(retry) => respond("429 Too Many Requests", retry),
            PutAction::Normal => {
                let mut state = inner.lock().unwrap();
                match state.objects.entry(id) {
                    std::collections::hash_map::Entry::Occupied(_) => respond("409 Conflict", None),
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        let delete_hash = req
                            .header("X-Delete-Hash")
                            .and_then(decode_hex32)
                            .unwrap_or([0; 32]);
                        slot.insert(FakeObject {
                            delete_hash,
                            body: req.body.clone(),
                        });
                        respond("201 Created", None)
                    }
                }
            }
        },
        "DELETE" => match delete_action.unwrap_or(DeleteAction::Normal) {
            DeleteAction::BadServer => respond("500 Internal Server Error", None),
            DeleteAction::Normal => {
                let mut state = inner.lock().unwrap();
                let token = req
                    .header("X-Delete-Token")
                    .and_then(decode_hex16)
                    .unwrap_or([0; 16]);
                let hash: [u8; 32] = sha2::Sha256::digest(token).into();
                match state.objects.get(&id) {
                    Some(object) if object.delete_hash != hash => respond("403 Forbidden", None),
                    Some(_) => {
                        state.objects.remove(&id);
                        respond("204 No Content", None)
                    }
                    None => respond("204 No Content", None),
                }
            }
        },
        _ => respond("405 Method Not Allowed", None),
    };
    if let Some(sem) = hold_after {
        let _permit = sem.acquire().await;
    }
    let _ = stream.write_all(&response).await;
    let mut state = inner.lock().unwrap();
    state.active = state.active.saturating_sub(1);
}

// ----- test photo and node helpers -----

fn jpeg(total: usize) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDA, 0x00, 0x02,
    ];
    bytes.resize(total.saturating_sub(2), 0x40);
    bytes.push(0xFF);
    bytes.push(0xD9);
    bytes
}

async fn send_photo(peer: &Peer, contact: NodeId, data_len: usize) -> Uuid {
    let thumbnail = jpeg(512);
    let data = jpeg(data_len);
    let response = peer
        .node()
        .item_send(
            Some(contact),
            None,
            "photo",
            &B64.encode(&thumbnail),
            &B64.encode(&data),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn wait_until(mut check: impl FnMut() -> bool, what: &str) {
    timeout(Duration::from_secs(20), async {
        while !check() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn wait_row<F: Fn(&OutgoingRow) -> bool>(
    peer: &Peer,
    logical: Uuid,
    check: F,
    what: &str,
) -> OutgoingRow {
    timeout(Duration::from_secs(20), async {
        loop {
            let snapshot = peer.node().state.items_snapshot().await.unwrap();
            if let Some(row) = snapshot.rows.iter().find_map(|row| match row {
                Row::Outgoing(row) if row.logical_id == logical => Some(row.clone()),
                _ => None,
            }) && check(&row)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn outgoing_rows(peer: &Peer) -> Vec<OutgoingRow> {
    peer.node()
        .state
        .items_snapshot()
        .await
        .unwrap()
        .rows
        .into_iter()
        .filter_map(|row| match row {
            Row::Outgoing(row) => Some(row),
            _ => None,
        })
        .collect()
}

async fn list_row(peer: &Peer, contact: NodeId, id: Uuid) -> Option<Value> {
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

async fn sealed_inner(from: &Peer, to: &Peer, inner: Inner) -> pathweft_core::Envelope {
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

async fn send_want(
    from: &Peer,
    to: &Peer,
    wire: Uuid,
    status: ItemWantStatus,
    reason: Option<ItemRefuseReason>,
    ranges: Vec<pathweft_core::PieceRange>,
) {
    let packet = sealed_inner(
        from,
        to,
        Inner::ItemWant {
            item_id: wire,
            status,
            ranges,
            reason,
        },
    )
    .await;
    assert!(
        from.node().state.queue_internet_direct(packet),
        "want was not queued for the internet"
    );
}

struct Lab {
    a: Peer,
    b: Peer,
    store: FakeStore,
    relays: Vec<Mock>,
    sa: InternetService,
    sb: InternetService,
}

impl Lab {
    async fn stop(mut self) {
        self.sa.stop().await;
        self.sb.stop().await;
        self.a.stop().await;
        self.b.stop().await;
    }
}

async fn start_internet(a: &Peer, b: &Peer, relays: &[Mock]) -> (InternetService, InternetService) {
    start_internet_version(a, b, relays, 2).await
}

async fn start_internet_version(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
    version: u64,
) -> (InternetService, InternetService) {
    let (mut sa, mut sb) = services_at(a, b, relays, now, version);
    sa.enable(settings(relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(relays, Default::default()))
        .await
        .unwrap();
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

async fn lab_with_contacts(names: (&str, &str), extra_contacts: Vec<PublicKey>) -> Lab {
    let store = FakeStore::start().await;
    let (mut a, mut b) = (Peer::new(names.0), Peer::new(names.1));
    let mut contacts_a = vec![b.key];
    contacts_a.extend(extra_contacts);
    a.start_custom(contacts_a, vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    a.node().state.item_store_use_lab(store.port);
    a.node().state.item_store_set_no_nearby_ms(0);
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

async fn lab(names: (&str, &str)) -> Lab {
    lab_with_contacts(names, Vec::new()).await
}

async fn wait_row_recipient<F: Fn(&OutgoingRow) -> bool>(
    peer: &Peer,
    logical: Uuid,
    recipient: NodeId,
    check: F,
    what: &str,
) -> OutgoingRow {
    timeout(Duration::from_secs(20), async {
        loop {
            let snapshot = peer.node().state.items_snapshot().await.unwrap();
            if let Some(row) = snapshot.rows.iter().find_map(|row| match row {
                Row::Outgoing(row) if row.logical_id == logical && row.recipient == recipient => {
                    Some(row.clone())
                }
                _ => None,
            }) && check(&row)
            {
                return row;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Install or remove a nearby next-hop route to `to` on `peer`, waking the item tick as a
/// link or route appearing does.
async fn set_nearby(peer: &Peer, to: &Peer, on: bool) {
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

/// Enable both services without waiting for fresh hellos (persisted sessions survive a restart).
async fn enable_internet_quiet(
    a: &Peer,
    b: &Peer,
    relays: &[Mock],
) -> (InternetService, InternetService) {
    let (mut sa, mut sb) = services_at(a, b, relays, now, 2);
    sa.enable(settings(relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(relays, Default::default()))
        .await
        .unwrap();
    let id = queue_text(a.node(), b.id).await;
    wait_until(
        || owner_state(a.node(), id) == "delivered",
        "text over the internet after restart",
    )
    .await;
    (sa, sb)
}

/// Stop the sender's services and node, release a paused old task, then start it again on the
/// same folder with the same store lab (a crash and restart).
async fn resume_sender(lab: &mut Lab) {
    lab.a.start_custom(vec![lab.b.key], vec![], true).await;
    lab.a.node().state.item_store_use_lab(lab.store.port);
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    let (sa, sb) = enable_internet_quiet(&lab.a, &lab.b, &lab.relays).await;
    lab.sa = sa;
    lab.sb = sb;
}

async fn stop_sender(lab: &mut Lab) {
    lab.sa.stop().await;
    lab.sb.stop().await;
    lab.a.stop().await;
}

/// A text sent over the internet right now, and how long it took to be delivered.
async fn timed_text(from: &Peer, to: &Peer) -> Duration {
    let began = tokio::time::Instant::now();
    let id = queue_text(from.node(), to.id).await;
    wait_until(
        || owner_state(from.node(), id) == "delivered",
        "text delivered",
    )
    .await;
    began.elapsed()
}

async fn wait_offer_count(peer: &Peer, count: usize, what: &str) {
    timeout(Duration::from_secs(20), async {
        loop {
            if peer
                .node()
                .state
                .store_out
                .lock()
                .unwrap()
                .sent_offers
                .len()
                >= count
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {count} offers ({what})"));
}

async fn force_store_due(peer: &Peer, logical: Uuid, recipient: NodeId) {
    let snapshot = peer.node().state.items_snapshot().await.unwrap();
    let row = snapshot
        .rows
        .into_iter()
        .find_map(|row| match row {
            Row::Outgoing(row) if row.logical_id == logical => Some(row),
            _ => None,
        })
        .expect("row");
    let mut store_ref = row.store.expect("store ref");
    store_ref.next_ms = 0;
    peer.node()
        .state
        .items_call(move |store| store.set_outgoing_store(logical, recipient, Some(store_ref)))
        .await
        .unwrap();
    peer.node().state.item_wake();
}

async fn wait_store_attempts(peer: &Peer, logical: Uuid, attempts: u8) -> StoreRef {
    wait_row(
        peer,
        logical,
        |row| {
            row.store
                .is_some_and(|s| !s.uploaded && s.attempts == attempts && s.next_ms > 0)
        },
        "store retry scheduled",
    )
    .await
    .store
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn full_send_order_saved_before_put_offer_then_done_deletes_copy() {
    let lab = lab(("OSA", "OSB")).await;
    let hold = lab.store.hold_next_put();
    let id = send_photo(&lab.a, lab.b.id, 4_000).await;
    wait_until(|| lab.store.puts() >= 1, "PUT started").await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| !s.uploaded),
        "saved store ref",
    )
    .await;
    let saved = row.store.unwrap();
    let json = list_row(&lab.a, lab.b.id, id).await.unwrap();
    assert_eq!(json["store"], "uploading");
    assert!(!json.to_string().contains(&hex::encode(saved.object_id)));
    assert!(!json.to_string().contains(&hex::encode(saved.delete_token)));
    let wire = row.wire_item_id;
    let piece_count = row.piece_count;

    hold.add_permits(1);
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded",
    )
    .await;
    let stored = row.store.unwrap();
    assert_eq!(stored.object_id, saved.object_id);
    assert_eq!(stored.delete_token, saved.delete_token);
    let json = list_row(&lab.a, lab.b.id, id).await.unwrap();
    assert_eq!(json["store"], "stored");
    wait_offer_count(&lab.a, 1, "first offer").await;
    let offer = lab.a.node().state.store_out.lock().unwrap().sent_offers[0];
    assert_eq!(offer.0, wire);
    let place = offer.1.expect("offer store place");
    assert_eq!(place.object_id, stored.object_id);
    assert_eq!(place.delete_token, stored.delete_token);

    // The PUT body is all sealed pieces of the row, one after another.
    let expected = lab
        .a
        .node()
        .state
        .items_call(move |store| {
            let mut body = Vec::new();
            for index in 0..u32::from(piece_count) {
                body.extend_from_slice(&store.outgoing_piece(wire, index)?);
            }
            Ok(body)
        })
        .await
        .unwrap();
    let bodies = lab.store.put_bodies();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0].0, stored.object_id);
    assert_eq!(bodies[0].1, expected);
    assert_eq!(lab.store.object_body(stored.object_id).unwrap(), expected);

    // Done over the internet ends the row and deletes the stored copy.
    send_want(&lab.b, &lab.a, wire, ItemWantStatus::Done, None, Vec::new()).await;
    wait_row(
        &lab.a,
        id,
        |row| row.state == OutgoingState::Sent,
        "sent after done",
    )
    .await;
    wait_until(
        || lab.store.deletes().contains(&stored.object_id),
        "delete after done",
    )
    .await;
    wait_until(
        || lab.store.object_body(stored.object_id).is_none(),
        "object gone after done",
    )
    .await;
    let json = list_row(&lab.a, lab.b.id, id).await.unwrap();
    assert!(json.get("store").is_none());
    assert_eq!(json["state"], "sent");
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn put_outcomes_waits_and_offline_resume() {
    let lab = lab(("OPA", "OPB")).await;
    for action in [
        PutAction::SlowDown(Some(45)),
        PutAction::Full,
        PutAction::UploadsOff,
        PutAction::BadServer,
        PutAction::Normal,
    ] {
        lab.store.push_put(action);
    }
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    // attempts 0 fails with 429 Retry-After 45 s: longer than the 30 s ladder step is honoured.
    let first = wait_store_attempts(&lab.a, id, 1).await;
    let wait = first.next_ms.saturating_sub(item_now_ms());
    assert!((43_000..=50_000).contains(&wait), "slow down wait {wait}");
    force_store_due(&lab.a, id, lab.b.id).await;
    let second = wait_store_attempts(&lab.a, id, 2).await;
    let wait = second.next_ms.saturating_sub(item_now_ms());
    assert!((115_000..=125_000).contains(&wait), "full wait {wait}");
    force_store_due(&lab.a, id, lab.b.id).await;
    let third = wait_store_attempts(&lab.a, id, 3).await;
    let wait = third.next_ms.saturating_sub(item_now_ms());
    assert!(
        (595_000..=605_000).contains(&wait),
        "uploads off wait {wait}"
    );
    force_store_due(&lab.a, id, lab.b.id).await;
    let fourth = wait_store_attempts(&lab.a, id, 4).await;
    let wait = fourth.next_ms.saturating_sub(item_now_ms());
    assert!(
        (3_590_000..=3_610_000).contains(&wait),
        "bad server wait {wait}"
    );
    force_store_due(&lab.a, id, lab.b.id).await;
    wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "stored after retries",
    )
    .await;
    // The row never became failed because of the store.
    assert_eq!(
        list_row(&lab.a, lab.b.id, id).await.unwrap()["state"],
        "waiting"
    );

    // Offline (closed loopback port) also waits the 30 s first step and never fails the photo.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = listener.local_addr().unwrap().port();
    drop(listener);
    lab.a.node().state.item_store_use_lab(closed);
    let id2 = send_photo(&lab.a, lab.b.id, 1_000).await;
    let offline = wait_store_attempts(&lab.a, id2, 1).await;
    let wait = offline.next_ms.saturating_sub(item_now_ms());
    assert!((28_000..=32_000).contains(&wait), "offline wait {wait}");
    lab.a.node().state.item_store_use_lab(lab.store.port);
    force_store_due(&lab.a, id2, lab.b.id).await;
    wait_row(
        &lab.a,
        id2,
        |row| row.store.is_some_and(|s| s.uploaded),
        "stored after offline",
    )
    .await;
    assert_eq!(
        list_row(&lab.a, lab.b.id, id2).await.unwrap()["state"],
        "waiting"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn battery_waiting_photo_with_internet_off_has_no_store_wait_over_a_day() {
    let mut lab = lab(("BWA", "BWB")).await;
    lab.sa.stop().await; // Internet off on the sender.
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    wait_row(&lab.a, id, |_| true, "waiting row").await;
    let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
    assert_eq!(
        lab.a.node().state.items_store_out_wait(&snapshot),
        None,
        "a waiting photo with internet off must not ask for a 5 s store tick"
    );
    // Even with a durable upload retry a simulated day away, the store asks for no wait.
    let now = item_now_ms();
    let day = StoreRef {
        object_id: [0x41; 16],
        delete_token: [0x42; 16],
        uploaded: false,
        next_ms: now + 24 * 60 * 60 * 1000,
        attempts: 1,
        copies: 0,
        stopped: false,
    };
    lab.a
        .node()
        .state
        .items_call(move |store| store.set_outgoing_store(id, lab.b.id, Some(day)))
        .await
        .unwrap();
    let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
    assert_eq!(lab.a.node().state.items_store_out_wait(&snapshot), None);
    sleep(Duration::from_millis(300)).await;
    let ticks = || lab.a.node().state.items_rt.lock().unwrap().ticks;
    let before = ticks();
    sleep(Duration::from_millis(400)).await;
    assert_eq!(ticks(), before, "no extra store ticks with internet off");
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_piece_read_is_rescheduled_like_a_failed_put() {
    let lab = lab(("BFA", "BFB")).await;
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .unwrap();
    let items_dir = storage::state_path(&lab.a.node().state.control_socket, ".items").unwrap();
    fs::remove_file(items_dir.join(format!("{id}.final"))).unwrap();
    release.notify_one();
    let row = wait_row(
        &lab.a,
        id,
        |row| {
            row.store
                .is_some_and(|s| !s.uploaded && s.attempts == 1 && s.next_ms > 0)
        },
        "piece read failure scheduled",
    )
    .await;
    assert_eq!(lab.store.puts(), 0, "no PUT after a failed piece read");
    let wait = row.store.unwrap().next_ms.saturating_sub(item_now_ms());
    assert!((28_000..=32_000).contains(&wait), "retry wait {wait}");
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_saving_before_the_put_resumes_the_same_copy() {
    let mut lab = lab(("CRA", "CRB")).await;
    let (arrived, release) = lab.a.node().state.item_store_pause_before_put();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .unwrap();
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| !s.uploaded),
        "saved ref before PUT",
    )
    .await;
    let saved = row.store.unwrap();
    assert_eq!(lab.store.puts(), 0);
    stop_sender(&mut lab).await;
    release.notify_one();
    sleep(Duration::from_millis(100)).await;
    resume_sender(&mut lab).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded after restart",
    )
    .await;
    let stored = row.store.unwrap();
    assert_eq!(stored.object_id, saved.object_id);
    assert_eq!(stored.delete_token, saved.delete_token);
    wait_until(|| lab.store.puts() == 1, "one PUT").await;
    assert_eq!(lab.store.put_bodies()[0].0, saved.object_id);
    wait_offer_count(&lab.a, 1, "offer after restart").await;
    assert!(lab.store.object_body(saved.object_id).is_some());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_the_put_committed_before_save_resumes_the_same_copy() {
    let mut lab = lab(("CPA", "CPB")).await;
    let hold = lab.store.hold_next_put_after_store();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    wait_until(|| lab.store.puts() >= 1, "first PUT request").await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| !s.uploaded),
        "saved ref",
    )
    .await;
    let saved = row.store.unwrap();
    wait_until(
        || lab.store.object_body(saved.object_id).is_some(),
        "object stored before crash",
    )
    .await;
    stop_sender(&mut lab).await;
    hold.add_permits(1);
    sleep(Duration::from_millis(100)).await;
    resume_sender(&mut lab).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded after crashe",
    )
    .await;
    let stored = row.store.unwrap();
    assert_eq!(stored.object_id, saved.object_id);
    assert_eq!(stored.delete_token, saved.delete_token);
    wait_until(|| lab.store.puts() == 2, "second PUT gets Exists").await;
    assert_eq!(lab.store.put_bodies()[1].0, saved.object_id);
    wait_offer_count(&lab.a, 1, "offer after Exists").await;
    assert!(lab.store.object_body(saved.object_id).is_some());
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_coming_back_before_upload_pauses_the_store_path() {
    let lab = lab(("NBA", "NBB")).await;
    lab.a.node().state.item_store_set_no_nearby_ms(800);
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    set_nearby(&lab.a, &lab.b, true).await;
    sleep(Duration::from_millis(1_200)).await;
    assert_eq!(lab.store.puts(), 0, "no upload while nearby");
    let row = wait_row(&lab.a, id, |row| row.store.is_none(), "no copy").await;
    assert!(row.state.is_waiting());
    set_nearby(&lab.a, &lab.b, false).await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.a.node().state.item_wake();
    wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploads once nearby is gone",
    )
    .await;
    wait_offer_count(&lab.a, 1, "offer after nearby cleared").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_coming_back_during_put_lets_it_finish_but_holds_the_offer() {
    let lab = lab(("NCA", "NCB")).await;
    let hold = lab.store.hold_next_put();
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    wait_until(|| lab.store.puts() >= 1, "PUT started").await;
    set_nearby(&lab.a, &lab.b, true).await;
    hold.add_permits(1);
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "running PUT finished",
    )
    .await;
    assert!(row.store.unwrap().uploaded);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        0,
        "no store offer while nearby"
    );
    set_nearby(&lab.a, &lab.b, false).await;
    wait_offer_count(&lab.a, 1, "offer once nearby cleared").await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nearby_coming_back_after_upload_keeps_done_and_delete_working() {
    let lab = lab(("NDA", "NDB")).await;
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    let copy = row.store.unwrap();
    wait_offer_count(&lab.a, 1, "first offer").await;
    set_nearby(&lab.a, &lab.b, true).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        1,
        "no new offer while nearby"
    );
    send_want(&lab.b, &lab.a, wire, ItemWantStatus::Done, None, Vec::new()).await;
    wait_row(
        &lab.a,
        id,
        |row| row.state == OutgoingState::Sent,
        "sent after done",
    )
    .await;
    wait_until(
        || lab.store.object_body(copy.object_id).is_none(),
        "copy deleted after done",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_transfer_slot_guard_frees_busy_and_upload_wire_when_a_task_panics() {
    let lab = lab(("SGA", "SGB")).await;
    let slot = Arc::clone(&lab.a.node().state.store_slot);
    let wire = Uuid::new_v4();
    let guard = slot.try_take(Some(wire)).expect("free slot");
    assert!(slot.busy());
    assert_eq!(slot.upload_wire(), Some(wire));
    assert!(slot.try_take(None).is_none());
    let task = tokio::spawn(async move {
        let _guard = guard;
        panic!("simulated task panic");
    });
    assert!(task.await.is_err());
    assert!(!slot.busy(), "busy cleared after a panic");
    assert_eq!(slot.upload_wire(), None);
    assert!(slot.try_take(None).is_some(), "slot can be taken again");
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gone_makes_fresh_copies_ignores_late_answers_and_stops_at_the_limit_then_goes_nearby() {
    let lab = lab(("GNA", "GNB")).await;
    let id = send_photo(&lab.a, lab.b.id, 2_500).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "initial upload",
    )
    .await;
    let wire = row.wire_item_id;
    let copy0 = row.store.unwrap();
    wait_offer_count(&lab.a, 1, "initial offer").await;
    wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.attempts == 1),
        "initial offer counted",
    )
    .await;

    // Hold the fresh copy's PUT so it can be released while a nearby route is live.
    let hold = lab.store.hold_next_put();
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
        Vec::new(),
    )
    .await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.copies == 1 && !s.uploaded),
        "fresh copy 1 created",
    )
    .await;
    let copy1 = row.store.unwrap();
    assert_ne!(copy1.object_id, copy0.object_id);
    wait_until(|| lab.store.puts() >= 2, "fresh copy 1 PUT started").await;

    // A second gone for the same offer (copy not uploaded yet) changes nothing.
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
        Vec::new(),
    )
    .await;
    sleep(Duration::from_millis(200)).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.object_id == copy1.object_id),
        "same fresh copy",
    )
    .await;
    assert_eq!(row.store.unwrap().copies, 1);

    // Upload the fresh copy while nearby: uploaded true but attempts stays 0, no offer.
    set_nearby(&lab.a, &lab.b, true).await;
    assert!(
        lab.a.node().state.item_nearby(lab.b.id, None),
        "nearby route was not set"
    );
    hold.add_permits(1);
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded && s.copies == 1),
        "fresh copy 1 uploaded without offer",
    )
    .await;
    assert_eq!(
        row.store.unwrap().attempts,
        0,
        "offer went out while nearby was live: {:?}",
        row.store
    );
    assert_eq!(row.store.unwrap().object_id, copy1.object_id);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        1
    );

    // A late gone after upload but before any offer is still refused.
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
        Vec::new(),
    )
    .await;
    sleep(Duration::from_millis(250)).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.object_id == copy1.object_id),
        "late gone ignored",
    )
    .await;
    let stored = row.store.unwrap();
    assert_eq!(
        (stored.copies, stored.attempts, stored.uploaded),
        (1, 0, true)
    );

    // Once the offer goes out (attempts > 0), gone is accepted again.
    set_nearby(&lab.a, &lab.b, false).await;
    wait_offer_count(&lab.a, 2, "fresh copy 1 offered").await;
    wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.attempts == 1),
        "first fresh offer counted",
    )
    .await;
    assert!(lab.store.deletes().contains(&copy0.object_id));
    wait_until(
        || lab.store.object_body(copy0.object_id).is_none(),
        "old copy deleted",
    )
    .await;

    for copies in 2..=3u8 {
        send_want(
            &lab.b,
            &lab.a,
            wire,
            ItemWantStatus::Refused,
            Some(ItemRefuseReason::Gone),
            Vec::new(),
        )
        .await;
        wait_row(
            &lab.a,
            id,
            |row| row.store.is_some_and(|s| s.copies == copies),
            "fresh copy created",
        )
        .await;
        wait_row(
            &lab.a,
            id,
            |row| row.store.is_some_and(|s| s.copies == copies && s.uploaded),
            "fresh copy uploaded",
        )
        .await;
        wait_offer_count(&lab.a, usize::from(copies) + 1, "fresh copy offered").await;
        wait_row(
            &lab.a,
            id,
            |row| row.store.is_some_and(|s| s.attempts == 1),
            "fresh offer counted",
        )
        .await;
    }
    // Limit of three fresh copies used: the next gone stops the store path.
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Gone),
        Vec::new(),
    )
    .await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.stopped),
        "stopped after limit",
    )
    .await;
    let stopped = row.store.unwrap();
    assert!(stopped.stopped);
    let puts = lab.store.puts();
    assert_eq!(puts, 4, "initial plus three fresh copies");
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.puts(), puts, "no PUT after stopping");
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        4,
        "no offer after stopping"
    );
    assert!(
        list_row(&lab.a, lab.b.id, id)
            .await
            .unwrap()
            .get("store")
            .is_none()
    );
    wait_until(
        || lab.store.object_body(stopped.object_id).is_none(),
        "stopped copy deleted",
    )
    .await;

    // Stopped for the store, but nearby still delivers the photo.
    let response = lab
        .b
        .node()
        .request(Request::Route {
            to: lab.a.id,
            via: lab.a.addr,
            expected_peer: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    set_nearby(&lab.a, &lab.b, true).await;
    wait_row(
        &lab.a,
        id,
        |row| row.state == OutgoingState::Sent,
        "nearby delivered after store stopped",
    )
    .await;
    lab.stop().await;
}

#[derive(Clone, Copy, Debug)]
enum Removal {
    Cancel,
    Block,
    Forget,
    Chat,
}

async fn apply_removal(peer: &Peer, contact: NodeId, logical: Uuid, op: Removal) {
    match op {
        Removal::Cancel => {
            let response = peer
                .node()
                .request(Request::ItemDelete { id: logical })
                .await;
            assert!(response.ok, "{:?}", response.error);
        }
        Removal::Block => {
            let response = peer.node().request(Request::ContactBlock { contact }).await;
            assert!(response.ok, "{:?}", response.error);
        }
        Removal::Forget => {
            let response = peer
                .node()
                .request(Request::ContactForget { contact })
                .await;
            assert!(response.ok, "{:?}", response.error);
        }
        Removal::Chat => {
            peer.node().forget_personal_messages(contact).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_block_removal_and_chat_delete_remove_the_stored_copy() {
    for op in [
        Removal::Cancel,
        Removal::Block,
        Removal::Forget,
        Removal::Chat,
    ] {
        let lab = lab(("RMA", "RMB")).await;
        let id = send_photo(&lab.a, lab.b.id, 2_000).await;
        let row = wait_row(
            &lab.a,
            id,
            |row| row.store.is_some_and(|s| s.uploaded),
            "uploaded",
        )
        .await;
        let copy = row.store.unwrap();
        wait_offer_count(&lab.a, 1, "offer").await;
        apply_removal(&lab.a, lab.b.id, id, op).await;
        wait_until(
            || lab.store.object_body(copy.object_id).is_none(),
            "copy deleted",
        )
        .await;
        let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
        assert!(
            snapshot.rows.iter().all(|row| match row {
                Row::Outgoing(r) => r.logical_id != id || !r.state.is_waiting(),
                _ => true,
            }),
            "{op:?} left a waiting row"
        );
        lab.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_block_removal_and_chat_delete_remove_the_copy_mid_put() {
    for op in [
        Removal::Cancel,
        Removal::Block,
        Removal::Forget,
        Removal::Chat,
    ] {
        let lab = lab(("RPA", "RPB")).await;
        let hold = lab.store.hold_next_put();
        let id = send_photo(&lab.a, lab.b.id, 2_000).await;
        wait_until(|| lab.store.puts() >= 1, "PUT started").await;
        let row = wait_row(
            &lab.a,
            id,
            |row| row.store.is_some_and(|s| !s.uploaded),
            "saved ref",
        )
        .await;
        let copy = row.store.unwrap();
        apply_removal(&lab.a, lab.b.id, id, op).await;
        sleep(Duration::from_millis(100)).await;
        assert!(
            lab.store.deletes().is_empty(),
            "{op:?}: delete ran while the PUT still held the only transfer slot"
        );
        hold.add_permits(1);
        wait_until(
            || {
                lab.store.deletes().contains(&copy.object_id)
                    && lab.store.object_body(copy.object_id).is_none()
            },
            "object cleaned after stale PUT",
        )
        .await;
        sleep(Duration::from_millis(250)).await;
        assert!(
            lab.store.object_body(copy.object_id).is_none(),
            "{op:?}: object came back after cleanup"
        );
        lab.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_off_and_roaming_stop_and_later_resume_store_work() {
    let mut lab = lab(("IOA", "IOB")).await;
    lab.sa.stop().await; // Internet off
    let id1 = send_photo(&lab.a, lab.b.id, 2_000).await;
    sleep(Duration::from_millis(300)).await;
    let row = wait_row(&lab.a, id1, |row| row.store.is_none(), "no copy while off").await;
    assert!(row.state.is_waiting());
    assert_eq!(lab.store.puts(), 0);
    lab.sa
        .enable(settings(&lab.relays, Default::default()))
        .await
        .unwrap();
    let row = wait_row(
        &lab.a,
        id1,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded after internet returns",
    )
    .await;
    let copy1 = row.store.unwrap();
    wait_offer_count(&lab.a, 1, "offer after internet returns").await;

    // Roaming on the phone stops the internet worker too.
    lab.sa.stop().await;
    let id2 = send_photo(&lab.a, lab.b.id, 2_000).await;
    // Cancel the first photo while offline: its object delete must also wait.
    let response = lab.a.node().request(Request::ItemDelete { id: id1 }).await;
    assert!(response.ok, "{:?}", response.error);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.puts(), 1, "no upload while roaming stopped");
    assert!(!lab.store.deletes().contains(&copy1.object_id));
    let row2 = wait_row(
        &lab.a,
        id2,
        |row| row.store.is_none(),
        "no copy while stopped",
    )
    .await;
    assert!(row2.state.is_waiting());

    lab.sa
        .enable(settings(&lab.relays, Default::default()))
        .await
        .unwrap();
    wait_row(
        &lab.a,
        id2,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded after roaming resumes",
    )
    .await;
    wait_offer_count(&lab.a, 2, "offer after roaming resumes").await;
    wait_until(
        || {
            lab.store.deletes().contains(&copy1.object_id)
                && lab.store.object_body(copy1.object_id).is_none()
        },
        "pending delete runs after resume",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn internet_wants_ignore_pieces_missing_copy_other_contact_and_other_refusals() {
    let other = Peer::new("OWC");
    let lab = lab_with_contacts(("OWA", "OWB"), vec![other.key]).await;
    let id = send_photo(&lab.a, lab.b.id, 2_500).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "uploaded",
    )
    .await;
    let wire = row.wire_item_id;
    let copy = row.store.unwrap();
    wait_offer_count(&lab.a, 1, "offer").await;

    // Pieces asked for over the internet are ignored.
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Missing,
        None,
        vec![pathweft_core::PieceRange::new(0, 1)],
    )
    .await;
    sleep(Duration::from_millis(200)).await;
    let row = wait_row(&lab.a, id, |_| true, "row after pieces want").await;
    assert!(row.state.is_waiting());
    assert!(row.store.is_some_and(|s| s.uploaded));
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        1
    );
    assert!(lab.store.deletes().is_empty());

    // A done from another contact does nothing.
    lab.a.node().state.item_want_received_internet(
        other.id,
        None,
        crate::node::items::ItemWantMsg {
            item_id: wire,
            status: ItemWantStatus::Done,
            ranges: Vec::new(),
            reason: None,
        },
    );
    sleep(Duration::from_millis(250)).await;
    let row = wait_row(&lab.a, id, |_| true, "row after other contact").await;
    assert!(row.state.is_waiting());
    assert_eq!(lab.store.puts(), 1);

    // A row without a stored copy ignores a done from the internet.
    lab.a.node().state.item_store_set_no_nearby_ms(86_400_000);
    let id2 = send_photo(&lab.a, lab.b.id, 1_500).await;
    let row2 = wait_row(
        &lab.a,
        id2,
        |row| row.store.is_none() && row.state.is_waiting(),
        "row without copy",
    )
    .await;
    let wire2 = row2.wire_item_id;
    send_want(
        &lab.b,
        &lab.a,
        wire2,
        ItemWantStatus::Done,
        None,
        Vec::new(),
    )
    .await;
    sleep(Duration::from_millis(250)).await;
    let row2 = wait_row(&lab.a, id2, |_| true, "row without copy after done").await;
    assert!(row2.state.is_waiting());
    assert!(row2.store.is_none());

    // Other refusals behave like the nearby path and delete the stored copy.
    send_want(
        &lab.b,
        &lab.a,
        wire,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::Full),
        Vec::new(),
    )
    .await;
    wait_row(
        &lab.a,
        id,
        |row| row.state == OutgoingState::Failed(OutgoingFailReason::NoRoom),
        "full refusal",
    )
    .await;
    wait_until(
        || lab.store.object_body(copy.object_id).is_none(),
        "full refusal deleted copy",
    )
    .await;
    lab.a.node().state.item_store_set_no_nearby_ms(0);
    lab.a.node().state.item_wake();
    let row2 = wait_row(
        &lab.a,
        id2,
        |row| row.store.is_some_and(|s| s.uploaded),
        "second photo uploaded",
    )
    .await;
    let copy2 = row2.store.unwrap();
    wait_offer_count(&lab.a, 2, "second offer").await;
    send_want(
        &lab.b,
        &lab.a,
        wire2,
        ItemWantStatus::Refused,
        Some(ItemRefuseReason::TooLarge),
        Vec::new(),
    )
    .await;
    wait_row(
        &lab.a,
        id2,
        |row| row.state == OutgoingState::Failed(OutgoingFailReason::Refused),
        "too large refusal",
    )
    .await;
    wait_until(
        || lab.store.object_body(copy2.object_id).is_none(),
        "too large refusal deleted copy",
    )
    .await;
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_transfer_at_a_time_with_delete_first_and_text_not_delayed() {
    let lab = lab(("OTA", "OTB")).await;
    let base_text = timed_text(&lab.a, &lab.b).await;
    let hold = lab.store.hold_next_put();
    let id1 = send_photo(&lab.a, lab.b.id, 2_000).await;
    wait_until(|| lab.store.puts() >= 1, "first PUT started").await;
    let row1 = wait_row(
        &lab.a,
        id1,
        |row| row.store.is_some_and(|s| !s.uploaded),
        "first saved ref",
    )
    .await;
    let copy1 = row1.store.unwrap();
    let id2 = send_photo(&lab.a, lab.b.id, 2_000).await;
    // Cancel the first while its PUT is held: a pending delete is now due too.
    let response = lab.a.node().request(Request::ItemDelete { id: id1 }).await;
    assert!(response.ok, "{:?}", response.error);
    let during_text = timed_text(&lab.a, &lab.b).await;
    assert!(
        during_text <= base_text + Duration::from_secs(2) && during_text < Duration::from_secs(6),
        "text took {during_text:?} while a PUT was held (idle {base_text:?})"
    );
    assert_eq!(lab.store.puts(), 1, "second upload waits for the slot");
    hold.add_permits(1);
    wait_row(
        &lab.a,
        id2,
        |row| row.store.is_some_and(|s| s.uploaded),
        "second photo uploaded after first slot",
    )
    .await;
    wait_offer_count(&lab.a, 1, "offer for second photo").await;
    assert!(
        lab.store.deletes().contains(&copy1.object_id),
        "pending delete ran before the second upload"
    );
    assert!(lab.store.object_body(copy1.object_id).is_none());
    assert_eq!(lab.store.puts(), 2);
    assert_eq!(
        lab.store.max_active(),
        1,
        "never two store transfers at once"
    );
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_rows_are_never_uploaded_or_offered() {
    let lab = lab(("VOA", "VOB")).await;
    let now = item_now_ms();
    let logical = Uuid::new_v4();
    let wire = Uuid::new_v4();
    let key = [7u8; 32];
    lab.a.node().state.item_keys.put(wire, key);
    let request = crate::items::AddOutgoing {
        logical_id: logical,
        kind: pathweft_core::ItemKind::Voice,
        meta: crate::items::StoredMeta::Voice {
            waveform_len: 64,
            duration_ms: 1_000,
        },
        group_id: None,
        recipients: vec![crate::items::OutgoingRecipient {
            recipient: lab.b.id,
            wire_item_id: wire,
            key,
        }],
        item: vec![0x40; 1_000],
        created_ms: now,
        expiry_ms: now + 7 * 24 * 60 * 60 * 1000,
        ahead: false,
    };
    lab.a
        .node()
        .state
        .items_call(move |store| store.add_outgoing(request))
        .await
        .unwrap();
    lab.a.node().state.item_wake();
    let row = wait_row(&lab.a, logical, |_| true, "voice row").await;
    assert_eq!(row.kind, pathweft_core::ItemKind::Voice);
    sleep(Duration::from_millis(300)).await;
    let row = wait_row(&lab.a, logical, |_| true, "voice row still").await;
    assert!(row.store.is_none(), "voice row got a store ref");
    assert_eq!(lab.store.puts(), 0, "voice was uploaded");
    assert_eq!(
        lab.a
            .node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .len(),
        0
    );
    let response = lab
        .a
        .node()
        .item_send(
            Some(lab.b.id),
            None,
            "voice",
            &B64.encode(jpeg(512)),
            &B64.encode(jpeg(1_000)),
            Some(2),
            Some(2),
            Some(1_000),
            None,
        )
        .await;
    assert!(!response.ok, "voice send should be refused in this build");
    sleep(Duration::from_millis(150)).await;
    assert_eq!(lab.store.puts(), 0);
    lab.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn group_members_with_and_without_an_internet_way() {
    let store = FakeStore::start().await;
    let (mut a, mut b, mut c) = (Peer::new("GSA"), Peer::new("GSB"), Peer::new("GSC"));
    a.start_direct(&[&b, &c], true).await;
    b.start_direct(&[&a], true).await;
    c.start_direct(&[&a], true).await;
    let group = super::group_messages::group_of(&a, &[&b, &c]).await;
    // The group is saved on A; restart A and B without routes so A has no nearby way.
    a.stop().await;
    b.stop().await;
    a.start_custom(vec![b.key, c.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    a.node().state.item_store_use_lab(store.port);
    a.node().state.item_store_set_no_nearby_ms(0);
    let relays = vec![Mock::new().await];
    let (mut sa, mut sb) = services_at(&a, &b, &relays, now, 1);
    sa.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sb.enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_until(
        || a.node().state.internet_group(group, b.id),
        "group internet way",
    )
    .await;
    let response = a
        .node()
        .item_send(
            None,
            Some(group),
            "photo",
            &B64.encode(jpeg(512)),
            &B64.encode(jpeg(2_500)),
            Some(2),
            Some(2),
            None,
            None,
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    let id: Uuid = response.result.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row_b = wait_row_recipient(
        &a,
        id,
        b.id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "member with internet uploaded",
    )
    .await;
    wait_until(
        || {
            a.node()
                .state
                .store_out
                .lock()
                .unwrap()
                .sent_offers
                .iter()
                .any(|(wire, place)| *wire == row_b.wire_item_id && place.is_some())
        },
        "member with internet offered",
    )
    .await;
    sleep(Duration::from_millis(300)).await;
    let row_c = wait_row_recipient(
        &a,
        id,
        c.id,
        |row| row.store.is_none(),
        "member without internet has no copy",
    )
    .await;
    assert!(row_c.state.is_waiting());
    assert_eq!(store.puts(), 1, "only the reachable member uploads");
    assert_eq!(
        a.node()
            .state
            .store_out
            .lock()
            .unwrap()
            .sent_offers
            .iter()
            .filter(|(wire, _)| *wire == row_c.wire_item_id)
            .count(),
        0
    );
    sa.stop().await;
    sb.stop().await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn not_allowed_waits_thirty_seconds_in_memory_and_counts_no_attempt() {
    let mut lab = lab(("NAA", "NAB")).await;
    let id = send_photo(&lab.a, lab.b.id, 2_000).await;
    let row = wait_row(
        &lab.a,
        id,
        |row| row.store.is_some_and(|s| s.uploaded),
        "first uploaded",
    )
    .await;
    let copy = row.store.unwrap();
    wait_offer_count(&lab.a, 1, "first offer").await;
    assert_eq!(lab.store.puts(), 1);
    let mut bad = settings(&lab.relays, Default::default());
    bad.network = String::new();
    lab.sa.enable(bad.clone()).await.unwrap();

    let id2 = send_photo(&lab.a, lab.b.id, 1_500).await;
    let row2 = wait_row(
        &lab.a,
        id2,
        |row| {
            row.store
                .is_some_and(|s| !s.uploaded && s.attempts == 0 && s.next_ms == 0)
        },
        "not allowed upload saved",
    )
    .await;
    let copy2 = row2.store.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(lab.store.puts(), 1, "NotAllowed made a PUT");
    let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
    let wait = lab
        .a
        .node()
        .state
        .items_store_out_wait(&snapshot)
        .expect("memory backoff wait");
    assert!(
        wait > Duration::from_secs(15) && wait <= Duration::from_secs(31),
        "upload NotAllowed wait {wait:?}"
    );
    // Restoring the internet does not bypass the 30 s memory wait.
    lab.sa
        .enable(settings(&lab.relays, Default::default()))
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(lab.store.puts(), 1);
    let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
    let wait = lab
        .a
        .node()
        .state
        .items_store_out_wait(&snapshot)
        .expect("memory backoff kept");
    assert!(wait > Duration::from_secs(10), "still backed off: {wait:?}");
    let row2 = wait_row(
        &lab.a,
        id2,
        |row| {
            row.store
                .is_some_and(|s| s.object_id == copy2.object_id && s.attempts == 0)
        },
        "attempt not counted",
    )
    .await;
    assert!(!row2.store.unwrap().uploaded);

    // A pending delete gets the same memory wait and counts no attempt.
    lab.sa.enable(bad.clone()).await.unwrap();
    let response = lab.a.node().request(Request::ItemDelete { id }).await;
    assert!(response.ok, "{:?}", response.error);
    sleep(Duration::from_millis(300)).await;
    let snapshot = lab.a.node().state.items_snapshot().await.unwrap();
    let delete = snapshot
        .store_deletes
        .iter()
        .find(|delete| delete.object_id == copy.object_id)
        .expect("pending delete");
    assert_eq!((delete.attempts, delete.next_ms), (0, 0));
    assert!(!lab.store.deletes().contains(&copy.object_id));
    let wait = lab
        .a
        .node()
        .state
        .items_store_out_wait(&snapshot)
        .expect("delete memory backoff wait");
    assert!(
        wait > Duration::from_secs(15),
        "delete NotAllowed wait {wait:?}"
    );
    lab.stop().await;
}
