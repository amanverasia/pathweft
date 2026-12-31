//! Forward secrecy, slice 4b-2: `Inner::SessionAck` sent once, best effort (D2), fail-closed strict
//! restart mode (D7 & D14), `peer_silent` after 20 unanswered sends (D8), millisecond-seeded hello
//! IDs (D9), event-id alignment (`message_id` + `envelope_id`, D10), and 3-node relay duplicate
//! filter forwarding a re-encrypted copy (R1).
//!
//! Arranged, not reached naturally: lost session state (session file deleted or records cleared
//! while quiet), `drop_next_session_ack` hook (the next `SessionAck` is minted but its one
//! transmit is lost), `CrashPoint` hooks, `session_skew_ms` / `hello_pass` clock movement, and
//! crafted future inner kind for mixed-version safety.
use super::*;
use crate::sessions::{PEER_SILENT_AFTER, PENDING_TTL_MS};

async fn settle_both(a: &Peer, b: &Peer) {
    wait_applied(a, 1).await;
    wait_minted(a, 1).await;
    wait_applied(b, 1).await;
    wait_minted(b, 1).await;
    settle_hellos(b, a, 2).await;
    settle_acks(a, b).await;
}

async fn establish(a: &Peer, b: &Peer) {
    deliver(a, b, "init-a").await;
    deliver(b, a, "init-b").await;
    settle_both(a, b).await;
}

async fn wait_event(peer: &Peer, name: &str, count: usize) {
    wait_until(name, || peer.events_named(name).len() >= count).await;
}

/// The `received_ms` of `other`'s waiting restart request, as the owner's prompt shows it.
fn shown_request(peer: &Peer, other: &Peer) -> u64 {
    session_row(peer, other)["restart_request"]["received_ms"]
        .as_u64()
        .expect("a restart request is waiting")
}

fn wipe_sessions(peer: &Peer, contact: NodeId) {
    edit_session_file(peer, contact, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
}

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

/// Live Hello entries in `owner`'s outbox to `recipient`, as (envelope id, advertised Hello key
/// id). Used by the E-46 fixture to tell a stale Hello envelope from a replacement by the key it
/// advertises, without removing every live Hello.
fn live_hello_keys(owner: &Peer, recipient: &Peer) -> Vec<(Uuid, u64)> {
    let Ok(raw) = serde_json::from_slice::<Value>(&raw_state(owner, "outbox")) else {
        return Vec::new();
    };
    raw["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["kind"] == "hello"
                && matches!(
                    entry["state"].as_str(),
                    Some("queued" | "in_flight" | "unconfirmed")
                )
        })
        .filter_map(|entry| {
            let envelope = entry_envelope(entry);
            if envelope.destination != recipient.id {
                return None;
            }
            match owner
                .state()
                .identity
                .open_sent(recipient.key, &envelope)
                .ok()?
            {
                Payload::Hello { id, .. } => Some((envelope.id, id)),
                _ => None,
            }
        })
        .collect()
}

// ----- A1: one-message restarter: the ack promotes at once; a lost ack waits for the next message -

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_one_message_restarter_promotes_via_session_ack_and_a_lost_ack_waits_for_the_next_message()
 {
    // Part 1: A restarts and sends ONE message. B creates pending P and receipts on P; A's new
    // session receives that receipt and sends its one SessionAck; B promotes P at once, so B's
    // reply is delivered without A ever sending a second message.
    let (mut a, b) = secure_pair().await;
    establish(&a, &b).await;

    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;

    deliver(&a, &b, "only-one-message").await;
    wait_event(&b, "session_restarted", 1).await;
    assert!(counter(&a, "session_acks_sent") >= 1);
    assert!(counter(&b, "session_acks_received") >= 1);
    assert!(session_row(&b, &a)["restart_pending"].is_null());
    assert_eq!(inbox_entries(&b).len(), 2, "SessionAck never enters inbox");

    // B's reply arrives cleanly on the promoted session with NO second text from A.
    deliver(&b, &a, "reply-after-ack").await;
    assert!(received(&a).contains(&"reply-after-ack".to_string()));

    // Part 2, the documented limit (spec section 8): the one ack is lost; it is sent once, with
    // no retry. B stays pending and keeps writing on the old session, which A lost: A ignores B's
    // reply as a straggler (no reset: A's new session has received a message) and B's entry
    // waits. A's next message proves the session: B promotes, re-encrypts the waiting reply onto
    // the promoted session, and A reads it.
    let (mut a2, b2) = secure_pair().await;
    establish(&a2, &b2).await;
    let b2_acks_before = counter(&b2, "session_acks_received");

    a2.stop().await;
    wipe_sessions(&a2, b2.id);
    a2.start_direct(&[&b2], true).await;
    a2.state()
        .drop_next_session_ack
        .store(true, Ordering::Relaxed);

    deliver(&a2, &b2, "one-msg-lost-ack").await;
    wait_event(&b2, "session_restart_pending", 1).await;
    wait_until("A2 to mint its one (dropped) ack", || {
        counter(&a2, "session_acks_sent") == 1
    })
    .await;
    let reply = queue(&b2, &a2, "reply-waits-for-proof").await;
    let reply_id = uuid_of(&reply["message_id"]);
    wait_until("A2 to ignore the reply as a straggler", || {
        counter(&a2, "stragglers_ignored") >= 1
    })
    .await;
    sleep(Duration::from_millis(300)).await;
    assert!(!received(&a2).contains(&"reply-waits-for-proof".to_string()));
    assert!(
        !session_row(&b2, &a2)["restart_pending"].is_null(),
        "B2 is still pending"
    );
    assert_eq!(counter(&b2, "restarts_promoted"), 0);
    assert_eq!(
        counter(&b2, "session_acks_received"),
        b2_acks_before,
        "the lost ack is not sent again"
    );
    assert_eq!(counter(&a2, "resets_sent"), 0);

    // A2's next message proves the session: B2 promotes and moves the waiting reply over.
    deliver(&a2, &b2, "second-from-restarter").await;
    wait_event(&b2, "session_restarted", 1).await;
    b2.state().outbox_wake.notify_one();
    wait_for_outbox(b2.node(), reply_id, "delivered").await;
    assert!(received(&a2).contains(&"reply-waits-for-proof".to_string()));
    assert_eq!(
        counter(&a2, "session_acks_sent"),
        1,
        "one ack per session start, never a retry"
    );
}

// ----- A2: SessionAck never enters inbox, never receipted, replay is harmless duplicate ---------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_session_ack_is_never_stored_or_receipted_and_replays_are_harmless() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;

    let inbox_before = inbox_entries(&b).len();
    let minted_before = counter(&b, "secure_receipts_sent");
    let receipts_before = counter(&b, "receipts");
    let acks_before = counter(&b, "session_acks_received");
    let restarts_before = counter(&b, "restarts_promoted");

    // Build and inject a genuine Inner::SessionAck on an already-active session (no pending).
    let ack_env = seal_by_hand(
        &a,
        &b,
        &Inner::SessionAck {}.to_bytes().unwrap(),
        Uuid::new_v4(),
    )
    .await;
    inject(&b, &ack_env).await.unwrap();
    wait_until("ack received", || {
        counter(&b, "session_acks_received") == acks_before + 1
    })
    .await;
    assert_eq!(inbox_entries(&b).len(), inbox_before, "never stored");
    assert_eq!(
        counter(&b, "secure_receipts_sent"),
        minted_before,
        "never receipted"
    );
    assert_eq!(counter(&b, "receipts"), receipts_before);
    assert_eq!(
        counter(&b, "restarts_promoted"),
        restarts_before,
        "no pending -> nothing promoted"
    );

    // Replay the exact same SessionAck wrapped in Redelivery: Duplicate { answer: None }, zero effect.
    let dups_before = counter(&b, "duplicates");
    let replay = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: ack_env })
        .unwrap();
    inject(&b, &replay).await.unwrap();
    wait_until("replayed ack counted as duplicate", || {
        counter(&b, "duplicates") == dups_before + 1
    })
    .await;
    assert_eq!(counter(&b, "session_acks_received"), acks_before + 1);
    assert_eq!(counter(&b, "secure_receipts_sent"), minted_before);
    assert_eq!(inbox_entries(&b).len(), inbox_before);
}

// ----- A3: SessionAck crash points (before mint -> driver heals; after mint -> next msg proves) -

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_session_ack_crash_before_mint_heals_on_restart_and_after_mint_recovers_on_next_msg() {
    // Part 1: CrashPoint::BeforeSessionAckMint — ack_due is durable on disk; restart heals via hello_pass.
    let (mut a, b) = secure_pair().await;
    establish(&a, &b).await;
    wait_until("initial ack settled", || {
        counter(&b, "session_acks_received") >= 1
    })
    .await;
    let b_acks_before = counter(&b, "session_acks_received");

    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    *a.state().crash.lock().unwrap() = Some(CrashPoint::BeforeSessionAckMint);

    let f0 = packet(&a, &b, "a3-before-mint").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    // Wait until A's establishing commit saved `ack_due: true` (then crashed before minting).
    wait_until("ack_due persisted on A", || {
        session_file(&a, b.id)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ack_due"] == json!(true))
    })
    .await;
    assert_eq!(counter(&b, "restarts_promoted"), 0);

    // Restart A: its startup hello_pass sees `ack_due == true`, mints & sends SessionAck -> B promotes!
    restart(&mut a, &[&b]).await;
    wait_event(&b, "session_restarted", 1).await;
    assert_eq!(counter(&b, "session_acks_received"), b_acks_before + 1);
    assert!(
        session_file(&a, b.id)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("ack_due").is_none())
    );

    // Part 2: CrashPoint::AfterSessionAckMint — ack_due cleared on mint before send; restart sends
    // no duplicate ack, and A's next text proves and promotes B cleanly.
    let (mut a2, b2) = secure_pair().await;
    establish(&a2, &b2).await;

    a2.stop().await;
    wipe_sessions(&a2, b2.id);
    a2.start_direct(&[&b2], true).await;
    *a2.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);

    let f0_2 = packet(&a2, &b2, "a3-after-mint").await;
    inject(&b2, &f0_2).await.unwrap();
    wait_event(&b2, "session_restart_pending", 1).await;
    wait_until("A2 crashed after minting (ack_due cleared)", || {
        a2.state().crash.lock().unwrap().is_none()
    })
    .await;
    assert_eq!(counter(&b2, "restarts_promoted"), 0);

    restart(&mut a2, &[&b2]).await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        counter(&b2, "restarts_promoted"),
        0,
        "after-mint crash cleared ack_due so no automatic resend"
    );
    deliver(&a2, &b2, "a3-next-text-proves").await;
    wait_event(&b2, "session_restarted", 1).await;
}

// ----- E-34: no SessionAck to a blocked contact; the owed ack waits for an unblock --------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e34_an_ack_owed_to_a_contact_blocked_since_is_not_sent_until_unblock() {
    let (mut a, b) = secure_pair().await;
    establish(&a, &b).await;
    wait_until("initial ack settled", || {
        counter(&b, "session_acks_received") >= 1
    })
    .await;
    let b_acks_before = counter(&b, "session_acks_received");

    // Make A owe B an ack (saved as `ack_due`), the way part 1 of A3 does.
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    *a.state().crash.lock().unwrap() = Some(CrashPoint::BeforeSessionAckMint);
    let f0 = packet(&a, &b, "e34-owed-ack").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    let ack_due = |a: &Peer| {
        session_file(a, b.id)["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ack_due"] == json!(true))
    };
    wait_until("ack_due persisted on A", || ack_due(&a)).await;

    // A blocks B, then tries to send the owed ack: nothing is minted, saved or sent.
    assert!(
        a.node()
            .request(Request::ContactBlock { contact: b.id })
            .await
            .ok
    );
    let before = session_file(&a, b.id);
    let a_acks_sent = counter(&a, "session_acks_sent");
    let record_id = {
        let sessions = a.state().sessions.as_ref().unwrap();
        let guard = sessions.lock(b.id).await.unwrap();
        sessions.ack_due_record_locked(&guard).unwrap().unwrap()
    };
    a.state()
        .send_session_ack(b.key, b.id, record_id)
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        session_file(&a, b.id),
        before,
        "no ratchet step for a blocked contact"
    );
    assert_eq!(counter(&a, "session_acks_sent"), a_acks_sent);
    assert_eq!(counter(&b, "session_acks_received"), b_acks_before);
    assert_eq!(counter(&b, "restarts_promoted"), 0);

    // An unblock wakes A's hello pass, which sends the owed ack, and B promotes the session.
    assert!(
        a.node()
            .request(Request::ContactUnblock { contact: b.id })
            .await
            .ok
    );
    wait_event(&b, "session_restarted", 1).await;
    assert_eq!(counter(&b, "session_acks_received"), b_acks_before + 1);
    assert!(!ack_due(&a));
}

// ----- E-35: no receipt to a blocked contact, even for a message from before the block --------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e35_a_receipt_owed_to_a_contact_blocked_since_is_not_sent_until_unblock() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;

    // B's message is saved by A, which then "crashes" before answering: the receipt is owed.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::BeforeReceipt);
    let texts_before = received(&a).len();
    let envelope = packet(&b, &a, "e35-owed-receipt").await;
    let _ = inject(&a, &envelope).await;
    wait_until("the text to be saved", || {
        received(&a).len() == texts_before + 1
    })
    .await;
    assert!(
        a.state().crash.lock().unwrap().is_none(),
        "crash point used"
    );
    let id = uuid_of(&a.events_named("text_received").last().unwrap()["details"]["message_id"]);

    // A blocks B, then answers the message: nothing is minted, saved or sent.
    assert!(
        a.node()
            .request(Request::ContactBlock { contact: b.id })
            .await
            .ok
    );
    let before = session_file(&a, b.id);
    let minted = counter(&a, "secure_receipts_sent");
    a.state()
        .answer_receipt(b.key, b.id, id, None)
        .await
        .unwrap();
    sleep(Duration::from_millis(200)).await;
    assert_eq!(
        session_file(&a, b.id),
        before,
        "no ratchet step for a blocked contact"
    );
    assert_eq!(counter(&a, "secure_receipts_sent"), minted);
    assert_eq!(receipts_for(&b, id), 0);

    // After an unblock the same answer goes out.
    assert!(
        a.node()
            .request(Request::ContactUnblock { contact: b.id })
            .await
            .ok
    );
    a.state()
        .answer_receipt(b.key, b.id, id, None)
        .await
        .unwrap();
    assert_eq!(counter(&a, "secure_receipts_sent"), minted + 1);
}

// ----- A4: mixed-version safety (unknown inner kind is malformed + Ignored, never a reset) ------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_unknown_inner_kind_is_ignored_without_reset() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;

    let future_inner = seal_by_hand(
        &a,
        &b,
        format!(
            r#"{{"version":{},"kind":"future_control_msg"}}"#,
            pathweft_core::FORMAT
        )
        .as_bytes(),
        Uuid::new_v4(),
    )
    .await;
    inject(&b, &future_inner).await.unwrap();
    wait_event(&b, "undecryptable", 1).await;
    assert_eq!(
        b.events_named("undecryptable")[0]["details"]["reason"],
        "malformed"
    );
    assert_eq!(counter(&b, "resets_sent"), 0, "never sends a reset");
    // Conversation continues normally.
    deliver(&a, &b, "still-healthy").await;
    assert!(received(&b).contains(&"still-healthy".to_string()));
}

// ----- T1: strict mode direct lifecycle + D14 fail-closed after session-file deletion -----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t1_strict_mode_lifecycle_and_fail_closed_across_session_file_loss() {
    let (mut a, mut b) = secure_pair().await;
    establish(&a, &b).await;

    // Enable strict mode on B for A.
    let res = b
        .node()
        .request(Request::SetStrictRestart {
            contact: a.id,
            strict: true,
        })
        .await;
    assert!(res.ok, "{:?}", res.error);
    assert_eq!(session_row(&b, &a)["strict_restart"], json!(true));
    // Calling approve/reject with no request returns an error.
    assert!(
        !b.node()
            .request(Request::ApproveRestart {
                contact: a.id,
                received_ms: 0
            })
            .await
            .ok
    );
    assert!(
        !b.node()
            .request(Request::RejectRestart {
                contact: a.id,
                received_ms: 0
            })
            .await
            .ok
    );

    // A restarts and sends f0 directly: B authenticates, stores ONLY restart_request, emits
    // restart_requested, delivers NO text, consumes NO hello key, sends NO receipt!
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    let f0 = packet(&a, &b, "strict-first").await;
    let texts_before = received(&b).len();
    let minted_before = counter(&b, "secure_receipts_sent");
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "restart_requested", 1).await;
    assert_eq!(received(&b).len(), texts_before, "not delivered yet");
    assert_eq!(
        counter(&b, "secure_receipts_sent"),
        minted_before,
        "no receipt"
    );
    assert_eq!(counter(&b, "restarts_pending"), 0);
    let row = session_row(&b, &a);
    assert!(row["restart_pending"].is_null());
    assert_eq!(row["restart_request"]["approved"], json!(false));

    // Retry of the same ek (Row 2): byte-identical file, NO second restart_requested event!
    let bytes_before = session_bytes(&b, a.id);
    let redeliv = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f0.clone() })
        .unwrap();
    inject(&b, &redeliv).await.unwrap();
    assert_same(
        &session_bytes(&b, a.id),
        &bytes_before,
        "strict Row 2 retry",
    );
    assert_eq!(b.events_named("restart_requested").len(), 1);

    // Approve -> emits restart_approved -> next delivery enters Row 9 (pending + SessionAck promotes)!
    let app = b
        .node()
        .request(Request::ApproveRestart {
            contact: a.id,
            received_ms: shown_request(&b, &a),
        })
        .await;
    assert!(app.ok, "{:?}", app.error);
    assert_eq!(b.events_named("restart_approved").len(), 1);
    let redeliv2 = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f0 })
        .unwrap();
    inject(&b, &redeliv2).await.unwrap();
    wait_event(&b, "session_restarted", 1).await;
    assert!(received(&b).contains(&"strict-first".to_string()));
    assert!(session_row(&b, &a)["restart_request"].is_null());

    // Reject path: A restarts again -> B rejects -> later chain messages are Ignored with ZERO resets!
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    let f_rej0 = packet(&a, &b, "reject-0").await;
    let f_rej1 = packet(&a, &b, "reject-1").await;
    inject(&b, &f_rej0).await.unwrap();
    wait_event(&b, "restart_requested", 2).await;
    let rej = b
        .node()
        .request(Request::RejectRestart {
            contact: a.id,
            received_ms: shown_request(&b, &a),
        })
        .await;
    assert!(rej.ok, "{:?}", rej.error);
    assert_eq!(b.events_named("restart_rejected").len(), 1);
    assert!(session_row(&b, &a)["restart_request"].is_null());
    let resets_before = counter(&b, "resets_sent");
    inject(&b, &f_rej1).await.unwrap();
    assert_eq!(
        counter(&b, "resets_sent"),
        resets_before,
        "silent reject: no reset"
    );
    assert!(!received(&b).contains(&"reject-1".to_string()));

    // D14 Fail-Closed check: stop B, DELETE B's `<a.id>.json` session file, restart B!
    // `strict_contacts.json` is separate, so strict mode MUST stay ON and gate A's next first flight!
    b.stop().await;
    fs::remove_file(b.sessions_dir().join(format!("{}.json", a.id))).unwrap();
    b.start_direct(&[&a], true).await;
    assert_eq!(
        session_row(&b, &a)["strict_restart"],
        json!(true),
        "strict flag survives session file deletion (D14 fail-closed)"
    );
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    let f_after_loss = packet(&a, &b, "after-b-loss").await;
    let req_before = b.events_named("restart_requested").len();
    inject(&b, &f_after_loss).await.unwrap();
    wait_event(&b, "restart_requested", req_before + 1).await;
    assert!(!received(&b).contains(&"after-b-loss".to_string()));

    // Expiry of strict restart_request at 7 days emits restart_request_expired.
    let later = outbox::now_ms().unwrap() + PENDING_TTL_MS + 60_000;
    b.state()
        .hello_pass(later, std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(b.events_named("restart_request_expired").len(), 1);
    assert!(session_row(&b, &a)["restart_request"].is_null());

    // Toggling strict off while a request is outstanding clears the request and admits next delivery.
    let f_toggle = packet(&a, &b, "toggle-off-admits").await;
    let req_before2 = b.events_named("restart_requested").len();
    inject(&b, &f_toggle).await.unwrap();
    wait_event(&b, "restart_requested", req_before2 + 1).await;
    assert!(
        b.node()
            .request(Request::SetStrictRestart {
                contact: a.id,
                strict: false,
            })
            .await
            .ok
    );
    assert_eq!(session_row(&b, &a)["strict_restart"], json!(false));
    assert!(session_row(&b, &a)["restart_request"].is_null());
    let redeliv_t = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f_toggle })
        .unwrap();
    inject(&b, &redeliv_t).await.unwrap();
    wait_until("delivered after strict turned off", || {
        received(&b).contains(&"toggle-off-admits".to_string())
    })
    .await;

    // Config::strict_contacts enforces strict mode even on a fresh node with empty sessions dir.
    let (a3, mut b3) = (Peer::new("A3"), Peer::new("B3"));
    let mut a3 = a3;
    a3.start_direct(&[&b3], true).await;
    b3.start_config(|cfg| {
        cfg.contacts = vec![a3.key];
        cfg.routes = vec![Route {
            destination: a3.id,
            via: a3.addr,
            expected_peer: None,
        }];
        cfg.strict_contacts = vec![a3.id];
    })
    .await;
    assert_eq!(session_row(&b3, &a3)["strict_restart"], json!(true));
}

// ----- T2: strict mode over relay mailbox (never stalls other copies; reject acks; approve admits)

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t2_strict_mode_over_mailbox_does_not_stall_other_copies_and_honours_reject_and_approve() {
    let mail = Mail::new().await;
    let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    // B picks up from the relay and pins both A (strict) and C (non-strict).
    let (relay, label, pickup_id) = (mail.relay_ref(), mail.label, mail.pickup_identity.clone());
    b.start_config(|cfg| {
        cfg.contacts = vec![a.key, c.key];
        cfg.routes = vec![
            Route {
                destination: a.id,
                via: a.addr,
                expected_peer: None,
            },
            Route {
                destination: c.id,
                via: c.addr,
                expected_peer: None,
            },
        ];
        cfg.pickup = Some(PickupConfig {
            relay,
            identity: pickup_id,
            labels: vec![label],
        });
    })
    .await;
    mail.start_sender(&mut a, &b).await;
    mail.start_sender(&mut c, &b).await;
    for sender in [&a, &c] {
        wait_until("hello from B", || {
            sender
                .state()
                .sessions
                .as_ref()
                .unwrap()
                .view(b.id)
                .peer_hello_id
                .is_some()
        })
        .await;
    }

    // Establish A -> B via mailbox first and wait for A's receipt + SessionAck write to finish.
    let m0 = mail.deposit(&a, &b, "a-initial").await;
    wait_for_outbox(a.node(), uuid_of(&m0["message_id"]), "delivered").await;
    wait_received(&b, 1).await;
    wait_applied(&a, 1).await;
    wait_until("A finished initial SessionAck mint", || {
        counter(&a, "session_acks_sent") >= 1
    })
    .await;
    wait_until("initial copy retired", || mail.relay_counts() == (0, 1)).await;

    // E-46: A has no return route for a Hello receipt. The driver itself must
    // retire the consumed offer before advertising the replacement.
    let issued_ids = || -> Vec<u64> {
        session_file(&b, a.id)["issued"]
            .as_array()
            .map(|keys| keys.iter().filter_map(|key| key["id"].as_u64()).collect())
            .unwrap_or_default()
    };
    wait_until("B to issue its replacement hello key", || {
        !issued_ids().is_empty()
    })
    .await;
    wait_until("B's replacement Hello to be queued", || {
        let issued = issued_ids();
        live_hello_keys(&b, &a)
            .iter()
            .any(|(_, key_id)| issued.contains(key_id))
    })
    .await;
    let b_current_hello = {
        let issued = issued_ids();
        live_hello_keys(&b, &a)
            .into_iter()
            .find(|(_, key_id)| issued.contains(key_id))
            .map(|(_, key_id)| key_id)
            .expect("B's replacement Hello advertises its current issued key")
    };
    wait_until("A to hold B's replacement hello key", || {
        session_row(&a, &b)["peer_hello_id"] == json!(b_current_hello)
    })
    .await;

    // Enable strict mode for A ONLY (C stays non-strict).
    assert!(
        b.node()
            .request(Request::SetStrictRestart {
                contact: a.id,
                strict: true,
            })
            .await
            .ok
    );

    // A restarts cleanly with wiped sessions and deposits a restart copy in the mailbox; C deposits an ordinary text!
    a.stop().await;
    wipe_sessions(&a, b.id);
    mail.start_sender(&mut a, &b).await;
    let _a_rej = mail.deposit(&a, &b, "a-strict-rejected").await;
    wait_event(&b, "restart_requested", 1).await;
    // A's copy stays unacknowledged on the relay, AND C's copy MUST still be picked up & delivered!
    let _c_msg = mail.deposit(&c, &b, "c-must-not-stall").await;
    wait_until("C's copy delivered while A's strict copy is held", || {
        received(&b).contains(&"c-must-not-stall".to_string())
    })
    .await;
    // Delivery is reported before the pickup acknowledgement reaches the relay, so wait for
    // C's copy to be retired rather than asserting immediately.
    wait_until("C's copy acknowledged while A's held copy stays", || {
        mail.relay_counts().0 == 1
    })
    .await;
    assert_eq!(
        mail.relay_counts().0,
        1,
        "A's held copy stays on relay while C's was acknowledged"
    );

    // Reject A's request: on next pickup round, A's copy hits Row 3 (Ignored, ack: true) -> deleted!
    assert!(
        b.node()
            .request(Request::RejectRestart {
                contact: a.id,
                received_ms: shown_request(&b, &a),
            })
            .await
            .ok
    );
    wait_until("rejected copy acknowledged and removed from relay", || {
        mail.relay_counts().0 == 0
    })
    .await;
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert!(!received(&b).contains(&"a-strict-rejected".to_string()));

    // Approve path over mailbox: A restarts again. Rejection refused the old session key, not the
    // message: A never got a receipt for "a-strict-rejected", so its restart re-encrypts that
    // outbox entry onto the new session and deposits it again beside the new message. Both copies
    // carry the same new first-flight key, so B records ONE request and approval admits both.
    a.stop().await;
    wipe_sessions(&a, b.id);
    mail.start_sender(&mut a, &b).await;
    let a_app = mail.deposit(&a, &b, "a-strict-approved").await;
    wait_event(&b, "restart_requested", 2).await;
    wait_until(
        "A's re-encrypted rejected copy is held beside the new one",
        || mail.relay_counts().0 == 2,
    )
    .await;
    // E-32: this failed once with 3. Show A's events so the next failure says which copies moved.
    assert_eq!(
        counter(&a, "messages_reencrypted"),
        1,
        "A's events: {:?}",
        a.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| format!("{} {}", e["event"], e["details"]))
            .collect::<Vec<_>>()
    );
    assert_eq!(b.events_named("restart_requested").len(), 2);
    assert!(!received(&b).contains(&"a-strict-rejected".to_string()));
    assert!(
        b.node()
            .request(Request::ApproveRestart {
                contact: a.id,
                received_ms: shown_request(&b, &a),
            })
            .await
            .ok
    );
    wait_until(
        "both held copies picked up, acknowledged, and delivered",
        || {
            let got = received(&b);
            mail.relay_counts().0 == 0
                && got.contains(&"a-strict-approved".to_string())
                && got.contains(&"a-strict-rejected".to_string())
        },
    )
    .await;
    wait_for_outbox(a.node(), uuid_of(&a_app["message_id"]), "delivered").await;
    assert_eq!(b.events_named("restart_requested").len(), 2);
}

/// E-46: an unconfirmed Hello on a one-way route must yield to its replacement
/// after consumption. The next restart uses that offer without an extra reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_way_route_stale_hello_retry_does_not_reset_a_restart() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_config(|cfg| cfg.contacts = vec![b.key]).await;
    let a_ref = (a.id, a.key, a.addr);
    b.start_config(|cfg| {
        cfg.contacts = vec![a_ref.1];
        cfg.routes = vec![Route {
            destination: a_ref.0,
            via: a_ref.2,
            expected_peer: None,
        }];
    })
    .await;
    // Keep B's first Hello unconfirmed long enough that it cannot retry before A consumes it.
    b.state().outbox.lock().unwrap().set_receipt_wait_ms(60_000);
    wait_until("A to hold B's first hello", || {
        session_row(&a, &b)["peer_hello_id"].as_u64().is_some()
    })
    .await;
    let old_hello = session_row(&a, &b)["peer_hello_id"].as_u64().unwrap();

    // A consumes B's hello by starting a session. The message is handed to B directly; A has no
    // route back to B, so A's receipt for B's Hello never reaches B.
    let first = packet(&a, &b, "consume-the-old-hello").await;
    inject(&b, &first).await.unwrap();
    wait_applied(&a, 1).await;
    wait_until("B consumed the old key and issued a replacement", || {
        session_file(&b, a.id)["issued"]
            .as_array()
            .is_some_and(|keys| {
                keys.len() == 1 && keys[0]["id"].as_u64().is_some_and(|id| id != old_hello)
            })
    })
    .await;

    wait_until("A to receive B's replacement before the old retry", || {
        session_row(&a, &b)["peer_hello_id"]
            .as_u64()
            .is_some_and(|id| id > old_hello)
    })
    .await;
    let stored_after_retry = session_row(&a, &b)["peer_hello_id"].clone();
    assert_eq!(
        live_hello_keys(&b, &a)
            .into_iter()
            .map(|(_, id)| id)
            .collect::<Vec<_>>(),
        [stored_after_retry.as_u64().unwrap()]
    );

    // A loses its sessions and restarts with the replacement offer.
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_config(|cfg| cfg.contacts = vec![b.key]).await;
    // We deliver this flight by hand. Record its attempt just as the worker
    // would, without depending on the worker first trying the missing route.
    let release = a.pause_outbox_worker().await;
    let queued = queue(&a, &b, "waiting-after-restart").await;
    let id = uuid_of(&queued["message_id"]);
    let envelope = raw_messages(&a)
        .into_iter()
        .map(|entry| entry_envelope(&entry))
        .find(|envelope| envelope.id == id)
        .expect("the queued message envelope");
    {
        let mut outbox = a.state().outbox.lock().unwrap();
        let now = outbox::now_ms().unwrap();
        outbox.attempt(id, now, None).unwrap();
        assert!(outbox.begin_transmission(id, now).unwrap());
    }
    release.notify_one();
    inject(&b, &envelope).await.unwrap();

    let delivered = || {
        let list = a.node().state.outbox.lock().unwrap().list();
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["message_id"] == json!(id) && entry["state"] == "delivered")
    };
    wait_until("B to handle A's restart flight", || {
        counter(&b, "resets_sent") > 0 || delivered()
    })
    .await;
    assert_eq!(
        counter(&b, "resets_sent"),
        0,
        "E-46: stale Hello {old_hello} (A stored {stored_after_retry}) made B send an unknown_hello reset"
    );
    assert_eq!(
        counter(&a, "messages_reencrypted"),
        0,
        "E-46: the unknown_hello reset re-encrypted the waiting message"
    );
}

// ----- P1: peer_silent fires once at 20 unanswered sends and clears on receive ------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_peer_silent_fires_once_at_twenty_unanswered_and_clears_on_receive() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    // Send one more A -> B message and wait for B's Secure receipt to arrive at A, resetting A's
    // active `sends_since_last_receive` cleanly to 0 before stopping B.
    deliver(&a, &b, "reset-counter").await;
    wait_applied(&a, 2).await;

    // Stop B so A's sends go unanswered. At most 16 messages wait for one contact (D-54), so each
    // one is cancelled again. The session has counted it.
    b.stop().await;
    for i in 1..PEER_SILENT_AFTER {
        let queued = queue(&a, &b, &format!("unanswered-{i}")).await;
        let message_id = uuid_of(&queued["message_id"]);
        assert!(a.node().request(Request::Cancel { message_id }).await.ok);
    }
    assert_eq!(a.events_named("peer_silent").len(), 0);
    assert_eq!(session_row(&a, &b)["peer_silent"], json!(false));

    // 20th unanswered send fires peer_silent ONCE and flips Sessions row to true.
    let _ = queue(&a, &b, "unanswered-20").await;
    assert_eq!(a.events_named("peer_silent").len(), 1);
    assert_eq!(
        a.events_named("peer_silent")[0]["details"]["unanswered"],
        json!(PEER_SILENT_AFTER)
    );
    assert_eq!(session_row(&a, &b)["peer_silent"], json!(true));

    // 21st unanswered send does NOT emit a second peer_silent event.
    let _ = queue(&a, &b, "unanswered-21").await;
    assert_eq!(a.events_named("peer_silent").len(), 1);

    // Bring B back and receive a message from B -> peer_silent clears!
    b.start_direct(&[&a], true).await;
    deliver(&b, &a, "im-back").await;
    wait_until("peer_silent clears on receive", || {
        session_row(&a, &b)["peer_silent"] == json!(false)
    })
    .await;
}

/// D-54: 16 messages at most wait for one contact, fewer than the 20 that count as silence. A
/// contact that gets them and answers nothing, because its switch is off, is still noticed: the
/// requests for their receipts count as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_a_contact_that_ignores_secure_messages_is_noticed_before_the_chat_is_full() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    settle_acks(&a, &b).await;
    b.stop().await;
    b.start_direct(&[&a], false).await;
    a.state().outbox.lock().unwrap().set_receipt_wait_ms(200);
    for i in 0..crate::outbox::WAITING_PER_CONTACT {
        queue(&a, &b, &format!("ignored-{i}")).await;
    }
    wait_until("peer_silent", || {
        session_row(&a, &b)["peer_silent"] == json!(true)
    })
    .await;
    assert_eq!(a.events_named("peer_silent").len(), 1);
}

// ----- H1: hello IDs are seeded in milliseconds (no same-second collision) ----------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_millisecond_hello_ids_advance_past_old_ids_within_the_same_second() {
    let (a, mut b) = secure_pair().await;
    let first_next = session_file(&b, a.id)["next_hello_id"].as_u64().unwrap();
    let now_s = outbox::now_ms().unwrap() / 1000;
    assert!(
        first_next > now_s * 100,
        "millisecond-seeded hello id ({first_next}) is well above legacy second-seeded ({now_s})"
    );
    // Losing state and restarting 50ms later (within the same wall-clock second) yields strictly higher ids!
    b.stop().await;
    fs::remove_file(b.sessions_dir().join(format!("{}.json", a.id))).unwrap();
    sleep(Duration::from_millis(50)).await;
    b.start_direct(&[&a], true).await;
    let b_file = b.sessions_dir().join(format!("{}.json", a.id));
    wait_until("B re-issues hello", || {
        b_file.exists() && session_file(&b, a.id)["next_hello_id"].as_u64().unwrap() > first_next
    })
    .await;
}

// ----- E1: event naming alignment (redelivery_sent & redelivery_received carry message_id + envelope_id)

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e1_reencrypted_redelivery_events_carry_inner_message_id_and_new_envelope_id() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;

    // Make A re-encrypt an outbox entry onto a new session so envelope_id != message_id!
    b.stop().await;
    let queued = queue(&a, &b, "e1-reencrypted").await;
    let inner_id = uuid_of(&queued["message_id"]);
    wipe_sessions(&a, b.id);
    a.state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    let new_env_id = uuid_of(
        &raw_messages(&a)
            .into_iter()
            .find(|e| e["message_id"] == json!(inner_id))
            .expect("re-encrypted entry")["packet"]["id"],
    );
    assert_ne!(
        new_env_id, inner_id,
        "re-encryption minted a new envelope_id"
    );

    // Start B with CrashPoint::BeforeInboxSave so first delivery fails before inbox save ->
    // ReceiptRequest reports known=false -> A's outbox worker sends a Redelivery wrapper!
    a.state().outbox.lock().unwrap().set_receipt_wait_ms(200);
    b.start_direct(&[&a], true).await;
    *b.state().crash.lock().unwrap() = Some(CrashPoint::BeforeInboxSave);
    a.state().outbox_wake.notify_one();

    wait_event(&a, "redelivery_sent", 1).await;
    wait_event(&b, "redelivery_received", 1).await;
    wait_for_outbox(a.node(), inner_id, "delivered").await;

    let sent = &a.events_named("redelivery_sent")[0]["details"];
    assert_eq!(sent["message_id"], json!(inner_id));
    assert_eq!(sent["envelope_id"], json!(new_env_id));

    // Pick the text's event by its envelope id: other wrapped payloads (hellos, resets, receipts)
    // report message_id == envelope_id because they carry no app message.
    let recvd = b
        .events_named("redelivery_received")
        .into_iter()
        .map(|e| e["details"].clone())
        .find(|d| d["envelope_id"] == json!(new_env_id))
        .expect("redelivery_received for the re-encrypted text");
    assert_eq!(recvd["message_id"], json!(inner_id));
    assert_eq!(recvd["envelope_id"], json!(new_env_id));
}

// ----- R1: 3-node relay duplicate filter forwards a re-encrypted copy cleanly -------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r1_running_relay_forwards_reencrypted_copy_without_dropping_as_duplicate() {
    let (mut a, mut relay, mut b) = (Peer::new("A"), Peer::new("R"), Peer::new("B"));
    relay
        .start_config(|cfg| {
            cfg.forward_secrecy = false;
            cfg.relay = true;
            cfg.routes = vec![
                Route {
                    destination: a.id,
                    via: a.addr,
                    expected_peer: None,
                },
                Route {
                    destination: b.id,
                    via: b.addr,
                    expected_peer: None,
                },
            ];
        })
        .await;
    a.start_config(|cfg| {
        cfg.contacts = vec![b.key];
        cfg.routes = vec![Route {
            destination: b.id,
            via: relay.addr,
            expected_peer: None,
        }];
    })
    .await;
    b.start_config(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: relay.addr,
            expected_peer: None,
        }];
    })
    .await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        wait_until("hello across relay", || {
            let v = me.state().sessions.as_ref().unwrap().view(other.id);
            v.peer_hello_id.is_some() && v.newest_acked
        })
        .await;
    }

    // Establish session through R.
    deliver(&a, &b, "through-relay-init").await;
    wait_applied(&a, 1).await;
    wait_minted(&b, 1).await;

    // B loses its session file while R stays running!
    let next_id = session_file(&b, a.id)["next_hello_id"].as_u64().unwrap();
    wait_until("ms clock advances", || outbox::now_ms().unwrap() >= next_id).await;
    b.stop().await;
    fs::remove_file(b.sessions_dir().join(format!("{}.json", a.id))).unwrap();
    b.start_config(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: relay.addr,
            expected_peer: None,
        }];
    })
    .await;

    // A queues m1 -> R forwards original envelope (env_id_1 enters R's seen filter!) -> B sends
    // SessionReset through R -> A re-encrypts m1 under a NEW envelope_id -> R forwards it without
    // dropping it as a duplicate -> B delivers m1 once and A confirms delivery!
    let m1 = uuid_of(&queue(&a, &b, "reencrypted-across-relay").await["message_id"]);
    wait_for_outbox(a.node(), m1, "delivered").await;
    wait_until("B delivers re-encrypted text across relay", || {
        received(&b).contains(&"reencrypted-across-relay".to_string())
    })
    .await;
    assert_eq!(counter(&a, "messages_reencrypted"), 1);
    assert_eq!(
        counter(&relay, "duplicates"),
        0,
        "relay never dropped the re-encrypted copy as a duplicate"
    );
    assert_eq!(
        received(&b)
            .iter()
            .filter(|t| *t == "reencrypted-across-relay")
            .count(),
        1
    );
}
