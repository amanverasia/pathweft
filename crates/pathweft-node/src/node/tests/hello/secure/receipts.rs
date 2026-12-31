//! Forward secrecy, slice 3b: receipts and receipt requests as `Secure` messages, the stored
//! receipt bytes, the 800 fallback, giving back the number of an unsent direct send, and a late
//! race loser. Child of the slice 3a `secure` tests, so it reuses their fixtures; see
//! `docs/sessions.md` and `docs/forward-secrecy-spec.md`.
use super::*;
use pathweft_core::link::LinkAuthConfig;

// ----- fixtures -------------------------------------------------------------------------------

/// The raw inbox file as JSON (empty message list while it does not exist).
fn raw_inbox(peer: &Peer) -> Value {
    serde_json::from_slice(&raw_state(peer, "inbox")).unwrap_or(json!({"messages":[]}))
}

/// The sealed receipt the inbox of `peer` holds for message `id`, read from the raw file.
pub(super) fn stored_receipt(peer: &Peer, id: Uuid) -> Option<Envelope> {
    raw_inbox(peer)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m.get("message_id").unwrap_or(&m["packet"]["id"]) == &json!(id))
        .and_then(|m| m.get("receipt"))
        .map(|receipt| serde_json::from_value(receipt.clone()).unwrap())
}

fn raw_outbox_entry(peer: &Peer, id: Uuid) -> Value {
    let raw: Value = serde_json::from_slice(&raw_state(peer, "outbox")).unwrap();
    raw["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["packet"]["id"] == json!(id) || entry["message_id"] == json!(id))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(super) fn same_bytes(left: &Envelope, right: &Envelope) -> bool {
    serde_json::to_vec(left).unwrap() == serde_json::to_vec(right).unwrap()
}

/// A listener standing in for a stopped node: records every envelope written to it.
struct Capture {
    frames: Arc<Mutex<Vec<Envelope>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Capture {
    fn start(addr: SocketAddr) -> Self {
        let listener = std::net::TcpListener::bind(addr).unwrap();
        listener.set_nonblocking(true).unwrap();
        let listener = TcpListener::from_std(listener).unwrap();
        let frames: Arc<Mutex<Vec<Envelope>>> = Arc::default();
        let sink = frames.clone();
        let task = tokio::spawn(async move {
            let mut links = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            return;
                        };
                        let sink = sink.clone();
                        links.spawn(async move {
                            let Ok(mut link) =
                                ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None))
                                    .await
                            else {
                                return;
                            };
                            while let Ok(Some(bytes)) = link.recv_data().await {
                                if let Ok(envelope) = serde_json::from_slice::<Envelope>(&bytes) {
                                    sink.lock().unwrap().push(envelope);
                                }
                            }
                        });
                    }
                    Some(_) = links.join_next(), if !links.is_empty() => {}
                }
            }
        });
        Self { frames, task }
    }

    fn frames(&self) -> Vec<Envelope> {
        self.frames.lock().unwrap().clone()
    }

    /// The captured envelopes that carry a `Secure` message or a `Redelivery` wrapper (the other
    /// traffic of a node, hello retries for example, is left out), opened by `receiver`.
    fn answers(&self, receiver: &Identity, sender: PublicKey) -> Vec<Envelope> {
        self.frames()
            .into_iter()
            .filter(|frame| {
                matches!(
                    receiver.open(sender, frame),
                    Ok(Payload::Secure { .. } | Payload::Redelivery { .. })
                )
            })
            .collect()
    }

    /// Close the listener before returning, so a node can bind the same address straight away.
    /// Dropping only requests the abort: the task, which owns the listener, ends a moment later
    /// on the runtime, and an immediate restart on a slow machine (the Pi) then saw
    /// "Address already in use".
    async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    async fn wait_for(&self, receiver: &Identity, sender: PublicKey, count: usize) {
        wait_until("answers to arrive at the capture", || {
            self.answers(receiver, sender).len() >= count
        })
        .await;
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A peer's identity read from its file (usable while the peer's node is stopped).
fn identity_of(peer: &Peer) -> Identity {
    storage::load_identity(&peer.dir.0.join("identity.json")).unwrap()
}

/// The `Redelivery` original inside a wrapper envelope that `sender` sent to `receiver`.
fn wrapped_original(receiver: &Identity, sender: PublicKey, wrapper: &Envelope) -> Envelope {
    match receiver.open(sender, wrapper).unwrap() {
        Payload::Redelivery { packet } => packet,
        other => panic!("not a redelivery wrapper: {other:?}"),
    }
}

/// The ratchet records of a contact file (what a duplicate must never change); the rest of the
/// file also holds the hello driver's bookkeeping.
fn records(peer: &Peer, contact: NodeId) -> Value {
    let file = session_file(peer, contact);
    json!({"sessions":file["sessions"],"active":file["active"],"seen_eks":file["seen_eks"]})
}

/// Wait for the hello driver bookkeeping of both sides, so session files can be compared bytewise.
async fn settle_both(a: &Peer, b: &Peer) {
    settle_hellos(a, b, 1).await;
    settle_hellos(b, a, 2).await;
    settle_acks(a, b).await;
}

/// Shorten the receipt wait of a node's outbox so the real recovery runs quickly.
fn short_wait(peer: &Peer, ms: u64) {
    peer.state().outbox.lock().unwrap().set_receipt_wait_ms(ms);
}

/// Keep the backoff between a receipt query and the redelivery after it out of the way (E-32).
/// The real first step is 1 s. On a busy machine A can need longer than that to apply B's answer,
/// the redelivery then reaches B first, and B resends its stored receipt, which these tests count.
/// Tests that count receipts after one query set this; the redelivery itself is covered by tests
/// that wait for it.
fn one_query_only(peer: &Peer) {
    peer.state()
        .outbox
        .lock()
        .unwrap()
        .set_recovery_step_ms(30_000);
}

/// `envelope` as it was stored, for comparison with a copy that went over the wire: routing only
/// ever changes the hop budget.
fn on_the_wire(wire: &Envelope, stored: &Envelope) -> Envelope {
    let mut copy = wire.clone();
    copy.remaining_hops = stored.remaining_hops;
    copy
}

/// The sender's confirmation count for a message (a `delivery_confirmed` event each time).
fn confirmations(peer: &Peer, id: Uuid) -> usize {
    a_confirmed(peer, id)
}

/// The outbox entry turns `delivered` slightly before the `delivery_confirmed` event is emitted:
/// wait for the event before counting confirmations.
async fn wait_confirmed(peer: &Peer, id: Uuid) {
    wait_for_outbox(peer.node(), id, "delivered").await;
    wait_until("the confirmation event", || confirmations(peer, id) >= 1).await;
}

// ----- the first delivery closes the weak first-flight window ----------------------------------

async fn first_delivery_closes_the_window(fallback: bool) {
    let (a, b) = secure_pair().await;
    if fallback {
        // Arrangement: no hello key from B (the weak window).
        edit_session_file(&a, b.id, |file| file["peer_hello"] = Value::Null);
    }
    let queued = deliver(&a, &b, "first").await;
    assert_eq!(
        queued["first_flight"],
        if fallback { "fallback" } else { "hello" }
    );
    let id = uuid_of(&queued["message_id"]);
    wait_received(&b, 1).await;
    // The first flight carried the init block.
    let sent = recorded_wire(&a).pop().unwrap();
    assert!(header_of(&sent, &b, &a).init.is_some());
    // The receipt was a Secure message: B minted and stored it, A applied it as a Secure receipt
    // and not as a plain one, and A's session is established by it.
    wait_applied(&a, 1).await;
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert_eq!(counter(&b, "receipts_plain"), 0);
    assert_eq!(counter(&a, "secure_receipts_received"), 1);
    assert!(
        stored_receipt(&b, id).is_some(),
        "the exact bytes are stored"
    );
    assert_eq!(confirmations(&a, id), 1);
    assert_eq!(counter(&a, "ignored_receipts"), 0);
    let row = session_row(&a, &b);
    assert_eq!(row["session"], "established");
    assert_eq!(row["peer_secure_seen"], true);
    assert_eq!(
        row["first_flight"],
        if fallback { "fallback" } else { "hello" }
    );
    // A's NEXT message carries no first-flight block any more, and the receiver reads it.
    let next = packet(&a, &b, "second").await;
    assert!(
        header_of(&next, &b, &a).init.is_none(),
        "the init block stops after the first Secure receipt"
    );
    inject(&b, &next).await.unwrap();
    wait_until("the second text", || received(&b).len() == 2).await;
    assert_eq!(received(&b), ["first", "second"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // Neither side keeps a receipt as a message: A's inbox is empty.
    assert!(inbox_entries(&a).is_empty());
    assert!(raw_inbox(&a)["messages"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_secure_receipt_closes_the_weak_window_after_a_hello_first_flight() {
    first_delivery_closes_the_window(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_secure_receipt_closes_the_weak_window_after_a_fallback_first_flight() {
    first_delivery_closes_the_window(true).await;
}

// ----- duplicates -------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_receipt_delivered_twice_confirms_once_and_changes_nothing() {
    let (a, b) = secure_pair().await;
    let queued = deliver(&a, &b, "receipted once").await;
    let id = uuid_of(&queued["message_id"]);
    settle_both(&a, &b).await;
    let receipt = stored_receipt(&b, id).unwrap();
    let before = session_bytes(&a, b.id);
    let confirmed = confirmations(&a, id);
    let duplicates = counter(&a, "duplicates");
    // The same envelope twice, and once inside a wrapper from B (as B's resend would be).
    inject(&a, &receipt).await.unwrap();
    inject(&a, &receipt).await.unwrap();
    let wrapper = b
        .state()
        .identity
        .seal(
            a.key,
            Payload::Redelivery {
                packet: receipt.clone(),
            },
        )
        .unwrap();
    inject(&a, &wrapper).await.unwrap();
    assert_same(&session_bytes(&a, b.id), &before, "session of the sender");
    assert_eq!(confirmations(&a, id), confirmed, "confirmed once");
    assert_eq!(counter(&a, "undecryptable"), 0, "a duplicate never resets");
    assert!(counter(&a, "duplicates") >= duplicates + 3);
    assert_eq!(counter(&a, "secure_receipts_received"), 1);
    assert_eq!(counter(&a, "ignored_receipts"), 0);
    // Nothing was stored as a message, and nothing was sent back (receipts are never receipted).
    assert!(inbox_entries(&a).is_empty());
    assert_eq!(counter(&a, "secure_receipts_sent"), 0);
    assert_eq!(counter(&a, "receipts_resent"), 0);
}

// ----- the stored bytes are resent unchanged ---------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_receipt_is_resent_unchanged_and_no_new_ratchet_step_is_taken() {
    let (mut a, b) = secure_pair().await;
    let first = packet(&a, &b, "the receipt will be lost").await;
    let id = first.id;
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
    let a_identity = identity_of(&a);
    // The return path is down: A is stopped and a listener takes its place.
    a.stop().await;
    let capture = Capture::start(a.addr);
    inject(&b, &first).await.unwrap();
    capture.wait_for(&a_identity, b.key, 1).await;
    // B minted the receipt once, stored its exact bytes BEFORE sending and sent that very envelope.
    let stored = stored_receipt(&b, id).expect("the receipt bytes are stored");
    assert!(same_bytes(
        &on_the_wire(&capture.answers(&a_identity, b.key)[0], &stored),
        &stored
    ));
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    let (sessions, inbox) = (records(&b, a.id), raw_state(&b, "inbox"));
    // Three ways a duplicate reaches B: the envelope, a changed hop budget, a wrapper.
    inject(&b, &first).await.unwrap();
    let mut moved = first.clone();
    moved.remaining_hops = 3;
    inject(&b, &moved).await.unwrap();
    inject(&b, &wrapper).await.unwrap();
    capture.wait_for(&a_identity, b.key, 4).await;
    let frames = capture.answers(&a_identity, b.key);
    assert_eq!(frames.len(), 4);
    let mut outer_ids = HashSet::from([frames[0].id]);
    for frame in &frames[1..] {
        // A fresh outer envelope each time (so no duplicate filter stops it), around the
        // byte-identical stored receipt.
        assert!(
            outer_ids.insert(frame.id),
            "every resend has a fresh outer id"
        );
        // (The wrapper must carry the original hop budget; the receipt inside is untouched.)
        assert!(same_bytes(
            &wrapped_original(&a_identity, b.key, frame),
            &stored
        ));
    }
    // The wrapper around a stored receipt (measured) fits a frame with a wide margin.
    let wrapper_json = serde_json::to_vec(&frames[1]).unwrap().len();
    eprintln!(
        "MEASURED receipt wrapper: outer ciphertext {} bytes, envelope JSON {wrapper_json} bytes",
        frames[1].ciphertext.len()
    );
    assert!(wrapper_json < wire::MAX_FRAME_BYTES / 2, "{wrapper_json}");
    // No new ratchet step, no new record, no new mint.
    assert_eq!(records(&b, a.id), sessions, "B's ratchet records");
    assert_same(&raw_state(&b, "inbox"), &inbox, "B's inbox");
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert_eq!(counter(&b, "receipts_resent"), 3);
    // When A is back, ANY of the copies completes the delivery exactly once: here a wrapper.
    capture.stop().await;
    a.start_direct(&[&b], true).await;
    inject(&a, &frames[3]).await.unwrap();
    assert_eq!(receipts_for(&a, id), 1, "applied once");
    assert_eq!(counter(&a, "secure_receipts_received"), 1);
    // And the original receipt (the first copy) is now a duplicate at A.
    let session = records(&a, b.id);
    inject(&a, &frames[0]).await.unwrap();
    assert_eq!(records(&a, b.id), session, "A's session");
    assert_eq!(receipts_for(&a, id), 1);
    assert_eq!(counter(&a, "undecryptable"), 0);
}

// ----- the real, timer-driven recovery -----------------------------------------------------------

/// A queues a text; B's reply is lost at `point` (B stops with an error there); A's own outbox
/// timer (shortened) then drives the receipt query and the answer by itself.
async fn recover_by_the_real_timer(point: CrashPoint) -> (Peer, Peer, Uuid) {
    recover_with_slow_answers(point, 0).await
}

/// [`recover_by_the_real_timer`] with B's answers delayed by `answer_delay_ms` (a stand-in for a
/// busy machine; 0 for none).
async fn recover_with_slow_answers(point: CrashPoint, answer_delay_ms: u64) -> (Peer, Peer, Uuid) {
    let (a, b) = secure_pair().await;
    b.state()
        .reply_delay_ms
        .store(answer_delay_ms, std::sync::atomic::Ordering::Relaxed);
    // E-28 (owner, 4 Dec 2026): 3 s, not 1 s. With 1 s, on a busy machine A's next retry could
    // leave before A had processed B's answer to the receipt query, so B resent its receipt.
    short_wait(&a, 3000);
    one_query_only(&a);
    *b.state().crash.lock().unwrap() = Some(point);
    let queued = queue(&a, &b, "recovered by the timer").await;
    let id = uuid_of(&queued["message_id"]);
    wait_received(&b, 1).await;
    // The recovery takes at least the 3 s wait: allow more than `wait_for_outbox`'s 5 s.
    wait_until("the timer-driven delivery", || {
        raw_outbox_entry(&a, id)["state"] == "delivered"
    })
    .await;
    wait_confirmed(&a, id).await;
    (a, b, id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_real_receipt_query_of_a_secure_entry_is_answered_with_the_stored_receipt() {
    // B minted and stored the receipt, but never sent it (the crash is right before the send).
    let (a, b, id) = recover_by_the_real_timer(CrashPoint::AfterReceiptStore).await;
    // A's entry went unconfirmed, then ONE Secure receipt request was minted for it and stored in
    // the entry; B answered it with the stored receipt (no second mint).
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert_eq!(counter(&b, "receipts_resent"), 1);
    let stored = stored_receipt(&b, id).unwrap();
    let entry = raw_outbox_entry(&a, id);
    assert!(
        entry["query"].is_object(),
        "the minted query is kept in the entry: {entry}"
    );
    assert_eq!(entry["state"], "delivered");
    assert_eq!(
        entry["receipt_id"],
        json!(stored.id),
        "the delivery was confirmed by the stored receipt, unchanged"
    );
    assert_eq!(
        b.events_named("receipt_requested").last().unwrap()["details"]["secure"],
        true
    );
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // The query was a ratchet message, not a plain request: B read it as such.
    let file: Value = serde_json::from_slice(&raw_state(&a, "outbox")).unwrap();
    assert_eq!(file["version"], storage::version::OUTBOX);
    // The conversation carries on.
    deliver(&b, &a, "still fine").await;
    deliver(&a, &b, "and again").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_real_receipt_query_mints_a_receipt_when_none_was_stored() {
    // B committed the text but crashed before it minted anything.
    let (a, b, id) = recover_by_the_real_timer(CrashPoint::BeforeReceipt).await;
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    assert_eq!(
        counter(&b, "secure_receipts_sent"),
        1,
        "minted once, by the request"
    );
    assert_eq!(counter(&b, "receipts_resent"), 0);
    assert!(stored_receipt(&b, id).is_some());
    assert_eq!(confirmations(&a, id), 1);
}

/// E-32: the real timer follows a receipt query with a redelivery after a short backoff. With B's
/// answer slower than that (a busy machine), the redelivery used to reach B before A applied the
/// answer, and B resent its stored receipt: the counts below were 1 resend (mint case) and 2
/// (stored case). The recovery tests now keep the backoff out of the way, so a slow answer is
/// only slow.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_answer_to_the_real_receipt_query_does_not_cause_a_second_receipt() {
    let (a, b, id) = recover_with_slow_answers(CrashPoint::BeforeReceipt, 1500).await;
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    assert_eq!(counter(&b, "secure_receipts_sent"), 1, "minted once");
    // The slow answer has gone out by now; a redelivery would have been answered long before.
    sleep(Duration::from_millis(2000)).await;
    assert_eq!(counter(&b, "receipts_resent"), 0);
    assert_eq!(confirmations(&a, id), 1);
    let (a, b, id) = recover_with_slow_answers(CrashPoint::AfterReceiptStore, 1500).await;
    sleep(Duration::from_millis(2000)).await;
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    assert_eq!(counter(&b, "secure_receipts_sent"), 1);
    assert_eq!(counter(&b, "receipts_resent"), 1, "the stored one, once");
    assert_eq!(confirmations(&a, id), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_query_was_minted_loses_one_number_and_the_next_pass_mints_again() {
    let (a, b) = secure_pair().await;
    short_wait(&a, 1000);
    // A's crash hook fires once, between minting the query and storing it in the entry.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterQueryMint);
    *b.state().crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let queued = queue(&a, &b, "query minted twice at most").await;
    let id = uuid_of(&queued["message_id"]);
    wait_confirmed(&a, id).await;
    // The first pass lost its number; the second minted and stored the one query of this entry.
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    assert!(raw_outbox_entry(&a, id)["query"].is_object());
    assert_eq!(
        counter(&b, "undecryptable"),
        0,
        "the receiver skipped the lost number"
    );
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert_eq!(confirmations(&a, id), 1);
}

// ----- the 800 threshold -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_800_sends_the_receipt_query_goes_plain_and_receipts_plain_is_reported_once() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "warm up").await;
    wait_applied(&a, 1).await;
    settle_both(&a, &b).await;
    // (Set only now: with a short wait the warm-up's own receipt could be slow on a loaded
    // machine and count as a query of its own.)
    short_wait(&a, 1000);
    let mut ids = Vec::new();
    for text in ["plain query one", "plain query two"] {
        // Arrangement: 800 sends since A heard from B (real sends would take minutes; the store
        // tests count real ones). The counter lives in A's private session file; B's receipt of
        // the previous round reset it, so it is set again for each round.
        edit_session_file(&a, b.id, |file| {
            file["sessions"][0]["sends_since_last_receive"] = json!(800);
        });
        *b.state().crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
        let queued = queue(&a, &b, text).await;
        let id = uuid_of(&queued["message_id"]);
        wait_confirmed(&a, id).await;
        ids.push(id);
        wait_applied(&a, ids.len() as u64 + 1).await;
    }
    // Both queries were plain (the session cannot be used for requests any more), the events say
    // so once per session, and B answered each by minting its own Secure receipt.
    assert_eq!(
        counter(&a, "secure_requests_sent"),
        0,
        "A: {} events {:?}",
        a.node().status(),
        a.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e["event"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(counter(&a, "receipts_plain"), 2);
    assert_eq!(
        a.events_named("receipts_plain").len(),
        1,
        "once per session"
    );
    assert_eq!(
        a.events_named("receipts_plain")[0]["details"]["contact"],
        json!(b.id)
    );
    for id in &ids {
        assert!(raw_outbox_entry(&a, *id).get("query").is_none());
        assert!(stored_receipt(&b, *id).is_some());
    }
    assert!(
        b.events_named("receipt_requested")
            .iter()
            .all(|e| e["details"].get("secure").is_none()),
        "the requests were plain"
    );
    assert_eq!(counter(&b, "secure_receipts_sent"), 3);
    assert_eq!(counter(&b, "receipts_plain"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_duplicate_without_stored_bytes_at_800_is_answered_with_a_plain_receipt() {
    let (a, b) = secure_pair().await;
    let first = packet(&a, &b, "plain fallback").await;
    let id = first.id;
    // B commits the text but crashes before it minted a receipt (no stored bytes).
    *b.state().crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    assert!(inject(&b, &first).await.is_err());
    assert!(stored_receipt(&b, id).is_none());
    // Arrangement: B's session already counts 800 sends since it last heard from A.
    edit_session_file(&b, a.id, |file| {
        file["sessions"][0]["sends_since_last_receive"] = json!(800);
    });
    inject(&b, &first).await.unwrap();
    wait_until("the plain receipt", || receipts_for(&a, id) == 1).await;
    inject(&b, &first).await.unwrap();
    wait_until("the second plain receipt", || receipts_for(&a, id) == 2).await;
    assert_eq!(counter(&b, "receipts_plain"), 2);
    assert_eq!(
        b.events_named("receipts_plain").len(),
        1,
        "once per session"
    );
    assert_eq!(counter(&b, "secure_receipts_sent"), 0);
    assert!(
        stored_receipt(&b, id).is_none(),
        "nothing stored for a plain receipt"
    );
    // The plain receipt confirmed the delivery as before.
    assert_eq!(counter(&a, "secure_receipts_received"), 0);
}

// ----- a one-way reader is no longer locked out -------------------------------------------------

/// Slice 4a part 1: this replaces the 1100-text test of slice 3b, which took about 130 s. The
/// counter of sends since the last receive is set to 940 in A's private session file (the
/// arrangement the 800 and 950 tests already use for a quiet session), and twenty one-way texts
/// then go through the real path: each is built by the real `prepare_text` (the ratchet and the
/// session file as in a real send), handed to B's real receive function, and B's Secure receipt
/// travels over the real loopback socket to A, whose real receive function applies it and resets
/// the counter. Without the receipts the eleventh text would be refused at 950 (the next test).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_way_texts_past_940_are_never_locked_out_at_950_because_the_receipts_reset_the_counter()
{
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "warm up").await;
    wait_applied(&a, 1).await;
    settle_both(&a, &b).await;
    edit_session_file(&a, b.id, |file| {
        file["sessions"][0]["sends_since_last_receive"] = json!(940);
    });
    let summary = |peer: &Peer, contact: NodeId| {
        futures_block(
            peer.state()
                .sessions
                .as_ref()
                .unwrap()
                .active_summary(contact),
        )
        .unwrap()
        .unwrap()
    };
    assert_eq!(summary(&a, b.id).sends_since_last_receive, 940);
    let base = counter(&a, "secure_receipts_received");
    for index in 0..20_usize {
        let envelope = packet(&a, &b, &format!("one way {index}")).await;
        // Counted up to the moment of the send, never reaching 950 while receipts keep coming.
        assert!(
            summary(&a, b.id).sends_since_last_receive <= 941,
            "text {index}: the counter is {}",
            summary(&a, b.id).sends_since_last_receive
        );
        inject(&b, &envelope).await.unwrap();
        timeout(Duration::from_secs(10), async {
            while counter(&a, "secure_receipts_received") != base + index as u64 + 1 {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("A never applied the receipt of text {index}"));
        if index == 0 {
            assert_eq!(
                summary(&a, b.id).sends_since_last_receive,
                0,
                "the first Secure receipt reset the 940"
            );
        }
    }
    assert_eq!(counter(&a, "session_full"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert!(summary(&a, b.id).sends_since_last_receive <= 1);
    assert_eq!(counter(&b, "secure_received"), 21);
    assert_eq!(counter(&b, "secure_receipts_sent"), 21);
    // And A can still send to B.
    deliver(&a, &b, "still open").await;
}

/// The other half: when no receipt can come back (the texts are built and sent by the real
/// `prepare_text` but never delivered to B), the real count reaches 950 and the refusal happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn when_no_receipt_comes_back_the_eleventh_text_after_940_is_refused_at_950() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "warm up").await;
    wait_applied(&a, 1).await;
    settle_both(&a, &b).await;
    edit_session_file(&a, b.id, |file| {
        file["sessions"][0]["sends_since_last_receive"] = json!(940);
    });
    for index in 0..10 {
        packet(&a, &b, &format!("no receipt {index}")).await;
    }
    let summary = futures_block(a.state().sessions.as_ref().unwrap().active_summary(b.id))
        .unwrap()
        .unwrap();
    assert_eq!(summary.sends_since_last_receive, 950);
    let before = session_bytes(&a, b.id);
    let refused = a
        .state()
        .prepare_text(
            b.id,
            b.key,
            Payload::text("the eleventh".into(), None, 0),
            &Destination::Direct,
        )
        .await;
    assert!(
        refused.is_err_and(|error| error.to_string().contains("session is full")),
        "the 950 refusal still happens"
    );
    assert_eq!(counter(&a, "session_full"), 1);
    assert_same(&session_bytes(&a, b.id), &before, "session");
}

// ----- receipts are never messages, unknown ones are only counted --------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secure_receipts_and_requests_for_unknown_messages_are_counted_and_never_stored_or_answered()
 {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "establish").await;
    settle_both(&a, &b).await;
    let ignored = counter(&a, "ignored_receipts");
    for _ in 0..20 {
        // B mints a Secure receipt for a message A never sent.
        let unknown = Uuid::new_v4();
        let guard_sessions = b.state().sessions.as_ref().unwrap();
        let sealed = {
            let guard = guard_sessions.lock(a.id).await.unwrap();
            guard_sessions
                .encrypt_locked(
                    &guard,
                    &Inner::Receipt {
                        message_id: unknown,
                    }
                    .to_bytes()
                    .unwrap(),
                )
                .unwrap()
        };
        let envelope = b
            .state()
            .identity
            .seal(a.key, Payload::secure(&sealed.header, &sealed.ciphertext))
            .unwrap();
        inject(&a, &envelope).await.unwrap();
    }
    assert_eq!(
        counter(&a, "ignored_receipts"),
        ignored + 20,
        "counted, nothing else"
    );
    assert_eq!(counter(&a, "undecryptable"), 0, "no reset, no error");
    assert!(inbox_entries(&a).is_empty());
    assert!(raw_inbox(&a)["messages"].as_array().unwrap().is_empty());
    assert_eq!(
        counter(&a, "secure_receipts_sent"),
        0,
        "a receipt is never receipted"
    );
    // A Secure receipt request for a message B does not hold is ignored: known false, no answer.
    let resent_before = counter(&b, "receipts_resent");
    let minted_before = counter(&b, "secure_receipts_sent");
    let sealed = {
        let sessions = a.state().sessions.as_ref().unwrap();
        let guard = sessions.lock(b.id).await.unwrap();
        sessions
            .encrypt_locked(
                &guard,
                &Inner::ReceiptRequest {
                    message_id: Uuid::new_v4(),
                }
                .to_bytes()
                .unwrap(),
            )
            .unwrap()
    };
    let request = a
        .state()
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    inject(&b, &request).await.unwrap();
    assert_eq!(
        b.events_named("receipt_requested").last().unwrap()["details"]["known"],
        false
    );
    sleep(Duration::from_millis(200)).await;
    assert_eq!(counter(&b, "receipts_resent"), resent_before);
    assert_eq!(counter(&b, "secure_receipts_sent"), minted_before);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // The session still works both ways.
    deliver(&b, &a, "still here").await;
    deliver(&a, &b, "and here").await;
}

// ----- crashes at each new step ------------------------------------------------------------------

/// B crashes at `point` while receiving; both nodes are restarted; the text is delivered again.
async fn crash_while_receipting(point: CrashPoint) {
    let (a, mut b) = secure_pair().await;
    short_wait(&a, 60_000);
    // A's one SessionAck (sent once A's session receives B's receipt, after B's crash) would land
    // on B's session after the snapshot below; this test is about B's receipt, so the ack is lost.
    a.state()
        .drop_next_session_ack
        .store(true, Ordering::Relaxed);
    let queued = queue(&a, &b, "survives the crash").await;
    let id = uuid_of(&queued["message_id"]);
    *b.state().crash.lock().unwrap() = Some(point);
    // The send happens through A's worker; wait until B holds the text.
    wait_until("the text to reach B's inbox", || {
        !raw_inbox(&b)["messages"].as_array().unwrap().is_empty()
    })
    .await;
    wait_until("the crash to fire", || {
        b.state().crash.lock().unwrap().is_none()
    })
    .await;
    // Nothing reached A: its entry is not confirmed.
    assert_eq!(confirmations(&a, id), 0);
    let session_after_crash = records(&b, a.id);
    let stored = stored_receipt(&b, id);
    b.stop().await;
    match point {
        CrashPoint::AfterReceiptMint => assert!(stored.is_none(), "crash before storing the bytes"),
        CrashPoint::AfterReceiptStore => assert!(stored.is_some(), "stored before the send"),
        other => panic!("not a receipt step: {other:?}"),
    }
    let minted_by_crashed_run = stored.is_some();
    b.start_direct(&[&a], true).await;
    // The crash lost the sender's receipt: the redelivery (the real thing: the same sealed text
    // inside a wrapper, as A's recovery sends it) is answered.
    let original = recorded_wire(&a)
        .into_iter()
        .find(|envelope| envelope.id == id)
        .unwrap();
    let wrapper = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: original })
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_confirmed(&a, id).await;
    assert_eq!(confirmations(&a, id), 1, "confirmed exactly once");
    assert_eq!(inbox_entries(&b).len(), 1, "the text was stored once");
    let stored_now = stored_receipt(&b, id).expect("the receipt bytes are stored now");
    if minted_by_crashed_run {
        // Stored before the send: the redelivery resent the stored bytes, minting nothing.
        assert_eq!(counter(&b, "secure_receipts_sent"), 0);
        assert_eq!(counter(&b, "receipts_resent"), 1);
        assert_eq!(
            records(&b, a.id),
            session_after_crash,
            "B's session: no new ratchet step for a stored receipt"
        );
    } else {
        // Crash between the mint and the store: one number was lost and one new receipt was
        // minted for the redelivery (bounded: only when no bytes are stored).
        assert_eq!(counter(&b, "secure_receipts_sent"), 1);
        assert_eq!(counter(&b, "receipts_resent"), 0);
    }
    assert_eq!(
        raw_outbox_entry(&a, id)["receipt_id"],
        json!(stored_now.id),
        "A was confirmed by exactly the stored receipt"
    );
    // A second duplicate changes nothing and never mints.
    let bytes = records(&b, a.id);
    let minted = counter(&b, "secure_receipts_sent");
    let mut again = recorded_wire(&a)
        .into_iter()
        .find(|envelope| envelope.id == id)
        .unwrap();
    again.remaining_hops = 4;
    inject(&b, &again).await.unwrap();
    assert_eq!(
        records(&b, a.id),
        bytes,
        "B's session after a second duplicate"
    );
    assert_eq!(counter(&b, "secure_receipts_sent"), minted);
    // No key was reused and nothing is stuck: the next messages decrypt in both directions.
    deliver(&b, &a, "the receiver speaks").await;
    deliver(&a, &b, "the sender speaks").await;
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(received(&b).last().unwrap(), "the sender speaks");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_receipt_was_minted_and_before_its_bytes_were_stored_loses_one_number() {
    crash_while_receipting(CrashPoint::AfterReceiptMint).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_receipt_bytes_were_stored_and_before_the_send_resends_them_unchanged() {
    crash_while_receipting(CrashPoint::AfterReceiptStore).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_secure_receipt_confirms_before_the_session_commit_so_a_crash_between_loses_nothing() {
    let (mut a, b) = secure_pair().await;
    // A will "crash" between applying the confirmation and committing its session.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterReceiptConfirm);
    let queued = queue(&a, &b, "confirm first").await;
    let id = uuid_of(&queued["message_id"]);
    // The confirmation is durable (the entry says delivered) although the receipt's handler failed.
    wait_confirmed(&a, id).await;
    wait_until("the crash to fire", || {
        a.state().crash.lock().unwrap().is_none()
    })
    .await;
    assert_eq!(confirmations(&a, id), 1);
    let session_at_crash = records(&a, b.id);
    let receipt = stored_receipt(&b, id).unwrap();
    // The session was NOT committed by that receipt: A still holds the pre-receipt state, a
    // fresh session started by this send that has received nothing.
    assert_eq!(session_row(&a, &b)["session"], "started");
    a.stop().await;
    a.start_direct(&[&b], true).await;
    assert_eq!(
        records(&a, b.id),
        session_at_crash,
        "session across the restart"
    );
    // The same receipt is redelivered (B's resend): it decrypts again, confirms idempotently,
    // and now the session commits.
    inject(&a, &receipt).await.unwrap();
    assert_eq!(confirmations(&a, id), 1, "never confirmed twice");
    assert_eq!(
        receipts_for(&a, id),
        1,
        "the second application was an ignored receipt"
    );
    assert_eq!(session_row(&a, &b)["session"], "established");
    assert_eq!(counter(&a, "undecryptable"), 0);
    // Two background saves can land on A's session file here; take the snapshot after both.
    // Slice 4b-2: establishing an initiator record mints one `SessionAck` right after the commit.
    wait_until("A minted its SessionAck", || {
        counter(&a, "session_acks_sent") >= 1
    })
    .await;
    // A's first flight consumed B's hello key; B's driver sends a replacement that A stores.
    wait_until("A holds B's replacement hello", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_hello_id
            .is_some()
    })
    .await;
    // A third delivery is a plain duplicate: no change.
    let committed = session_bytes(&a, b.id);
    inject(&a, &receipt).await.unwrap();
    assert_same(
        &session_bytes(&a, b.id),
        &committed,
        "session after a duplicate",
    );
    // And no key was reused: both directions still work.
    deliver(&b, &a, "reply after the crash").await;
    deliver(&a, &b, "message after the crash").await;
}

// ----- plain peers keep working ------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_switch_on_node_still_exchanges_plain_texts_and_receipts_with_a_switch_off_node() {
    let (a, b) = pair(true, false).await;
    // A has the switch on but B never says hello: plain text, plain receipt, as before.
    let queued = deliver(&a, &b, "plain to a switch-off peer").await;
    assert!(queued.get("first_flight").is_none());
    assert_eq!(counter(&a, "secure_sent"), 0);
    assert_eq!(counter(&a, "secure_receipts_received"), 0);
    assert_eq!(counter(&a, "receipts_plain"), 0);
    deliver(&b, &a, "plain back").await;
    assert_eq!(received(&a), ["plain back"]);
    assert_eq!(
        counter(&a, "secure_receipts_sent"),
        0,
        "a plain text gets a plain receipt"
    );
    assert_eq!(inbox_entries(&b).len(), 1);
    assert!(
        raw_inbox(&b)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m.get("receipt").is_none())
    );
}

// ----- unsent direct sends give their message number back ----------------------------------------

/// A direct send with the shortest allowed timeout; the response is returned as it is.
async fn send_direct(from: &Peer, to: &Peer, text: &str, timeout_ms: u64) -> Response {
    from.node()
        .request(Request::Send {
            reply: None,
            channel: None,
            to: to.id,
            message: text.into(),
            timeout_ms,
        })
        .await
}

/// A pair with an established session and quiet state files (so bytes can be compared).
async fn established_pair() -> (Peer, Peer) {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "establish").await;
    wait_applied(&a, 1).await;
    settle_both(&a, &b).await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hundred_failed_direct_sends_to_an_offline_peer_leave_the_session_byte_identical() {
    let (a, mut b) = established_pair().await;
    let before = session_bytes(&a, b.id);
    b.stop().await;
    // B's port is free now and another test could take it: point the route at a closed port so
    // every send fails for the same reason (no connection), not by reaching someone else.
    a.node()
        .request(Request::Route {
            to: b.id,
            via: "127.0.0.1:1".parse().unwrap(),
            expected_peer: None,
        })
        .await;
    for index in 0..100 {
        let response = send_direct(&a, &b, &format!("offline {index}"), 100).await;
        assert!(!response.ok, "send {index} cannot be confirmed");
    }
    // Every failed send gave its number back: the file is exactly what it was, the cap never came
    // near, and nothing was left in the pending pool.
    assert_same(&session_bytes(&a, b.id), &before, "A's session file");
    assert_eq!(counter(&a, "session_full"), 0);
    assert_eq!(counter(&a, "sends_rolled_back"), 100);
    assert_eq!(
        counter(&a, "secure_sent"),
        1,
        "only the establishing text counts"
    );
    assert_eq!(counter(&a, "pending"), 0);
    assert_eq!(a.events_named("send_rolled_back").len(), 100);
    // The peer returns: the next send takes the very next number and is read (no gap at all).
    a.node()
        .request(Request::Route {
            to: b.id,
            via: b.addr,
            expected_peer: None,
        })
        .await;
    b.start_direct(&[&a], true).await;
    let response = send_direct(&a, &b, "after the outage", 5_000).await;
    assert!(response.ok, "{:?}", response.error);
    wait_received(&b, 2).await;
    assert_eq!(received(&b), ["establish", "after the outage"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_send_that_started_a_session_leaves_no_session_and_the_hello_key_unconsumed() {
    let (a, mut b) = secure_pair().await;
    let before = session_bytes(&a, b.id);
    let hello = session_file(&a, b.id)["peer_hello"].clone();
    assert!(hello.is_object());
    b.stop().await;
    let response = send_direct(&a, &b, "never leaves", 100).await;
    assert!(!response.ok);
    assert_same(
        &session_bytes(&a, b.id),
        &before,
        "no session, hello key back",
    );
    let file = session_file(&a, b.id);
    assert!(file["sessions"].as_array().unwrap().is_empty() && file["active"].is_null());
    assert_eq!(
        file["peer_hello"], hello,
        "the peer's hello key is unconsumed"
    );
    assert_eq!(a.events_named("session_started").len(), 1);
    assert_eq!(
        a.events_named("send_rolled_back")[0]["details"]["session_removed"],
        true
    );
    // The next send starts the session again with the SAME hello key, and B opens it.
    b.start_direct(&[&a], true).await;
    let response = send_direct(&a, &b, "the real first flight", 5_000).await;
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["first_flight"], "hello");
    wait_received(&b, 1).await;
    assert_eq!(received(&b), ["the real first flight"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_with_no_route_rolls_back_too() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    b.start_direct(&[&a], true).await;
    // A has the switch on and no route to B at all; B's hello reaches A.
    a.start_custom(vec![b.key], Vec::new(), true).await;
    wait_until("A to hold B's hello", || {
        a.state()
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_hello_id
            .is_some()
    })
    .await;
    wait_own_hello_recorded(&a, &b).await;
    let before = session_bytes(&a, b.id);
    for _ in 0..3 {
        let response = send_direct(&a, &b, "no way there", 200).await;
        assert!(!response.ok);
        assert!(response.error.unwrap().contains("no_route"));
    }
    assert_same(&session_bytes(&a, b.id), &before, "A's session file");
    assert_eq!(counter(&a, "sends_rolled_back"), 3);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_bytes_were_written_does_not_roll_back_and_the_next_send_decrypts_across_the_gap()
 {
    let (a, mut b) = established_pair().await;
    let before = session_bytes(&a, b.id);
    let b_identity = identity_of(&b);
    b.stop().await;
    // A listener that accepts, reads the whole envelope and never answers.
    let blackhole = Capture::start(b.addr);
    let response = send_direct(&a, &b, "swallowed", 400).await;
    assert!(!response.ok);
    blackhole.wait_for(&b_identity, a.key, 1).await;
    let swallowed = blackhole.answers(&b_identity, a.key).remove(0);
    let spent = header_of_identity(&b_identity, a.key, &swallowed).n;
    // The envelope was written, so the number stays spent.
    assert!(
        session_bytes(&a, b.id) != before,
        "no rollback after a write"
    );
    assert_eq!(counter(&a, "sends_rolled_back"), 0);
    assert!(a.events_named("send_rolled_back").is_empty());
    // The peer returns; the next send takes the next number and B reads it across the gap.
    blackhole.stop().await;
    b.start_direct(&[&a], true).await;
    let response = send_direct(&a, &b, "after the gap", 5_000).await;
    assert!(response.ok, "{:?}", response.error);
    wait_received(&b, 2).await;
    assert_eq!(received(&b), ["establish", "after the gap"]);
    assert_eq!(counter(&b, "undecryptable"), 0);
    let _ = spent;
}

/// The ratchet header of a `Secure` envelope, opened with an identity (a stopped peer's).
fn header_of_identity(
    receiver: &Identity,
    sender: PublicKey,
    envelope: &Envelope,
) -> ratchet::Header {
    receiver
        .open(sender, envelope)
        .unwrap()
        .decode_secure()
        .unwrap()
        .0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receive_between_the_encrypt_and_the_failure_prevents_the_rollback() {
    let (a, b) = established_pair().await;
    // The send is prepared (the number is spent) but fails later...
    let prepared = a
        .state()
        .prepare_text(
            b.id,
            b.key,
            Payload::text("prepared, never sent".into(), None, 0),
            &Destination::Direct,
        )
        .await
        .unwrap();
    let token = prepared.unsent;
    assert!(token.is_some());
    // ...and meanwhile a message from B arrives and is committed.
    let reply = packet(&b, &a, "arrived meanwhile").await;
    inject(&a, &reply).await.unwrap();
    wait_until("A's receipt for it", || {
        counter(&a, "secure_receipts_sent") == 1
    })
    .await;
    wait_until("B to apply it", || {
        counter(&b, "secure_receipts_received") >= 1
    })
    .await;
    let after_receive = records(&a, b.id);
    a.state().rollback_unsent(b.id, token).await;
    assert_eq!(counter(&a, "sends_rolled_back"), 0, "refused");
    assert_eq!(
        records(&a, b.id),
        after_receive,
        "nothing was restored over the receive"
    );
    // No corruption: both directions still work, B skips the number that never left.
    deliver(&a, &b, "after the refused rollback").await;
    deliver(&b, &a, "and back").await;
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(received(&b).last().unwrap(), "after the refused rollback");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_pending_pool_refuses_a_direct_send_before_the_ratchet_advances() {
    let (a, b) = established_pair().await;
    let before = session_bytes(&a, b.id);
    {
        let mut pending = a.state().pending.lock().unwrap();
        for _ in 0..MAX_PENDING {
            let (reply, _receive) = oneshot::channel();
            pending.insert(
                Uuid::new_v4(),
                Pending {
                    recipient: b.id,
                    own_text: false,
                    reply,
                },
            );
        }
    }
    let response = send_direct(&a, &b, "no room", 200).await;
    assert!(!response.ok);
    assert!(
        response
            .error
            .unwrap()
            .contains("pending-send limit reached")
    );
    assert_same(
        &session_bytes(&a, b.id),
        &before,
        "no message number was spent",
    );
    assert_eq!(counter(&a, "secure_sent"), 1);
    assert_eq!(
        counter(&a, "sends_rolled_back"),
        0,
        "nothing was encrypted to give back"
    );
}

// ----- a late race loser ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_race_loser_message_in_a_relay_mailbox_is_delivered_once_and_receipted() {
    // B must be the node with the SMALLER id (its session wins), so draw identities until it is.
    let (mut a, mut b) = loop {
        let (a, b) = (Peer::new("A"), Peer::new("B"));
        if b.id < a.id {
            break (a, b);
        }
    };
    let mail = Mail::new().await;
    mail.start_receiver(&mut b, &a, true).await;
    a.start_config(|config| {
        config.contacts = vec![b.key];
        config.routes = vec![Route {
            destination: b.id,
            via: b.addr,
            expected_peer: None,
        }];
    })
    .await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        wait_until("the hello exchange", || {
            me.state()
                .sessions
                .as_ref()
                .unwrap()
                .view(other.id)
                .peer_hello_id
                .is_some()
        })
        .await;
    }
    // Both sides start a session before either has heard from the other. B's first flight is lost.
    let _b_first = packet(&b, &a, "small node first flight, lost").await;
    let a_first = packet(&a, &b, "big node first flight").await;
    let a_late = packet(&a, &b, "big node late message").await;
    assert!(
        header_of(&a_late, &b, &a).init.is_some(),
        "still on its own first-flight chain"
    );
    // The race is decided: B (smaller id) keeps its session as the active one and holds A's
    // first-flight session retired; A's own session is dropped when B's first flight reaches it.
    inject(&b, &a_first).await.unwrap();
    wait_until("A to take B's session", || {
        let file = session_file(&a, b.id);
        file["sessions"].as_array().unwrap().len() == 1
            && file["sessions"][0]["role"] == "responder"
    })
    .await;
    // The winner becomes established at B: A writes on the winning session and B reads it.
    let winner_message = packet(&a, &b, "big node on the winning session").await;
    assert!(header_of(&winner_message, &b, &a).init.is_none());
    inject(&b, &winner_message).await.unwrap();
    assert_eq!(session_row(&b, &a)["session"], "established");
    let file = session_file(&b, a.id);
    assert_eq!(
        file["sessions"].as_array().unwrap().len(),
        2,
        "the retired loser is kept after the winner received: {file}"
    );
    wait_applied(&a, 1).await;
    let receipts_before = counter(&b, "secure_receipts_sent");
    // The loser's late message now arrives through the relay mailbox and is picked up by B.
    let deposit = Deposit::new(mail.relay_ref(), mail.label, b.key, &a_late).unwrap();
    let transport = a.state().mailbox_transport(mail.relay_ref()).await.unwrap();
    mailbox::protocol::deposit(
        transport,
        &deposit,
        outbox::now_ms().unwrap() + 120_000,
        120_000,
        &|| true,
    )
    .await
    .unwrap();
    wait_until("the late copy to be picked up and released", || {
        mail.relay_counts() == (0, 1)
    })
    .await;
    wait_until("the late text", || {
        received(&b).contains(&"big node late message".to_string())
    })
    .await;
    // Delivered exactly once, receipted (a Secure receipt on the winner), the copy acknowledged.
    let texts = received(&b);
    assert_eq!(
        texts
            .iter()
            .filter(|text| *text == "big node late message")
            .count(),
        1
    );
    assert_eq!(counter(&b, "undecryptable"), 0);
    wait_until("B's receipt for the late message", || {
        counter(&b, "secure_receipts_sent") == receipts_before + 1
    })
    .await;
    assert!(stored_receipt(&b, a_late.id).is_some());
    assert_eq!(inbox_entries(&b).len(), texts.len());
    // The session files are consistent: B keeps the winner active and the loser retired; A keeps
    // the winner only.
    let b_file = session_file(&b, a.id);
    let roles: Vec<(String, bool)> = b_file["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| {
            (
                record["role"].as_str().unwrap().to_string(),
                record["retired"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            ("initiator".to_string(), false),
            ("responder".to_string(), true)
        ]
    );
    assert_eq!(
        session_file(&a, b.id)["sessions"].as_array().unwrap().len(),
        1
    );
    // A second copy of the same late message is a duplicate: nothing is stored twice.
    let before = records(&b, a.id);
    inject(&b, &a_late).await.unwrap();
    assert_eq!(records(&b, a.id), before);
    assert_eq!(inbox_entries(&b).len(), texts.len());
}

// ----- size of a stored receipt -----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_receipt_is_about_two_kilobytes_of_json_per_saved_message() {
    let (a, b) = secure_pair().await;
    let queued = deliver(&a, &b, "measure the receipt").await;
    let id = uuid_of(&queued["message_id"]);
    wait_applied(&a, 1).await;
    let receipt = stored_receipt(&b, id).unwrap();
    let json_bytes = serde_json::to_vec(&receipt).unwrap().len();
    let inner = Inner::Receipt { message_id: id }.to_bytes().unwrap().len();
    let payload = open_stored(&a, &b, &receipt);
    let (header, ciphertext) = payload.decode_secure().unwrap();
    eprintln!(
        "MEASURED receipt: inner {inner} bytes, ratchet ciphertext {} bytes, header {} bytes, \
         outer envelope ciphertext {} bytes, envelope JSON {json_bytes} bytes",
        ciphertext.len(),
        header.to_bytes().len(),
        receipt.ciphertext.len()
    );
    assert_eq!(ciphertext.len(), inner + 16);
    // Measured: a 70-byte inner message, an 86-byte ratchet ciphertext and a 41-byte header give a
    // 483-byte outer ciphertext (the Secure payload is base64 inside the outer JSON) and an
    // envelope that is about 2 KB of JSON (the outer ciphertext is a decimal number array). A
    // receipt minted on a session that still attaches its first-flight block has a header that is
    // 41 bytes larger.
    assert!(
        receipt.ciphertext.len() < 700,
        "{}",
        receipt.ciphertext.len()
    );
    assert!(json_bytes < 3_000, "{json_bytes}");
    // 64 saved messages with a stored receipt each add about 130 KB: far below the 2 MiB limit.
    assert!(64 * json_bytes < 256 * 1024);
}

/// The `Secure` payload of a receipt that `b` minted for `a`.
fn open_stored(a: &Peer, b: &Peer, receipt: &Envelope) -> Payload {
    a.state().identity.open(b.key, receipt).unwrap()
}

// ----- a known limit: the one Secure query of a mailbox entry --------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mailbox_entrys_repeated_receipt_query_goes_plain_and_a_lost_answer_is_recovered() {
    // A mailbox entry never redelivers: after the deposit the worker sends receipt queries again
    // and again. Slice 3b minted ONE `Secure` query per entry and repeated the same ratchet
    // message, which the receiver consumed the first time (a label duplicate, never answered
    // again), so a lost answer was never recovered. Slice 4a part 1: the FIRST send of the minted
    // query is the Secure one, every repeat is the plain `ReceiptRequest`, which the receiver
    // answers every time from its stored receipt.
    let mail = Mail::new().await;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    mail.start_receiver(&mut b, &a, false).await;
    let (b_key, b_id, b_addr) = (b.key, b.id, b.addr);
    let start_a = move |config: &mut Config| {
        config.contacts = vec![b_key];
        config.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    };
    a.start_config(start_a).await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        wait_until("the hello exchange", || {
            me.state()
                .sessions
                .as_ref()
                .unwrap()
                .view(other.id)
                .peer_hello_id
                .is_some()
        })
        .await;
    }
    let queued = mail
        .deposit(&a, &b, "through the mailbox, receipt lost")
        .await;
    let id = uuid_of(&queued["message_id"]);
    // A's one Secure query reaches B, which does not hold the message yet: known false, consumed.
    wait_until("B to read the query", || {
        b.events_named("receipt_requested")
            .iter()
            .any(|e| e["details"]["secure"] == true && e["details"]["known"] == false)
    })
    .await;
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    // B picks the copy up while A is down: its receipt is minted, stored, then sent once and lost.
    // B stores the receipt BEFORE it sends it, and a failed send leaves no trace, so a stored
    // receipt does not mean the send is over: under load B's one send could land after A is back
    // (E-10). A sink on A's address swallows it instead, and the test waits until it is sent.
    a.stop().await;
    let sink = tokio::net::TcpListener::bind(a.addr).await.unwrap();
    let sink = tokio::spawn(async move {
        let mut links = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = sink.accept() => {
                    let Ok((stream, _)) = accepted else {
                        return;
                    };
                    links.spawn(async move {
                        let Ok(mut link) =
                            ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None))
                                .await
                        else {
                            return;
                        };
                        while let Ok(Some(_)) = link.recv_data().await {}
                    });
                }
                Some(_) = links.join_next(), if !links.is_empty() => {}
            }
        }
    });
    b.stop().await;
    mail.start_receiver(&mut b, &a, true).await;
    wait_until("the copy to be picked up", || mail.relay_counts() == (0, 1)).await;
    wait_until("B's stored receipt", || stored_receipt(&b, id).is_some()).await;
    let receipt_id = stored_receipt(&b, id).unwrap().id;
    wait_until("B's one send of the receipt, lost", || {
        b.events_named("originated")
            .iter()
            .any(|e| e["details"]["message_id"] == json!(receipt_id))
    })
    .await;
    sink.abort();
    let _ = sink.await;
    // A returns. Its recovery repeats the query, now as the PLAIN request: B answers it with the
    // stored receipt (unchanged, in a wrapper) and the entry becomes delivered, with nobody
    // injecting anything.
    a.start_config(start_a).await;
    wait_confirmed(&a, id).await;
    assert!(
        counter(&b, "receipts_resent") >= 1,
        "the stored receipt answered the plain repeat"
    );
    assert_eq!(
        counter(&b, "secure_receipts_sent"),
        1,
        "minted once, at the pickup; the plain repeat used the stored bytes"
    );
    let requests = b.events_named("receipt_requested");
    assert!(
        requests
            .iter()
            .any(|e| e["details"]["secure"] == true && e["details"]["known"] == false),
        "the first send was the Secure query"
    );
    assert!(
        requests
            .iter()
            .any(|e| e["details"].get("secure").is_none() && e["details"]["known"] == true),
        "a repeat was the plain request: {requests:?}"
    );
    let entry = raw_outbox_entry(&a, id);
    assert!(
        entry["query"].is_object(),
        "the minted query stays in the entry"
    );
    assert_eq!(entry["state"], "delivered");
    assert_eq!(
        counter(&a, "secure_requests_sent"),
        0,
        "A's restarted node minted no second Secure query (counters restart with the node)"
    );
}

// ----- slice 4a part 1: the inner id is the message id ---------------------------------------------

/// Slice 4a part 1: the inner id is THE message id. The 3a rule "the inner id must equal the
/// envelope id" is gone; this replaces its mutation-checked test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inner_message_with_another_id_than_its_envelope_is_accepted_and_stored_under_the_inner_id()
 {
    let (a, b) = secure_pair().await;
    let (outer, inner_id) = (Uuid::new_v4(), Uuid::new_v4());
    let plaintext = Inner::Text {
        sent_at_ms: 0,
        id: inner_id,
        text: "a re-sent message".into(),
        reply: None,
    }
    .to_bytes()
    .unwrap();
    start_by_hand(&a, &b).await;
    let envelope = seal_by_hand(&a, &b, &plaintext, outer).await;
    assert_ne!(envelope.id, inner_id);
    inject(&b, &envelope).await.unwrap();
    assert_eq!(received(&b), ["a re-sent message"]);
    assert_eq!(counter(&b, "secure_received"), 1);
    assert_eq!(counter(&b, "undecryptable"), 0);
    // The record, the listing, the read and the event all use the inner id.
    let entries = inbox_entries(&b);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["message_id"], json!(inner_id));
    assert_eq!(
        b.events_named("text_received")[0]["details"]["message_id"],
        json!(inner_id)
    );
    assert_eq!(read(&b, inner_id).await["text"], "a re-sent message");
    let raw = serde_json::from_slice::<Value>(&raw_state(&b, "inbox")).unwrap();
    assert_eq!(raw["version"], storage::version::INBOX);
    assert_eq!(raw["messages"][0]["message_id"], json!(inner_id));
    assert_eq!(raw["messages"][0]["packet"]["id"], json!(outer));
    let unknown = b
        .node()
        .request(Request::InboxRead {
            message_id: outer,
            source: None,
            channel: None,
        })
        .await;
    assert!(!unknown.ok, "the envelope id names no message");
    // The receipt names the inner id: A (which has no outbox entry for it) sees a receipt for
    // the inner id, never for the outer one.
    wait_until("the receipt", || receipts_for(&a, inner_id) == 1).await;
    assert_eq!(receipts_for(&a, outer), 0);
    assert!(
        stored_receipt(&b, inner_id).is_some(),
        "the Secure receipt is stored under the inner id"
    );
    // The file loads again (version 5 with a message_id).
    drop(Inbox::open(b.dir.0.join("control.sock.inbox.json"), &b.state().identity).unwrap());
    // Forgetting works by the inner id and keeps the marker keyed by it.
    let forget = b
        .node()
        .request(Request::InboxForget {
            message_id: inner_id,
            source: None,
            channel: None,
        })
        .await;
    assert!(forget.ok, "{:?}", forget.error);
    assert!(inbox_entries(&b).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inner_text_with_a_nil_id_is_malformed_and_saves_nothing() {
    let (a, b) = secure_pair().await;
    start_by_hand(&a, &b).await;
    // Valid JSON of the right shape, but a nil id: `Inner::to_bytes` would refuse to build it.
    let plaintext = json!({"version":pathweft_core::FORMAT,"kind":"text","id":Uuid::nil(),"text":"nil id","sent_at_ms":0}).to_string();
    let envelope = seal_by_hand(&a, &b, plaintext.as_bytes(), Uuid::new_v4()).await;
    let (before_sessions, before_inbox) = (session_bytes(&b, a.id), raw_state(&b, "inbox"));
    inject(&b, &envelope).await.unwrap();
    assert_eq!(
        b.events_named("undecryptable")[0]["details"]["reason"],
        "malformed"
    );
    assert_eq!(counter(&b, "secure_received"), 0);
    assert_same(&session_bytes(&b, a.id), &before_sessions, "session");
    assert_same(&raw_state(&b, "inbox"), &before_inbox, "inbox");
    assert!(received(&b).is_empty());
}

/// The original and a re-encryption of one message: two ratchet messages with different
/// ciphertexts under two envelope ids, one inner id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_deliveries_of_one_inner_id_under_different_envelopes_give_one_record() {
    let (a, b) = secure_pair().await;
    let inner_id = Uuid::new_v4();
    let plaintext = Inner::Text {
        sent_at_ms: 0,
        id: inner_id,
        text: "once only".into(),
        reply: None,
    }
    .to_bytes()
    .unwrap();
    start_by_hand(&a, &b).await;
    let (outer_one, outer_two) = (Uuid::new_v4(), Uuid::new_v4());
    let first = seal_by_hand(&a, &b, &plaintext, outer_one).await;
    let second = seal_by_hand(&a, &b, &plaintext, outer_two).await;
    assert_ne!(first.ciphertext, second.ciphertext, "different ciphertexts");
    inject(&b, &first).await.unwrap();
    wait_until("the first receipt", || receipts_for(&a, inner_id) == 1).await;
    let record_before = raw_state(&b, "inbox");
    let receipt_before = stored_receipt(&b, inner_id).expect("receipt stored");
    inject(&b, &second).await.unwrap();
    // One record, one event, one delivery; the second was a duplicate whose answer is the stored
    // receipt unchanged (in a wrapper).
    assert_eq!(inbox_entries(&b).len(), 1);
    assert_eq!(received(&b), ["once only"]);
    assert_eq!(counter(&b, "delivered_texts"), 1);
    assert_eq!(counter(&b, "secure_received"), 1);
    assert_eq!(counter(&b, "duplicates"), 1);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&b, "receipts_resent"), 1);
    // The inbox changed in one way only: the second ciphertext's label is remembered with the
    // message (so that a repeat of it is a duplicate too).
    let (before, after) = (
        serde_json::from_slice::<Value>(&record_before).unwrap(),
        serde_json::from_slice::<Value>(&raw_state(&b, "inbox")).unwrap(),
    );
    assert_eq!(
        after["messages"][0]["more_labels"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut stripped = after.clone();
    stripped["messages"][0]
        .as_object_mut()
        .unwrap()
        .remove("more_labels");
    assert_eq!(stripped, before, "nothing else changed");
    assert!(same_bytes(
        &stored_receipt(&b, inner_id).unwrap(),
        &receipt_before
    ));
    // The raw record is keyed by the first envelope's inner id, whichever carried it first.
    let raw = serde_json::from_slice::<Value>(&raw_state(&b, "inbox")).unwrap();
    assert_eq!(raw["messages"].as_array().unwrap().len(), 1);
    assert_eq!(raw["messages"][0]["message_id"], json!(inner_id));
    // A third delivery, now a label duplicate of the second (same ciphertext, new envelope id via
    // a redelivery wrapper): still no second record.
    let wrapper = a
        .state()
        .identity
        .seal(
            b.key,
            Payload::Redelivery {
                packet: second.clone(),
            },
        )
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    assert_eq!(inbox_entries(&b).len(), 1);
    assert_eq!(received(&b), ["once only"]);
    assert_eq!(
        counter(&b, "receipts_resent"),
        2,
        "the repeat of the re-encrypted copy is answered with the stored receipt too"
    );
}

/// An outbox entry whose envelope id is not its message id (what a re-encryption will queue in
/// part 2; here queued by hand): the receipt query names the INNER id (so the receiver can find
/// its record) and the receipt, which names the inner id, confirms the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outbox_entry_with_a_message_id_is_queried_and_confirmed_by_the_inner_id() {
    let (a, b) = secure_pair().await;
    short_wait(&a, 1000);
    one_query_only(&a);
    start_by_hand(&a, &b).await;
    let (outer, inner_id) = (Uuid::new_v4(), Uuid::new_v4());
    let plaintext = Inner::Text {
        sent_at_ms: 0,
        id: inner_id,
        text: "queued under another envelope id".into(),
        reply: None,
    }
    .to_bytes()
    .unwrap();
    let envelope = seal_by_hand(&a, &b, &plaintext, outer).await;
    // B stores its receipt but never sends it: the sender has to ask.
    *b.state().crash.lock().unwrap() = Some(CrashPoint::AfterReceiptStore);
    {
        let state = a.state();
        state
            .outbox
            .lock()
            .unwrap()
            .enqueue_inner_as(
                &state.identity,
                envelope,
                inner_id,
                &Payload::text("queued under another envelope id".into(), None, 0),
                60_000,
                outbox::now_ms().unwrap(),
                None,
            )
            .unwrap();
        state.outbox_wake.notify_one();
    }
    wait_received(&b, 1).await;
    wait_confirmed(&a, inner_id).await;
    let entry = raw_outbox_entry(&a, inner_id);
    assert_eq!(entry["message_id"], json!(inner_id));
    assert_eq!(entry["packet"]["id"], json!(outer));
    assert_eq!(entry["state"], "delivered");
    assert!(
        entry["query"].is_object(),
        "the Secure query was minted for the entry"
    );
    assert_eq!(counter(&a, "secure_requests_sent"), 1);
    // B answered the query about the inner id with the receipt it had stored under it.
    let stored = stored_receipt(&b, inner_id).expect("stored under the inner id");
    assert_eq!(entry["receipt_id"], json!(stored.id));
    assert_eq!(counter(&b, "receipts_resent"), 1);
    assert!(
        b.events_named("receipt_requested")
            .iter()
            .any(|e| e["details"]["message_id"] == json!(inner_id) && e["details"]["known"] == true),
        "the query named the inner id"
    );
    assert!(
        b.events_named("receipt_requested")
            .iter()
            .all(|e| e["details"]["message_id"] != json!(outer))
    );
    assert_eq!(counter(&a, "undecryptable"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
}
