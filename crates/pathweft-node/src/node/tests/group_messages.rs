use super::*;
use crate::node::groupmsg::{Admit, FrameKind, Gate};
use pathweft_core::GroupMessageCopy;

pub(super) async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct(contacts, false).await;
}

pub(super) async fn start_secure(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct(contacts, true).await;
}

pub(super) async fn request(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn events(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = request(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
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
    .unwrap_or_else(|_| panic!("{} did not converge: {}", peer.name, peer.node().status()));
}

/// A group with the owner and every given contact as current members, converged everywhere.
pub(super) async fn group_of(owner: &Peer, others: &[&Peer]) -> NodeId {
    let value = request(
        owner,
        Request::GroupCreate {
            name: "Test group".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    for other in others {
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
    let expected = events(owner, group).await;
    for other in others {
        wait_log(other, group, &expected).await;
    }
    group
}

pub(super) async fn send(peer: &Peer, group: NodeId, text: &str) -> String {
    let value = request(
        peer,
        Request::GroupMessageSend {
            group,
            text: text.into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(value["queued"], true, "{value}");
    value["message_id"].as_str().unwrap().to_owned()
}

/// The whole outbox of one group: every page of the listing, merged into one `records` array.
pub(super) async fn outbox(peer: &Peer, group: NodeId) -> Value {
    let mut records = Vec::new();
    let mut start = 0;
    loop {
        let page = request(
            peer,
            Request::GroupMessageOutbox {
                group: Some(group),
                start,
            },
        )
        .await;
        records.extend(page["records"].as_array().unwrap().iter().cloned());
        match page["next_start"].as_u64() {
            Some(next) => start = next as usize,
            None => break,
        }
    }
    json!({"records": records, "total": records.len()})
}

pub(super) fn delivery_states(outbox: &Value, message: &str) -> Vec<(String, String)> {
    outbox["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|record| record["message_id"] == message)
        .flat_map(|record| record["deliveries"].as_array().unwrap().clone())
        .map(|row| {
            (
                row["member"].as_str().unwrap().to_owned(),
                row["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

pub(super) async fn wait_delivered(peer: &Peer, group: NodeId, message: &str, members: usize) {
    timeout(Duration::from_secs(90), async {
        loop {
            let states = delivery_states(&outbox(peer, group).await, message);
            if states.len() == members && states.iter().all(|(_, state)| state == "delivered") {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} not delivered: {}\nstatus {}",
            peer.name,
            serde_json::to_string(&futures_free_outbox(peer, group)).unwrap(),
            peer.node().status()["group_messages"]
        )
    });
}

pub(super) fn futures_free_outbox(peer: &Peer, group: NodeId) -> Value {
    peer.node()
        .state
        .group_message_outbox(Some(group), 0)
        .unwrap()
}

pub(super) async fn messages(peer: &Peer, group: NodeId) -> Vec<Value> {
    let value = request(peer, Request::GroupMessages { group, start: 0 }).await;
    value["messages"].as_array().unwrap().clone()
}

pub(super) async fn wait_message(peer: &Peer, group: NodeId, text: &str) {
    timeout(Duration::from_secs(90), async {
        loop {
            if messages(peer, group)
                .await
                .iter()
                .any(|row| row["text"] == text)
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {text}: {}", peer.name, peer.node().status()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_reach_a_pinned_contact_and_confirm_by_receipt() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let message = send(&a, group, "hello group").await;
    wait_delivered(&a, group, &message, 1).await;
    wait_message(&b, group, "hello group").await;
    // The reverse direction works the same way.
    let reply = send(&b, group, "hello back").await;
    wait_delivered(&b, group, &reply, 1).await;
    wait_message(&a, group, "hello back").await;
}

/// The owner's own search takes a whole group in one read (0.3.23): the screen page stays
/// at 32 rows, the owner's page returns everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn own_group_page_reads_more_than_a_screen_page() {
    let mut a = Peer::new("a");
    start(&mut a, &[]).await;
    // On the built-in chat's channel, the only channel the owner's page reads.
    let value = request(
        &a,
        Request::GroupCreate {
            name: "Own page".into(),
            channel: "com.pathweft.app".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    // The owner's own copies are in the store as soon as they queue; no delivery wait is needed.
    for n in 0..34 {
        send(&a, group, &n.to_string()).await;
    }
    assert_eq!(messages(&a, group).await.len(), 32);
    let page = a.node().own_group_page(group, 0, 512).await.unwrap();
    assert_eq!(page["messages"].as_array().unwrap().len(), 34);
    assert!(page["next_start"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_travel_over_a_forward_secret_session() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let first = send(&a, group, "secure one").await;
    wait_delivered(&a, group, &first, 1).await;
    wait_message(&b, group, "secure one").await;
    let second = send(&a, group, "secure two").await;
    wait_delivered(&a, group, &second, 1).await;
    wait_message(&b, group, "secure two").await;
    let reply = send(&b, group, "secure back").await;
    wait_delivered(&b, group, &reply, 1).await;
    wait_message(&a, group, "secure back").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_messages_queue_for_an_offline_member_while_online_members_deliver() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    c.stop().await;
    let message = send(&a, group, "for everyone").await;
    wait_message(&b, group, "for everyone").await;
    timeout(Duration::from_secs(90), async {
        loop {
            let states = delivery_states(&outbox(&a, group).await, &message);
            if states
                .iter()
                .any(|(member, state)| *member == b.id.to_string() && state == "delivered")
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let states = delivery_states(&outbox(&a, group).await, &message);
    assert_eq!(states.len(), 2);
    assert!(
        states
            .iter()
            .any(|(member, state)| *member == c.id.to_string() && state != "delivered")
    );
    start(&mut c, &[&a, &b]).await;
    wait_delivered(&a, group, &message, 2).await;
    wait_message(&c, group, "for everyone").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_survive_a_sender_restart_mid_send() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    b.stop().await;
    let message = send(&a, group, "across a restart").await;
    a.stop().await;
    start(&mut a, &[&b]).await;
    let rows = outbox(&a, group).await;
    assert_eq!(delivery_states(&rows, &message).len(), 1);
    start(&mut b, &[&a]).await;
    wait_delivered(&a, group, &message, 1).await;
    wait_message(&b, group, "across a restart").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_wait_for_a_peer_that_never_answers_the_capability_probe() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    // Simulate a pre-catch-up peer before the group readiness probe: it never answers a
    // capability probe, including the v2 readiness probe.
    b.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let group = group_of(&a, &[&b]).await;
    let message = send(&a, group, "old peer").await;
    // Absence check: nothing may be sealed or delivered for a peer of unknown support, so the
    // only way to see that is to give the worker time to (wrongly) act.
    sleep(Duration::from_millis(1500)).await;
    let rows = outbox(&a, group).await;
    let record = &rows["records"][0];
    let row = &record["deliveries"][0];
    assert_eq!(row["state"], "queued", "{rows}");
    assert_eq!(row["reason"], "capability_unknown", "{rows}");
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|m| m["text"] != "old peer")
    );
    // Nothing is sealed or written for it, so cancelling is still allowed.
    let cancelled = request(
        &a,
        Request::GroupMessageCancel {
            group,
            message: message.clone(),
        },
    )
    .await;
    assert_eq!(cancelled["cancelled"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_retracts_reach_a_member_and_hide_the_text() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let message = send(&a, group, "oops").await;
    wait_message(&b, group, "oops").await;
    let value = request(
        &a,
        Request::GroupMessageRetract {
            group,
            target: message.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(value["queued"], true, "{value}");
    let retract = value["message_id"].as_str().unwrap().to_owned();
    wait_delivered(&a, group, &retract, 1).await;
    timeout(Duration::from_secs(90), async {
        loop {
            let rows = messages(&b, group).await;
            if rows
                .iter()
                .any(|row| row["message_id"] == message && row["kind"] == "retracted")
            {
                assert!(rows.iter().all(|row| row["text"] != "oops"));
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_blocked_contact_gets_a_receipt_and_only_a_stub() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    request(&b, Request::ContactBlock { contact: a.id }).await;
    let message = send(&a, group, "to a blocker").await;
    wait_delivered(&a, group, &message, 1).await;
    let rows = messages(&b, group).await;
    assert!(
        rows.iter().all(|row| row["text"] != "to a blocker"),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row["message_id"] == message),
        "{rows:?}"
    );
    // Ordinary traffic from the blocked contact stays blocked.
    let before = b.node().status()["blocked_dropped"].as_u64().unwrap();
    a.send(&b, "personal", 500).await;
    wait_blocked_dropped(&b, before + 1).await;
    // The blocker's own copies still go to the blocked contact.
    let reply = send(&b, group, "from the blocker").await;
    wait_delivered(&b, group, &reply, 1).await;
    wait_message(&a, group, "from the blocker").await;
}

async fn pinned_members(owner: &Peer, count: usize) -> (Vec<Peer>, NodeId) {
    let members: Vec<Peer> = (0..count).map(|i| Peer::new(&format!("m{i}"))).collect();
    let value = request(
        owner,
        Request::GroupCreate {
            name: "Big".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    for member in &members {
        request(
            owner,
            Request::GroupAdd {
                group,
                contact: member.id,
                label: String::new(),
            },
        )
        .await;
    }
    (members, group)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_snapshot_holds_all_twenty_four_members_and_no_newcomer() {
    let mut owner = Peer::new("owner");
    let members: Vec<Peer> = (0..25).map(|i| Peer::new(&format!("m{i}"))).collect();
    let refs: Vec<&Peer> = members.iter().collect();
    start(&mut owner, &refs).await;
    let value = request(
        &owner,
        Request::GroupCreate {
            name: "Big".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    for member in &members[..24] {
        request(
            &owner,
            Request::GroupAdd {
                group,
                contact: member.id,
                label: String::new(),
            },
        )
        .await;
    }
    let message = send(&owner, group, "to all 24").await;
    // A member added after the send gets no copy of it (a removal makes room for the newcomer).
    request(
        &owner,
        Request::GroupRemove {
            group,
            member: members[0].id,
        },
    )
    .await;
    request(
        &owner,
        Request::GroupAdd {
            group,
            contact: members[24].id,
            label: String::new(),
        },
    )
    .await;
    let rows = outbox(&owner, group).await;
    let states = delivery_states(&rows, &message);
    assert_eq!(states.len(), 24, "{rows}");
    assert!(
        states
            .iter()
            .all(|(member, _)| *member != members[24].id.to_string())
    );
    assert!(
        states
            .iter()
            .all(|(_, state)| state == "queued" || state == "cancelled_removed")
    );
    // At most eight copies are ever sealed at once, and none for a peer of unknown support.
    // Absence check: no copy may be sealed for a peer of unknown support; wait long enough for
    // the worker to have (wrongly) done it.
    sleep(Duration::from_millis(500)).await;
    assert_eq!(owner.node().status()["group_messages"]["sealed"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_outbox_refuses_a_seventeenth_record_and_spends_no_number() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    for i in 0..16 {
        send(&a, group, &format!("m{i}")).await;
    }
    let refused = a
        .node()
        .request(Request::GroupMessageSend {
            group,
            text: "one too many".into(),
            lifetime_ms: None,
            hops: None,
        })
        .await;
    assert!(!refused.ok);
    assert!(refused.error.unwrap().contains("16 records"));
    assert_eq!(messages(&a, group).await.len(), 16);
    // A finished record can be forgotten; a live one cannot.
    let rows = outbox(&a, group).await;
    let first = rows["records"][0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let error = a
        .node()
        .request(Request::GroupMessageForget {
            group,
            message: first.clone(),
        })
        .await;
    assert!(!error.ok);
    request(
        &a,
        Request::GroupMessageCancel {
            group,
            message: first.clone(),
        },
    )
    .await;
    request(
        &a,
        Request::GroupMessageForget {
            group,
            message: first,
        },
    )
    .await;
    send(&a, group, "room again").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_copies_stop_for_a_member_who_is_removed() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    b.stop().await;
    let message = send(&a, group, "never delivered").await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    timeout(Duration::from_secs(20), async {
        loop {
            let states = delivery_states(&outbox(&a, group).await, &message);
            if states.iter().all(|(_, state)| state == "cancelled_removed") {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}", futures_free_outbox(&a, group)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_from_a_non_member_needs_a_witness_and_gets_no_receipt() {
    use crate::groups::message_outbox::delivery_id;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    // Mute both before the group exists: once their readiness probes are answered, B's outbox
    // would send its copy live, and A could keep it as a member's message before the removal.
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
    let group = group_of(&a, &[&b]).await;
    send(&b, group, "written before the removal").await;
    let items = b
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&b.node().state.identity), group, 0)
        .await
        .unwrap();
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let item = &items[0];
    let copy = GroupMessageCopy::new(delivery_id(&item.id, a.id), group, &item.wire).unwrap();
    let before = a.node().state.groupmsg.refused();
    let answer = a
        .node()
        .state
        .receive_group_copy(
            b.id,
            copy,
            None,
            crate::groups::message_outbox::Via::Contact,
        )
        .await
        .unwrap();
    assert!(answer.is_none(), "no receipt for a refused item");
    let after = a.node().state.groupmsg.refused();
    assert_eq!(
        after.get("needs_witness").copied().unwrap_or(0),
        before.get("needs_witness").copied().unwrap_or(0) + 1
    );
    assert!(
        messages(&a, group)
            .await
            .iter()
            .all(|m| m["author"] != json!(b.id))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_frame_gate_applies_before_membership_is_resolved() {
    use crate::groups::message_outbox::delivery_id;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    // Mute both before the group exists: once their readiness probes are answered, B's outbox
    // would send its copy live, and A could keep it as a member's message before the removal.
    b.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    a.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let group = group_of(&a, &[&b]).await;
    send(&b, group, "once").await;
    let items = b
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&b.node().state.identity), group, 0)
        .await
        .unwrap();
    let item = &items[0];
    let copy = GroupMessageCopy::new(delivery_id(&item.id, a.id), group, &item.wire).unwrap();
    // The first frames are stored and then duplicates; the 129th in the hour is refused before
    // anything about the author is looked up, even though the author is no longer a member.
    for _ in 0..128 {
        let state = &a.node().state;
        let _ = state
            .receive_group_copy(
                b.id,
                copy.clone(),
                None,
                crate::groups::message_outbox::Via::Contact,
            )
            .await
            .unwrap();
    }
    request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    let before = a.node().state.groupmsg.refused();
    assert!(
        a.node()
            .state
            .receive_group_copy(
                b.id,
                copy.clone(),
                None,
                crate::groups::message_outbox::Via::Contact
            )
            .await
            .unwrap()
            .is_none()
    );
    let after = a.node().state.groupmsg.refused();
    assert_eq!(
        after.get("rate_limited").copied().unwrap_or(0),
        before.get("rate_limited").copied().unwrap_or(0) + 1
    );
    assert_eq!(
        after.get("needs_witness").copied().unwrap_or(0),
        before.get("needs_witness").copied().unwrap_or(0),
        "the gate came first"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_with_a_lost_receipt_is_confirmed_by_a_receipt_query() {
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
        b.node()
            .state
            .groupmsg
            .drop_receipts
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let message = send(&a, group, "receipt lost").await;
        wait_message(&b, group, "receipt lost").await;
        wait_delivered(&a, group, &message, 1).await;
        let rows = outbox(&a, group).await;
        // Delivered by asking, not by writing the copy again.
        let row = &rows["records"][0]["deliveries"][0];
        // The query was used (the point of the test). A second one is allowed: under load the
        // first answer can arrive after the next due time, and nothing is wrong with that.
        assert!(row["receipt_queries"].as_u64().unwrap() >= 1, "{rows}");
        assert_eq!(row["state"], "delivered", "{rows}");
        // Held once.
        let held = messages(&b, group)
            .await
            .iter()
            .filter(|m| m["text"] == "receipt lost")
            .count();
        assert_eq!(held, 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_messages_blocked_contact_over_a_ratcheted_session() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // Establish the session first, so the blocked copy travels ratcheted.
    let first = send(&a, group, "before the block").await;
    wait_delivered(&a, group, &first, 1).await;
    request(&b, Request::ContactBlock { contact: a.id }).await;
    let message = send(&a, group, "after the block").await;
    wait_delivered(&a, group, &message, 1).await;
    let rows = messages(&b, group).await;
    assert!(rows.iter().all(|row| row["text"] != "after the block"));
    assert!(rows.iter().any(|row| row["message_id"] == message));
    // Ordinary text over the same session stays blocked.
    let before = b.node().status()["blocked_dropped"].as_u64().unwrap();
    a.send(&b, "personal", 500).await;
    wait_blocked_dropped(&b, before + 1).await;
    // The blocker's own copy still reaches the blocked contact, and a retract of the blocked
    // author's message is still accepted as a stub holder.
    let reply = send(&b, group, "from the blocker").await;
    wait_delivered(&b, group, &reply, 1).await;
    wait_message(&a, group, "from the blocker").await;
    // Unblocking leaves later messages visible again.
    request(&b, Request::ContactUnblock { contact: a.id }).await;
    let later = send(&a, group, "after unblock").await;
    wait_delivered(&a, group, &later, 1).await;
    wait_message(&b, group, "after unblock").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_outbox_forget_is_not_requeued_after_a_restart() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let message = send(&a, group, "finished").await;
    wait_delivered(&a, group, &message, 1).await;
    request(
        &a,
        Request::GroupMessageForget {
            group,
            message: message.clone(),
        },
    )
    .await;
    assert_eq!(outbox(&a, group).await["total"], 0);
    a.stop().await;
    start(&mut a, &[&b]).await;
    // Absence check: a restart must not requeue the removed record; give the repair scan time
    // to (wrongly) do it.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(
        outbox(&a, group).await["total"],
        0,
        "nothing is queued again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_skips_a_member_who_is_not_a_pinned_contact_and_says_why() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // The member stays in the group but is no longer a pinned contact of the sender.
    a.node().state.contacts.write().unwrap().remove(&b.id);
    let value = request(
        &a,
        Request::GroupMessageSend {
            group,
            text: "nobody to copy".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(value["fanout_copies"], 0, "{value}");
    assert_eq!(
        value["skipped"][0]["reason"], "needs Protected Links (group-only exchange)",
        "{value}"
    );
    assert_eq!(value["skipped"][0]["member"], json!(b.id));
    let rows = outbox(&a, group).await;
    assert_eq!(
        rows["records"][0]["skipped"][0]["reason"],
        "needs Protected Links (group-only exchange)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_gets_no_copy_for_a_replacement_key_until_it_is_approved() {
    let (mut owner, old, replacement) = (Peer::new("owner"), Peer::new("old"), Peer::new("new"));
    start(&mut owner, &[&old]).await;
    let value = request(
        &owner,
        Request::GroupCreate {
            name: "Keys".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    request(
        &owner,
        Request::GroupAdd {
            group,
            contact: old.id,
            label: String::new(),
        },
    )
    .await;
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
            crate::groups::Operation::Write(pathweft_core::group::EventBody::Add {
                identity: replacement.key,
                replaces: Some(old.id),
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let event = introduction["event"].as_str().unwrap().to_owned();
    // Not pinned yet: the introduction is pending and no copy is made.
    let pending = request(
        &owner,
        Request::GroupMessageSend {
            group,
            text: "not yet".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(pending["fanout_copies"], 0, "{pending}");
    // Pinned with the exact key: verified, so a copy is made.
    owner.node().state.add_contact(replacement.key).unwrap();
    let verified = request(
        &owner,
        Request::GroupMessageSend {
            group,
            text: "verified".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(verified["fanout_copies"], 1, "{verified}");
    request(
        &owner,
        Request::GroupKeyReject {
            group,
            old: old.id,
            new: replacement.id,
            event: event.clone(),
        },
    )
    .await;
    let rejected = request(
        &owner,
        Request::GroupMessageSend {
            group,
            text: "still not".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(rejected["fanout_copies"], 0, "{rejected}");
    assert_eq!(
        rejected["skipped"][0]["reason"], "the member's key change is not approved",
        "{rejected}"
    );
    request(
        &owner,
        Request::GroupKeyApprove {
            group,
            old: old.id,
            new: replacement.id,
            event,
        },
    )
    .await;
    let approved = request(
        &owner,
        Request::GroupMessageSend {
            group,
            text: "now".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(approved["fanout_copies"], 1, "{approved}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_blocked_before_any_session_exists_still_delivers_both_ways() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    request(&b, Request::ContactBlock { contact: a.id }).await;
    let first = send(&a, group, "first flight to a blocker").await;
    wait_delivered(&a, group, &first, 1).await;
    let reply = send(&b, group, "first flight from the blocker").await;
    wait_delivered(&b, group, &reply, 1).await;
    wait_message(&a, group, "first flight from the blocker").await;
    let rows = messages(&b, group).await;
    assert!(
        rows.iter()
            .all(|row| row["text"] != "first flight to a blocker")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_blocked_contact_receipt_query_is_answered_and_copies_stay_stubs() {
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
        request(&b, Request::ContactBlock { contact: a.id }).await;
        b.node()
            .state
            .groupmsg
            .drop_receipts
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let message = send(&a, group, "stub only").await;
        wait_delivered(&a, group, &message, 1).await;
        let rows = outbox(&a, group).await;
        assert!(
            rows["records"][0]["deliveries"][0]["receipt_queries"]
                .as_u64()
                .unwrap()
                >= 1,
            "a stub-only copy is confirmed by asking: {rows}"
        );
        assert!(
            messages(&b, group)
                .await
                .iter()
                .all(|m| m["text"] != "stub only")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_blocked_contact_replayed_ciphertext_changes_nothing() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let warm = send(&a, group, "warm up").await;
    wait_delivered(&a, group, &warm, 1).await;
    request(&b, Request::ContactBlock { contact: a.id }).await;
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(1000, std::sync::atomic::Ordering::SeqCst);
    let received_at = |peer: &Peer| {
        peer.node().status()["group_messages"]["received"]
            .as_u64()
            .unwrap()
    };
    let received_first = received_at(&b);
    let message = send(&a, group, "replayed").await;
    // Wait for the copy to be written, then take the sealed packet from the outbox.
    let packet = timeout(Duration::from_secs(20), async {
        loop {
            let found = {
                let boxes = a.node().state.groupmsg.outboxes.lock().unwrap();
                let id = hex::decode(&message).unwrap();
                boxes
                    .get(group)
                    .and_then(|outbox| outbox.record(id.as_slice().try_into().unwrap()))
                    .and_then(|record| record.row(b.id))
                    .filter(|row| row.written)
                    .and_then(|row| row.packet.clone())
            };
            if let Some(packet) = found {
                break packet;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // The original copy has been taken in (counted) before the replays start.
    timeout(Duration::from_secs(10), async {
        while received_at(&b) == received_first {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the original copy reached B");
    let status = |peer: &Peer, key: &str| peer.node().status()[key].as_u64().unwrap();
    let before = received_at(&b);
    let (resets, blocked) = (status(&b, "resets_sent"), status(&b, "blocked_dropped"));
    let a_resets = status(&a, "resets_received");
    for _ in 0..3 {
        let mut stream = TcpStream::connect(b.addr).await.unwrap();
        wire::write(&mut stream, &packet).await.unwrap();
    }
    // Wait until the three replays were seen (each is counted as a blocked drop), not for a time.
    wait_blocked_dropped(&b, blocked + 3).await;
    // The replays are dropped without a reset and without a second store; the session still works.
    assert_eq!(
        status(&b, "resets_sent"),
        resets,
        "no session reset was asked for"
    );
    assert_eq!(status(&a, "resets_received"), a_resets);
    assert_eq!(
        b.node().status()["group_messages"]["received"]
            .as_u64()
            .unwrap(),
        before,
        "a replayed ciphertext is not read again"
    );
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let later = send(&a, group, "after the replay").await;
    wait_delivered(&a, group, &later, 1).await;
    wait_delivered(&a, group, &message, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_plain_copy_after_a_ratcheted_session_is_refused() {
    use crate::groups::message_outbox::delivery_id;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let first = send(&a, group, "ratcheted").await;
    wait_delivered(&a, group, &first, 1).await;
    let items = a
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&a.node().state.identity), group, 0)
        .await
        .unwrap();
    let item = &items[0];
    let copy = GroupMessageCopy::new(delivery_id(&item.id, b.id), group, &item.wire).unwrap();
    let packet = a
        .node()
        .state
        .identity
        .seal(b.key, Payload::GroupMsg(copy))
        .unwrap();
    let mut stream = TcpStream::connect(b.addr).await.unwrap();
    wire::write(&mut stream, &packet).await.unwrap();
    timeout(Duration::from_secs(8), async {
        while refused_count(&b, "plain_after_secure") == 0 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // Refused exactly once, and nothing of it was stored or answered.
    assert_eq!(refused_count(&b, "plain_after_secure"), 1);
    assert_eq!(
        messages(&b, group)
            .await
            .iter()
            .filter(|row| row["message_id"] == first)
            .count(),
        1,
        "the refused copy added nothing to what B already held"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_lost_receipt_and_lost_answer_end_in_a_redelivery_that_is_held_once() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // The receipt and the answer to the first query are both lost.
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let message = send(&a, group, "needs a second try").await;
    wait_message(&b, group, "needs a second try").await;
    timeout(Duration::from_secs(120), async {
        loop {
            let states = delivery_states(&outbox(&a, group).await, &message);
            if states.iter().all(|(_, state)| state == "delivered") {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}", futures_free_outbox(&a, group)));
    let held = messages(&b, group)
        .await
        .iter()
        .filter(|m| m["text"] == "needs a second try")
        .count();
    assert_eq!(held, 1);
}

/// Eight members that are pinned contacts and answered a probe once but are now unreachable (no
/// node listens at their address), and one reachable member that sorts last in the snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_reachable_member_is_delivered_while_eight_unreachable_members_wait() {
    let mut peers: Vec<Peer> = (0..9).map(|i| Peer::new(&format!("p{i}"))).collect();
    peers.sort_by_key(|peer| peer.id);
    let mut b = peers.pop().unwrap();
    let ghosts = peers;
    let mut a = Peer::new("a");
    let mut contacts: Vec<&Peer> = ghosts.iter().collect();
    contacts.push(&b);
    start(&mut a, &contacts).await;
    start(&mut b, &[&a]).await;
    let value = request(
        &a,
        Request::GroupCreate {
            name: "Ghosts".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    for ghost in &ghosts {
        request(
            &a,
            Request::GroupAdd {
                group,
                contact: ghost.id,
                label: String::new(),
            },
        )
        .await;
    }
    for event in events(&a, group).await {
        request(
            &b,
            Request::GroupIngest {
                group,
                contact: a.id,
                events: vec![event],
            },
        )
        .await;
    }
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    let expected = events(&a, group).await;
    wait_log(&b, group, &expected).await;
    for ghost in &ghosts {
        a.node().state.groupmsg.assume_supported(ghost.id);
    }
    let message = send(&a, group, "past the ghosts").await;
    // The reachable member is not starved by eight copies that cannot be written: each of those
    // gives up its packet and its place in the window, so the ninth gets one at once.
    timeout(Duration::from_secs(30), async {
        loop {
            let states = delivery_states(&outbox(&a, group).await, &message);
            if states
                .iter()
                .any(|(member, state)| *member == b.id.to_string() && state == "delivered")
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("starved: {}", futures_free_outbox(&a, group)));
    wait_message(&b, group, "past the ghosts").await;
    // The ghosts hold no packet and wait, queued, for a later reseal.
    let rows = outbox(&a, group).await;
    let record = &rows["records"][0];
    for row in record["deliveries"].as_array().unwrap() {
        if row["member"] != json!(b.id) {
            // A ghost row is queued (waiting for a later reseal) or, just before its first
            // failed write is recorded, in flight: both are fine, the point is that B was
            // delivered while the ghosts held at most eight packets.
            let state = row["state"].as_str().unwrap();
            assert!(state == "queued" || state == "in_flight", "{rows}");
            if state == "queued" && !row["reason"].is_null() {
                assert_eq!(row["reason"], "connect_failed", "{rows}");
            }
        }
    }
    let boxes = a.node().state.groupmsg.outboxes.lock().unwrap();
    let held = boxes
        .get(group)
        .unwrap()
        .records()
        .iter()
        .flat_map(|record| &record.deliveries)
        .filter(|row| row.holds_packet())
        .count();
    assert!(held <= 8, "{held} packets held");
}

/// An item of `author` for `recipient`, taken from the author's own store (the author's own
/// outbox cannot deliver it: the recipients are muted).
async fn own_item(author: &Peer, group: NodeId) -> crate::groups::messages::OwnItem {
    let items = author
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&author.node().state.identity), group, 0)
        .await
        .unwrap();
    items.into_iter().next().unwrap()
}

pub(super) fn mute(peer: &Peer) {
    peer.node()
        .state
        .groupmsg
        .mute
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn refused_count(peer: &Peer, reason: &str) -> u64 {
    peer.node()
        .state
        .groupmsg
        .refused()
        .get(reason)
        .copied()
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_relayed_by_another_member_is_refused_as_not_the_author_with_no_receipt() {
    use crate::groups::message_outbox::delivery_id;
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    // A and B never answer a probe, so C's own copies stay unsent and the test controls what
    // reaches A. Mute before the group exists so no automatic probe can settle on v2 first.
    mute(&a);
    mute(&b);
    let group = group_of(&a, &[&b, &c]).await;
    send(&c, group, "written by c").await;
    let item = own_item(&c, group).await;
    // B holds a valid copy of C's item (correct group, signature and delivery ID for A) and
    // relays it as its own copy.
    let copy = GroupMessageCopy::new(delivery_id(&item.id, a.id), group, &item.wire).unwrap();
    let packet = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::GroupMsg(copy))
        .unwrap();
    let before = refused_count(&a, "not_the_author");
    let receipts = a.node().status()["group_messages"]["receipts_sent"]
        .as_u64()
        .unwrap();
    let mut stream = TcpStream::connect(a.addr).await.unwrap();
    wire::write(&mut stream, &packet).await.unwrap();
    timeout(Duration::from_secs(10), async {
        while refused_count(&a, "not_the_author") == before {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the relayed item is refused");
    // Nothing stored, no receipt sent.
    assert!(
        messages(&a, group)
            .await
            .iter()
            .all(|row| row["author"] != json!(c.id))
    );
    assert_eq!(
        a.node().status()["group_messages"]["receipts_sent"]
            .as_u64()
            .unwrap(),
        receipts
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_with_a_wrong_delivery_id_is_refused() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    mute(&a);
    send(&b, group, "wrong id").await;
    let item = own_item(&b, group).await;
    // A delivery ID derived for some other recipient, and a random one.
    for id in [
        crate::groups::message_outbox::delivery_id(&item.id, b.id),
        Uuid::new_v4(),
    ] {
        let copy = GroupMessageCopy::new(id, group, &item.wire).unwrap();
        let before = refused_count(&a, "delivery_id");
        let answer = a
            .node()
            .state
            .receive_group_copy(
                b.id,
                copy,
                None,
                crate::groups::message_outbox::Via::Contact,
            )
            .await
            .unwrap();
        assert!(answer.is_none());
        assert_eq!(refused_count(&a, "delivery_id"), before + 1);
    }
    assert!(
        messages(&a, group)
            .await
            .iter()
            .all(|row| row["text"] != "wrong id")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_from_a_member_whose_key_is_not_approved_is_refused() {
    let (mut owner, old, mut replacement) =
        (Peer::new("owner"), Peer::new("old"), Peer::new("new"));
    // The owner pins the exact key from the start (so it has a route back and a copy can flow).
    start(&mut owner, &[&old, &replacement]).await;
    start(&mut replacement, &[&owner]).await;
    let value = request(
        &owner,
        Request::GroupCreate {
            name: "Keys".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(value["group"].clone()).unwrap();
    request(
        &owner,
        Request::GroupAdd {
            group,
            contact: old.id,
            label: String::new(),
        },
    )
    .await;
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
            crate::groups::Operation::Write(pathweft_core::group::EventBody::Add {
                identity: replacement.key,
                replaces: Some(old.id),
                label: String::new(),
            }),
        )
        .await
        .unwrap();
    let event = introduction["event"].as_str().unwrap().to_owned();
    for log_event in events(&owner, group).await {
        request(
            &replacement,
            Request::GroupIngest {
                group,
                contact: owner.id,
                events: vec![log_event],
            },
        )
        .await;
    }
    // The key change is verified by the pin; the owner then rejects it.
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
    let message = send(&replacement, group, "from an unapproved key").await;
    timeout(Duration::from_secs(60), async {
        while refused_count(&owner, "key_not_approved") == 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}", owner.node().status()["group_messages"]));
    assert!(
        messages(&owner, group)
            .await
            .iter()
            .all(|row| row["text"] != "from an unapproved key")
    );
    // The sender never gets a receipt for it.
    let states = delivery_states(&outbox(&replacement, group).await, &message);
    assert!(
        states.iter().all(|(_, state)| state != "delivered"),
        "{states:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_sender_paused_for_malformed_frames_is_refused() {
    use crate::groups::message_outbox::delivery_id;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    mute(&a);
    send(&b, group, "valid but late").await;
    let item = own_item(&b, group).await;
    let valid = GroupMessageCopy::new(delivery_id(&item.id, a.id), group, &item.wire).unwrap();
    // Twenty malformed frames in an hour pause the sender for the rest of it.
    let malformed: GroupMessageCopy = serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "group_id": group,
        "wire": "AAAA",
    }))
    .unwrap();
    for _ in 0..20 {
        assert!(
            a.node()
                .state
                .receive_group_copy(
                    b.id,
                    malformed.clone(),
                    None,
                    crate::groups::message_outbox::Via::Contact
                )
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(refused_count(&a, "malformed"), 20);
    let answer = a
        .node()
        .state
        .receive_group_copy(
            b.id,
            valid,
            None,
            crate::groups::message_outbox::Via::Contact,
        )
        .await
        .unwrap();
    assert!(answer.is_none(), "a paused sender gets no receipt");
    assert_eq!(refused_count(&a, "paused"), 1);
    assert!(
        messages(&a, group)
            .await
            .iter()
            .all(|row| row["text"] != "valid but late")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_group_sends_at_fifteen_of_sixteen_records_leave_no_unqueued_item() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    for i in 0..15 {
        send(&a, group, &format!("m{i}")).await;
    }
    let one = a.node().request(Request::GroupMessageSend {
        group,
        text: "racer one".into(),
        lifetime_ms: None,
        hops: None,
    });
    let two = a.node().request(Request::GroupMessageSend {
        group,
        text: "racer two".into(),
        lifetime_ms: None,
        hops: None,
    });
    let (one, two) = tokio::join!(one, two);
    // Exactly one of them takes the last place; the other is refused before it is signed.
    assert_eq!(
        [&one, &two].iter().filter(|response| response.ok).count(),
        1,
        "{:?} {:?}",
        one.error,
        two.error
    );
    let refused = if one.ok { &two } else { &one };
    assert!(refused.error.as_ref().unwrap().contains("16 records"));
    // No signed message without a record: 16 stored, 16 queued, no number spent for the loser.
    assert_eq!(messages(&a, group).await.len(), 16);
    assert_eq!(outbox(&a, group).await["total"], 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_send_whose_enqueue_fails_after_the_save_is_repaired_by_reconcile() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    a.node()
        .state
        .groupmsg
        .fail_enqueue
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let failed = a
        .node()
        .request(Request::GroupMessageSend {
            group,
            text: "saved first".into(),
            lifetime_ms: None,
            hops: None,
        })
        .await;
    assert!(!failed.ok);
    assert!(
        failed
            .error
            .unwrap()
            .contains("saved but could not be queued")
    );
    // The item is held by the store and reaches the member through the repair, with the default
    // hops and lifetime, without a restart.
    wait_message(&a, group, "saved first").await;
    wait_message(&b, group, "saved first").await;
    assert_eq!(outbox(&a, group).await["total"], 1);
}

/// Finding C: two sends race, the first enqueue fails after its item was saved. The second send
/// waits on the send lock, and its record would move the file's mark past the first item. Both
/// items must end up queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_a_failed_enqueue_is_not_left_behind_by_a_later_send() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    a.node()
        .state
        .groupmsg
        .fail_enqueue
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let one = a.node().request(Request::GroupMessageSend {
        group,
        text: "racer one".into(),
        lifetime_ms: None,
        hops: None,
    });
    let two = a.node().request(Request::GroupMessageSend {
        group,
        text: "racer two".into(),
        lifetime_ms: None,
        hops: None,
    });
    let (one, two) = tokio::join!(one, two);
    // The first to take the lock fails to queue; the repair before the other send queues it.
    assert_eq!(
        [&one, &two].iter().filter(|response| response.ok).count(),
        1,
        "{:?} {:?}",
        one.error,
        two.error
    );
    assert_eq!(messages(&a, group).await.len(), 2);
    assert_eq!(outbox(&a, group).await["total"], 2);
    wait_message(&b, group, "racer one").await;
    wait_message(&b, group, "racer two").await;
}

/// The same, with the send future dropped between the save and the record: the next send (and
/// the scan) repairs it, because the group was marked as not reconciled before the save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_cancelled_send_is_repaired_by_the_next_send() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    send(&a, group, "first").await;
    // Mimic a send cut off after its item was saved: sign and save through the store only.
    let state = &a.node().state;
    let sent = state
        .groups
        .message_send(Arc::clone(&state.identity), group, "orphan".into())
        .await
        .unwrap();
    assert!(matches!(sent, crate::groups::messages::Sent::Saved(_)));
    state.groupmsg.reconciled_remove(group);
    send(&a, group, "after the cut").await;
    assert_eq!(messages(&a, group).await.len(), 3);
    assert_eq!(outbox(&a, group).await["total"], 3);
}

/// Finding H: a send that will be refused (the owner has left the group) must not prune a
/// delivered record to make room for a message that is never written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_send_that_is_refused_prunes_nothing() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    for i in 0..16 {
        let message = send(&a, group, &format!("m{i}")).await;
        wait_delivered(&a, group, &message, 1).await;
    }
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    let pruned = |peer: &Peer| {
        peer.node().status()["group_messages"]["pruned"]
            .as_u64()
            .unwrap()
    };
    let before = pruned(&a);
    let response = request(
        &a,
        Request::GroupMessageSend {
            group,
            text: "after leaving".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(response["queued"], false, "{response}");
    assert_eq!(pruned(&a), before, "a refused send pruned a record");
    assert_eq!(outbox(&a, group).await["total"], 16);
}

/// A send for a group the owner has left ran no repair, so it must not mark the group as
/// reconciled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_send_that_ran_no_repair_does_not_mark_the_group_reconciled() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    send(&a, group, "before").await;
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    let runtime = &a.node().state.groupmsg;
    runtime.reconciled_remove(group);
    let response = request(
        &a,
        Request::GroupMessageSend {
            group,
            text: "after leaving".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(response["queued"], false, "{response}");
    assert!(
        !runtime.is_reconciled(group),
        "a send that ran no repair marked the group as reconciled"
    );
    // A group the node never heard of the same.
    let stranger = Peer::new("stranger").id;
    let response = a
        .node()
        .request(Request::GroupMessageSend {
            group: stranger,
            text: "nowhere".into(),
            lifetime_ms: None,
            hops: None,
        })
        .await;
    assert!(!runtime.is_reconciled(stranger), "{:?}", response.error);
}

/// Finding H, second half: the repair runs before anything is pruned. A repair that fails for
/// a reason other than a full outbox leaves the delivered records in place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_failed_repair_prunes_nothing() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    for i in 0..16 {
        let message = send(&a, group, &format!("m{i}")).await;
        wait_delivered(&a, group, &message, 1).await;
    }
    let pruned = |peer: &Peer| {
        peer.node().status()["group_messages"]["pruned"]
            .as_u64()
            .unwrap()
    };
    let before = pruned(&a);
    a.node()
        .state
        .groupmsg
        .fail_repair
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let failed = a
        .node()
        .request(Request::GroupMessageSend {
            group,
            text: "repair fails".into(),
            lifetime_ms: None,
            hops: None,
        })
        .await;
    assert!(!failed.ok);
    assert!(
        failed.error.unwrap().contains("try again in a moment"),
        "a repair that failed for another reason keeps the old message"
    );
    assert_eq!(pruned(&a), before, "a failed repair pruned a record");
    assert_eq!(outbox(&a, group).await["total"], 16);
    // The next send repairs (nothing to do) and prunes one record for the new one.
    send(&a, group, "repair works").await;
    assert_eq!(pruned(&a), before + 1);
}

/// Finding H: a repair stopped by a full outbox names `pathweft group outbox-forget`, not "try
/// again in a moment". 15 undelivered records, two saved items without a record: the first
/// takes the last place, the second has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_repair_stopped_by_a_full_outbox_names_outbox_forget() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    for i in 0..15 {
        send(&a, group, &format!("m{i}")).await;
    }
    let state = &a.node().state;
    for orphan in ["orphan one", "orphan two"] {
        let sent = state
            .groups
            .message_send(Arc::clone(&state.identity), group, orphan.into())
            .await
            .unwrap();
        assert!(matches!(sent, crate::groups::messages::Sent::Saved(_)));
    }
    state.groupmsg.reconciled_remove(group);
    let refused = a
        .node()
        .request(Request::GroupMessageSend {
            group,
            text: "no place".into(),
            lifetime_ms: None,
            hops: None,
        })
        .await;
    assert!(!refused.ok);
    let error = refused.error.unwrap();
    assert!(error.contains("pathweft group outbox-forget"), "{error}");
    assert!(!error.contains("try again in a moment"), "{error}");
}

/// Finding A: a copy whose packet cannot be saved after its ratchet step was spent counts
/// against the row's reseal cap and pauses, even while the disk keeps failing: one step, not one
/// every pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_failed_outbox_save_after_the_ratchet_step_costs_one_reseal() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    // This test counts live outbox ratchet steps and reseal pauses; keep automatic catch-up
    // probes and walks off the same session from before the group exists so they cannot add
    // steps or be in flight when the count starts.
    a.node().state.quiet_catchup_for_test();
    b.node().state.quiet_catchup_for_test();
    a.node().state.groupmsg.assume_supported(b.id);
    let group = group_of(&a, &[&b]).await;
    let path = a.node().state.groupmsg.outboxes.lock().unwrap().path(group);
    // The enqueue write succeeds; every later save of the file fails.
    crate::storage::fail_after_rename::arm_after(&path, 1);
    let steps = |peer: &Peer| {
        peer.node()
            .state
            .groupmsg
            .counters
            .steps_spent
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = steps(&a);
    let message = send(&a, group, "the disk fails").await;
    let id: [u8; 32] = hex::decode(&message).unwrap().try_into().unwrap();
    let reseals = |peer: &Peer| {
        peer.node()
            .state
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .get(group)
            .and_then(|outbox| outbox.record(&id))
            .and_then(|record| record.row(b.id))
            .map(|row| row.reseals)
    };
    timeout(Duration::from_secs(10), async {
        while reseals(&a) != Some(1) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the failed seal was counted");
    let spent = steps(&a);
    assert_eq!(spent - before, 1, "the seal spent one ratchet step");
    // Absence check: the paused row must not seal again in this time (the pause is 5 s), so no
    // further step is spent although the file still cannot be saved.
    sleep(Duration::from_millis(1500)).await;
    crate::storage::fail_after_rename::disarm(&path);
    assert_eq!(steps(&a), spent, "one ratchet step, not one per pass");
    assert_eq!(reseals(&a), Some(1));
}

fn session_file_of(peer: &Peer, contact: NodeId) -> std::path::PathBuf {
    peer.dir
        .0
        .join("control.sock.sessions")
        .join(format!("{contact}.json"))
}

/// Wait until `path` stops changing (a group-network handshake that began before the block can
/// still be finishing its second session write).
async fn wait_file_stable(path: &std::path::Path) {
    let mut previous = std::fs::read(path).ok();
    timeout(Duration::from_secs(10), async {
        loop {
            sleep(Duration::from_millis(250)).await;
            let current = std::fs::read(path).ok();
            if current == previous && current.is_some() {
                break;
            }
            previous = current;
        }
    })
    .await
    .expect("session file settles");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_restart_from_a_blocked_strict_contact_is_dropped_with_no_state_change() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let first = send(&a, group, "before the restart").await;
    wait_delivered(&a, group, &first, 1).await;
    // B blocks A and asks for strict restarts. A loses its session and restarts with a first
    // flight carrying a valid group copy.
    request(&b, Request::ContactBlock { contact: a.id }).await;
    request(
        &b,
        Request::SetStrictRestart {
            contact: a.id,
            strict: true,
        },
    )
    .await;
    a.stop().await;
    let path = session_file_of(&a, b.id);
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["sessions"] = json!([]);
    file["active"] = Value::Null;
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    start_secure(&mut a, &[&b]).await;
    // The capability answer is not what this test is about.
    a.node().state.groupmsg.assume_supported(b.id);
    let before = std::fs::read(session_file_of(&b, a.id)).unwrap();
    let dropped = b.node().status()["blocked_dropped"].as_u64().unwrap();
    let second = send(&a, group, "after the restart").await;
    // The copy reaches B as a first flight and is dropped: no request, no event, no text, no
    // receipt, and the session file is byte for byte as it was.
    timeout(Duration::from_secs(30), async {
        while b.node().status()["blocked_dropped"].as_u64().unwrap() == dropped {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no first flight arrived: {}",
            futures_free_outbox(&a, group)
        )
    });
    assert!(b.events_named("restart_requested").is_empty());
    assert_eq!(std::fs::read(session_file_of(&b, a.id)).unwrap(), before);
    let rows = messages(&b, group).await;
    assert!(rows.iter().all(|row| row["message_id"] != second));
    let states = delivery_states(&outbox(&a, group).await, &second);
    assert!(
        states.iter().all(|(_, state)| state != "delivered"),
        "{states:?}"
    );
}

/// D-45(a): a blocked contact's first flight or restart that carries a group copy is accepted
/// only while a group joins the two of us. With no shared group it is dropped and nothing is
/// saved: no session, no text, no receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_blocked_handshake_without_a_shared_group_is_dropped_with_no_state_change() {
    for restart in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        start_secure(&mut a, &[&b]).await;
        start_secure(&mut b, &[&a]).await;
        let group = group_of(&a, &[&b]).await;
        if restart {
            let first = send(&a, group, "before the restart").await;
            wait_delivered(&a, group, &first, 1).await;
        }
        // B blocks A and forgets the group: nothing joins the two of them any more. A does not
        // know, and keeps sending.
        request(&b, Request::ContactBlock { contact: a.id }).await;
        request(&b, Request::GroupForget { group }).await;
        assert!(
            !b.node().state.groups.shares_group(b.id, a.id),
            "no shared group"
        );
        if restart {
            // A loses its session: its next copy is a first flight against B's old session,
            // a restart (B is not strict).
            a.stop().await;
            let path = session_file_of(&a, b.id);
            let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            file["sessions"] = json!([]);
            file["active"] = Value::Null;
            std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
            start_secure(&mut a, &[&b]).await;
        }
        a.node().state.groupmsg.assume_supported(b.id);
        wait_file_stable(&session_file_of(&b, a.id)).await;
        let before = std::fs::read(session_file_of(&b, a.id)).ok();
        let dropped = b.node().status()["blocked_dropped"].as_u64().unwrap();
        let received = b.node().status()["group_messages"]["received"]
            .as_u64()
            .unwrap();
        let second = send(&a, group, "after the handshake").await;
        timeout(Duration::from_secs(30), async {
            while b.node().status()["blocked_dropped"].as_u64().unwrap() == dropped {
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "restart={restart}: no first flight arrived: {}",
                futures_free_outbox(&a, group)
            )
        });
        assert_eq!(
            std::fs::read(session_file_of(&b, a.id)).ok(),
            before,
            "restart={restart}: the session file changed"
        );
        assert_eq!(
            b.node().status()["group_messages"]["received"]
                .as_u64()
                .unwrap(),
            received,
            "restart={restart}: the copy was read"
        );
        assert!(b.events_named("restart_requested").is_empty());
        let states = delivery_states(&outbox(&a, group).await, &second);
        assert!(
            states.iter().all(|(_, state)| state != "delivered"),
            "restart={restart}: {states:?}"
        );
    }
}

/// Finding G: a replayed probe must not take the answer slot of the real one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_replayed_probe_does_not_take_the_answer_slot() {
    use pathweft_core::GroupMessageCapability;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let probe = |challenge| {
        let payload = Payload::GroupMsgCapability(GroupMessageCapability {
            version: GroupMessageCapability::VERSION,
            challenge,
            response: false,
        });
        a.node().state.identity.seal(b.key, payload).unwrap()
    };
    let state = &b.node().state;
    let packet = probe(Uuid::new_v4());
    let payload = state.identity.open_authenticated(a.key, &packet).unwrap();
    state
        .receive_group_family(
            a.key,
            &packet,
            payload.clone(),
            crate::node::groupmsg::CatchupLane::Direct,
        )
        .await
        .unwrap();
    assert!(
        state.groupmsg.answer_slot_taken(a.id),
        "the first probe is answered"
    );
    // The slot frees up (ten seconds pass); the same envelope arrives again.
    state.groupmsg.free_answer_slot(a.id);
    state
        .receive_group_family(
            a.key,
            &packet,
            payload,
            crate::node::groupmsg::CatchupLane::Direct,
        )
        .await
        .unwrap();
    assert!(
        !state.groupmsg.answer_slot_taken(a.id),
        "a replayed probe took the answer slot"
    );
    assert_eq!(refused_count(&b, "replayed"), 1);
    // A new probe in a new envelope is answered as before.
    let fresh = probe(Uuid::new_v4());
    let payload = state.identity.open_authenticated(a.key, &fresh).unwrap();
    state
        .receive_group_family(
            a.key,
            &fresh,
            payload,
            crate::node::groupmsg::CatchupLane::Direct,
        )
        .await
        .unwrap();
    assert!(state.groupmsg.answer_slot_taken(a.id));
}

/// A plain packet of `peer`'s own item (or receipt query) for `to`, with one fixed envelope ID.
async fn plain_packet(from: &Peer, to: &Peer, group: NodeId, query: bool) -> Envelope {
    use crate::groups::message_outbox::delivery_id;
    let item = own_item(from, group).await;
    let id = delivery_id(&item.id, to.id);
    let payload = if query {
        Payload::GroupMsgReceiptRequest(pathweft_core::GroupMessageReceipt {
            message_id: id,
            group_id: group,
        })
    } else {
        Payload::GroupMsg(GroupMessageCopy::new(id, group, &item.wire).unwrap())
    };
    from.node().state.identity.seal(to.key, payload).unwrap()
}

/// A captured plain copy or receipt query, replayed past the hourly frame limit, must not lock
/// the real sender out (finding E): the budget is charged once per envelope, and a repeat of the
/// same envelope is still answered a few times (the original-packet retry of D-23).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_replayed_plain_frames_do_not_lock_the_real_sender_out() {
    for query in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        start(&mut a, &[&b]).await;
        start(&mut b, &[&a]).await;
        let group = group_of(&a, &[&b]).await;
        // A real copy first (so B holds the item and A has been answered once), then a packet
        // of the same item and a fixed envelope ID, as an eavesdropper would have captured it.
        let first = send(&a, group, "captured").await;
        wait_delivered(&a, group, &first, 1).await;
        let packet = plain_packet(&a, &b, group, query).await;
        for _ in 0..140 {
            let mut stream = TcpStream::connect(b.addr).await.unwrap();
            wire::write(&mut stream, &packet).await.unwrap();
        }
        // Absence check of a different kind: B has no event to wait for when it drops replays,
        // so it is given time to work through the 140 connections before the next real send.
        // Let B work through the replays.
        sleep(Duration::from_millis(1500)).await;
        let fresh = send(&a, group, "fresh after the replays").await;
        wait_message(&b, group, "fresh after the replays").await;
        wait_delivered(&a, group, &fresh, 1).await;
        assert_eq!(
            refused_count(&b, "rate_limited"),
            0,
            "query={query}: replays charged the frame budget"
        );
    }
}

/// A runtime on its own, for tests of the envelope log and the frame gate.
pub(super) fn bare_runtime(owner: &Peer) -> crate::node::groupmsg::Runtime {
    crate::node::groupmsg::Runtime::open(&owner.dir.0.join("control.sock"), owner.id).unwrap()
}

/// The `n`th made-up sender (a pinned contact in the log's eyes: the gate does not care).
pub(super) fn sender(n: u32) -> NodeId {
    format!("{:064x}", u64::from(n) + 1).parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_envelope_guard_answers_a_few_repeats_and_then_drops_without_charging() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (peer, group) = (sender(0), sender(1000));
    let id = Uuid::new_v4();
    let gate = |id, peer, kind| runtime.frame_gate(Some(id), peer, group, kind);
    assert_eq!(gate(id, peer, FrameKind::Copy), Gate::Yes);
    // The first sighting was admitted: its repeats are answered, twice (3 times in all, D-45 b).
    for _ in 0..2 {
        assert_eq!(gate(id, peer, FrameKind::Copy), Gate::Yes);
    }
    assert_eq!(gate(id, peer, FrameKind::Copy), Gate::Replayed);
    assert_eq!(gate(id, peer, FrameKind::Copy), Gate::Replayed);
    // Another envelope is unaffected.
    assert_eq!(gate(Uuid::new_v4(), peer, FrameKind::Copy), Gate::Yes);
}

/// A free repeat belongs to the same sender, group and kind of frame as the first sighting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_free_repeat_needs_the_same_sender_group_and_kind() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (peer, other, group) = (sender(0), sender(1), sender(1000));
    // `peer` is at its limit: only a free repeat can get through.
    let id = Uuid::new_v4();
    assert_eq!(
        runtime.frame_gate(Some(id), peer, group, FrameKind::Copy),
        Gate::Yes
    );
    for _ in 0..127 {
        runtime.frame_gate(Some(Uuid::new_v4()), peer, group, FrameKind::Copy);
    }
    assert_eq!(
        runtime.frame_gate(Some(Uuid::new_v4()), peer, group, FrameKind::Copy),
        Gate::Limited
    );
    // The same sender, group and kind: a free repeat despite the limit.
    assert_eq!(
        runtime.frame_gate(Some(id), peer, group, FrameKind::Copy),
        Gate::Yes
    );
    // Another kind, another group, another sender: a fresh frame, charged (and `peer` is full).
    assert_eq!(
        runtime.frame_gate(Some(id), peer, group, FrameKind::Query),
        Gate::Limited
    );
    assert_eq!(
        runtime.frame_gate(Some(id), peer, sender(1001), FrameKind::Copy),
        Gate::Yes,
        "another group has its own budget"
    );
    // The entry of the first sighting is not taken over by the others (each is keyed apart).
    assert_eq!(
        runtime.frame_gate(Some(id), other, group, FrameKind::Copy),
        Gate::Yes
    );
    assert_eq!(
        runtime.frame_gate(Some(id), peer, group, FrameKind::Copy),
        Gate::Yes
    );
    assert_eq!(
        runtime.frame_gate(Some(id), peer, group, FrameKind::Copy),
        Gate::Replayed,
        "the second free repeat (counting the first above) was the last"
    );
}

/// A pinned contact cannot squat an envelope ID: B uses A's captured ID first, then A's own
/// frame under it is still recorded as A's, and A (at its limit) keeps its free repeats.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_another_senders_use_of_an_envelope_id_does_not_take_the_real_ones_place() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (honest, squatter, group) = (sender(0), sender(1), sender(1000));
    let x = Uuid::new_v4();
    assert_eq!(
        runtime.frame_gate(Some(x), squatter, group, FrameKind::Copy),
        Gate::Yes
    );
    // The honest sender sends 127 other frames, then X as its 128th: at its limit.
    for _ in 0..127 {
        assert_eq!(
            runtime.frame_gate(Some(Uuid::new_v4()), honest, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    assert_eq!(
        runtime.frame_gate(Some(x), honest, group, FrameKind::Copy),
        Gate::Yes
    );
    assert_eq!(
        runtime.frame_gate(Some(Uuid::new_v4()), honest, group, FrameKind::Copy),
        Gate::Limited
    );
    // Replays of the captured frame (and the sender's own same-envelope retry) are free repeats.
    for _ in 0..2 {
        assert_eq!(
            runtime.frame_gate(Some(x), honest, group, FrameKind::Copy),
            Gate::Yes,
            "the squatter's entry took the honest sender's place"
        );
    }
    assert_eq!(
        runtime.frame_gate(Some(x), honest, group, FrameKind::Copy),
        Gate::Replayed
    );
}

/// Finding E: an envelope the frame limit refused must not get through by being sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_refused_envelope_is_refused_again_not_admitted_as_a_repeat() {
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    let runtime = &bare_runtime(&a);
    let group = Peer::new("g").id;
    let copy = |id, peer| runtime.frame_gate(Some(id), peer, group, FrameKind::Copy);
    for _ in 0..128 {
        assert_eq!(copy(Uuid::new_v4(), b.id), Gate::Yes);
    }
    let refused = Uuid::new_v4();
    for _ in 0..4 {
        assert_eq!(
            copy(refused, b.id),
            Gate::Limited,
            "a refused envelope stays refused"
        );
    }
    // An admitted envelope's repeat is still answered without charge (D-23), and a frame of
    // another sender is unaffected.
    let other = Peer::new("c");
    let fine = Uuid::new_v4();
    assert_eq!(copy(fine, other.id), Gate::Yes);
    assert_eq!(copy(fine, other.id), Gate::Yes);
}

/// Finding E (owner decision D-45 b): junk for an unknown group, from an unknown sender or over
/// the limit takes no place in the envelope log, so it cannot push real entries out. The queue
/// that decides eviction is checked as well as the map: a refused frame takes no slot in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_junk_frames_take_no_place_in_the_envelope_log() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    // A group only A knows: B has no store for it.
    let group = group_of(&a, &[]).await;
    send(&a, group, "only a knows").await;
    let item = own_item(&a, group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, b.id),
        group,
        &item.wire,
    )
    .unwrap();
    let runtime = &b.node().state.groupmsg;
    for _ in 0..50 {
        let answer = b
            .node()
            .state
            .receive_group_copy(
                a.id,
                copy.clone(),
                Some(Uuid::new_v4()),
                crate::groups::message_outbox::Via::Contact,
            )
            .await
            .unwrap();
        assert!(answer.is_none());
    }
    assert_eq!(runtime.envelopes_remembered(), 0);
    assert_eq!(runtime.envelope_order_len(), 0);
    assert_eq!(refused_count(&b, "unknown_group"), 50);
    // A sender over its limit leaves no entries and no slots behind either.
    let known = Peer::new("c");
    let known_group = Peer::new("g").id;
    for _ in 0..128 {
        runtime.frame_gate(Some(Uuid::new_v4()), known.id, known_group, FrameKind::Copy);
    }
    let (kept, slots) = (runtime.envelopes_remembered(), runtime.envelope_order_len());
    assert_eq!((kept, slots), (128, 128));
    for _ in 0..50 {
        runtime.frame_gate(Some(Uuid::new_v4()), known.id, known_group, FrameKind::Copy);
    }
    assert_eq!(runtime.envelopes_remembered(), kept);
    assert_eq!(runtime.envelope_order_len(), slots);
}

/// One honest entry, then a limited sender sends 5,000 refused frames: the honest entry is
/// still there and its replay is still a free repeat, not a fresh charge to the honest sender.
async fn real_entry_survives(refuse: impl FnOnce(&crate::node::groupmsg::Runtime, NodeId, NodeId)) {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (honest, noisy, group) = (sender(0), sender(1), sender(1000));
    let real = Uuid::new_v4();
    assert_eq!(
        runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
        Gate::Yes
    );
    // The noisy sender uses up its allowance (128 entries), then is refused over and over.
    for _ in 0..128 {
        runtime.frame_gate(Some(Uuid::new_v4()), noisy, group, FrameKind::Copy);
    }
    let (entries, slots) = (runtime.envelopes_remembered(), runtime.envelope_order_len());
    assert_eq!((entries, slots), (129, 129));
    refuse(runtime, noisy, group);
    assert_eq!(runtime.envelopes_remembered(), entries);
    assert_eq!(runtime.envelope_order_len(), slots);
    // Still a repeat (two free ones, then dropped). An evicted entry would restart as fresh
    // and not be dropped on the fourth sighting.
    for _ in 0..2 {
        assert_eq!(
            runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    assert_eq!(
        runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
        Gate::Replayed,
        "the real entry was pushed out and admitted again as fresh"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_five_thousand_refused_frames_do_not_push_a_real_entry_out() {
    real_entry_survives(|runtime, noisy, group| {
        for _ in 0..5000 {
            assert_eq!(
                runtime.frame_gate(Some(Uuid::new_v4()), noisy, group, FrameKind::Copy),
                Gate::Limited
            );
        }
    })
    .await;
}

/// The same with fresh capability probes, from the sender that is over its limit and others:
/// probes never enter the copy and query log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_five_thousand_fresh_probes_do_not_push_a_real_entry_out() {
    use pathweft_core::GroupMessageCapability;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let state = &b.node().state;
    let runtime = &state.groupmsg;
    let group = sender(1000);
    let (honest, entries) = (sender(0), 1);
    let real = Uuid::new_v4();
    assert_eq!(
        runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
        Gate::Yes
    );
    let slots = runtime.envelope_order_len();
    assert_eq!(slots, entries);
    for _ in 0..5000 {
        let payload = Payload::GroupMsgCapability(GroupMessageCapability {
            version: GroupMessageCapability::VERSION,
            challenge: Uuid::new_v4(),
            response: false,
        });
        let packet = a.node().state.identity.seal(b.key, payload).unwrap();
        let payload = state.identity.open_authenticated(a.key, &packet).unwrap();
        state
            .receive_group_family(
                a.key,
                &packet,
                payload,
                crate::node::groupmsg::CatchupLane::Direct,
            )
            .await
            .unwrap();
    }
    assert_eq!(runtime.envelopes_remembered(), entries);
    assert_eq!(runtime.envelope_order_len(), slots);
    assert!(runtime.probes_remembered(a.id) <= 360);
    for _ in 0..2 {
        assert_eq!(
            runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    assert_eq!(
        runtime.frame_gate(Some(real), honest, group, FrameKind::Copy),
        Gate::Replayed,
        "probes pushed the real entry out"
    );
}

/// The probe guard holds at most what the answer slot allows in an hour per peer, whatever is
/// thrown at it, and an answered probe is a replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_the_probe_guard_is_bounded_per_peer() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (one, two) = (sender(0), sender(1));
    let first = Uuid::new_v4();
    assert!(!runtime.probe_replayed(one, first));
    runtime.probe_answered(one, first);
    assert!(runtime.probe_replayed(one, first));
    assert!(!runtime.probe_replayed(two, first), "keyed per peer");
    for _ in 0..2000 {
        runtime.probe_answered(one, Uuid::new_v4());
    }
    assert_eq!(runtime.probes_remembered(one), 360);
    assert_eq!(runtime.probes_remembered(two), 0);
}

/// A probe gives later frames nothing: a sender at its limit sends a probe, then copies and
/// queries under the probe's envelope ID. All are limited (no free repeat from the probe).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_probe_gives_later_frames_no_free_repeat() {
    use pathweft_core::GroupMessageCapability;
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let state = &b.node().state;
    let runtime = &state.groupmsg;
    let group = sender(1000);
    for _ in 0..128 {
        assert_eq!(
            runtime.frame_gate(Some(Uuid::new_v4()), a.id, group, FrameKind::Copy),
            Gate::Yes
        );
    }
    let payload = Payload::GroupMsgCapability(GroupMessageCapability {
        version: GroupMessageCapability::VERSION,
        challenge: Uuid::new_v4(),
        response: false,
    });
    let probe = a.node().state.identity.seal(b.key, payload).unwrap();
    let payload = state.identity.open_authenticated(a.key, &probe).unwrap();
    state
        .receive_group_family(
            a.key,
            &probe,
            payload,
            crate::node::groupmsg::CatchupLane::Direct,
        )
        .await
        .unwrap();
    assert!(runtime.answer_slot_taken(a.id), "the probe was answered");
    for kind in [FrameKind::Copy, FrameKind::Query] {
        for _ in 0..3 {
            assert_eq!(
                runtime.frame_gate(Some(probe.id), a.id, group, kind),
                Gate::Limited,
                "{kind:?}: a probe's envelope ID gave a free repeat"
            );
        }
    }
}

/// The log of envelope IDs: an entry that expired and was admitted again does not keep its old
/// place and is not evicted early by it, and junk past the limit pushes out the oldest first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_envelope_log_refresh_does_not_keep_the_old_place() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let group = sender(1000);
    let kept = Uuid::new_v4();
    assert_eq!(
        runtime.frame_gate(Some(kept), sender(0), group, FrameKind::Copy),
        Gate::Yes
    );
    // Many senders fill the log almost to its limit (128 frames each).
    for n in 0..4090_u32 {
        let who = sender(1 + n / 100);
        runtime.frame_gate(Some(Uuid::new_v4()), who, group, FrameKind::Copy);
    }
    // An hour passes for the entry; it comes again as a fresh sighting and moves to the back.
    runtime.age_envelope(kept, sender(0), group, FrameKind::Copy);
    assert_eq!(
        runtime.frame_gate(Some(kept), sender(0), group, FrameKind::Copy),
        Gate::Yes
    );
    // Enough newer frames to push the OLD place out, not enough to reach the refreshed one.
    for n in 0..100_u32 {
        let who = sender(200 + n / 100);
        runtime.frame_gate(Some(Uuid::new_v4()), who, group, FrameKind::Copy);
    }
    for _ in 0..2 {
        assert_eq!(
            runtime.frame_gate(Some(kept), sender(0), group, FrameKind::Copy),
            Gate::Yes
        );
    }
    assert_eq!(
        runtime.frame_gate(Some(kept), sender(0), group, FrameKind::Copy),
        Gate::Replayed,
        "the refreshed entry was evicted at its old place"
    );
}

/// Twenty malformed frames spread across 59 minutes set a fixed one-hour pause from the 20th,
/// not a pause that ends when the oldest malformed timestamp leaves the rolling hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_malformed_pause_lasts_a_full_hour_from_the_twentieth_frame() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (peer, group) = (sender(0), sender(1000));
    let hour = Duration::from_secs(60 * 60);
    let base = Instant::now();
    let twentieth_at = base + Duration::from_secs(59 * 60);
    for i in 0..20_u64 {
        let at = base + Duration::from_secs(i * 59 * 60 / 19);
        runtime.malformed_at(peer, group, at);
    }
    assert_eq!(
        runtime.admit_at(peer, group, false, twentieth_at),
        Admit::Paused
    );
    // One minute after the 20th the oldest timestamp has left the rolling hour, but the pause
    // stays for its full hour.
    assert_eq!(
        runtime.admit_at(peer, group, false, base + hour),
        Admit::Paused
    );
    let deadline = twentieth_at + hour;
    assert_eq!(
        runtime.admit_at(peer, group, false, deadline - Duration::from_secs(1)),
        Admit::Paused
    );
    assert_eq!(runtime.admit_at(peer, group, false, deadline), Admit::Yes);
}

/// A malformed frame arriving during the pause does not move its deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_a_malformed_frame_during_the_pause_does_not_extend_it() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (peer, group) = (sender(0), sender(1000));
    let hour = Duration::from_secs(60 * 60);
    let base = Instant::now();
    for _ in 0..20 {
        runtime.malformed_at(peer, group, base);
    }
    let deadline = base + hour;
    runtime.malformed_at(peer, group, base + Duration::from_secs(30 * 60));
    runtime.malformed_at(peer, group, base + Duration::from_secs(45 * 60));
    assert_eq!(
        runtime.admit_at(peer, group, false, deadline - Duration::from_secs(1)),
        Admit::Paused
    );
    assert_eq!(
        runtime.admit_at(peer, group, false, deadline),
        Admit::Yes,
        "the pause ended at the deadline set by the 20th malformed frame"
    );
}

/// After the pause deadline the pair is admitted again and its malformed count starts fresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_after_the_malformed_pause_the_count_starts_fresh() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (peer, group) = (sender(0), sender(1000));
    let hour = Duration::from_secs(60 * 60);
    let base = Instant::now();
    for _ in 0..20 {
        runtime.malformed_at(peer, group, base);
    }
    let deadline = base + hour;
    assert_eq!(runtime.admit_at(peer, group, true, deadline), Admit::Yes);
    // The old malformed history was cleared: 19 new frames do not pause the pair.
    for i in 0..19_u64 {
        runtime.malformed_at(peer, group, deadline + Duration::from_secs(i));
    }
    let nineteenth_at = deadline + Duration::from_secs(19);
    assert_eq!(
        runtime.admit_at(peer, group, false, nineteenth_at),
        Admit::Yes
    );
    // The 20th new malformed frame starts a fresh one-hour pause.
    runtime.malformed_at(peer, group, nineteenth_at);
    assert_eq!(
        runtime.admit_at(peer, group, false, nineteenth_at),
        Admit::Paused
    );
    assert_eq!(
        runtime.admit_at(
            peer,
            group,
            false,
            nineteenth_at + hour - Duration::from_secs(1)
        ),
        Admit::Paused
    );
    assert_eq!(
        runtime.admit_at(peer, group, false, nineteenth_at + hour),
        Admit::Yes
    );
}

/// The row-pruning pass keeps a row whose pause is still active and drops idle rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_row_pruning_keeps_a_paused_row() {
    let a = Peer::new("a");
    let runtime = &bare_runtime(&a);
    let (paused, group) = (sender(0), sender(1000));
    let hour = Duration::from_secs(60 * 60);
    let base = Instant::now();
    // Put the paused row later than the idle rows so it is still paused when pruning runs.
    let paused_at = base + hour;
    for _ in 0..20 {
        runtime.malformed_at(paused, group, paused_at);
    }
    assert_eq!(
        runtime.admit_at(paused, group, false, paused_at),
        Admit::Paused
    );
    // Fill the frame table past its cap with rows that are idle by the pruning time.
    for n in 1..=1024_u32 {
        assert_eq!(runtime.admit_at(sender(n), group, true, base), Admit::Yes);
    }
    assert_eq!(runtime.frames_remembered(), 1025);
    let prune_at = base + hour + Duration::from_secs(30 * 60);
    assert_eq!(
        runtime.admit_at(sender(1025), group, true, prune_at),
        Admit::Yes
    );
    assert_eq!(
        runtime.frames_remembered(),
        2,
        "only the paused row and the new row remain"
    );
    assert_eq!(
        runtime.admit_at(paused, group, false, prune_at),
        Admit::Paused,
        "the paused row survived the pruning pass"
    );
}

/// The sender's original-packet retry (the same envelope ID, D-23) after a lost receipt: the
/// receiver answers the repeat, so the copy is confirmed without a receipt query.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_same_envelope_retry_after_a_lost_receipt_is_answered() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // Warm the capability answer first, so the next copy goes out at once.
    let warm = send(&a, group, "warm").await;
    wait_delivered(&a, group, &warm, 1).await;
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let message = send(&a, group, "lost receipt").await;
    let id = hex::decode(&message).unwrap();
    let packet = timeout(Duration::from_secs(20), async {
        loop {
            let found = {
                let boxes = a.node().state.groupmsg.outboxes.lock().unwrap();
                boxes
                    .get(group)
                    .and_then(|outbox| outbox.record(id.as_slice().try_into().unwrap()))
                    .and_then(|record| record.row(b.id))
                    .filter(|row| row.written)
                    .and_then(|row| row.packet.clone())
            };
            if let Some(packet) = found {
                break packet;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    wait_message(&b, group, "lost receipt").await;
    // The very same envelope again, as the original-packet retry sends it.
    let mut stream = TcpStream::connect(b.addr).await.unwrap();
    wire::write(&mut stream, &packet).await.unwrap();
    wait_delivered(&a, group, &message, 1).await;
    let held = messages(&b, group)
        .await
        .iter()
        .filter(|m| m["text"] == "lost receipt")
        .count();
    assert_eq!(held, 1);
}

async fn send_raw(to: &Peer, packet: &Envelope) {
    let mut stream = TcpStream::connect(to.addr).await.unwrap();
    wire::write(&mut stream, packet).await.unwrap();
}

/// Send one raw packet and wait for the drop it causes. The baseline is read just before the send,
/// so blocked traffic from an earlier step cannot satisfy the wait early.
async fn send_raw_and_wait_blocked(to: &Peer, packet: &Envelope) {
    let before = to.node().status()["blocked_dropped"].as_u64().unwrap();
    send_raw(to, packet).await;
    wait_blocked_dropped(to, before + 1).await;
}

async fn wait_blocked_dropped(peer: &Peer, at_least: u64) {
    timeout(Duration::from_secs(10), async {
        while peer.node().status()["blocked_dropped"].as_u64().unwrap() < at_least {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fewer than {at_least} blocked drops"));
}

/// D-42, the closed half: for a blocked pinned contact the exception is only the three group
/// message frames. A personal receipt, group membership work and (over a session) a session ack
/// and a personal receipt are all still dropped as blocked, and change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_blocked_contact_personal_receipts_acks_and_membership_work_stay_blocked() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // A session first, so there is a ratcheted way to carry the personal frames.
    let warm = send(&a, group, "warm").await;
    wait_delivered(&a, group, &warm, 1).await;
    request(&b, Request::ContactBlock { contact: a.id }).await;
    let events_before = events(&b, group).await;
    let received_before = b.node().status()["group_messages"]["received"]
        .as_u64()
        .unwrap();
    let network_before = b.node().status()["group_network"]["dropped"]["blocked"]
        .as_u64()
        .unwrap_or(0);

    // Plain: a personal receipt and a group summary (membership work).
    let identity = &a.node().state.identity;
    let receipt = identity
        .seal(
            b.key,
            Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap();
    send_raw_and_wait_blocked(&b, &receipt).await;
    let summary = identity
        .seal(
            b.key,
            Payload::GroupHave {
                group_id: group,
                tips: Vec::new(),
                count: 0,
                digest: [0; 32],
                version_hint: 1,
                after: [0; 32],
            },
        )
        .unwrap();
    send_raw_and_wait_blocked(&b, &summary).await;

    // Ratcheted: a session ack and a personal receipt, minted on a's live session.
    let state = a.node().state.clone();
    let sessions = state.sessions.as_ref().unwrap();
    for inner in [
        Inner::SessionAck {},
        Inner::Receipt {
            message_id: Uuid::new_v4(),
        },
    ] {
        let guard = sessions.lock(b.id).await.unwrap();
        let record = sessions
            .reply_record_locked(&guard, None)
            .unwrap()
            .expect("a live session");
        let sealed = state
            .mint_on_locked(sessions, &guard, b.id, record, &inner.to_bytes().unwrap())
            .unwrap()
            .expect("sealed");
        drop(guard);
        let packet = state
            .identity
            .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
            .unwrap();
        send_raw_and_wait_blocked(&b, &packet).await;
    }
    assert_eq!(events(&b, group).await, events_before);
    assert_eq!(
        b.node().status()["group_messages"]["received"]
            .as_u64()
            .unwrap(),
        received_before
    );
    assert!(
        b.node().status()["group_network"]["dropped"]["blocked"]
            .as_u64()
            .unwrap_or(0)
            > network_before,
        "the summary is counted as blocked group traffic"
    );

    // The open half: the three group frames still cross the same block (the plain and the
    // ratcheted copy, the receipt and the receipt query are proved by their own tests above); a
    // later copy from the same sender is held as a stub and receipted.
    let later = send(&a, group, "still crosses").await;
    wait_delivered(&a, group, &later, 1).await;
    assert!(
        messages(&b, group)
            .await
            .iter()
            .any(|row| row["message_id"] == later)
    );
}

/// D-42 over a mailbox pickup: group traffic never comes by pickup. From a blocked contact it is
/// dropped as blocked, from an unblocked one as `non_direct`; neither is stored or counted as a
/// group message received.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_pickup_of_group_traffic_is_dropped_for_a_blocked_contact_too() {
    let mut relay_node = Peer::new("relay");
    let (mut a, mut local) = (Peer::new("a"), Peer::new("local"));
    start_peer_config(&mut relay_node, |cfg| {
        cfg.mailbox = Some(MailboxConfig {
            max_wait_ms: crate::DEFAULT_WAIT_MS,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        });
    })
    .await;
    start(&mut a, &[&local]).await;
    start(&mut local, &[&a]).await;
    let group = group_of(&a, &[&local]).await;
    // A has an item of its own to build frames from.
    let seed = send(&a, group, "seed").await;
    wait_delivered(&a, group, &seed, 1).await;
    let state = local.node().state.clone();
    local.stop().await;
    let relay_ref = MailboxRelay {
        address: Some(relay_node.addr),
        public_key: relay_node.key,
    };
    let pickup_key = Identity::generate().unwrap();
    let label = Uuid::new_v4();
    assert!(
        relay_node
            .node()
            .request(Request::RegisterMailbox {
                label,
                public_key: pickup_key.public_key(),
            })
            .await
            .ok
    );
    let pickup = PickupRuntime {
        relay: relay_ref,
        identity: Arc::new(pickup_key),
        labels: vec![label],
    };
    let received = |state: &State| {
        state.status()["group_messages"]["received"]
            .as_u64()
            .unwrap()
    };
    let non_direct = |state: &State| {
        state.status()["group_network"]["dropped"]["non_direct"]
            .as_u64()
            .unwrap_or(0)
    };
    let blocked = |state: &State| state.status()["blocked_dropped"].as_u64().unwrap();
    let received_before = received(&state);
    for round in 0..2 {
        if round == 0 {
            state.contact_block(a.id).await.unwrap();
        } else {
            state.contact_unblock(a.id).unwrap();
        }
        let (non_direct_before, blocked_before) = (non_direct(&state), blocked(&state));
        for query in [false, true] {
            let packet = plain_packet(&a, &local, group, query).await;
            let deposit = Deposit::new(relay_ref, label, local.key, &packet).unwrap();
            let now = outbox::now_ms().unwrap();
            assert_eq!(
                mailbox::protocol::deposit(
                    state.mailbox_transport(relay_ref).await.unwrap(),
                    &deposit,
                    now + outbox::MAX_TTL_MS,
                    outbox::MAX_TTL_MS,
                    &|| true,
                )
                .await
                .unwrap(),
                mailbox::DepositResult::Stored
            );
            assert!(
                state
                    .pickup_mailbox_page(&pickup, label, &mut None)
                    .await
                    .unwrap()
            );
        }
        if round == 0 {
            assert_eq!(blocked(&state), blocked_before + 2);
            assert_eq!(non_direct(&state), non_direct_before);
        } else {
            assert_eq!(non_direct(&state), non_direct_before + 2);
            assert_eq!(blocked(&state), blocked_before);
        }
    }
    assert_eq!(received(&state), received_before);
    relay_node.stop().await;
}

/// GM-R4 at node level: a sealed group copy that sat on a session the receiver lost is moved onto
/// the new session with a fresh ratchet step and the same delivery ID, and is held exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_sealed_copy_is_reencrypted_after_the_receiver_loses_the_session() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let warm = send(&a, group, "warm").await;
    wait_delivered(&a, group, &warm, 1).await;
    // Hold A's first seal before its write: the packet is saved on the old session before B loses
    // its state. A restart's unrelated membership traffic can then reset the old session without
    // racing the seal, so the re-encryption pass is the only way the copy can cross.
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *a.node().state.group_seal_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
    let message = send(&a, group, "across the lost session").await;
    let id: [u8; 32] = hex::decode(&message).unwrap().try_into().unwrap();
    let b_id = b.id;
    let row_packet = |a: &Peer| {
        let boxes = a.node().state.groupmsg.outboxes.lock().unwrap();
        boxes
            .get(group)
            .and_then(|outbox| outbox.record(&id))
            .and_then(|record| record.row(b_id))
            .map(|row| (row.packet.clone(), row.delivery_id))
    };
    timeout(Duration::from_secs(20), arrived.notified())
        .await
        .expect("A seals the copy before its write");
    let first = row_packet(&a)
        .and_then(|(packet, delivery)| packet.map(|packet| (packet, delivery)))
        .expect("the sealed copy waits on the old session");
    // B loses every session with A while stopped.
    b.stop().await;
    let path = session_file_of(&b, a.id);
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["sessions"] = json!([]);
    file["active"] = Value::Null;
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    start_secure(&mut b, &[&a]).await;
    a.node().state.groupmsg.assume_supported(b.id);
    release.notify_one();
    wait_message(&b, group, "across the lost session").await;
    wait_delivered(&a, group, &message, 1).await;
    let held = messages(&b, group)
        .await
        .iter()
        .filter(|m| m["text"] == "across the lost session")
        .count();
    assert_eq!(held, 1);
    // The delivery ID is the one the first seal carried; the sealed packet that finally crossed
    // is not the first one (the live row is delivered, and its packet may be dropped).
    let (last, delivery) = row_packet(&a).unwrap();
    assert_eq!(delivery, first.1);
    if let Some(last) = last {
        assert_ne!(last.id, first.0.id, "a fresh envelope ID after the loss");
    }
    // The copy was moved by the re-encryption pass, not re-sent from scratch.
    assert!(
        !a.events_named("group_copy_reencrypted").is_empty(),
        "A re-encrypted the sealed copy: {}",
        futures_free_outbox(&a, group)
    );
}

/// A capability probe from a blocked contact is answered only while a group joins the two nodes;
/// otherwise the answer would be a liveness oracle for someone the owner shut out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_probe_from_a_blocked_contact_is_answered_only_with_a_shared_group() {
    use pathweft_core::GroupMessageCapability;
    for shared in [false, true] {
        let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
        start(&mut a, &[&b]).await;
        start(&mut b, &[&a]).await;
        if shared {
            group_of(&a, &[&b]).await;
        }
        request(&b, Request::ContactBlock { contact: a.id }).await;
        // Start from a fresh challenge: the automatic v2 readiness probe may already have
        // negotiated support during group creation, and this test checks the manual probe path.
        a.node().state.groupmsg.assume_supported(b.id);
        a.node().state.groupmsg.set_support_version(b.id, 1);
        a.node().state.groupmsg.set_support_version(b.id, 0);
        // The earlier automatic v2 probe took B's once-per-ten-seconds answer slot; free it so
        // this manual probe is answered.
        b.node().state.groupmsg.free_answer_slot(a.id);
        let challenge = a.node().state.groupmsg.probe(b.id).expect("a first probe");
        let probe = a
            .node()
            .state
            .identity
            .seal(
                b.key,
                Payload::GroupMsgCapability(GroupMessageCapability {
                    version: GroupMessageCapability::VERSION,
                    challenge,
                    response: false,
                }),
            )
            .unwrap();
        send_raw(&b, &probe).await;
        if shared {
            timeout(Duration::from_secs(10), async {
                while !a.node().state.groupmsg.supports(b.id) {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("a shared group keeps the answer going");
            assert_eq!(refused_count(&b, "probe_blocked_no_group"), 0);
        } else {
            timeout(Duration::from_secs(10), async {
                while refused_count(&b, "probe_blocked_no_group") == 0 {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the probe was seen and refused");
            // Absence check: the refused probe must not be answered later either.
            sleep(Duration::from_millis(400)).await;
            assert!(
                !a.node().state.groupmsg.supports(b.id),
                "no answer without a shared group"
            );
        }
    }
}

/// D-44: a full outbox of delivered records makes room by itself, oldest first, with an event and
/// a count each; a restart does not queue a removed record again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_outbox_removes_its_oldest_delivered_records_to_make_room() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let mut sent = Vec::new();
    // Seventeen in a row, each delivered before the next: the seventeenth needs the room.
    for i in 0..17 {
        let message = send(&a, group, &format!("m{i}")).await;
        wait_delivered(&a, group, &message, 1).await;
        sent.push(message);
    }
    let rows = outbox(&a, group).await;
    let held: Vec<String> = rows["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(held.len(), 16, "{rows}");
    assert!(!held.contains(&sent[0]), "the oldest went first");
    assert!(held.contains(&sent[16]));
    assert_eq!(a.node().status()["group_messages"]["pruned"], 1);
    let events = a.events_named("group_outbox_pruned");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["details"]["message_id"], json!(sent[0]));
    // A restart repairs nothing it should not: the removed record stays removed, and B still
    // holds each message once.
    a.stop().await;
    start(&mut a, &[&b]).await;
    // B answered a probe a moment ago; the capability answer is not what this test is about.
    a.node().state.groupmsg.assume_supported(b.id);
    // Absence check: the removed record must stay removed after the restart repair; give the
    // worker time to (wrongly) requeue it.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(
        outbox(&a, group).await["records"].as_array().unwrap().len(),
        16
    );
    let held_by_b = messages(&b, group).await.len();
    assert_eq!(held_by_b, 17);
    // Many more in a row keep working.
    for i in 17..24 {
        let message = send(&a, group, &format!("m{i}")).await;
        wait_delivered(&a, group, &message, 1).await;
    }
    assert_eq!(a.node().status()["group_messages"]["pruned"], 7);
}

/// D-44 with the repair: a full outbox of 16 delivered records and one saved own item that was
/// never queued (an orphan, as after a cut-off send). The next send repairs first: the repair
/// stops at the full outbox, which loses its oldest delivered record; the orphan is queued
/// once; then the send itself needs room and loses one more. Two records go in all, each with an
/// event and a count, and the outbox ends at 16 with the orphan and the new message in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_a_send_repairs_an_orphan_in_a_full_outbox_and_prunes_exactly_two() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let mut sent = Vec::new();
    for i in 0..16 {
        let message = send(&a, group, &format!("m{i}")).await;
        wait_delivered(&a, group, &message, 1).await;
        sent.push(message);
    }
    assert_eq!(outbox(&a, group).await["total"], 16);
    assert_eq!(a.node().status()["group_messages"]["pruned"], 0);
    // Mimic a send cut off after its item was saved: sign and save through the store only.
    let state = &a.node().state;
    let crate::groups::messages::Sent::Saved(orphan) = state
        .groups
        .message_send(Arc::clone(&state.identity), group, "orphan".into())
        .await
        .unwrap()
    else {
        panic!("the orphan was not saved");
    };
    let orphan = hex::encode(orphan.id);
    state.groupmsg.reconciled_remove(group);
    let fresh = send(&a, group, "after the orphan").await;
    // The orphan was queued exactly once, and the new message too.
    let rows = outbox(&a, group).await;
    let held: Vec<String> = rows["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(held.iter().filter(|id| **id == orphan).count(), 1, "{rows}");
    assert_eq!(held.iter().filter(|id| **id == fresh).count(), 1, "{rows}");
    assert!(held.len() <= 16, "{rows}");
    assert_eq!(held.len(), 16, "{rows}");
    let requeued = a.events_named("group_message_requeued");
    assert_eq!(requeued.len(), 1);
    assert_eq!(requeued[0]["details"]["message_id"], json!(orphan));
    // Exactly the two oldest delivered records went, with their events and the count.
    assert_eq!(a.node().status()["group_messages"]["pruned"], 2);
    let pruned = a.events_named("group_outbox_pruned");
    assert_eq!(pruned.len(), 2);
    let gone: Vec<&Value> = pruned
        .iter()
        .map(|event| &event["details"]["message_id"])
        .collect();
    assert_eq!(gone, [&json!(sent[0]), &json!(sent[1])]);
    assert!(held.iter().all(|id| *id != sent[0] && *id != sent[1]));
    assert!(sent[2..].iter().all(|id| held.contains(id)));
}

/// The repair queues only what an earlier send saved and never queued: a cancelled record is
/// still in the outbox and not queued again, and a forgotten one (the newest, so the file's mark
/// stands at it) is not brought back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_message_the_repair_does_not_requeue_a_cancelled_or_a_forgotten_record() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    // B never runs, so every copy waits and a cancel still takes (no copy was written).
    let cancelled = send(&a, group, "to cancel").await;
    let live = send(&a, group, "stays queued").await;
    let forgotten = send(&a, group, "to forget").await;
    for (message, forget) in [(&cancelled, false), (&forgotten, true)] {
        let done = request(
            &a,
            Request::GroupMessageCancel {
                group,
                message: message.clone(),
            },
        )
        .await;
        assert_eq!(done["cancelled"], 1);
        if forget {
            request(
                &a,
                Request::GroupMessageForget {
                    group,
                    message: message.clone(),
                },
            )
            .await;
        }
    }
    let state = &a.node().state;
    let crate::groups::messages::Sent::Saved(orphan) = state
        .groups
        .message_send(Arc::clone(&state.identity), group, "orphan".into())
        .await
        .unwrap()
    else {
        panic!("the orphan was not saved");
    };
    let orphan = hex::encode(orphan.id);
    state.groupmsg.reconciled_remove(group);
    let fresh = send(&a, group, "trigger the repair").await;
    let rows = outbox(&a, group).await;
    let held: Vec<String> = rows["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["message_id"].as_str().unwrap().to_owned())
        .collect();
    let count = |id: &String| held.iter().filter(|held| *held == id).count();
    assert_eq!(count(&cancelled), 1, "{rows}");
    assert_eq!(count(&live), 1, "{rows}");
    assert_eq!(count(&orphan), 1, "{rows}");
    assert_eq!(count(&fresh), 1, "{rows}");
    assert_eq!(
        count(&forgotten),
        0,
        "the forgotten record came back: {rows}"
    );
    assert_eq!(held.len(), 4, "{rows}");
    // The cancelled record kept its state: it was not queued afresh.
    assert!(
        delivery_states(&rows, &cancelled)
            .iter()
            .all(|(_, state)| state == "cancelled"),
        "{rows}"
    );
    // The orphan alone was repaired.
    let requeued = a.events_named("group_message_requeued");
    assert_eq!(requeued.len(), 1);
    assert_eq!(requeued[0]["details"]["message_id"], json!(orphan));
}

/// An unreadable message store does not stop `group forget` (the owner's way out), but the answer
/// and an event say the D-43 note of the last message number was not kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_forget_with_an_unreadable_message_store_still_forgets_and_says_the_note_was_skipped()
{
    for damaged in [false, true] {
        let (mut a, b) = (Peer::new("a"), Peer::new("b"));
        start(&mut a, &[&b]).await;
        let (_, group) = pinned_members(&a, 0).await;
        request(
            &a,
            Request::GroupAdd {
                group,
                contact: b.id,
                label: String::new(),
            },
        )
        .await;
        send(&a, group, "something to number").await;
        if damaged {
            let store = a
                .dir
                .0
                .join("control.sock.group-messages")
                .join(format!("{group}.json"));
            assert!(store.exists(), "the store of the group is {store:?}");
            std::fs::write(&store, b"not a store").unwrap();
        }
        let forgotten = request(&a, Request::GroupForget { group }).await;
        assert_eq!(forgotten["forgotten"], true);
        assert_eq!(forgotten["message_number_note_skipped"], damaged);
        assert_eq!(
            !a.events_named("group_message_number_note_skipped")
                .is_empty(),
            damaged
        );
    }
}

/// The message worker is stopped by `shutdown` and holds neither the node state nor its lock
/// afterwards: the same state folder starts again at once, with a send queued and work in flight,
/// over and over (the CLI test `group_forget_frees_the_place...` once flaked with "node state is
/// already locked").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_message_worker_lets_go_of_the_node_state_at_shutdown() {
    let (mut a, b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    let (_, group) = pinned_members(&a, 0).await;
    request(
        &a,
        Request::GroupAdd {
            group,
            contact: b.id,
            label: String::new(),
        },
    )
    .await;
    for round in 0..6 {
        send(&a, group, &format!("round {round}")).await;
        // B never runs, so the worker keeps probing and retrying while the node goes down.
        a.stop().await;
        // The very next start takes the node lock: it would fail if anything still held it.
        start(&mut a, &[&b]).await;
    }
    assert_eq!(
        outbox(&a, group).await["records"].as_array().unwrap().len(),
        6
    );
}

/// Item offers/wants over an established session are ignored until P4: no error counted
/// as rejected, nothing saved, and the session/link stays usable for an ordinary text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn item_offer_and_want_are_ignored_without_rejection() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start_secure(&mut a, &[&b]).await;
    start_secure(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let warm = send(&a, group, "warm").await;
    wait_delivered(&a, group, &warm, 1).await;

    let rejected_before = b.node().status()["rejected"].as_u64().unwrap_or(0);
    let item_id = Uuid::new_v4();
    let offer = Inner::ItemOffer {
        item_id,
        item_kind: pathweft_core::ItemKind::Photo,
        group_id: None,
        total_len: 7000,
        piece_size: 3072,
        piece_count: 3,
        hash: [7; 32],
        expiry_ms: 1_800_000_100_000,
        key: [9; 32],
        photo: Some(pathweft_core::PhotoMeta {
            thumbnail_len: 100,
            width: 1280,
            height: 960,
        }),
        voice: None,
        duration_ms: None,
        codec: None,
    };
    let want = Inner::ItemWant {
        item_id,
        status: pathweft_core::ItemWantStatus::Missing,
        ranges: vec![pathweft_core::PieceRange::new(0, 3)],
        reason: None,
    };
    let state = a.node().state.clone();
    let sessions = state.sessions.as_ref().unwrap();
    for inner in [offer, want] {
        let guard = sessions.lock(b.id).await.unwrap();
        let record = sessions
            .reply_record_locked(&guard, None)
            .unwrap()
            .expect("a live session");
        let sealed = state
            .mint_on_locked(sessions, &guard, b.id, record, &inner.to_bytes().unwrap())
            .unwrap()
            .expect("sealed");
        drop(guard);
        let packet = state
            .identity
            .seal(b.key, Payload::secure(&sealed.header, &sealed.ciphertext))
            .unwrap();
        send_raw(&b, &packet).await;
    }
    // Give the receiver a moment to (not) reject them, then prove the session still works.
    sleep(Duration::from_millis(700)).await;
    assert_eq!(
        b.node().status()["rejected"].as_u64().unwrap_or(0),
        rejected_before,
        "item offer/want must be ignored, not rejected with an error"
    );
    let sent = request(
        &a,
        Request::Send {
            to: b.id,
            message: "after items".into(),
            timeout_ms: 5000,
            channel: None,
            reply: None,
        },
    )
    .await;
    assert_eq!(sent["status"], "delivered", "{sent}");
    // `delivered` above means B received and receipted the text over the same session:
    // the ignored offer/want broke neither the session nor the link.
}
