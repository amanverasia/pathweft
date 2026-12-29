//! Group message catch-up tests (E-7 step 4, docs/group-messages-spec.md §4.1–§4.6).
mod numbers;

use super::group_messages::{
    group_of, messages, outbox, request, send, start as start_legacy, wait_delivered, wait_message,
};
use super::scoped_group::{route, secured_trio, start_with_sessions};
use super::*;
use crate::groups::messages::{Sent, SyncInput};
use crate::node::groupmsg::{FrameKind, Gate};
use crate::protected::LinkContext;
use pathweft_core::group::{GroupMessage, Retract};
use pathweft_core::link::LinkBinding;
use pathweft_core::{
    CatalogDigest, CatchupFingerprint, GroupMessageCapability, GroupMsgHave, GroupMsgSync,
    PageState, Payload, Required, SyncItem,
};

/// D-52: catch-up runs over Protected Links whose authenticated peer key is the source.
async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct_protected(contacts, false).await;
}

async fn start_secure(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct_protected(contacts, true).await;
}

/// A test LinkContext that has the peer's proof for the group, as after a D-52 capability.
fn proved_link(group: NodeId, peer: NodeId, key: PublicKey, seed: u8) -> LinkContext {
    let link = LinkContext::new(LinkBinding::for_test(seed));
    let _ = link.prove(group, peer, key);
    link
}

fn speed_up(peers: &[&Peer]) {
    for peer in peers {
        peer.node().state.speed_up_catchup();
    }
    // Tests that use contacts pretend the v2 capability probe already succeeded, so timing does
    // not depend on when the automatic probe answer lands.
    for from in peers {
        for to in peers {
            if from.id != to.id && from.node().state.contact(&to.id).is_some() {
                from.node().state.groupmsg.set_support_version(to.id, 2);
            }
        }
    }
}

async fn wait_until(what: &str, peer: &Peer, mut done: impl FnMut() -> bool) {
    timeout(Duration::from_secs(20), async {
        while !done() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {what}: {}", peer.name, peer.node().status()));
}

async fn wait_settled(peer: &Peer, group: NodeId) {
    wait_until("catch-up settled", peer, || {
        peer.node().state.catchup_settled_test(group)
    })
    .await;
}

async fn wait_text(peer: &Peer, group: NodeId, text: &str) {
    timeout(Duration::from_secs(20), async {
        loop {
            if messages(peer, group)
                .await
                .iter()
                .any(|row| row["text"] == json!(text))
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {text}: {}", peer.name, peer.node().status()));
}

async fn seed_messages(peer: &Peer, group: NodeId, texts: &[String]) -> Vec<[u8; 32]> {
    let state = &peer.node().state;
    let mut ids = Vec::new();
    for text in texts {
        let sent = state
            .groups
            .message_send(Arc::clone(&state.identity), group, text.clone())
            .await
            .unwrap();
        let Sent::Saved(saved) = sent else {
            panic!("seed message was not saved");
        };
        ids.push(saved.id);
    }
    ids
}

async fn cancel_outbox(peer: &Peer, group: NodeId) {
    let rows = outbox(peer, group).await;
    for record in rows["records"].as_array().unwrap() {
        let id = record["message_id"].as_str().unwrap().to_owned();
        let _ = peer
            .node()
            .request(Request::GroupMessageCancel {
                group,
                message: id.clone(),
            })
            .await;
        let _ = peer
            .node()
            .request(Request::GroupMessageForget { group, message: id })
            .await;
    }
}

async fn wait_held(peer: &Peer, group: NodeId, texts: &[String]) {
    timeout(Duration::from_secs(18), async {
        loop {
            let rows = messages(peer, group).await;
            if texts
                .iter()
                .all(|text| rows.iter().any(|row| row["text"] == json!(text)))
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} never caught up: {:?} {}",
            peer.name,
            peer.node().state.catchup_stats(),
            peer.node().status()
        )
    });
}

async fn log_events(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = request(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
}

async fn wait_same_log(peer: &Peer, other: &Peer, group: NodeId) {
    timeout(Duration::from_secs(15), async {
        loop {
            if log_events(peer, group).await == log_events(other, group).await {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} log never matched {} log: {}",
            peer.name,
            other.name,
            peer.node().status()
        )
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_one_hour_desktop_case_with_current_authors() {
    for secure in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        if secure {
            start_secure(&mut a, &[&b]).await;
            start_secure(&mut b, &[&a]).await;
        } else {
            start(&mut a, &[&b]).await;
            start(&mut b, &[&a]).await;
        }
        let group = group_of(&a, &[&b]).await;
        speed_up(&[&a, &b]);
        if secure {
            // Establish both Hello keys and the personal ratchet before the recipient goes away.
            timeout(Duration::from_secs(10), async {
                loop {
                    let a_ok = a
                        .node()
                        .state
                        .sessions
                        .as_ref()
                        .unwrap()
                        .peer_hello(b.id)
                        .await
                        .unwrap()
                        .is_some();
                    let b_ok = b
                        .node()
                        .state
                        .sessions
                        .as_ref()
                        .unwrap()
                        .peer_hello(a.id)
                        .await
                        .unwrap()
                        .is_some();
                    if a_ok && b_ok {
                        break;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            let warm = send(&a, group, "warm").await;
            wait_delivered(&a, group, &warm, 1).await;
            wait_message(&b, group, "warm").await;
        }
        b.stop().await;
        let texts: Vec<String> = (0..10).map(|i| format!("desktop {secure} {i}")).collect();
        seed_messages(&a, group, &texts).await;
        if secure {
            start_secure(&mut b, &[&a]).await;
        } else {
            start(&mut b, &[&a]).await;
        }
        speed_up(&[&a, &b]);
        if timeout(Duration::from_secs(12), async {
            loop {
                let rows = messages(&b, group).await;
                if texts
                    .iter()
                    .all(|text| rows.iter().any(|row| row["text"] == json!(text)))
                {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_err()
        {
            panic!(
                "secure={secure}: a {:?} b {:?} a_refused {:?} b_status {}",
                a.node().state.catchup_stats(),
                b.node().state.catchup_stats(),
                a.node().state.groupmsg.refused(),
                b.node().status()["group_messages"]
            );
        }
        // The last items are visible a moment before they are counted.
        wait_settled(&b, group).await;
        let rows = messages(&b, group).await;
        assert_eq!(
            rows.iter()
                .filter(|row| row["author"] == json!(a.id))
                .count(),
            10 + usize::from(secure)
        );
        let supplier = a.node().state.catchup_stats();
        let requester = b.node().state.catchup_stats();
        assert!(supplier.have_pages_sent >= 1, "supplier {supplier:?}");
        assert!(supplier.syncs_sent >= 1, "supplier {supplier:?}");
        assert!(requester.have_asks_sent >= 1, "requester {requester:?}");
        assert!(requester.wants_sent >= 1, "requester {requester:?}");
        assert!(requester.syncs_received >= 1, "requester {requester:?}");
        assert!(requester.items_stored >= 10, "requester {requester:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_retract_while_recipient_is_away_standalone_and_paired() {
    for recipient_held_target in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        start(&mut a, &[&b]).await;
        start(&mut b, &[&a]).await;
        let group = group_of(&a, &[&b]).await;
        speed_up(&[&a, &b]);
        let message_id = if recipient_held_target {
            let message = send(&a, group, "the retracted secret").await;
            wait_message(&b, group, "the retracted secret").await;
            message
        } else {
            b.stop().await;
            let ids = seed_messages(&a, group, &["the retracted secret".into()]).await;
            hex::encode(ids[0])
        };
        if recipient_held_target {
            b.stop().await;
        }
        let value = request(
            &a,
            Request::GroupMessageRetract {
                group,
                target: message_id.clone(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
        assert_eq!(value["queued"], true, "{value}");
        cancel_outbox(&a, group).await;
        a.node().state.catchup_clear_sent_payloads();
        start(&mut b, &[&a]).await;
        speed_up(&[&a, &b]);
        timeout(Duration::from_secs(15), async {
            loop {
                let rows = messages(&b, group).await;
                if rows
                    .iter()
                    .any(|row| row["message_id"] == message_id && row["kind"] == "retracted")
                {
                    assert!(rows.iter().all(|row| row["text"] != "the retracted secret"));
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "retract was not applied (recipient_held_target={recipient_held_target}): {}",
                b.node().status()["group_messages"]
            )
        });
        let rows = messages(&b, group).await;
        assert!(
            rows.iter().any(|row| row["kind"] == "retract"),
            "a retract record is held: {rows:?}"
        );
        let syncs: Vec<GroupMsgSync> = a
            .node()
            .state
            .catchup_sent_payloads()
            .into_iter()
            .filter_map(|payload| match payload {
                Payload::GroupMsgSync(sync) => Some(sync),
                _ => None,
            })
            .collect();
        let has_standalone = syncs.iter().any(|sync| {
            sync.items
                .iter()
                .any(|item| matches!(item, SyncItem::Retract { .. }))
        });
        let has_paired = syncs.iter().any(|sync| {
            sync.items
                .iter()
                .any(|item| matches!(item, SyncItem::RetractedStub { .. }))
        });
        if recipient_held_target {
            assert!(
                has_standalone,
                "a recipient that already holds the target gets the standalone retract: {syncs:?}"
            );
            assert!(
                !has_paired,
                "no paired stub is needed when the recipient holds the target: {syncs:?}"
            );
        } else {
            assert!(
                has_paired,
                "a recipient missing the target gets the paired stub and retract proof: {syncs:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_refuses_own_authored_sync_items() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    let message = send(&a, group, "mine alone").await;
    wait_message(&b, group, "mine alone").await;
    wait_delivered(&a, group, &message, 1).await;
    a.stop().await;
    let store = a
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    let _ = std::fs::remove_file(&store);
    start(&mut a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_until("own-authored refusal", &a, || {
        a.node().state.catchup_stats().own_refused >= 1
    })
    .await;
    assert!(
        messages(&a, group).await.is_empty(),
        "an own-authored Sync item was restored: {:?}",
        messages(&a, group).await
    );
    assert!(
        b.node().state.catchup_stats().syncs_sent >= 1,
        "B offered the item"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_third_member_supplier_serves_when_author_is_away() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    speed_up(&[&a, &b, &c]);
    b.stop().await;
    let _message = send(&a, group, "from the absent author").await;
    wait_message(&c, group, "from the absent author").await;
    a.stop().await;
    start(&mut b, &[&a, &c]).await;
    speed_up(&[&b, &c]);
    wait_message(&b, group, "from the absent author").await;
    assert!(b.node().state.catchup_stats().syncs_received >= 1);
    assert!(c.node().state.catchup_stats().syncs_sent >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_each_eligible_supplier_alone() {
    for supplier_is_c in [false, true] {
        let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
        start(&mut a, &[&b, &c]).await;
        start(&mut b, &[&a, &c]).await;
        start(&mut c, &[&a, &b]).await;
        let group = group_of(&a, &[&b, &c]).await;
        speed_up(&[&a, &b, &c]);
        b.stop().await;
        if supplier_is_c {
            a.stop().await;
            let text = "supplied only by c".to_owned();
            seed_messages(&c, group, std::slice::from_ref(&text)).await;
            start(&mut b, &[&a, &c]).await;
            speed_up(&[&b, &c]);
            wait_message(&b, group, &text).await;
        } else {
            c.stop().await;
            let text = "supplied only by a".to_owned();
            seed_messages(&a, group, std::slice::from_ref(&text)).await;
            start(&mut b, &[&a, &c]).await;
            speed_up(&[&a, &b]);
            wait_message(&b, group, &text).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_startup_checks_distinct_suppliers_within_the_three_pass_budget() {
    for count in [2, 4] {
        let mut a = Peer::new("a");
        let mut suppliers: Vec<_> = ["w", "x", "y", "z"]
            .into_iter()
            .take(count)
            .map(Peer::new)
            .collect();
        // Each member can reach only A, so no single catalog can cover the absence.
        for peer in suppliers.iter_mut() {
            start(peer, &[&a]).await;
        }
        let contacts: Vec<_> = suppliers.iter().collect();
        start(&mut a, &contacts).await;
        let group = group_of(&a, &contacts).await;
        // Finish setup before taking A offline. Otherwise the old membership
        // exchange can still be writing on a closing link during the restart.
        {
            let mut all = contacts.clone();
            all.push(&a);
            speed_up(&all);
            for peer in all {
                wait_settled(peer, group).await;
            }
        }
        a.stop().await;
        for peer in &contacts {
            wait_until("old link closed", peer, || {
                peer.node().state.links.live_hop(a.addr).is_none()
            })
            .await;
            seed_messages(peer, group, &[format!("from {}", peer.name)]).await;
        }

        start(&mut a, &contacts).await;
        let state = &a.node().state;
        state.speed_up_catchup();
        for peer in &contacts {
            state.groupmsg.set_support_version(peer.id, 2);
        }
        wait_until("first recovery", &a, || {
            state.catchup_stats().items_stored > 0
        })
        .await;
        wait_settled(&a, group).await;
        let rows = messages(&a, group).await;
        let expected = count.min(3);
        assert_eq!(rows.len(), expected, "{count} available suppliers");
        assert_eq!(state.catchup_stats().have_asks_sent, expected as u64);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_delayed_membership_event_keeps_readiness_paced() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    for peer in [&a, &b] {
        wait_settled(peer, group).await;
        peer.node().state.group_network.set_interval_ms(10_000);
    }
    // Let summaries cross while the signed change and any event answers
    // are still in the outboxes. The two logs cannot agree until release.
    let release_a = a.pause_outbox_worker().await;
    let release_b = b.pause_outbox_worker().await;
    let sent = |peer: &Peer| {
        peer.node().state.group_network.status()["summaries_sent"]
            .as_u64()
            .unwrap()
    };
    let before = [sent(&a), sent(&b)];
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    wait_until("each member answered a differing summary", &a, || {
        a.node().state.group_network.answered(b.id, group)
            && b.node().state.group_network.answered(a.id, group)
    })
    .await;
    // Many fast worker ticks, well inside one normal exchange interval.
    sleep(Duration::from_millis(200)).await;
    let counts = [sent(&a) - before[0], sent(&b) - before[1]];
    for peer in [&a, &b] {
        peer.node().state.group_network.set_interval_ms(5);
    }
    release_a.notify_one();
    release_b.notify_one();
    // One readiness request and at most one summary with the event answer.
    assert!(counts.iter().all(|n| (1..=2).contains(n)), "{counts:?}");
    wait_same_log(&b, &a, group).await;
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_membership_change_rechecks_already_connected_suppliers() {
    let (mut reader, mut x, mut y) = (Peer::new("reader"), Peer::new("x"), Peer::new("y"));
    start(&mut reader, &[&x, &y]).await;
    start(&mut x, &[&reader]).await;
    start(&mut y, &[&reader]).await;
    let group = group_of(&reader, &[&x, &y]).await;
    speed_up(&[&reader, &x, &y]);
    for peer in [&reader, &x, &y] {
        wait_settled(peer, group).await;
    }
    let state = &reader.node().state;
    let before = state.catchup_stats().have_asks_sent;
    // Each has a different signed item. Neither member reconnects when the
    // promotion changes the signed history and invalidates both projections.
    seed_messages(&x, group, &["only x".into()]).await;
    seed_messages(&y, group, &["only y".into()]).await;
    request(
        &reader,
        Request::GroupPromote {
            group,
            member: x.id,
        },
    )
    .await;
    wait_until("membership-triggered recovery", &reader, || {
        state.catchup_stats().have_asks_sent > before && state.catchup_settled_test(group)
    })
    .await;
    let rows = messages(&reader, group).await;
    assert_eq!(
        rows.len(),
        2,
        "one member's catalog cannot settle the other's history"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_membership_quiescence_and_rewant_after_matching_evidence() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    let d = Peer::new("d");
    start(&mut a, &[&b, &c, &d]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    speed_up(&[&a, &b, &c]);
    wait_same_log(&b, &a, group).await;
    wait_same_log(&c, &a, group).await;
    b.stop().await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: d.id,
            label: String::new(),
        },
    )
    .await;
    let a_events = log_events(&a, group).await;
    for event in &a_events[3..] {
        request(
            &c,
            Request::GroupIngest {
                group,
                contact: a.id,
                events: vec![event.clone()],
            },
        )
        .await;
    }
    assert!(log_events(&c, group).await == a_events);
    let message = send(&c, group, "cites the new membership").await;
    let _ = message;
    wait_message(&a, group, "cites the new membership").await;
    c.stop().await;
    start(&mut b, &[&a, &c]).await;
    speed_up(&[&a, &b]);
    wait_same_log(&b, &a, group).await;
    wait_message(&b, group, "cites the new membership").await;
    assert!(b.node().state.catchup_stats().have_asks_sent >= 1);
    wait_until("sync stored count", &b, || {
        b.node().state.catchup_stats().items_stored >= 1
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_busy_intake_stops_pulls_at_96_of_128() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["busy".into()]).await;
    let frames = &b.node().state.groupmsg;
    for _ in 0..96 {
        assert_eq!(
            frames.frame_gate(Some(Uuid::new_v4()), a.id, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    b.node().state.catchup_trigger_test(group);
    wait_until("staged missing id", &b, || {
        b.node().state.catchup_stage_len(group) >= 1
    })
    .await;
    let before = b.node().state.catchup_stats().wants_sent;
    sleep(Duration::from_millis(80)).await;
    assert_eq!(
        b.node().state.catchup_stats().wants_sent,
        before,
        "a Want was sent while 96 receive slots were used"
    );
    assert!(
        messages(&b, group).await.is_empty(),
        "the paused pull stored an item: {:?} {:?}",
        messages(&b, group).await,
        b.node().state.catchup_stats()
    );
    b.node().state.catchup_clear_frames(a.id, group);
    wait_message(&b, group, "busy").await;
    assert!(b.node().state.catchup_stats().wants_sent > before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_concurrent_walks_both_directions() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    // Two walks crossing at once: a test-only 10 s answer window keeps reply build scheduling
    // from turning into a missed page on a loaded machine (D-51).
    a.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["from a".into()]).await;
    seed_messages(&b, group, &["from b".into()]).await;
    a.node().state.catchup_trigger_test(group);
    b.node().state.catchup_trigger_test(group);
    wait_message(&a, group, "from b").await;
    wait_message(&b, group, "from a").await;
    assert!(
        a.node().state.catchup_stats().syncs_received >= 1,
        "a {:?} b {:?}",
        a.node().state.catchup_stats(),
        b.node().state.catchup_stats()
    );
    assert!(
        b.node().state.catchup_stats().syncs_received >= 1,
        "a {:?} b {:?} rows {:?}",
        a.node().state.catchup_stats(),
        b.node().state.catchup_stats(),
        messages(&b, group).await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_stale_digest_same_shortcut_does_not_hide_new_items() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["one".into()]).await;
    b.node().state.catchup_trigger_test(group);
    wait_message(&b, group, "one").await;
    wait_until("cached digest", &b, || {
        b.node().state.catchup_cached_digest(group, a.id).is_some()
            && !b.node().state.catchup_has_walk(group)
    })
    .await;
    let first_digest = b.node().state.catchup_cached_digest(group, a.id).unwrap();
    assert!(b.node().state.catchup_cooldown_active(group, a.id));
    assert!(a.node().state.catchup_history_cache_len(group) > 0);
    // Same catalog: the responder returns `same` and no pull is made.
    let wants_before = b.node().state.catchup_stats().wants_sent;
    let pages_before = b.node().state.catchup_stats().have_pages_received;
    sleep(Duration::from_millis(60)).await;
    b.node().state.catchup_trigger_test(group);
    wait_until("same reply", &b, || {
        b.node().state.catchup_stats().have_pages_received > pages_before
            && !b.node().state.catchup_has_walk(group)
    })
    .await;
    assert_eq!(b.node().state.catchup_stats().wants_sent, wants_before);
    assert_eq!(
        b.node().state.catchup_cached_digest(group, a.id),
        Some(first_digest)
    );
    // New item behind the stale known digest: the shortcut must not hide it.
    seed_messages(&a, group, &["two".into()]).await;
    sleep(Duration::from_millis(60)).await;
    b.node().state.catchup_trigger_test(group);
    wait_message(&b, group, "two").await;
    wait_until("refreshed digest", &b, || {
        b.node()
            .state
            .catchup_cached_digest(group, a.id)
            .is_some_and(|digest| digest != first_digest)
    })
    .await;
}

async fn seed_full_store(peer: &Peer, group: NodeId) {
    let state = &peer.node().state;
    let sent = state
        .groups
        .message_send(Arc::clone(&state.identity), group, "bulk-0".into())
        .await
        .unwrap();
    let Sent::Saved(first) = sent else {
        panic!("first bulk message was not saved");
    };
    let _ = first;
    let own = state
        .groups
        .message_own_items_after(Arc::clone(&state.identity), group, 0)
        .await
        .unwrap();
    let first_wire = own[0].wire.clone();
    let decoded = GroupMessage::decode(&first_wire, *group.as_bytes()).unwrap();
    let tips = decoded.signed().header().log_tips.clone();
    let mut inputs = Vec::new();
    for seq in 2..=256_u64 {
        let message = GroupMessage::sign(
            &state.identity,
            *group.as_bytes(),
            seq,
            &[],
            &tips,
            [seq as u8; 16],
            &format!("bulk-{seq}"),
        )
        .unwrap();
        inputs.push(SyncInput::Message(message.wire().to_vec()));
    }
    for i in 0..256_u64 {
        let mut target = [0x11_u8; 32];
        target[24..].copy_from_slice(&i.to_be_bytes());
        let retract = Retract::sign(
            &state.identity,
            *group.as_bytes(),
            257 + i,
            &[],
            &tips,
            target,
        )
        .unwrap();
        inputs.push(SyncInput::Retract(retract.wire().to_vec()));
    }
    let seeded = state
        .groups
        .message_seed_catchup_test(Arc::clone(&state.identity), group, inputs)
        .await
        .unwrap();
    assert_eq!(seeded, 511);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_full_store_paging_stages_512_ids() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&b, group).await;
    seed_full_store(&a, group).await;
    // Fill the requester's receive slots so the page walk runs to 64 pages and the pulls pause.
    let frames = &b.node().state.groupmsg;
    for _ in 0..96 {
        assert_eq!(
            frames.frame_gate(Some(Uuid::new_v4()), a.id, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    let pages_before = b.node().state.catchup_stats().have_pages_received;
    let wants_before = b.node().state.catchup_stats().wants_sent;
    b.node().state.catchup_trigger_test(group);
    wait_until("full page walk", &b, || {
        b.node().state.catchup_stage_len(group) == 512
            && b.node().state.catchup_stats().have_pages_received >= pages_before + 64
    })
    .await;
    assert_eq!(b.node().state.catchup_walk_pages(group), Some(64));
    assert_eq!(b.node().state.catchup_stage_len(group), 512);
    assert_eq!(b.node().state.catchup_stats().wants_sent, wants_before);
    assert!(a.node().state.catchup_history_cache_len(group) <= 512);
}

/// Establish one personal session before group traffic can carry the acknowledgement
/// in place of a standalone SessionAck. A late receive would replenish the credit.
async fn warm_credit_session(a: &Peer, b: &Peer) {
    let from_a = a.node().state.sessions.as_ref().unwrap();
    let from_b = b.node().state.sessions.as_ref().unwrap();
    timeout(Duration::from_secs(10), async {
        while from_a.peer_hello(b.id).await.unwrap().is_none()
            || from_b.peer_hello(a.id).await.unwrap().is_none()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both peers exchanged Hello keys");
    let sent = a.node().request(Request::Send {
        reply: None,
        channel: None,
        to: b.id,
        message: "warm the session".into(),
        timeout_ms: 8000,
    });
    let response = sent.await;
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(response.result.unwrap()["status"], "delivered");
    // A is the sole initiator. B counts its acknowledgement after receive commit.
    wait_until("warm-up session acknowledgement", b, || {
        b.node().status()["session_acks_received"] == 1
    })
    .await;
    for (sessions, peer) in [(from_a, b.id), (from_b, a.id)] {
        let guard = sessions.lock(peer).await.unwrap();
        let active = sessions.active_summary_locked(&guard).unwrap().unwrap();
        assert!(active.established);
        assert_eq!(active.sessions, 1);
        assert_eq!(sessions.ack_due_record_locked(&guard).unwrap(), None);
    }
    assert_eq!(a.node().status()["session_acks_sent"], 1);
    assert_eq!(b.node().status()["session_acks_sent"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_cold_restart_keeps_persisted_credit_and_loads_old_files() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    warm_credit_session(&a, &b).await;
    let session_file = b
        .dir
        .0
        .join("control.sock.sessions")
        .join(format!("{}.json", a.id));
    let record_id = {
        let state = &b.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        let summary = sessions.active_summary_locked(&guard).unwrap().unwrap();
        for _ in 0..3 {
            sessions.encrypt_catchup_locked(&guard, b"{}").unwrap();
        }
        assert_eq!(
            sessions.catch_up_spent_locked(&guard, summary.id).unwrap(),
            Some(3)
        );
        summary.id
    };
    let file: Value = serde_json::from_slice(&std::fs::read(&session_file).unwrap()).unwrap();
    assert_eq!(file["sessions"][0]["catch_up_spent"], 3, "{file}");
    b.stop().await;
    start_secure(&mut b, &[&a]).await;
    {
        let state = &b.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        assert_eq!(
            sessions.catch_up_spent_locked(&guard, record_id).unwrap(),
            Some(3),
            "the persisted send credit did not survive the restart"
        );
        sessions.encrypt_catchup_locked(&guard, b"{}").unwrap();
        let error = sessions.encrypt_catchup_locked(&guard, b"{}").unwrap_err();
        assert!(matches!(
            error.downcast_ref::<SessionError>(),
            Some(SessionError::CatchUpExhausted)
        ));
    }
    let exhausted: Value = serde_json::from_slice(&std::fs::read(&session_file).unwrap()).unwrap();
    assert!(
        exhausted["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["catch_up_spent"] == 4),
        "a session file with the maximum catch-up credit is saved: {exhausted}"
    );
    b.stop().await;
    start_secure(&mut b, &[&a]).await;
    {
        let state = &b.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        assert_eq!(
            sessions.catch_up_spent_locked(&guard, record_id).unwrap(),
            Some(4),
            "the maximum catch_up_spent: 4 session file loads"
        );
    }
    // A real committed network receive resets the credit; zero is omitted from the file.
    let reset = a
        .node()
        .request(Request::Send {
            reply: None,
            channel: None,
            to: b.id,
            message: "reset the credit".into(),
            timeout_ms: 8000,
        })
        .await;
    assert!(reset.ok, "{:?}", reset.error);
    assert_eq!(reset.result.unwrap()["status"], "delivered");
    timeout(Duration::from_secs(10), async {
        loop {
            let state = &b.node().state;
            let sessions = state.sessions.as_ref().unwrap();
            let guard = sessions.lock(a.id).await.unwrap();
            if sessions.catch_up_spent_locked(&guard, record_id).unwrap() == Some(0) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let reset_file: Value = serde_json::from_slice(&std::fs::read(&session_file).unwrap()).unwrap();
    assert!(
        reset_file["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|record| !record.as_object().unwrap().contains_key("catch_up_spent")),
        "zero spent is omitted on disk: {reset_file}"
    );
    // An old session file without the optional field still opens.
    b.stop().await;
    let mut old: Value = serde_json::from_slice(&std::fs::read(&session_file).unwrap()).unwrap();
    for record in old["sessions"].as_array_mut().unwrap() {
        record.as_object_mut().unwrap().remove("catch_up_spent");
    }
    std::fs::write(&session_file, serde_json::to_vec(&old).unwrap()).unwrap();
    start_secure(&mut b, &[&a]).await;
    {
        let state = &b.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        assert_eq!(
            sessions.catch_up_spent_locked(&guard, record_id).unwrap(),
            Some(0),
            "an old file without the field loads as zero spent"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_legacy_v1_peer_keeps_live_delivery_and_gets_no_catchup() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    // Let any catch-up pass from group setup finish before simulating an old v1 build: a walk
    // already inside catchup_drive could otherwise send a request after the reset counters.
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    // Simulate an old v1 build in both directions: it knows live support, never answers a v2
    // probe (the old build does not know the probe's version), and has no catch-up.
    a.node().state.groupmsg.set_support_version(b.id, 1);
    b.node().state.groupmsg.set_support_version(a.id, 1);
    a.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    b.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    a.node().state.catchup_reset_test(group);
    b.node().state.catchup_reset_test(group);
    assert!(a.node().state.groupmsg.supports(b.id));
    assert!(!a.node().state.groupmsg.supports_catchup(b.id));
    let message = send(&a, group, "v1 live copy").await;
    wait_delivered(&a, group, &message, 1).await;
    wait_message(&b, group, "v1 live copy").await;
    sleep(Duration::from_millis(120)).await;
    assert_eq!(a.node().state.catchup_stats().have_asks_sent, 0);
    assert_eq!(b.node().state.catchup_stats().have_asks_sent, 0);
    // A real v1 answer to a fresh challenge negotiates the minimum version.
    let state = &a.node().state;
    state.groupmsg.set_support_version(b.id, 0);
    let challenge = state.groupmsg.probe(b.id).expect("a fresh challenge");
    assert!(!state.groupmsg.supports_catchup(b.id));
    let answer = Payload::GroupMsgCapability(GroupMessageCapability {
        version: 1,
        challenge,
        response: true,
    });
    let packet = b.node().state.identity.seal(a.key, answer).unwrap();
    a.node().state.received_on(packet, None).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while !a.node().state.groupmsg.supports(b.id) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(a.node().state.groupmsg.supports(b.id));
    assert!(!a.node().state.groupmsg.supports_catchup(b.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_last_capability_answer_still_starts_recovery() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&b, group, &["late answer".into()]).await;
    let state = &a.node().state;
    b.node().state.groupmsg.mute.store(true, Ordering::Relaxed);
    for attempt in 1..=3 {
        // Forget the previous challenge to skip its 12-second spacing, without
        // granting a new readiness trigger or resetting the probe budget.
        state.groupmsg.set_support_version(b.id, 0);
        if attempt == 1 {
            state.catchup_trigger_test(group);
        } else {
            state.groupmsg.catchup_wake.notify_one();
        }
        wait_until("capability challenge", &a, || {
            state.groupmsg.outstanding_probe_test(b.id).is_some()
        })
        .await;
    }
    let challenge = state.groupmsg.outstanding_probe_test(b.id).unwrap();
    // Let the driver exhaust the budget before the answer arrives. There must
    // still be time to answer that challenge, without issuing a fourth one.
    wait_until("end of probe retries", &a, || {
        state
            .catchup_next_wait()
            .is_none_or(|wait| wait > Duration::from_secs(5))
    })
    .await;
    assert!(
        !state.catchup_settled_test(group),
        "forgot the last challenge"
    );
    b.node().state.groupmsg.mute.store(false, Ordering::Relaxed);
    let answer = Payload::GroupMsgCapability(GroupMessageCapability {
        version: 2,
        challenge,
        response: true,
    });
    let packet = b.node().state.identity.seal(a.key, answer).unwrap();
    state.received_on(packet, None).await.unwrap();
    wait_text(&a, group, "late answer").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_non_direct_frame_gets_no_response() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_legacy(&mut a, &[&b]).await;
    start_legacy(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    // The test checks the non-direct lane drop, not automatic catch-up; quiet prevents other
    // catch-up frames from changing the page counters while the injected frame is sent.
    a.node().state.quiet_catchup_for_test();
    b.node().state.quiet_catchup_for_test();
    sleep(Duration::from_millis(60)).await;
    let before = b.node().status()["group_network"]["dropped"]["non_direct"]
        .as_u64()
        .unwrap_or(0);
    let pages_before = b.node().state.catchup_stats().have_pages_sent;
    let received_before = b.node().state.catchup_stats().have_pages_received;
    let payload = Payload::GroupMsgHave(GroupMsgHave::Ask {
        id: Uuid::new_v4(),
        group_id: group,
        after: Required::none(),
        known: Required::none(),
    });
    let mut packet = a.node().state.identity.seal(b.key, payload).unwrap();
    // D-52: a legacy plain link is never direct for catch-up, even with zero hops left.
    packet.remaining_hops = 0;
    let mut stream = TcpStream::connect(b.addr).await.unwrap();
    wire::write(&mut stream, &packet).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.node().status()["group_network"]["dropped"]["non_direct"]
            .as_u64()
            .unwrap_or(0)
            < before + 1
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(b.node().state.catchup_stats().have_pages_sent, pages_before);
    assert_eq!(
        b.node().state.catchup_stats().have_pages_received,
        received_before
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_does_not_serve_history_before_the_requester_joined() {
    let (mut a, mut c) = (Peer::new("a"), Peer::new("c"));
    start(&mut a, &[&c]).await;
    start(&mut c, &[&a]).await;
    let created = request(
        &a,
        Request::GroupCreate {
            name: "Join".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    speed_up(&[&a, &c]);
    let prejoin_id = seed_messages(&a, group, &["before c joined".into()]).await[0];
    let prejoin_wire = a
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&a.node().state.identity), group, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|item| item.id == prejoin_id)
        .unwrap()
        .wire;
    let prejoin_fp = CatchupFingerprint::from_fingerprint(
        pathweft_core::group::GroupMessage::decode(&prejoin_wire, *group.as_bytes())
            .unwrap()
            .signed()
            .fingerprint(),
    );
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: c.id,
            label: String::new(),
        },
    )
    .await;
    let events = log_events(&a, group).await;
    for event in &events {
        let _ = c
            .node()
            .request(Request::GroupIngest {
                group,
                contact: a.id,
                events: vec![event.clone()],
            })
            .await;
    }
    seed_messages(&a, group, &["after c joined".into()]).await;
    a.node().state.catchup_clear_sent_payloads();
    c.node().state.catchup_trigger_test(group);
    wait_message(&c, group, "after c joined").await;
    sleep(Duration::from_millis(120)).await;
    let rows = messages(&c, group).await;
    assert!(
        rows.iter().all(|row| row["text"] != "before c joined"),
        "pre-join message leaked: {rows:?}"
    );
    for payload in a.node().state.catchup_sent_payloads() {
        if let Payload::GroupMsgHave(GroupMsgHave::Page { items, .. }) = payload {
            assert!(
                !items.contains(&prejoin_fp),
                "the pre-join fingerprint was listed for a post-join member"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reinvite_lists_only_posts_from_the_current_admission() {
    let (mut a, c) = (Peer::new("a"), Peer::new("c"));
    start(&mut a, &[&c]).await;
    let created = request(
        &a,
        Request::GroupCreate {
            name: "Return".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group = serde_json::from_value(created["group"].clone()).unwrap();
    let add = || Request::GroupAdd {
        group,
        contact: c.id,
        label: String::new(),
    };
    request(&a, add()).await;
    seed_messages(&a, group, &["earlier".into()]).await;
    let state = &a.node().state;
    assert_eq!(state.catchup_catalog_size_for_test(group, c.id).await, 1);
    request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    seed_messages(&a, group, &["during absence".into()]).await;
    request(&a, add()).await;
    assert_eq!(state.catchup_catalog_size_for_test(group, c.id).await, 0);
    seed_messages(&a, group, &["after".into()]).await;
    assert_eq!(state.catchup_catalog_size_for_test(group, c.id).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reinvite_concurrent_first_adds_share_a_membership_period() {
    use pathweft_core::group::{Event, EventBody};
    let (mut a, mut b, r) = (Peer::new("a"), Peer::new("b"), Peer::new("r"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[]).await;
    let created = request(
        &a,
        Request::GroupCreate {
            name: "Concurrent".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    let events = log_events(&a, group).await;
    let tip = Event::decode(&hex::decode(events.last().unwrap()).unwrap()).unwrap();
    let add = |admin: &Peer| {
        Event::sign(
            &admin.node().state.identity,
            *group.as_bytes(),
            &[tip.id()],
            EventBody::Add {
                identity: r.key,
                replaces: None,
                label: String::new(),
            },
        )
        .unwrap()
    };
    let mut adds = [add(&a), add(&b)];
    adds.sort_by_key(Event::id);
    let ingest = |event: &Event| Request::GroupIngest {
        group,
        contact: b.id,
        events: vec![hex::encode(event.wire())],
    };
    request(&a, ingest(&adds[1])).await;
    seed_messages(&a, group, &["between concurrent adds".into()]).await;
    let state = &a.node().state;
    assert_eq!(state.catchup_catalog_size_for_test(group, r.id).await, 1);
    request(&a, ingest(&adds[0])).await;
    let shown = request(&a, Request::GroupShow { group, start: 0 }).await;
    assert!(
        shown["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["add_event_id"] == hex::encode(adds[0].id()))
    );
    assert_eq!(state.catchup_catalog_size_for_test(group, r.id).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_cold_restart_clears_volatile_cooldown_and_cache() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["cooldown".into()]).await;
    b.node().state.catchup_trigger_test(group);
    wait_message(&b, group, "cooldown").await;
    wait_until("cooldown and digest", &b, || {
        b.node().state.catchup_cooldown_active(group, a.id)
            && b.node().state.catchup_cached_digest(group, a.id).is_some()
            && !b.node().state.catchup_has_walk(group)
    })
    .await;
    b.stop().await;
    a.stop().await;
    start(&mut b, &[&a]).await;
    speed_up(&[&b]);
    assert!(b.node().state.catchup_cached_digest(group, a.id).is_none());
    assert!(!b.node().state.catchup_cooldown_active(group, a.id));
    assert_eq!(b.node().state.catchup_history_cache_len(group), 0);
    assert_eq!(b.node().state.catchup_stats().have_asks_sent, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_group_only_supplier_after_restart() {
    let mut t = secured_trio().await;
    wait_same_log(&t.b, &t.a, t.group).await;
    wait_same_log(&t.c, &t.a, t.group).await;
    speed_up(&[&t.a, &t.b, &t.c]);
    wait_settled(&t.c, t.group).await;
    t.c.stop().await;
    let texts: Vec<String> = (0..4).map(|i| format!("scoped catchup {i}")).collect();
    seed_messages(&t.b, t.group, &texts).await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    speed_up(&[&t.a, &t.b, &t.c]);
    wait_held(&t.c, t.group, &texts).await;
    assert!(t.b.node().state.catchup_stats().syncs_sent >= 1);
    assert!(t.c.node().state.catchup_stats().syncs_received >= 1);
    // The scoped ratchet path carried the catch-up, not the personal path.
    assert_eq!(
        t.b.node().status()["group_messages"]["group_only"]["sealed"]
            .as_u64()
            .unwrap_or(0),
        0,
        "no live copy was sealed for the restart catch-up"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_scoped_supplier_hides_a_blocked_author_but_applies_their_admin_retract() {
    let t = secured_trio().await;
    let group = t.group;
    wait_same_log(&t.c, &t.a, group).await;
    speed_up(&[&t.a, &t.b, &t.c]);
    wait_settled(&t.b, group).await;
    wait_settled(&t.c, group).await;
    let admin = &t.a.node().state;
    let supplier = &t.b.node().state;
    let reader = &t.c.node().state;
    request(&t.c, Request::ContactBlock { contact: t.a.id }).await;
    let target = seed_messages(&t.b, group, &["before moderation".into()]).await[0];
    reader.catchup_trigger_test(group);
    wait_text(&t.c, group, "before moderation").await;
    wait_settled(&t.c, group).await;
    let events = t.c.events_named("group_message_received").len();
    let hidden = seed_messages(&t.a, group, &["hidden from C".into()]).await[0];
    let Sent::Saved(retract) = admin
        .groups
        .message_retract(Arc::clone(&admin.identity), group, target)
        .await
        .unwrap()
    else {
        panic!("admin could not retract the target")
    };
    let own = admin
        .groups
        .message_own_items_after(Arc::clone(&admin.identity), group, 0)
        .await
        .unwrap();
    let message = own.iter().find(|row| row.id == hidden).unwrap();
    let stored = supplier
        .groups
        .message_seed_catchup_test(
            Arc::clone(&supplier.identity),
            group,
            vec![
                SyncInput::Message(message.wire.clone()),
                SyncInput::Retract(retract.wire),
            ],
        )
        .await
        .unwrap();
    assert_eq!(stored, 2);
    let before = reader.catchup_stats().items_stored;
    reader.catchup_trigger_test(group);
    wait_until("admin proof and hidden stub from B", &t.c, || {
        reader.catchup_stats().items_stored >= before + 2
    })
    .await;
    wait_settled(&t.c, group).await;
    let rows = messages(&t.c, group).await;
    assert!(rows.iter().any(|row| row["kind"] == "hidden"
        && row["message_id"] == hex::encode(hidden)
        && row["text"].is_null()));
    assert!(rows.iter().any(|row| row["kind"] == "retracted"
        && row["message_id"] == hex::encode(target)
        && row["by_admin"] == true));
    assert_eq!(t.c.events_named("group_message_received").len(), events);
    request(&t.c, Request::ContactUnblock { contact: t.a.id }).await;
    let chat = reader
        .groups
        .chat_page(
            Arc::clone(&reader.identity),
            group,
            vec![],
            0,
            20,
            None,
            false,
        )
        .await
        .unwrap()
        .rows;
    assert_eq!(chat.len(), 1);
    assert_eq!(chat[0].id, target);
    assert!(chat[0].text.is_none());
    let snapshot = reader
        .groups
        .message_catchup_snapshot(Arc::clone(&reader.identity), group)
        .await
        .unwrap();
    assert!(snapshot.catalog.iter().all(|item| item.id != hidden));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_scoped_legacy_v1_peer_keeps_live_and_skips_catchup() {
    let t = secured_trio().await;
    wait_same_log(&t.b, &t.a, t.group).await;
    wait_same_log(&t.c, &t.a, t.group).await;
    assert!(route(&t.b, &t.c, t.group).await.ok);
    speed_up(&[&t.a, &t.b, &t.c]);
    t.b.node()
        .state
        .groupmsg
        .trust_scoped_peer_v1(t.group, t.c.id);
    t.c.node()
        .state
        .groupmsg
        .trust_scoped_peer_v1(t.group, t.b.id);
    t.b.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    t.c.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    t.b.node().state.catchup_reset_test(t.group);
    t.c.node().state.catchup_reset_test(t.group);
    let _message = send(&t.b, t.group, "v1 scoped live").await;
    timeout(Duration::from_secs(10), async {
        loop {
            if messages(&t.c, t.group)
                .await
                .iter()
                .any(|row| row["text"] == "v1 scoped live")
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    sleep(Duration::from_millis(120)).await;
    assert_eq!(t.b.node().state.catchup_stats().have_asks_sent, 0);
    assert_eq!(t.c.node().state.catchup_stats().have_asks_sent, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reply_dropped_after_recipient_removed() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["served secret".into()]).await;
    a.node().state.catchup_clear_sent_payloads();
    a.node().state.catchup_hold_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("request queued at a", &a, || {
        a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    a.node().state.catchup_hold_replies_test(false);
    sleep(Duration::from_millis(120)).await;
    assert!(
        a.node().state.catchup_sent_payloads().is_empty(),
        "reply sent after removal: {:?}",
        a.node().state.catchup_sent_payloads()
    );
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "served secret")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reply_becomes_an_empty_page_after_recipient_blocked() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["blocked secret".into()]).await;
    a.node().state.catchup_clear_sent_payloads();
    a.node().state.catchup_hold_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("request queued at a", &a, || {
        a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    request(&a, Request::ContactBlock { contact: b.id }).await;
    a.node().state.catchup_hold_replies_test(false);
    wait_until("empty page after block", &a, || {
        !a.node().state.catchup_sent_payloads().is_empty()
    })
    .await;
    let empty = pathweft_core::catalog_digest(group, b.id, &[]);
    for payload in a.node().state.catchup_sent_payloads() {
        let Payload::GroupMsgHave(GroupMsgHave::Page {
            items,
            next,
            digest,
            ..
        }) = payload
        else {
            panic!("only an empty projection may cross a block");
        };
        assert!(items.is_empty() && next.0.is_none());
        assert_eq!(digest.0, Some(empty));
    }
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "blocked secret")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_blocked_contact_gets_only_empty_replies_on_an_authenticated_link() {
    for secure in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        a.start_direct_protected(&[&b], secure).await;
        b.start_direct_protected(&[&a], secure).await;
        let group = group_of(&a, &[&b]).await;
        speed_up(&[&a, &b]);
        let sent = send(&b, group, "a signed report exists").await;
        wait_delivered(&b, group, &sent, 1).await;
        wait_text(&a, group, "a signed report exists").await;
        wait_settled(&a, group).await;
        wait_settled(&b, group).await;
        let supplier = &a.node().state;
        let reader = &b.node().state;
        let ids = seed_messages(&a, group, &["held only at A".into()]).await;
        let mut wanted = vec![
            CatchupFingerprint::new(ids[0][..16].try_into().unwrap()),
            CatchupFingerprint::new([0x31; 16]),
        ];
        wanted.sort_unstable();
        request(&a, Request::ContactBlock { contact: b.id }).await;
        supplier.catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
        supplier.catchup_clear_sent_payloads();
        let digest = pathweft_core::catalog_digest(group, b.id, &[]);
        let link = LinkContext::new(LinkBinding::for_test(42));
        let proof = pathweft_core::ScopedGroup::sign_on_link(
            &reader.identity,
            a.key,
            group,
            pathweft_core::ScopedGroupKind::Capability,
            b"",
            link.binding(),
        )
        .unwrap();
        supplier
            .received_on(
                reader
                    .identity
                    .seal(a.key, Payload::ScopedGroup(proof))
                    .unwrap(),
                Some(&link),
            )
            .await
            .unwrap();
        assert_eq!(link.authenticated_peer(group), Some(b.key));
        // An existing shared group is not permission to ask about another
        // group, and merely naming the right group on another link is insufficient.
        let before = supplier.catchup_stats().have_asks_received;
        let unrelated = Identity::generate().unwrap().id();
        let other_link = proved_link(unrelated, b.id, b.key, 43);
        for group_id in [unrelated, group] {
            let id = Uuid::new_v4();
            let ask = Payload::GroupMsgHave(GroupMsgHave::Ask {
                id,
                group_id,
                after: Required::none(),
                known: Required::none(),
            });
            let body = if secure {
                let sessions = reader.sessions.as_ref().unwrap();
                let guard = sessions.lock(a.id).await.unwrap();
                let inner = Inner::from_payload(id, &ask).unwrap().to_bytes().unwrap();
                let sealed = sessions.encrypt_locked(&guard, &inner).unwrap();
                Payload::secure(&sealed.header, &sealed.ciphertext)
            } else {
                ask
            };
            supplier
                .received_on(
                    reader.identity.seal(a.key, body).unwrap(),
                    Some(&other_link),
                )
                .await
                .unwrap();
        }
        assert_eq!(supplier.catchup_stats().have_asks_received, before);
        assert_eq!(supplier.catchup_pending_replies_len(group), 0);
        assert_eq!(supplier.catchup_pending_replies_len(unrelated), 0);
        assert!(supplier.catchup_sent_payloads().is_empty());
        let query = Payload::GroupMsgHave(GroupMsgHave::Ask {
            id: Uuid::new_v4(),
            group_id: group,
            after: Required::none(),
            known: Required::some(digest),
        });
        let want = Payload::GroupMsgWant(pathweft_core::GroupMsgWant {
            id: Uuid::new_v4(),
            group_id: group,
            ids: wanted.clone(),
        });
        let number = Payload::GroupMsgHave(GroupMsgHave::Number {
            id: Uuid::new_v4(),
            group_id: group,
        });
        for (index, payload) in [query, want, number].into_iter().enumerate() {
            let id = match &payload {
                Payload::GroupMsgHave(have) => have.id(),
                Payload::GroupMsgWant(want) => want.id,
                _ => unreachable!(),
            };
            let body = if secure {
                let sessions = reader.sessions.as_ref().unwrap();
                let guard = sessions.lock(a.id).await.unwrap();
                let inner = Inner::from_payload(id, &payload)
                    .unwrap()
                    .to_bytes()
                    .unwrap();
                let sealed = sessions.encrypt_catchup_locked(&guard, &inner).unwrap();
                Payload::secure(&sealed.header, &sealed.ciphertext)
            } else {
                payload
            };
            let packet = reader.identity.seal(a.key, body).unwrap();
            supplier.received_on(packet, Some(&link)).await.unwrap();
            wait_until("content-free reply", &a, || {
                supplier.catchup_sent_payloads().len() > index
            })
            .await;
            match (index, &supplier.catchup_sent_payloads()[index]) {
                (
                    0,
                    Payload::GroupMsgHave(GroupMsgHave::Page {
                        id: echoed,
                        state: PageState::Same,
                        digest: returned,
                        items,
                        ..
                    }),
                ) => {
                    assert_eq!(*echoed, id);
                    assert!(items.is_empty());
                    assert_eq!(returned.0, Some(digest));
                }
                (1, Payload::GroupMsgSync(sync)) => {
                    assert_eq!(sync.id, id);
                    assert!(sync.items.is_empty() && sync.deferred.is_empty());
                    assert_eq!(sync.unavailable, wanted);
                }
                (
                    2,
                    Payload::GroupMsgHave(GroupMsgHave::NumberReply {
                        id: echoed, proof, ..
                    }),
                ) => {
                    assert_eq!(*echoed, id);
                    assert!(proof.0.is_none());
                }
                _ => panic!("wrong reply to request {index} (secure={secure})"),
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reply_rebuilt_without_body_after_retract() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let ids = seed_messages(&a, group, &["retracted body".into()]).await;
    let target = hex::encode(ids[0]);
    a.node().state.catchup_clear_sent_payloads();
    a.node().state.catchup_hold_sync_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("want reply queued at a", &a, || {
        a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let retracted = request(
        &a,
        Request::GroupMessageRetract {
            group,
            target,
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(retracted["queued"], true, "{retracted}");
    cancel_outbox(&a, group).await;
    a.node().state.catchup_clear_sent_payloads();
    a.node().state.catchup_hold_sync_replies_test(false);
    wait_until("rebuilt sync reply sent", &a, || {
        !a.node().state.catchup_sent_payloads().is_empty()
    })
    .await;
    let payloads = a.node().state.catchup_sent_payloads();
    for payload in &payloads {
        if let Payload::GroupMsgSync(sync) = payload {
            for item in &sync.items {
                assert!(
                    !matches!(item, SyncItem::Message { .. }),
                    "body wire sent after retract: {sync:?}"
                );
            }
        }
    }
    sleep(Duration::from_millis(100)).await;
    let rows = messages(&b, group).await;
    assert!(
        rows.iter().all(|row| row["text"] != "retracted body"),
        "retracted body reached recipient: {rows:?}"
    );
}

async fn settled_suppliers() -> (Peer, Peer, Peer, NodeId) {
    let (mut a, mut x, mut y) = (Peer::new("a"), Peer::new("x"), Peer::new("y"));
    start(&mut a, &[&x, &y]).await;
    start(&mut x, &[&a, &y]).await;
    start(&mut y, &[&a, &x]).await;
    let group = group_of(&a, &[&x, &y]).await;
    speed_up(&[&a, &x, &y]);
    for peer in [&a, &x, &y] {
        wait_settled(peer, group).await;
    }
    let state = &a.node().state;
    wait_until("both suppliers ready", &a, || {
        state.catchup_membership_ready_test(x.id, group)
            && state.catchup_membership_ready_test(y.id, group)
    })
    .await;
    state.catchup_prefer_supplier_test(group, x.id);
    seed_messages(&y, group, &["from the other supplier".into()]).await;
    (a, x, y, group)
}

async fn unanswered_walk_with_alternate_supplier() -> (Peer, Peer, Peer, NodeId) {
    let (a, x, y, group) = settled_suppliers().await;
    let state = &a.node().state;
    state.catchup_set_answer_wait_test(Duration::from_secs(45));
    state.catchup_set_completed_cooldown_test(Duration::from_secs(60));
    x.node().state.catchup_hold_replies_test(true);
    state.catchup_trigger_test(group);
    wait_until("X has the unanswered request", &x, || {
        x.node().state.catchup_pending_replies_len(group) > 0
    })
    .await;
    (a, x, y, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_credit_timeout_wakes_the_next_supplier_without_other_traffic() {
    let (a, x, _y, group) = settled_suppliers().await;
    let state = &a.node().state;
    state.catchup_set_answer_wait_test(Duration::from_millis(100));
    state.catchup_force_wait_receive_test(Some(x.id));
    state.catchup_trigger_test(group);
    wait_until("waiting for X's credit", &a, || {
        state.catchup_walk_waiting_receive_test(group)
    })
    .await;
    timeout(
        Duration::from_secs(3),
        wait_text(&a, group, "from the other supplier"),
    )
    .await
    .expect("Y should be asked after X exhausts its attempts");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_member_returning_during_a_successful_walk_is_asked_next() {
    let (a, x, y, group) = unanswered_walk_with_alternate_supplier().await;
    let state = &a.node().state;
    let asks = state.catchup_stats().have_asks_sent;
    // Y comes back before X finishes. Process the notification now, so the test
    // cannot pass just because the worker first noticed Y after X's answer.
    state.group_network.suppress_catchup_announce_test(true);
    state.catchup_link_changed(y.id);
    wait_until("Y needs fresh membership evidence", &a, || {
        !state.catchup_membership_ready_test(y.id, group)
    })
    .await;
    state.group_network.suppress_catchup_announce_test(false);
    assert_eq!(state.catchup_stats().have_asks_sent, asks);
    x.node().state.catchup_hold_replies_test(false);
    timeout(
        Duration::from_secs(5),
        wait_text(&a, group, "from the other supplier"),
    )
    .await
    .expect("X's empty catalog should not swallow Y's reconnect");
    wait_settled(&a, group).await;
    assert_eq!(state.catchup_stats().have_asks_sent, asks + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_live_reference_reaches_the_supplier_that_has_the_missing_message() {
    let (a, x, y, group) = unanswered_walk_with_alternate_supplier().await;
    // A is already asking X. Only Y holds the older message, and A's first
    // indication that it exists comes from a live message, not a catalog.
    x.node().state.catchup_block_walks_for_test(true);
    let before = y.node().state.catchup_stats().syncs_sent;
    send(&y, group, "a follow-up citing the missed message").await;
    wait_text(&a, group, "a follow-up citing the missed message").await;
    wait_text(&x, group, "a follow-up citing the missed message").await;
    x.node().state.catchup_hold_replies_test(false);
    timeout(
        Duration::from_secs(5),
        wait_text(&a, group, "from the other supplier"),
    )
    .await
    .expect("X's complete catalog should not end the search for Y's earlier message");
    wait_settled(&a, group).await;
    assert_eq!(y.node().state.catchup_stats().syncs_sent, before + 1);
}

async fn settled_pair_with_long_cooldown() -> (Peer, Peer, NodeId) {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    for peer in [&a, &b] {
        wait_settled(peer, group).await;
        // Control ordering by holding the built reply. A retry must not replace
        // it with a fresher page, nor a compressed pair of arrivals drop it at
        // the fast fixture's 4 ms lane boundary. Pacing has its own test.
        peer.node()
            .state
            .catchup_set_answer_wait_test(Duration::from_secs(45));
        peer.node()
            .state
            .catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    }
    b.node()
        .state
        .catchup_set_completed_cooldown_test(Duration::from_secs(60));
    (a, b, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_unsent_ask_resumes_when_membership_is_ready_again() {
    let (a, b, group) = settled_pair_with_long_cooldown().await;
    let state = &b.node().state;
    seed_messages(&a, group, &["first catalog after reset".into()]).await;
    // Stop the worker between supplier selection and the first request. A
    // session change here invalidates the evidence used during selection.
    state.quiet_catchup_for_test();
    state.catchup_trigger_test(group);
    assert!(state.catchup_select_supplier_test(group).await);
    let before = state.catchup_stats();
    state.group_network.readiness_reset(a.id, group);
    state.group_network.hold_quiescence_test(true);
    state.resume_catchup_for_test();
    // A may have acknowledged a summary a moment ago and stay silent, so the
    // waiting worker has to repeat its request.
    wait_until("fresh exchange before the first Ask", &b, || {
        state.catchup_membership_ready_test(a.id, group)
            && state.catchup_stats().membership_waits > before.membership_waits
    })
    .await;
    assert_eq!(state.catchup_stats().have_asks_sent, before.have_asks_sent);
    assert_eq!(state.catchup_walk_attempts_test(group), Some(1));
    assert!(state.catchup_awaiting_id_test(group).is_none());
    // No wake-up here: the worker's tick must also recover a missed one.
    state.group_network.hold_quiescence_test(false);
    timeout(
        Duration::from_secs(5),
        wait_text(&b, group, "first catalog after reset"),
    )
    .await
    .expect("nothing was sent, so there is no answer to wait for");
    wait_settled(&b, group).await;
    assert_eq!(
        state.catchup_stats().have_asks_sent,
        before.have_asks_sent + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_unsent_want_resumes_when_membership_is_ready_again() {
    let (a, b, group) = settled_pair_with_long_cooldown().await;
    let state = &b.node().state;
    seed_messages(&a, group, &["after a readiness reset".into()]).await;
    let before = state.catchup_stats();
    a.node().state.catchup_hold_after_build_test(true);
    state.catchup_trigger_test(group);
    wait_until("catalog built before the membership reset", &a, || {
        a.node().state.catchup_after_build_waiting_test()
    })
    .await;
    // The Ask was authorized, but membership must be ready again before the
    // Want. Rule out the worker's tick, so that only A's summary can wake it.
    state.catchup_set_worker_tick_test(Duration::from_secs(60));
    state.group_network.suppress_catchup_announce_test(true);
    state.group_network.hold_quiescence_test(true);
    state.group_network.readiness_reset(a.id, group);
    a.node().state.catchup_hold_after_build_test(false);
    wait_until("membership holds the unsent Want", &b, || {
        state.catchup_stats().have_pages_received > before.have_pages_received
            && state.catchup_waiting_for_membership_test(group)
    })
    .await;
    assert_eq!(state.catchup_stats().wants_sent, before.wants_sent);
    assert!(state.catchup_awaiting_id_test(group).is_none());
    state.group_network.hold_quiescence_test(false);
    a.node().state.group_network.announce(b.id, group);
    timeout(
        Duration::from_secs(5),
        wait_text(&b, group, "after a readiness reset"),
    )
    .await
    .expect("A's matching summary must resume the walk where it stopped");
    state.catchup_set_worker_tick_test(Duration::from_millis(4));
    state.group_network.suppress_catchup_announce_test(false);
    wait_settled(&b, group).await;
    let after = state.catchup_stats();
    assert_eq!(after.have_asks_sent, before.have_asks_sent + 1);
    assert_eq!(after.wants_sent, before.wants_sent + 1);
    assert_eq!(after.syncs_received, before.syncs_received + 1);
}

/// A reader with three members it can ask, all settled. Each request counts once: no retries,
/// and no lane drops under load.
async fn settled_reader_with_three_suppliers() -> (Peer, [Peer; 3], NodeId) {
    let mut reader = Peer::new("reader");
    let mut suppliers = [Peer::new("x"), Peer::new("y"), Peer::new("z")];
    for peer in &mut suppliers {
        start(peer, &[&reader]).await;
    }
    let contacts = suppliers.each_ref();
    start(&mut reader, &contacts).await;
    let group = group_of(&reader, &contacts).await;
    speed_up(&[&reader, contacts[0], contacts[1], contacts[2]]);
    for peer in [&reader, contacts[0], contacts[1], contacts[2]] {
        wait_settled(peer, group).await;
        let state = &peer.node().state;
        state.catchup_set_answer_wait_test(Duration::from_secs(45));
        state.catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    }
    (reader, suppliers, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_ready_members_go_before_an_unasked_one_waiting_for_membership() {
    let (reader, suppliers, group) = settled_reader_with_three_suppliers().await;
    let contacts = suppliers.each_ref();
    for peer in contacts {
        seed_messages(peer, group, &[format!("held by {}", peer.name)]).await;
    }
    let asked = || contacts.map(|peer| peer.node().state.catchup_stats().have_asks_received);
    let before = asked();
    // All three return in one readiness trigger. Select one with the worker
    // stopped, then close that member's gate before anything is sent.
    let state = &reader.node().state;
    state.groupmsg.quiet_catchup.store(true, Ordering::Relaxed);
    for peer in contacts {
        state.catchup_link_changed(peer.id);
    }
    timeout(Duration::from_secs(20), async {
        while !state.catchup_has_walk(group) {
            state.catchup_select_supplier_test(group).await;
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("one of the returning members is ready");
    let waiting = state.catchup_walk_supplier_test(group).unwrap();
    state.group_network.hold_quiescence_for_test(Some(waiting));
    state.resume_catchup_for_test();
    for peer in contacts.iter().filter(|peer| peer.id != waiting) {
        timeout(
            Duration::from_secs(10),
            wait_text(&reader, group, &format!("held by {}", peer.name)),
        )
        .await
        .expect("a ready member must not wait for the selected one");
    }
    for (peer, (now, before)) in contacts.iter().zip(asked().iter().zip(before)) {
        assert_eq!(now - before, u64::from(peer.id != waiting), "{}", peer.name);
    }
    // Three passes are allowed. The visit in which nothing was asked used none,
    // so the waiting member still gets its turn in the same trigger.
    assert!(!state.catchup_settled_test(group));
    state.group_network.hold_quiescence_for_test(None);
    wait_settled(&reader, group).await;
    assert_eq!(messages(&reader, group).await.len(), 3);
    assert_eq!(asked(), before.map(|count| count + 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_ready_member_takes_over_after_one_answer_wait_for_membership() {
    let (a, x, y, group) = settled_suppliers().await;
    share_first_signed_item(&y, &x, group).await;
    let state = &a.node().state;
    state.catchup_set_answer_wait_test(Duration::from_secs(45));
    x.node().state.catchup_hold_after_build_test(true);
    state.catchup_trigger_test(group);
    wait_until("X built its catalog", &x, || {
        x.node().state.catchup_after_build_waiting_test()
    })
    .await;
    let wants = x.node().state.catchup_stats().wants_received;
    let asks = y.node().state.catchup_stats().have_asks_received;
    state.group_network.hold_quiescence_for_test(Some(x.id));
    x.node().state.catchup_hold_after_build_test(false);
    wait_until("the Want waits for X's membership", &a, || {
        state.catchup_waiting_for_membership_test(group)
    })
    .await;
    // X's catalog is worth keeping for the length of one answer wait.
    sleep(Duration::from_millis(120)).await;
    assert_eq!(state.catchup_walk_supplier_test(group), Some(x.id));
    assert_eq!(y.node().state.catchup_stats().have_asks_received, asks);
    state.catchup_set_answer_wait_test(Duration::from_secs(1));
    timeout(
        Duration::from_secs(10),
        wait_text(&a, group, "from the other supplier"),
    )
    .await
    .expect("Y is ready and holds the same message");
    assert_eq!(x.node().state.catchup_stats().wants_received, wants);
    // X was not finished, so its catalog is checked again once it is ready.
    let asks = x.node().state.catchup_stats().have_asks_received;
    assert!(!state.catchup_settled_test(group));
    state.group_network.hold_quiescence_for_test(None);
    wait_settled(&a, group).await;
    assert!(x.node().state.catchup_stats().have_asks_received > asks);
    assert_eq!(messages(&a, group).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_request_held_back_for_credit_does_not_count_as_asked() {
    let (a, x, y, group) = settled_suppliers().await;
    let state = &a.node().state;
    state.catchup_set_answer_wait_test(Duration::from_secs(45));
    // Take each step here and choose its time, so nothing depends on the machine's speed.
    state.catchup_stop_worker_test(true);
    state.catchup_trigger_test(group);
    assert!(state.catchup_select_supplier_test(group).await);
    assert_eq!(state.catchup_walk_supplier_test(group), Some(x.id));
    let asks = state.catchup_stats().have_asks_sent;
    state.catchup_force_wait_receive_test(Some(x.id));
    state
        .catchup_drive_walk_test(group, tokio::time::Instant::now())
        .await;
    assert!(state.catchup_walk_waiting_receive_test(group));
    // X's membership is reset while the request waits. The credit deadline adds an attempt, but
    // X has still been asked nothing.
    state.group_network.hold_quiescence_for_test(Some(x.id));
    let late = tokio::time::Instant::now() + Duration::from_secs(45);
    state.catchup_drive_walk_test(group, late).await;
    assert_eq!(state.catchup_stats().have_asks_sent, asks);
    assert_eq!(
        state.catchup_walk_supplier_test(group),
        Some(y.id),
        "Y is ready, so A must not wait for X a second time"
    );
    state.catchup_force_wait_receive_test(None);
    state.catchup_stop_worker_test(false);
    wait_text(&a, group, "from the other supplier").await;
    // That visit used up no pass: X still gets its turn in the same trigger.
    let asks = x.node().state.catchup_stats().have_asks_received;
    assert!(!state.catchup_settled_test(group));
    state.group_network.hold_quiescence_for_test(None);
    wait_settled(&a, group).await;
    assert!(x.node().state.catchup_stats().have_asks_received > asks);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_number_check_does_not_restart_the_membership_wait() {
    let (reader, suppliers, group) = settled_reader_with_three_suppliers().await;
    let state = &reader.node().state;
    for peer in &suppliers {
        peer.node().state.catchup_hold_replies_test(true);
    }
    wait_until("all three members ready", &reader, || {
        suppliers
            .iter()
            .all(|peer| state.catchup_membership_ready_test(peer.id, group))
    })
    .await;
    // Take each step here and choose its time, so nothing depends on the machine's speed.
    state.catchup_stop_worker_test(true);
    state.catchup_trigger_test(group);
    assert!(state.catchup_select_supplier_test(group).await);
    let supplier = || state.catchup_walk_supplier_test(group).unwrap();
    let first = supplier();
    state
        .catchup_drive_walk_test(group, tokio::time::Instant::now())
        .await;
    assert!(state.catchup_awaiting_id_test(group).is_some());
    // The first member does not answer in time, and its membership is no longer ready for the
    // second attempt.
    state.group_network.hold_quiescence_for_test(Some(first));
    let (wait, step) = (Duration::from_secs(45), Duration::from_secs(1));
    let since = tokio::time::Instant::now() + wait;
    state.catchup_drive_walk_test(group, since).await;
    assert!(state.catchup_waiting_for_membership_test(group));
    // A number check has priority on that link for a part of the wait.
    state.catchup_force_number_priority_test(Some(first));
    state.catchup_drive_walk_test(group, since + step).await;
    state.catchup_force_number_priority_test(None);
    state
        .catchup_drive_walk_test(group, since + wait - step)
        .await;
    assert_eq!(supplier(), first);
    state.catchup_drive_walk_test(group, since + wait).await;
    let second = supplier();
    assert_ne!(
        second, first,
        "one answer wait has passed, the number check included"
    );
    // Nothing was asked of the second member yet, so it does not keep the walk either.
    state.group_network.hold_quiescence_for_test(Some(second));
    state.catchup_drive_walk_test(group, since + wait).await;
    assert!(![first, second].contains(&supplier()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_live_reference_outlives_a_catalog_built_before_the_gap() {
    let (a, b, group) = settled_pair_with_long_cooldown().await;
    let state = &b.node().state;
    let pages = state.catchup_stats().have_pages_received;
    a.node().state.catchup_hold_after_build_test(true);
    state.catchup_trigger_test(group);
    wait_until("A built its empty catalog", &a, || {
        a.node().state.catchup_after_build_waiting_test()
    })
    .await;
    seed_messages(&a, group, &["behind the cursor".into()]).await;
    let live = send(&a, group, "a live follow-up").await;
    wait_text(&b, group, "a live follow-up").await;
    wait_delivered(&a, group, &live, 1).await;
    assert!(state.catchup_has_walk(group));
    a.node().state.catchup_hold_after_build_test(false);
    timeout(
        Duration::from_secs(5),
        wait_text(&b, group, "behind the cursor"),
    )
    .await
    .expect("the earlier page cannot cover the new gap");
    wait_settled(&b, group).await;
    assert_eq!(state.catchup_stats().have_pages_received, pages + 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_live_reference_to_a_held_message_preserves_cooldown() {
    let (a, b, group) = settled_pair_with_long_cooldown().await;
    let state = &b.node().state;
    seed_messages(&a, group, &["already here".into()]).await;
    state.catchup_trigger_test(group);
    wait_text(&b, group, "already here").await;
    wait_settled(&b, group).await;
    assert!(state.catchup_cached_digest(group, a.id).is_some());
    // Keep a redundant pass from finishing and hiding a reset cooldown.
    state.catchup_block_walks_for_test(true);
    send(&a, group, "a live reply to a held item").await;
    wait_text(&b, group, "a live reply to a held item").await;
    wait_until("B refreshed the held set", &b, || {
        state.catchup_cached_digest(group, a.id).is_none()
    })
    .await;
    assert!(state.catchup_cooldown_active(group, a.id));
    assert!(state.catchup_settled_test(group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_live_reference_over_a_relay_waits_for_the_direct_link() {
    let (a, b, group) = settled_pair_with_long_cooldown().await;
    let mut relay = Peer::new("relay");
    start_peer_config(&mut relay, |cfg| {
        cfg.protected_links = true;
        cfg.public_relay = true;
        cfg.routes = [&a, &b]
            .map(|peer| Route {
                destination: peer.id,
                via: peer.addr,
                expected_peer: None,
            })
            .into();
    })
    .await;
    let state = &b.node().state;
    state.catchup_trigger_test(group);
    wait_settled(&b, group).await;
    assert!(state.catchup_cooldown_active(group, a.id));
    let asks = state.catchup_stats().have_asks_sent;

    // A personal link is anonymous; only the public relay has a pinned hop key.
    let route = |to: &Peer, via: &Peer| Request::Route {
        to: to.id,
        via: via.addr,
        expected_peer: (to.id != via.id).then_some(via.key),
    };
    request(&a, route(&b, &relay)).await;
    request(&b, route(&a, &relay)).await;
    assert!(!state.group_route_exists(a.id));
    seed_messages(&a, group, &["missed before the relay".into()]).await;
    let live = send(&a, group, "relayed follow-up").await;
    wait_text(&b, group, "relayed follow-up").await;
    wait_delivered(&a, group, &live, 1).await;
    wait_settled(&b, group).await;
    assert_eq!(state.catchup_stats().have_asks_sent, asks);
    assert_eq!(messages(&b, group).await.len(), 1);

    request(&a, route(&b, &b)).await;
    request(&b, route(&a, &a)).await;
    timeout(
        Duration::from_secs(5),
        wait_text(&b, group, "missed before the relay"),
    )
    .await
    .expect("a new gap should be checked as soon as A is directly reachable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_loss_of_the_direct_link_releases_an_outstanding_walk() {
    let (a, x, y, group) = unanswered_walk_with_alternate_supplier().await;
    let state = &a.node().state;
    // Replace X's direct route with a relay, then deliver the adapter close notification.
    // The open walk cannot get its answer now, but Y is already available.
    state
        .router
        .lock()
        .unwrap()
        .set_route(
            x.id,
            RouteHop {
                via: y.addr,
                expected_peer: Some(y.key),
                adapter_id: None,
            },
        )
        .unwrap();
    assert!(!state.group_route_exists(x.id));
    state.catchup_link_changed(x.id);
    timeout(
        Duration::from_secs(5),
        wait_text(&a, group, "from the other supplier"),
    )
    .await
    .expect("the closed link should not hold up Y for the 45-second answer window");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reconnect_during_cooldown_runs_once_when_the_wait_ends() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let state = &b.node().state;
    state.catchup_set_completed_cooldown_test(Duration::from_secs(1));
    state.catchup_trigger_test(group);
    wait_settled(&b, group).await;
    let asks = state.catchup_stats().have_asks_sent;
    seed_messages(&a, group, &["briefly away".into()]).await;
    assert!(state.catchup_cooldown_active(group, a.id));
    // Two quick reach notifications should coalesce. No live copy or later reconnect
    // will wake the worker after the cooldown elapses.
    state.catchup_link_changed(a.id);
    state.catchup_link_changed(a.id);
    sleep(Duration::from_millis(100)).await;
    assert_eq!(state.catchup_stats().have_asks_sent, asks);
    wait_text(&b, group, "briefly away").await;
    wait_settled(&b, group).await;
    assert_eq!(state.catchup_stats().have_asks_sent, asks + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_failed_cooldown_holds_after_reconnect_and_show() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    b.node()
        .state
        .catchup_set_failed_cooldown_test(Duration::from_secs(5));
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_millis(80));
    seed_messages(&a, group, &["never answered".into()]).await;
    // A receives requests but never answers, so B's three attempts time out.
    a.node().state.catchup_hold_replies_test(true);
    let asks_before = b.node().state.catchup_stats().have_asks_sent;
    b.node().state.catchup_trigger_test(group);
    wait_until("failed cooldown", &b, || {
        b.node().state.catchup_cooldown_active(group, a.id)
    })
    .await;
    let asks = b.node().state.catchup_stats().have_asks_sent;
    assert_eq!(
        asks - asks_before,
        3,
        "three attempts before the failed cooldown (before={asks_before}, after={asks})"
    );
    for _ in 0..4 {
        request(&b, Request::GroupShow { group, start: 0 }).await;
    }
    sleep(Duration::from_millis(60)).await;
    assert!(b.node().state.catchup_cooldown_active(group, a.id));
    assert_eq!(b.node().state.catchup_stats().have_asks_sent, asks);
    // Reconnect A while B stays inside the cooldown; the membership summary must not clear it
    // or start a walk.
    a.stop().await;
    // A can send its only startup summary before start() returns.
    let received = || {
        b.node().state.group_network.status()["summaries_received"]
            .as_u64()
            .unwrap()
    };
    let summaries_before = received();
    start(&mut a, &[&b]).await;
    // B answers one capability probe per contact every ten seconds, and the last one may have
    // been a moment ago. That wait is not what this test is about.
    a.node().state.groupmsg.set_support_version(b.id, 2);
    let restarted = &a.node().state.group_network;
    timeout(Duration::from_secs(5), async {
        while restarted.have_sent.load(Ordering::Relaxed) == 0 || received() <= summaries_before {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("reconnected supplier shares a membership summary");
    sleep(Duration::from_millis(150)).await;
    assert!(
        b.node().state.catchup_cooldown_active(group, a.id),
        "reconnect cleared the failed cooldown"
    );
    assert_eq!(
        b.node().state.catchup_stats().have_asks_sent,
        asks,
        "reconnect started a walk during the failed cooldown"
    );
    assert!(!b.node().state.catchup_has_walk(group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_repeated_show_does_not_reset_a_walk() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["walk in progress".into()]).await;
    a.node().state.catchup_hold_replies_test(true);
    // Keep the first Ask outstanding while the Show requests run, even under load.
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node().state.catchup_trigger_test(group);
    wait_until("walk awaiting a", &b, || {
        b.node().state.catchup_has_walk(group) && b.node().state.catchup_stats().have_asks_sent >= 1
    })
    .await;
    let asks = b.node().state.catchup_stats().have_asks_sent;
    for _ in 0..5 {
        request(&b, Request::GroupShow { group, start: 0 }).await;
    }
    sleep(Duration::from_millis(80)).await;
    assert!(
        b.node().state.catchup_has_walk(group),
        "a Show killed the walk"
    );
    assert_eq!(
        b.node().state.catchup_stats().have_asks_sent,
        asks,
        "a Show restarted the walk"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_membership_exchange_precedes_messages() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_until("initial catch-up settled on b", &b, || {
        b.node().state.catchup_settled_test(group)
    })
    .await;
    seed_messages(&a, group, &["after membership".into()]).await;
    let asks_before = b.node().state.catchup_stats().have_asks_sent;
    // A summary still on its way from the setup would count as fresh evidence after the reset.
    let (of_a, of_b) = (&a.node().state.group_network, &b.node().state.group_network);
    wait_until("setup summaries drained", &b, || {
        of_a.summaries_drained_with(of_b)
    })
    .await;
    b.node().state.group_network.readiness_reset(a.id, group);
    b.node().state.group_network.hold_quiescence_test(true);
    let summaries_before = b.node().status()["group_network"]["summaries_sent"]
        .as_u64()
        .unwrap_or(0);
    b.node().state.catchup_trigger_test(group);
    wait_until("catch-up waiting on membership", &b, || {
        b.node().state.catchup_stats().membership_waits >= 1
    })
    .await;
    wait_until("announcement sent while waiting", &b, || {
        b.node().status()["group_network"]["summaries_sent"]
            .as_u64()
            .unwrap_or(0)
            > summaries_before
    })
    .await;
    sleep(Duration::from_millis(60)).await;
    assert_eq!(
        b.node().state.catchup_stats().have_asks_sent,
        asks_before,
        "catch-up messaged before membership exchange completed"
    );
    assert!(messages(&b, group).await.is_empty());
    b.node().state.group_network.hold_quiescence_test(false);
    wait_text(&b, group, "after membership").await;
    assert!(b.node().state.catchup_stats().have_asks_sent > asks_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_unavailable_supplier_rotates_within_same_trigger() {
    let (mut a, mut x, mut y) = (Peer::new("a"), Peer::new("x"), Peer::new("y"));
    start(&mut a, &[&x, &y]).await;
    start(&mut x, &[&a, &y]).await;
    start(&mut y, &[&a, &x]).await;
    let group = group_of(&a, &[&x, &y]).await;
    speed_up(&[&a, &x, &y]);
    wait_settled(&a, group).await;
    wait_settled(&x, group).await;
    wait_settled(&y, group).await;
    recover_after_unavailable(&a, &x, &y, group).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_unchanged_middle_catalog_does_not_hide_the_last_supplier() {
    let mut reader = Peer::new("reader");
    let mut suppliers = [Peer::new("x"), Peer::new("y"), Peer::new("z")];
    // Rotation follows member id. Only the reader has routes to other members.
    suppliers.sort_by_key(|peer| peer.id);
    for peer in &mut suppliers {
        start(peer, &[&reader]).await;
    }
    let [first, middle, last] = &suppliers;
    let contacts = [first, middle, last];
    start(&mut reader, &contacts).await;
    let group = group_of(&reader, &contacts).await;
    speed_up(&[&reader, first, middle, last]);
    for peer in [&reader, first, middle, last] {
        wait_settled(peer, group).await;
    }
    let state = &reader.node().state;
    wait_until("all suppliers ready", &reader, || {
        contacts
            .iter()
            .all(|peer| state.catchup_membership_ready_test(peer.id, group))
    })
    .await;
    state.catchup_prefer_supplier_test(group, middle.id);
    state.catchup_trigger_test(group);
    wait_settled(&reader, group).await;
    assert!(state.catchup_cached_digest(group, middle.id).is_some());
    middle.node().state.catchup_clear_sent_payloads();
    let asks = state.catchup_stats().have_asks_sent;
    recover_after_unavailable(&reader, first, last, group).await;
    assert_eq!(state.catchup_stats().have_asks_sent - asks, 3);
    assert!(
        middle
            .node()
            .state
            .catchup_sent_payloads()
            .iter()
            .any(|payload| {
                matches!(
                    payload,
                    Payload::GroupMsgHave(GroupMsgHave::Page {
                        state: PageState::Same,
                        ..
                    })
                )
            })
    );
}

async fn share_first_signed_item(y: &Peer, x: &Peer, group: NodeId) {
    let own = y
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&y.node().state.identity), group, 0)
        .await
        .unwrap();
    let wire = own[0].wire.clone();
    let seeded = x
        .node()
        .state
        .groups
        .message_seed_catchup_test(
            Arc::clone(&x.node().state.identity),
            group,
            vec![SyncInput::Message(wire)],
        )
        .await
        .unwrap();
    assert_eq!(seeded, 1);
}

async fn recover_after_unavailable(a: &Peer, x: &Peer, y: &Peer, group: NodeId) {
    // Y authors the item and X receives the same signed wire, so both suppliers have it.
    let text = "held by y".to_owned();
    seed_messages(y, group, std::slice::from_ref(&text)).await;
    share_first_signed_item(y, x, group).await;
    // X is preferred first; it sends the page, then its Sync reply is held while its store is
    // emptied, so it answers `unavailable` and the pass must rotate to Y in the same trigger.
    a.node().state.catchup_prefer_supplier_test(group, x.id);
    x.node().state.catchup_hold_sync_replies_test(true);
    let pages = x.node().state.catchup_stats().have_pages_sent;
    a.node().state.catchup_trigger_test(group);
    wait_until("x sync reply queued", x, || {
        x.node().state.catchup_stats().have_pages_sent > pages
            && x.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    assert!(messages(a, group).await.is_empty());
    let store = x
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    std::fs::rename(&store, store.with_extension("bak")).unwrap();
    let y_syncs_before = y.node().state.catchup_stats().syncs_sent;
    let x_asks_before = x.node().state.catchup_stats().have_asks_received;
    x.node().state.catchup_hold_sync_replies_test(false);
    wait_settled(a, group).await;
    assert!(
        messages(a, group)
            .await
            .iter()
            .any(|row| row["text"] == text),
        "the last supplier was skipped after an earlier member could not supply the item"
    );
    assert!(x_asks_before >= 1, "X was asked first");
    assert!(
        y.node().state.catchup_stats().syncs_sent > y_syncs_before,
        "Y served the item in the same trigger"
    );
    wait_until("Y digest cached", a, || {
        a.node().state.catchup_cached_digest(group, y.id).is_some()
    })
    .await;
    assert!(
        a.node().state.catchup_cached_digest(group, x.id).is_none(),
        "a supplier excluded for an unresolved id must not get a cached digest"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_walk_survives_three_mid_walk_timeouts() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_millis(150));
    let texts: Vec<String> = (0..40).map(|index| format!("page item {index}")).collect();
    seed_messages(&a, group, &texts).await;
    wait_settled(&b, group).await;
    for _ in 0..3 {
        a.node().state.catchup_drop_next_continuation_reply_test();
    }
    b.node().state.catchup_trigger_test(group);
    timeout(Duration::from_secs(20), async {
        loop {
            let page = request(&b, Request::GroupMessages { group, start: 0 }).await;
            if page["total"].as_u64() == Some(texts.len() as u64) {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "walk ended after mid-walk timeouts: {:?} {}",
            b.node().state.catchup_stats(),
            b.node().status()["group_messages"]
        )
    });
    assert!(b.node().state.catchup_stats().have_pages_received >= 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_final_refusal_survives_link_flap_own_author() {
    // Own-authored item: B's own message is held by A, missing on B. B refuses it once and a
    // link flap plus a new A message must not make B pull its own item again.
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let message = send(&b, group, "own item").await;
    wait_text(&a, group, "own item").await;
    wait_delivered(&b, group, &message, 1).await;
    wait_settled(&b, group).await;
    b.stop().await;
    let b_store = b
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    let _ = std::fs::remove_file(&b_store);
    start(&mut b, &[&a]).await;
    speed_up(&[&a, &b]);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_until("own-authored refusal", &b, || {
        b.node().state.catchup_stats().own_refused >= 1 && !b.node().state.catchup_has_walk(group)
    })
    .await;
    wait_settled(&b, group).await;
    let own_refused = b.node().state.catchup_stats().own_refused;
    let wants_before = b.node().state.catchup_stats().wants_sent;
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "own item"),
        "own item restored"
    );
    // Link flap: A restarts and adds an unrelated message. The new catalog forces a page walk
    // that lists B's own fingerprint again, but the persisted final refusal skips the Want.
    a.stop().await;
    start(&mut a, &[&b]).await;
    speed_up(&[&a, &b]);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_settled(&a, group).await;
    seed_messages(&a, group, &["from a".into()]).await;
    wait_settled(&b, group).await;
    b.node().state.catchup_trigger_test(group);
    wait_text(&b, group, "from a").await;
    wait_settled(&b, group).await;
    assert_eq!(
        b.node().state.catchup_stats().own_refused,
        own_refused,
        "own item was requested again after the link flap"
    );
    assert_eq!(
        b.node().state.catchup_stats().wants_sent - wants_before,
        1,
        "only the unrelated new message is pulled"
    );
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "own item"),
        "own item restored after link flap"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_removed_author_waits_through_a_link_flap_then_a_signed_reference_recovers_it() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    speed_up(&[&a, &b, &c]);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    wait_settled(&c, group).await;
    // Keep B's automatic catch-up off while C authors the item and A removes C, so B's log
    // already excludes C before B first pulls the item. A's removal still reaches B through the
    // normal membership-log path.
    b.node().state.quiet_catchup_for_test();
    let text = "from removed".to_owned();
    seed_messages(&c, group, std::slice::from_ref(&text)).await;
    let own = c
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&c.node().state.identity), group, 0)
        .await
        .unwrap();
    let wire = own[0].wire.clone();
    let fingerprint = GroupMessage::decode(&wire, *group.as_bytes())
        .unwrap()
        .signed()
        .fingerprint();
    let seeded = a
        .node()
        .state
        .groups
        .message_seed_catchup_test(
            Arc::clone(&a.node().state.identity),
            group,
            vec![SyncInput::Message(wire)],
        )
        .await
        .unwrap();
    assert_eq!(seeded, 1);
    request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_same_log(&b, &a, group).await;
    wait_settled(&a, group).await;
    let receipts = b.node().status()["group_messages"]["receipts_sent"].clone();
    b.node().state.resume_catchup_for_test();
    wait_until("removed-author refusal", &b, || {
        !b.events_named("group_msg_gap").is_empty()
    })
    .await;
    assert_eq!(b.node().state.catchup_stats().witness_waits, 1);
    let gaps = b.events_named("group_msg_gap");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["details"]["group_id"], json!(group));
    assert_eq!(
        gaps[0]["details"]["missing_fps"],
        json!([hex::encode(fingerprint)])
    );
    let wants = b.node().state.catchup_stats().wants_sent;
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "from removed"),
        "removed author item restored"
    );
    a.stop().await;
    start(&mut a, &[&b]).await;
    speed_up(&[&a, &b]);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    b.node().state.catchup_trigger_test(group);
    wait_settled(&b, group).await;
    assert_eq!(b.node().state.catchup_stats().wants_sent, wants);
    assert_eq!(b.events_named("group_msg_gap").len(), 1);
    // A's next signed message cites C. B first pulls that message, then
    // automatically re-requests C's item once the citation is committed.
    seed_messages(&a, group, &["after removal".into()]).await;
    b.node().state.catchup_trigger_test(group);
    wait_text(&b, group, "after removal").await;
    wait_text(&b, group, "from removed").await;
    wait_settled(&b, group).await;
    assert_eq!(b.node().state.catchup_stats().witness_waits, 1);
    assert_eq!(b.events_named("group_msg_gap").len(), 1);
    assert_eq!(
        b.node().status()["group_messages"]["receipts_sent"],
        receipts
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_pair_waits_for_the_proof_citation_and_hides_a_blocked_authors_gap() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    speed_up(&[&a, &b, &c]);
    for peer in [&a, &b, &c] {
        wait_settled(peer, group).await;
        peer.node().state.quiet_catchup_for_test();
    }
    let author = &c.node().state;
    let supplier = &a.node().state;
    let reader = &b.node().state;
    let Sent::Saved(original) = author
        .groups
        .message_send(
            Arc::clone(&author.identity),
            group,
            "removed and retracted".into(),
        )
        .await
        .unwrap()
    else {
        panic!("send refused")
    };
    let message = GroupMessage::decode(&original.wire, *group.as_bytes()).unwrap();
    let Sent::Saved(proof) = author
        .groups
        .message_retract(Arc::clone(&author.identity), group, original.id)
        .await
        .unwrap()
    else {
        panic!("retract refused")
    };
    let proof_fp = Retract::decode(&proof.wire, *group.as_bytes())
        .unwrap()
        .signed()
        .fingerprint();
    let cite = |seq, fp, text: &str| {
        let signed = GroupMessage::sign(
            &supplier.identity,
            *group.as_bytes(),
            seq,
            &[fp],
            &message.signed().header().log_tips,
            [seq as u8; 16],
            text,
        )
        .unwrap();
        SyncInput::Message(signed.wire().to_vec())
    };
    let target_fp = message.signed().fingerprint();
    let first = cite(1, target_fp, "saw only the message");
    supplier
        .groups
        .message_seed_catchup_test(
            Arc::clone(&supplier.identity),
            group,
            vec![
                SyncInput::Message(original.wire),
                first.clone(),
                SyncInput::Retract(proof.wire),
            ],
        )
        .await
        .unwrap();
    reader
        .groups
        .message_seed_catchup_test(Arc::clone(&reader.identity), group, vec![first])
        .await
        .unwrap();
    request(&b, Request::ContactBlock { contact: c.id }).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_same_log(&b, &a, group).await;
    supplier.resume_catchup_for_test();
    reader.resume_catchup_for_test();
    // Both the paired target and the standalone proof need C's retract witnessed.
    wait_until("both proof refusals", &b, || {
        reader.catchup_stats().witness_waits >= 2
    })
    .await;
    wait_settled(&b, group).await;
    assert!(b.events_named("group_msg_gap").is_empty());
    assert_eq!(messages(&b, group).await.len(), 1);
    for (seq, fp, text) in [
        (2, target_fp, "same target again"),
        (3, proof_fp, "saw the proof"),
    ] {
        supplier
            .groups
            .message_seed_catchup_test(
                Arc::clone(&supplier.identity),
                group,
                vec![cite(seq, fp, text)],
            )
            .await
            .unwrap();
        reader.catchup_trigger_test(group);
        wait_text(&b, group, text).await;
        wait_settled(&b, group).await;
        assert_eq!(
            reader.catchup_stats().witness_waits,
            2,
            "retried without proof"
        );
        assert!(b.events_named("group_msg_gap").is_empty());
        let rows = messages(&b, group).await;
        let target = rows
            .iter()
            .find(|row| row["message_id"] == hex::encode(original.id));
        if seq == 2 {
            assert!(target.is_none());
        } else {
            let target = target.expect("the committed citation must unlock the pair");
            assert_eq!(target["kind"], "hidden");
            assert!(target["text"].is_null());
            assert_eq!(target["retracted_by"], json!(c.id));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_reports_a_verified_post_join_watermark_gap_only_once() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    b.node().state.quiet_catchup_for_test();
    seed_messages(&b, group, &["retained".into()]).await;
    // Model a completed local eviction of sequence one without a retained stub.
    let path = b
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["floors"][a.id.to_string()] = json!(1);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    seed_messages(&a, group, &["below the floor".into()]).await;
    let reader = &b.node().state;
    reader.resume_catchup_for_test();
    reader.catchup_trigger_test(group);
    wait_until("verified floor gap", &b, || {
        !b.events_named("group_msg_gap").is_empty()
    })
    .await;
    let gap = &b.events_named("group_msg_gap")[0]["details"];
    assert_eq!(gap["missing_seqs"], json!([{"author":a.id,"seq":1}]));
    assert_eq!(gap["why"], "below_watermark");
    seed_messages(&a, group, &["next item".into()]).await;
    reader.catchup_trigger_test(group);
    wait_text(&b, group, "next item").await;
    wait_settled(&b, group).await;
    assert_eq!(b.events_named("group_msg_gap").len(), 1);
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "below the floor")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_live_delivery_continues_during_a_walk() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["older item".into()]).await;
    a.node().state.catchup_hold_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("walk awaiting a", &b, || {
        b.node().state.catchup_has_walk(group)
            && a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let _ = send(&a, group, "live during walk").await;
    timeout(Duration::from_secs(5), async {
        loop {
            if messages(&b, group)
                .await
                .iter()
                .any(|row| row["text"] == "live during walk")
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("live delivery waited behind an in-progress catch-up walk");
    a.node().state.catchup_hold_replies_test(false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_timing_constants_lane_pacing_and_want_limit() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = Identity::generate().unwrap().id();
    let state = &a.node().state;
    let (answer, lane, sync, failed) = state.catchup_default_timing_test();
    assert_eq!(answer, Duration::from_secs(45));
    assert_eq!(lane, Duration::from_secs(10));
    assert_eq!(sync, Duration::from_secs(10));
    assert_eq!(failed, Duration::from_secs(60 * 60));
    // Crossing walks must accept an ask and a reply immediately, while a second
    // frame in either lane is paced. Both lanes still share the hourly budget.
    let ask = Payload::GroupMsgHave(GroupMsgHave::Ask {
        id: Uuid::new_v4(),
        group_id: group,
        after: Required(None),
        known: Required(None),
    });
    let page = Payload::GroupMsgHave(GroupMsgHave::Page {
        id: Uuid::new_v4(),
        group_id: group,
        after: Required(None),
        next: Required(None),
        state: PageState::Page,
        items: vec![],
        digest: Required::some(CatalogDigest::new([0x55; 32])),
    });
    assert!(state.catchup_inbound_allow_test(b.id, group, &ask));
    assert!(state.catchup_inbound_allow_test(b.id, group, &page));
    assert!(!state.catchup_inbound_allow_test(b.id, group, &ask));
    assert!(!state.catchup_inbound_allow_test(b.id, group, &page));
    state.catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    for index in 2..200 {
        let payload = if index % 2 == 0 { &ask } else { &page };
        assert!(state.catchup_inbound_allow_test(b.id, group, payload));
    }
    assert!(!state.catchup_inbound_allow_test(b.id, group, &ask));
    assert!(!state.catchup_inbound_allow_test(b.id, group, &page));
    // 120 Want slots per pair and group per hour, then the earliest slot's deadline.
    for _ in 0..120 {
        assert!(
            state
                .catchup_reserve_outbound_test(
                    b.id,
                    group,
                    crate::node::groupmsg::Lane::Want,
                    false
                )
                .is_ok()
        );
    }
    let wait = state
        .catchup_reserve_outbound_test(b.id, group, crate::node::groupmsg::Lane::Want, false)
        .expect_err("the 121st Want is over the hourly limit");
    assert!(
        wait > Duration::from_secs(3500) && wait <= Duration::from_secs(3600),
        "the over-limit Want waits for the first hourly slot to expire: {wait:?}"
    );
    // The last eight Have slots are kept for retries and number reports: normal list frames stop
    // at 192, while retries can use up to 200.
    let group_have = Identity::generate().unwrap().id();
    for _ in 0..192 {
        assert!(
            state
                .catchup_reserve_outbound_test(
                    b.id,
                    group_have,
                    crate::node::groupmsg::Lane::HaveAsk,
                    false,
                )
                .is_ok()
        );
    }
    assert!(
        state
            .catchup_reserve_outbound_test(
                b.id,
                group_have,
                crate::node::groupmsg::Lane::HaveAsk,
                false,
            )
            .is_err(),
        "a normal list frame used one of the reserved eight slots"
    );
    for _ in 0..8 {
        assert!(
            state
                .catchup_reserve_outbound_test(
                    b.id,
                    group_have,
                    crate::node::groupmsg::Lane::HaveAsk,
                    true,
                )
                .is_ok()
        );
    }
    assert!(
        state
            .catchup_reserve_outbound_test(
                b.id,
                group_have,
                crate::node::groupmsg::Lane::HaveAsk,
                true,
            )
            .is_err(),
        "the reserved Have budget is eight slots"
    );
    // The list and Sync reply lanes keep one frame every ten seconds.
    state.catchup_set_lane_timing_test(Duration::from_secs(10), Duration::from_secs(10));
    let group_lane = Identity::generate().unwrap().id();
    assert!(
        state
            .catchup_reserve_outbound_test(
                b.id,
                group_lane,
                crate::node::groupmsg::Lane::HaveAsk,
                false,
            )
            .is_ok()
    );
    let wait = state
        .catchup_reserve_outbound_test(
            b.id,
            group_lane,
            crate::node::groupmsg::Lane::HaveAsk,
            false,
        )
        .expect_err("the second Have ask is paced");
    assert!(
        wait > Duration::from_secs(9) && wait <= Duration::from_secs(10),
        "{wait:?}"
    );
    assert!(
        state
            .catchup_reserve_outbound_test(
                b.id,
                group_lane,
                crate::node::groupmsg::Lane::SyncReply,
                false,
            )
            .is_ok()
    );
    let wait = state
        .catchup_reserve_outbound_test(
            b.id,
            group_lane,
            crate::node::groupmsg::Lane::SyncReply,
            false,
        )
        .expect_err("the second Sync reply is paced");
    assert!(
        wait > Duration::from_secs(9) && wait <= Duration::from_secs(10),
        "{wait:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_four_seal_exhaustion_waits_for_receive_then_resumes() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    // Keep automatic catch-up from spending the send credit this test exhausts by hand.
    a.node().state.quiet_catchup_for_test();
    b.node().state.quiet_catchup_for_test();
    warm_credit_session(&a, &b).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    let warm = send(&a, group, "warm").await;
    wait_delivered(&a, group, &warm, 1).await;
    wait_text(&b, group, "warm").await;
    wait_until("no walk a", &a, || !a.node().state.catchup_has_walk(group)).await;
    wait_until("no walk b", &b, || !b.node().state.catchup_has_walk(group)).await;
    // Resume catch-up only to complete the membership-first exchange; block walks until the
    // credit is spent so no Have ask is sent yet. A stays blocked so B's walk is the only one.
    a.node().state.catchup_block_walks_for_test(true);
    b.node().state.catchup_block_walks_for_test(true);
    // Discard any match from the warm-up before waking the two drivers.
    a.node().state.group_network.readiness_reset(b.id, group);
    b.node().state.group_network.readiness_reset(a.id, group);
    a.node().state.resume_catchup_for_test();
    b.node().state.resume_catchup_for_test();
    wait_until("membership summaries drained both ways", &b, || {
        let from_a = &a.node().state;
        let from_b = &b.node().state;
        from_a.catchup_membership_ready_test(b.id, group)
            && from_b.catchup_membership_ready_test(a.id, group)
            && from_a
                .group_network
                .summaries_drained_with(&from_b.group_network)
    })
    .await;
    {
        let state = &b.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(a.id).await.unwrap();
        let summary = sessions.active_summary_locked(&guard).unwrap().unwrap();
        for _ in 0..4 {
            sessions.encrypt_catchup_locked(&guard, b"{}").unwrap();
        }
        assert_eq!(
            sessions.catch_up_spent_locked(&guard, summary.id).unwrap(),
            Some(4)
        );
    }
    seed_messages(&a, group, &["after exhausted".into()]).await;
    let asks_before = b.node().state.catchup_stats().have_asks_sent;
    b.node().state.catchup_trigger_test(group);
    b.node().state.catchup_block_walks_for_test(false);
    wait_until("waiting for receive", &b, || {
        b.node().state.catchup_walk_waiting_receive_test(group)
    })
    .await;
    sleep(Duration::from_millis(120)).await;
    assert_eq!(
        b.node().state.catchup_stats().have_asks_sent,
        asks_before,
        "the exhausted record spent no request"
    );
    // A live copy commits a receive on B's record, resets the credit and wakes the walk.
    let wake = send(&a, group, "wake").await;
    wait_delivered(&a, group, &wake, 1).await;
    wait_text(&b, group, "wake").await;
    wait_text(&b, group, "after exhausted").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_non_direct_and_redelivery_refused_on_secure_and_scoped_paths() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    timeout(Duration::from_secs(10), async {
        loop {
            let sessions = a.node().state.sessions.as_ref().unwrap();
            let guard = sessions.lock(b.id).await.unwrap();
            if sessions.active_summary_locked(&guard).unwrap().is_some() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let warm = send(&a, group, "secure warm").await;
    wait_delivered(&a, group, &warm, 1).await;
    wait_text(&b, group, "secure warm").await;
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let ask = |id| {
        Payload::GroupMsgHave(GroupMsgHave::Ask {
            id,
            group_id: group,
            after: Required::none(),
            known: Required::none(),
        })
    };
    // A relayed (non-direct) ratcheted Ask must be dropped with no response.
    let non_direct_before = b.node().status()["group_network"]["dropped"]["non_direct"]
        .as_u64()
        .unwrap_or(0);
    let asks_before = b.node().state.catchup_stats().have_asks_received;
    let pages_before = b.node().state.catchup_stats().have_pages_sent;
    let id = Uuid::new_v4();
    let payload = ask(id);
    let sealed = {
        let state = &a.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(b.id).await.unwrap();
        let plaintext = Inner::from_payload(id, &payload)
            .unwrap()
            .to_bytes()
            .unwrap();
        sessions.encrypt_catchup_locked(&guard, &plaintext).unwrap()
    };
    let mut packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    packet.remaining_hops = 1;
    b.node().state.received_on(packet, None).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.node().status()["group_network"]["dropped"]["non_direct"]
            .as_u64()
            .unwrap_or(0)
            < non_direct_before + 1
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        b.node().state.catchup_stats().have_asks_received,
        asks_before
    );
    assert_eq!(b.node().state.catchup_stats().have_pages_sent, pages_before);
    // Secure Redelivery carrying a catch-up Ask is refused before projection.
    let secure_id = Uuid::new_v4();
    let payload = ask(secure_id);
    let sealed = {
        let state = &a.node().state;
        let sessions = state.sessions.as_ref().unwrap();
        let guard = sessions.lock(b.id).await.unwrap();
        let plaintext = Inner::from_payload(secure_id, &payload)
            .unwrap()
            .to_bytes()
            .unwrap();
        sessions.encrypt_catchup_locked(&guard, &plaintext).unwrap()
    };
    let mut inner = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
        .unwrap();
    inner.remaining_hops = pathweft_core::DEFAULT_HOPS;
    let mut wrapper = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::Redelivery { packet: inner })
        .unwrap();
    wrapper.remaining_hops = 0;
    let redeliveries_before = b.node().status()["group_network"]["dropped"]["redelivery"]
        .as_u64()
        .unwrap_or(0);
    b.node().state.received_on(wrapper, None).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while b.node().status()["group_network"]["dropped"]["redelivery"]
            .as_u64()
            .unwrap_or(0)
            < redeliveries_before + 1
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        b.node().state.catchup_stats().have_asks_received,
        asks_before
    );
    assert_eq!(b.node().state.catchup_stats().have_pages_sent, pages_before);

    // Scoped non-direct: a valid group-only Secure catch-up frame sent over a raw TCP link (no
    // checked Protected Link) is dropped as non_direct with no response.
    let t = secured_trio().await;
    wait_same_log(&t.b, &t.a, t.group).await;
    wait_until("no walk b", &t.b, || {
        !t.b.node().state.catchup_has_walk(t.group)
    })
    .await;
    let scoped_before = t.b.node().status()["group_network"]["dropped"]["non_direct"]
        .as_u64()
        .unwrap_or(0);
    let ask_id = Uuid::new_v4();
    let scoped_payload = Payload::GroupMsgHave(GroupMsgHave::Ask {
        id: ask_id,
        group_id: t.group,
        after: Required::none(),
        known: Required::none(),
    });
    let state = &t.c.node().state;
    let key = state.scoped_authorized(t.group, t.b.id).unwrap();
    let sealed = {
        let store = state.sessions.as_ref().unwrap();
        let guard = store.lock_group(t.b.id, t.group).await.unwrap();
        let plaintext = Inner::from_payload(ask_id, &scoped_payload)
            .unwrap()
            .to_bytes()
            .unwrap();
        store.encrypt_catchup_locked(&guard, &plaintext).unwrap()
    };
    let mut packet = state.scoped_secure_packet(t.group, key, sealed).unwrap();
    packet.remaining_hops = 1;
    // A group-only packet without a checked Protected Link is refused as non_direct before any
    // decrypt or projection.
    t.b.node()
        .state
        .receive_scoped(&packet, None)
        .await
        .unwrap();
    assert!(
        t.b.node().status()["group_network"]["dropped"]["non_direct"]
            .as_u64()
            .unwrap_or(0)
            > scoped_before
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_plain_redelivery_refused() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let asks_before = b.node().state.catchup_stats().have_asks_received;
    let pages_before = b.node().state.catchup_stats().have_pages_sent;
    let id = Uuid::new_v4();
    let ask = Payload::GroupMsgHave(GroupMsgHave::Ask {
        id,
        group_id: group,
        after: Required::none(),
        known: Required::none(),
    });
    let mut original = a.node().state.identity.seal(b.key, ask).unwrap();
    original.remaining_hops = pathweft_core::DEFAULT_HOPS;
    let mut wrapper = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::Redelivery { packet: original })
        .unwrap();
    wrapper.remaining_hops = 0;
    b.node().state.received_on(wrapper, None).await.unwrap();
    wait_until("plain redelivery refused", &b, || {
        b.node().status()["group_network"]["dropped"]["redelivery"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    })
    .await;
    assert_eq!(
        b.node().state.catchup_stats().have_asks_received,
        asks_before
    );
    assert_eq!(b.node().state.catchup_stats().have_pages_sent, pages_before);
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_page_must_echo_the_requested_after_cursor() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    b.node()
        .state
        .catchup_set_failed_cooldown_test(Duration::from_secs(5));
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node()
        .state
        .catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    let texts: Vec<String> = (0..10).map(|index| format!("echo item {index}")).collect();
    seed_messages(&a, group, &texts).await;
    // Drop the first continuation page so B stays awaiting its second-page Ask, then answer it
    // with a page whose `after` does not echo the request.
    a.node().state.catchup_drop_next_continuation_reply_test();
    let pages_before = b.node().state.catchup_stats().have_pages_received;
    let wants_before = b.node().state.catchup_stats().wants_sent;
    b.node().state.catchup_trigger_test(group);
    wait_until("second page awaiting", &a, || {
        a.node().state.catchup_stats().have_asks_received >= 2
            && b.node().state.catchup_walk_pages(group) == Some(1)
            && b.node().state.catchup_awaiting_id_test(group).is_some()
    })
    .await;
    let awaiting = b.node().state.catchup_awaiting_id_test(group).unwrap();
    let forged = Payload::GroupMsgHave(GroupMsgHave::Page {
        id: awaiting,
        group_id: group,
        after: Required::some(CatchupFingerprint::new([0xAA; 16])),
        next: Required::none(),
        state: PageState::Page,
        items: Vec::new(),
        digest: Required::some(CatalogDigest::new([0x55; 32])),
    });
    let mut packet = a.node().state.identity.seal(b.key, forged).unwrap();
    packet.remaining_hops = 0;
    let link = proved_link(group, a.id, a.key, 201);
    b.node()
        .state
        .received_on(packet, Some(&link))
        .await
        .unwrap();
    wait_until("bad echo ends the pass", &b, || {
        b.node().state.catchup_stats().have_pages_received >= pages_before + 2
            && !b.node().state.catchup_has_walk(group)
    })
    .await;
    assert_eq!(
        b.node().state.catchup_stats().wants_sent,
        wants_before,
        "a mismatched page cursor was accepted: before pages={pages_before} wants={wants_before} now {:?} a={:?}",
        b.node().state.catchup_stats(),
        a.node().state.catchup_stats()
    );
    assert!(b.node().state.catchup_cooldown_active(group, a.id));
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_a_staged_page_cannot_finish_a_newer_retry() {
    use crate::groups::message_outbox::Via;
    use crate::node::groupmsg::CatchupLane;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    let reader = &b.node().state;
    a.node().state.catchup_hold_replies_test(true);
    reader.catchup_set_lane_timing_test(Duration::ZERO, Duration::ZERO);
    reader.catchup_set_answer_wait_test(Duration::from_secs(1));
    reader.catchup_trigger_test(group);
    wait_until("first ask", &b, || {
        reader.catchup_awaiting_id_test(group).is_some()
    })
    .await;
    let first = reader.catchup_awaiting_id_test(group).unwrap();
    let page = GroupMsgHave::Page {
        id: first,
        group_id: group,
        after: Required::none(),
        next: Required::none(),
        state: PageState::Page,
        items: vec![],
        digest: Required::some(pathweft_core::catalog_digest(group, b.id, &[])),
    };
    // Stage before the request times out but defer publication until its retry is in flight.
    let staged = reader
        .receive_catchup_inner(
            a.id,
            None,
            CatchupLane::Direct,
            pathweft_core::Inner::GroupMsgHave(page),
        )
        .await
        .unwrap()
        .unwrap();
    wait_until("newer ask", &b, || {
        reader
            .catchup_awaiting_id_test(group)
            .is_some_and(|id| id != first)
    })
    .await;
    let retry = reader.catchup_awaiting_id_test(group).unwrap();
    reader
        .deliver_catchup_reply(a.id, Via::Contact, staged)
        .await;
    assert_eq!(reader.catchup_awaiting_id_test(group), Some(retry));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_pending_reply_expires_with_the_answer_window() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["expires".into()]).await;
    a.node().state.catchup_clear_sent_payloads();
    a.node().state.catchup_hold_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("reply queued", &a, || {
        a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    wait_until("expired descriptor removed", &a, || {
        a.node().state.catchup_pending_replies_len(group) == 0
    })
    .await;
    assert!(
        a.node().state.catchup_sent_payloads().is_empty(),
        "an expired reply descriptor was sent: {:?}",
        a.node().state.catchup_sent_payloads()
    );
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_adapter_slot_reuse_requires_a_fresh_proof_and_a_fresh_hop() {
    let mut a = Peer::new("a");
    let b = Identity::generate().unwrap();
    start_peer_config(&mut a, |cfg| {
        cfg.protected_links = true;
        cfg.discovery = true;
        cfg.contacts = vec![b.public_key()];
    })
    .await;
    let state = &a.node().state;
    let slot = "127.0.0.1:47101";
    let bind = |seed| {
        let (tx, rx) = mpsc::channel(1);
        let context = LinkContext::new(LinkBinding::for_test(seed));
        let handle = OutboundHandle::new(state.links.next_link_id(), None, tx, IO_TIMEOUT, context);
        state
            .links
            .bind_adapter(slot.into(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let proof = |link: &OutboundHandle| {
        let mut frame = b"PGC1 ".to_vec();
        frame.extend(
            link.context()
                .binding()
                .contact_probe(&b, a.key, true)
                .unwrap(),
        );
        frame
    };
    let (first, _rx) = bind(1);
    let old_proof = proof(&first);
    state
        .dispatch_adapter_frame(&old_proof, &first)
        .await
        .unwrap();
    let old_hop = state.group_direct_hop(b.id()).unwrap();
    assert_eq!(
        state.open_pinned_hop(old_hop).await.unwrap().id(),
        first.id()
    );
    state.links.unbind_adapter(slot, first.id());

    let (second, _rx) = bind(2);
    state
        .dispatch_adapter_frame(&old_proof, &second)
        .await
        .unwrap();
    assert!(state.group_direct_hop(b.id()).is_none());
    state
        .dispatch_adapter_frame(&proof(&second), &second)
        .await
        .unwrap();
    // Even the same contact on the same slot must not receive a stale write.
    assert!(state.open_pinned_hop(old_hop).await.is_err());
    let fresh = state.group_direct_hop(b.id()).unwrap();
    assert_eq!(
        state.open_pinned_hop(fresh).await.unwrap().id(),
        second.id()
    );
    state.links.unbind_adapter(slot, second.id());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_forwarded_last_hop_frame_gets_no_response() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    a.node().state.quiet_catchup_for_test();
    b.node().state.quiet_catchup_for_test();
    sleep(Duration::from_millis(60)).await;

    // One real Protected-Links relay: A sends a catch-up Ask with two hops left to the relay;
    // the relay forwards the last hop with zero hops left to B over its own Protected Link.
    // The link peer at B is the relay, not A, so B must treat the frame as non-direct.
    let mut relay = Peer::new("relay");
    start_peer_config(&mut relay, |cfg| {
        cfg.relay = true;
        cfg.protected_links = true;
        cfg.routes = vec![Route {
            destination: b.id,
            via: b.addr,
            expected_peer: None,
        }];
    })
    .await;
    let _ = request(
        &a,
        Request::Route {
            to: b.id,
            via: relay.addr,
            expected_peer: None,
        },
    )
    .await;
    let non_direct_before = b.node().status()["group_network"]["dropped"]["non_direct"]
        .as_u64()
        .unwrap_or(0);
    let asks_before = b.node().state.catchup_stats().have_asks_received;
    let pages_before = b.node().state.catchup_stats().have_pages_sent;
    let payload = Payload::GroupMsgHave(GroupMsgHave::Ask {
        id: Uuid::new_v4(),
        group_id: group,
        after: Required::none(),
        known: Required::none(),
    });
    let mut packet = a.node().state.identity.seal(b.key, payload).unwrap();
    packet.remaining_hops = 2;
    a.node().state.originate(packet, None).await.unwrap();
    wait_until("forwarded last-hop frame dropped as non-direct", &b, || {
        b.node().status()["group_network"]["dropped"]["non_direct"]
            .as_u64()
            .unwrap_or(0)
            > non_direct_before
    })
    .await;
    assert_eq!(
        b.node().state.catchup_stats().have_asks_received,
        asks_before
    );
    assert_eq!(b.node().state.catchup_stats().have_pages_sent, pages_before);
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_direct_protected_link_frame_is_answered() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["direct protected link".into()]).await;
    b.node().state.catchup_trigger_test(group);
    wait_text(&b, group, "direct protected link").await;
    assert!(b.node().state.catchup_stats().have_asks_sent >= 1);
    assert!(a.node().state.catchup_stats().have_pages_sent >= 1);
    assert!(b.node().state.catchup_stats().syncs_received >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_legacy_walk_does_not_ask_over_plain_link() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_legacy(&mut a, &[&b]).await;
    start_legacy(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    seed_messages(&a, group, &["legacy cannot pull".into()]).await;
    b.node().state.catchup_trigger_test(group);
    timeout(Duration::from_secs(1), async {
        while b.node().state.catchup_has_walk(group) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(b.node().state.catchup_stats().have_asks_sent, 0);
    assert_eq!(a.node().state.catchup_stats().have_asks_received, 0);
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "legacy cannot pull")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_built_reply_body_dropped_after_retract_and_removal() {
    for remove in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        start(&mut a, &[&b]).await;
        start(&mut b, &[&a]).await;
        let group = group_of(&a, &[&b]).await;
        speed_up(&[&a, &b]);
        wait_settled(&a, group).await;
        wait_settled(&b, group).await;
        let ids = seed_messages(&a, group, &["late write body".into()]).await;
        let target = hex::encode(ids[0]);
        a.node().state.catchup_clear_sent_payloads();
        // Hold the Want reply before it is built, then switch to holding after the build but
        // before write admission.
        a.node().state.catchup_hold_sync_replies_test(true);
        let pages_before = a.node().state.catchup_stats().have_pages_sent;
        b.node().state.catchup_trigger_test(group);
        wait_until("want reply queued at a", &a, || {
            a.node().state.catchup_stats().have_pages_sent > pages_before
                && a.node().state.catchup_pending_replies_len(group) >= 1
                && b.node().state.catchup_awaiting_id_test(group).is_some()
        })
        .await;
        a.node().state.catchup_hold_after_build_test(true);
        a.node().state.catchup_hold_sync_replies_test(false);
        wait_until("built reply waiting before write", &a, || {
            a.node().state.catchup_after_build_waiting_test()
        })
        .await;
        if remove {
            request(
                &a,
                Request::GroupRemove {
                    group,
                    member: b.id,
                },
            )
            .await;
        } else {
            let retracted = request(
                &a,
                Request::GroupMessageRetract {
                    group,
                    target,
                    lifetime_ms: None,
                    hops: None,
                },
            )
            .await;
            assert_eq!(retracted["queued"], true, "{retracted}");
            cancel_outbox(&a, group).await;
        }
        a.node().state.catchup_hold_after_build_test(false);
        wait_until("built reply left write admission", &a, || {
            !a.node().state.catchup_after_build_waiting_test()
        })
        .await;
        sleep(Duration::from_millis(120)).await;
        for payload in a.node().state.catchup_sent_payloads() {
            if let Payload::GroupMsgSync(sync) = payload {
                for item in &sync.items {
                    assert!(
                        !matches!(item, SyncItem::Message { .. }),
                        "body sent after late change (remove={remove}): {sync:?}"
                    );
                }
            }
        }
        assert!(
            messages(&b, group)
                .await
                .iter()
                .all(|row| row["text"] != "late write body"),
            "late body reached recipient (remove={remove})"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_gate_requires_supplier_evidence_and_rechecks_before_wants() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["gate item".into()]).await;
    a.node().state.catchup_hold_replies_test(true);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node().state.catchup_trigger_test(group);
    wait_until("walk asking a", &b, || {
        b.node().state.catchup_has_walk(group)
            && b.node().state.catchup_stats().have_asks_sent >= 1
            && a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    // Clearing the supplier evidence closes the gate even with a complete local membership.
    b.node()
        .state
        .group_network
        .suppress_catchup_announce_test(true);
    b.node().state.group_network.readiness_reset(a.id, group);
    assert!(
        !b.node().state.catchup_membership_ready_test(a.id, group),
        "the gate opened without supplier evidence"
    );
    let waits = b.node().state.catchup_stats().membership_waits;
    let wants = b.node().state.catchup_stats().wants_sent;
    let pages = b.node().state.catchup_stats().have_pages_received;
    a.node().state.catchup_hold_replies_test(false);
    wait_until("page arrived and want parked", &b, || {
        b.node().state.catchup_stats().have_pages_received > pages
            && b.node().state.catchup_stats().membership_waits > waits
    })
    .await;
    sleep(Duration::from_millis(120)).await;
    assert_eq!(
        b.node().state.catchup_stats().wants_sent,
        wants,
        "the send driver sent a Want with the membership gate closed"
    );
    assert!(b.node().state.catchup_has_walk(group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_bad_sync_excludes_only_the_answering_supplier_after_commit() {
    use crate::groups::message_outbox::Via;
    use crate::node::groupmsg::CatchupLane;

    for malformed in [false, true] {
        let (a, x, y, group) = settled_suppliers().await;
        seed_messages(&x, group, &["only at x".into()]).await;
        share_first_signed_item(&y, &x, group).await;
        let reader = &a.node().state;
        let supplier = &x.node().state;
        reader.catchup_set_answer_wait_test(Duration::from_secs(30));
        supplier.catchup_hold_sync_replies_test(true);
        let wants = supplier.catchup_stats().wants_received;
        reader.catchup_trigger_test(group);
        wait_until("both items requested from x", &x, || {
            supplier.catchup_stats().wants_received > wants
                && supplier.catchup_pending_replies_len(group) > 0
        })
        .await;
        let id = reader.catchup_awaiting_id_test(group).unwrap();
        let reply = |id| {
            pathweft_core::Inner::GroupMsgSync(GroupMsgSync {
                id,
                group_id: group,
                items: if malformed {
                    vec![SyncItem::Message {
                        wire: "invalid".into(),
                    }]
                } else {
                    vec![]
                },
                // A structurally valid list can still fail to account for our Want.
                unavailable: vec![CatchupFingerprint::new([42; 16])],
                deferred: vec![],
            })
        };
        assert!(
            reader
                .receive_catchup_inner(x.id, None, CatchupLane::Direct, reply(Uuid::new_v4()))
                .await
                .unwrap()
                .is_none()
        );
        let staged = reader
            .receive_catchup_inner(x.id, None, CatchupLane::Direct, reply(id))
            .await
            .unwrap()
            .expect("a bound bad Sync must stage supplier exclusions");
        assert_eq!(reader.catchup_awaiting_id_test(group), Some(id));
        assert!(messages(&a, group).await.is_empty());
        reader
            .deliver_catchup_reply(x.id, Via::Contact, staged)
            .await;
        wait_settled(&a, group).await;
        let recovered = messages(&a, group).await;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0]["text"], "from the other supplier");

        // Clearing the cooldown alone cannot make X a source for the remaining item.
        supplier.catchup_hold_sync_replies_test(false);
        reader.catchup_trigger_test(group);
        wait_settled(&a, group).await;
        assert_eq!(supplier.catchup_stats().wants_received, wants + 1);
        assert_eq!(messages(&a, group).await.len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_quota_refused_sync_does_not_mutate_walk_before_commit() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["quota item".into()]).await;
    a.node().state.catchup_hold_sync_replies_test(true);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node().state.catchup_trigger_test(group);
    wait_until("want sent and held at a", &b, || {
        b.node().state.catchup_stats().wants_sent >= 1
            && a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let awaiting = b.node().state.catchup_awaiting_id_test(group).unwrap();
    let frames = &b.node().state.groupmsg;
    for _ in 0..96 {
        assert_eq!(
            frames.frame_gate(Some(Uuid::new_v4()), a.id, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    *b.node().state.crash.lock().unwrap() = Some(CrashPoint::BeforeSessionCommit);
    a.node().state.catchup_hold_sync_replies_test(false);
    wait_until("quota refusal before commit", &b, || {
        b.node().state.catchup_stats().reserve_pauses >= 1
    })
    .await;
    assert_eq!(
        b.node().state.catchup_awaiting_id_test(group),
        Some(awaiting),
        "the walk mutated before the ratchet commit"
    );
    assert_eq!(
        b.node().state.catchup_walk_attempts_test(group),
        Some(1),
        "the walk counted an attempt before the ratchet commit"
    );
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_quota_refused_sync_requeues_after_commit_and_counts_attempt() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["quota retry".into()]).await;
    a.node().state.catchup_hold_sync_replies_test(true);
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_secs(10));
    b.node().state.catchup_trigger_test(group);
    wait_until("want sent and held at a", &b, || {
        b.node().state.catchup_stats().wants_sent >= 1
            && a.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let frames = &b.node().state.groupmsg;
    for _ in 0..96 {
        assert_eq!(
            frames.frame_gate(Some(Uuid::new_v4()), a.id, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    a.node().state.catchup_hold_sync_replies_test(false);
    wait_until("quota requeue applied after commit", &b, || {
        b.node().state.catchup_stats().reserve_pauses >= 1
            && b.node().state.catchup_walk_attempts_test(group) == Some(2)
    })
    .await;
    assert!(messages(&b, group).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_waiting_receive_times_out_and_counts_attempts() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_settled(&a, group).await;
    wait_settled(&b, group).await;
    seed_messages(&a, group, &["waiting timeout item".into()]).await;
    b.node()
        .state
        .catchup_set_failed_cooldown_test(Duration::from_secs(5));
    b.node()
        .state
        .catchup_set_answer_wait_test(Duration::from_millis(80));
    b.node().state.catchup_force_wait_receive_test(Some(a.id));
    let asks_before = b.node().state.catchup_stats().have_asks_sent;
    b.node().state.catchup_trigger_test(group);
    wait_until("waiting for receive", &b, || {
        b.node().state.catchup_walk_waiting_receive_test(group)
    })
    .await;
    wait_until("waiting receive failed cooldown", &b, || {
        b.node().state.catchup_cooldown_active(group, a.id)
            && !b.node().state.catchup_has_walk(group)
    })
    .await;
    assert_eq!(
        b.node().state.catchup_stats().have_asks_sent,
        asks_before,
        "the parked walk sent a request"
    );
    b.node().state.catchup_force_wait_receive_test(None);
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["text"] != "waiting timeout item")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_rotation_keeps_unresolved_fingerprint() {
    let (mut a, mut x, mut y) = (Peer::new("a"), Peer::new("x"), Peer::new("y"));
    start(&mut a, &[&x, &y]).await;
    start(&mut x, &[&a, &y]).await;
    start(&mut y, &[&a, &x]).await;
    let group = group_of(&a, &[&x, &y]).await;
    speed_up(&[&a, &x, &y]);
    wait_settled(&a, group).await;
    wait_settled(&x, group).await;
    wait_settled(&y, group).await;
    // Only X holds the item. X advertises it, then answers unavailable. Y holds an unrelated
    // item so its terminal page differs from the empty catalog digest cached at setup.
    seed_messages(&x, group, &["only x has this".into()]).await;
    seed_messages(&y, group, &["unrelated y item".into()]).await;
    a.node().state.catchup_prefer_supplier_test(group, x.id);
    x.node().state.catchup_hold_sync_replies_test(true);
    let x_pages_before = x.node().state.catchup_stats().have_pages_sent;
    a.node().state.catchup_trigger_test(group);
    wait_until("x want reply queued", &x, || {
        x.node().state.catchup_stats().have_pages_sent > x_pages_before
            && x.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let x_store = x
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    std::fs::rename(&x_store, x_store.with_extension("bak")).unwrap();
    x.node().state.catchup_hold_sync_replies_test(false);
    wait_until("rotated to y and finished", &a, || {
        y.node().state.catchup_stats().have_asks_received >= 1
            && !a.node().state.catchup_has_walk(group)
    })
    .await;
    assert!(
        a.node().state.catchup_cached_digest(group, y.id).is_none(),
        "a completed walk hid X's unresolved fingerprint"
    );
    assert!(
        messages(&a, group)
            .await
            .iter()
            .all(|row| row["text"] != "only x has this")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn catchup_new_signed_reference_clears_supplier_exclusion() {
    let (mut x, mut b) = (Peer::new("x"), Peer::new("b"));
    start(&mut x, &[&b]).await;
    start(&mut b, &[&x]).await;
    let group = group_of(&x, &[&b]).await;
    speed_up(&[&x, &b]);
    wait_settled(&x, group).await;
    wait_settled(&b, group).await;
    seed_messages(&x, group, &["reference target".into()]).await;
    b.node()
        .state
        .catchup_set_failed_cooldown_test(Duration::from_secs(5));
    let x_pages_before = x.node().state.catchup_stats().have_pages_sent;
    x.node().state.catchup_hold_sync_replies_test(true);
    b.node().state.catchup_trigger_test(group);
    wait_until("x want reply queued", &x, || {
        x.node().state.catchup_stats().have_pages_sent > x_pages_before
            && x.node().state.catchup_pending_replies_len(group) >= 1
    })
    .await;
    let x_store = x
        .dir
        .0
        .join("control.sock.group-messages")
        .join(format!("{group}.json"));
    let backup = x_store.with_extension("bak");
    std::fs::rename(&x_store, &backup).unwrap();
    x.node().state.catchup_hold_sync_replies_test(false);
    wait_until("supplier excluded", &b, || {
        !b.node().state.catchup_has_walk(group) && x.node().state.catchup_stats().syncs_sent >= 1
    })
    .await;
    assert!(messages(&b, group).await.is_empty());
    std::fs::rename(&backup, &x_store).unwrap();
    // X now signs a new message whose `seen` cites the missing fingerprint; delivering it live
    // must clear the supplier exclusion and re-trigger the pull, without a manual trigger.
    let witness = send(&x, group, "witness cites target").await;
    wait_text(&b, group, "witness cites target").await;
    wait_delivered(&x, group, &witness, 1).await;
    wait_text(&b, group, "reference target").await;
}
