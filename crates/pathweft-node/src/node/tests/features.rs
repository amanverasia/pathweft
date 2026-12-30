//! Step R2: version 3 over the probe and the `Features` message. A contact whose saved version
//! is below 3 is told at most once a day over the established session; receiving `Features`
//! only raises; a fresh probe answer that negotiates lower (the peer went back to an older
//! app) lowers the saved value so no new form is sealed for it.
use super::*;
use crate::node::tests::group_messages;
use pathweft_core::GroupMessageCapability;

async fn established_pair() -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let _group = group_messages::group_of(&a, &[&b]).await;
    (a, b)
}

/// Forget a learned version and its proof, as if this contact had never been met. Setup's
/// automatic probes teach version 3 in this harness; these tests start from unknown. The
/// probe row is reset too, so no probe is recent and a tick may tell over the session.
fn forget_version(peer: &Peer, contact: NodeId) {
    peer.node().state.groupmsg.set_support_version(contact, 0);
    peer.node().state.groupmsg.set_contact_version(contact, 0);
    peer.node().state.features.mark_proof(contact, 0);
    // Nothing asked yet: the next pass asks at once.
    peer.node().state.features.mark_answered(contact);
    // Never met also means this side has not just answered its probe (10-second guard).
    peer.node().state.groupmsg.free_answer_slot(contact);
}

async fn wait_version(peer: &Peer, contact: NodeId, want: u8) {
    timeout(Duration::from_secs(15), async {
        while peer.node().state.groupmsg.contact_version(contact) != want {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "version for {contact} never became {want} (is {})",
            peer.node().state.groupmsg.contact_version(contact)
        )
    });
}

/// Drive one real probe exchange with a re-ask, as `peer_features.rs` does for a first probe.
async fn answer_reprobe(a: &Peer, b: &Peer, answer_version: u8) {
    let state = &a.node().state;
    let challenge = state
        .groupmsg
        .reprobe(b.id)
        .expect("a fresh re-probe challenge");
    let answer = Payload::GroupMsgCapability(GroupMessageCapability {
        version: answer_version,
        challenge,
        response: true,
    });
    let packet = b.node().state.identity.seal(a.key, answer).unwrap();
    a.node().state.received_on(packet, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn features_teaches_both_ways_and_then_stays_quiet_for_a_day() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    assert_eq!(a.node().state.peer_version(b.id), 0, "nothing learned yet");
    // A tells B over the established session (its own hello-loop tick may beat this one).
    let _ = a.node().features_tick().await.unwrap();
    wait_version(&b, a.id, GroupMessageCapability::VERSION).await;
    // B answers (its own job may beat this explicit pass), and A learns 3 from the answer.
    let _ = b.node().features_tick().await.unwrap();
    wait_version(&a, b.id, GroupMessageCapability::VERSION).await;
    // Each side answers the other's `Features` once; the 12-hour rule then stops the
    // ping-pong. Tick both ways until settled, then further ticks send nothing. (Review nit:
    // poll for settled instead of counting fixed ticks — under load an answer can land
    // between two explicit ticks and look like a failure that is only timing.)
    let mut settled = false;
    for _ in 0..60 {
        let from_a = a.node().features_tick().await.unwrap();
        let from_b = b.node().features_tick().await.unwrap();
        if from_a == 0 && from_b == 0 {
            settled = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(settled, "the Features exchange settled");
    assert_eq!(a.node().features_tick().await.unwrap(), 0);
    assert_eq!(b.node().features_tick().await.unwrap(), 0);
    // Questions already asked are not asked again before their pause, even if the saved
    // version were forgotten. Arrange that state directly: which of the two taught first is
    // timing.
    let now = outbox::now_ms().unwrap_or(0);
    a.node().state.features.mark_answered(b.id);
    a.node().state.features.mark_asked(b.id, now);
    a.node().state.groupmsg.set_contact_version(b.id, 0);
    assert_eq!(a.node().features_tick().await.unwrap(), 0, "its pause");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pause_between_questions_survives_a_restart() {
    let (mut a, mut b) = established_pair().await;
    // With B gone nothing can prove it or hint at an update.
    b.stop().await;
    forget_version(&a, b.id);
    let now = outbox::now_ms().unwrap_or(0);
    a.node().state.features.mark_asked(b.id, now);
    a.node().state.features.wait_saved().await;
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b]).await;
    a.node().state.groupmsg.set_contact_version(b.id, 0);
    let _ = a.node().features_tick().await.unwrap();
    assert_eq!(
        a.node().state.features.asked(b.id),
        (1, now),
        "the question was saved before the restart, and its pause holds"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_received_features_never_lowers_the_saved_version() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    a.node().state.features_raise(b.id, 3);
    assert_eq!(a.node().state.peer_version(b.id), 3);
    a.node().state.features_receive(b.id, 2);
    assert_eq!(
        a.node().state.peer_version(b.id),
        3,
        "received values only raise"
    );
    a.node().state.features_receive(b.id, 0);
    assert_eq!(a.node().state.peer_version(b.id), 3);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_probe_answer_lowering_is_the_downgrade_path() {
    let (mut a, mut b) = established_pair().await;
    // A knows B as version 3 (saved, with a fresh proof), then B answers a re-probe as 2:
    // B went back to an older app, and the saved value follows the fresh answer.
    a.node().state.groupmsg.set_support_version(b.id, 0);
    forget_version(&a, b.id);
    a.node().state.features_raise(b.id, 3);
    assert_eq!(a.node().state.peer_version(b.id), 3);
    answer_reprobe(&a, &b, 2).await;
    assert_eq!(a.node().state.peer_version(b.id), 2);
    // And it stays lowered on disk.
    let features = a.node().state.groupmsg.peer_features().unwrap();
    features.wait_saved().await;
    assert_eq!(features.contact_version(b.id), 2);
    // The same from 4, where photos begin, to 3.
    a.node().state.groupmsg.set_support_version(b.id, 0);
    a.node().state.features_raise(b.id, 4);
    assert_eq!(a.node().state.peer_version(b.id), 4);
    answer_reprobe(&a, &b, 3).await;
    assert_eq!(a.node().state.peer_version(b.id), 3);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_gate_needs_saved_three_and_a_fresh_proof() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    assert!(!a.node().state.peer_takes_new_forms(b.id), "unknown");
    a.node().state.groupmsg.raise_contact_version(b.id, 3);
    assert!(
        !a.node().state.peer_takes_new_forms(b.id),
        "saved 3 with no proof yet (seeded at startup) does not open the gate"
    );
    a.node().state.features_note_proof(b.id);
    assert!(
        a.node().state.peer_takes_new_forms(b.id),
        "saved 3 with a fresh proof"
    );
    a.node().state.groupmsg.set_contact_version(b.id, 2);
    assert!(
        !a.node().state.peer_takes_new_forms(b.id),
        "version 2 never opens the gate"
    );
    a.stop().await;
    b.stop().await;
}

/// Two contacts who share no group learn each other's version by themselves, within seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pair_without_a_group_learns_within_seconds() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    // A text each way, so both sessions speak.
    for (from, to) in [(&a, &b), (&b, &a)] {
        let response = from
            .node()
            .request(Request::Queue {
                to: to.id,
                message: "hello".to_owned(),
                ttl_ms: 60_000,
                channel: None,
                reply: None,
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
    }
    wait_version(&a, b.id, GroupMessageCapability::VERSION).await;
    wait_version(&b, a.id, GroupMessageCapability::VERSION).await;
    a.stop().await;
    b.stop().await;
}

/// Contacts out of reach cost nothing: an hour of passes of the real `features_tick` over 30
/// of them, with no route and no internet, reads no session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_hour_out_of_reach_reads_no_session() {
    let mut a = Peer::new("A");
    group_messages::start_secure(&mut a, &[]).await;
    for _ in 0..30 {
        let public_key = pathweft_core::Identity::generate().unwrap().public_key();
        group_messages::request(&a, Request::AddContact { public_key }).await;
    }
    let features = &a.node().state.features;
    let tick = crate::node::features::FEATURES_TICK.as_millis() as u64;
    for _ in 0..(60 * 60 * 1000 / tick) {
        features.skew_ms.fetch_add(tick, Ordering::Relaxed);
        assert_eq!(a.node().features_tick().await.unwrap(), 0);
    }
    assert_eq!(features.session_reads.load(Ordering::Relaxed), 0);
    a.stop().await;
}

/// Review M2: `peer_takes_replies` says "yes" only when the gate is open; a saved version 3
/// with a stale proof reads "unknown", a known lower version "no".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_takes_replies_follows_the_gate() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    let now = outbox::now_ms().unwrap_or(0);
    let takes = |peer: &Peer| {
        peer.node().personal_messages(Some(b.id), 0).unwrap()["peer_takes_replies"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(takes(&a), "unknown", "nothing learned");
    // Saved 3 with a fresh proof: yes.
    a.node().state.groupmsg.set_contact_version(b.id, 3);
    a.node().state.features.mark_proof(b.id, now);
    assert_eq!(takes(&a), "yes");
    // The same saved 3, proof a day older: unknown (the gate is closed).
    a.node()
        .state
        .features
        .mark_proof(b.id, now.saturating_sub(25 * 60 * 60 * 1000));
    assert_eq!(takes(&a), "unknown", "saved 3 but stale proof");
    // Known lower version: no, fresh proof or not.
    a.node().state.groupmsg.set_contact_version(b.id, 2);
    a.node().state.features.mark_proof(b.id, now);
    assert_eq!(takes(&a), "no");
    a.stop().await;
    b.stop().await;
}

/// A received `Features` is answered unless this phone sent the contact one in the last 12
/// hours. The sender asks because ITS proof is stale, so this phone's own proof says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn features_answers_unless_sent_in_the_last_twelve_hours() {
    const HOUR: u64 = 60 * 60 * 1000;
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    forget_version(&b, a.id);
    let now = outbox::now_ms().unwrap_or(0);
    let last_sent = |ago: u64| {
        a.node().state.features.mark_sent(b.id, now - ago);
        a.node().state.features.mark_answer(b.id, 0);
    };
    // Fresh proof and known version at A, nothing sent for 13 hours: answered.
    a.node().state.features_raise(b.id, 3);
    last_sent(13 * HOUR);
    a.node().state.features_receive(b.id, 3);
    let mut answered = false;
    for _ in 0..60 {
        if a.node().features_tick().await.unwrap() > 0 {
            answered = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(
        answered,
        "the sender's proof is stale even when ours is fresh"
    );
    // The answer counts as sent: the next one is not answered.
    a.node().state.features_receive(b.id, 3);
    for _ in 0..5 {
        assert_eq!(a.node().features_tick().await.unwrap(), 0);
    }
    // Sent 11 hours ago (the daily one): not answered.
    last_sent(11 * HOUR);
    a.node().state.features_receive(b.id, 3);
    for _ in 0..5 {
        assert_eq!(a.node().features_tick().await.unwrap(), 0);
    }
    a.stop().await;
    b.stop().await;
}

/// Review nit: a version proof from `Features` (or a reply or reaction) lives in the saved
/// store, never in the live support rows — only a live probe answer fills those, so the
/// first group copy after a restart probes exactly as on main.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn features_proof_stays_outside_the_live_support_rows() {
    let (mut a, mut b) = established_pair().await;
    forget_version(&a, b.id);
    a.node().state.groupmsg.set_support_version(b.id, 0);
    a.node().state.features_raise(b.id, 3);
    assert_eq!(
        a.node().state.groupmsg.contact_version(b.id),
        3,
        "the saved store learned it"
    );
    assert!(
        a.node().state.peer_takes_new_forms(b.id),
        "the gate reads the saved proof"
    );
    assert!(
        !a.node().state.groupmsg.supports_catchup(b.id),
        "the live support row was not filled"
    );
    assert!(
        a.node().state.groupmsg.probe(b.id).is_some(),
        "a fresh probe would still go out"
    );
    a.stop().await;
    b.stop().await;
}
