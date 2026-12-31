//! Forward secrecy, slice 4b-1: pending restart sessions, `confirmed()` promotion, retirement of
//! the old active session, answer-record receipts, loop bounds, 2-minute grace, orphaned-ek reset,
//! and crash points on real nodes over loopback. Child of the slice 3a `secure` tests.
//!
//! Arranged, not reached naturally (each test states where): lost session state (session records
//! cleared or file deleted while quiet), moving the limiter/session clocks via `reset_skew_ms` and
//! `session_skew_ms`, refusing an ek (`refused_eks` edited into the file), crafted straggler/gap
//! headers, and `CrashPoint` hooks.
use super::*;
use crate::sessions::{ESTABLISH_GRACE_MS, PENDING_TTL_MS};

const HOUR_MS: u64 = 60 * 60 * 1000;

async fn settle_both_sides(a: &Peer, b: &Peer) {
    wait_applied(a, 1).await;
    wait_minted(a, 1).await;
    wait_applied(b, 1).await;
    wait_minted(b, 1).await;
    settle_hellos(b, a, 2).await;
}

async fn establish(a: &Peer, b: &Peer) {
    deliver(a, b, "init-a").await;
    deliver(b, a, "init-b").await;
    settle_both_sides(a, b).await;
}

async fn wait_event(peer: &Peer, name: &str, count: usize) {
    wait_until(name, || peer.events_named(name).len() >= count).await;
}

fn wipe_sessions(peer: &Peer, contact: NodeId) {
    edit_session_file(peer, contact, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
    });
}

/// The inbox rows that carry `unconfirmed: true`.
fn flagged_entries(peer: &Peer) -> Vec<Value> {
    inbox_entries(peer)
        .into_iter()
        .filter(|entry| entry["unconfirmed"] == json!(true))
        .collect()
}

/// The owner's `inbox` listing as the control socket returns it.
async fn listed(peer: &Peer) -> Vec<Value> {
    let response = peer.node().request(Request::Inbox { channel: None }).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()["entries"]
        .as_array()
        .unwrap()
        .clone()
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

fn active_send_key(owner: &Peer, other: &Peer) -> [u8; 32] {
    let file = session_file(owner, other.id);
    let active = file["active"].as_u64().unwrap();
    let key_hex = file["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_u64() == Some(active))
        .unwrap()["recent_send_pubs"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    let mut out = [0_u8; 32];
    hex::decode_to_slice(key_hex, &mut out).unwrap();
    out
}

fn pending_send_key(owner: &Peer, other: &Peer) -> [u8; 32] {
    let file = session_file(owner, other.id);
    let key_hex = file["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["pending"] == json!(true))
        .unwrap()["recent_send_pubs"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_str()
        .unwrap();
    let mut out = [0_u8; 32];
    hex::decode_to_slice(key_hex, &mut out).unwrap();
    out
}

fn envelope_ratchet_pub(sender: &Peer, receiver: &Peer, env: &Envelope) -> [u8; 32] {
    sender
        .state()
        .identity
        .open_sent(receiver.key, env)
        .unwrap()
        .decode_secure()
        .unwrap()
        .0
        .ratchet_pub
}

// ----- N1: sender lost state (open point a), pinned arrival order -------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n1_sender_lost_state_re_encrypts_creates_pending_promotes_and_moves_peers_orphans() {
    let (mut a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    let old_b_active = session_file(&b, a.id)["active"].clone();

    // Stop B; queue two messages at A (sealed under OLD).
    b.stop().await;
    let m1 = uuid_of(&queue(&a, &b, "orphan-1").await["message_id"]);
    let m2 = uuid_of(&queue(&a, &b, "orphan-2").await["message_id"]);
    // Arrangement: A loses its session records while stopped, keeping its outbox entries.
    // Start A while B is still stopped so A's hello driver re-encrypts both orphans onto ONE new
    // first-flight chain before B comes back online (otherwise A's outbox worker could race and
    // transmit the old-session ciphertext to B, which still holds OLD).
    a.stop().await;
    wipe_sessions(&a, b.id);
    a.start_direct(&[&b], true).await;
    wait_until(
        "A re-encrypts both orphans onto one fresh first-flight chain",
        || counter(&a, "messages_reencrypted") == 2,
    )
    .await;
    // Hold A's automatic 4b-2 SessionAck so this test explicitly exercises the pre-promotion
    // pending window (B queuing on OLD while P is pending) and promotion on A's next text.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);
    b.start_direct(&[&a], true).await;

    // Pinned arrival order: B sends nothing on OLD until A's first-flight chain arrives and B's
    // receipts on the pending record reach A.
    // E-32 (D-51): scheduling-only delivery wait; 30 s covers the product's 10 s receipt recovery.
    wait_for_outbox_30(a.node(), m1, "delivered").await;
    wait_for_outbox_30(a.node(), m2, "delivered").await;
    wait_received(&b, 3).await;
    assert_eq!(counter(&a, "messages_reencrypted"), 2);
    assert_eq!(counter(&b, "restarts_pending"), 1);
    assert_eq!(counter(&b, "restarts_promoted"), 0);
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(session_file(&b, a.id)["active"], old_b_active);
    let b_texts = b.events_named("text_received");
    assert_eq!(b_texts.len(), 3);
    assert_eq!(b_texts[1]["details"]["unconfirmed"], json!(true));
    assert_eq!(b_texts[2]["details"]["unconfirmed"], json!(true));
    assert_eq!(inbox_entries(&b).len(), 3);

    // Wait for A to process B's receipts on the pending record (so A is confirmed on its side).
    wait_applied(&a, 2).await;

    // While P is still pending, B queues a message: sealed on B's OLD active session, so A sees
    // it as a straggler (A is established -> C7 sends no reset) and it waits in B's outbox.
    let b_old = uuid_of(&queue(&b, &a, "from-b-while-pending").await["message_id"]);
    wait_until("A sees B's old-session text as straggler", || {
        counter(&a, "stragglers_ignored") >= 1
    })
    .await;
    assert_eq!(counter(&a, "resets_sent"), 0);

    // A's next message uses a new ratchet key (depends on B's receipt key on P) -> PROMOTES P!
    let m3 = uuid_of(&deliver(&a, &b, "confirming-a3").await["message_id"]);
    let _ = m3;
    wait_event(&b, "session_restarted", 1).await;
    assert_eq!(counter(&b, "restarts_promoted"), 1);
    let restarted = b.events_named("session_restarted");
    assert_eq!(restarted.len(), 1);
    assert_eq!(restarted[0]["details"]["seq"], json!(1));
    assert_eq!(restarted[0]["details"]["how"], json!("confirmed"));
    // Promotion retired OLD and re-encrypted B's pending outbox entry onto the promoted session!
    // E-32 (D-51): same scheduling-only delivery wait.
    wait_for_outbox_30(b.node(), b_old, "delivered").await;
    wait_until("A receives B's re-encrypted text", || {
        received(&a).contains(&"from-b-while-pending".to_string())
    })
    .await;
    assert_eq!(counter(&b, "messages_reencrypted"), 1);
    assert_eq!(
        received(&a)
            .iter()
            .filter(|t| *t == "from-b-while-pending")
            .count(),
        1
    );
    let b_row = session_row(&b, &a);
    assert!(b_row["restart_pending"].is_null());
    assert_eq!(b_row["restarts"].as_array().unwrap().len(), 1);
    assert_eq!(b_row["restarts"][0]["how"], json!("confirmed"));

    // Conversation continues smoothly both ways.
    deliver(&b, &a, "after-promo-b").await;
    deliver(&a, &b, "after-promo-a").await;
    assert_eq!(
        counter(&a, "undecryptable") - counter(&a, "stragglers_ignored"),
        0
    );
}

// ----- N2 (+ advisor checks): replays and same-chain n=1 never promote or mutate pending --------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n2_replayed_fallback_first_flight_and_same_chain_never_promote_and_same_ek_is_byte_identical()
 {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;
    let active_before = session_file(&b, a.id)["active"].clone();
    let active_ratchet_before = session_file(&b, a.id)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == active_before)
        .unwrap()["ratchet"]
        .clone();

    // Arrange A with no sessions and no peer_hello so it creates a fallback first-flight chain.
    edit_session_file(&a, b.id, |file| {
        file["sessions"] = json!([]);
        file["active"] = Value::Null;
        file["peer_hello"] = Value::Null;
    });
    let f0 = packet(&a, &b, "fallback-0").await;
    let f1 = packet(&a, &b, "fallback-1").await;
    assert!(header_of(&f0, &b, &a).init.unwrap().hello_id.is_none());
    assert!(header_of(&f1, &b, &a).init.is_some());

    // Hold A's automatic 4b-2 SessionAck so P stays pending while we test same-ek and aged-out replays.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);
    // First delivery creates genuine pending P at B.
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_minted(&b, 2).await;

    // Advisor check 2: replaying the same ek while genuine pending exists leaves B's session file
    // byte-identical (no new record, no second event).
    let file_before_replay = session_bytes(&b, a.id);
    inject(&b, &f0).await.unwrap();
    assert_same(
        &session_bytes(&b, a.id),
        &file_before_replay,
        "same-ek replay",
    );
    assert_eq!(b.events_named("session_restart_pending").len(), 1);
    assert_eq!(counter(&b, "restarts_promoted"), 0);

    // Wait for B's receipt on P to reach A so A produces a genuine confirming message `genuine_c`.
    wait_applied(&a, 2).await;
    let genuine_c = packet(&a, &b, "genuine-confirm").await;
    assert!(header_of(&genuine_c, &b, &a).init.is_none());

    // Now simulate ek aged out of seen_eks and old pending removed, then replay f0 + f1 + genuine_c.
    // Inbox still holds f0's id -> duplicate, NOT shown again; then forget f0 -> shown again only when forgotten.
    edit_session_file(&b, a.id, |file| {
        file["sessions"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["pending"] != json!(true));
        file["seen_eks"] = json!([]);
    });
    let texts_before = received(&b).len();
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 2).await;
    assert_eq!(
        received(&b).len(),
        texts_before,
        "inbox still remembers f0 id, so replay is not re-shown"
    );

    // Advisor check 1: recorded later same-chain message (n=1) decrypts on pending chain and NEVER promotes.
    inject(&b, &f1).await.unwrap();
    wait_received(&b, texts_before + 1).await;
    assert_eq!(counter(&b, "restarts_promoted"), 0);
    assert_eq!(b.events_named("session_restarted").len(), 0);

    // Recorded genuine confirming message from the earlier pending fails authentication (different B key).
    inject(&b, &genuine_c).await.unwrap();
    assert_eq!(counter(&b, "restarts_promoted"), 0);
    assert_eq!(b.events_named("session_restarted").len(), 0);
    // Active session is completely untouched.
    let active_now = session_file(&b, a.id)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == active_before)
        .unwrap()["ratchet"]
        .clone();
    assert_eq!(active_now, active_ratchet_before);
}

// ----- N3: late race-loser first flight arrives after winner established ------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n3_late_race_loser_first_flight_replaces_pending_receipt_on_active_and_expires() {
    // Draw identities until A < B so A's session wins the race.
    let (mut a, mut b) = loop {
        let (a, b) = (Peer::new("A"), Peer::new("B"));
        if a.id < b.id {
            break (a, b);
        }
    };
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    for (me, other) in [(&a, &b), (&b, &a)] {
        wait_until("hello exchange", || {
            let v = me.state().sessions.as_ref().unwrap().view(other.id);
            v.peer_hello_id.is_some() && v.newest_acked
        })
        .await;
        wait_until("hellos cleared", || me.outbox_entries().is_empty()).await;
    }

    // Stop A; B starts its own (losing) initiator session and queues `b_loser`.
    a.stop().await;
    let loser_id = uuid_of(&queue(&b, &a, "late loser text").await["message_id"]);
    let b_loser_env = entry_envelope(&raw_messages(&b)[0]);
    assert!(
        b.state()
            .identity
            .open_sent(a.key, &b_loser_env)
            .unwrap()
            .decode_secure()
            .unwrap()
            .0
            .init
            .is_some()
    );

    // Restart A WITHOUT giving B a live route yet (so B cannot deliver b_loser before A wins):
    // B keeps route to A stopped by restarting B with no route to A, while A has route to B.
    b.stop().await;
    a.start_direct(&[&b], true).await;
    b.start_config(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![];
    })
    .await;
    // A starts the winning session (`a.id < b.id`) and delivers to B; B drops its losing initiator
    // and adopts A's session as active responder (B has no route to A yet, so B's receipt attempt
    // returns no_route after committing the session).
    let a_first = packet(&a, &b, "winner first").await;
    let _ = inject(&b, &a_first).await;
    wait_until("B adopts A's winning session", || {
        let f = session_file(&b, a.id);
        f["sessions"].as_array().unwrap().len() == 1
            && f["sessions"][0]["role"] == json!("responder")
    })
    .await;
    // Establish A's winning session by injecting one reply from B while B still has NO route to A
    // (so B's outbox cannot re-encrypt/deliver b_loser before the late loser flight arrives at A).
    let b_reply = packet(&b, &a, "establish winner").await;
    inject(&a, &b_reply).await.unwrap();
    wait_received(&a, 1).await;
    assert_eq!(session_row(&a, &b)["session"], json!("established"));

    // Now the late race-loser first flight arrives at A (after winner is established):
    // A creates pending P_B, delivers "late loser text" ONCE (unconfirmed), mints receipt on P_B.
    inject(&a, &b_loser_env).await.unwrap();
    wait_event(&a, "session_restart_pending", 1).await;
    wait_until("receipt minted on pending", || {
        receipts::stored_receipt(&a, loser_id).is_some()
    })
    .await;
    let receipt_on_pending = receipts::stored_receipt(&a, loser_id).unwrap();
    assert_eq!(
        envelope_ratchet_pub(&a, &b, &receipt_on_pending),
        pending_send_key(&a, &b),
        "first receipt was minted on pending"
    );

    // Now restore B's route to A and wake B's hello driver + outbox: B notices `b_loser` is an
    // orphan (S_B was dropped!) and re-encrypts it onto the winning active session; A receives it
    // on active -> inner-id duplicate -> replaces stored receipt with one minted on active -> B
    // reads it and confirms `loser_id`!
    b.node()
        .request(Request::Route {
            to: a.id,
            via: a.addr,
            expected_peer: None,
        })
        .await;
    b.state().hello_wake.notify_one();
    b.state().outbox_wake.notify_one();
    // E-32 (D-51): scheduling-only delivery wait; 30 s covers the product's 10 s receipt recovery.
    wait_for_outbox_30(b.node(), loser_id, "delivered").await;
    assert_eq!(counter(&b, "messages_reencrypted"), 1);
    assert_eq!(
        received(&a)
            .iter()
            .filter(|t| *t == "late loser text")
            .count(),
        1,
        "delivered exactly once"
    );
    let receipt_on_active = receipts::stored_receipt(&a, loser_id).unwrap();
    assert!(
        !receipts::same_bytes(&receipt_on_pending, &receipt_on_active),
        "stored receipt was replaced"
    );
    assert_eq!(
        envelope_ratchet_pub(&a, &b, &receipt_on_active),
        active_send_key(&a, &b),
        "replacement receipt minted on active"
    );

    // Move clock past 7 days: pending P_B expires cleanly with session_restart_expired.
    let later = outbox::now_ms().unwrap() + PENDING_TTL_MS + 60_000;
    a.state()
        .hello_pass(later, std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&a, "restarts_expired"), 1);
    assert_eq!(a.events_named("session_restart_expired").len(), 1);
    assert!(session_row(&a, &b)["restart_pending"].is_null());
}

// ----- N4: reset -> re-encrypt -> first flight -> restart (skip_limit), both arrival orders -----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n4_skip_limit_reset_converges_in_both_arrival_orders() {
    // Order A: A's proof reaches B before any reset from A (ordinary live-chain skip_limit reset).
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;
    let live_a_key = active_send_key(&a, &b);
    // Queue a message at B while A's session is about to be reset by B.
    let mut b_mut = b;
    let (mut a_mut, b_peer) = (a, &mut b_mut);
    a_mut.stop().await;
    let b_msg = uuid_of(&queue(b_peer, &a_mut, "b-in-flight").await["message_id"]);
    a_mut.start_direct(&[b_peer], true).await;

    // Trigger live-chain skip_limit on B -> B sends ONE reset naming A's live key.
    inject(b_peer, &forged(&a_mut, b_peer, live_a_key, 3000))
        .await
        .unwrap();
    wait_event(&a_mut, "session_lost", 1).await;
    assert_eq!(counter(b_peer, "resets_sent"), 1);

    // A starts a new session on its next send -> pending at B -> B receipts on pending -> A's
    // second message promotes at B -> B re-encrypts `b_msg` onto promoted session!
    let a1 = uuid_of(&queue(&a_mut, b_peer, "a-after-skip-1").await["message_id"]);
    wait_for_outbox(a_mut.node(), a1, "delivered").await;
    wait_applied(&a_mut, 1).await;
    deliver(&a_mut, b_peer, "a-after-skip-2").await;
    wait_event(b_peer, "session_restarted", 1).await;
    wait_for_outbox(b_peer.node(), b_msg, "delivered").await;
    assert_eq!(counter(b_peer, "resets_sent"), 1);
    assert!(counter(b_peer, "messages_reencrypted") <= 1);
    assert!(received(&a_mut).contains(&"b-in-flight".to_string()));
    assert!(received(b_peer).contains(&"a-after-skip-1".to_string()));
    assert!(received(b_peer).contains(&"a-after-skip-2".to_string()));

    // Order B (Section 7 Order 1): A's reset reaches B BEFORE A's proof reaches B.
    let (a2, b2) = secure_pair().await;
    establish(&a2, &b2).await;
    // Pause A2, queue b2_msg on OLD, then restart A2 with wiped sessions and clock skewed past
    // 2-minute grace so B2's OLD message triggers a reset from A2!
    let mut a2 = a2;
    let mut b2 = b2;
    b2.stop().await;
    // Wipe A2's sessions while quiet and have A2 send first flight f_a (not yet confirmed).
    a2.stop().await;
    wipe_sessions(&a2, b2.id);
    b2.start_config(|cfg| {
        cfg.contacts = vec![a2.key];
        cfg.routes = vec![];
    })
    .await;
    a2.start_config(|cfg| {
        cfg.contacts = vec![b2.key];
        cfg.routes = vec![Route {
            destination: b2.id,
            via: b2.addr,
            expected_peer: None,
        }];
    })
    .await;
    // B2 queues m_b on OLD (no route to A2 yet), A2 sends f_a -> B2 creates pending P_A (B2's
    // receipt on P_A cannot reach A2 yet because B2 has no route to A2!).
    let mb_id = uuid_of(&queue(&b2, &a2, "order1-mb").await["message_id"]);
    let b2_old_key = active_send_key(&b2, &a2);
    let mb_old_env = entry_envelope(
        &raw_messages(&b2)
            .into_iter()
            .find(|e| e["packet"]["id"] == json!(mb_id))
            .expect("order1-mb entry in B2 outbox"),
    );
    let fa_id = uuid_of(&queue(&a2, &b2, "order1-fa").await["message_id"]);
    wait_event(&b2, "session_restart_pending", 1).await;
    wait_until("B2 minted receipt on pending", || {
        receipts::stored_receipt(&b2, fa_id).is_some()
    })
    .await;
    let receipt_on_pa = receipts::stored_receipt(&b2, fa_id).unwrap();

    // Skew A2's session clock past 2-minute grace and inject B2's OLD message -> A2 has unestablished
    // initiator S_A past grace -> A2 sends ONE reset naming b2_old_key -> reaches B2 BEFORE proof!
    a2.state()
        .session_skew_ms
        .store(ESTABLISH_GRACE_MS + 5_000, Ordering::Relaxed);
    inject(&a2, &mb_old_env).await.unwrap();
    wait_event(&b2, "reset_applied", 1).await;
    // At B2: OLD removed, P_A KEPT, m_b re-encrypted onto fresh initiator S_B!
    assert_eq!(counter(&b2, "messages_reencrypted"), 1);
    assert!(!session_row(&b2, &a2)["restart_pending"].is_null());
    assert_eq!(b2.events_named("session_lost").len(), 1);
    assert_eq!(b2_old_key, envelope_ratchet_pub(&b2, &a2, &mb_old_env));

    // Now restore B2->A2 route and deliver B2's stored receipt on P_A to A2 -> A2 becomes confirmed
    // -> A2 sends next message -> promotes P_A at B2, drops unestablished S_B, re-encrypts m_b onto P_A!
    b2.node()
        .request(Request::Route {
            to: a2.id,
            via: a2.addr,
            expected_peer: None,
        })
        .await;
    inject(&a2, &receipt_on_pa).await.unwrap();
    wait_for_outbox(a2.node(), fa_id, "delivered").await;
    deliver(&a2, &b2, "order1-proof").await;
    wait_event(&b2, "session_restarted", 1).await;
    wait_for_outbox(b2.node(), mb_id, "delivered").await;
    assert_eq!(
        received(&a2).iter().filter(|t| *t == "order1-mb").count(),
        1,
        "m_b delivered exactly once"
    );
}

// ----- N5: re-encryption start limit (4 per contact per hour, then deferred; +1h allows 4 more) -

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n5_reencrypt_start_limit_caps_at_four_per_hour_and_recovers_after_one_hour() {
    let (a, mut b) = secure_pair().await;
    b.stop().await;
    let _m = queue(&a, &b, "stuck orphan").await;
    // Each round wipes A's sessions and runs hello_pass: the first 4 start a session, the 5th is deferred!
    for round in 1..=4_u64 {
        wipe_sessions(&a, b.id);
        a.state()
            .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
            .await
            .unwrap();
        assert_eq!(counter(&a, "messages_reencrypted"), round);
        assert_eq!(counter(&a, "reencrypt_deferred"), 0);
    }
    // 5th round within the same hour: deferred!
    wipe_sessions(&a, b.id);
    a.state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&a, "messages_reencrypted"), 4);
    assert_eq!(counter(&a, "reencrypt_deferred"), 1);
    assert_eq!(a.events_named("reencrypt_deferred").len(), 1);
    assert!(session_file(&a, b.id)["active"].is_null());

    // Move limiter clock forward 1 hour: 4 more starts are allowed!
    a.state()
        .reset_skew_ms
        .store(HOUR_MS + 1_000, Ordering::Relaxed);
    for round in 5..=8_u64 {
        wipe_sessions(&a, b.id);
        a.state()
            .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
            .await
            .unwrap();
        assert_eq!(counter(&a, "messages_reencrypted"), round);
    }
    wipe_sessions(&a, b.id);
    a.state()
        .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&a, "messages_reencrypted"), 8);
    assert_eq!(counter(&a, "reencrypt_deferred"), 2);
}

// ----- N6 (+ advisor check 3): had_established + 2-minute grace is timing-only ------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n6_unestablished_initiator_withholds_reset_for_two_minutes_then_resets_on_next_message() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    // B loses state and starts its own unestablished initiator session (A is stopped so no reply).
    let old_m1 = packet(&a, &b, "old-1").await;
    let old_m2 = packet(&a, &b, "old-2").await;
    b.stop().await;
    fs::remove_file(b.sessions_dir().join(format!("{}.json", a.id))).unwrap();
    // Restart B with no route to A so B's initiator session stays unestablished.
    b.start_config(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![];
    })
    .await;
    // Give B peer_speaks so B starts an initiator session when queuing.
    b.state()
        .sessions
        .as_ref()
        .unwrap()
        .record_peer_hello(
            a.id,
            1,
            [3_u8; 32],
            Uuid::new_v4(),
            outbox::now_ms().unwrap(),
        )
        .await
        .unwrap();
    let _ = queue(&b, &a, "b own start").await;
    assert_eq!(session_row(&b, &a)["session"], json!("started"));

    // Within 2-minute grace: old_m1 is counted as a straggler, NO reset!
    inject(&b, &old_m1).await.unwrap();
    assert_eq!(counter(&b, "stragglers_ignored"), 1);
    assert_eq!(counter(&b, "resets_sent"), 0);

    // Move B's session clock past 2 minutes: next old-session message triggers ONE reset
    // (advisor check 3: 2-minute grace affects timing only; stranded case resolves on next message).
    b.state()
        .session_skew_ms
        .store(ESTABLISH_GRACE_MS + 1_000, Ordering::Relaxed);
    inject(&b, &old_m2).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 1);
    // A repeat of the same key within 10 minutes is deduplicated.
    inject(&b, &old_m1).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 1);
    assert_eq!(counter(&b, "resets_suppressed"), 1);
}

// ----- N6b: post-reset first flight is a pending restart (Row 9), not active --------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n6b_first_flight_after_reset_removed_active_is_pending_and_records_lost_entry() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;
    let b_key = active_send_key(&b, &a);
    let reset = a
        .state()
        .identity
        .seal(
            b.key,
            Payload::SessionReset {
                failed_ratchet_pub: b_key,
                reason: ResetReason::NoSession,
                hello_floor: 1,
            },
        )
        .unwrap();
    inject(&b, &reset).await.unwrap();
    wait_event(&b, "session_lost", 1).await;
    let b_row = session_row(&b, &a);
    assert_eq!(b_row["session"], json!("none"));
    assert_eq!(b_row["peer_secure_seen"], json!(true));
    assert_eq!(b_row["restarts"].as_array().unwrap().len(), 1);
    assert_eq!(b_row["restarts"][0]["how"], json!("lost"));
    assert!(b_row["restarts"][0]["first_flight"].is_null());

    // A wipes its sessions and sends a new first flight while B has active == None and peer_secure_seen == true:
    // Row 9 MUST create a PENDING record, NOT an active one!
    wipe_sessions(&a, b.id);
    let f0 = packet(&a, &b, "post-reset-flight").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    let b_row2 = session_row(&b, &a);
    assert_eq!(b_row2["session"], json!("none"), "not active without proof");
    assert!(!b_row2["restart_pending"].is_null());
    assert_eq!(
        b.events_named("text_received").last().unwrap()["details"]["unconfirmed"],
        json!(true)
    );

    // Wait for B's receipt on pending to reach A, then A proves the session -> promotes!
    wait_applied(&a, 2).await;
    deliver(&a, &b, "post-reset-proof").await;
    wait_event(&b, "session_restarted", 1).await;
    let b_row3 = session_row(&b, &a);
    assert_eq!(b_row3["session"], json!("established"));
    assert!(b_row3["restart_pending"].is_null());
    assert_eq!(b_row3["restarts"].as_array().unwrap().len(), 2);
    assert_eq!(b_row3["restarts"][0]["how"], json!("lost"));
    assert_eq!(b_row3["restarts"][1]["how"], json!("confirmed"));
}

// ----- E-1: the unconfirmed flag is part of the inbox record -------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e1_a_restart_text_is_listed_and_read_with_the_flag_after_the_node_restarts() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    // A loses its sessions and sends a first flight: B holds it as a pending restart session and
    // delivers the text, flagged on the event and, since E-1, in the inbox record.
    wipe_sessions(&a, b.id);
    let flight = packet(&a, &b, "restart-text").await;
    inject(&b, &flight).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_applied(&a, 2).await;
    let before = listed(&b).await;
    assert_eq!(before.len(), 2);
    let flagged: Vec<_> = before
        .iter()
        .filter(|entry| entry["unconfirmed"] == json!(true))
        .collect();
    assert_eq!(flagged.len(), 1, "{before:?}");
    let flagged_id = uuid_of(&flagged[0]["message_id"]);
    assert_eq!(read(&b, flagged_id).await["unconfirmed"], json!(true));
    assert_eq!(read(&b, flagged_id).await["text"], json!("restart-text"));
    // The first message (on the confirmed session) has no field at all.
    let plain: Vec<_> = before
        .iter()
        .filter(|entry| entry.get("unconfirmed").is_none())
        .collect();
    assert_eq!(plain.len(), 1);
    assert_eq!(
        raw_state_version(&b, "inbox"),
        u64::from(storage::version::INBOX),
        "the inbox is always the one present format"
    );

    // The node restarts (the app's process killed, its event buffer gone): the flag is still
    // there, for the listing and for the read.
    restart(&mut b, &[&a]).await;
    let after = listed(&b).await;
    assert_eq!(after.len(), 2);
    let again: Vec<_> = after
        .iter()
        .filter(|entry| entry["unconfirmed"] == json!(true))
        .collect();
    assert_eq!(again.len(), 1, "{after:?}");
    assert_eq!(again[0]["message_id"], json!(flagged_id));
    assert_eq!(read(&b, flagged_id).await["unconfirmed"], json!(true));

    // The contact proves the session: it is promoted, and the line stays on the message (it
    // records how the message arrived). The proof message itself carries no flag.
    deliver(&a, &b, "proof").await;
    wait_event(&b, "session_restarted", 1).await;
    assert!(session_row(&b, &a)["restart_pending"].is_null());
    let promoted = listed(&b).await;
    assert_eq!(promoted.len(), 3);
    let kept: Vec<_> = promoted
        .iter()
        .filter(|entry| entry["unconfirmed"] == json!(true))
        .collect();
    assert_eq!(kept.len(), 1, "{promoted:?}");
    assert_eq!(kept[0]["message_id"], json!(flagged_id));

    // Forgetting the message removes the flag with it.
    let response = b
        .node()
        .request(Request::InboxForget {
            message_id: flagged_id,
            source: None,
            channel: None,
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    assert!(flagged_entries(&b).is_empty());
    assert_eq!(
        raw_state_version(&b, "inbox"),
        u64::from(storage::version::INBOX)
    );
}

/// The `version` of a state file.
fn raw_state_version(peer: &Peer, name: &str) -> u64 {
    serde_json::from_slice::<Value>(&raw_state(peer, name)).unwrap()["version"]
        .as_u64()
        .unwrap()
}

// ----- N7: orphaned ek sends one reset and peer recovers; refused ek never sends a reset --------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n7_orphaned_ek_triggers_reset_and_recovers_while_refused_ek_is_silent() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;

    // A restarts and creates a pending record at B with f0, while holding f1 on the same chain.
    wipe_sessions(&a, b.id);
    let f0 = packet(&a, &b, "orph-0").await;
    let f1 = packet(&a, &b, "orph-1").await;
    let ek_hex = hex::encode(header_of(&f0, &b, &a).init.unwrap().ek_pub);
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;

    // Expire pending at B (ek stays in seen_eks, record removed -> orphaned ek!).
    let later = outbox::now_ms().unwrap() + PENDING_TTL_MS + 10_000;
    b.state()
        .hello_pass(later, std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(counter(&b, "restarts_expired"), 1);

    // f1 arrives for the orphaned ek -> Row 4 sends ONE reset!
    inject(&b, &f1).await.unwrap();
    assert_eq!(counter(&b, "resets_sent"), 1);
    wait_event(&a, "session_lost", 1).await;
    // A recovers on its next send.
    deliver(&a, &b, "recovered-after-orphan").await;

    // Now test a refused ek: edit ek into refused_eks on B and send a message with that ek ->
    // Row 3: Ignored, ZERO new resets!
    let resets_before = counter(&b, "resets_sent");
    edit_session_file(&b, a.id, |file| {
        file["refused_eks"] = json!([ek_hex]);
    });
    let mut hdr = header_of(&f0, &b, &a);
    hdr.n = 77;
    let f_refused_new = a
        .state()
        .identity
        .seal(b.key, Payload::secure(&hdr, &[5_u8; 40]))
        .unwrap();
    inject(&b, &f_refused_new).await.unwrap();
    assert_eq!(
        counter(&b, "resets_sent"),
        resets_before,
        "refused ek never triggers a reset"
    );
}

// ----- N8 & N10: accept budget (4/contact/hour), 5th deferred & relay copy NOT acked ------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n8_and_n10_accept_budget_defers_fifth_restart_keeps_mailbox_copy_and_admits_after_one_hour()
 {
    let (mail, a, b) = mail_setup().await;
    let first = mail.deposit(&a, &b, "establish-0").await;
    wait_received(&b, 1).await;
    wait_until("first copy released", || mail.relay_counts() == (0, 1)).await;
    wait_for_outbox(a.node(), uuid_of(&first["message_id"]), "delivered").await;
    wait_applied(&a, 1).await;
    wait_minted(&b, 1).await;

    // Burn all 4 restart accept slots with 4 distinct fresh first flights from A's identity
    // (built directly so they never race with B's asynchronous receipts writing A's session file).
    for i in 1..=4 {
        let s = ratchet::start_session(
            &a.state().identity,
            b.key,
            None,
            *random_secret(),
            *random_secret(),
        )
        .unwrap();
        let id = Uuid::new_v4();
        let (_, hdr, ct) = s
            .encrypt(
                &Inner::Text {
                    sent_at_ms: 0,
                    id,
                    text: format!("restart-{i}"),
                    reply: None,
                }
                .to_bytes()
                .unwrap(),
            )
            .unwrap();
        let env = a
            .state()
            .identity
            .seal_with_id(b.key, Payload::secure(&hdr, &ct), id)
            .unwrap();
        inject(&b, &env).await.unwrap();
        wait_event(&b, "session_restart_pending", i).await;
    }
    assert_eq!(counter(&b, "restarts_pending"), 4);
    assert_eq!(counter(&b, "restarts_deferred"), 0);

    // 5th restart arrives via relay mailbox: MUST be Deferred, copy stays on relay, one
    // `restart_deferred` event per hour, no receipt, no undecryptable!
    // Wait until B's receipts from the 4 restarts have settled so wiping A's file cannot race.
    wait_minted(&b, 5).await;
    sleep(Duration::from_millis(100)).await;
    wipe_sessions(&a, b.id);
    let _fifth = mail.deposit(&a, &b, "fifth-deferred").await;
    wait_until("5th restart deferred", || {
        counter(&b, "restarts_deferred") >= 1
    })
    .await;
    sleep(Duration::from_millis(400)).await;
    assert_eq!(mail.relay_counts().0, 1, "deferred copy stays on relay");
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(
        b.events_named("restart_deferred").len(),
        1,
        "at most one restart_deferred event per contact per hour"
    );

    // Move B's limiter clock forward 1 hour -> next pickup round admits the 5th restart and acks copy!
    b.state()
        .reset_skew_ms
        .store(HOUR_MS + 1_000, Ordering::Relaxed);
    wait_until("deferred copy accepted and released", || {
        mail.relay_counts().0 == 0 && b.events_named("session_restart_pending").len() >= 5
    })
    .await;
    assert!(received(&b).contains(&"fifth-deferred".to_string()));
    // Admitted as it was: the deferral recorded nothing (row 10), so the very same copy became
    // the pending record. A deferral that recorded the first-flight key would turn the next round
    // into an orphaned-key reset and a re-encryption, which also ends in delivery.
    assert_eq!(counter(&b, "resets_sent"), 0);
    assert_eq!(counter(&b, "undecryptable"), 0);
    assert_eq!(counter(&a, "messages_reencrypted"), 0);
}

// ----- N9: stored receipt resent unchanged on pending, replaced on active -----------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n9_duplicate_on_pending_resends_stored_receipt_unchanged() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;

    wipe_sessions(&a, b.id);
    let f0 = packet(&a, &b, "dup-on-pending").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_until("stored receipt on pending", || {
        receipts::stored_receipt(&b, f0.id).is_some()
    })
    .await;
    let stored = receipts::stored_receipt(&b, f0.id).unwrap();
    let minted_before = counter(&b, "secure_receipts_sent");
    let resent_before = resent(&b);

    // Redeliver f0 (same label on pending) -> stored receipt resent unchanged, no new mint!
    let wrapper = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f0.clone() })
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_until("receipt resent", || resent(&b) == resent_before + 1).await;
    assert_eq!(counter(&b, "secure_receipts_sent"), minted_before);
    assert!(receipts::same_bytes(
        &stored,
        &receipts::stored_receipt(&b, f0.id).unwrap()
    ));
}

// ----- N12 & C9: durable restart marker survives crash after promotion before event -------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n12_and_c9_durable_restart_log_survives_crash_after_promotion_before_event() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;

    wipe_sessions(&a, b.id);
    // Hold A's automatic 4b-2 SessionAck so B promotes specifically on `confirm` when we arm the crash.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);
    let f0 = packet(&a, &b, "m0").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_applied(&a, 2).await;

    // Arm CrashPoint::AfterPromotionBeforeEvent: promotion commits durably, then crashes before event!
    *b.state().crash.lock().unwrap() = Some(CrashPoint::AfterPromotionBeforeEvent);
    let confirm = packet(&a, &b, "confirm").await;
    assert!(inject(&b, &confirm).await.is_err());
    assert_eq!(
        b.events_named("session_restarted").len(),
        0,
        "event was lost in the crash"
    );

    // Restart B from disk: Sessions still lists the durable confirmed restart_log entry!
    restart(&mut b, &[&a]).await;
    let row = session_row(&b, &a);
    assert_eq!(row["session"], json!("established"));
    assert!(row["restart_pending"].is_null());
    let restarts = row["restarts"].as_array().unwrap();
    assert_eq!(restarts.len(), 1);
    assert_eq!(restarts[0]["seq"], json!(1));
    assert_eq!(restarts[0]["how"], json!("confirmed"));
}

// ----- N14: crossed state (both sides promote each other's session) -----------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n14_crossed_promotions_deliver_every_message_once_and_keep_active_counter_independent() {
    let (a, b) = secure_pair().await;
    establish(&a, &b).await;
    // Capture one message sealed by A on OLD before promotion, to deliver later onto B's retired
    // OLD record and prove that receiving on another record leaves B's active counter untouched.
    let late_on_old = packet(&a, &b, "late-on-retired-old").await;

    // Arrange BOTH sides with a pending record from a fresh initiator session of the peer:
    // Build fresh initiator sessions S_A (for A->B) and S_B (for B->A) by hand using separate
    // ephemeral states, deliver their first flights to each other as pending, then confirm both!
    let (a_state, b_state) = (a.state(), b.state());
    let s_a = ratchet::start_session(
        &a_state.identity,
        b.key,
        None,
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let s_b = ratchet::start_session(
        &b_state.identity,
        a.key,
        None,
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let id_a0 = Uuid::new_v4();
    let id_b0 = Uuid::new_v4();
    let (s_a, h_a0, c_a0) = s_a
        .encrypt(
            &Inner::Text {
                sent_at_ms: 0,
                id: id_a0,
                text: "cross-a0".into(),
                reply: None,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
    let (s_b, h_b0, c_b0) = s_b
        .encrypt(
            &Inner::Text {
                sent_at_ms: 0,
                id: id_b0,
                text: "cross-b0".into(),
                reply: None,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
    let env_a0 = a_state
        .identity
        .seal_with_id(b.key, Payload::secure(&h_a0, &c_a0), id_a0)
        .unwrap();
    let env_b0 = b_state
        .identity
        .seal_with_id(a.key, Payload::secure(&h_b0, &c_b0), id_b0)
        .unwrap();

    // Stop sending receipts over the wire from failing: both sides are online; inject both first flights.
    // B creates pending P_A and stores its receipt; A creates pending P_B and stores its receipt.
    inject(&b, &env_a0).await.unwrap();
    inject(&a, &env_b0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_event(&a, "session_restart_pending", 1).await;
    wait_until("both stored receipts on pending", || {
        receipts::stored_receipt(&b, env_a0.id).is_some()
            && receipts::stored_receipt(&a, env_b0.id).is_some()
    })
    .await;

    // Feed each stored pending receipt into its matching initiator session (s_a / s_b), so each
    // initiator produces a confirming message for the peer's pending record!
    let r_from_b = receipts::stored_receipt(&b, env_a0.id).unwrap();
    let (rh_b, rc_b) = a_state
        .identity
        .open(b.key, &r_from_b)
        .unwrap()
        .decode_secure()
        .unwrap();
    let (s_a, _) = s_a.decrypt(&rh_b, &rc_b, *random_secret()).unwrap();

    let r_from_a = receipts::stored_receipt(&a, env_b0.id).unwrap();
    let (rh_a, rc_a) = b_state
        .identity
        .open(a.key, &r_from_a)
        .unwrap()
        .decode_secure()
        .unwrap();
    let (s_b, _) = s_b.decrypt(&rh_a, &rc_a, *random_secret()).unwrap();

    let (_s_a, h_a1, c_a1) = s_a
        .encrypt(
            &Inner::Text {
                sent_at_ms: 0,
                id: Uuid::new_v4(),
                text: "cross-a1-confirm".into(),
                reply: None,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
    let (_s_b, h_b1, c_b1) = s_b
        .encrypt(
            &Inner::Text {
                sent_at_ms: 0,
                id: Uuid::new_v4(),
                text: "cross-b1-confirm".into(),
                reply: None,
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
    let env_a1 = a_state
        .identity
        .seal(b.key, Payload::secure(&h_a1, &c_a1))
        .unwrap();
    let env_b1 = b_state
        .identity
        .seal(a.key, Payload::secure(&h_b1, &c_b1))
        .unwrap();

    // Both sides promote! Now B's active is P_A (responder of s_a), A's active is P_B (responder of s_b).
    inject(&b, &env_a1).await.unwrap();
    inject(&a, &env_b1).await.unwrap();
    wait_event(&b, "session_restarted", 1).await;
    wait_event(&a, "session_restarted", 1).await;

    // B sends two messages on its active record (P_A) so its sends_since_last_receive increases.
    let _b_out1 = packet(&b, &a, "b-active-1").await;
    let _b_out2 = packet(&b, &a, "b-active-2").await;
    let b_active_id = session_file(&b, a.id)["active"].as_u64().unwrap();
    let count_before = session_file(&b, a.id)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_u64() == Some(b_active_id))
        .unwrap()["sends_since_last_receive"]
        .as_u64()
        .unwrap();
    assert!(count_before >= 2);

    // Now B receives `late_on_old` on its DIFFERENT (retired OLD) record: it MUST decrypt and
    // deliver once, and MUST NOT reset the active record's `sends_since_last_receive` counter!
    inject(&b, &late_on_old).await.unwrap();
    wait_until("late old-session text delivered on retired record", || {
        received(&b).contains(&"late-on-retired-old".to_string())
    })
    .await;
    assert_eq!(
        received(&b)
            .iter()
            .filter(|t| *t == "cross-a1-confirm")
            .count(),
        1
    );
    assert_eq!(
        received(&a)
            .iter()
            .filter(|t| *t == "cross-b1-confirm")
            .count(),
        1
    );
    assert_eq!(
        received(&b)
            .iter()
            .filter(|t| *t == "late-on-retired-old")
            .count(),
        1
    );
    let count_after = session_file(&b, a.id)["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_u64() == Some(b_active_id))
        .unwrap()["sends_since_last_receive"]
        .as_u64()
        .unwrap();
    assert!(
        count_after >= count_before,
        "receiving on retired record must not reset active's sends_since_last_receive (before={count_before}, after={count_after})"
    );
}

// ----- Crash tests C1–C6 (restart arrival and pending receipt) ----------------------------------

async fn crash_restart_arrival(point: CrashPoint) {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    wipe_sessions(&a, b.id);
    let f0 = packet(&a, &b, &format!("crash-{point:?}")).await;
    let hello_used = header_of(&f0, &b, &a).init.unwrap().hello_id;

    *b.state().crash.lock().unwrap() = Some(point);
    assert!(inject(&b, &f0).await.is_err());

    match point {
        CrashPoint::BeforeInboxSave => {
            assert_eq!(inbox_entries(&b).len(), 1, "nothing saved");
            assert!(session_row(&b, &a)["restart_pending"].is_null());
        }
        CrashPoint::AfterInboxSave => {
            assert_eq!(inbox_entries(&b).len(), 2, "saved in inbox");
            // The flag is saved with the record, before the session commit (PENDING E-1).
            assert_eq!(flagged_entries(&b).len(), 1, "saved unconfirmed");
            assert!(
                session_row(&b, &a)["restart_pending"].is_null(),
                "not committed yet"
            );
        }
        CrashPoint::BeforeHelloDeletion => {
            // Read raw file BEFORE any locked operation (`session_row` triggers load() repair!).
            let raw = session_file(&b, a.id);
            assert!(
                raw["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["pending"] == json!(true)),
                "pending record saved on disk before hello deletion"
            );
            if let Some(hid) = hello_used {
                assert!(
                    raw["issued"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|k| k["id"] == json!(hid)),
                    "consumed hello key still present right after crash"
                );
            }
            // The very next locked op repairs the deletion durably!
            assert!(!session_row(&b, &a)["restart_pending"].is_null());
            if let Some(hid) = hello_used {
                let repaired = session_file(&b, a.id);
                assert!(
                    repaired["issued"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|k| k["id"] != json!(hid))
                );
            }
        }
        CrashPoint::BeforeReceipt => {
            assert!(!session_row(&b, &a)["restart_pending"].is_null());
            assert!(receipts::stored_receipt(&b, f0.id).is_none());
        }
        CrashPoint::AfterReceiptMint => {
            assert!(receipts::stored_receipt(&b, f0.id).is_none());
        }
        CrashPoint::AfterReceiptStore => {
            assert!(receipts::stored_receipt(&b, f0.id).is_some());
        }
        _ => unreachable!(),
    }

    // Restart B (simulates process recovery) and redeliver f0 via Redelivery wrapper.
    restart(&mut b, &[&a]).await;
    let wrapper = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f0.clone() })
        .unwrap();
    inject(&b, &wrapper).await.unwrap();

    wait_until("pending record and stored receipt after recovery", || {
        !session_row(&b, &a)["restart_pending"].is_null()
            && receipts::stored_receipt(&b, f0.id).is_some()
    })
    .await;
    assert_eq!(inbox_entries(&b).len(), 2, "stored exactly once");
    // Whichever step failed, the restart's text is held once, flagged, and the first one is not.
    assert_eq!(
        flagged_entries(&b).len(),
        1,
        "flagged exactly once ({point:?})"
    );
    let receipt = receipts::stored_receipt(&b, f0.id).unwrap();
    assert_eq!(
        envelope_ratchet_pub(&b, &a, &receipt),
        pending_send_key(&b, &a),
        "receipt minted on pending record after recovery ({point:?})"
    );
    if let Some(hid) = hello_used {
        let raw = session_file(&b, a.id);
        assert!(
            raw["issued"]
                .as_array()
                .unwrap()
                .iter()
                .all(|k| k["id"] != json!(hid)),
            "hello deletion completed"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c1_crash_before_inbox_save_on_restart_recovers() {
    crash_restart_arrival(CrashPoint::BeforeInboxSave).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c2_crash_after_inbox_save_before_commit_on_restart_completes_as_interrupted() {
    crash_restart_arrival(CrashPoint::AfterInboxSave).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c3_crash_before_hello_deletion_on_restart_repairs_and_never_resurrects_at_expiry() {
    crash_restart_arrival(CrashPoint::BeforeHelloDeletion).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c4_crash_before_receipt_mints_on_pending_by_label_ownership() {
    crash_restart_arrival(CrashPoint::BeforeReceipt).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c5_crash_after_receipt_mint_on_pending_recovers() {
    crash_restart_arrival(CrashPoint::AfterReceiptMint).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c6_crash_after_receipt_store_on_pending_resends_stored_bytes_unchanged() {
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    wipe_sessions(&a, b.id);
    let f0 = packet(&a, &b, "c6-store").await;
    *b.state().crash.lock().unwrap() = Some(CrashPoint::AfterReceiptStore);
    assert!(inject(&b, &f0).await.is_err());
    let stored = receipts::stored_receipt(&b, f0.id).expect("stored before crash");
    restart(&mut b, &[&a]).await;
    let wrapper = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: f0.clone() })
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_until("resent unchanged", || resent(&b) >= 1).await;
    assert_eq!(counter(&b, "secure_receipts_sent"), 0, "no second mint");
    assert!(receipts::same_bytes(
        &stored,
        &receipts::stored_receipt(&b, f0.id).unwrap()
    ));
}

// ----- Crash tests C7, C8, C10 (promotion crash points) -----------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c7_crash_after_receipt_confirm_before_promotion_commit_recovers_on_redelivery() {
    // Promotion triggered by a Secure RECEIPT: B sends a text? No, pending never sends text,
    // so test a Secure receipt arriving on pending (e.g. crafted Inner::Receipt from A on S_A
    // after A received B's pending receipt -> confirms pending AND triggers AfterReceiptConfirm!).
    let (a, mut b) = secure_pair().await;
    establish(&a, &b).await;
    wipe_sessions(&a, b.id);
    // Hold A's automatic 4b-2 SessionAck so B promotes specifically on the crafted Inner::Receipt.
    *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);
    let f0 = packet(&a, &b, "c7-f0").await;
    inject(&b, &f0).await.unwrap();
    wait_event(&b, "session_restart_pending", 1).await;
    wait_applied(&a, 2).await;

    // A encrypts an Inner::Receipt on S_A (new ratchet key after receiving B's receipt on P).
    let fake_msg_id = Uuid::new_v4();
    let rec_env = seal_by_hand(
        &a,
        &b,
        &Inner::Receipt {
            message_id: fake_msg_id,
        }
        .to_bytes()
        .unwrap(),
        Uuid::new_v4(),
    )
    .await;

    *b.state().crash.lock().unwrap() = Some(CrashPoint::AfterReceiptConfirm);
    assert!(inject(&b, &rec_env).await.is_err());
    assert!(
        !session_row(&b, &a)["restart_pending"].is_null(),
        "promotion not committed yet"
    );
    restart(&mut b, &[&a]).await;
    let wrapper = a
        .state()
        .identity
        .seal(b.key, Payload::Redelivery { packet: rec_env })
        .unwrap();
    inject(&b, &wrapper).await.unwrap();
    wait_event(&b, "session_restarted", 1).await;
    assert!(session_row(&b, &a)["restart_pending"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c8_and_c10_crash_after_promotion_before_or_during_reencrypt_heals_on_next_driver_pass() {
    for point in [
        CrashPoint::AfterPromotionBeforeReencrypt,
        CrashPoint::AfterReencryptEncrypt,
        CrashPoint::AfterReencryptEntry,
    ] {
        let (mut a, mut b) = secure_pair().await;
        establish(&a, &b).await;

        // Queue two entries at B on OLD while A is down, then wipe A and restart A.
        a.stop().await;
        let b1 = uuid_of(&queue(&b, &a, "b-orphan-1").await["message_id"]);
        let b2 = uuid_of(&queue(&b, &a, "b-orphan-2").await["message_id"]);
        wipe_sessions(&a, b.id);
        a.start_direct(&[&b], true).await;

        // A sends first flight -> B creates pending and receipts -> A gets receipt (hold automatic
        // SessionAck so promotion happens specifically on `confirm` with the crash point armed).
        *a.state().crash.lock().unwrap() = Some(CrashPoint::AfterSessionAckMint);
        let f0 = packet(&a, &b, "c8-f0").await;
        inject(&b, &f0).await.unwrap();
        wait_event(&b, "session_restart_pending", 1).await;
        wait_applied(&a, 1).await;

        // Arm crash point on B right around promotion re-encryption; A sends confirming text.
        *b.state().crash.lock().unwrap() = Some(point);
        let confirm = packet(&a, &b, "c8-confirm").await;
        assert!(
            inject(&b, &confirm).await.is_err()
                || point != CrashPoint::AfterPromotionBeforeReencrypt,
            "BeforeReencrypt aborts secure_step; reencrypt errors are caught and leave orphans"
        );
        // Promotion itself is already committed durably!
        assert!(session_row(&b, &a)["restart_pending"].is_null());
        assert_eq!(session_row(&b, &a)["restarts"].as_array().unwrap().len(), 1);

        // Restart B: its hello driver heals all remaining orphans onto the promoted session!
        restart(&mut b, &[&a]).await;
        // E-32 (D-51): scheduling-only delivery waits; 30 s covers the product's 10 s receipt recovery.
        wait_for_outbox_30(b.node(), b1, "delivered").await;
        wait_for_outbox_30(b.node(), b2, "delivered").await;
        assert!(received(&a).contains(&"b-orphan-1".to_string()));
        assert!(received(&a).contains(&"b-orphan-2".to_string()));
    }
}
