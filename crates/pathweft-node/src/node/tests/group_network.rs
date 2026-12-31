use super::*;
use crate::groups::Operation;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use groupnet::Taken;
use pathweft_core::group::{Event, EventBody};
use pathweft_core::link::LinkBinding;

async fn start(peer: &mut Peer, contacts: &[&Peer], direct: bool) {
    let routes = contacts
        .iter()
        .filter(|_| direct)
        .map(|other| Route {
            destination: other.id,
            via: other.addr,
            expected_peer: None,
        })
        .collect();
    start_manual_peer(peer, contacts, routes, true, false).await;
    // These tests exercise group-log networking, not group-message catch-up: keep automatic
    // catch-up membership summaries out of their exact summary and queued-copy counts.
    peer.node().state.quiet_catchup_for_test();
}

async fn request(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn create(peer: &Peer) -> NodeId {
    let value = request(
        peer,
        Request::GroupCreate {
            name: "Test group".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    serde_json::from_value(value["group"].clone()).unwrap()
}

async fn events(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = request(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
}

async fn seed(owner: &Peer, other: &Peer, group: NodeId) {
    for event in events(owner, group).await {
        request(
            other,
            Request::GroupIngest {
                group,
                contact: owner.id,
                events: vec![event],
            },
        )
        .await;
    }
}

async fn add(owner: &Peer, other: &Peer, group: NodeId) {
    request(
        owner,
        Request::GroupAdd {
            group,
            contact: other.id,
            label: String::new(),
        },
    )
    .await;
}

async fn wait_log(peer: &Peer, group: NodeId, expected: &[String]) {
    timeout(Duration::from_secs(24), async {
        loop {
            if events(peer, group).await == expected {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} did not converge to {} events: {}",
            peer.name,
            expected.len(),
            peer.node().status()
        )
    });
}

/// Finished group copies leave the outbox by themselves, so count the delivery confirmations of
/// the group copies this node queued instead of looking for finished rows.
fn group_delivered(peer: &Peer) -> usize {
    let queued: Vec<Value> = peer
        .events_named("queued")
        .iter()
        .filter(|row| row["details"]["kind"] == "group_log")
        .map(|row| row["details"]["message_id"].clone())
        .collect();
    peer.events_named("delivery_confirmed")
        .iter()
        .filter(|row| queued.contains(&row["details"]["message_id"]))
        .count()
}

async fn received(peer: &Peer, reason: &str, count: u64) {
    timeout(Duration::from_secs(8), async {
        loop {
            let count_now = peer.node().status()["group_network"]["dropped"][reason]
                .as_u64()
                .unwrap_or(0);
            if count_now >= count {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} missing {reason}: {}", peer.name, peer.node().status()));
}

async fn raw(sender: &Peer, recipient: &Peer, payload: Payload) -> Uuid {
    let mut packet = sender
        .node()
        .state
        .identity
        .seal(recipient.key, payload)
        .unwrap();
    packet.remaining_hops = 0;
    send_direct_packet(sender, recipient, &packet).await;
    packet.id
}

async fn send_direct_packet(_sender: &Peer, recipient: &Peer, packet: &Envelope) {
    let mut connection = test_protected_connect(recipient.addr).await;
    test_send_json(&mut connection, packet).await;
}

fn batch(group_id: NodeId, event_hex: &str) -> Payload {
    Payload::GroupEvents {
        group_id,
        events: vec![URL_SAFE_NO_PAD.encode(hex::decode(event_hex).unwrap())],
    }
}

async fn have(sender: &Peer, recipient: &Peer, group: NodeId) {
    let value = sender
        .node()
        .state
        .group_operation_raw(Some(group), Operation::Summary { peer: recipient.id })
        .await
        .unwrap();
    let payload: Payload = serde_json::from_value(value["have"].clone()).unwrap();
    raw(sender, recipient, payload).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_replacement_refusal_is_local_to_the_introduction_and_survives_restart() {
    let (mut owner, old, mut replacement) = (
        Peer::new("owner"),
        Peer::new("old"),
        Peer::new("replacement"),
    );
    start(&mut owner, &[&old], false).await;
    start(&mut replacement, &[&owner], false).await;
    let group = create(&owner).await;
    add(&owner, &old, group).await;
    request(
        &owner,
        Request::GroupRemove {
            group,
            member: old.id,
        },
    )
    .await;
    let introduction = owner
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: replacement.key,
                replaces: Some(old.id),
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let event = introduction["event"].as_str().unwrap().to_owned();
    let copy = batch(group, events(&owner, group).await.last().unwrap());

    assert!(!owner.node().state.groups.allows_replacement(
        group,
        replacement.id,
        &owner.node().state.contacts.read().unwrap(),
    ));
    let unpinned_copy = replacement
        .node()
        .state
        .identity
        .seal(owner.key, copy.clone())
        .unwrap();
    assert!(
        owner
            .node()
            .state
            .received(unpinned_copy)
            .await
            .unwrap_err()
            .to_string()
            .contains("group-only peers may send only group-scoped packets")
    );

    owner.node().state.add_contact(replacement.key).unwrap();
    assert!(
        owner
            .node()
            .state
            .group_exchange_contact(group, replacement.id)
            .is_ok()
    );
    request(
        &owner,
        Request::GroupKeyReject {
            group,
            old: old.id,
            new: replacement.id,
            event,
        },
    )
    .await;
    raw(&replacement, &owner, copy.clone()).await;
    received(&owner, "replacement_key", 1).await;
    assert!(
        owner
            .node()
            .state
            .queue_group(replacement.id, copy.clone())
            .await
            .is_err()
    );
    assert_eq!(owner.node().state.group_network.receipt_count(), 0);

    let other_group = create(&owner).await;
    add(&owner, &replacement, other_group).await;
    assert!(
        owner
            .node()
            .state
            .group_exchange_contact(other_group, replacement.id)
            .is_ok()
    );

    let ordinary = batch(
        other_group,
        events(&owner, other_group).await.last().unwrap(),
    );
    owner.stop().await;
    owner.start_direct(&[&old, &replacement], true).await;
    raw(&replacement, &owner, copy.clone()).await;
    received(&owner, "replacement_key", 1).await;
    assert!(
        owner
            .node()
            .state
            .group_exchange_contact(other_group, replacement.id)
            .is_ok()
    );

    let secure = Inner::from_payload(Uuid::new_v4(), &copy)
        .unwrap()
        .to_bytes()
        .unwrap();
    let (_, header, ciphertext) = ratchet::start_session(
        &replacement.node().state.identity,
        owner.key,
        None,
        *random_secret(),
        *random_secret(),
    )
    .unwrap()
    .encrypt(&secure)
    .unwrap();
    raw(&replacement, &owner, Payload::secure(&header, &ciphertext)).await;
    received(&owner, "replacement_key", 2).await;
    assert_eq!(owner.node().status()["blocked_dropped"], 0);

    let id = raw(&replacement, &owner, ordinary).await;
    timeout(Duration::from_secs(8), async {
        while !owner
            .node()
            .state
            .group_network
            .knows_receipt(replacement.id, id)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_review_restart_batches_retries_and_cached_receipts() {
    let (mut a, b, group) = converged_pair().await;
    let wire = events(&a, group).await.pop().unwrap();
    let unreadable = create(&a).await;
    let bad_path = storage::state_path(&a.node().state.control_socket, ".groups")
        .unwrap()
        .join(format!("{unreadable}.json"));

    a.stop().await;
    fs::write(bad_path, b"broken group file").unwrap();
    start(&mut a, &[&b], false).await;
    let retry = a
        .node()
        .state
        .queue_group(b.id, batch(group, &wire))
        .await
        .unwrap();
    a.stop().await;
    start(&mut a, &[&b], true).await;
    assert_eq!(
        a.node().status()["group_state"]["keys"]["groups_checked"],
        1
    );
    timeout(Duration::from_secs(8), async {
        while !a
            .events_named("delivery_confirmed")
            .iter()
            .any(|row| row["details"]["message_id"] == json!(retry))
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let id = b
        .node()
        .state
        .queue_group(a.id, batch(group, &wire))
        .await
        .unwrap();
    timeout(Duration::from_secs(8), async {
        while !b
            .events_named("delivery_confirmed")
            .iter()
            .any(|row| row["details"]["message_id"] == json!(id))
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    a.stop().await;
    start(&mut a, &[&b], true).await;
    assert!(a.node().state.group_network.knows_receipt(b.id, id));
    // The first receipt already confirmed the outbox row. The duplicate receipt is visible
    // to the sender as an ignored receipt for this exact ID.
    raw(&b, &a, Payload::ReceiptRequest { message_id: id }).await;
    timeout(Duration::from_secs(8), async {
        while !b
            .events_named("ignored_receipt")
            .iter()
            .any(|row| row["details"]["message_id"] == json!(id))
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn group_network_review_scoped_redelivery_is_refused_explicitly() {
    use pathweft_core::{ScopedGroup, ScopedGroupKind};

    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false).await;
    start(&mut b, &[&a], false).await;
    let group = create(&a).await;
    let identity = &a.node().state.identity;
    let scoped =
        ScopedGroup::sign(identity, b.key, group, ScopedGroupKind::Capability, &[]).unwrap();
    let original = identity.seal(b.key, Payload::ScopedGroup(scoped)).unwrap();
    let wrapper = identity
        .seal(b.key, Payload::Redelivery { packet: original })
        .unwrap();
    let error = b.node().state.received(wrapper).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "scoped group exchange requires a checked direct link"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_add_and_remove_publish_to_eligible_members() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], true).await;
    start(&mut b, &[&a], true).await;
    start(&mut c, &[&a], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    wait_log(&b, group, &events(&a, group).await).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let removed = events(&a, group).await;
    wait_log(&b, group, &removed).await;
    timeout(Duration::from_secs(8), async {
        while group_delivered(&a) < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    seed(&a, &c, group).await;
    add(&a, &c, group).await;
    wait_log(&c, group, &events(&a, group).await).await;
    assert_eq!(events(&b, group).await, removed);
    // The add and the removal. Since E-70 a summary B sent before it learnt of its removal is
    // answered with the removal once more (and nothing later: B's log is as at its removal).
    assert!(
        a.events_named("queued")
            .iter()
            .filter(|row| row["details"]["kind"] == "group_log"
                && row["details"]["recipient"] == json!(b.id))
            .count()
            >= 2
    );
    assert!(!b.events_named("member_removed").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_concurrent_removals_converge_on_reconnect() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], false).await;
    start(&mut b, &[&a], false).await;
    let group = create(&a).await;
    add(&a, &b, group).await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    seed(&a, &b, group).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    request(
        &b,
        Request::GroupRemove {
            group,
            member: a.id,
        },
    )
    .await;
    a.stop().await;
    b.stop().await;
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a], true).await;
    timeout(Duration::from_secs(8), async {
        loop {
            let a_log = events(&a, group).await;
            if a_log.len() == 5 && a_log == events(&b, group).await {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(!a.events_named("conflict").is_empty() || !b.events_named("conflict").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_refuses_unrelated_blocked_and_unknown_groups() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], true).await;
    start(&mut b, &[&a, &c], true).await;
    start(&mut c, &[&a, &b], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    let known = events(&a, group).await;
    wait_log(&b, group, &known).await;
    let unknown_group = create(&c).await;
    let unknown_wire = events(&c, unknown_group).await.pop().unwrap();
    let strangers = raw(&c, &b, batch(group, &known[1])).await;
    received(&b, "non_member", 1).await;
    let unknown = raw(&c, &b, batch(unknown_group, &unknown_wire)).await;
    received(&b, "unknown_group", 1).await;
    b.node().state.contact_block(a.id).await.unwrap();
    let blocked = raw(&a, &b, batch(group, &known[1])).await;
    received(&b, "blocked", 1).await;
    // A receipt is remembered before it is sent, and the drop is counted before this point, so the
    // receiver's own record is the reliable evidence. A sender-side wait could pass before a late
    // receipt arrived and prove nothing.
    for (sender, id) in [(&c, strangers), (&c, unknown), (&a, blocked)] {
        assert!(!b.node().state.group_network.knows_receipt(sender.id, id));
    }
    let unknown = storage::state_path(&b.node().state.control_socket, ".groups")
        .unwrap()
        .join(format!("{unknown_group}.json"));
    assert!(!unknown.exists());
    assert_eq!(events(&b, group).await, known);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_rate_limits_and_malformed_penalty() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    let root = events(&a, group).await.pop().unwrap();
    // The transport is valid, but one byte cannot decode as a signed event.
    let malformed = Payload::GroupEvents {
        group_id: group,
        events: vec!["AA".into()],
    };
    for _ in 0..20 {
        raw(&a, &b, malformed.clone()).await;
    }
    received(&b, "too_short", 20).await;
    let rejected = raw(&a, &b, batch(group, &root)).await;
    received(&b, "contact_ignored", 1).await;
    assert!(!b.node().state.group_network.knows_receipt(a.id, rejected));
    // E-65: that refusal lasts, so a forward-secret copy uses up its key as before.
    assert_eq!(
        direct(&a, &b, batch(group, &root)).await,
        Taken::Done(false)
    );
    received(&b, "contact_ignored", 2).await;

    let other = create(&a).await;
    seed(&a, &b, other).await;
    let root = events(&a, other).await.pop().unwrap();
    // The initial manual copy counts as one packet from this peer. E-32 (D-51): the test took
    // 3.3 to 10.4 s even on an idle office-linux and fails more often under load, so the
    // scheduling wait is 30 s. The rate row holds for an hour, so the awaited result is
    // unchanged.
    let mut batches = 1u64;
    timeout(Duration::from_secs(30), async {
        for _ in 0..63 {
            let id = raw(&a, &b, batch(other, &root)).await;
            while !b.node().state.group_network.knows_receipt(a.id, id) {
                sleep(Duration::from_millis(20)).await;
            }
            batches += 1;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {batches} of 64 saved batches: {}",
            b.node().status()
        )
    });
    let refused = raw(&a, &b, batch(other, &root)).await;
    received(&b, "rate_limit", 1).await;
    assert!(!b.node().state.group_network.knows_receipt(a.id, refused));
    // E-65: an hourly refusal is for now, so a forward-secret copy must keep its key.
    assert_eq!(direct(&a, &b, batch(other, &root)).await, Taken::Later);
    // The group file's own count refuses as well, also once the count in memory is gone, as
    // after a restart of the node.
    b.node()
        .state
        .groups
        .use_up_event_allowance(other, a.id, false);
    assert_eq!(direct(&a, &b, batch(other, &root)).await, Taken::Later);
    received(&b, "rate_limit", 3).await;
}

/// `payload` from `sender` handed straight to the recipient's receive path, as a direct copy.
async fn direct(sender: &Peer, recipient: &Peer, payload: Payload) -> Taken {
    let packet = sender
        .node()
        .state
        .identity
        .seal(recipient.key, payload.clone())
        .unwrap();
    recipient
        .node()
        .state
        .receive_group(sender.id, &packet, packet.id, payload, true)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_full_outbox_and_offline_log_repaired_after_restart() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    let before = events(&a, group).await;
    wait_log(&b, group, &before).await;
    timeout(Duration::from_secs(8), async {
        while group_delivered(&a) == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    b.stop().await;

    let filler = Identity::generate().unwrap();
    let state = &a.node().state;
    let mut filled = Vec::new();
    {
        let mut outbox = state.outbox.lock().unwrap();
        let now = outbox::now_ms().unwrap();
        // Fill even the slot that held the first group's terminal record.
        for row in outbox.list()["entries"].as_array().unwrap() {
            let id = serde_json::from_value(row["message_id"].clone()).unwrap();
            outbox.forget(id).unwrap();
        }
        for _ in 0..outbox::CAPACITY {
            let packet = state
                .identity
                .seal(
                    filler.public_key(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "filler".into(),
                    },
                )
                .unwrap();
            filled.push(packet.id);
            outbox.enqueue(packet, outbox::MAX_TTL_MS, now).unwrap();
        }
    }
    for _ in 0..7 {
        request(
            &a,
            Request::GroupPromote {
                group,
                member: b.id,
            },
        )
        .await;
        request(
            &a,
            Request::GroupDemote {
                group,
                member: b.id,
            },
        )
        .await;
    }
    assert_eq!(
        a.node().status()["group_network"]["dropped"]["publish_skipped"],
        14
    );
    let expected = events(&a, group).await;
    start(&mut b, &[&a], true).await;
    // Free the slots before the summary arrives: a summary that finds the outbox full is held and
    // answered only after the ten-second spacing.
    {
        let mut outbox = a.node().state.outbox.lock().unwrap();
        for id in filled {
            outbox.cancel(id).unwrap();
            outbox.forget(id).unwrap();
        }
    }
    have(&b, &a, group).await;
    // Observe the first answer before restarting the receiver during a multi-answer exchange.
    timeout(Duration::from_secs(8), async {
        loop {
            let count = events(&b, group).await.len();
            if count > before.len() {
                assert!(count < expected.len());
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    b.stop().await;
    start(&mut b, &[&a], true).await;
    have(&b, &a, group).await;
    wait_log(&b, group, &expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_forward_secret_publish_establishes_session_and_exchanges_summaries() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    wait_counter(a.node(), "hello_received", 1).await;
    wait_counter(b.node(), "hello_received", 1).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    // While b is down the copy stays queued, so its sealed inner payload can be read. A finished
    // group copy leaves the outbox on its own.
    b.stop().await;
    add(&a, &b, group).await;
    let queued = a
        .events_named("queued")
        .into_iter()
        .find(|row| row["details"]["kind"] == "group_log")
        .unwrap();
    let id = serde_json::from_value(queued["details"]["message_id"].clone()).unwrap();
    {
        let state = &a.node().state;
        assert!(matches!(
            state
                .outbox
                .lock()
                .unwrap()
                .read_inner(id, &state.identity)
                .unwrap(),
            Some(Payload::GroupEvents { .. })
        ));
    }
    b.start_direct(&[&a], true).await;
    wait_log(&b, group, &events(&a, group).await).await;
    timeout(Duration::from_secs(8), async {
        loop {
            let (status_a, status_b) = (a.node().status(), b.node().status());
            // A summary went both ways once the session was established: it is what proves the
            // session carried more than the first copy.
            if group_delivered(&a) == 1
                && status_a["group_network"]["sent"].as_u64().unwrap() >= 2
                && status_a["group_network"]["summaries_received"]
                    .as_u64()
                    .unwrap()
                    >= 1
                && status_b["group_network"]["summaries_sent"]
                    .as_u64()
                    .unwrap()
                    >= 1
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no summary exchange: a {} b {}",
            a.node().status()["group_network"],
            b.node().status()["group_network"]
        )
    });
    assert!(b.node().status()["session_acks_received"].as_u64().unwrap() <= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_startup_after_idle_announces_held_group() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    wait_log(&b, group, &events(&a, group).await).await;
    let path = storage::state_path(&b.node().state.control_socket, ".groups")
        .unwrap()
        .join(format!("{group}.json"));
    b.stop().await;
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();
    start(&mut b, &[&a], true).await;
    timeout(Duration::from_secs(8), async {
        while b.node().status()["group_network"]["sent"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

fn crafted_summary(group: NodeId, digest: u8) -> Payload {
    // Claims a log of one event (the create event) that differs from any real one, so a member
    // answers with everything after the create event.
    Payload::GroupHave {
        group_id: group,
        tips: vec![group],
        count: 1,
        digest: [digest; 32],
        version_hint: 1,
        after: [0; 32],
    }
}

async fn raw_hops(sender: &Peer, recipient: &Peer, payload: Payload, hops: u8) -> Uuid {
    let mut packet = sender
        .node()
        .state
        .identity
        .seal(recipient.key, payload)
        .unwrap();
    packet.remaining_hops = hops;
    send_packet(recipient, &packet).await;
    packet.id
}

async fn send_packet(recipient: &Peer, packet: &Envelope) {
    let mut connection = test_protected_connect(recipient.addr).await;
    test_send_json(&mut connection, packet).await;
}

fn group_entries(peer: &Peer, to: NodeId) -> Vec<Uuid> {
    peer.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "group_log" && row["recipient"] == json!(to))
        .map(|row| serde_json::from_value(row["message_id"].clone()).unwrap())
        .collect()
}

fn group_queued_events(peer: &Peer) -> usize {
    peer.events_named("queued")
        .iter()
        .filter(|row| row["details"]["kind"] == "group_log")
        .count()
}

/// Cancel the oldest `count` group copies for `to` and let the sweep give their slots back.
fn free_group_copies(peer: &Peer, to: NodeId, count: usize) {
    let mut outbox = peer.node().state.outbox.lock().unwrap();
    for id in group_entries_locked(&outbox, to).into_iter().take(count) {
        outbox.cancel(id).unwrap();
    }
    outbox
        .sweep_group_entries(outbox::now_ms().unwrap())
        .unwrap();
}

fn group_entries_locked(outbox: &Outbox, to: NodeId) -> Vec<Uuid> {
    outbox.list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "group_log" && row["recipient"] == json!(to))
        .map(|row| serde_json::from_value(row["message_id"].clone()).unwrap())
        .collect()
}

async fn converged_pair() -> (Peer, Peer, NodeId) {
    converged_pair_with_summaries(false).await
}

/// A converged pair whose background membership summaries are held from the start, so a test
/// that counts group-log resolutions observes only its own operations.
async fn converged_pair_without_summaries() -> (Peer, Peer, NodeId) {
    converged_pair_with_summaries(true).await
}

async fn converged_pair_with_summaries(hold_summaries: bool) -> (Peer, Peer, NodeId) {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true).await;
    start(&mut b, &[&a], true).await;
    if hold_summaries {
        a.node().state.group_network.hold_announces_test(true);
        b.node().state.group_network.hold_announces_test(true);
    }
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    wait_log(&b, group, &events(&a, group).await).await;
    timeout(Duration::from_secs(8), async {
        while group_delivered(&a) == 0 || !group_entries(&a, b.id).is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    (a, b, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_repeated_summaries_cannot_fill_the_outbox() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    let state = &a.node().state;
    let first = crafted_summary(group, 1);
    state
        .answer_group(b.id, group, first.clone())
        .await
        .unwrap();
    let after_first = group_entries(&a, b.id).len();
    assert_eq!(after_first, 2, "the promotion copy and one answer batch");
    // The same summary again changes nothing: the answer was already queued.
    state.answer_group(b.id, group, first).await.unwrap();
    assert_eq!(group_entries(&a, b.id).len(), after_first);
    assert_eq!(
        a.node().status()["group_network"]["dropped"]["repeat_summary"],
        1
    );
    // A new summary every time still cannot pass the live limit for one peer or use the reserve.
    for digest in 2..40 {
        state
            .answer_group(b.id, group, crafted_summary(group, digest))
            .await
            .unwrap();
        assert!(group_entries(&a, b.id).len() <= outbox::GROUP_LIVE_PER_PEER);
    }
    assert_eq!(group_entries(&a, b.id).len(), outbox::GROUP_LIVE_PER_PEER);
    assert!(state.outbox.lock().unwrap().free_slots() >= GROUP_RESERVE_SLOTS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_large_publish_leaves_the_reserve_free_for_the_owner() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b], true).await;
    let group = create(&a).await;
    let wire = events(&a, group).await.pop().unwrap();
    let state = &a.node().state;
    let members: Vec<_> = (0..outbox::CAPACITY + 6)
        .map(|_| Identity::generate().unwrap())
        .collect();
    for member in &members {
        state
            .contacts
            .write()
            .unwrap()
            .insert(member.id(), member.public_key());
    }
    let recipients: Vec<NodeId> = members.iter().map(Identity::id).collect();
    state
        .publish_group(
            json!({"recipients":recipients, "payload":batch(group, &wire),
            "events":["00".repeat(32)]}),
        )
        .await;
    let group_copies = {
        let outbox = state.outbox.lock().unwrap();
        outbox.list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "group_log")
            .count()
    };
    let allowed = outbox::CAPACITY - GROUP_RESERVE_SLOTS;
    assert_eq!(group_copies, allowed);
    assert_eq!(
        a.node().status()["group_network"]["dropped"]["publish_skipped"],
        recipients.len() - allowed
    );
    // The owner's own messages still fit in every slot the group copies left free.
    let filler = Identity::generate().unwrap();
    let mut outbox = state.outbox.lock().unwrap();
    assert_eq!(outbox.free_slots(), GROUP_RESERVE_SLOTS);
    for _ in 0..GROUP_RESERVE_SLOTS {
        let packet = state
            .identity
            .seal(
                filler.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "mine".into(),
                },
            )
            .unwrap();
        outbox
            .enqueue(packet, outbox::MAX_TTL_MS, outbox::now_ms().unwrap())
            .unwrap();
    }
    assert_eq!(outbox.free_slots(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_partly_queued_answer_is_not_queued_twice() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    for _ in 0..7 {
        for operation in [true, false] {
            let request_body = if operation {
                Request::GroupPromote {
                    group,
                    member: b.id,
                }
            } else {
                Request::GroupDemote {
                    group,
                    member: b.id,
                }
            };
            request(&a, request_body).await;
        }
    }
    let state = &a.node().state;
    assert_eq!(group_entries(&a, b.id).len(), outbox::GROUP_LIVE_PER_PEER);
    let summary = crafted_summary(group, 1);
    // Room for two of the four batches: two are queued, the third fails.
    free_group_copies(&a, b.id, 2);
    state
        .answer_group(b.id, group, summary.clone())
        .await
        .unwrap();
    assert_eq!(group_entries(&a, b.id).len(), outbox::GROUP_LIVE_PER_PEER);
    assert_eq!(
        state.group_network.queued_count(b.id, group),
        2 * pathweft_core::MAX_GROUP_EVENTS
    );
    assert!(!state.group_network.answered(b.id, group));
    assert!(state.group_network.pending_summary(b.id, group));
    // Room for two more. Only the six events not yet queued remain, so the answer completes.
    // Queuing all twelve again would need four slots and fail.
    free_group_copies(&a, b.id, 2);
    state.answer_group(b.id, group, summary).await.unwrap();
    assert!(state.group_network.answered(b.id, group));
    assert_eq!(state.group_network.queued_count(b.id, group), 0);
    assert_eq!(group_entries(&a, b.id).len(), outbox::GROUP_LIVE_PER_PEER);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_summary_inside_the_spacing_is_held_not_answered() {
    let (a, b, group) = converged_pair().await;
    let state = &a.node().state;
    let queued = group_queued_events(&a);
    raw(&b, &a, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(8), async {
        while group_queued_events(&a) == queued {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let received = a.node().status()["group_network"]["summaries_received"]
        .as_u64()
        .unwrap();
    raw(&b, &a, crafted_summary(group, 2)).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["summaries_received"]
            .as_u64()
            .unwrap()
            == received
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(300)).await;
    // The second summary waits for the spacing to pass: one answer so far.
    assert_eq!(group_queued_events(&a), queued + 1);
    assert!(state.group_network.pending_summary(b.id, group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_non_member_flood_does_not_resolve_the_log() {
    let (mut a, mut b, group) = converged_pair().await;
    let mut c = Peer::new("c");
    // c is pinned by b but is not a member.
    b.stop().await;
    start(&mut b, &[&a, &c], true).await;
    start(&mut c, &[&b], true).await;
    let known = events(&a, group).await;
    // One operation after the restart puts the group in the in-memory membership cache.
    seed(&a, &b, group).await;
    a.stop().await;
    sleep(Duration::from_millis(500)).await;
    let before = b.node().state.groups.resolve_count();
    for _ in 0..20 {
        raw(&c, &b, batch(group, &known[1])).await;
        raw(&c, &b, crafted_summary(group, 5)).await;
    }
    received(&b, "non_member", 40).await;
    assert_eq!(b.node().state.groups.resolve_count(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_summaries_have_their_own_intake_allowance() {
    let (a, b, group) = converged_pair().await;
    for _ in 0..70 {
        have(&a, &b, group).await;
    }
    received(&b, "rate_limit", 1).await;
    // The summaries used up their own allowance only: a batch of events from the same sender
    // still gets through, and is receipted.
    let known = events(&a, group).await;
    let id = raw(&a, &b, batch(group, &known[1])).await;
    timeout(Duration::from_secs(8), async {
        while !b.node().state.group_network.knows_receipt(a.id, id) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        b.node().status()["group_network"]["dropped"]["rate_limit"]
            .as_u64()
            .unwrap()
            .min(1),
        1
    );
}

/// E-70 (D-65): a removed member's summary is answered only from its removal and what that cites,
/// so a member who asks before it learnt of its removal gets it. This node never sends it its own
/// summary, whose tips can name events written after the removal (`group_removal_notice.rs` shows
/// that nothing later arrives).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_removed_member_gets_only_its_removal_from_a_summary() {
    let (a, b, group) = converged_pair().await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    timeout(Duration::from_secs(8), async {
        while group_delivered(&a) < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let to_b = || {
        a.events_named("queued")
            .iter()
            .filter(|row| {
                row["details"]["kind"] == "group_log" && row["details"]["recipient"] == json!(b.id)
            })
            .count()
    };
    let queued = to_b();
    let status = a.node().status()["group_network"].clone();
    // Hold A's outbox so the answer's copies can be inspected while they wait.
    let release = a.pause_outbox_worker().await;
    // B claims to hold only the create event.
    raw(&b, &a, crafted_summary(group, 3)).await;
    timeout(Duration::from_secs(8), async {
        while to_b() == queued {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A never answered B's summary");
    // The answer is B's add and B's removal: the whole history up to the removal.
    let answer = a
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::NetworkHave {
                sender: b.id,
                summary: crafted_summary(group, 3),
                answer: true,
            },
        )
        .await
        .unwrap();
    let after_create: Vec<String> = events(&a, group).await[1..]
        .iter()
        .map(|wire| URL_SAFE_NO_PAD.encode(hex::decode(wire).unwrap()))
        .collect();
    assert_eq!(answer["events"], json!(after_create), "{answer}");
    assert!(answer["have"].is_null(), "{answer}");
    sleep(Duration::from_millis(300)).await;
    let after = a.node().status()["group_network"].clone();
    assert_eq!(after["summaries_sent"], status["summaries_sent"]);
    // The history and the removal are separate copies: the removal notice can be cancelled
    // without losing the history the removed member needs to check it.
    assert_eq!(to_b(), queued + 2);
    let notices: Vec<Uuid> = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .removal_notices()
        .iter()
        .map(|entry| entry.packet.id)
        .collect();
    let copies: Vec<(Uuid, bool)> = a.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["kind"] == "group_log"
                && row["recipient"] == json!(b.id)
                && ["queued", "in_flight", "unconfirmed"].contains(&row["state"].as_str().unwrap())
        })
        .map(|row| {
            let id: Uuid = row["message_id"].as_str().unwrap().parse().unwrap();
            (id, notices.contains(&id))
        })
        .collect();
    let tail = &copies[copies.len() - 2..];
    assert!(!tail[0].1, "the history copy is a removal notice");
    assert!(tail[1].1, "the removal copy is not a removal notice");
    assert!(!a.node().state.group_network.pending_summary(b.id, group));
    release.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_refuses_non_direct_unpinned_and_blocked_secure_payloads() {
    // A packet that still had hops left is not accepted as a direct group message.
    let (a, b, group) = converged_pair_without_summaries().await;
    let wire = events(&a, group).await.pop().unwrap();
    let before = a.node().state.groups.resolve_count();
    let id = raw_hops(&b, &a, batch(group, &wire), 1).await;
    received(&a, "non_direct", 1).await;
    assert!(!a.node().state.group_network.knows_receipt(b.id, id));
    assert_eq!(a.node().state.groups.resolve_count(), before);

    // A sender that is not pinned (possible only if the contact went away during receipt): the
    // wire path stops earlier, so this calls the group receive step directly.
    let stranger = Identity::generate().unwrap();
    let packet = stranger.seal(a.key, batch(group, &wire)).unwrap();
    let accepted = a
        .node()
        .state
        .receive_group(stranger.id(), &packet, packet.id, batch(group, &wire), true)
        .await
        .unwrap();
    assert_eq!(accepted, Taken::Done(false));
    assert_eq!(
        a.node().status()["group_network"]["dropped"]["not_pinned"],
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_blocked_contact_gets_no_secure_group_payload_in() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    wait_counter(a.node(), "hello_received", 1).await;
    wait_counter(b.node(), "hello_received", 1).await;
    b.node().state.contact_block(a.id).await.unwrap();
    let group = create(&a).await;
    add(&a, &b, group).await;
    wait_counter(b.node(), "blocked_dropped", 1).await;
    let queued = a
        .events_named("queued")
        .into_iter()
        .find(|row| row["details"]["kind"] == "group_log")
        .unwrap();
    let id = serde_json::from_value(queued["details"]["message_id"].clone()).unwrap();
    {
        // The copy went out as a sealed `Secure` message, which is what this test is about.
        let state = &a.node().state;
        assert!(matches!(
            state
                .outbox
                .lock()
                .unwrap()
                .read_inner(id, &state.identity)
                .unwrap(),
            Some(Payload::GroupEvents { .. })
        ));
    }
    let path = storage::state_path(&b.node().state.control_socket, ".groups")
        .unwrap()
        .join(format!("{group}.json"));
    assert!(!path.exists());
    assert_eq!(group_delivered(&a), 0);
    assert_eq!(b.node().status()["group_network"]["received"], 0);
    assert!(!b.node().state.group_network.knows_receipt(a.id, id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_redelivered_copy_is_taken_in_once() {
    let (a, b, group) = converged_pair().await;
    let wire = events(&a, group).await.pop().unwrap();
    let identity = &a.node().state.identity;
    let original = identity.seal(b.key, batch(group, &wire)).unwrap();
    let wrapper = || {
        let mut wrapper = identity
            .seal(
                b.key,
                Payload::Redelivery {
                    packet: original.clone(),
                },
            )
            .unwrap();
        wrapper.remaining_hops = 0;
        wrapper
    };
    let received = |peer: &Peer| {
        peer.node().status()["group_network"]["received"]
            .as_u64()
            .unwrap()
    };
    let base = received(&b);
    send_direct_packet(&a, &b, &wrapper()).await;
    timeout(Duration::from_secs(8), async {
        while !b
            .node()
            .state
            .group_network
            .knows_receipt(a.id, original.id)
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let resolved = b.node().state.groups.resolve_count();
    send_direct_packet(&a, &b, &wrapper()).await;
    timeout(Duration::from_secs(8), async {
        while received(&b) < base + 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(b.node().state.groups.resolve_count(), resolved);
}

/// A control path whose folder does not exist (a bare relative name) must still open a node: the
/// receipt cache is created on the first write, not on open. Without this, every node built that
/// way failed to start (protected-link and receipt tests).
#[test]
fn receipt_cache_opens_without_a_state_folder() {
    let id = Identity::generate().unwrap().id();
    super::super::groupnet::Network::open(Path::new("no-such-folder-v.sock"), id, false).unwrap();
    assert!(!Path::new("no-such-folder-v.sock.group-receipts").exists());
}

#[tokio::test]
async fn receipt_cache_survives_restart_is_private_versioned_and_fair() {
    use super::super::groupnet::Network;
    use std::os::unix::fs::PermissionsExt;
    let directory =
        TestDirectory(std::env::temp_dir().join(format!("pw-receipts-{}", Uuid::new_v4())));
    let control = directory.0.join("node.sock");
    let id = Identity::generate().unwrap().id();
    let (peer, other) = (
        Identity::generate().unwrap().id(),
        Identity::generate().unwrap().id(),
    );
    let (envelope, message) = (Uuid::new_v4(), Uuid::new_v4());
    let network = Network::open(&control, id, false).unwrap();
    network
        .remember_receipt(peer, envelope, message)
        .await
        .unwrap();
    // Saved before it returns: a second open sees it.
    let reopened = Network::open(&control, id, false).unwrap();
    assert_eq!(reopened.receipt_for_envelope(peer, envelope), Some(message));
    assert!(reopened.knows_receipt(peer, message));
    let path = storage::state_path(&control, ".group-receipts").unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], storage::version::GROUP_RECEIPTS);

    // An unknown version, an unknown field and another owner's file are refused.
    let original = fs::read(&path).unwrap();
    for change in [
        |d: &mut Value| d["version"] = json!(99),
        |d: &mut Value| d["extra"] = json!(1),
        |d: &mut Value| d["owner"] = json!(Identity::generate().unwrap().id()),
    ] {
        let mut edited = saved.clone();
        change(&mut edited);
        fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Network::open(&control, id, false).is_err());
    }
    fs::write(&path, original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    // One peer filling the whole cache replaces its own entries and keeps the other peer's.
    let network = Network::open(&control, id, false).unwrap();
    let kept = (Uuid::new_v4(), Uuid::new_v4());
    network
        .remember_receipt(other, kept.0, kept.1)
        .await
        .unwrap();
    for _ in 0..pathweft_core::SEEN_CAPACITY + 8 {
        network
            .remember_receipt(peer, Uuid::new_v4(), Uuid::new_v4())
            .await
            .unwrap();
    }
    assert_eq!(network.receipt_for_envelope(other, kept.0), Some(kept.1));
    assert_eq!(network.receipt_count(), pathweft_core::SEEN_CAPACITY);
    // The first entry of the flooding peer was the one to go.
    assert_eq!(network.receipt_for_envelope(peer, envelope), None);
    let reopened = Network::open(&control, id, false).unwrap();
    assert_eq!(reopened.receipt_count(), pathweft_core::SEEN_CAPACITY);
    assert_eq!(reopened.receipt_for_envelope(other, kept.0), Some(kept.1));
}

fn fake_id(byte: u8) -> NodeId {
    hex::encode([byte; 32]).parse().unwrap()
}

fn latest_event_id(wire: &str) -> [u8; 32] {
    Event::decode(&hex::decode(wire).unwrap()).unwrap().id()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_full_of_group_copies_still_has_room_for_a_hello() {
    let mut a = Peer::new("a");
    a.start_direct(&[], true).await;
    let group = create(&a).await;
    let wire = events(&a, group).await.pop().unwrap();
    let state = &a.node().state;
    let members: Vec<_> = (0..outbox::CAPACITY + 6)
        .map(|_| Identity::generate().unwrap())
        .collect();
    for member in &members {
        state
            .contacts
            .write()
            .unwrap()
            .insert(member.id(), member.public_key());
    }
    let recipients: Vec<NodeId> = members.iter().map(Identity::id).collect();
    state
        .publish_group(
            json!({"recipients":recipients, "payload":batch(group, &wire),
            "events":["00".repeat(32)]}),
        )
        .await;
    // The copies are at their limit: the last slots stay free for hellos and for the owner.
    let now = outbox::now_ms().unwrap();
    assert_eq!(
        state.outbox.lock().unwrap().free_slots(),
        GROUP_RESERVE_SLOTS
    );
    // The hello driver blocks when `HELLO_RESERVE_SLOTS` or fewer slots are free.
    state
        .hello_pass(now, std::time::Instant::now())
        .await
        .unwrap();
    let hellos = state
        .outbox
        .lock()
        .unwrap()
        .hello_entries(now)
        .iter()
        .filter(|entry| entry.live)
        .count();
    assert!(
        hellos > 0,
        "no hello could be queued behind the group copies"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_block_that_lands_while_a_batch_waits_changes_nothing() {
    let (a, b, group) = converged_pair().await;
    let before = events(&b, group).await;
    let receipts = b.node().state.group_network.receipt_count();
    let delivered = group_delivered(&a);
    let state = &b.node().state;
    let received_before = b.node().status()["group_network"]["received"]
        .as_u64()
        .unwrap();
    // Hold b's lock for the group, so a's next change reaches b and waits there.
    let held = state.groups.hold_lock(group).await;
    let waits = state.groups.lock_wait_count();
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    timeout(Duration::from_secs(8), async {
        while b.node().status()["group_network"]["received"]
            .as_u64()
            .unwrap()
            == received_before
            || state.groups.lock_wait_count() == waits
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // The batch passed the contact check and waits for the lock. Now the owner blocks a.
    state.contact_block(a.id).await.unwrap();
    drop(held);
    received(&b, "blocked", 1).await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(events(&b, group).await, before);
    assert_eq!(state.group_network.receipt_count(), receipts);
    assert_eq!(group_delivered(&a), delivered);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_batch_of_copies_already_held_asks_for_the_next_page() {
    let (a, b, group) = converged_pair().await;
    let known = events(&a, group).await;
    let last = latest_event_id(known.last().unwrap());
    let sent = a.node().status()["group_network"]["summaries_sent"]
        .as_u64()
        .unwrap();
    let wire = known.last().unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, batch(group, wire))
        .unwrap();
    // Every event is a duplicate, so the log does not change. The cursor still moves, and a
    // summary with it goes back to the sender.
    let accepted = a
        .node()
        .state
        .receive_group(b.id, &packet, packet.id, batch(group, wire), true)
        .await
        .unwrap();
    assert!(accepted.receipt());
    assert_eq!(
        a.node().state.group_network.exchange_cursor(b.id, group),
        last
    );
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["summaries_sent"]
            .as_u64()
            .unwrap()
            == sent
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

/// A receipt closes only the copy it names, sent to the peer who signed it. A receipt from
/// another contact for the same message ID, or from the right peer for another ID, closes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_receipt_closes_only_the_copy_it_names_for_the_peer_who_sent_it() {
    let (mut a, mut b, group) = converged_pair().await;
    let mut c = Peer::new("c");
    start(&mut c, &[&a], true).await;
    b.stop().await;
    a.stop().await;
    start(&mut a, &[&b, &c], true).await;
    let wire = events(&a, group).await.pop().unwrap();
    let state = &a.node().state;
    let (first, second) = (
        state.queue_group(b.id, batch(group, &wire)).await.unwrap(),
        state.queue_group(b.id, batch(group, &wire)).await.unwrap(),
    );
    assert_ne!(first, second);
    assert_eq!(group_entries(&a, b.id).len(), 2);
    let confirmed = |a: &Peer, id: Uuid| {
        a.events_named("delivery_confirmed")
            .iter()
            .any(|row| row["details"]["message_id"] == json!(id))
    };
    // c names b's copy. a is not fooled, however the receipt is worded.
    raw(&c, &a, Payload::Receipt { message_id: first }).await;
    // A receipt for a message ID nobody sent closes nothing either.
    raw(
        &c,
        &a,
        Payload::Receipt {
            message_id: Uuid::new_v4(),
        },
    )
    .await;
    sleep(Duration::from_millis(400)).await;
    assert!(!confirmed(&a, first) && !confirmed(&a, second));
    assert_eq!(group_entries(&a, b.id).len(), 2);
    // b comes back and answers for both copies: each closes, and only then.
    start(&mut b, &[&a], true).await;
    timeout(Duration::from_secs(12), async {
        while !(confirmed(&a, first) && confirmed(&a, second)) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // The receiver saved what it answered, for the peer who asked: after a restart it still
    // knows both copies, and knows nothing for the contact who only claimed one.
    b.stop().await;
    start(&mut b, &[&a], true).await;
    let network = &b.node().state.group_network;
    assert!(network.knows_receipt(a.id, first) && network.knows_receipt(a.id, second));
    assert!(!network.knows_receipt(c.id, first));
}

/// D-26: the page walk starts again from the front when a new session with that peer begins,
/// and a session with another peer leaves it alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_the_summary_cursor_starts_again_on_a_new_session() {
    let (a, b, group) = converged_pair().await;
    let known = events(&a, group).await;
    let last = latest_event_id(known.last().unwrap());
    let wire = known.last().unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, batch(group, wire))
        .unwrap();
    // Slow the answers down so nothing else moves the cursor between the two checks.
    a.node().state.group_network.set_interval_ms(60_000);
    assert!(
        a.node()
            .state
            .receive_group(b.id, &packet, packet.id, batch(group, wire), true)
            .await
            .unwrap()
            .receipt()
    );
    let network = &a.node().state.group_network;
    assert_eq!(network.exchange_cursor(b.id, group), last);
    // Another peer's new session does not touch it.
    network.session_established(Identity::generate().unwrap().id());
    assert_eq!(network.exchange_cursor(b.id, group), last);
    // A new session with b does.
    network.session_established(b.id);
    assert_eq!(network.exchange_cursor(b.id, group), [0; 32]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_unchanged_summary_is_not_answered_again_after_the_spacing() {
    let (a, b, group) = converged_pair().await;
    let state = &a.node().state;
    state.group_network.set_interval_ms(150);
    let queued = group_queued_events(&a);
    raw(&b, &a, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(8), async {
        while group_queued_events(&a) == queued {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // Let the spacing pass and the worker drop its idle row for this peer and group.
    timeout(Duration::from_secs(8), async {
        while state.group_network.has_exchange(b.id, group) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state.group_network.completed_len(b.id, group), 1);
    let received = a.node().status()["group_network"]["summaries_received"]
        .as_u64()
        .unwrap();
    raw(&b, &a, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["summaries_received"]
            .as_u64()
            .unwrap()
            == received
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    received_reason(&a, "repeat_summary", 1).await;
    assert_eq!(group_queued_events(&a), queued + 1);
    // A change of the log clears the record: the same summary is answered again.
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    let queued = group_queued_events(&a);
    raw(&b, &a, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(8), async {
        while group_queued_events(&a) <= queued {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

async fn received_reason(peer: &Peer, reason: &str, count: u64) {
    received(peer, reason, count).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_replayed_plain_summary_is_dropped() {
    let (a, b, group) = converged_pair().await;
    timeout(Duration::from_secs(5), async {
        loop {
            if a.node().state.group_network.exchanges_idle()
                && b.node().state.group_network.exchanges_idle()
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(80)).await;
    let mut packet = b
        .node()
        .state
        .identity
        .seal(a.key, crafted_summary(group, 9))
        .unwrap();
    packet.remaining_hops = 0;
    let base = a.node().status()["group_network"]["summaries_received"]
        .as_u64()
        .unwrap();
    send_direct_packet(&b, &a, &packet).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["summaries_received"]
            .as_u64()
            .unwrap()
            == base
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let duplicates = a.node().status()["duplicates"].as_u64().unwrap();
    send_direct_packet(&b, &a, &packet).await;
    timeout(Duration::from_secs(8), async {
        while a.node().status()["duplicates"].as_u64().unwrap() == duplicates {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        a.node().status()["group_network"]["summaries_received"],
        base + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_cancelled_copies_of_a_partial_answer_are_sent_again() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    for _ in 0..7 {
        for promote in [true, false] {
            let body = if promote {
                Request::GroupPromote {
                    group,
                    member: b.id,
                }
            } else {
                Request::GroupDemote {
                    group,
                    member: b.id,
                }
            };
            request(&a, body).await;
        }
    }
    let state = &a.node().state;
    let summary = crafted_summary(group, 1);
    // Room for two of the four batches: two are queued, the third fails.
    free_group_copies(&a, b.id, 2);
    state
        .answer_group(b.id, group, summary.clone())
        .await
        .unwrap();
    assert_eq!(
        state.group_network.queued_count(b.id, group),
        2 * pathweft_core::MAX_GROUP_EVENTS
    );
    // Those two copies are cancelled before the retry: their events are not on their way.
    {
        let mut outbox = state.outbox.lock().unwrap();
        let newest: Vec<Uuid> = group_entries_locked(&outbox, b.id)
            .into_iter()
            .rev()
            .take(2)
            .collect();
        for id in newest {
            outbox.cancel(id).unwrap();
        }
        outbox
            .sweep_group_entries(outbox::now_ms().unwrap())
            .unwrap();
    }
    state.answer_group(b.id, group, summary).await.unwrap();
    // The cancelled events were queued again (two batches fit), and the answer is still partial.
    assert_eq!(
        state.group_network.queued_count(b.id, group),
        2 * pathweft_core::MAX_GROUP_EVENTS
    );
    assert!(!state.group_network.answered(b.id, group));
    assert!(state.group_network.pending_summary(b.id, group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_unknown_group_ids_cost_no_lock_and_no_thread() {
    let (a, b, group) = converged_pair().await;
    let state = &a.node().state;
    // The first payload for the known group puts it in memory; the baseline follows.
    have(&b, &a, group).await;
    sleep(Duration::from_millis(300)).await;
    let (blocking, waits, dropped) = (
        state.groups.blocking_count(),
        state.groups.lock_wait_count(),
        a.node().status()["group_network"]["dropped"]["unknown_group"]
            .as_u64()
            .unwrap_or(0),
    );
    for index in 0..20_u8 {
        let unknown = fake_id(index + 1);
        raw(&b, &a, crafted_summary(unknown, 1)).await;
        raw(&b, &a, batch(unknown, &"00".repeat(40))).await;
    }
    received(&a, "unknown_group", dropped + 40).await;
    assert_eq!(state.groups.blocking_count(), blocking);
    assert_eq!(state.groups.lock_wait_count(), waits);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_group_index_survives_a_restart_and_follows_a_new_group() {
    let (a, mut b, group) = converged_pair().await;
    assert!(b.node().state.groups.knows_group(group));
    b.stop().await;
    start(&mut b, &[&a], true).await;
    // Read from the folder at start, before any payload for the group.
    assert!(b.node().state.groups.knows_group(group));
    let other = create(&b).await;
    assert!(b.node().state.groups.knows_group(other));
    assert!(!b.node().state.groups.knows_group(fake_id(9)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_refused_publication_is_sent_later_even_to_a_removed_peer() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    // Four live copies fill the limit for b: the removal that follows is refused.
    for _ in 0..2 {
        for promote in [true, false] {
            let body = if promote {
                Request::GroupPromote {
                    group,
                    member: b.id,
                }
            } else {
                Request::GroupDemote {
                    group,
                    member: b.id,
                }
            };
            request(&a, body).await;
        }
    }
    assert_eq!(group_entries(&a, b.id).len(), outbox::GROUP_LIVE_PER_PEER);
    let before_removal = events(&a, group).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    assert_eq!(
        a.node().status()["group_network"]["dropped"]["publish_skipped"],
        1
    );
    let state = &a.node().state;
    let owed = state
        .group_operation_raw(Some(group), Operation::Owed)
        .await
        .unwrap();
    assert_eq!(owed["peers"][b.id.to_string()].as_array().unwrap().len(), 1);
    let expected = events(&a, group).await;
    // b comes back and takes the four queued copies. Automatic catch-up may also bring the
    // removal; the owed copy must still be settled so the mark clears and b ends at the log.
    start(&mut b, &[&a], true).await;
    timeout(Duration::from_secs(24), async {
        while events(&b, group).await.len() < before_removal.len() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(24), async {
        while !group_entries(&a, b.id).is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    state.retry_owed().await;
    wait_log(&b, group, &expected).await;
    assert!(!b.events_named("member_removed").is_empty());
    let owed = state
        .group_operation_raw(Some(group), Operation::Owed)
        .await
        .unwrap();
    assert!(owed["peers"].as_object().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_change_saved_before_a_crash_is_sent_after_the_restart() {
    let (mut a, b, group) = converged_pair().await;
    // The change is saved, and the node stops before it sends it (no publication follows).
    a.node()
        .state
        .group_operation_raw(Some(group), Operation::Write(EventBody::Promote(b.id)))
        .await
        .unwrap();
    let expected = events(&a, group).await;
    assert_ne!(events(&b, group).await, expected);
    a.stop().await;
    start(&mut a, &[&b], true).await;
    wait_log(&b, group, &expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_replace_publishes_an_admin_bundle_in_one_copy() {
    let (a, b, group) = converged_pair().await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    wait_log(&b, group, &events(&a, group).await).await;
    let copies_before = a
        .events_named("queued")
        .into_iter()
        .filter(|row| row["details"]["kind"] == "group_log")
        .count();
    let new = Identity::generate().unwrap();
    let new_card = pathweft_core::ContactCard::new(new.public_key(), None)
        .unwrap()
        .to_string();
    let result = request(
        &a,
        Request::GroupReplace {
            group,
            old: b.id,
            new_card,
        },
    )
    .await;
    assert_eq!(result["events"].as_array().unwrap().len(), 3);
    wait_log(&b, group, &events(&a, group).await).await;
    let copies_after = a
        .events_named("queued")
        .into_iter()
        .filter(|row| row["details"]["kind"] == "group_log")
        .count();
    assert_eq!(copies_after, copies_before + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_only_current_members_are_announced_a_group() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c], true).await;
    start(&mut b, &[&a], true).await;
    start(&mut c, &[&a], true).await;
    let group = create(&a).await;
    seed(&a, &b, group).await;
    add(&a, &b, group).await;
    wait_log(&b, group, &events(&a, group).await).await;
    let state = &a.node().state;
    // The worker fills the membership memory (it is warm after the first operation as well).
    state.group_network.session_established(c.id);
    state.group_network.session_established(b.id);
    timeout(Duration::from_secs(8), async {
        while a.node().status()["group_network"]["summaries_sent"] == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        // E-32: print the state that decides whether the worker could announce, so a repeat
        // tells a busy machine from an announce that failed or was never woken.
        let last = |name: &str, limit: usize| {
            let events = a.events_named(name);
            events[events.len().saturating_sub(limit)..].to_vec()
        };
        let status = a.node().status();
        panic!(
            "A sent no group summary: group_network {} sessions {} outbox {}; \
             sessions_started {:?}, hellos {:?}, dropped {:?}, rejected {:?}, queued {:?}",
            status["group_network"],
            status["sessions"],
            status["outbox"],
            last("session_started", 4),
            last("hello_received", 4),
            last("dropped", 6),
            last("rejected", 6),
            last("queued", 6),
        );
    });
    sleep(Duration::from_millis(300)).await;
    // c is pinned but not a member: nothing was set up for it, and it got no summary.
    assert!(!state.group_network.has_exchange(c.id, group));
    assert_eq!(c.node().status()["group_network"]["summaries_received"], 0);
    assert!(state.groups.may_announce(group, a.id, b.id));
    assert!(!state.groups.may_announce(group, a.id, c.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_a_summary_for_a_non_member_does_not_read_the_log() {
    let (a, _b, group) = converged_pair().await;
    let stranger = Identity::generate().unwrap();
    let state = &a.node().state;
    // The first operation after the restart fills the memory; this one is it.
    seed_resolve(&a, group).await;
    let before = state.groups.resolve_count();
    for _ in 0..20 {
        let value = state
            .group_operation_raw(
                Some(group),
                Operation::Summary {
                    peer: stranger.id(),
                },
            )
            .await
            .unwrap();
        assert_eq!(value, json!({"drop":"non_member"}));
    }
    assert_eq!(state.groups.resolve_count(), before);
}

async fn seed_resolve(peer: &Peer, group: NodeId) {
    events(peer, group).await;
    peer.node()
        .state
        .group_operation_raw(Some(group), Operation::Show { start: 0 })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_unsent_control_message_gives_its_message_number_back() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    a.start_direct(&[&b], true).await;
    b.start_direct(&[&a], true).await;
    wait_counter(a.node(), "hello_received", 1).await;
    wait_counter(b.node(), "hello_received", 1).await;
    let group = create(&a).await;
    let state = &a.node().state;
    // One summary goes out while b is up, so a has a session with b.
    state
        .send_group_control(b.id, crafted_summary(group, 1))
        .await
        .unwrap();
    b.stop().await;
    let status = a.node().status();
    let (sent, rolled_back) = (
        status["secure_sent"].clone(),
        status["sends_rolled_back"].clone(),
    );
    // b is gone: nothing can be written. The message number is given back.
    assert!(
        state
            .send_group_control(b.id, crafted_summary(group, 2))
            .await
            .is_err()
    );
    let status = a.node().status();
    assert_eq!(status["secure_sent"], sent);
    assert_eq!(
        status["sends_rolled_back"].as_u64().unwrap(),
        rolled_back.as_u64().unwrap() + 1
    );
    // The same goes for a receipt that could not be sent.
    let record = {
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(b.id).await.unwrap();
        sessions.active_summary_locked(&guard).unwrap().unwrap().id
    };
    state
        .group_receipt(b.key, Uuid::new_v4(), Some(record), None)
        .await
        .unwrap();
    let status = a.node().status();
    assert_eq!(status["secure_sent"], sent);
    assert_eq!(
        status["sends_rolled_back"].as_u64().unwrap(),
        rolled_back.as_u64().unwrap() + 2
    );
}

#[test]
fn group_batch_too_large_for_the_redelivery_wrapper_is_sent_again_as_it_is() {
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let packet = |ciphertext: usize| Envelope {
        version: pathweft_core::VERSION,
        id: Uuid::new_v4(),
        source: a.id(),
        destination: b.id(),
        remaining_hops: 0,
        nonce: [255; 24],
        ciphertext: vec![255; ciphertext],
    };
    // Small: wrapped, as always.
    let small = packet(64);
    let wrapper = redelivery_packet(&a, b.public_key(), small.clone(), true).unwrap();
    assert_ne!(wrapper.id, small.id);
    assert!(matches!(
        b.open(a.public_key(), &wrapper).unwrap(),
        Payload::Redelivery { .. }
    ));
    // The largest ciphertext does not fit the wrapper. A group batch goes out as it is; anything
    // else still fails.
    let large = packet(pathweft_core::MAX_CIPHERTEXT_BYTES);
    assert!(
        a.seal(
            b.public_key(),
            Payload::Redelivery {
                packet: large.clone()
            }
        )
        .is_err()
    );
    let again = redelivery_packet(&a, b.public_key(), large.clone(), true).unwrap();
    assert_eq!(again.id, large.id);
    assert_eq!(again.ciphertext, large.ciphertext);
    assert_eq!(again.remaining_hops, pathweft_core::DEFAULT_HOPS);
    assert!(redelivery_packet(&a, b.public_key(), large, false).is_none());
}

/// Item 13 of the second review. A receive task that is aborted at shutdown can leave a receipt
/// write running on a blocking thread. If shutdown returned before that write finished, a node
/// restarted at once could meet the old write's temporary file mid-rename and fail to start with
/// "No such file or directory". Shutdown must therefore wait for the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_shutdown_waits_for_a_running_receipt_write() {
    let mut a = Peer::new("a");
    start(&mut a, &[], true).await;
    let state = a.node().state.clone();
    let write = state.group_network.hold_receipt_writes().await;
    let node = a.node.take().unwrap();
    let mut shutdown = tokio::spawn(node.shutdown());
    assert!(
        timeout(Duration::from_millis(500), &mut shutdown)
            .await
            .is_err(),
        "shutdown returned while a receipt write was still running"
    );
    drop(write);
    timeout(Duration::from_secs(8), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn sealed_receipt(sender: &Peer, recipient: &Peer) -> Vec<u8> {
    let mut packet = sender
        .node()
        .state
        .identity
        .seal(
            recipient.key,
            Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap();
    packet.remaining_hops = 0;
    serde_json::to_vec(&packet).unwrap()
}

/// A pinned-contact group control copy of `a` for `b` waiting in the slow 10-minute phase,
/// with its timestamp inside its lifetime and without any startup or summary exchange.
async fn slow_control_copy(a: &Peer, b: &Peer, group: NodeId) -> Uuid {
    let wire = events(a, group).await.into_iter().next().unwrap();
    let payload = batch(group, &wire);
    let now = outbox::now_ms().unwrap();
    let created = now - outbox::CONTROL_RESEND_CAP_AFTER_MS - 60_000;
    let state = &a.node().state;
    let packet = state.identity.seal(b.key, payload).unwrap();
    let id = packet.id;
    let mut outbox = state.outbox.lock().unwrap();
    outbox
        .enqueue_group(&state.identity, packet, None, created, 0)
        .unwrap();
    outbox.force_contact_control_slow(id, now);
    assert!(outbox.ready(now).unwrap().is_none());
    assert!(outbox.wait_ms(now).unwrap() >= outbox::CONTROL_RESEND_SLOW_MS);
    id
}

async fn wait_confirmed(peer: &Peer, id: Uuid) {
    timeout(Duration::from_secs(4), async {
        loop {
            if peer
                .events_named("delivery_confirmed")
                .iter()
                .any(|row| row["details"]["message_id"] == json!(id))
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("copy {id} was not confirmed: {}", peer.node().status()));
}

/// Forget earlier link activity in the test fixture, as if the slow copy were made before it.
fn clear_activity(peer: &Peer) {
    peer.node().state.contact_activity.lock().unwrap().clear();
}

/// E-43: a slow-phase pinned-contact group control copy is resent at once when driven directly,
/// and its `delivery_confirmed` event names the exact ID.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_in_the_slow_phase_is_resent_at_once() {
    let (a, b, group) = converged_pair().await;
    let id = slow_control_copy(&a, &b, group).await;
    // Forget earlier link activity after the slow row exists, as the comment on
    // `clear_activity` says: a background reconnect during the fixture request above must not
    // consume this contact's new-link bypass before the test's own reconnect.
    clear_activity(&a);
    a.node().state.contact_reconnected(b.id, None, true);
    wait_confirmed(&a, id).await;
}

/// E-43 review: an authenticated packet on a genuinely new link bypasses the activity cooldown
/// once and resends the slow copy at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_new_authenticated_link_resends_at_once() {
    let (a, b, group) = converged_pair().await;
    let state = &a.node().state;
    clear_activity(&a);
    // Put the contact on activity cooldown before the slow row exists (a frame with no link gets no bypass).
    let ping = sealed_receipt(&b, &a);
    state.dispatch_network_frame_on(&ping, None).await.unwrap();
    let id = slow_control_copy(&a, &b, group).await;
    let fresh = LinkContext::new(LinkBinding::for_test(72));
    let bytes = sealed_receipt(&b, &a);
    state
        .dispatch_network_frame_on(&bytes, Some(&fresh))
        .await
        .unwrap();
    wait_confirmed(&a, id).await;
}

/// E-43 review: a newly usable direct route bypasses the cooldown and resends the slow copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_usable_direct_route_resends_at_once() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    start_peer_config(&mut b, |cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: a.addr,
            expected_peer: None,
        }];
        cfg.mailbox = Some(MailboxConfig {
            max_wait_ms: crate::DEFAULT_WAIT_MS,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        });
    })
    .await;
    let state = &a.node().state;
    clear_activity(&a);
    let ping = sealed_receipt(&b, &a);
    state.dispatch_network_frame_on(&ping, None).await.unwrap();
    let id = slow_control_copy(&a, &b, group).await;
    let response = a
        .node()
        .request(Request::Route {
            to: b.id,
            via: b.addr,
            expected_peer: Some(b.key),
        })
        .await;
    assert!(response.ok, "{:?}", response.error);
    wait_confirmed(&a, id).await;
}

/// E-43 review: repeated payloads on one link bring the slow deadline forward only once per
/// `CONTROL_RESEND_SLOW_MS`; the later payloads do not wake the outbox worker again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_repeated_payloads_on_one_link_keep_slow_interval() {
    let (a, mut b, group) = converged_pair().await;
    let payloads: Vec<Vec<u8>> = (0..3).map(|_| sealed_receipt(&b, &a)).collect();
    b.stop().await;
    clear_activity(&a);
    let id = slow_control_copy(&a, &b, group).await;
    let state = &a.node().state;
    let link = LinkContext::new(LinkBinding::for_test(73));
    let redeliveries = || {
        state.outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["message_id"] == json!(id))
            .and_then(|row| row["redeliveries"].as_u64())
            .unwrap_or(0)
    };
    state
        .dispatch_network_frame_on(&payloads[0], Some(&link))
        .await
        .unwrap();
    timeout(Duration::from_secs(4), async {
        while redeliveries() < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("first activity did not resend: {}", a.node().status()));
    let at = outbox::now_ms().unwrap();
    let deadline_wait = state.outbox.lock().unwrap().wait_ms(at).unwrap();
    assert!(deadline_wait > 100_000, "{deadline_wait}");
    for payload in &payloads[1..] {
        state
            .dispatch_network_frame_on(payload, Some(&link))
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(150)).await;
    assert_eq!(redeliveries(), 2, "same-link activity rescheduled the row");
    assert_eq!(
        state.outbox.lock().unwrap().wait_ms(at).unwrap(),
        deadline_wait,
        "same-link activity moved the slow deadline"
    );
}

/// E-43 review: five new protected link bindings within 60 seconds give only one bypass and one
/// redelivery; the allowance is per contact, not per link binding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_five_new_links_in_a_minute_give_one_bypass() {
    let (a, mut b, group) = converged_pair().await;
    let payloads: Vec<Vec<u8>> = (0..5).map(|_| sealed_receipt(&b, &a)).collect();
    b.stop().await;
    clear_activity(&a);
    let id = slow_control_copy(&a, &b, group).await;
    let state = &a.node().state;
    let redeliveries = || {
        state.outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["message_id"] == json!(id))
            .and_then(|row| row["redeliveries"].as_u64())
            .unwrap_or(0)
    };
    let links: Vec<LinkContext> = (0..5)
        .map(|seed| LinkContext::new(LinkBinding::for_test(100 + seed)))
        .collect();
    state
        .dispatch_network_frame_on(&payloads[0], Some(&links[0]))
        .await
        .unwrap();
    timeout(Duration::from_secs(4), async {
        while redeliveries() < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("first link did not resend: {}", a.node().status()));
    for (index, link) in links.iter().enumerate().skip(1) {
        state
            .dispatch_network_frame_on(&payloads[index], Some(link))
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(150)).await;
    assert_eq!(redeliveries(), 2, "more than one bypass in 60 seconds");
}

/// E-43 review: reapplying the identical route does not trigger the bypass; changing the route
/// does, and an unusable route does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_control_copy_identical_route_does_not_bypass_cooldown() {
    let (a, mut b, group) = converged_pair().await;
    b.stop().await;
    clear_activity(&a);
    let id = slow_control_copy(&a, &b, group).await;
    let state = &a.node().state;
    let redeliveries = || {
        state.outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["message_id"] == json!(id))
            .and_then(|row| row["redeliveries"].as_u64())
            .unwrap_or(0)
    };
    // Identical to the route converged_pair gave A.
    let same = a
        .node()
        .request(Request::Route {
            to: b.id,
            via: b.addr,
            expected_peer: None,
        })
        .await;
    assert!(same.ok, "{:?}", same.error);
    sleep(Duration::from_millis(150)).await;
    assert_eq!(redeliveries(), 1, "identical route re-triggered the row");
    let changed = a
        .node()
        .request(Request::Route {
            to: b.id,
            via: b.addr,
            expected_peer: Some(b.key),
        })
        .await;
    assert!(changed.ok, "{:?}", changed.error);
    timeout(Duration::from_secs(4), async {
        while redeliveries() < 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("changed route did not resend: {}", a.node().status()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_network_removed_owner_paces_member_replies() {
    let (a, b, group) = converged_pair().await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    wait_log(&b, group, &events(&a, group).await).await;
    let network = &b.node().state.group_network;
    let queued = group_queued_events(&b);
    raw(&a, &b, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(12), async {
        while group_queued_events(&b) == queued {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("removed node did not answer");
    raw(&a, &b, crafted_summary(group, 1)).await;
    timeout(Duration::from_secs(3), async {
        while !network.pending_summary(a.id, group) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("second answer did not wait for spacing");
    assert_eq!(group_queued_events(&b), queued + 1);
    network.set_interval_ms(150);
    received_reason(&b, "repeat_summary", 1).await;
    assert_eq!(group_queued_events(&b), queued + 1);
    for digest in 2..=66 {
        raw(&a, &b, crafted_summary(group, digest)).await;
    }
    received_reason(&b, "rate_limit", 1).await;
}
