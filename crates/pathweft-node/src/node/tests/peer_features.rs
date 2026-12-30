//! Step T3: what the other phone can do is remembered on disk per contact, seeded back at
//! startup, and saved exactly as answered (capped at what this node announced: 4 in
//! production since step P4; most tests here announce 2, so that the steps up and down can be
//! shown). A damaged file never stops the node.
use super::*;
use crate::node::tests::group_messages;
use pathweft_core::GroupMessageCapability;

/// Drive one real probe exchange: A challenges B, B answers `answer_version`, A takes it in.
async fn answer_probe(a: &Peer, b: &Peer, answer_version: u8) {
    let state = &a.node().state;
    // Free the probe path: group setup may already have sent an automatic probe.
    state.groupmsg.set_support_version(b.id, 0);
    let challenge = state.groupmsg.probe(b.id).expect("a fresh probe challenge");
    let answer = Payload::GroupMsgCapability(GroupMessageCapability {
        version: answer_version,
        challenge,
        response: true,
    });
    let packet = b.node().state.identity.seal(a.key, answer).unwrap();
    a.node().state.received_on(packet, None).await.unwrap();
}

/// Both announce the group-message floor, set before the group makes them probe.
fn announce_floor(a: &Peer, b: &Peer) {
    for peer in [a, b] {
        peer.node()
            .state
            .groupmsg
            .set_announced_version_test(GroupMessageCapability::VERSION);
    }
}

async fn features_of(a: &Peer) -> Arc<crate::peer_features::PeerFeatures> {
    let features = a
        .node()
        .state
        .groupmsg
        .peer_features()
        .expect("the node attached its peer-features store");
    features.wait_saved().await;
    features
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_answer_is_saved_and_seeds_the_next_start() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    // B answers more than A announces: A saves the negotiated version, 2. (This branch
    // announces 3 in production; pin 2 here so the cap is what the test is about, and clear
    // whatever the automatic probe already taught at the higher announcement.)
    a.node().state.groupmsg.set_announced_version_test(2);
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    a.node().state.groupmsg.set_contact_version(b.id, 0);
    answer_probe(&a, &b, 9).await;
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(features_of(&a).await.contact_version(b.id), 2);
    // A replay of the same answer changes nothing.
    let state = &a.node().state;
    assert!(
        state.groupmsg.probe(b.id).is_none(),
        "the challenge was single-use"
    );
    // Restart A: the saved version still reads back for feature questions, but the live
    // support row starts empty (learned this run only), so the first group copy after a
    // restart still probes — that traffic is what wakes recovery when a peer lost its
    // session. See `seed_peer_features`.
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b]).await;
    assert!(
        !a.node().state.groupmsg.supports_catchup(b.id),
        "the live row is not filled from disk"
    );
    assert_eq!(features_of(&a).await.contact_version(b.id), 2);
    a.stop().await;
    b.stop().await;
}

/// The saved-vs-live separation: a version saved on disk is read back by feature
/// questions (`contact_version`), but it must not fill the live support row. Filling it
/// suppressed the fresh probe after a restart — and with it the wake that drives session
/// recovery — hanging `group_message_sealed_copy_is_reencrypted_...` in about a third of
/// runs (0/20 on the pre-store code, 20/20 once separated). B is stopped so no answer can
/// land during the assertions: the live row stays empty whatever the walkers attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_version_never_fills_the_live_support_row() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    assert_eq!(
        features_of(&a).await.contact_version(b.id),
        GroupMessageCapability::VERSION
    );
    b.stop().await;
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b]).await;
    assert_eq!(
        a.node().state.groupmsg.contact_version(b.id),
        GroupMessageCapability::VERSION,
        "the saved version reads back"
    );
    assert!(
        !a.node().state.groupmsg.supports(b.id),
        "the live row is not filled from disk"
    );
    assert!(
        !a.node().state.groupmsg.supports_catchup(b.id),
        "the live row is not filled from disk"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_higher_announced_version_is_saved_as_answered() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    // Test setting only: A announces 3 and B really answers 3; the saved value is 3, stored
    // as a plain number with no meaning attached in this change.
    a.node().state.groupmsg.set_announced_version_test(3);
    answer_probe(&a, &b, 3).await;
    timeout(Duration::from_secs(10), async {
        while a
            .node()
            .state
            .groupmsg
            .peer_features()
            .unwrap()
            .contact_version(b.id)
            != 3
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(features_of(&a).await.contact_version(b.id), 3);
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b]).await;
    assert_eq!(
        features_of(&a).await.contact_version(b.id),
        3,
        "still saved after a restart"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_peer_features_file_never_stops_the_node() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    a.node().state.groupmsg.set_announced_version_test(2);
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    a.node().state.groupmsg.set_contact_version(b.id, 0);
    answer_probe(&a, &b, 2).await;
    assert_eq!(features_of(&a).await.contact_version(b.id), 2);
    a.stop().await;
    // Damage the saved file beyond recognition.
    let path = a.dir.0.join("control.sock.peer-features.json");
    std::fs::write(&path, b"{\"torn\":").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    // The node still starts and serves; it simply knows nothing yet and can learn again.
    group_messages::start_secure(&mut a, &[&b]).await;
    assert_eq!(features_of(&a).await.contact_version(b.id), 0);
    assert!(a.node().personal_messages(Some(b.id), 0).is_ok());
    a.stop().await;
    b.stop().await;
}

/// Second review, small item: blocking a contact forgets both the saved row and the
/// in-memory support row, so nothing remembers it until it is pinned and answers again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_a_contact_forgets_its_saved_and_in_memory_version() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    a.node().state.groupmsg.set_announced_version_test(2);
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    a.node().state.groupmsg.set_contact_version(b.id, 0);
    answer_probe(&a, &b, 2).await;
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(features_of(&a).await.contact_version(b.id), 2);
    let reply = group_messages::request(&a, Request::ContactBlock { contact: b.id }).await;
    assert!(reply["blocked"].as_bool().unwrap_or(false), "{reply}");
    assert!(
        !a.node().state.groupmsg.supports_catchup(b.id),
        "the in-memory row is forgotten too"
    );
    assert_eq!(features_of(&a).await.contact_version(b.id), 0);
    a.stop().await;
    b.stop().await;
}

/// Third review item 2: a fresh answer overwrites the live row exactly as answered, even
/// down; only the saved store never goes down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lower_answer_overwrites_the_live_row_but_not_the_saved_one() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    announce_floor(&a, &b);
    let _group = group_messages::group_of(&a, &[&b]).await;
    answer_probe(&a, &b, 2).await;
    timeout(Duration::from_secs(10), async {
        while !a.node().state.groupmsg.supports_catchup(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(features_of(&a).await.contact_version(b.id), 2);
    // A announces 3 (test setting), so a fresh probe goes out; B now answers only 1.
    let state = &a.node().state;
    state.groupmsg.set_announced_version_test(3);
    // The probe interval since the first answer may still be running: wait it out.
    let challenge = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(challenge) = state.groupmsg.probe(b.id) {
                break challenge;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("a fresh probe below the raised announcement");
    let answer = Payload::GroupMsgCapability(GroupMessageCapability {
        version: 1,
        challenge,
        response: true,
    });
    let packet = b.node().state.identity.seal(a.key, answer).unwrap();
    a.node().state.received_on(packet, None).await.unwrap();
    assert!(
        !a.node().state.groupmsg.supports_catchup(b.id),
        "the live row is overwritten by the lower answer"
    );
    assert!(
        a.node().state.groupmsg.supports(b.id),
        "but the peer still speaks group messages"
    );
    assert_eq!(
        features_of(&a).await.contact_version(b.id),
        2,
        "the saved store never goes down"
    );
    assert_eq!(
        a.node().state.groupmsg.contact_version(b.id),
        2,
        "feature readers see the higher of saved and live"
    );
    a.stop().await;
    b.stop().await;
}

/// What the node really announces: 4 (photos, step P4). A peer of this build is saved as 4.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_node_announces_version_four() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let _group = group_messages::group_of(&a, &[&b]).await;
    answer_probe(&a, &b, 9).await;
    timeout(Duration::from_secs(10), async {
        while features_of(&a).await.contact_version(b.id) != 4 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    a.stop().await;
    b.stop().await;
}
