//! Forward secrecy, slice 4a part 2: `SessionReset` and the re-encryption of unconfirmed outbox
//! entries onto a new session, on real nodes over loopback. Child of the slice 3a `secure` tests,
//! so it reuses their fixtures; see `docs/sessions.md` and `docs/forward-secrecy-spec.md`.
//!
//! Arranged, not reached naturally (each test says so where it happens): a receiver that lost its
//! session state (its session file is deleted while the node is stopped), a hello key that was
//! deleted (the `issued` list is emptied while the node is quiet), orphaned outbox entries (the
//! sender's session records are wiped while the node is quiet), an evicted seen-label log (the log
//! is trimmed in the file), forged ratchet headers (crafted by the test with the sender's real
//! identity), and a retired record that has sent (edited into the file).
use super::*;

// ----- fixtures -------------------------------------------------------------------------------

fn hex_key(value: &Value) -> [u8; 32] {
    let mut out = [0_u8; 32];
    hex::decode_to_slice(value.as_str().unwrap(), &mut out).unwrap();
    out
}

/// Every own sending key listed by any session record of `owner` for `other`, oldest first.
fn sending_keys(owner: &Peer, other: &Peer) -> Vec<[u8; 32]> {
    session_file(owner, other.id)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|record| {
            record["recent_send_pubs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .map(|key| hex_key(&key))
        .collect()
}

fn reset_from(from: &Peer, to: &Peer, key: [u8; 32], reason: ResetReason, floor: u64) -> Envelope {
    from.state()
        .identity
        .seal(
            to.key,
            Payload::SessionReset {
                failed_ratchet_pub: key,
                reason,
                hello_floor: floor,
            },
        )
        .unwrap()
}

/// A ratchet message with a chosen header and garbage ciphertext, authenticated by the outer
/// envelope of `from` (as a contact that sends something the receiver cannot read).
fn forged(from: &Peer, to: &Peer, ratchet_pub: [u8; 32], n: u32) -> Envelope {
    let header = ratchet::Header {
        ratchet_pub,
        pn: 0,
        n,
        init: None,
    };
    from.state()
        .identity
        .seal(to.key, Payload::secure(&header, &[7_u8; 40]))
        .unwrap()
}

fn queued_kind(peer: &Peer, kind: &str) -> usize {
    peer.events_named("queued")
        .iter()
        .filter(|event| event["details"]["kind"] == kind)
        .count()
}

fn outbox_kind(peer: &Peer, kind: &str) -> usize {
    peer.outbox_entries()
        .iter()
        .filter(|entry| entry["kind"] == kind)
        .count()
}

/// The ratchet header of an envelope `owner` sealed to `to` (read with the sender-side open).
fn sent_header(owner: &Peer, to: &Peer, envelope: &Envelope) -> ratchet::Header {
    owner
        .state()
        .identity
        .open_sent(to.key, envelope)
        .unwrap()
        .decode_secure()
        .unwrap()
        .0
}

/// The raw outbox entries of `owner` that carry a message (no kind), packets as stored.
fn raw_messages(owner: &Peer) -> Vec<Value> {
    let raw: Value = serde_json::from_slice(&raw_state(owner, "outbox")).unwrap();
    raw["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"].is_null())
        .cloned()
        .collect()
}

fn entry_envelope(entry: &Value) -> Envelope {
    serde_json::from_value(entry["packet"].clone()).unwrap()
}

/// `b` loses its whole session state for `a` (the file is deleted while the node is stopped) and
/// starts again. The clock is first moved past every hello id `b` ever issued (now seeded from the
/// wall clock in milliseconds).
async fn lose_state(b: &mut Peer, a: &Peer) {
    let next = session_file(b, a.id)["next_hello_id"].as_u64().unwrap();
    wait_until("the clock to pass the old hello ids", || {
        outbox::now_ms().unwrap() >= next
    })
    .await;
    b.stop().await;
    fs::remove_file(b.sessions_dir().join(format!("{}.json", a.id))).unwrap();
    b.start_direct(&[a], true).await;
}

/// B (and A) settled after one message from A: receipts applied, hello bookkeeping done.
async fn settle_after_one(a: &Peer, b: &Peer) {
    wait_applied(a, 1).await;
    wait_minted(b, 1).await;
    settle_hellos(b, a, 2).await;
    settle_acks(a, b).await;
}

async fn wait_event(peer: &Peer, name: &str, count: usize) {
    wait_until(name, || peer.events_named(name).len() >= count).await;
}

// ----- the main recoveries --------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_that_lost_its_session_file_asks_for_a_reset_and_the_unconfirmed_message_arrives_once()
 {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    // Arrangement: B's session file (and with it its hello keys) is gone; its inbox is kept.
    lose_state(&mut b, &a).await;
    assert_eq!(inbox_entries(&b).len(), 1);

    let queued = queue(&a, &b, "m2").await;
    let id = uuid_of(&queued["message_id"]);
    wait_for_outbox(a.node(), id, "delivered").await;
    wait_until("m2 to arrive", || received(&b).len() == 2).await;
    assert_eq!(received(&b), ["m1", "m2"]);
    assert_eq!(inbox_entries(&b).len(), 2, "m2 is stored exactly once");

    // B could not read A's message and asked: no_session, one reset.
    let undecryptable = b.events_named("undecryptable");
    assert_eq!(undecryptable.len(), 1);
    assert_eq!(undecryptable[0]["details"]["reason"], "no_session");
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(queued_kind(&b, "reset"), 1);
    // A marked the session dead once, kept going, and re-encrypted its unconfirmed message.
    let lost = a.events_named("session_lost");
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0]["details"]["contact"], json!(b.id));
    assert_eq!(lost[0]["details"]["reason"], "no_session");
    assert_eq!(counter(&a, "resets_received"), 1);
    assert_eq!(counter(&a, "sessions_lost"), 1);
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    assert_eq!(a.events_named("session_started").len(), 2);
    assert_eq!(b.events_named("session_started").len(), 2);
    // The entry kept its identity: same message id, new envelope.
    let entry = raw_messages(&a)
        .into_iter()
        .find(|entry| entry["message_id"] == json!(id))
        .expect("the entry keeps its message id");
    assert_ne!(entry_envelope(&entry).id, id);

    // The conversation continues both ways on the new session.
    deliver(&b, &a, "b1 after").await;
    deliver(&a, &b, "m3").await;
    assert_eq!(received(&b), ["m1", "m2", "m3"]);
    assert_eq!(received(&a), ["b1 after"]);
    assert_eq!(counter(&a, "undecryptable"), 0);
    // The finished reset entry is cleared by the hello driver, like a finished hello.
    wait_until("the reset entry to be cleared", || {
        outbox_kind(&b, "reset") == 0
    })
    .await;
}

/// E-26: a reset that arrives while a queued text is between its encryption and its outbox save
/// still re-encrypts that text, at once. Before the fix the reset could run in that gap, found
/// nothing to re-encrypt, and the text was saved sealed under the lost session; the receiver had
/// already asked for that key and did not ask again, so the text waited for a hello-driver pass
/// (up to a minute). Arranged: the send is paused at that point (test hook) and the reset, naming
/// the key the paused text was sealed with and B's real hello floor, is injected there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_that_arrives_while_a_queued_text_is_being_saved_still_re_encrypts_it_at_once() {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    lose_state(&mut b, &a).await;

    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *a.state().queue_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
    let state = a.state().clone();
    let to = b.id;
    let queued = tokio::spawn(async move {
        state
            .queue_text(to, Payload::text("m2".into(), None, 0), 60_000, None)
            .await
    });
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .expect("the queued send to reach the pause");
    // m2 is encrypted (its session saved) but not yet in the outbox.
    let key = *sending_keys(&a, &b).last().unwrap();
    let floor = {
        let sessions = b.state().sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        sessions
            .hello_floor_locked(&guard, outbox::now_ms().unwrap())
            .unwrap()
    };
    let reset = reset_from(&b, &a, key, ResetReason::NoSession, floor);
    let state = a.state().clone();
    let injected = tokio::spawn(async move { state.received(reset).await });
    // Give the reset every chance to run inside the gap (with the fix it waits for the lock).
    sleep(Duration::from_millis(500)).await;
    release.notify_one();
    let m2 = uuid_of(&queued.await.unwrap().unwrap()["message_id"]);
    injected.await.unwrap().unwrap();
    wait_event(&a, "reset_applied", 1).await;

    // The reset found the saved entry and re-encrypted it before reporting, without a driver pass.
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    let entry = raw_messages(&a)
        .into_iter()
        .find(|entry| entry["message_id"] == json!(m2))
        .expect("the entry keeps its message id");
    assert_ne!(entry_envelope(&entry).id, m2, "a new envelope");

    wait_for_outbox(a.node(), m2, "delivered").await;
    wait_until("m2 to arrive", || received(&b).iter().any(|t| t == "m2")).await;
    assert_eq!(received(&b).iter().filter(|t| *t == "m2").count(), 1);
    assert_eq!(counter(&a, "messages_reencrypted"), 1, "re-encrypted once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_flight_naming_a_deleted_hello_key_gets_an_unknown_hello_reset_and_recovers() {
    let (a, b) = secure_pair().await;
    // Arrangement: B deleted its hello keys (the list is emptied while the node is quiet); A still
    // holds the public half of one and will name it in its first flight.
    edit_session_file(&b, a.id, |file| file["issued"] = json!([]));
    let queued = queue(&a, &b, "names a deleted key").await;
    assert_eq!(queued["first_flight"], "hello");
    let id = uuid_of(&queued["message_id"]);
    wait_for_outbox(a.node(), id, "delivered").await;
    wait_until("the message", || received(&b).len() == 1).await;
    assert_eq!(received(&b), ["names a deleted key"]);
    let undecryptable = b.events_named("undecryptable");
    assert_eq!(undecryptable[0]["details"]["reason"], "unknown_hello");
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(
        a.events_named("session_lost")[0]["details"]["reason"],
        "unknown_hello"
    );
    assert_eq!(a.events_named("session_started").len(), 2);
    assert_eq!(inbox_entries(&b).len(), 1);
    deliver(&b, &a, "back").await;
    deliver(&a, &b, "and forth").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_was_delivered_before_the_loss_comes_back_re_encrypted_as_a_duplicate() {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    // Arrangement: B saves m2 and then "crashes" before it answers, so A never gets the receipt.
    *b.state().crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let m2 = uuid_of(&queue(&a, &b, "m2").await["message_id"]);
    wait_until("m2 to be saved", || inbox_entries(&b).len() == 2).await;
    wait_until("the crash point to be used", || {
        b.state().crash.lock().unwrap().is_none()
    })
    .await;
    lose_state(&mut b, &a).await;
    assert_eq!(inbox_entries(&b).len(), 2, "m2 survives in the inbox");
    let m3 = uuid_of(&queue(&a, &b, "m3").await["message_id"]);
    wait_for_outbox(a.node(), m2, "delivered").await;
    wait_for_outbox(a.node(), m3, "delivered").await;
    wait_until("m3 to arrive", || received(&b).len() == 3).await;
    // m2 and its re-encrypted copy: one record, one event, and the copy was answered.
    assert_eq!(received(&b), ["m1", "m2", "m3"]);
    assert_eq!(inbox_entries(&b).len(), 3);
    assert_eq!(counter(&a, "messages_reencrypted"), 2);
    assert!(counter(&b, "duplicates") >= 1);
    assert_eq!(read(&b, m2).await["text"], "m2");
}

// ----- stale stored bytes -----------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stored_receipt_sealed_under_a_lost_session_is_replaced_by_a_fresh_one_the_sender_can_read()
 {
    let (a, mut b) = secure_pair().await;
    let m1 = uuid_of(&deliver(&a, &b, "m1").await["message_id"]);
    settle_after_one(&a, &b).await;
    let original = recorded_wire(&a).pop().unwrap();
    assert_eq!(original.id, m1);
    let stale = receipts::stored_receipt(&b, m1).expect("B stored a receipt for m1");
    lose_state(&mut b, &a).await;
    // B starts a new responder session from A's next (re-encrypted) first flight.
    let m2 = uuid_of(&queue(&a, &b, "m2").await["message_id"]);
    wait_for_outbox(a.node(), m2, "delivered").await;
    let (minted, applied, resent_before) = (
        counter(&b, "secure_receipts_sent"),
        counter(&a, "secure_receipts_received"),
        resent(&b),
    );
    // A duplicate of m1 (its label is in B's inbox) must NOT get the stored bytes: their ratchet
    // key belongs to a session B no longer has. A fresh receipt is minted and A can read it.
    inject(&b, &original).await.unwrap();
    wait_until("a fresh receipt to be minted", || {
        counter(&b, "secure_receipts_sent") > minted
    })
    .await;
    wait_until("A to read it", || {
        counter(&a, "secure_receipts_received") > applied
    })
    .await;
    assert_eq!(resent(&b), resent_before, "no stale resend");
    let now = receipts::stored_receipt(&b, m1).unwrap();
    assert!(
        !receipts::same_bytes(&stale, &now),
        "the stored bytes were replaced"
    );
    assert_eq!(inbox_entries(&b).len(), 2);
}

// ----- classification ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_straggler_of_an_older_chain_causes_no_reset_but_a_gap_on_the_live_chain_does() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    deliver(&b, &a, "r1").await;
    deliver(&a, &b, "m2").await;
    wait_applied(&a, 2).await;
    wait_minted(&b, 1).await;
    settle_hellos(&b, &a, 2).await;
    let keys = sending_keys(&a, &b);
    assert!(keys.len() >= 2, "A's key moved on after B's answer");
    let (old, live) = (keys[0], *keys.last().unwrap());

    // A straggler: an auth failure for an OLDER ratchet key (a made-up number on it).
    inject(&b, &forged(&a, &b, old, 50)).await.unwrap();
    assert_eq!(counter(&b, "stragglers_ignored"), 1);
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(queued_kind(&b, "reset"), 0);

    // Arrangement: the gap is crafted (a header on the live chain 3000 numbers ahead), the way
    // 1000+ lost messages in a row would arrive.
    inject(&b, &forged(&a, &b, live, 3000)).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(queued_kind(&b, "reset"), 1);
    assert_eq!(counter(&b, "stragglers_ignored"), 1);
    // A named key is one of its own: the session is marked dead.
    wait_event(&a, "session_lost", 1).await;
    assert_eq!(
        a.events_named("session_lost")[0]["details"]["reason"],
        "skip_limit"
    );
    assert_eq!(a.events_named("session_lost").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_secure_receipt_replayed_after_its_label_was_evicted_is_a_lost_message_not_a_reset()
{
    let (a, b) = secure_pair().await;
    let m1 = uuid_of(&deliver(&a, &b, "m1").await["message_id"]);
    settle_after_one(&a, &b).await;
    let receipt = receipts::stored_receipt(&b, m1).expect("B's Secure receipt");
    // Arrangement: the seen-label log is trimmed in the file, as 512 newer labels would have
    // pushed this one out. The receipt's key is consumed, its number is below nr().
    edit_session_file(&a, b.id, |file| {
        for record in file["sessions"].as_array_mut().unwrap() {
            record["seen_labels"] = json!([]);
        }
    });
    let before = session_bytes(&a, b.id);
    inject(&a, &receipt).await.unwrap();
    assert_eq!(counter(&a, "stale_ignored"), 1);
    assert_eq!(counter(&a, "resets_sent"), 0);
    assert_eq!(queued_kind(&a, "reset"), 0);
    assert_same(&session_bytes(&a, b.id), &before, "session");
}

/// E-23: when each stored skipped key of `owner`'s sessions with `contact` was made (0: not
/// stamped), read from the private session file.
fn skipped_made(owner: &Peer, contact: NodeId) -> Vec<u64> {
    session_file(owner, contact)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|record| record["ratchet"]["skipped"].as_array().unwrap().clone())
        .map(|key| key["made_ms"].as_u64().unwrap_or(0))
        .collect()
}

/// E-23 (owner decision D-11 K6): a stored skipped message key is deleted 8 days after it was
/// made; the late message it would have opened is then a lost message (`stale_ignored`), never a
/// reset. At exactly 8 days the key is still kept and its message still opens. Arranged: B's
/// session clock is moved forward (`session_skew_ms`) and its hello pass woken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skipped_key_is_deleted_eight_days_after_it_was_made_and_its_late_message_is_then_lost() {
    use crate::sessions::{CLOCK_SET_MS, SKIPPED_KEY_MAX_AGE_MS};
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "start").await;
    let lost = packet(&a, &b, "lost").await;
    let kept = packet(&a, &b, "kept").await;
    let now = packet(&a, &b, "now").await;
    inject(&b, &now).await.unwrap();
    wait_received(&b, 2).await;
    // Two keys were skipped, and each got its time when B saved the session.
    let made = skipped_made(&b, a.id);
    assert_eq!(made.len(), 2, "{made:?}");
    assert!(made.iter().all(|at| *at >= CLOCK_SET_MS), "{made:?}");
    let oldest = *made.iter().min().unwrap();
    // Exactly 8 days after the oldest was made, nothing is deleted.
    let store = b.state().sessions.as_ref().unwrap();
    let outcome = store
        .expire_outcome(a.id, oldest + SKIPPED_KEY_MAX_AGE_MS)
        .await
        .unwrap();
    assert_eq!(outcome.skipped_expired, 0);
    assert_eq!(skipped_made(&b, a.id).len(), 2);
    // A late message whose key is still kept opens.
    inject(&b, &kept).await.unwrap();
    wait_received(&b, 3).await;
    // A minute past 8 days by B's clock, the hello pass deletes the remaining key.
    b.state()
        .session_skew_ms
        .store(SKIPPED_KEY_MAX_AGE_MS + 60_000, Ordering::Relaxed);
    b.state().hello_wake.notify_one();
    wait_event(&b, "skipped_keys_expired", 1).await;
    let event = b.events_named("skipped_keys_expired").remove(0);
    assert_eq!(event["details"]["count"], 1);
    assert_eq!(event["details"]["contact"], json!(a.id));
    assert_eq!(counter(&b, "skipped_keys_expired"), 1);
    assert!(skipped_made(&b, a.id).is_empty());
    // The message that key would have opened is now a lost message: not shown, no reset.
    inject(&b, &lost).await.unwrap();
    assert!(!received(&b).contains(&"lost".to_string()));
    assert_eq!(counter(&b, "stale_ignored"), 1);
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(queued_kind(&b, "reset"), 0);
}

/// E-23, the device-was-off case: keys made more than 8 days before the node starts are deleted by
/// the startup pass, before any message is handled. Arranged: B is stopped and the time of its
/// stored skipped key is moved back in the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_started_more_than_eight_days_after_a_skipped_key_was_made_deletes_it_at_startup() {
    use crate::sessions::SKIPPED_KEY_MAX_AGE_MS;
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "start").await;
    let lost = packet(&a, &b, "lost").await;
    let now = packet(&a, &b, "now").await;
    inject(&b, &now).await.unwrap();
    wait_received(&b, 2).await;
    assert_eq!(skipped_made(&b, a.id).len(), 1);
    b.stop().await;
    let long_ago = crate::outbox::now_ms().unwrap() - SKIPPED_KEY_MAX_AGE_MS - 60_000;
    edit_session_file(&b, a.id, |file| {
        for record in file["sessions"].as_array_mut().unwrap() {
            for key in record["ratchet"]["skipped"].as_array_mut().unwrap() {
                key["made_ms"] = json!(long_ago);
            }
        }
    });
    b.start_direct(&[&a], true).await;
    wait_event(&b, "skipped_keys_expired", 1).await;
    assert_eq!(counter(&b, "skipped_keys_expired"), 1);
    assert!(skipped_made(&b, a.id).is_empty());
    inject(&b, &lost).await.unwrap();
    assert!(!received(&b).contains(&"lost".to_string()));
    assert_eq!(counter(&b, "stale_ignored"), 1);
    assert_eq!(counter(&b, "resets_sent"), 0);
}

// ----- the rate limit and the cap ---------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_undecryptable_messages_in_a_burst_make_one_reset_per_ten_minutes() {
    let (a, b) = secure_pair().await;
    let key = [0x42_u8; 32];
    for n in 0..20 {
        inject(&b, &forged(&a, &b, key, n)).await.unwrap();
    }
    assert_eq!(counter(&b, "undecryptable"), 20);
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(counter(&b, "resets_suppressed"), 19);
    assert_eq!(queued_kind(&b, "reset"), 1);
    // After ten minutes (the test moves the limiter's clock) the same key may be reported again.
    b.state()
        .reset_skew_ms
        .store(10 * 60 * 1000 + 1, Ordering::Relaxed);
    inject(&b, &forged(&a, &b, key, 20)).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 2);
    // A different key is its own rate-limit slot.
    inject(&b, &forged(&a, &b, [0x43; 32], 0)).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_most_sixteen_reset_entries_are_live_they_are_never_messages_and_a_switch_off_start_drops_them()
 {
    let (mut a, mut b) = secure_pair().await;
    a.stop().await; // nobody receives, so every reset stays live in B's outbox
    for index in 0..20_u8 {
        inject(&b, &forged_for_a(&a, &b, [index + 1; 32]))
            .await
            .unwrap();
    }
    assert_eq!(counter(&b, "resets_sent"), 16);
    assert_eq!(counter(&b, "resets_suppressed"), 4);
    let reasons: Vec<Value> = b
        .events_named("reset_suppressed")
        .iter()
        .map(|event| event["details"]["reason"].clone())
        .collect();
    assert!(reasons.iter().all(|reason| reason == "cap"), "{reasons:?}");
    assert_eq!(outbox_kind(&b, "reset"), 16);
    assert_eq!(outbox_kind(&b, "message"), 16 - 16, "no entry is a message");
    assert!(
        b.outbox_entries()
            .iter()
            .all(|entry| entry["kind"] == "reset"),
        "{:?}",
        b.outbox_entries()
    );
    // Hidden from messages exactly as hellos are: nothing in the recorded wire of messages.
    assert!(recorded_wire(&b).is_empty());
    // Started with the switch off, the node drops them (a switch-off node never sends one).
    b.stop().await;
    b.start_direct(&[&a], false).await;
    assert_eq!(b.outbox_entries().len(), 0);
    a.start_direct(&[&b], true).await;
}

/// A forged message of the stopped node `a` (its identity still signs it) to `b`.
fn forged_for_a(a: &Peer, b: &Peer, key: [u8; 32]) -> Envelope {
    let identity = storage::load_identity(&a.dir.0.join("identity.json")).unwrap();
    let header = ratchet::Header {
        ratchet_pub: key,
        pn: 0,
        n: 0,
        init: None,
    };
    identity
        .seal(b.key, Payload::secure(&header, &[7_u8; 40]))
        .unwrap()
}

// ----- receiving resets -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_reset_is_processed_once_a_stale_one_cannot_match_a_newer_session_and_an_unknown_key_is_ignored()
 {
    let (mut a, b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    let key = *sending_keys(&a, &b).last().unwrap();
    let reset = reset_from(&b, &a, key, ResetReason::Auth, 1);
    inject(&a, &reset).await.unwrap();
    wait_until("the receipt of the reset", || {
        receipts_for(&b, reset.id) == 1
    })
    .await;
    assert_eq!(a.events_named("session_lost").len(), 1);
    assert_eq!(counter(&a, "sessions_lost"), 1);
    // The very same envelope again: dropped, nothing processed twice.
    inject(&a, &reset).await.unwrap();
    assert_eq!(a.events_named("session_lost").len(), 1);
    assert_eq!(counter(&a, "resets_received"), 1);
    assert_eq!(counter(&a, "duplicates"), 1);

    // A new session starts (nothing is sent), and the node restarts: new ratchet keys.
    let first = packet(&a, &b, "after the reset").await;
    assert!(header_of(&first, &b, &a).init.is_some());
    assert_ne!(*sending_keys(&a, &b).last().unwrap(), key);
    restart(&mut a, &[&b]).await;
    let bytes = session_bytes(&a, b.id);
    // The same payload in a NEW envelope (a stale reset) matches nothing and changes nothing.
    let stale = reset_from(&b, &a, key, ResetReason::Auth, 1);
    inject(&a, &stale).await.unwrap();
    wait_until("the receipt of the stale reset", || {
        receipts_for(&b, stale.id) == 1
    })
    .await;
    assert_eq!(counter(&a, "resets_ignored"), 1);
    // (The event log spans the restart; the counter belongs to the new run.)
    assert_eq!(counter(&a, "sessions_lost"), 0, "no loss");
    assert_eq!(a.events_named("session_lost").len(), 1);
    assert_same(&session_bytes(&a, b.id), &bytes, "session");
    // A key we never used: ignored, receipted, no state change.
    let unknown = reset_from(&b, &a, [0x77; 32], ResetReason::NoSession, 1);
    inject(&a, &unknown).await.unwrap();
    wait_until("the receipt of the unknown reset", || {
        receipts_for(&b, unknown.id) == 1
    })
    .await;
    assert_eq!(counter(&a, "resets_ignored"), 2);
    assert_same(&session_bytes(&a, b.id), &bytes, "session");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redelivered_reset_is_processed_and_receipted_so_a_reset_entry_can_complete() {
    let (a, b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    let key = *sending_keys(&a, &b).last().unwrap();
    let reset = reset_from(&b, &a, key, ResetReason::Auth, 1);
    let wrapper = b
        .state()
        .identity
        .seal(
            a.key,
            Payload::Redelivery {
                packet: reset.clone(),
            },
        )
        .unwrap();
    inject(&a, &wrapper).await.unwrap();
    wait_until("the receipt of the original", || {
        receipts_for(&b, reset.id) == 1
    })
    .await;
    assert_eq!(a.events_named("session_lost").len(), 1);
    // A second wrapper (the receipt was lost): idempotent and receipted again.
    let again = b
        .state()
        .identity
        .seal(
            a.key,
            Payload::Redelivery {
                packet: reset.clone(),
            },
        )
        .unwrap();
    inject(&a, &again).await.unwrap();
    wait_until("the second receipt", || receipts_for(&b, reset.id) == 2).await;
    assert_eq!(a.events_named("session_lost").len(), 1);
    assert_eq!(counter(&a, "resets_ignored"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_with_the_switch_off_parses_a_reset_stores_nothing_and_sends_the_plain_receipt() {
    let (a, b) = pair(true, false).await;
    sleep(Duration::from_millis(300)).await;
    let reset = reset_from(&a, &b, [0x11; 32], ResetReason::NoSession, 5);
    inject(&b, &reset).await.unwrap();
    wait_until("the plain receipt", || receipts_for(&a, reset.id) == 1).await;
    assert_eq!(counter(&b, "resets_ignored"), 1);
    assert_eq!(counter(&b, "resets_received"), 1);
    assert!(!b.sessions_dir().exists() || fs::read_dir(b.sessions_dir()).unwrap().count() == 0);
    assert!(inbox_entries(&b).is_empty());
    assert_eq!(b.events_named("session_lost").len(), 0);
    // A redelivery wrapper of it is receipted again.
    let wrapper = a
        .state()
        .identity
        .seal(
            b.key,
            Payload::Redelivery {
                packet: reset.clone(),
            },
        )
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_until("the second receipt", || receipts_for(&a, reset.id) == 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hello_that_arrived_before_the_reset_is_kept_and_one_that_arrived_before_it_but_is_older_is_dropped()
 {
    // E-46: these offers must be newer than the real clock-based Hello already used.
    const BASE: u64 = u64::MAX - 10;
    for newer_arrives_first in [true, false] {
        let (a, b) = secure_pair().await;
        // A starts a session (nothing is sent) and so holds no hello of B any more.
        let first = packet(&a, &b, "x").await;
        let key = header_of(&first, &b, &a).ratchet_pub;
        let held = |peer: &Peer| {
            session_file(peer, b.id)["peer_hello"]["id"]
                .as_u64()
                .map(|id| id - BASE)
        };
        let reset = |floor: u64| reset_from(&b, &a, key, ResetReason::NoSession, BASE + floor);
        if newer_arrives_first {
            // B's fresh hello (id 5, issued after it lost its state) arrives BEFORE the reset
            // whose floor is 3: it is newer than the floor and is kept.
            inject(&a, &forged_hello(&b, &a, BASE + 5, 0xa5))
                .await
                .unwrap();
            inject(&a, &reset(3)).await.unwrap();
            assert_eq!(held(&a), Some(5), "a hello at or above the floor is kept");
            assert_eq!(a.events_named("session_lost").len(), 1);
            let next = packet(&a, &b, "y").await;
            assert_eq!(
                header_of(&next, &b, &a).init.unwrap().hello_id,
                Some(BASE + 5),
                "the next session uses the kept hello"
            );
        } else {
            // An older hello (id 1) is held when the reset (floor 3) arrives: dropped. B's fresh
            // hello (id 5) arrives AFTER it and is stored as usual.
            inject(&a, &forged_hello(&b, &a, BASE + 1, 0xa1))
                .await
                .unwrap();
            assert_eq!(held(&a), Some(1));
            inject(&a, &reset(3)).await.unwrap();
            assert_eq!(held(&a), None, "a hello below the floor is dropped");
            inject(&a, &forged_hello(&b, &a, BASE + 5, 0xa5))
                .await
                .unwrap();
            assert_eq!(held(&a), Some(5));
            let next = packet(&a, &b, "y").await;
            assert_eq!(
                header_of(&next, &b, &a).init.unwrap().hello_id,
                Some(BASE + 5)
            );
        }
    }
}

/// E-27: the reset's floor is kept, so a hello issued before the contact lost its state that arrives
/// AFTER the reset is refused (and still receipted), also after the node restarts; a hello at the
/// floor is stored and used as before. Arranged as the test above: forged hellos and a forged
/// reset, sealed with B's real identity, with ids above `BASE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hello_below_the_reset_floor_that_arrives_after_the_reset_is_refused_even_after_a_restart()
 {
    const BASE: u64 = u64::MAX - 10;
    let (mut a, b) = secure_pair().await;
    // A starts a session (nothing is sent) and so holds no hello of B any more.
    let first = packet(&a, &b, "x").await;
    let key = header_of(&first, &b, &a).ratchet_pub;
    let held = |peer: &Peer| {
        session_file(peer, b.id)["peer_hello"]["id"]
            .as_u64()
            .map(|id| id - BASE)
    };
    inject(
        &a,
        &reset_from(&b, &a, key, ResetReason::NoSession, BASE + 3),
    )
    .await
    .unwrap();
    assert_eq!(a.events_named("session_lost").len(), 1);
    assert_eq!(held(&a), None);
    assert_eq!(session_file(&a, b.id)["peer_hello_floor"], json!(BASE + 3));

    // A delayed hello from before B lost its state (id 1, below the floor 3): refused.
    let stale = forged_hello(&b, &a, BASE + 1, 0xa1);
    inject(&a, &stale).await.unwrap();
    assert_eq!(held(&a), None, "a hello below the reset floor is refused");
    assert_eq!(counter(&a, "hello_refused"), 1);
    let refused = a.events_named("hello_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["details"]["reason"], "below_reset_floor");
    assert_eq!(refused[0]["details"]["id"], json!(BASE + 1));
    wait_until("the refused hello's receipt", || {
        receipts_for(&b, stale.id) == 1
    })
    .await;

    // The floor is durable: after a restart another old hello (id 2) is still refused.
    restart(&mut a, &[&b]).await;
    inject(&a, &forged_hello(&b, &a, BASE + 2, 0xa2))
        .await
        .unwrap();
    assert_eq!(held(&a), None);
    assert_eq!(counter(&a, "hello_refused"), 1, "counted in the new run");
    assert_eq!(a.events_named("hello_refused").len(), 2);

    // A hello AT the floor (B's lowest unused id) is stored and the next session uses it.
    inject(&a, &forged_hello(&b, &a, BASE + 3, 0xa3))
        .await
        .unwrap();
    assert_eq!(held(&a), Some(3));
    assert_eq!(a.events_named("hello_refused").len(), 2);
    let next = packet(&a, &b, "y").await;
    assert_eq!(
        header_of(&next, &b, &a).init.unwrap().hello_id,
        Some(BASE + 3)
    );
}

// ----- re-encryption: healing, crashes, mailbox ------------------------------------------------

/// A sender whose entries are orphaned: B is stopped, A queued `texts` (one session), and then A's
/// session records are wiped (arranged: a lost sender state). Nothing was delivered.
async fn a_with_orphans(texts: &[&str]) -> (Peer, Peer, Vec<Uuid>) {
    let (a, mut b) = secure_pair().await;
    b.stop().await;
    let mut ids = Vec::new();
    for text in texts {
        ids.push(uuid_of(&queue(&a, &b, text).await["message_id"]));
    }
    edit_session_file(&a, b.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
    (a, b, ids)
}

async fn finish_orphans(a: &Peer, b: &mut Peer, ids: &[Uuid], texts: &[&str]) {
    b.start_direct(&[a], true).await;
    for id in ids {
        // E-32 (D-51): scheduling-only wait on this test's delivery receipt; 30 s covers the
        // product's 10 s receipt-recovery window under heavy load.
        wait_for_outbox_30(a.node(), *id, "delivered").await;
    }
    wait_until("the texts", || received(b).len() >= texts.len()).await;
    let mut got = received(b);
    got.sort();
    let mut want: Vec<String> = texts.iter().map(|t| t.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "every message exactly once");
    assert_eq!(inbox_entries(b).len(), texts.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hello_driver_re_encrypts_orphaned_entries_without_any_reset() {
    let (a, mut b, ids) = a_with_orphans(&["h1", "h2"]).await;
    // Arrangement: no reset ever arrives; only a driver pass (woken here) notices the orphans.
    a.state().hello_wake.notify_one();
    wait_until("the entries to be re-encrypted", || {
        counter(&a, "messages_reencrypted") == 2
    })
    .await;
    assert_eq!(a.events_named("session_lost").len(), 0);
    assert_eq!(counter(&a, "resets_received"), 0);
    // A second pass finds nothing to do and writes nothing.
    // (The outbox worker's own retry bookkeeping changes the file; the envelopes must not.)
    let (envelopes, sessions) = (envelope_ids(&a), session_bytes(&a, b.id));
    let before = counter(&a, "messages_reencrypted");
    a.state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&a, "messages_reencrypted"), before);
    assert_eq!(envelope_ids(&a), envelopes, "no entry was rewritten");
    assert_same(&session_bytes(&a, b.id), &sessions, "session");
    finish_orphans(&a, &mut b, &ids, &["h1", "h2"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_re_encryption_after_an_accepted_automatic_drop_off_is_sent_directly_without_a_new_copy()
{
    let (a, mut b, ids) = a_with_orphans(&["accepted"]).await;
    // The node dropped this entry off by itself and the relay accepted the copy.
    {
        let mut outbox = a.state().outbox.lock().unwrap();
        let entry = raw_messages(&a)[0].clone();
        let relay = MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let deposit = Deposit::new(relay, Uuid::new_v4(), b.key, &entry_envelope(&entry)).unwrap();
        outbox.force_accepted_drop_off(ids[0], deposit, outbox::now_ms().unwrap());
    }
    a.state().hello_wake.notify_one();
    wait_until("the entry to be re-encrypted", || {
        counter(&a, "messages_reencrypted") == 1
    })
    .await;
    let entry = raw_messages(&a)[0].clone();
    assert!(entry.get("mailbox").is_none(), "no second copy: {entry}");
    assert!(entry["drop_off_ms"].is_u64(), "the drop-off stays recorded");
    assert_ne!(entry_envelope(&entry).id, ids[0]);
    // The message arrives by direct delivery of the new envelope.
    b.start_direct(&[&a], true).await;
    wait_for_outbox(a.node(), ids[0], "delivered").await;
    wait_until("the text", || received(&b).len() == 1).await;
    assert_eq!(received(&b), ["accepted"]);
}

fn envelope_ids(a: &Peer) -> Vec<Uuid> {
    raw_messages(a)
        .iter()
        .map(|e| entry_envelope(e).id)
        .collect()
}

/// The (ratchet key, number) of every message entry of `a`, read with its own identity.
fn entry_labels(a: &Peer, b: &Peer) -> Vec<([u8; 32], u32)> {
    raw_messages(a)
        .iter()
        .map(|entry| {
            let header = sent_header(a, b, &entry_envelope(entry));
            (header.ratchet_pub, header.n)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_after_the_new_session_was_saved_and_before_the_outbox_rewrite_loses_a_number_and_nothing_else()
 {
    let (mut a, mut b, ids) = a_with_orphans(&["c1", "c2", "c3"]).await;
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterReencryptEncrypt);
    let error = a
        .state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("simulated crash"), "{error:#}");
    // What the crash left: the new session is saved with one number spent; every entry still
    // carries its old envelope.
    let file = session_file(&a, b.id);
    assert_eq!(file["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(file["sessions"][0]["sends_since_last_receive"], 1);
    let raw = raw_messages(&a);
    assert!(raw.iter().all(|entry| entry["message_id"].is_null()));
    assert_eq!(
        raw.iter()
            .map(|e| entry_envelope(e).id)
            .collect::<HashSet<_>>(),
        ids.iter().copied().collect::<HashSet<_>>()
    );
    // The node restarts; its first driver pass heals all three.
    restart(&mut a, &[&b]).await;
    wait_until("all three re-encrypted", || {
        counter(&a, "messages_reencrypted") == 3
    })
    .await;
    // The lost number (0) is a gap; no (key, number) pair is used twice.
    let labels = entry_labels(&a, &b);
    assert_eq!(labels.iter().collect::<HashSet<_>>().len(), 3);
    let mut numbers: Vec<u32> = labels.iter().map(|(_, n)| *n).collect();
    numbers.sort();
    assert_eq!(numbers, [1, 2, 3]);
    finish_orphans(&a, &mut b, &ids, &["c1", "c2", "c3"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crash_in_the_middle_of_the_outbox_rewrite_leaves_the_rest_to_the_next_pass() {
    let (mut a, mut b, ids) = a_with_orphans(&["d1", "d2", "d3"]).await;
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterReencryptEntry);
    let error = a
        .state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("simulated crash"), "{error:#}");
    // Exactly one entry was rewritten before the crash (it keeps its message id).
    let raw = raw_messages(&a);
    assert_eq!(
        raw.iter()
            .filter(|entry| !entry["message_id"].is_null())
            .count(),
        1
    );
    restart(&mut a, &[&b]).await;
    wait_until("the other two re-encrypted", || {
        counter(&a, "messages_reencrypted") == 2
    })
    .await;
    let labels = entry_labels(&a, &b);
    assert_eq!(
        labels.iter().collect::<HashSet<_>>().len(),
        3,
        "no key reused"
    );
    let mut numbers: Vec<u32> = labels.iter().map(|(_, n)| *n).collect();
    numbers.sort();
    assert_eq!(numbers, [0, 1, 2]);
    finish_orphans(&a, &mut b, &ids, &["d1", "d2", "d3"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_mailbox_copy_is_acknowledged_triggers_one_reset_and_comes_back_re_encrypted_through_the_relay()
 {
    let (mail, a, b) = mail_setup().await;
    // Arrangement: A names a hello key that B does not hold.
    edit_session_file(&a, b.id, |file| {
        let id = file["peer_hello"]["id"].as_u64().unwrap();
        file["peer_hello"]["id"] = json!(id + 1000);
    });
    let queued = mail.deposit(&a, &b, "through the mailbox twice").await;
    let id = uuid_of(&queued["message_id"]);
    // The first, unreadable copy is acknowledged (the relay stops serving it) and ONE reset goes.
    wait_until("the unreadable copy to be released", || {
        mail.relay_counts().1 >= 1
    })
    .await;
    wait_until("the reset", || counter(&b, "resets_sent") == 1).await;
    // A re-encrypts the entry (a new mailbox copy of a new envelope); B picks it up exactly once.
    wait_for_outbox(a.node(), id, "delivered").await;
    wait_until("the text", || received(&b).len() == 1).await;
    assert_eq!(received(&b), ["through the mailbox twice"]);
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    wait_until("both copies released", || mail.relay_counts() == (0, 2)).await;
    assert_eq!(inbox_entries(&b).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pickup_copy_whose_reset_cannot_be_queued_is_not_acknowledged_until_it_can() {
    let (mail, a, b) = mail_setup().await;
    // Arrangement: B's outbox holds 50 queued entries to a recipient it never pinned (they stay
    // queued), so a reset would leave fewer than 16 slots free and is refused.
    let stranger = Identity::generate().unwrap();
    let mut filler = Vec::new();
    for index in 0..50 {
        let envelope = b
            .state()
            .identity
            .seal(
                stranger.public_key(),
                Payload::text(format!("filler {index}"), None, 0),
            )
            .unwrap();
        filler.push(envelope.id);
        b.state()
            .outbox
            .lock()
            .unwrap()
            .enqueue(envelope, 60_000, outbox::now_ms().unwrap())
            .unwrap();
    }
    edit_session_file(&a, b.id, |file| {
        let id = file["peer_hello"]["id"].as_u64().unwrap();
        file["peer_hello"]["id"] = json!(id + 1000);
    });
    mail.deposit(&a, &b, "reset has no room").await;
    wait_until("the reset to be suppressed", || {
        counter(&b, "resets_suppressed") >= 1
    })
    .await;
    sleep(Duration::from_millis(2500)).await;
    assert_eq!(mail.relay_counts().0, 1, "the copy stays on the relay");
    assert_eq!(counter(&b, "resets_sent"), 0);
    // Room is made; the next pickup round queues the reset and releases the copy.
    for id in &filler {
        let mut outbox = b.state().outbox.lock().unwrap();
        outbox.cancel(*id).unwrap();
        outbox.forget(*id).unwrap();
    }
    wait_until("the reset to be queued", || counter(&b, "resets_sent") == 1).await;
    wait_until("the copy to be released", || mail.relay_counts().0 == 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_whose_new_mailbox_copy_no_longer_fits_fails_cleanly_and_visibly() {
    let mail = Mail::new().await;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    // B without pickup: nothing is read, the relay just keeps the copies.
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
    // Arrangement: an entry built by hand. Its stored envelope is a small real ratchet message
    // (so it fits a mailbox copy), but its sealed inner payload is the largest escape-heavy text:
    // sealed as a first flight it no longer fits a mailbox copy. (The node's own send refuses such
    // a text before it spends a number, so no natural flow makes this entry.)
    start_by_hand(&a, &b).await;
    let small = seal_by_hand(
        &a,
        &b,
        &Inner::Text {
            sent_at_ms: 0,
            id: Uuid::new_v4(),
            text: "x".into(),
            reply: None,
        }
        .to_bytes()
        .unwrap(),
        Uuid::new_v4(),
    )
    .await;
    let id = small.id;
    let deposit = Deposit::new(mail.relay_ref(), mail.label, b.key, &small).unwrap();
    let big = Payload::text("\u{1}".repeat(512), None, 0);
    a.state()
        .outbox
        .lock()
        .unwrap()
        .enqueue_inner(
            &a.state().identity,
            small,
            &big,
            120_000,
            outbox::now_ms().unwrap(),
            Some(deposit),
        )
        .unwrap();
    wait_until("the relay to hold the copy", || mail.relay_counts().0 == 1).await;
    // Arrangement: A lost its sessions.
    edit_session_file(&a, b.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
    a.state().hello_wake.notify_one();
    wait_until("the failure", || counter(&a, "reencrypt_failed") == 1).await;
    let entry = a
        .outbox_entries()
        .into_iter()
        .find(|entry| entry["message_id"] == json!(id))
        .expect("the entry is still listed");
    assert_eq!(entry["state"], "expired");
    assert_eq!(entry["last_error"], "reencryption_failed");
    let events = a.events_named("reencrypt_failed");
    assert_eq!(events[0]["details"]["reason"], "mailbox_copy_too_large");
    assert_eq!(counter(&a, "messages_reencrypted"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_naming_a_retired_loser_re_encrypts_onto_the_active_session_without_session_lost() {
    let (a, b) = secure_pair().await;
    let mut b = b;
    b.stop().await;
    let id = uuid_of(&queue(&a, &b, "on the loser").await["message_id"]);
    let loser_key = *sending_keys(&a, &b).last().unwrap();
    // Arrangement: the record the entry was sealed under is a retired race loser that had sent,
    // and a second record is active (no natural flow leaves a retired record with sending keys:
    // an initiator loser is dropped at once and a responder loser never sends).
    edit_session_file(&a, b.id, |file| {
        let mut active = file["sessions"][0].clone();
        active["id"] = json!(2);
        active["recent_send_pubs"] = json!([hex::encode([0x5a_u8; 32])]);
        file["sessions"][0]["retired"] = json!(true);
        file["sessions"].as_array_mut().unwrap().push(active);
        file["next_session_id"] = json!(3);
        file["active"] = json!(2);
    });
    let before = raw_messages(&a).len();
    let b_identity = storage::load_identity(&b.dir.0.join("identity.json")).unwrap();
    let reset = b_identity
        .seal(
            a.key,
            Payload::SessionReset {
                failed_ratchet_pub: loser_key,
                reason: ResetReason::Auth,
                hello_floor: 1,
            },
        )
        .unwrap();
    // B is stopped: the receipt cannot be sent, the reset itself is processed first.
    let _ = inject(&a, &reset).await;
    assert_eq!(counter(&a, "resets_received"), 1);
    assert_eq!(
        counter(&a, "sessions_lost"),
        0,
        "a retired loser is not a lost session"
    );
    assert_eq!(a.events_named("session_lost").len(), 0);
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    assert_eq!(
        a.events_named("session_started").len(),
        1,
        "no new session was started"
    );
    let applied = a.events_named("reset_applied");
    assert_eq!(applied[0]["details"]["session"], "retired");
    let file = session_file(&a, b.id);
    assert_eq!(file["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(file["active"], json!(2));
    let entries = raw_messages(&a);
    assert_eq!(entries.len(), before);
    assert_eq!(entries[0]["message_id"], json!(id));
    assert_ne!(entry_envelope(&entries[0]).id, id);
}

// ----- D11 probes: can an old reset tear down a live session? --------------------------------

/// D11 probe (a). The very same reset envelope, byte for byte, replayed after the receiver
/// restarted (so the router's in-memory envelope-id filter is empty). The reset already removed
/// the record it named, so it matches nothing: no second loss, no state change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d11_the_identical_reset_envelope_replayed_after_a_restart_matches_nothing() {
    let (mut a, b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    let key = *sending_keys(&a, &b).last().unwrap();
    let reset = reset_from(&b, &a, key, ResetReason::Auth, 1);
    inject(&a, &reset).await.unwrap();
    wait_until("the receipt of the reset", || {
        receipts_for(&b, reset.id) == 1
    })
    .await;
    assert_eq!(a.events_named("session_lost").len(), 1);
    // The conversation goes on under a new session, then A restarts.
    deliver(&a, &b, "m2").await;
    settle_acks(&a, &b).await;
    restart(&mut a, &[&b]).await;
    let bytes = session_bytes(&a, b.id);
    inject(&a, &reset).await.unwrap();
    wait_until("the receipt of the replayed reset", || {
        receipts_for(&b, reset.id) == 2
    })
    .await;
    assert_eq!(counter(&a, "resets_received"), 1);
    assert_eq!(counter(&a, "resets_ignored"), 1);
    assert_eq!(counter(&a, "sessions_lost"), 0);
    assert_eq!(a.events_named("session_lost").len(), 1, "no second loss");
    assert_same(&session_bytes(&a, b.id), &bytes, "session");
    deliver(&a, &b, "m3").await;
    assert_eq!(received(&b), ["m1", "m2", "m3"]);
}

/// D11 probe (b). A GENUINE reset that was held back on the path and released only after the
/// two sides recovered another way (B lost its state, B's own first flight restarted the
/// conversation and A promoted it). The old reset names a key of the now-retired record: it may
/// drop that record, but never the live session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d11_a_held_back_genuine_reset_released_after_recovery_never_touches_the_live_session() {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    let old_key = *sending_keys(&a, &b).last().unwrap();
    // Arrangement: B loses its session records (as in restart test N1, its hello keys and its
    // note of A's hello survive, so B speaks `Secure` again at once).
    b.stop().await;
    edit_session_file(&b, a.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
    b.start_direct(&[&a], true).await;
    // Arrangement: the reset B would send for a message on the old session, held back by the
    // path (sealed with B's real identity, exactly as B's node seals it).
    let held = reset_from(&b, &a, old_key, ResetReason::NoSession, 1);
    // B speaks first: its first flight restarts the conversation at A (pending), A's receipt
    // reaches B, B's SessionAck proves it and A promotes.
    deliver(&b, &a, "b1").await;
    wait_event(&a, "session_restarted", 1).await;
    let started = a.events_named("session_started").len();
    let live_before = session_file(&a, b.id)["active"].clone();
    inject(&a, &held).await.unwrap();
    wait_until("the receipt of the held reset", || {
        receipts_for(&b, held.id) == 1
    })
    .await;
    assert_eq!(
        a.events_named("session_lost").len(),
        0,
        "the live session survives"
    );
    assert_eq!(session_file(&a, b.id)["active"], live_before);
    let applied = a.events_named("reset_applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(applied[0]["details"]["session"], "retired", "{applied:?}");
    deliver(&a, &b, "a2").await;
    deliver(&b, &a, "b2").await;
    assert_eq!(
        a.events_named("session_started").len(),
        started,
        "no new session"
    );
    assert_eq!(received(&b), ["m1", "a2"]);
    assert_eq!(received(&a), ["b1", "b2"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_queue_travels_secure_with_custom_hops_and_survives_reencryption() {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    lose_state(&mut b, &a).await;

    let chat: AppChannel = "org.example.chat".parse().unwrap();
    let queued = a
        .node()
        .request_for_app(
            chat.clone(),
            &[b.id],
            crate::AppOperation::Queue {
                to: b.id,
                message: "secure app after reset".into(),
                lifetime_ms: Some(crate::MAX_WAIT_MS),
                hops: Some(2),
            },
        )
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    let queued = queued.result.unwrap();
    assert_eq!(queued["hops"], 2);
    let id = uuid_of(&queued["message_id"]);

    wait_for_outbox(a.node(), id, "delivered").await;
    wait_until("reencrypted app text to arrive", || {
        !b.events_named("app_text_received").is_empty()
    })
    .await;
    assert_eq!(counter(&a, "messages_reencrypted"), 1);

    let outbox = a
        .node()
        .request_for_app(chat.clone(), &[b.id], crate::AppOperation::Outbox {})
        .await
        .result
        .unwrap();
    assert_eq!(outbox["entries"].as_array().unwrap().len(), 1);
    assert_eq!(outbox["entries"][0]["message_id"], json!(id));
    assert_eq!(outbox["entries"][0]["hops"], 2);
    assert_eq!(outbox["entries"][0]["state"], "delivered");

    let entry = raw_messages(&a)
        .into_iter()
        .find(|entry| entry["message_id"] == json!(id))
        .expect("re-encrypted app entry keeps message_id");
    assert_ne!(entry_envelope(&entry).id, id);
    assert_eq!(entry_envelope(&entry).remaining_hops, 2);

    let read = b
        .node()
        .request(Request::InboxRead {
            message_id: id,
            source: None,
            channel: Some(chat),
        })
        .await;
    assert_eq!(read.result.unwrap()["text"], "secure app after reset");
}

/// D-16: an app over its outbox cap is refused BEFORE anything is encrypted, so a forward-secrecy
/// session does not lose a message number (the session file is byte for byte the same).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_over_an_outbox_cap_is_refused_before_the_ratchet_advances() {
    let (a, mut b) = secure_pair().await;
    deliver(&a, &b, "m1").await;
    settle_after_one(&a, &b).await;
    // With the peer down every queued send stays in the outbox, still counting for its app.
    b.stop().await;

    let queue = |app: &str, text: String| {
        let app: AppChannel = app.parse().unwrap();
        let peer = b.id;
        let node = a.node();
        async move {
            node.request_for_app(
                app,
                &[peer],
                crate::AppOperation::Queue {
                    to: peer,
                    message: text,
                    lifetime_ms: Some(60_000),
                    hops: None,
                },
            )
            .await
        }
    };
    for index in 0..crate::outbox::APP_OUTBOX_PER_APP {
        let queued = queue("org.example.chat", format!("chat {index}")).await;
        assert!(queued.ok, "{:?}", queued.error);
    }
    let before = session_bytes(&a, b.id);
    let entries_before = a.outbox_entries().len();
    let refused = queue("org.example.chat", "one too many".into()).await;
    assert!(!refused.ok);
    assert!(
        refused.error.unwrap().contains("already has 8 saved sends"),
        "a clear error"
    );
    // Nothing was saved, and the ratchet was not advanced.
    assert_same(&session_bytes(&a, b.id), &before, "A's session file");
    assert_eq!(
        a.outbox_entries().len(),
        entries_before,
        "nothing was saved"
    );

    // The owner is not limited by the app caps, and its send does spend a message number.
    let owner = a
        .node()
        .request(Request::Queue {
            reply: None,
            to: b.id,
            message: "owner text".into(),
            ttl_ms: 60_000,
            channel: None,
        })
        .await;
    assert!(owner.ok, "{:?}", owner.error);
    assert!(session_bytes(&a, b.id) != before);

    // All apps together: 24 entries, then a fourth app is refused, again without a trace.
    for app in ["org.example.notes", "org.example.mail"] {
        for index in 0..crate::outbox::APP_OUTBOX_PER_APP {
            let queued = queue(app, format!("{app} {index}")).await;
            assert!(queued.ok, "{:?}", queued.error);
        }
    }
    let before = session_bytes(&a, b.id);
    let entries_before = a.outbox_entries().len();
    let refused = queue("org.example.late", "no room".into()).await;
    assert!(!refused.ok);
    assert_eq!(
        refused.error.as_deref(),
        Some("outbox full; forget terminal entries first"),
        "the app cannot distinguish shared capacity from a full outbox"
    );
    assert_same(&session_bytes(&a, b.id), &before, "A's session file");
    assert_eq!(
        a.outbox_entries().len(),
        entries_before,
        "nothing was saved"
    );
}
