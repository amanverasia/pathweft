//! Forward secrecy, slice 3a part 2: `Secure` text messages through the real node (two nodes on
//! loopback with manual routes). A child module of the slice 2 `hello` tests, so it reuses their
//! `Peer` fixture; see `docs/sessions.md` and `docs/forward-secrecy-spec.md`.
use super::*;
use base64::Engine as _;

// ----- fixtures -------------------------------------------------------------------------------

fn uuid_of(value: &Value) -> Uuid {
    value.as_str().unwrap().parse().unwrap()
}

async fn queue(from: &Peer, to: &Peer, text: &str) -> Value {
    let response = from
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: to.id,
            message: text.into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

/// Queue and wait until the receipt came back (`delivered`).
async fn deliver(from: &Peer, to: &Peer, text: &str) -> Value {
    let queued = queue(from, to, text).await;
    wait_for_outbox(from.node(), uuid_of(&queued["message_id"]), "delivered").await;
    queued
}

/// E-32 (D-51): the same queue-and-wait for a test classified as scheduling only; a 30 s wait for
/// the receipt (the product's own recovery waits 10 s before the first query).
async fn deliver_30(from: &Peer, to: &Peer, text: &str) -> Value {
    let queued = queue(from, to, text).await;
    wait_for_outbox_30(from.node(), uuid_of(&queued["message_id"]), "delivered").await;
    queued
}

fn received(peer: &Peer) -> Vec<String> {
    peer.events_named("text_received")
        .iter()
        .map(|e| e["details"]["text"].as_str().unwrap().to_string())
        .collect()
}

async fn wait_received(peer: &Peer, count: usize) {
    wait_until("texts to arrive", || received(peer).len() >= count).await;
}

async fn read(peer: &Peer, id: Uuid) -> Value {
    let response = peer
        .node()
        .request(Request::InboxRead {
            message_id: id,
            source: None,
            channel: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

fn inbox_entries(peer: &Peer) -> Vec<Value> {
    peer.state().inbox.lock().unwrap().list(None)["entries"]
        .as_array()
        .unwrap()
        .clone()
}

fn counter(peer: &Peer, name: &str) -> u64 {
    peer.node().status()[name].as_u64().unwrap()
}

/// Wait until `peer` applied `count` Secure receipts. The delivery is confirmed (the outbox says
/// `delivered`) BEFORE the receipt's session commit, so a test that is about to read or edit the
/// session file waits for this first.
async fn wait_applied(peer: &Peer, count: u64) {
    wait_until("the Secure receipt to be applied", || {
        counter(peer, "secure_receipts_received") >= count
    })
    .await;
}

/// Wait until `peer` minted and stored `count` Secure receipts of its own (counted once the bytes
/// are stored in the inbox), after which its receiving handler no longer writes the session file.
async fn wait_minted(peer: &Peer, count: u64) {
    wait_until("the Secure receipt to be minted", || {
        counter(peer, "secure_receipts_sent") >= count
    })
    .await;
}

/// Wait until `initiator` owes `responder` no `SessionAck` and every ack it minted was committed
/// by `responder` (slice 4b-2). The ack follows the first message an initiator session receives
/// and is sent after that receive's commit, so it is minted, and lands, a moment after a test's
/// own wait for the receipt: wait for it before comparing either session file byte for byte. Both
/// nodes must keep running in between (the counters live in memory), with a route between them.
/// The mint clears `ack_due` a moment before the counter counts it, so a settled state is
/// confirmed by a second look.
async fn settle_acks(initiator: &Peer, responder: &Peer) {
    let settled = || {
        let owed = session_file(initiator, responder.id)["sessions"]
            .as_array()
            .is_some_and(|records| {
                records
                    .iter()
                    .any(|record| record["ack_due"] == json!(true))
            });
        !owed
            && counter(responder, "session_acks_received")
                >= counter(initiator, "session_acks_sent")
    };
    loop {
        wait_until("the SessionAck to be minted and committed", &settled).await;
        sleep(Duration::from_millis(50)).await;
        if settled() {
            return;
        }
    }
}

/// Both nodes with the switch on, each holding the other's hello and with the Hello entries done.
async fn secure_pair() -> (Peer, Peer) {
    let (a, b) = pair(true, true).await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        wait_until("the hello exchange", || {
            let view = me.state().sessions.as_ref().unwrap().view(other.id);
            view.peer_hello_id.is_some()
                && view.newest_acked
                && !view.reoffer_hello
                && me.outbox_entries().is_empty()
        })
        .await;
    }
    (a, b)
}

async fn restart(peer: &mut Peer, others: &[&Peer]) {
    peer.stop().await;
    peer.start_direct(others, true).await;
}

fn session_row(peer: &Peer, other: &Peer) -> Value {
    let sessions = futures_block(peer.sessions());
    Peer::session_of(&sessions, other.id).unwrap()
}

/// Run a future to completion from synchronous test code inside a multi-thread runtime.
fn futures_block<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}

fn session_file(peer: &Peer, contact: NodeId) -> Value {
    serde_json::from_str(&peer.session_file_text(contact)).unwrap()
}

fn all_files(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file()
                && let Ok(bytes) = fs::read(&path)
            {
                out.push((path, bytes));
            }
        }
    }
    out
}

/// Every form in which text could sit in a JSON file: the raw bytes, and every string value that
/// decodes as base64 (the sealed `inner` fields are base64, so a plain search cannot see inside).
fn visible_forms(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut forms = vec![bytes.to_vec()];
    fn walk(value: &Value, forms: &mut Vec<Vec<u8>>) {
        match value {
            Value::String(text) => {
                for engine in [
                    &base64::engine::general_purpose::STANDARD,
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                ] {
                    if let Ok(decoded) = engine.decode(text) {
                        forms.push(decoded);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, forms)),
            Value::Object(map) => map.values().for_each(|item| walk(item, forms)),
            _ => {}
        }
    }
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        walk(&value, &mut forms);
    }
    forms
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// No state file of the node (outbox, inbox, session files, counters ...) holds the text, in any
/// of the forms above.
fn assert_no_plaintext_at_rest(peer: &Peer, text: &str) {
    for (path, bytes) in all_files(&peer.dir.0) {
        for form in visible_forms(&bytes) {
            assert!(
                !contains(&form, text.as_bytes()),
                "{} holds the plaintext",
                path.display()
            );
        }
    }
}

// ----- the first flight with a hello key ------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hello_first_flight_is_secure_readable_and_leaves_no_plaintext_at_rest() {
    let (a, b) = secure_pair().await;
    let secret = "first flight text 🔒 unique-9f3a1c-zzqx";
    let hello_before = session_file(&b, a.id)["issued"][0]["id"].as_u64().unwrap();
    let hello_used = session_file(&a, b.id)["peer_hello"]["id"].as_u64().unwrap();
    let queued = queue(&a, &b, secret).await;
    assert_eq!(queued["first_flight"], "hello");
    assert_eq!(queued["kind"], "message");
    let id = uuid_of(&queued["message_id"]);
    wait_for_outbox(a.node(), id, "delivered").await;
    // The outbox says delivered before A counts the receipt and commits it; on one CPU the counters
    // below could still be behind (E-25). The commit comes last, so wait for it.
    wait_applied(&a, 1).await;
    wait_received(&b, 1).await;
    assert_eq!(received(&b), vec![secret.to_string()]);

    // The legacy event carries the text as always; the inbox read path returns it.
    assert_eq!(read(&b, id).await["text"], secret);
    assert_eq!(inbox_entries(&b).len(), 1);

    // Events and counters on both sides.
    let started = a.events_named("session_started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["details"]["first_flight"], "hello");
    assert_eq!(started[0]["details"]["role"], "initiator");
    assert_eq!(a.queued_events_with_first_flight(), 1);
    let started = b.events_named("session_started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["details"]["first_flight"], "hello");
    assert_eq!(started[0]["details"]["role"], "responder");
    assert_eq!(counter(&a, "secure_sent"), 1);
    assert_eq!(counter(&b, "secure_received"), 1);
    assert_eq!(counter(&b, "delivered_texts"), 1);
    assert_eq!(counter(&b, "undecryptable"), 0);
    let a_hellos = a.queued_hellos().len() as u64;
    assert!(
        (1..=2).contains(&a_hellos),
        "bounded startup hellos: {a_hellos}"
    );
    assert_eq!(counter(&a, "receipts"), a_hellos + 1); // startup hello(s) and this message

    // The sessions request.
    // Slice 3b: B's receipt is a Secure message, so A's session is already established and A has
    // seen a Secure message from B (in slice 3a this row still said `started` / false).
    let row = session_row(&a, &b);
    assert_eq!(row["conversation"], "secure");
    assert_eq!(row["session"], "established");
    assert_eq!(row["first_flight"], "hello");
    assert_eq!(row["peer_secure_seen"], true);
    let row = session_row(&b, &a);
    assert_eq!(row["conversation"], "secure");
    assert_eq!(row["session"], "established");
    assert_eq!(row["first_flight"], "hello");
    assert_eq!(row["peer_secure_seen"], true);

    // The hello key that was used is deleted on the receiver and a replacement was issued; the
    // sender's stored copy of the peer's hello was consumed.
    let file = session_file(&b, a.id);
    let issued = file["issued"].as_array().unwrap();
    assert_eq!(issued.len(), 1, "{file}");
    assert!(issued[0]["id"].as_u64().unwrap() > hello_before);
    // (The replacement may already have arrived: then it is a newer key than the one used.)
    let held = &session_file(&a, b.id)["peer_hello"];
    assert!(
        held.is_null() || held["id"].as_u64().unwrap() > hello_used,
        "{held}"
    );
    // The replacement is offered to the peer by the hello driver.
    wait_until("the replacement hello to arrive", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_hello_id
            .is_some_and(|id| id > hello_before)
    })
    .await;

    // Nothing at rest holds the plaintext, in any decoded form (the inner payload is sealed).
    assert_no_plaintext_at_rest(&a, secret);
    assert_no_plaintext_at_rest(&b, secret);
    let outbox_file = fs::read_to_string(a.dir.0.join("control.sock.outbox.json")).unwrap();
    assert!(
        outbox_file.contains("\"inner\""),
        "the outbox keeps the sealed inner"
    );
    let inbox_file = fs::read_to_string(b.dir.0.join("control.sock.inbox.json")).unwrap();
    assert!(inbox_file.contains("\"inner\"") && inbox_file.contains("\"label\""));
}

impl Peer {
    fn queued_events_with_first_flight(&self) -> usize {
        self.events_named("queued")
            .iter()
            .filter(|e| e["details"].get("first_flight").is_some())
            .count()
    }
}

// ----- injection helpers: build envelopes with the real send helper, deliver them by hand ------

/// What `send` or `queue` would put on the wire for this text (the real `prepare_text`), without
/// sending it: the test delivers it, repeats it or reorders it itself.
async fn packet(from: &Peer, to: &Peer, text: &str) -> Envelope {
    from.state()
        .prepare_text(
            to.id,
            to.key,
            Payload::text(text.into(), None, 0),
            &Destination::Direct,
        )
        .await
        .unwrap()
        .packet
}

async fn inject(to: &Peer, envelope: &Envelope) -> Result<()> {
    to.state().received(envelope.clone()).await
}

/// How many plain receipts for `id` reached `sender` (it has no outbox entry for an injected
/// message, so each shows as an `ignored_receipt` event naming the original id).
fn receipts_for(sender: &Peer, id: Uuid) -> usize {
    sender
        .events_named("ignored_receipt")
        .iter()
        .filter(|e| e["details"]["message_id"] == json!(id))
        .count()
}

/// Byte comparison that never prints the (secret, large) contents.
#[track_caller]
fn assert_same(left: &[u8], right: &[u8], what: &str) {
    assert!(left == right, "{what}: the bytes differ");
}

/// Wait until the hello driver finished the replacement cycle after a hello key was consumed:
/// `me` issued up to key id `hellos`, no hello or first-hello re-offer is still waiting, and the
/// newest key is receipted and cleared. Without this, a byte comparison of a session file would
/// see the driver's own bookkeeping.
async fn settle_hellos(me: &Peer, other: &Peer, hellos: usize) {
    let hello_entries = || {
        me.outbox_entries()
            .iter()
            .filter(|entry| entry["kind"] == "hello")
            .count()
    };
    let newest_id = || {
        fs::read_to_string(me.sessions_dir().join(format!("{}.json", other.id)))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|file| {
                file["issued"]
                    .as_array()
                    .and_then(|keys| keys.last())
                    .and_then(|key| key["id"].as_u64())
            })
    };
    wait_until("the hello driver to finish", || {
        let view = me.state().sessions.as_ref().unwrap().view(other.id);
        newest_id().is_some_and(|id| id >= hellos as u64)
            && hello_entries() == 0
            && !view.reoffer_hello
            && view.newest_acked
    })
    .await;
}

/// Wait until `me` has queued its own hello key for `other` and recorded the envelope in its
/// session file (E-32). The hello driver writes that file by itself, at its own moment. A test
/// that edits the file by hand, or compares its bytes, must wait for this write first: an edit
/// made before it can be overwritten (the node then never sees the arranged state), and a byte
/// snapshot taken before it is out of date. When `me` has no route to `other` the hello entry never
/// clears, so this is the earliest point at which the file is quiet.
async fn wait_own_hello_recorded(me: &Peer, other: &Peer) {
    wait_until("the own hello to be queued and recorded", || {
        session_file(me, other.id)["issued"]
            .as_array()
            .is_some_and(|keys| {
                !keys.is_empty()
                    && keys
                        .iter()
                        .all(|key| key["envelopes"].as_array().is_some_and(|e| !e.is_empty()))
            })
    })
    .await;
}

fn session_bytes(peer: &Peer, contact: NodeId) -> Vec<u8> {
    fs::read(peer.sessions_dir().join(format!("{contact}.json"))).unwrap()
}

/// The raw bytes of a state file (empty while the file does not exist yet).
fn raw_state(peer: &Peer, name: &str) -> Vec<u8> {
    fs::read(peer.dir.0.join(format!("control.sock.{name}.json"))).unwrap_or_default()
}

fn edit_session_file(peer: &Peer, contact: NodeId, change: impl FnOnce(&mut Value)) {
    let path = peer.sessions_dir().join(format!("{contact}.json"));
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut file);
    fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
}

fn header_of(envelope: &Envelope, receiver: &Peer, sender: &Peer) -> ratchet::Header {
    receiver
        .state()
        .identity
        .open(sender.key, envelope)
        .unwrap()
        .decode_secure()
        .unwrap()
        .0
}

// ----- conversations --------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_rides_the_same_session_and_several_messages_go_both_ways() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "a1 first").await;
    // B has a session now: its reply starts nothing (no first_flight) and reaches A.
    let reply = deliver(&b, &a, "b1 reply").await;
    assert!(reply.get("first_flight").is_none(), "{reply}");
    for text in ["a2", "a3"] {
        let queued = deliver(&a, &b, text).await;
        assert!(queued.get("first_flight").is_none(), "{queued}");
    }
    deliver(&b, &a, "b2").await;
    deliver(&a, &b, "a4").await;
    wait_received(&b, 4).await;
    wait_received(&a, 2).await;
    assert_eq!(received(&b), ["a1 first", "a2", "a3", "a4"]);
    assert_eq!(received(&a), ["b1 reply", "b2"]);
    // One session per side, started once; A's side is established by B's reply.
    assert_eq!(a.events_named("session_started").len(), 1);
    assert_eq!(b.events_named("session_started").len(), 1);
    assert_eq!(session_row(&a, &b)["session"], "established");
    assert_eq!(session_row(&b, &a)["session"], "established");
    assert_eq!(counter(&a, "secure_sent"), 4);
    assert_eq!(counter(&b, "secure_sent"), 2);
    assert_eq!(counter(&a, "secure_received"), 2);
    assert_eq!(counter(&b, "secure_received"), 4);
    // Receipts stay plain in slice 3a: every message was confirmed by a plain receipt.
    // (B also queued one replacement Hello when A's first flight consumed its key, and either
    // side may have queued one E-123 first-hello re-offer.)
    wait_until("the receipts", || {
        let a_hellos = a.queued_hellos().len() as u64;
        let b_hellos = b.queued_hellos().len() as u64;
        (1..=2).contains(&a_hellos)
            && (2..=3).contains(&b_hellos)
            && counter(&a, "receipts") == a_hellos + 4
            && counter(&b, "receipts") == b_hellos + 2
    })
    .await;
    // A later first-flight is impossible: A's messages after the reply carry no init block.
    let again = queue(&a, &b, "a5").await;
    assert!(again.get("first_flight").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn out_of_order_and_lost_messages_are_decrypted_from_skipped_keys() {
    let (a, b) = secure_pair().await;
    let first = packet(&a, &b, "m0").await;
    inject(&b, &first).await.unwrap();
    // B answers so A leaves the first flight; then A sends five messages of which two arrive late
    // and one never arrives.
    let reply = packet(&b, &a, "r0").await;
    inject(&a, &reply).await.unwrap();
    let (m1, m2, m3, m4, m5) = (
        packet(&a, &b, "m1").await,
        packet(&a, &b, "m2").await,
        packet(&a, &b, "m3").await,
        packet(&a, &b, "m4").await,
        packet(&a, &b, "m5").await,
    );
    for envelope in [&m3, &m1, &m5] {
        inject(&b, envelope).await.unwrap();
    }
    // m2 arrives late (its key was stored), m4 is lost for now and arrives much later.
    inject(&b, &m2).await.unwrap();
    assert_eq!(received(&b), ["m0", "m3", "m1", "m5", "m2"]);
    inject(&b, &m4).await.unwrap();
    assert_eq!(received(&b).last().unwrap(), "m4");
    assert_eq!(inbox_entries(&b).len(), 6);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // A message the sender used but the receiver never got leaves only a skipped key behind and
    // changes nothing else: drop m7 on the way, deliver m8.
    let (_m6, _m7, m8) = (
        packet(&a, &b, "m6").await,
        packet(&a, &b, "m7").await,
        packet(&a, &b, "m8").await,
    );
    inject(&b, &m8).await.unwrap();
    assert_eq!(received(&b).last().unwrap(), "m8");
    assert_eq!(received(&b).len(), 7);
    assert_eq!(inbox_entries(&b).len(), 7);
}

/// How many times `receiver` sent a stored receipt again (slice 3b: a duplicate is answered with
/// the stored Secure receipt inside a Redelivery wrapper, which the sender treats as a duplicate:
/// it no longer shows as a second `ignored_receipt` event at the sender).
fn resent(receiver: &Peer) -> u64 {
    counter(receiver, "receipts_resent")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicates_of_an_envelope_a_wrapper_and_a_request_change_nothing_and_are_answered_with_the_stored_receipt()
 {
    let (a, b) = secure_pair().await;
    let first = packet(&a, &b, "once only").await;
    let id = first.id;
    inject(&b, &first).await.unwrap();
    wait_until("the first receipt", || receipts_for(&a, id) == 1).await;
    settle_hellos(&b, &a, 2).await;
    settle_acks(&a, &b).await;
    let (sessions_before, inbox_before) = (session_bytes(&b, a.id), raw_state(&b, "inbox"));
    let duplicates_before = counter(&b, "duplicates");
    assert_eq!(resent(&b), 0);
    assert_eq!(counter(&b, "secure_receipts_sent"), 1, "one receipt minted");

    // 1. The same envelope again.
    inject(&b, &first).await.unwrap();
    wait_until("a first resend", || resent(&b) == 1).await;
    assert_same(&session_bytes(&b, a.id), &sessions_before, "session");
    assert_same(&raw_state(&b, "inbox"), &inbox_before, "inbox");

    // 2. The same envelope with a changed hop budget (a different path).
    let mut moved = first.clone();
    moved.remaining_hops = 3;
    inject(&b, &moved).await.unwrap();
    wait_until("a second resend", || resent(&b) == 2).await;

    // 3. A Redelivery wrapper (fresh outer envelope id) around the unchanged original.
    let wrapper = a
        .state()
        .identity
        .seal(
            b.key,
            Payload::Redelivery {
                packet: first.clone(),
            },
        )
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_until("a third resend", || resent(&b) == 3).await;
    assert_eq!(b.events_named("redelivery_received").len(), 1);

    // 4. A plain receipt request for it is answered from the inbox record, with the stored receipt.
    let request = a
        .state()
        .identity
        .seal(b.key, Payload::ReceiptRequest { message_id: id })
        .unwrap();
    inject(&b, &request).await.unwrap();
    wait_until("a fourth resend", || resent(&b) == 4).await;
    assert_eq!(
        b.events_named("receipt_requested").last().unwrap()["details"]["known"],
        true
    );

    // Nothing was stored twice, the session and the inbox are byte-identical throughout, no new
    // receipt was ever minted, and every resend carried the same stored receipt.
    assert_eq!(received(&b), ["once only"]);
    assert_eq!(inbox_entries(&b).len(), 1);
    assert_same(&session_bytes(&b, a.id), &sessions_before, "session");
    assert_same(&raw_state(&b, "inbox"), &inbox_before, "inbox");
    assert_eq!(counter(&b, "secure_received"), 1);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert!(counter(&b, "duplicates") >= duplicates_before + 3);
    let resends = b.events_named("receipt_resent");
    assert_eq!(resends.len(), 4);
    assert!(resends.iter().all(|e| e["details"]["receipt_id"]
        == resends[0]["details"]["receipt_id"]
        && e["details"]["message_id"] == json!(id)));
    // A already applied that receipt: the resends are duplicates there (no second confirmation,
    // no reset, no error).
    sleep(Duration::from_millis(300)).await;
    assert_eq!(receipts_for(&a, id), 1);
    assert_eq!(counter(&a, "undecryptable"), 0);

    // A replayed first flight is a duplicate and never replaces the session, also once the
    // owner forgot the message (no receipt then, as for plain text).
    let forget = b
        .node()
        .request(Request::InboxForget {
            message_id: id,
            source: None,
            channel: None,
        })
        .await;
    assert!(forget.ok);
    let sessions_after_forget = session_bytes(&b, a.id);
    inject(&b, &first).await.unwrap();
    let wrapper2 = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: first })
        .unwrap();
    inject(&b, &wrapper2).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(resent(&b), 4, "a forgotten message is not receipted");
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert_same(&session_bytes(&b, a.id), &sessions_after_forget, "session");
    assert_eq!(received(&b), ["once only"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // A duplicate never causes a reset.
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(counter(&b, "resets_suppressed"), 0);
}

// ----- first flights that are not the ordinary hello case ------------------------------------
// None of these is reachable by waiting in slice 3a (a hello arrives within milliseconds, and a
// session is never lost), so each one is ARRANGED by editing the sender's private session file
// while it is quiet. The node reloads the file from disk on every operation.

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_flight_without_a_hello_key_is_the_fallback_and_is_still_readable() {
    let (a, b) = secure_pair().await;
    // Arrangement: A has no hello key from B (as when the hello never arrived).
    edit_session_file(&a, b.id, |file| file["peer_hello"] = Value::Null);
    let key_before = session_file(&b, a.id)["issued"][0]["id"].as_u64().unwrap();
    let queued = queue(&a, &b, "no hello, so weak window").await;
    assert_eq!(queued["first_flight"], "fallback");
    wait_for_outbox(a.node(), uuid_of(&queued["message_id"]), "delivered").await;
    wait_received(&b, 1).await;
    assert_eq!(received(&b), ["no hello, so weak window"]);
    // B's hello key was NOT consumed (the first flight named none) and no replacement was issued.
    let file = session_file(&b, a.id);
    assert_eq!(file["issued"].as_array().unwrap().len(), 1);
    assert_eq!(file["issued"][0]["id"].as_u64().unwrap(), key_before);
    assert_eq!(file["sessions"][0]["first_flight"], "fallback");
    assert_eq!(session_row(&a, &b)["first_flight"], "fallback");
    assert_eq!(
        a.events_named("session_started")[0]["details"]["first_flight"],
        "fallback"
    );
    assert_eq!(
        b.events_named("session_started")[0]["details"]["first_flight"],
        "fallback"
    );
    assert_eq!(a.queued_events_with_first_flight(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_flight_naming_a_deleted_hello_key_is_undecryptable_and_changes_nothing() {
    let (a, b) = secure_pair().await;
    // Arrangement: A holds a hello id that B never issued (as if B had deleted that key).
    edit_session_file(&a, b.id, |file| {
        let id = file["peer_hello"]["id"].as_u64().unwrap();
        file["peer_hello"]["id"] = json!(id + 1000);
    });
    let envelope = packet(&a, &b, "names a deleted key").await;
    let (sessions, inbox) = (session_bytes(&b, a.id), raw_state(&b, "inbox"));
    inject(&b, &envelope).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    let events = b.events_named("undecryptable");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["details"]["reason"], "unknown_hello");
    assert_eq!(events[0]["details"]["contact"], json!(a.id));
    assert_eq!(counter(&b, "undecryptable"), 1);
    assert_same(&session_bytes(&b, a.id), &sessions, "session");
    assert_same(&raw_state(&b, "inbox"), &inbox, "inbox");
    // No receipt for the message itself; since slice 4a a SessionReset asks A to start over
    // (once: the replay below is rate limited).
    assert_eq!(receipts_for(&a, envelope.id), 0);
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert!(received(&b).is_empty());
    // Replaying it is just as undecryptable and just as harmless.
    inject(&b, &envelope).await.unwrap();
    assert_eq!(counter(&b, "undecryptable"), 2);
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(counter(&b, "resets_suppressed"), 1);
    assert_same(&session_bytes(&b, a.id), &sessions, "session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_flight_while_the_session_is_established_creates_a_pending_restart() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "ordinary").await;
    deliver(&b, &a, "answer").await;
    // The receipts of both texts change the session files (slice 3b): let them all land before
    // the file is edited below.
    wait_applied(&a, 1).await;
    wait_minted(&a, 1).await;
    wait_applied(&b, 1).await;
    settle_hellos(&b, &a, 2).await;
    let active_before = session_file(&b, a.id)["active"].clone();
    // Arrangement: A lost its sessions (a wiped state), so its next send is a new first flight.
    edit_session_file(&a, b.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
    let envelope = packet(&a, &b, "a new first flight").await;
    assert!(header_of(&envelope, &b, &a).init.is_some());
    inject(&b, &envelope).await.unwrap();
    wait_until("pending restart event", || {
        b.events_named("session_restart_pending").len() == 1
    })
    .await;
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(counter(&b, "restarts_pending"), 1);
    assert_eq!(counter(&b, "restarts_promoted"), 0);
    assert_eq!(received(&b), ["ordinary", "a new first flight"]);
    let texts = b.events_named("text_received");
    assert_eq!(texts[1]["details"]["unconfirmed"], json!(true));
    assert_eq!(session_file(&b, a.id)["active"], active_before);
    assert!(!session_row(&b, &a)["restart_pending"].is_null());
}

/// Start A's session to B with the real store calls (B's hello key if A holds one), the way
/// `prepare_text` does, but leave the encrypting to the test.
async fn start_by_hand(a: &Peer, b: &Peer) {
    let state = a.state();
    let sessions = state.sessions.as_ref().unwrap();
    let guard = sessions.lock(b.id).await.unwrap();
    let hello = sessions.peer_hello_locked(&guard).unwrap();
    let session = ratchet::start_session(
        &state.identity,
        b.key,
        hello,
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let init = session.init().unwrap();
    sessions
        .begin_session_initiator_locked(
            &guard,
            &session,
            FirstFlight::Hello,
            init.ek_pub,
            outbox::now_ms().unwrap(),
        )
        .unwrap();
}

/// A real ratchet message of A's active session to B carrying exactly `plaintext` (the bytes of
/// the inner message, which the test may make invalid), sealed under the envelope id `outer`.
async fn seal_by_hand(a: &Peer, b: &Peer, plaintext: &[u8], outer: Uuid) -> Envelope {
    let state = a.state();
    let sessions = state.sessions.as_ref().unwrap();
    let sealed = {
        let guard = sessions.lock(b.id).await.unwrap();
        sessions.encrypt_locked(&guard, plaintext).unwrap()
    };
    state
        .identity
        .seal_with_id(
            b.key,
            Payload::secure(&sealed.header, &sealed.ciphertext),
            outer,
        )
        .unwrap()
}

// ----- nodes with the switch off --------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_on_and_switch_off_nodes_exchange_plain_text_receipts_and_redeliveries() {
    let (a, b) = pair(true, false).await;
    sleep(Duration::from_millis(500)).await;
    // A never learned that B speaks the protocol (an off node sends no hello): plain, no session.
    let queued = deliver(&a, &b, "plain to an old node").await;
    assert!(queued.get("first_flight").is_none());
    let queued = deliver(&b, &a, "plain from an old node").await;
    assert!(queued.get("first_flight").is_none());
    wait_received(&b, 1).await;
    wait_received(&a, 1).await;
    // A redelivery wrapper of a plain original: stored once, receipted twice.
    let original = packet(&a, &b, "plain original").await;
    inject(&b, &original).await.unwrap();
    let wrapper = a
        .state()
        .identity
        .seal(
            b.key,
            Payload::Redelivery {
                packet: original.clone(),
            },
        )
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_until("both receipts", || receipts_for(&a, original.id) == 2).await;
    assert_eq!(received(&b), ["plain to an old node", "plain original"]);
    for peer in [&a, &b] {
        for name in [
            "secure_sent",
            "secure_received",
            "secure_ignored",
            "undecryptable",
        ] {
            assert_eq!(counter(peer, name), 0, "{name}");
        }
        assert_eq!(counter(peer, "plain_after_secure"), 0);
    }
    assert!(!b.sessions_dir().exists());
    // A's own state shows a plain conversation.
    assert_eq!(session_row(&a, &b)["conversation"], "plain");
    assert_eq!(session_row(&a, &b)["session"], "none");
    assert!(
        inbox_entries(&a)
            .iter()
            .all(|e| e.get("plain_after_secure").is_none())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_switch_off_node_receiving_secure_ignores_it_and_sends_no_receipt() {
    let (a, b) = pair(true, false).await;
    sleep(Duration::from_millis(400)).await;
    // Arrangement: A believes B speaks the protocol (it never does: B is off; this is the
    // defensive path), so A builds a Secure message.
    a.state()
        .sessions
        .as_ref()
        .unwrap()
        .record_peer_hello(b.id, 1, [7; 32], Uuid::new_v4(), outbox::now_ms().unwrap())
        .await
        .unwrap();
    let envelope = packet(&a, &b, "to a node that cannot read it").await;
    assert!(matches!(
        a.state().identity.open(b.key, &envelope).unwrap_err(),
        pathweft_core::Error::WrongRecipient
    ));
    inject(&b, &envelope).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert_eq!(counter(&b, "secure_ignored"), 1);
    assert_eq!(b.events_named("secure_ignored").len(), 1);
    assert_eq!(
        b.events_named("secure_ignored")[0]["details"]["contact"],
        json!(a.id)
    );
    assert_eq!(receipts_for(&a, envelope.id), 0);
    assert_eq!(counter(&b, "delivered_texts"), 0);
    assert_eq!(counter(&b, "receipts"), 0);
    assert!(inbox_entries(&b).is_empty());
    assert!(!b.sessions_dir().exists());
    assert!(received(&b).is_empty());
}

/// E-42 review: with the switch turned off after hellos were exchanged, the contact keeps sending
/// `Secure` messages (it has no way to know). The off node ignores them and sends no receipt, so
/// the sender's message waits; once the owner turns the switch back on, the saved session is
/// still there and the same message is delivered. There is no fallback to plain while off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_forward_secrecy_off_and_on_again_strands_then_delivers_an_established_contacts_messages()
 {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "before").await;
    assert_eq!(received(&b), vec!["before".to_string()]);
    // E-32: let the SessionAck owed after "before" reach B while its switch is still on, so the
    // secure_ignored wait below can only be satisfied by the message queued while off (otherwise
    // the ack can arrive after B restarts off and satisfy it early).
    settle_acks(&a, &b).await;

    // Off: B restarts with the switch off. A is untouched and still believes B speaks the protocol.
    b.stop().await;
    b.start_direct(&[&a], false).await;
    // E-32 (D-51): shorten the receipt wait BEFORE queueing the message. The outbox worker asks
    // for this value when it computes its sleep after the attempt; changing it while the copy is
    // already in flight does not wake the worker, which keeps sleeping for the old 10 s wait, so
    // under load the test's 5 s wait could expire with the row still in_flight (one failure in
    // three full workspace runs on office-linux; 5 of 40 loaded solo runs on 15 Dec).
    a.state().outbox.lock().unwrap().set_receipt_wait_ms(500);
    let queued = queue(&a, &b, "while off").await;
    let id = uuid_of(&queued["message_id"]);
    wait_until("B to ignore the Secure message", || {
        counter(&b, "secure_ignored") >= 1
    })
    .await;
    assert_eq!(
        received(&b),
        vec!["before".to_string()],
        "nothing new is received while off"
    );
    assert_eq!(counter(&b, "delivered_texts"), 0);
    assert_eq!(receipts_for(&a, id), 0);
    assert_eq!(inbox_entries(&b).len(), 1, "only the message from before");
    assert!(
        b.sessions_dir().exists(),
        "the saved session survives the switch"
    );

    // On again: the session is intact and A's waiting message is delivered. A's copy is in flight
    // and is recovered after the shortened receipt wait above; the 30 s deadline is the E-32
    // test-only scheduling allowance (D-51).
    b.stop().await;
    b.start_direct(&[&a], true).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    wait_received(&b, 2).await;
    assert_eq!(
        received(&b),
        vec!["before".to_string(), "while off".to_string()]
    );
    // And the conversation continues on the same secure session in both directions.
    deliver(&b, &a, "after").await;
    assert!(received(&a).contains(&"after".to_string()));
}

// ----- plain after secure ---------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_message_after_a_secure_one_is_stored_receipted_and_flagged() {
    // A's plain message is made before B's hello arrives (A does not yet know B speaks); the
    // Secure one after. Both then reach B, the Secure one first.
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_direct(&[&b], true).await;
    let older_plain = packet(&a, &b, "older plain entry").await;
    assert!(matches!(
        b_free_open(&a, &older_plain, &b),
        Payload::Text { .. }
    ));
    b.start_direct(&[&a], true).await;
    wait_until("B's hello", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_speaks_protocol
    })
    .await;
    let newer_secure = packet(&a, &b, "newer secure message").await;
    assert!(matches!(
        b.state().identity.open(a.key, &newer_secure).unwrap(),
        Payload::Secure { .. }
    ));
    // B's own plain message for A, made when B did not know A speaks: A has seen no Secure
    // message from B (only a session record exists), so it is NOT flagged there.
    let b_plain = b
        .state()
        .identity
        .seal(a.key, Payload::text("b plain".into(), None, 0))
        .unwrap();

    // B's plain message reaches A FIRST: since slice 3b B's receipt for the Secure text is itself a
    // Secure message from B, so A would flag a plain message of B that arrives after it.
    inject(&a, &b_plain).await.unwrap();
    wait_until("B's plain message to be receipted", || {
        receipts_for(&b, b_plain.id) == 1
    })
    .await;
    inject(&b, &newer_secure).await.unwrap();
    inject(&b, &older_plain).await.unwrap();
    wait_until("the receipts", || {
        receipts_for(&a, newer_secure.id) == 1
            && receipts_for(&a, older_plain.id) == 1
            && receipts_for(&b, b_plain.id) == 1
    })
    .await;
    assert_eq!(received(&b), ["newer secure message", "older plain entry"]);
    assert_eq!(received(&a), ["b plain"]);
    let entries = inbox_entries(&b);
    assert_eq!(entries.len(), 2);
    let flagged: Vec<_> = entries
        .iter()
        .filter(|e| e["plain_after_secure"] == true)
        .collect();
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0]["message_id"], json!(older_plain.id));
    assert_eq!(counter(&b, "plain_after_secure"), 1);
    assert_eq!(
        b.events_named("plain_after_secure")[0]["details"]["message_id"],
        json!(older_plain.id)
    );
    let plain_event = b
        .events_named("text_received")
        .into_iter()
        .find(|e| e["details"]["text"] == "older plain entry")
        .unwrap();
    assert_eq!(plain_event["details"]["plain_after_secure"], true);
    let secure_event = b
        .events_named("text_received")
        .into_iter()
        .find(|e| e["details"]["text"] == "newer secure message")
        .unwrap();
    assert!(secure_event["details"].get("plain_after_secure").is_none());
    // The other direction: nothing flagged, nothing counted.
    assert!(
        inbox_entries(&a)
            .iter()
            .all(|e| e.get("plain_after_secure").is_none())
    );
    assert_eq!(counter(&a, "plain_after_secure"), 0);
    // Slice 3b widened the trigger at A: B's Secure receipt is a Secure message from B, so a plain
    // message of B that arrives AFTER A applied it is flagged (3a: never, receipts were plain).
    wait_applied(&a, 1).await;
    let b_plain_again = b
        .state()
        .identity
        .seal(a.key, Payload::text("b plain again".into(), None, 0))
        .unwrap();
    inject(&a, &b_plain_again).await.unwrap();
    assert_eq!(counter(&a, "plain_after_secure"), 1);
    assert_eq!(
        inbox_entries(&a)
            .iter()
            .filter(|e| e["plain_after_secure"] == true)
            .count(),
        1
    );
    // Still readable through the inbox read path.
    assert_eq!(read(&b, older_plain.id).await["text"], "older plain entry");
    assert_eq!(
        read(&b, newer_secure.id).await["text"],
        "newer secure message"
    );
}

/// Open an envelope for a receiver that is not started (its node is not running): through a copy
/// of its identity file.
fn b_free_open(sender: &Peer, envelope: &Envelope, receiver: &Peer) -> Payload {
    storage::load_identity(&receiver.dir.0.join("identity.json"))
        .unwrap()
        .open(sender.key, envelope)
        .unwrap()
}

// ----- limits ---------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_950_sends_since_the_last_receive_a_send_is_refused_until_the_peer_writes_back() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "the one that starts it").await;
    wait_applied(&a, 1).await;
    settle_hellos(&b, &a, 2).await;
    settle_acks(&a, &b).await;
    // Arrangement: 950 real sends would take minutes and prove nothing more; the counter lives
    // in A's private session file, so it is set there (the store tests count real sends).
    edit_session_file(&a, b.id, |file| {
        file["sessions"][0]["sends_since_last_receive"] = json!(950);
    });
    let before = session_bytes(&a, b.id);
    let entries = a.outbox_entries().len();
    for request in [
        Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "refused".into(),
            ttl_ms: 60_000,
        },
        Request::Send {
            reply: None,
            channel: None,
            to: b.id,
            message: "refused too".into(),
            timeout_ms: 500,
        },
    ] {
        let response = a.node().request(request).await;
        assert!(!response.ok);
        assert!(
            response.error.unwrap().contains("session is full"),
            "the app is told why"
        );
    }
    assert_eq!(counter(&a, "session_full"), 2);
    assert_eq!(a.events_named("session_full").len(), 2);
    assert_eq!(
        a.events_named("session_full")[0]["details"]["contact"],
        json!(b.id)
    );
    assert_same(&session_bytes(&a, b.id), &before, "session");
    assert_eq!(a.outbox_entries().len(), entries, "no half-written entry");
    assert_eq!(counter(&a, "secure_sent"), 1);
    // The peer writes back; the receive resets the counter and A may send again.
    deliver(&b, &a, "I am here").await;
    deliver(&a, &b, "back to normal").await;
    wait_received(&b, 2).await;
    assert_eq!(received(&b), ["the one that starts it", "back to normal"]);
}

fn escape_heavy(bytes: usize) -> String {
    // Each control character is one byte of text and six bytes of JSON (`\u0001`).
    "\u{1}".repeat(bytes)
}

fn fake_relay() -> (MailboxRelay, Uuid) {
    (
        MailboxRelay {
            address: Some("127.0.0.1:9".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        },
        Uuid::new_v4(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_oversize_first_flight_is_refused_before_the_ratchet_advances_and_the_next_send_works() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "warm up").await;
    settle_hellos(&b, &a, 2).await;
    settle_acks(&a, &b).await;
    let (relay, label) = fake_relay();
    let before = session_bytes(&a, b.id);
    let entries = a.outbox_entries().len();
    // 512 control characters: an inner message of about 3.2 KB, a first flight of about 4.5 KB.
    // It would not fit the sealed mailbox copy (16 KiB), so the mailbox queue is refused.
    let response = a
        .node()
        .request(Request::QueueMailbox {
            reply: None,
            to: b.id,
            message: escape_heavy(512),
            relay,
            label,
            ttl_ms: 60_000,
            channel: None,
        })
        .await;
    assert!(!response.ok);
    eprintln!("oversize refusal: {}", response.error.as_ref().unwrap());
    assert_same(
        &session_bytes(&a, b.id),
        &before,
        "session: refused before the ratchet advanced",
    );
    assert_eq!(a.outbox_entries().len(), entries);
    assert_eq!(counter(&a, "secure_sent"), 1);
    // The same text without a mailbox copy is fine (it fits the outbox and a frame) and an
    // ordinary text still goes through on the same session.
    deliver(&a, &b, &escape_heavy(512)).await;
    deliver(&a, &b, "next send").await;
    wait_received(&b, 3).await;
    assert_eq!(received(&b).last().unwrap(), "next send");
    assert_eq!(received(&b)[1], escape_heavy(512));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_the_session_was_saved_is_a_clean_error_and_a_harmless_gap() {
    let (mut a, b) = secure_pair().await;
    deliver(&a, &b, "warm up").await;
    settle_hellos(&b, &a, 2).await;
    settle_acks(&a, &b).await;
    let before = session_bytes(&a, b.id);
    let entries = a.outbox_entries().len();
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterEncrypt);
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "lost number".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(!response.ok);
    assert!(response.error.unwrap().contains("simulated crash"));
    // The session moved on (the number is spent), the outbox holds no half entry, nothing leaked.
    assert!(session_bytes(&a, b.id) != before);
    assert_eq!(a.outbox_entries().len(), entries);
    assert_eq!(counter(&a, "secure_sent"), 1);
    // A restart (a real crash would have the same files): the spent number stays spent.
    let after_failure = session_bytes(&a, b.id);
    restart(&mut a, &[&b]).await;
    assert_same(
        &session_bytes(&a, b.id),
        &after_failure,
        "session across the restart",
    );
    // The next send takes the next number and the receiver reads it across the gap.
    let queued = deliver(&a, &b, "after the gap").await;
    let sent = a
        .outbox_entries()
        .into_iter()
        .find(|entry| entry["message_id"] == queued["message_id"])
        .unwrap();
    assert_eq!(sent["state"], "delivered");
    wait_received(&b, 2).await;
    assert_eq!(received(&b), ["warm up", "after the gap"]);
    let raw: Value = serde_json::from_slice(&raw_state(&a, "outbox")).unwrap();
    let wire: Envelope = serde_json::from_value(
        raw["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["packet"]["id"] == queued["message_id"])
            .unwrap()["packet"]
            .clone(),
    )
    .unwrap();
    // warm up was n = 0 (first flight). B's Secure receipt then carried a new ratchet key, so A's
    // next sending chain restarted at 0 (a DH step): A's automatic SessionAck (slice 4b-2) took
    // n = 0, the lost AfterEncrypt crash took n = 1, and this one is n = 2. Never a reused number
    // (the receiver read it across the gap above).
    assert_eq!(header_of(&wire, &b, &a).n, 2);
    // The failure left the lock free: concurrent sends still work.
    deliver(&a, &b, "and again").await;
}

/// The largest ASCII first flights, and how far escape-heavy text gets, measured with the real
/// helper (numbers in docs/protocol.md "Size bounds").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_ascii_512_byte_first_flight_fits_a_mailbox_copy_and_a_redelivery_wrapper() {
    let (a, b) = secure_pair().await;
    let channel: AppChannel = format!("org.example.{}", "a".repeat(64 - "org.example.".len()))
        .parse()
        .unwrap();
    for (name, payload) in [
        ("text", Payload::text("a".repeat(512), None, 0)),
        (
            "app text, 64-byte channel",
            Payload::text("a".repeat(512), Some(channel), 0),
        ),
    ] {
        let (relay, label) = fake_relay();
        let prepared = a
            .state()
            .prepare_text(
                b.id,
                b.key,
                payload,
                &Destination::Outbox {
                    ttl_ms: 60_000,
                    target: Some((relay, label)),
                },
            )
            .await
            .unwrap();
        // A real sealed mailbox copy of it.
        let deposit = Deposit::new(relay, label, b.key, &prepared.packet).unwrap();
        // A real redelivery wrapper around it fits the protected-plaintext bound and a frame.
        let wrapper = a
            .state()
            .identity
            .seal(
                b.key,
                Payload::Redelivery {
                    packet: prepared.packet.clone(),
                },
            )
            .unwrap();
        let frame = serde_json::to_vec(&wrapper).unwrap().len();
        assert!(frame <= wire::MAX_FRAME_BYTES);
        eprintln!(
            "first flight, 512 ASCII bytes ({name}): ciphertext {} bytes, envelope JSON {} bytes, \
             sealed mailbox copy {} bytes, redelivery wrapper ciphertext {} bytes (frame {frame})",
            prepared.packet.ciphertext.len(),
            serde_json::to_vec(&prepared.packet).unwrap().len(),
            deposit.copy.sealed.len(),
            wrapper.ciphertext.len(),
        );
        assert!(prepared.started.is_some());
        // Discard the session this probe started so the next probe starts a fresh first flight.
        edit_session_file(&a, b.id, |file| {
            file["sessions"] = json!([]);
            file["active"] = Value::Null;
        });
    }
    // Escape-heavy text: the largest run of control characters whose first flight still fits a
    // sealed mailbox copy (found with the same pre-check the send path runs).
    let state = a.state();
    let fits = |bytes: usize| {
        let inner = Inner::Text {
            sent_at_ms: 0,
            id: Uuid::new_v4(),
            text: escape_heavy(bytes),
            reply: None,
        }
        .to_bytes()
        .unwrap();
        let (relay, label) = fake_relay();
        state
            .precheck_secure(
                b.key,
                Uuid::new_v4(),
                inner.len(),
                &Destination::Outbox {
                    ttl_ms: 60_000,
                    target: Some((relay, label)),
                },
            )
            .is_ok()
    };
    assert!(fits(1) && !fits(512));
    let (mut low, mut high) = (1, 512);
    while high - low > 1 {
        let middle = (low + high) / 2;
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    eprintln!(
        "escape-heavy text: a first flight with a mailbox copy fits up to {low} control characters"
    );
    // `precheck_secure` builds its synthetic envelope with a random nonce, whose JSON decimal
    // array can be a few bytes shorter than the all-255 worst case (424); a shorter nonce can
    // let one more character fit. Reported for the product to pin `worst.nonce` too.
    assert!(
        (424..=425).contains(&low),
        "the measured crossover moved: {low}"
    );
    // And for the redelivery wrapper (worst-case digits), which a direct send may need later:
    // escape-heavy first flights beyond this size can only be redelivered by receipt query.
    let wrapper_fits = |bytes: usize| {
        let inner = Inner::Text {
            sent_at_ms: 0,
            id: Uuid::new_v4(),
            text: escape_heavy(bytes),
            reply: None,
        }
        .to_bytes()
        .unwrap();
        let header = ratchet::Header {
            ratchet_pub: [1; 32],
            pn: u32::MAX,
            n: u32::MAX,
            init: Some(ratchet::Init {
                ek_pub: [1; 32],
                hello_id: Some(u64::MAX),
            }),
        };
        let mut worst = state
            .identity
            .seal_with_id(
                b.key,
                Payload::secure(&header, &vec![0; inner.len() + 16]),
                Uuid::new_v4(),
            )
            .unwrap();
        worst.nonce.fill(255);
        worst.ciphertext.fill(255);
        state
            .identity
            .seal(b.key, Payload::Redelivery { packet: worst })
            .is_ok()
    };
    assert!(wrapper_fits(1) && !wrapper_fits(512));
    let (mut low, mut high) = (1, 512);
    while high - low > 1 {
        let middle = (low + high) / 2;
        if wrapper_fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    eprintln!(
        "escape-heavy text: a first flight fits a redelivery wrapper up to {low} control characters"
    );
    assert_eq!(low, 164, "the measured crossover moved");
    // The widest first flight of all (512 control characters in an app text with a 64-byte
    // channel, a first-flight header, every envelope byte three digits wide) fits the direct
    // frame and the discovery hop. `Frame::to_bytes` refuses a sealed hop over
    // `MAX_SEALED_HOP_BYTES`, and a hop is the 15-byte purpose, the envelope JSON and the 48 bytes
    // of sealed-box overhead; the 5895-byte ciphertext crossover pinned in `size_bounds.rs` is
    // the same bound.
    let widest_channel: AppChannel =
        format!("org.example.{}", "a".repeat(64 - "org.example.".len()))
            .parse()
            .unwrap();
    let inner = Inner::AppText {
        sent_at_ms: 0,
        id: Uuid::new_v4(),
        channel: widest_channel,
        text: escape_heavy(512),
    }
    .to_bytes()
    .unwrap();
    let header = ratchet::Header {
        ratchet_pub: [1; 32],
        pn: u32::MAX,
        n: u32::MAX,
        init: Some(ratchet::Init {
            ek_pub: [1; 32],
            hello_id: Some(u64::MAX),
        }),
    };
    let mut widest = state
        .identity
        .seal_with_id(
            b.key,
            Payload::secure(&header, &vec![0; inner.len() + 16]),
            Uuid::new_v4(),
        )
        .unwrap();
    widest.nonce.fill(255);
    widest.ciphertext.fill(255);
    let json = serde_json::to_vec(&widest).unwrap().len();
    eprintln!(
        "widest first flight: inner {} bytes, ciphertext {} bytes, envelope JSON {json} bytes",
        inner.len(),
        widest.ciphertext.len()
    );
    assert!(
        widest.ciphertext.len() <= 5895,
        "under the pinned hop crossover"
    );
    assert!(json <= wire::MAX_FRAME_BYTES, "fits a direct frame");
    assert!(
        15 + json + 48 <= pathweft_core::discovery::MAX_SEALED_HOP_BYTES,
        "fits a discovery hop"
    );
}

// ----- concurrency ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sends_to_a_contact_with_no_session_start_one_and_never_repeat_a_number() {
    let (a, b) = secure_pair().await;
    let state = a.state().clone();
    let mut tasks = Vec::new();
    let count = crate::outbox::WAITING_PER_CONTACT;
    for index in 0..count {
        let state = state.clone();
        let to = b.id;
        tasks.push(tokio::spawn(async move {
            state
                .queue_text(
                    to,
                    Payload::text(format!("concurrent {index}"), None, 0),
                    60_000,
                    None,
                )
                .await
        }));
    }
    let mut starters = 0;
    for task in tasks {
        let result = task.await.unwrap().expect("every concurrent send succeeds");
        starters += usize::from(result.get("first_flight").is_some());
    }
    assert_eq!(starters, 1, "exactly one send started the session");
    assert_eq!(a.events_named("session_started").len(), 1);
    let raw: Value = serde_json::from_slice(&raw_state(&a, "outbox")).unwrap();
    let numbers: HashSet<u32> = raw["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let envelope: Envelope = serde_json::from_value(entry["packet"].clone()).unwrap();
            header_of(&envelope, &b, &a).n
        })
        .collect();
    assert_eq!(numbers, (0..count as u32).collect::<HashSet<u32>>());
    // Every one of them reaches B through its own lock, none twice.
    wait_received(&b, count).await;
    let texts: HashSet<String> = received(&b).into_iter().collect();
    assert_eq!(texts.len(), count);
    assert_eq!(received(&b).len(), count);
}

// ----- crash simulation: every step of a receive ----------------------------------------------

/// Run one receive that "crashes" at `point`, restart the node, check what survived on disk
/// (raw bytes, before any operation could repair anything), deliver the same envelope again and
/// check that nothing was lost, stored twice or encrypted under a used key.
async fn crash_during_receive(point: CrashPoint) {
    let (a, mut b) = secure_pair().await;
    let key_id = session_file(&b, a.id)["issued"][0]["id"].as_u64().unwrap();
    let first = packet(&a, &b, "survives the crash").await;
    let id = first.id;
    *b.state().crash.lock().unwrap() = Some(point);
    let error = inject(&b, &first).await.unwrap_err();
    assert!(error.to_string().contains("simulated crash"), "{error:#}");
    assert!(receipts_for(&a, id) == 0);
    // The node is stopped (a crash), and the files are read raw BEFORE it starts again: the
    // startup would otherwise finish a half-done hello deletion itself.
    b.stop().await;

    // What the crash left behind, read raw.
    let file = session_file(&b, a.id);
    let holds_key = file["issued"]
        .as_array()
        .unwrap()
        .iter()
        .any(|key| key["id"].as_u64() == Some(key_id));
    let sessions = file["sessions"].as_array().unwrap().len();
    let inbox: Value =
        serde_json::from_slice(&raw_state(&b, "inbox")).unwrap_or(json!({"messages":[]}));
    let stored = inbox["messages"].as_array().unwrap().len();
    match point {
        CrashPoint::BeforeInboxSave => assert_eq!((stored, sessions, holds_key), (0, 0, true)),
        CrashPoint::AfterInboxSave => assert_eq!((stored, sessions, holds_key), (1, 0, true)),
        CrashPoint::BeforeHelloDeletion => assert_eq!((stored, sessions, holds_key), (1, 1, true)),
        CrashPoint::BeforeReceipt => assert_eq!((stored, sessions, holds_key), (1, 1, false)),
        other => unreachable!("not a receive step of a text: {other:?}"),
    }
    // Nothing was receipted before the crash point that precedes it.
    assert_eq!(receipts_for(&a, id), 0);
    b.start_direct(&[&a], true).await;

    // The sender's recovery re-delivers the same envelope.
    inject(&b, &first).await.unwrap();
    wait_until("the receipt", || receipts_for(&a, id) == 1).await;
    assert_eq!(inbox_entries(&b).len(), 1, "stored exactly once");
    // The app event is a notification, not the record (as for plain text): a crash after the
    // session commit and before the event leaves the message in the inbox, readable and
    // receipted, but its event is not emitted again for a duplicate.
    let texts = received(&b);
    if point == CrashPoint::BeforeHelloDeletion {
        assert!(texts.is_empty());
    } else {
        assert_eq!(texts, ["survives the crash"], "shown exactly once");
    }
    let file = session_file(&b, a.id);
    assert_eq!(file["sessions"].as_array().unwrap().len(), 1);
    assert!(
        file["issued"]
            .as_array()
            .unwrap()
            .iter()
            .all(|key| key["id"].as_u64() != Some(key_id)),
        "the consumed hello key is gone"
    );
    assert_eq!(read(&b, id).await["text"], "survives the crash");
    // The next message decrypts: no key was spent twice, nothing is stuck.
    let second = packet(&a, &b, "and then the next").await;
    inject(&b, &second).await.unwrap();
    assert_eq!(received(&b).last().unwrap(), "and then the next");
    assert_eq!(counter(&b, "undecryptable"), 0);
    settle_hellos(&b, &a, 2).await;
    settle_acks(&a, &b).await;
    // A third delivery of the first is still just a duplicate.
    let bytes = session_bytes(&b, a.id);
    inject(&b, &first).await.unwrap();
    assert_same(&session_bytes(&b, a.id), &bytes, "session");
    assert_eq!(inbox_entries(&b).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_before_the_inbox_save_loses_nothing() {
    crash_during_receive(CrashPoint::BeforeInboxSave).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_inbox_save_and_before_the_session_commit_stores_nothing_twice() {
    crash_during_receive(CrashPoint::AfterInboxSave).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_commit_and_before_the_hello_deletion_is_repaired() {
    crash_during_receive(CrashPoint::BeforeHelloDeletion).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_commit_and_before_the_receipt_is_answered_by_the_next_duplicate() {
    crash_during_receive(CrashPoint::BeforeReceipt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_inbox_is_a_temporary_failure_and_the_redelivery_succeeds_after_room_is_made() {
    let (a, b) = secure_pair().await;
    // Fill B's inbox (64 messages) with plain texts from A, then deliver a Secure one.
    for index in 0..64 {
        let plain = a
            .state()
            .identity
            .seal(b.key, Payload::text(format!("filler {index}"), None, 0))
            .unwrap();
        inject(&b, &plain).await.unwrap();
    }
    assert_eq!(inbox_entries(&b).len(), 64);
    let envelope = packet(&a, &b, "does not fit yet").await;
    let (sessions, inbox) = (session_bytes(&b, a.id), raw_state(&b, "inbox"));
    let error = inject(&b, &envelope).await.unwrap_err();
    assert!(error.to_string().contains("inbox full"), "{error:#}");
    assert_same(&session_bytes(&b, a.id), &sessions, "session untouched");
    assert_same(&raw_state(&b, "inbox"), &inbox, "inbox untouched");
    sleep(Duration::from_millis(200)).await;
    assert_eq!(receipts_for(&a, envelope.id), 0, "nothing acknowledged");
    // Forget one; the redelivery is stored and receipted.
    let id = uuid_of(&inbox_entries(&b)[0]["message_id"]);
    assert!(
        b.node()
            .request(Request::InboxForget {
                message_id: id,
                source: None,
                channel: None
            })
            .await
            .ok
    );
    inject(&b, &envelope).await.unwrap();
    wait_until("the receipt", || receipts_for(&a, envelope.id) == 1).await;
    assert_eq!(read(&b, envelope.id).await["text"], "does not fit yet");
}

/// E-15: a `Secure` message for an app whose inbox share is full is refused like a full inbox
/// (no receipt, session and inbox untouched), counted each time and reported once; after the app
/// forgets one, the redelivery is stored and receipted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_app_share_refuses_a_secure_message_until_the_app_makes_room() {
    let (a, b) = secure_pair().await;
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    for index in 0..16 {
        let plain = a
            .state()
            .identity
            .seal(
                b.key,
                Payload::text(format!("filler {index}"), Some(channel.clone()), 0),
            )
            .unwrap();
        inject(&b, &plain).await.unwrap();
    }
    let envelope = a
        .state()
        .prepare_text(
            b.id,
            b.key,
            Payload::text("does not fit yet".into(), Some(channel.clone()), 0),
            &Destination::Direct,
        )
        .await
        .unwrap()
        .packet;
    let (sessions, inbox) = (session_bytes(&b, a.id), raw_state(&b, "inbox"));
    for _ in 0..2 {
        let error = inject(&b, &envelope).await.unwrap_err();
        assert!(
            error.to_string().contains("app inbox share full"),
            "{error:#}"
        );
    }
    assert_same(&session_bytes(&b, a.id), &sessions, "session untouched");
    assert_same(&raw_state(&b, "inbox"), &inbox, "inbox untouched");
    assert_eq!(counter(&b, "app_share_refused"), 2);
    let full = b.events_named("inbox_app_share_full");
    assert_eq!(full.len(), 1, "reported once");
    assert_eq!(full[0]["details"]["channel"], "org.example.chat");
    assert_eq!(full[0]["details"]["reason"], "16 messages");
    // The person's own messages still fit.
    let own = a
        .state()
        .identity
        .seal(b.key, Payload::text("own".into(), None, 0))
        .unwrap();
    inject(&b, &own).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(receipts_for(&a, envelope.id), 0, "nothing acknowledged");
    let listed = b.node().request(Request::Inbox { channel: None }).await;
    let listed = listed.result.unwrap();
    assert_eq!(listed["shares"][0]["messages"], 16);
    assert_eq!(listed["shares"][0]["full"], true);
    assert_eq!(listed["app_places_left"], 32);
    let id = uuid_of(
        &b.node()
            .request(Request::Inbox {
                channel: Some(channel.clone()),
            })
            .await
            .result
            .unwrap()["entries"][0]["message_id"],
    );
    assert!(
        b.node()
            .request(Request::InboxForget {
                message_id: id,
                source: None,
                channel: Some(channel.clone()),
            })
            .await
            .ok
    );
    inject(&b, &envelope).await.unwrap();
    wait_until("the receipt", || receipts_for(&a, envelope.id) == 1).await;
    let stored = b
        .node()
        .request(Request::InboxRead {
            message_id: envelope.id,
            source: None,
            channel: Some(channel),
        })
        .await;
    assert_eq!(stored.result.unwrap()["text"], "does not fit yet");
}

/// E-15: an app message 7 days old is deleted by the expiry pass once the start grace is over;
/// the person is told by an event and a counter, the app by its inbox reply; the owner can delete
/// all of one app's messages at once (an uninstalled app).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_messages_expire_after_seven_days_and_an_uninstalled_app_is_cleared() {
    let (a, b) = secure_pair().await;
    let (chat, notes): (AppChannel, AppChannel) = (
        "org.example.chat".parse().unwrap(),
        "org.example.notes".parse().unwrap(),
    );
    for channel in [&chat, &chat, &notes, &notes] {
        let plain = a
            .state()
            .identity
            .seal(b.key, Payload::text("hi".into(), Some(channel.clone()), 0))
            .unwrap();
        inject(&b, &plain).await.unwrap();
    }
    let own = a
        .state()
        .identity
        .seal(b.key, Payload::text("own".into(), None, 0))
        .unwrap();
    inject(&b, &own).await.unwrap();
    // Inside the start grace an old message stays.
    b.state()
        .inbox
        .lock()
        .unwrap()
        .age_for_test(crate::inbox::APP_MESSAGE_LIFETIME_MS);
    b.state().expire_app_messages();
    assert!(b.events_named("inbox_app_messages_expired").is_empty());
    b.state().inbox.lock().unwrap().end_expiry_grace_for_test();
    b.state().expire_app_messages();
    let mut expired: Vec<_> = b
        .events_named("inbox_app_messages_expired")
        .iter()
        .map(|e| {
            (
                e["details"]["channel"].clone(),
                e["details"]["count"].clone(),
            )
        })
        .collect();
    expired.sort_by_key(|(channel, _)| channel.to_string());
    assert_eq!(
        expired,
        vec![
            (json!("org.example.chat"), json!(2)),
            (json!("org.example.notes"), json!(2))
        ]
    );
    assert_eq!(counter(&b, "app_messages_expired"), 4);
    let reply = b
        .state()
        .scoped_inbox(&chat, &[a.id], |inbox, scope| {
            Ok(crate::node::app_inbox_reply(inbox, scope))
        })
        .unwrap();
    assert_eq!(reply["expired"], 2);
    assert_eq!(reply["entries"], json!([]));
    assert_eq!(inbox_entries(&b).len(), 1, "the own message stays");

    // An uninstalled app: all of its messages go at once.
    for _ in 0..3 {
        let plain = a
            .state()
            .identity
            .seal(b.key, Payload::text("again".into(), Some(chat.clone()), 0))
            .unwrap();
        inject(&b, &plain).await.unwrap();
    }
    let response = b
        .node()
        .request(Request::InboxForgetApp {
            channel: chat.clone(),
        })
        .await;
    assert_eq!(
        response.result.unwrap(),
        json!({"channel":"org.example.chat","deleted":3})
    );
    // No messages are left; the shares still show what expired since the start.
    let listed = b.node().request(Request::Inbox { channel: None }).await;
    assert_eq!(
        listed.result.unwrap()["shares"],
        json!([
            {"channel":"org.example.chat","messages":0,"bytes":0,"full":false,"expired":2},
            {"channel":"org.example.notes","messages":0,"bytes":0,"full":false,"expired":2}
        ])
    );
}

// ----- the race -------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_sides_starting_a_session_converge_on_the_smaller_node_ids_session() {
    let (a, b) = secure_pair().await;
    // Both send a first flight before either has received anything: build both, then deliver
    // each to the other (one first flight each, because retiring the loser can strand more).
    let from_a = packet(&a, &b, "a's first flight").await;
    let from_b = packet(&b, &a, "b's first flight").await;
    assert!(header_of(&from_a, &b, &a).init.is_some());
    assert!(header_of(&from_b, &a, &b).init.is_some());
    inject(&b, &from_a).await.unwrap();
    inject(&a, &from_b).await.unwrap();
    assert_eq!(received(&b), ["a's first flight"]);
    assert_eq!(received(&a), ["b's first flight"]);
    // Both converge: whatever either sends next is read by the other, on one common session.
    for round in 0..3 {
        deliver(&a, &b, &format!("a after the race {round}")).await;
        deliver(&b, &a, &format!("b after the race {round}")).await;
    }
    wait_received(&b, 4).await;
    wait_received(&a, 4).await;
    // Delivered exactly once each.
    assert_eq!(received(&b).len(), 4);
    assert_eq!(received(&a).len(), 4);
    assert_eq!(inbox_entries(&a).len(), 4);
    assert_eq!(inbox_entries(&b).len(), 4);
    // Normally neither side sees an undecryptable message. One ordering differs: if a peer's
    // receipt for our first flight establishes our session BEFORE the peer's own first flight
    // reaches us, that first flight is a late race loser (slice 4b-1): we deliver it on a pending
    // record and receipt it there, but the peer already dropped that losing session, so it reads
    // our receipt as a straggler (counted undecryptable, ignored, never a reset). Nothing is lost.
    for (me, other) in [(&a, &b), (&b, &a)] {
        let late_loser = !other.events_named("session_restart_pending").is_empty();
        let undecryptable = counter(me, "undecryptable");
        if late_loser {
            assert!(undecryptable <= 1, "at most the stranded receipt");
            assert_eq!(
                me.events_named("straggler_ignored").len() as u64,
                undecryptable,
                "the stranded receipt is ignored as a straggler"
            );
        } else {
            assert_eq!(undecryptable, 0);
        }
        assert_eq!(counter(me, "resets_sent"), 0);
    }
    // The winner is the session started by the smaller node ID, and both sides use it: the
    // active record is an initiator at the smaller ID and a responder at the other.
    let (small, large) = if a.id < b.id { (&a, &b) } else { (&b, &a) };
    let role = |peer: &Peer, other: &Peer| {
        let file = session_file(peer, other.id);
        let active = file["active"].as_u64().unwrap();
        file["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["id"].as_u64() == Some(active))
            .unwrap()["role"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(role(small, large), "initiator");
    assert_eq!(role(large, small), "responder");
}

// ----- forward secrecy end to end -------------------------------------------------------------

/// Every 64-hex-character string in a file (a 32-byte key in hex, however deeply nested).
fn hex_keys(bytes: &[u8]) -> HashSet<[u8; 32]> {
    let text = String::from_utf8_lossy(bytes).to_string();
    let mut keys = HashSet::new();
    let mut run = String::new();
    for ch in text.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase() {
            run.push(ch);
        } else {
            if run.len() >= 64
                && let Ok(bytes) = hex::decode(&run[..64])
            {
                keys.insert(<[u8; 32]>::try_from(bytes).unwrap());
            }
            run.clear();
        }
    }
    keys
}

/// What a thief who took `victim`'s complete state directory and identity seed can read of the
/// recorded wire messages `recorded` (envelope, sent by `victim`?). The outer static-key layer is
/// handed to the thief for free (it is open to anyone holding a static key); everything that
/// matters is the ratchet layer: every stored session, the identity key and every key found in
/// any file are tried against every message, around the store (which would answer Duplicate).
fn thief_reads(victim: &Peer, other: &Peer, recorded: &[(Envelope, bool)]) -> Vec<String> {
    let identity = storage::load_identity(&victim.dir.0.join("identity.json")).unwrap();
    let mut secrets: HashSet<[u8; 32]> = HashSet::new();
    let mut sessions = Vec::new();
    for (path, bytes) in all_files(&victim.dir.0) {
        secrets.extend(hex_keys(&bytes));
        if path.to_string_lossy().contains(".sessions")
            && let Ok(file) = serde_json::from_slice::<Value>(&bytes)
        {
            for record in file["sessions"].as_array().into_iter().flatten() {
                sessions.push(
                    serde_json::from_value::<ratchet::Session>(record["ratchet"].clone()).unwrap(),
                );
            }
        }
    }
    let mut read = Vec::new();
    for (envelope, sent_by_victim) in recorded {
        let payload = if *sent_by_victim {
            other.state().identity.open(victim.key, envelope)
        } else {
            identity.open(other.key, envelope)
        }
        .unwrap();
        let (header, ciphertext) = payload.decode_secure().unwrap();
        let mut plaintexts = Vec::new();
        for session in &sessions {
            if let Ok((_, plaintext)) = session.decrypt(&header, &ciphertext, [5; 32]) {
                plaintexts.push(plaintext);
            }
        }
        if header.init.is_some() {
            let candidates =
                std::iter::once(None).chain(secrets.iter().map(|secret| Some(*secret)));
            for hello in candidates {
                if let Ok((_, plaintext)) = ratchet::accept_first_flight_for(
                    &identity,
                    other.key,
                    hello,
                    &header,
                    &ciphertext,
                    [5; 32],
                ) {
                    plaintexts.push(plaintext);
                }
            }
        }
        for plaintext in plaintexts {
            let inner = Inner::from_bytes(&plaintext).unwrap();
            read.push(inner.into_payload().unwrap().1.into_text().unwrap().0);
        }
    }
    read
}

fn recorded_wire(sender: &Peer) -> Vec<Envelope> {
    let raw: Value = serde_json::from_slice(&raw_state(sender, "outbox")).unwrap();
    raw["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"].is_null())
        .map(|entry| serde_json::from_value(entry["packet"].clone()).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_the_state_and_seed_are_stolen_no_earlier_hello_conversation_message_decrypts() {
    let (a, b) = secure_pair().await;
    for index in 0..4 {
        deliver_30(&a, &b, &format!("a to b {index} secret")).await;
    }
    for index in 0..2 {
        deliver_30(&b, &a, &format!("b to a {index} secret")).await;
    }
    for index in 4..8 {
        deliver_30(&a, &b, &format!("a to b {index} secret")).await;
    }
    wait_received(&b, 8).await;
    wait_received(&a, 2).await;
    settle_hellos(&b, &a, 2).await;
    let mut recorded: Vec<(Envelope, bool)> = recorded_wire(&a)
        .into_iter()
        .map(|envelope| (envelope, false))
        .collect();
    recorded.extend(
        recorded_wire(&b)
            .into_iter()
            .map(|envelope| (envelope, true)),
    );
    assert_eq!(recorded.len(), 10, "ten wire messages were recorded");
    // The recorded envelopes are not readable as plaintext on the wire.
    for (envelope, _) in &recorded {
        assert!(!contains(&serde_json::to_vec(envelope).unwrap(), b"secret"));
    }
    // The thief has B's complete current state and identity seed.
    assert!(
        thief_reads(&b, &a, &recorded).is_empty(),
        "forward secrecy broke"
    );
    // Control: the same routine does read messages that are still in the future of that state,
    // so it is not failing for a trivial reason.
    let future = packet(&a, &b, "not yet delivered secret").await;
    assert_eq!(
        thief_reads(&b, &a, &[(future, false)]),
        ["not yet delivered secret"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fallback_first_flight_is_readable_with_the_stolen_identity_seed_until_the_receipt_closes_the_window()
 {
    let (a, b) = secure_pair().await;
    // Arrangement: no hello key (the weak window).
    edit_session_file(&a, b.id, |file| file["peer_hello"] = Value::Null);
    // The three messages are all built BEFORE any receipt can come back, so all carry the
    // first-flight block: the documented weak window.
    let flight = [
        packet(&a, &b, "fallback 0 secret").await,
        packet(&a, &b, "fallback 1 secret").await,
        packet(&a, &b, "fallback 2 secret").await,
    ];
    for envelope in &flight {
        inject(&b, envelope).await.unwrap();
    }
    wait_received(&b, 3).await;
    let recorded: Vec<(Envelope, bool)> = flight.iter().map(|e| (e.clone(), false)).collect();
    let mut read = thief_reads(&b, &a, &recorded);
    read.sort();
    read.dedup();
    assert_eq!(
        read,
        [
            "fallback 0 secret",
            "fallback 1 secret",
            "fallback 2 secret"
        ],
        "the documented weak window: a fallback first flight is readable with the identity seed"
    );
    // Slice 3b: B's Secure receipt carries its fresh ratchet key, A's session is established, and
    // what A sends AFTER that is not readable with the stolen identity seed any more.
    wait_until("A's session to be established by B's receipt", || {
        session_row(&a, &b)["session"] == "established"
    })
    .await;
    let later = packet(&a, &b, "after the receipt secret").await;
    assert!(
        header_of(&later, &b, &a).init.is_none(),
        "no first-flight block after the receipt"
    );
    inject(&b, &later).await.unwrap();
    assert!(
        thief_reads(&b, &a, &[(later, false)]).is_empty(),
        "the weak window is closed by the first Secure receipt"
    );
}

// ----- relay mailbox pickup -------------------------------------------------------------------
// A relay node R holds sealed copies; B picks them up with a separate mailbox identity; A deposits
// with `QueueMailbox`. A has no route to B, so the mailbox is the only way a message arrives.

struct Mail {
    relay: Peer,
    label: Uuid,
    pickup_identity: PathBuf,
}

impl Peer {
    async fn start_config(&mut self, change: impl FnOnce(&mut Config)) {
        let mut config = Config {
            name: self.name.clone(),
            identity: self.dir.0.join("identity.json"),
            control_socket: self.dir.0.join("control.sock"),
            listen: self.addr,
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: true,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        change(&mut config);
        let events = self.events.clone();
        self.node = Some(
            Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
                .await
                .unwrap(),
        );
    }
}

impl Mail {
    async fn new() -> Self {
        let mut relay = Peer::new("R");
        relay
            .start_config(|config| {
                config.public_relay = true;
                config.mailbox = Some(MailboxConfig {
                    max_wait_ms: 120_000,
                    trusted_wall_clock: true,
                    idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
                });
            })
            .await;
        let label = Uuid::new_v4();
        let pickup = Identity::generate().unwrap();
        let pickup_identity = relay.dir.0.join("pickup.key");
        storage::save_identity(&pickup_identity, &pickup).unwrap();
        let registered = relay
            .node()
            .request(Request::RegisterMailbox {
                label,
                public_key: pickup.public_key(),
            })
            .await;
        assert!(registered.ok, "{:?}", registered.error);
        Self {
            relay,
            label,
            pickup_identity,
        }
    }

    fn relay_ref(&self) -> MailboxRelay {
        MailboxRelay {
            address: Some(self.relay.addr),
            public_key: self.relay.key,
        }
    }

    /// B with a route to A and, when `pickup`, automatic pickup of the label.
    async fn start_receiver(&self, b: &mut Peer, a: &Peer, pickup: bool) {
        let (relay, label, identity) = (self.relay_ref(), self.label, self.pickup_identity.clone());
        b.start_config(|config| {
            config.contacts = vec![a.key];
            config.routes = vec![Route {
                destination: a.id,
                via: a.addr,
                expected_peer: None,
            }];
            if pickup {
                config.pickup = Some(PickupConfig {
                    relay,
                    identity,
                    labels: vec![label],
                });
            }
        })
        .await;
    }

    /// A with NO route to B: B's own hello reaches A, and nothing else does.
    async fn start_sender(&self, a: &mut Peer, b: &Peer) {
        a.start_config(|config| config.contacts = vec![b.key]).await;
    }

    async fn deposit(&self, a: &Peer, b: &Peer, text: &str) -> Value {
        let response = a
            .node()
            .request(Request::QueueMailbox {
                reply: None,
                to: b.id,
                message: text.into(),
                relay: self.relay_ref(),
                label: self.label,
                ttl_ms: 120_000,
                channel: None,
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
        let queued = response.result.unwrap();
        wait_until("the relay to store the copy", || {
            a.outbox_entries().iter().any(|entry| {
                entry["message_id"] == queued["message_id"]
                    && entry["mailbox"]["relay_result"] == "stored"
            })
        })
        .await;
        queued
    }

    fn relay_counts(&self) -> (u64, u64) {
        let mailbox = &self.relay.node().status()["mailbox"];
        (
            mailbox["stored"].as_u64().unwrap(),
            mailbox["retired"].as_u64().unwrap(),
        )
    }
}

async fn mail_setup() -> (Mail, Peer, Peer) {
    let mail = Mail::new().await;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    // B starts first (with a route to A) so that its hello reaches A.
    mail.start_receiver(&mut b, &a, true).await;
    mail.start_sender(&mut a, &b).await;
    wait_until("A to hold B's hello", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_speaks_protocol
    })
    .await;
    // E-32: tests arrange A's session file by hand (`edit_session_file`) right after this.
    wait_own_hello_recorded(&a, &b).await;
    (mail, a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_text_in_a_mailbox_copy_is_picked_up_committed_acknowledged_and_receipted() {
    let (mail, a, b) = mail_setup().await;
    let secret = "through the mailbox, secret-pickup-81c";
    let queued = mail.deposit(&a, &b, secret).await;
    assert_eq!(queued["first_flight"], "hello");
    wait_received(&b, 1).await;
    assert_eq!(received(&b), [secret]);
    // The relay's copy was released after the commit, and the receipt completed A's entry.
    wait_until("the copy to be retired", || mail.relay_counts() == (0, 1)).await;
    wait_for_outbox(a.node(), uuid_of(&queued["message_id"]), "delivered").await;
    assert_eq!(counter(&b, "secure_received"), 1);
    assert_eq!(
        read(&b, uuid_of(&queued["message_id"])).await["text"],
        secret
    );
    assert_no_plaintext_at_rest(&a, secret);
    assert_no_plaintext_at_rest(&b, secret);
    assert_no_plaintext_at_rest(&mail.relay, secret);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pickup_copy_of_a_known_message_is_acknowledged_and_receipted_again_without_a_second_record()
 {
    let mail = Mail::new().await;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    // B first WITHOUT pickup: the same envelope reaches it directly, then as a relay copy.
    mail.start_receiver(&mut b, &a, false).await;
    mail.start_sender(&mut a, &b).await;
    wait_until("A to hold B's hello", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_speaks_protocol
    })
    .await;
    let queued = mail.deposit(&a, &b, "known already").await;
    let id = uuid_of(&queued["message_id"]);
    let envelope = recorded_wire(&a).pop().unwrap();
    assert_eq!(envelope.id, id);
    inject(&b, &envelope).await.unwrap();
    wait_until("the first receipt", || {
        receipts_for(&a, id) + a_confirmed(&a, id) >= 1
    })
    .await;
    let sessions = session_bytes(&b, a.id);
    let inbox = raw_state(&b, "inbox");
    // Now B starts picking up: the copy is a duplicate.
    b.stop().await;
    mail.start_receiver(&mut b, &a, true).await;
    wait_until("the duplicate copy to be released", || {
        mail.relay_counts() == (0, 1)
    })
    .await;
    assert_eq!(inbox_entries(&b).len(), 1);
    assert_same(&raw_state(&b, "inbox"), &inbox, "inbox");
    // (The hello driver only noted bookkeeping after the restart; compare after it settled.)
    sleep(Duration::from_millis(300)).await;
    let now = session_file(&b, a.id);
    let before: Value = serde_json::from_slice(&sessions).unwrap();
    assert_eq!(
        now["sessions"], before["sessions"],
        "the session did not move"
    );
    assert_eq!(received(&b), ["known already"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // The stored receipt was sent again for the copy (and no second one was minted).
    wait_until("a receipt for the copy", || resent(&b) >= 1).await;
    assert_eq!(
        counter(&b, "secure_receipts_sent"),
        0,
        "no new mint after the restart"
    );
}

/// 1 once the outbox entry for `id` was confirmed by a receipt (a `delivery_confirmed` event).
fn a_confirmed(sender: &Peer, id: Uuid) -> usize {
    sender
        .events_named("delivery_confirmed")
        .iter()
        .filter(|e| e["details"]["message_id"] == json!(id))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pickup_copy_that_can_never_decrypt_is_acknowledged_so_the_relay_stops_serving_it() {
    let (mail, a, b) = mail_setup().await;
    // B can queue the reset, but don't let it reach A until we observe the first
    // retirement. Otherwise the repaired copy can already be in B's inbox.
    let release = b.pause_outbox_worker().await;
    // Arrangement: A names a hello key that B does not hold.
    edit_session_file(&a, b.id, |file| {
        let id = file["peer_hello"]["id"].as_u64().unwrap();
        file["peer_hello"]["id"] = json!(id + 1000);
    });
    mail.deposit(&a, &b, "names a deleted key").await;
    wait_until("the unreadable copy to be released", || {
        mail.relay_counts() == (0, 1)
    })
    .await;
    let events = b.events_named("undecryptable");
    assert!(!events.is_empty());
    assert_eq!(events[0]["details"]["reason"], "unknown_hello");
    assert!(received(&b).is_empty());
    assert!(inbox_entries(&b).is_empty());
    release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_pickup_copy_is_acknowledged_and_creates_a_pending_record() {
    let (mail, a, b) = mail_setup().await;
    // Establish a session through the relay, with an answer over the direct route.
    let queued = mail.deposit(&a, &b, "ordinary").await;
    wait_received(&b, 1).await;
    wait_until("the first copy to be released", || {
        mail.relay_counts() == (0, 1)
    })
    .await;
    // B's Secure receipt changes A's session file; let it land before the file is edited below.
    wait_for_outbox(a.node(), uuid_of(&queued["message_id"]), "delivered").await;
    // (A has no route back to B, so B's answer is not receipted; it only has to arrive.)
    queue(&b, &a, "answer").await;
    wait_received(&a, 1).await;
    // A mints its Secure receipt for the answer (it cannot send it: no route); let that write of
    // its session file finish before the file is edited.
    wait_minted(&a, 1).await;
    // Arrangement: A lost its sessions, so its next copy is a brand new first flight.
    edit_session_file(&a, b.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
    mail.deposit(&a, &b, "a restart through the relay").await;
    wait_until("the restart copy to be released", || {
        mail.relay_counts() == (0, 2)
    })
    .await;
    wait_received(&b, 2).await;
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&b, "restarts_pending"), 1);
    assert_eq!(received(&b), ["ordinary", "a restart through the relay"]);
    assert_eq!(
        b.events_named("text_received")[1]["details"]["unconfirmed"],
        json!(true)
    );
    assert_eq!(inbox_entries(&b).len(), 2);
    assert!(!session_row(&b, &a)["restart_pending"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupted_receive_of_a_message_the_owner_forgot_since_is_neither_shown_nor_receipted()
{
    let (a, mut b) = secure_pair().await;
    let first = packet(&a, &b, "forgotten in between").await;
    *b.state().crash.lock().unwrap() = Some(CrashPoint::AfterInboxSave);
    assert!(inject(&b, &first).await.is_err());
    restart(&mut b, &[&a]).await;
    // The message is in the inbox but the session was never committed; the owner forgets it.
    assert_eq!(inbox_entries(&b).len(), 1);
    assert!(
        b.node()
            .request(Request::InboxForget {
                message_id: first.id,
                source: None,
                channel: None
            })
            .await
            .ok
    );
    assert!(
        session_file(&b, a.id)["sessions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    inject(&b, &first).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    // The session moved on (the key was consumed) but nothing is shown, stored or receipted.
    assert_eq!(
        session_file(&b, a.id)["sessions"].as_array().unwrap().len(),
        1
    );
    assert!(received(&b).is_empty());
    assert!(inbox_entries(&b).is_empty());
    assert_eq!(receipts_for(&a, first.id), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // And the conversation carries on.
    deliver(&a, &b, "still works").await;
    assert_eq!(received(&b), ["still works"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_text_travels_secure_and_stays_in_its_channel() {
    let (a, b) = secure_pair().await;
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    let response = a
        .node()
        .request(Request::Queue {
            reply: None,
            to: b.id,
            message: "app text secret-app-4471".into(),
            ttl_ms: 60_000,
            channel: Some(channel.clone()),
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let queued = response.result.unwrap();
    assert_eq!(queued["first_flight"], "hello");
    wait_until("the app text event", || {
        !b.events_named("app_text_received").is_empty()
    })
    .await;
    // The legacy text event is for channel-less text only.
    assert!(received(&b).is_empty());
    let listing = b
        .node()
        .request(Request::Inbox {
            channel: Some(channel.clone()),
        })
        .await
        .result
        .unwrap();
    assert_eq!(listing["entries"].as_array().unwrap().len(), 1);
    let read = b
        .node()
        .request(Request::InboxRead {
            message_id: uuid_of(&queued["message_id"]),
            source: None,
            channel: Some(channel),
        })
        .await
        .result
        .unwrap();
    assert_eq!(read["text"], "app text secret-app-4471");
    assert_eq!(read["channel"], "org.example.chat");
    assert_no_plaintext_at_rest(&a, "app text secret-app-4471");
    assert_no_plaintext_at_rest(&b, "app text secret-app-4471");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_sends_and_app_sends_use_the_same_secure_path() {
    let (a, b) = secure_pair().await;
    // The synchronous `send`: the session is saved before the packet leaves, the receipt returns.
    let response = a
        .node()
        .request(Request::Send {
            reply: None,
            to: b.id,
            message: "direct secure".into(),
            timeout_ms: 3000,
            channel: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "delivered");
    assert_eq!(result["first_flight"], "hello");
    wait_received(&b, 1).await;
    assert_eq!(received(&b), ["direct secure"]);
    assert_eq!(counter(&a, "secure_sent"), 1);
    assert_eq!(counter(&b, "secure_received"), 1);
    // The second one starts nothing.
    let response = a
        .node()
        .request(Request::Send {
            reply: None,
            to: b.id,
            message: "direct again".into(),
            timeout_ms: 3000,
            channel: None,
        })
        .await;
    assert!(response.result.unwrap().get("first_flight").is_none());
    // An app send (the in-process app interface) goes through the same helper.
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    let response = a
        .node()
        .request_for_app(
            channel.clone(),
            &[b.id],
            crate::AppOperation::Send {
                to: b.id,
                message: "from an app".into(),
            },
        )
        .await;
    assert!(response.ok, "{:?}", response.error);
    wait_until("the app text", || {
        !b.events_named("app_text_received").is_empty()
    })
    .await;
    assert_eq!(counter(&a, "secure_sent"), 3);
    assert_eq!(counter(&b, "undecryptable"), 0);
}

// Slice 3b: receipts and receipt requests as Secure messages, stored receipt bytes, the 800
// fallback, unsent-send rollback and late race losers.
mod receipts;
mod reset;
mod restart;
mod slice4b2;
