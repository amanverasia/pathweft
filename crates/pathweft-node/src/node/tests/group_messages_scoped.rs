//! Group messages to group-only members (E-7 step 3b). Real nodes, real links.
//!
//! `secured_trio()`: A pins B and C. B and C pin only A, so they are group-only to each other, with
//! Protected Links and forward secrecy on and an owner route both ways. Everything B and C
//! exchange here travels over the scoped ratchet only (D-32, GM-Q1).

use super::group_messages::{
    bare_runtime, messages, mute, outbox, refused_count, request, send, sender, wait_message,
};
use super::scoped_group::{
    Trio, capability, dropped, events_payload, receive_position, route, scoped, secured_trio,
    settled_position, start_with_sessions, trio, wait_for,
};
use super::*;
use crate::groups::message_outbox::Via;
use crate::protected::LinkContext;
use pathweft_core::link::LinkBinding;
use pathweft_core::{GroupMessageCapability, GroupMessageCopy, ScopedGroupKind};
use std::sync::atomic::Ordering;

/// The outbox row for `member` on `message`, if there is one.
fn row_of(rows: &Value, message: &str, member: NodeId) -> Option<Value> {
    rows["records"]
        .as_array()?
        .iter()
        .filter(|record| record["message_id"] == message)
        .flat_map(|record| record["deliveries"].as_array().unwrap().clone())
        .find(|row| row["member"] == json!(member))
}

/// Wait until the row for `member` is in `state`.
async fn wait_row(peer: &Peer, group: NodeId, message: &str, member: &Peer, state: &str) -> Value {
    let mut last = Value::Null;
    let found = timeout(Duration::from_secs(60), async {
        loop {
            if let Some(row) = row_of(&outbox(peer, group).await, message, member.id) {
                if row["state"] == state {
                    return row;
                }
                last = row;
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| {
        panic!(
            "{}'s row for {} never reached {state}: last {last}\nstatus {}",
            peer.name,
            member.name,
            peer.node().status()["group_messages"]
        )
    })
}

/// Wait until a group-only counter reaches `least`. A row is saved as delivered just before its
/// receipt is counted, so the counter can be a moment behind the row (E-32).
async fn wait_counter(peer: &Peer, name: &str, least: u64) {
    let reached = timeout(Duration::from_secs(60), async {
        while counter(peer, name) < least {
            sleep(Duration::from_millis(20)).await;
        }
    });
    assert!(reached.await.is_ok(), "{name}: {}", group_only(peer));
}

/// Wait until the row for `member` is not delivered and is waiting for `reason`.
async fn wait_waiting(
    peer: &Peer,
    group: NodeId,
    message: &str,
    member: &Peer,
    reason: &str,
) -> Value {
    let mut last = Value::Null;
    let found = timeout(Duration::from_secs(40), async {
        loop {
            if let Some(row) = row_of(&outbox(peer, group).await, message, member.id) {
                if row["state"] == "queued" && row["reason"] == reason {
                    return row;
                }
                last = row;
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await;
    found.unwrap_or_else(|_| {
        panic!(
            "{}'s row for {} never waited on {reason}: last {last}\nstatus {}",
            peer.name,
            member.name,
            peer.node().status()["group_messages"]
        )
    })
}

/// Start `peer` with Protected Links and forward secrecy on, the given pinned contacts and a
/// manual personal route to each of `routes_to`.
async fn start_routed(peer: &mut Peer, contacts: &[&Peer], routes_to: &[&Peer]) {
    let config = Config {
        name: peer.name.clone(),
        identity: peer.dir.0.join("identity.json"),
        control_socket: peer.dir.0.join("control.sock"),
        listen: peer.addr,
        relay: false,
        contacts: contacts.iter().map(|p| p.key).collect(),
        routes: routes_to
            .iter()
            .map(|p| Route {
                destination: p.id,
                via: p.addr,
                expected_peer: None,
            })
            .collect(),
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
        protected_links: true,
        public_relay: false,
        adapter_socket: None,
        nearby: false,
    };
    let events = peer.events.clone();
    peer.node = Some(
        Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
            .await
            .unwrap(),
    );
}

/// The envelope ID of the sealed packet B holds for `member` on `message`, with the row's
/// delivery ID. `None` while the row holds no packet.
fn packet_of(peer: &Peer, group: NodeId, message: &str, member: NodeId) -> Option<(Uuid, Uuid)> {
    let id: [u8; 32] = hex::decode(message).unwrap().try_into().unwrap();
    let boxes = peer.node().state.groupmsg.outboxes.lock().unwrap();
    let row = boxes.get(group)?.record(&id)?.row(member)?;
    Some((row.packet.as_ref()?.id, row.delivery_id))
}

/// Wait until the row holds a packet other than `old` (it was sealed again), and return it.
async fn wait_resealed(
    peer: &Peer,
    group: NodeId,
    message: &str,
    member: &Peer,
    old: Uuid,
) -> (Uuid, Uuid) {
    timeout(Duration::from_secs(60), async {
        loop {
            if let Some((envelope, delivery)) = packet_of(peer, group, message, member.id)
                && envelope != old
            {
                return (envelope, delivery);
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} never sealed {message} again: {}",
            peer.name,
            peer.node().status()["group_messages"]
        )
    })
}

/// Neither node has asked for or sent a scoped reset (the reset table is empty).
fn no_resets(peer: &Peer) {
    assert!(
        peer.node().state.reset_sent.lock().unwrap().is_empty(),
        "{} sent a reset",
        peer.name
    );
    assert!(peer.events_named("group_reset_applied").is_empty());
}

fn group_only(peer: &Peer) -> Value {
    peer.node().status()["group_messages"]["group_only"].clone()
}

fn counter(peer: &Peer, name: &str) -> u64 {
    group_only(peer)[name].as_u64().unwrap_or(0)
}

fn scoped_refused(peer: &Peer, reason: &str) -> u64 {
    group_only(peer)["refused"][reason].as_u64().unwrap_or(0)
}

/// Count the copies of `text` this node holds.
async fn held(peer: &Peer, group: NodeId, text: &str) -> usize {
    messages(peer, group)
        .await
        .iter()
        .filter(|row| row["text"] == text)
        .count()
}

/// Both group-only members hold the same (empty) log and each has a proven link: wait until the
/// scoped session is up on both sides.
async fn scoped_ready() -> Trio {
    let t = secured_trio().await;
    for (peer, other) in [(&t.b, &t.c), (&t.c, &t.b)] {
        wait_for("a proven link", peer, || {
            peer.node().state.scoped_proven(t.group, other.id)
        })
        .await;
    }
    // These live-path tests count scoped sessions, ratchet steps, receipts and reseals; keep
    // automatic catch-up traffic off the shared scoped sessions.
    for peer in [&t.a, &t.b, &t.c] {
        peer.node().state.quiet_catchup_for_test();
    }
    t
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_only_members_exchange_messages_and_retracts_both_ways() {
    let t = scoped_ready().await;
    let first = send(&t.b, t.group, "b to c").await;
    let row = wait_row(&t.b, t.group, &first, &t.c, "delivered").await;
    assert_eq!(row["path"], "group_only", "{row}");
    wait_message(&t.c, t.group, "b to c").await;
    let second = send(&t.c, t.group, "c to b").await;
    let row = wait_row(&t.c, t.group, &second, &t.b, "delivered").await;
    assert_eq!(row["path"], "group_only", "{row}");
    wait_message(&t.b, t.group, "c to b").await;
    // The sender's retract travels the same way and hides the text on the other side.
    let retract = request(
        &t.b,
        Request::GroupMessageRetract {
            group: t.group,
            target: first.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let retract = retract["message_id"].as_str().unwrap().to_owned();
    wait_row(&t.b, t.group, &retract, &t.c, "delivered").await;
    timeout(Duration::from_secs(60), async {
        while held(&t.c, t.group, "b to c").await != 0 {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("the retract hid the text on C");
    let retract = request(
        &t.c,
        Request::GroupMessageRetract {
            group: t.group,
            target: second.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let retract = retract["message_id"].as_str().unwrap().to_owned();
    wait_row(&t.c, t.group, &retract, &t.b, "delivered").await;
    timeout(Duration::from_secs(60), async {
        while held(&t.b, t.group, "c to b").await != 0 {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("the retract hid the text on B");
    for peer in [&t.b, &t.c] {
        assert!(counter(peer, "sealed") >= 2, "{}", group_only(peer));
        wait_counter(peer, "receipts_confirmed", 2).await;
        assert!(counter(peer, "receipts_sent") >= 2);
        assert!(counter(peer, "received") >= 2);
    }
    // Nothing of it crossed the personal text path or the contact outbox: the scoped rows are
    // the only rows, and A (a pinned contact of both) never saw a copy of the pair's traffic
    // addressed to someone else.
    assert_eq!(counter(&t.b, "resealed"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mixed_group_reaches_the_contact_and_the_group_only_member_on_their_own_paths() {
    let mut t = scoped_ready().await;
    // B pins A and has a personal route to it; A pins B and C. C is group-only to B.
    t.a.stop().await;
    t.b.stop().await;
    start_routed(&mut t.a, &[&t.b, &t.c], &[&t.b, &t.c]).await;
    start_routed(&mut t.b, &[&t.a], &[&t.a]).await;
    assert!(route(&t.b, &t.c, t.group).await.ok);
    let message = send(&t.b, t.group, "to a and c").await;
    let to_c = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    let to_a = wait_row(&t.b, t.group, &message, &t.a, "delivered").await;
    assert_eq!(to_c["path"], "group_only", "{to_c}");
    assert_eq!(to_a["path"], "contact", "{to_a}");
    wait_message(&t.a, t.group, "to a and c").await;
    wait_message(&t.c, t.group, "to a and c").await;
    // Only the group-only copy counts in the group-only counters.
    assert_eq!(counter(&t.b, "sealed"), 1, "{}", group_only(&t.b));
    wait_counter(&t.b, "receipts_confirmed", 1).await;
    assert_eq!(
        counter(&t.b, "receipts_confirmed"),
        1,
        "{}",
        group_only(&t.b)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_scoped_receipt_is_recovered_by_one_ratcheted_query() {
    let t = scoped_ready().await;
    // This test counts live receipt-query steps on the scoped ratchet; keep automatic catch-up
    // off the same session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(1, Ordering::SeqCst);
    let message = send(&t.b, t.group, "receipt lost on the scoped path").await;
    wait_message(&t.c, t.group, "receipt lost on the scoped path").await;
    let row = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    // Delivered by asking: one query, no reseal. Under load a redelivery of the same packet may
    // go out before the answer to the query is applied (the same race as on the contact path),
    // so the count of redeliveries is bounded, not zero; a sealed copy is never made again. The
    // row's own counter is added to only AFTER the packet is written and only while the row is
    // still unconfirmed, so a redelivery that races the confirming receipt is missing from it.
    // They are therefore counted where they are sent: each one raises `redelivery_sent`. The
    // bound holds because the first redelivery is one second after the query and the second
    // three seconds after it, long after the answer of a healthy link.
    assert_eq!(row["receipt_queries"], 1, "{row}");
    sleep(Duration::from_millis(500)).await;
    let sent = t
        .b
        .events_named("redelivery_sent")
        .iter()
        .filter(|event| {
            event["details"]["path"] == "scoped" && event["details"]["recipient"] == json!(t.c.id)
        })
        .count();
    assert!(sent <= 1, "{sent} redeliveries were sent: {row}");
    assert_eq!(row["reseals"], 0, "{row}");
    assert_eq!(
        held(&t.c, t.group, "receipt lost on the scoped path").await,
        1
    );
    assert!(
        counter(&t.c, "queries_answered") >= 1,
        "{}",
        group_only(&t.c)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_the_route_stops_the_copy_and_adding_it_back_delivers_it() {
    let t = scoped_ready().await;
    let warm = send(&t.b, t.group, "warm up").await;
    wait_row(&t.b, t.group, &warm, &t.c, "delivered").await;
    request(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    let message = send(&t.b, t.group, "after the route is cleared").await;
    let row = wait_waiting(&t.b, t.group, &message, &t.c, "no_route").await;
    assert_eq!(row["path"], "group_only", "{row}");
    // Absence check: nothing may go out without a route, so give the worker time to (wrongly) act.
    sleep(Duration::from_millis(800)).await;
    assert_eq!(held(&t.c, t.group, "after the route is cleared").await, 0);
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_eq!(row["state"], "queued", "{row}");
    assert!(route(&t.b, &t.c, t.group).await.ok);
    wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    wait_message(&t.c, t.group, "after the route is cleared").await;
    assert_eq!(held(&t.c, t.group, "after the route is cleared").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sender_restart_mid_send_keeps_the_row_and_delivers_once() {
    let mut t = scoped_ready().await;
    t.c.stop().await;
    let message = send(&t.b, t.group, "across a restart").await;
    t.b.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    // The row survives with its path; the route survived too.
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).expect("the row is kept");
    assert_eq!(row["path"], "group_only", "{row}");
    assert_ne!(row["state"], "cancelled");
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    wait_message(&t.c, t.group, "across a restart").await;
    assert_eq!(held(&t.c, t.group, "across a restart").await, 1);
}

/// Send `text` from B to C and keep C from confirming it: the copy is sealed, written and held
/// by C, and B's row stays unconfirmed.
async fn written_but_unconfirmed(t: &Trio, text: &str) -> String {
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(10_000, Ordering::SeqCst);
    let message = send(&t.b, t.group, text).await;
    wait_message(&t.c, t.group, text).await;
    wait_row(&t.b, t.group, &message, &t.c, "unconfirmed").await;
    message
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scoped_reset_reseals_the_copy_with_the_same_delivery_id() {
    let t = scoped_ready().await;
    let message = written_but_unconfirmed(&t, "sealed twice").await;
    let first = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_eq!(first["reseals"], 0, "{first}");
    let (old_envelope, old_delivery) = packet_of(&t.b, t.group, &message, t.c.id).unwrap();
    no_resets(&t.c);
    // C loses its receiver session. B's next write or query cannot be opened, C asks for a reset,
    // and the copy B sealed under the lost session is sealed again.
    {
        let store = t.c.node().state.sessions.as_ref().unwrap();
        let guard = store.lock(t.b.id).await.unwrap();
        store
            .retain_group_scopes_locked(&guard, |group| group != t.group)
            .unwrap();
    }
    // The new packet has a fresh envelope ID and the same delivery ID. Receipts stay held back
    // until it is seen, so the row cannot finish first.
    let (envelope, delivery) = wait_resealed(&t.b, t.group, &message, &t.c, old_envelope).await;
    assert_ne!(envelope, old_envelope);
    assert_eq!(delivery, old_delivery);
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    let row = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    // A scoped reset really happened (the table is the proof: the status counters are the
    // personal path's).
    assert!(!t.c.node().state.reset_sent.lock().unwrap().is_empty());
    assert!(!t.b.events_named("group_reset_applied").is_empty());
    assert!(row["reseals"].as_u64().unwrap() >= 1, "{row}");
    assert!(counter(&t.b, "resealed") >= 1, "{}", group_only(&t.b));
    assert_eq!(held(&t.c, t.group, "sealed twice").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_evicted_sender_session_reseals_the_copy_with_the_same_delivery_id() {
    let t = scoped_ready().await;
    // This test measures live scoped session eviction and reseal; keep automatic catch-up off
    // the shared scoped session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    let message = written_but_unconfirmed(&t, "sealed before the eviction").await;
    let (old_envelope, old_delivery) = packet_of(&t.b, t.group, &message, t.c.id).unwrap();
    // D-34: B's own scope for C is evicted, which orphans the sealed packet.
    {
        let store = t.b.node().state.sessions.as_ref().unwrap();
        let guard = store.lock(t.c.id).await.unwrap();
        store
            .retain_group_scopes_locked(&guard, |group| group != t.group)
            .unwrap();
    }
    // A fresh Hello exchange builds a new session and the copy is sealed again: a fresh envelope
    // ID, the same delivery ID.
    let (envelope, delivery) = wait_resealed(&t.b, t.group, &message, &t.c, old_envelope).await;
    assert_ne!(envelope, old_envelope);
    assert_eq!(delivery, old_delivery);
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    let row = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    assert!(row["reseals"].as_u64().unwrap() >= 1, "{row}");
    assert_eq!(held(&t.c, t.group, "sealed before the eviction").await, 1);
    assert!(counter(&t.b, "resealed") >= 1, "{}", group_only(&t.b));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_forward_secrecy_a_group_only_member_is_skipped_and_says_why() {
    let mut t = scoped_ready().await;
    t.b.stop().await;
    // B restarts with Protected Links but without forward secrecy.
    start_with_sessions(&mut t.b, &[&t.a], true, false).await;
    let value = request(
        &t.b,
        Request::GroupMessageSend {
            group: t.group,
            text: "no ratchet".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    let skipped = value["skipped"].as_array().unwrap();
    let skip = skipped
        .iter()
        .find(|skip| skip["member"] == json!(t.c.id))
        .unwrap_or_else(|| panic!("C is skipped: {value}"));
    assert_eq!(skip["reason"], "needs forward secrecy (scoped ratchet)");
    let message = value["message_id"].as_str().unwrap().to_owned();
    assert!(row_of(&outbox(&t.b, t.group).await, &message, t.c.id).is_none());
    // Absence check: nothing may reach C in any other form.
    sleep(Duration::from_millis(600)).await;
    assert_eq!(held(&t.c, t.group, "no ratchet").await, 0);
    assert_eq!(counter(&t.c, "received"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_a_group_only_member_ends_its_row_and_keeps_its_traffic_out() {
    let t = scoped_ready().await;
    request(
        &t.c,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    let message = send(&t.b, t.group, "to a blocked member").await;
    wait_for("a row", &t.b, || {
        row_of(
            &t.b.node()
                .state
                .group_message_outbox(Some(t.group), 0)
                .unwrap(),
            &message,
            t.c.id,
        )
        .is_some()
    })
    .await;
    t.b.node().state.groupmsg.trust_scoped_peer(t.group, t.c.id);
    assert!(t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
    request(&t.b, Request::ContactBlock { contact: t.c.id }).await;
    let row = wait_row(&t.b, t.group, &message, &t.c, "cancelled_removed").await;
    assert_eq!(row["reason"], "blocked", "{row}");
    assert!(
        !t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id),
        "what was learned about a blocked member is forgotten"
    );
    // No exception on this path: a block of a group-only member ends its scoped traffic.
    let before = counter(&t.b, "received");
    // C holds a real session with B and writes a valid ratcheted copy of its own message. B's
    // node sees it arrive on a link and must drop it as blocked, before any session is used.
    send(&t.c, t.group, "from the blocked member").await;
    let item = own_item(&t.c, t.group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.b.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    let packet = sealed_between(
        &t.c,
        &t.b,
        t.group,
        &Inner::GroupMsg(copy).to_bytes().unwrap(),
    )
    .await;
    let link = LinkContext::new(LinkBinding::for_test(31));
    let blocked = dropped(&t.b, "blocked");
    let _ = t.b.node().state.receive_scoped(&packet, Some(&link)).await;
    assert_eq!(dropped(&t.b, "blocked"), blocked + 1);
    assert_eq!(held(&t.b, t.group, "from the blocked member").await, 0);
    assert_eq!(counter(&t.b, "received"), before);
    assert_eq!(counter(&t.b, "receipts_sent"), 0);
    // A later send from B gives the blocked member no copy: its row ends at once, with the reason,
    // having sealed and written nothing.
    let sealed = counter(&t.b, "sealed");
    let later = send(&t.b, t.group, "after the block").await;
    let row = wait_row(&t.b, t.group, &later, &t.c, "cancelled_removed").await;
    assert_eq!(row["reason"], "blocked", "{row}");
    assert_eq!(counter(&t.b, "sealed"), sealed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_group_only_member_ends_its_rows_with_a_reason() {
    let t = scoped_ready().await;
    request(
        &t.c,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    let message = send(&t.b, t.group, "to a member about to go").await;
    wait_row(&t.b, t.group, &message, &t.c, "queued").await;
    t.b.node().state.groupmsg.trust_scoped_peer(t.group, t.c.id);
    request(
        &t.a,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    let all = request(
        &t.a,
        Request::GroupExport {
            group: t.group,
            start: 0,
        },
    )
    .await;
    let events: Vec<String> = serde_json::from_value(all["events"].clone()).unwrap();
    for event in &events[4..] {
        request(
            &t.b,
            Request::GroupIngest {
                group: t.group,
                contact: t.a.id,
                events: vec![event.clone()],
            },
        )
        .await;
    }
    let row = wait_row(&t.b, t.group, &message, &t.c, "cancelled_removed").await;
    assert_eq!(row["reason"], "not_eligible", "{row}");
    assert!(
        !t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id),
        "what was learned about a removed member is forgotten"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_group_message_from_a_non_contact_is_refused_on_the_personal_path() {
    let t = scoped_ready().await;
    // C is no pinned contact of B. A plain `group_msg` from it, sealed to B the way a contact
    // would, must neither be held nor answered: only the scoped ratchet carries a group-only
    // member's copy (GM-Q1).
    request(
        &t.c,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    send(&t.c, t.group, "plain attempt").await;
    let item = own_item(&t.c, t.group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.b.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    let packet =
        t.c.node()
            .state
            .identity
            .seal(t.b.key, Payload::GroupMsg(copy.clone()))
            .unwrap();
    let refused = refused_count(&t.b, "unknown_group");
    let result = t.b.node().state.received_on(packet, None).await;
    let _ = result;
    assert_eq!(held(&t.b, t.group, "plain attempt").await, 0);
    // The same copy handed to the contact intake directly is refused for the same reason, and the
    // group-only counters do not move.
    let outcome =
        t.b.node()
            .state
            .receive_group_copy(t.c.id, copy, None, Via::Contact)
            .await
            .unwrap();
    assert!(outcome.is_none(), "no receipt for a plain copy");
    assert_eq!(refused_count(&t.b, "unknown_group"), refused + 1);
    assert_eq!(held(&t.b, t.group, "plain attempt").await, 0);
    assert_eq!(scoped_refused(&t.b, "unknown_group"), 0);
}

async fn own_item(author: &Peer, group: NodeId) -> crate::groups::messages::OwnItem {
    author
        .node()
        .state
        .groups
        .message_own_items_after(Arc::clone(&author.node().state.identity), group, 0)
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
}

/// A valid ratchet packet from B to C carrying `inner`, built under B's scoped session.
async fn sealed_scoped(t: &Trio, inner: &Inner) -> Envelope {
    sealed_scoped_bytes(t, &inner.to_bytes().unwrap()).await
}

async fn sealed_scoped_bytes(t: &Trio, plaintext: &[u8]) -> Envelope {
    sealed_between(&t.b, &t.c, t.group, plaintext).await
}

/// A valid ratchet packet from `from` to `to`, built under `from`'s scoped session with `to`.
async fn sealed_between(from: &Peer, to: &Peer, group: NodeId, plaintext: &[u8]) -> Envelope {
    let store = from.node().state.sessions.as_ref().unwrap();
    let guard = store.lock_group(to.id, group).await.unwrap();
    let sealed = store.encrypt_locked(&guard, plaintext).unwrap();
    drop(guard);
    scoped(
        from,
        to,
        group,
        ScopedGroupKind::Secure,
        &Payload::secure(&sealed.header, &sealed.ciphertext),
    )
}

/// A proven link from B into C's node, for packets injected by hand.
async fn inject_link(t: &Trio, binding: u8) -> LinkContext {
    let binding = LinkBinding::for_test(binding);
    let link = LinkContext::new(binding);
    let proof = capability(&t.b, &t.c, t.group, &binding);
    t.c.node()
        .state
        .receive_scoped(&proof, Some(&link))
        .await
        .unwrap();
    link
}

/// B holds still: its route to C is cleared (its own session stays), and C's receive position has
/// stopped moving, so only the packets injected by hand can change it.
async fn quiet_b(t: &Trio) {
    request(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    settled_position(&t.c, &t.b, t.group).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ratcheted_copy_for_the_wrong_group_is_refused_and_commits_nothing() {
    let t = scoped_ready().await;
    quiet_b(&t).await;
    let link = inject_link(&t, 21).await;
    let message = send(&t.b, t.group, "right group").await;
    let item = own_item(&t.b, t.group).await;
    let other = Peer::new("elsewhere").id;
    // A well-formed copy of a real item, but it claims another group inside the ratchet.
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.c.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    // The group named inside the ratchet is swapped after encoding (the encoder refuses a copy
    // whose item belongs to another group), exactly what a hostile sender could do.
    let plaintext = Inner::GroupMsg(copy).to_bytes().unwrap();
    let wrong = String::from_utf8(plaintext.to_vec())
        .unwrap()
        .replace(&t.group.to_string(), &other.to_string());
    assert_ne!(wrong.as_bytes(), &plaintext[..], "the group was swapped");
    let packet = sealed_scoped_bytes(&t, wrong.as_bytes()).await;
    let position = receive_position(&t.c, &t.b, t.group).await;
    let received = counter(&t.c, "received");
    let sent = counter(&t.c, "receipts_sent");
    let _ = t.c.node().state.receive_scoped(&packet, Some(&link)).await;
    // Refused before the ratchet: nothing committed, nothing held, nothing answered.
    assert_eq!(receive_position(&t.c, &t.b, t.group).await, position);
    assert_eq!(counter(&t.c, "received"), received);
    assert_eq!(counter(&t.c, "receipts_sent"), sent);
    assert_eq!(held(&t.c, t.group, "right group").await, 0);
    let _ = message;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replayed_scoped_copy_is_held_once_and_spends_no_second_key() {
    let t = scoped_ready().await;
    quiet_b(&t).await;
    let link = inject_link(&t, 22).await;
    send(&t.b, t.group, "held once").await;
    let item = own_item(&t.b, t.group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.c.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    let packet = sealed_scoped(&t, &Inner::GroupMsg(copy)).await;
    t.c.node()
        .state
        .receive_scoped(&packet, Some(&link))
        .await
        .unwrap();
    assert_eq!(held(&t.c, t.group, "held once").await, 1);
    assert_eq!(counter(&t.c, "received"), 1);
    let position = receive_position(&t.c, &t.b, t.group).await;
    let duplicates = t.c.node().state.counters.duplicates.load(Ordering::Relaxed);
    t.c.node()
        .state
        .receive_scoped(&packet, Some(&link))
        .await
        .unwrap();
    assert_eq!(
        t.c.node().state.counters.duplicates.load(Ordering::Relaxed),
        duplicates + 1
    );
    assert_eq!(receive_position(&t.c, &t.b, t.group).await, position);
    assert_eq!(counter(&t.c, "received"), 1, "the replay reaches no intake");
    assert_eq!(held(&t.c, t.group, "held once").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_authored_by_another_member_over_the_scoped_ratchet_gets_no_receipt() {
    let t = scoped_ready().await;
    quiet_b(&t).await;
    let link = inject_link(&t, 23).await;
    // A's own item, relayed by B as if B had written it: the signed author is A, the direct sender
    // is B (GM-R13: not the author, refused, no receipt).
    send(&t.a, t.group, "written by a").await;
    let item = own_item(&t.a, t.group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.c.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    let packet = sealed_scoped(&t, &Inner::GroupMsg(copy)).await;
    let sent = counter(&t.c, "receipts_sent");
    t.c.node()
        .state
        .receive_scoped(&packet, Some(&link))
        .await
        .unwrap();
    assert_eq!(
        scoped_refused(&t.c, "not_the_author"),
        1,
        "{}",
        group_only(&t.c)
    );
    assert_eq!(held(&t.c, t.group, "written by a").await, 0);
    assert_eq!(counter(&t.c, "receipts_sent"), sent);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_peer_refuses_the_signal_and_the_copy_without_a_reset_or_a_pause() {
    let t = scoped_ready().await;
    // This test is about an old build refusing the step 3b signal and copy; automatic v2 probes
    // and catch-up would change the offers and steps it counts.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    t.b.node()
        .state
        .groupmsg
        .forget_scoped_support(t.group, t.c.id);
    // C behaves as a build from before step 3b: it cannot parse the signal and does not admit the
    // message inner types on the ratchet.
    t.c.node()
        .state
        .groupmsg
        .legacy_scoped
        .store(true, Ordering::Relaxed);
    let message = send(&t.b, t.group, "for an old peer").await;
    let row = wait_waiting(&t.b, t.group, &message, &t.c, "capability_unknown").await;
    assert_eq!(row["path"], "group_only", "{row}");
    // Absence check: the old peer must hold nothing, and B must stay on the signal and not spend
    // ratchet steps on a copy that was never sealed.
    sleep(Duration::from_millis(1200)).await;
    assert_eq!(held(&t.c, t.group, "for an old peer").await, 0);
    assert_eq!(counter(&t.b, "sealed"), 0, "{}", group_only(&t.b));
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_eq!(row["state"], "queued", "{row}");
    assert_eq!(row["reason"], "capability_unknown", "{row}");
    // Membership traffic over the same scope still flows: no reset storm, no pause.
    let d = Peer::new("D");
    request(&t.b, Request::AddContact { public_key: d.key }).await;
    request(
        &t.b,
        Request::GroupAdd {
            group: t.group,
            contact: d.id,
            label: String::new(),
        },
    )
    .await;
    let expected = super::scoped_group::log(&t.b, t.group).await;
    timeout(Duration::from_secs(40), async {
        while super::scoped_group::log(&t.c, t.group).await != expected {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "C stopped taking membership traffic: {}",
            t.c.node().status()
        )
    });
    no_resets(&t.b);
    no_resets(&t.c);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_peer_that_is_sent_a_copy_anyway_commits_nothing_and_asks_for_no_reset() {
    let t = scoped_ready().await;
    // Force the copy out although the peer never answered the signal (a stale answer): the old
    // peer's strict allowlist refuses the inner before any commit, reset or acknowledgement.
    t.c.node()
        .state
        .groupmsg
        .legacy_scoped
        .store(true, Ordering::Relaxed);
    t.b.node().state.groupmsg.trust_scoped_peer(t.group, t.c.id);
    let message = send(&t.b, t.group, "pushed at an old peer").await;
    wait_row(&t.b, t.group, &message, &t.c, "unconfirmed").await;
    sleep(Duration::from_millis(1000)).await;
    assert_eq!(held(&t.c, t.group, "pushed at an old peer").await, 0);
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_ne!(row["state"], "delivered", "{row}");
    no_resets(&t.b);
    no_resets(&t.c);
    assert_eq!(counter(&t.c, "received"), 0);
    assert_eq!(counter(&t.c, "receipts_sent"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_window_of_eight_is_shared_by_the_contact_and_the_group_only_path() {
    let mut t = scoped_ready().await;
    t.a.stop().await;
    t.b.stop().await;
    start_routed(&mut t.a, &[&t.b, &t.c], &[&t.b, &t.c]).await;
    start_routed(&mut t.b, &[&t.a], &[&t.a]).await;
    assert!(route(&t.b, &t.c, t.group).await.ok);
    // Neither receiver ever confirms, so every sealed copy keeps its place.
    for peer in [&t.a, &t.c] {
        peer.node()
            .state
            .groupmsg
            .drop_receipts
            .store(100_000, Ordering::SeqCst);
    }
    for index in 0..6 {
        send(&t.b, t.group, &format!("window {index}")).await;
    }
    let window = || {
        t.b.node()
            .state
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .window_used(t.group)
    };
    wait_for("a full window", &t.b, || window() == 8).await;
    let mut contact = 0;
    let mut group_only = 0;
    for _ in 0..30 {
        assert!(window() <= 8, "the window never exceeds eight");
        sleep(Duration::from_millis(40)).await;
    }
    let rows = outbox(&t.b, t.group).await;
    for record in rows["records"].as_array().unwrap() {
        for row in record["deliveries"].as_array().unwrap() {
            if row["state"] == "unconfirmed" || row["state"] == "in_flight" {
                match row["path"].as_str().unwrap() {
                    "contact" => contact += 1,
                    _ => group_only += 1,
                }
            }
        }
    }
    assert!(contact >= 1 && group_only >= 1, "{contact} {group_only}");
    assert!(contact + group_only <= 8);
}

// ---- review fixes, 8 December ----

fn response(challenge: Uuid) -> GroupMessageCapability {
    GroupMessageCapability {
        version: GroupMessageCapability::VERSION,
        challenge,
        response: true,
    }
}

/// Finding 1: the scoped challenge and support state is keyed by (group, peer) and kept apart from
/// the contact path's per-peer state.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoped_support_is_per_group_apart_from_the_contact_path_and_bounded() {
    let owner = Peer::new("owner");
    let runtime = bare_runtime(&owner);
    let (first, second, peer) = (sender(1), sender(2), sender(3));
    let challenge = runtime.probe_scoped(first, peer).unwrap();
    // An answer in another group does not satisfy it.
    assert!(
        runtime
            .accept_scoped_response(second, peer, &response(challenge))
            .is_none()
    );
    // A contact-path challenge and answer are another table.
    let contact = runtime.probe(peer).unwrap();
    assert!(
        runtime
            .accept_scoped_response(first, peer, &response(contact))
            .is_none()
    );
    // Support learned as a pinned contact does not carry over.
    runtime.assume_supported(peer);
    assert!(!runtime.supports_scoped(first, peer));
    // The right group, the right challenge: accepted once, for that group only.
    assert!(
        runtime
            .accept_scoped_response(first, peer, &response(challenge))
            .is_some()
    );
    assert!(runtime.supports_scoped(first, peer));
    assert!(!runtime.supports_scoped(second, peer));
    assert!(
        runtime
            .accept_scoped_response(first, peer, &response(challenge))
            .is_none()
    );
    // The scope ends: what was learned goes.
    runtime.forget_scoped_support(first, peer);
    assert!(!runtime.supports_scoped(first, peer));
    // Retaining keeps only the pairs that are still scopes.
    runtime.trust_scoped_peer(first, peer);
    runtime.trust_scoped_peer(second, peer);
    runtime.retain_scoped_support(|group, _| group == second);
    assert!(!runtime.supports_scoped(first, peer));
    assert!(runtime.supports_scoped(second, peer));
    // Bounded: outstanding challenges fill the table and then no more are issued.
    let cap = crate::node::MAX_CONTACTS * 4;
    let mut issued = 0;
    for n in 0..(cap as u32 + 50) {
        if runtime.probe_scoped(sender(1000 + n), sender(9)).is_some() {
            issued += 1;
        }
    }
    assert!(runtime.scoped_support_len() <= cap);
    assert!(issued <= cap, "{issued}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn support_learned_as_a_contact_does_not_open_the_group_only_path() {
    let t = scoped_ready().await;
    // C ignores every probe, so there is no scoped answer. B holds contact-path support for C,
    // as if C had been pinned before.
    mute(&t.c);
    t.b.node().state.groupmsg.assume_supported(t.c.id);
    // This test checks that contact-path support never opens the group-only path; clear any
    // scoped support automatic catch-up probing may have learned first.
    t.b.node()
        .state
        .groupmsg
        .forget_scoped_support(t.group, t.c.id);
    let message = send(&t.b, t.group, "no scoped answer").await;
    wait_waiting(&t.b, t.group, &message, &t.c, "capability_unknown").await;
    sleep(Duration::from_millis(1200)).await;
    assert_eq!(held(&t.c, t.group, "no scoped answer").await, 0);
    assert_eq!(counter(&t.b, "sealed"), 0, "{}", group_only(&t.b));
    // Once C answers on the scoped path, the copy goes.
    t.c.node()
        .state
        .groupmsg
        .mute
        .store(false, Ordering::Relaxed);
    wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_the_route_forgets_what_was_learned_about_the_member() {
    let t = scoped_ready().await;
    let warm = send(&t.b, t.group, "learn support").await;
    wait_row(&t.b, t.group, &warm, &t.c, "delivered").await;
    assert!(t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
    request(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    assert!(!t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
    // It is asked again after the route comes back, and the copy still goes.
    assert!(route(&t.b, &t.c, t.group).await.ok);
    let again = send(&t.b, t.group, "asked again").await;
    wait_row(&t.b, t.group, &again, &t.c, "delivered").await;
    assert!(t.b.node().state.groupmsg.supports_scoped(t.group, t.c.id));
}

/// Finding 2: sealed group-only rows that lose their route give their places back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eight_sealed_group_only_copies_do_not_starve_a_contact_when_their_routes_go() {
    let mut t = scoped_ready().await;
    t.a.stop().await;
    t.b.stop().await;
    start_routed(&mut t.a, &[&t.b, &t.c], &[&t.b, &t.c]).await;
    start_routed(&mut t.b, &[&t.a], &[&t.a]).await;
    // This test checks the live window of eight; keep catch-up traffic off the same sessions.
    t.a.node().state.quiet_catchup_for_test();
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    // A does not answer probes yet, so only C's copies are ever sealed; C never confirms.
    mute(&t.a);
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(100_000, Ordering::SeqCst);
    assert!(route(&t.b, &t.c, t.group).await.ok);
    let mut messages = Vec::new();
    for index in 0..8 {
        messages.push(send(&t.b, t.group, &format!("starve {index}")).await);
    }
    let window = || {
        t.b.node()
            .state
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .window_used(t.group)
    };
    for message in &messages {
        wait_row(&t.b, t.group, message, &t.c, "unconfirmed").await;
    }
    assert_eq!(window(), 8);
    // The owner clears the route: every sealed copy gives its place back at once.
    request(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    assert_eq!(window(), 0, "the places were given back with the route");
    let row = row_of(&outbox(&t.b, t.group).await, &messages[0], t.c.id).unwrap();
    assert_eq!(
        row["state"], "unconfirmed",
        "a written copy stays unconfirmed: {row}"
    );
    // The pinned contact in the same group now gets its copies, promptly.
    t.a.node()
        .state
        .groupmsg
        .mute
        .store(false, Ordering::Relaxed);
    for message in &messages {
        wait_row(&t.b, t.group, message, &t.a, "delivered").await;
    }
}

/// A scoped copy that passed authorization and then waited for the group's lock: build it.
async fn waiting_copy(t: &Trio, text: &str) -> (Envelope, LinkContext, String) {
    quiet_b(t).await;
    let link = inject_link(t, 41).await;
    let message = send(&t.b, t.group, text).await;
    let item = own_item(&t.b, t.group).await;
    let copy = GroupMessageCopy::new(
        crate::groups::message_outbox::delivery_id(&item.id, t.c.id),
        t.group,
        &item.wire,
    )
    .unwrap();
    let packet = sealed_scoped(t, &Inner::GroupMsg(copy)).await;
    (packet, link, message)
}

/// Finding 3: a revocation that lands while the intake waits for the group's lock leaves the store
/// untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_cleared_while_the_intake_waits_leaves_nothing_saved() {
    let t = scoped_ready().await;
    let (packet, link, message) = waiting_copy(&t, "route cleared in flight").await;
    let position = receive_position(&t.c, &t.b, t.group).await;
    let state = Arc::clone(&t.c.node().state);
    let hold = state.groups.hold_group_for_test(t.group).await;
    let receive = {
        let state = Arc::clone(&state);
        tokio::spawn(async move { state.receive_scoped(&packet, Some(&link)).await })
    };
    // The intake has passed authorization and waits for the lock.
    sleep(Duration::from_millis(400)).await;
    state.clear_scoped_route(t.group, t.b.id).unwrap();
    drop(hold);
    let _ = receive.await.unwrap();
    assert_eq!(held(&t.c, t.group, "route cleared in flight").await, 0);
    assert!(
        messages(&t.c, t.group)
            .await
            .iter()
            .all(|row| row["message_id"] != message),
        "no entry at all, not even a stub"
    );
    assert_eq!(scoped_refused(&t.c, "revoked"), 1, "{}", group_only(&t.c));
    // The ratchet did not commit either.
    assert_eq!(receive_position(&t.c, &t.b, t.group).await, position);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_block_during_the_intake_saves_no_stub_for_a_group_only_member() {
    let t = scoped_ready().await;
    let (packet, link, message) = waiting_copy(&t, "blocked in flight").await;
    let state = Arc::clone(&t.c.node().state);
    let hold = state.groups.hold_group_for_test(t.group).await;
    let receive = {
        let state = Arc::clone(&state);
        tokio::spawn(async move { state.receive_scoped(&packet, Some(&link)).await })
    };
    sleep(Duration::from_millis(400)).await;
    // The block's session cleanup waits behind the receive (it holds the session lock while it
    // waits for the group's lock); the block list itself is saved at once, and that is what the
    // intake's check sees.
    let blocker = {
        let state = Arc::clone(&state);
        let id = t.b.id;
        tokio::spawn(async move { state.contact_block(id).await })
    };
    timeout(Duration::from_secs(10), async {
        while !state.is_blocked(&t.b.id) {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the block was made");
    drop(hold);
    let _ = receive.await.unwrap();
    blocker.await.unwrap().unwrap();
    assert!(
        messages(&t.c, t.group)
            .await
            .iter()
            .all(|row| row["message_id"] != message),
        "a group-only member never gets the blocked-contact stub"
    );
    assert_eq!(held(&t.c, t.group, "blocked in flight").await, 0);
}

/// E-39 (1): a block that lands while the first scoped session of a member is being saved still
/// sweeps that session at once, without waiting for the periodic tick.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_block_during_a_first_scoped_sessions_save_sweeps_it_without_the_tick() {
    let mut t = trio(true).await;
    t.b.stop().await;
    t.c.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    let state = Arc::clone(&t.b.node().state);
    // Let the two background sweeps started by the node finish before pausing a scoped guard.
    timeout(Duration::from_secs(10), async {
        while state.scoped_live.sweeps_completed.load(Ordering::Relaxed) < 2 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the startup sweeps finished");
    let session_path = crate::sessions::SessionStore::dir_for(&t.b.dir.0.join("control.sock"))
        .unwrap()
        .join(format!("{}.json", t.c.id));
    let hold = crate::storage::hold_before_rename::arm(&session_path);
    let writer = {
        let state = Arc::clone(&state);
        let (peer, group) = (t.c.id, t.group);
        tokio::spawn(async move {
            let store = state.sessions.as_ref().unwrap();
            let guard = store.lock_group(peer, group).await.unwrap();
            store
                .issue_hello_locked(&guard, crate::outbox::now_ms().unwrap())
                .unwrap();
        })
    };
    timeout(Duration::from_secs(10), hold.wait_arrived())
        .await
        .expect("the first scoped session save started");
    let reached = state.scoped_live.sweep_peer_selection.notified();
    tokio::pin!(reached);
    reached.as_mut().enable();
    let blocker = {
        let state = Arc::clone(&state);
        let id = t.c.id;
        tokio::spawn(async move { state.contact_block(id).await })
    };
    timeout(Duration::from_secs(10), reached)
        .await
        .expect("the sweep reached peer selection");
    assert!(state.is_blocked(&t.c.id), "the block was made");
    hold.release();
    timeout(Duration::from_secs(25), writer)
        .await
        .expect("the first scoped session save timed out")
        .expect("the save task panicked");
    timeout(Duration::from_secs(25), blocker)
        .await
        .expect("the block task timed out")
        .expect("the block task panicked")
        .expect("the block finished");
    let store = state.sessions.as_ref().unwrap();
    let guard = timeout(Duration::from_secs(25), store.lock(t.c.id))
        .await
        .expect("waiting for the session lock timed out")
        .expect("session lock");
    drop(guard);
    assert!(
        !store.scoped_peers().contains(&t.c.id),
        "the block swept the first scope"
    );
    let guard = timeout(Duration::from_secs(25), store.lock_group(t.c.id, t.group))
        .await
        .expect("waiting for the group lock timed out")
        .expect("session lock");
    assert!(!store.scope_exists_locked(&guard).unwrap());
}

/// E-39 (2): a first scope whose save failed after its rename is still on disk and remains
/// visible to the next sweep through the need-check set. Invalidate old snapshots without
/// publishing the uncertain view (E-48).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_first_scope_that_fails_after_rename_stays_in_the_sweep_list() {
    let mut t = trio(true).await;
    t.a.stop().await;
    t.c.stop().await;
    t.b.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    let state = Arc::clone(&t.b.node().state);
    let store = state.sessions.as_ref().unwrap();
    let session_path = crate::sessions::SessionStore::dir_for(&t.b.dir.0.join("control.sock"))
        .unwrap()
        .join(format!("{}.json", t.c.id));
    let view_before = store.view(t.c.id);
    let revision_before = store.revision_for_test(t.c.id);
    assert!(!store.group_established(t.c.id, t.group));
    crate::storage::fail_after_rename::arm(&session_path);
    {
        let guard = timeout(Duration::from_secs(25), store.lock_group(t.c.id, t.group))
            .await
            .expect("waiting for the group guard timed out")
            .expect("session lock");
        let error = match store.issue_hello_locked(&guard, crate::outbox::now_ms().unwrap()) {
            Ok(_) => panic!("the save should have failed after its rename"),
            Err(error) => error,
        };
        crate::storage::fail_after_rename::disarm(&session_path);
        assert!(
            error
                .to_string()
                .contains("injected failure after the rename"),
            "{error:#}"
        );
        assert_eq!(store.view(t.c.id), view_before, "the view did not change");
        assert_eq!(
            store.revision_for_test(t.c.id),
            revision_before + 1,
            "a snapshot made before the rename must be stale"
        );
        assert!(!store.group_established(t.c.id, t.group));
    }
    assert!(
        store.scoped_peers().contains(&t.c.id),
        "the failed scope stays in scoped_peers through the need-check set"
    );
    state
        .contact_block(t.c.id)
        .await
        .expect("the block finished");
    let guard = timeout(Duration::from_secs(25), store.lock_group(t.c.id, t.group))
        .await
        .expect("waiting for the cleanup guard timed out")
        .expect("session lock");
    assert!(!store.scope_exists_locked(&guard).unwrap());
    drop(guard);
    assert!(!store.scoped_peers().contains(&t.c.id));
}

/// E-39 (2): a failing save that cancels the blocked member's waiting messages is reported, but
/// the invitation and scoped cleanup of the same block still run and the block stays in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_outbox_cancel_save_still_runs_the_invitation_and_scoped_cleanup() {
    let mut t = secured_trio().await;
    let invite_group: NodeId = serde_json::from_value(
        request(
            &t.c,
            Request::GroupCreate {
                name: "Invited".into(),
                channel: "test.invited".parse().unwrap(),
            },
        )
        .await["group"]
            .clone(),
    )
    .unwrap();
    let card = pathweft_core::ContactCard::new(t.b.key, None)
        .unwrap()
        .to_string();
    let invited = request(
        &t.c,
        Request::GroupInvite {
            group: invite_group,
            contact: None,
            card: Some(card),
            label: String::new(),
            via: None,
            lifetime_ms: None,
        },
    )
    .await;
    request(
        &t.b,
        Request::GroupInviteImport {
            reference: invited["reference"].as_str().unwrap().to_owned(),
            via: Some(t.c.addr),
        },
    )
    .await;
    let counts = || t.b.node().status()["group_network"]["invitations"].clone();
    timeout(Duration::from_secs(10), async {
        while counts()["inbound"] != 1 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("B never held the inbound invitation: {}", counts()));
    // C goes away so B's scoped row to it stays waiting until the block cancels it; the outbox
    // worker stays paused so the injected save failure is contact_block's own cancel save.
    t.c.stop().await;
    let state = Arc::clone(&t.b.node().state);
    let release_worker = t.b.pause_outbox_worker().await;
    let store = state.sessions.as_ref().unwrap();
    assert!(store.group_established(t.c.id, t.group));
    state
        .queue_group(t.c.id, events_payload(t.group, &t.all[3]))
        .await
        .unwrap();
    let waiting = state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["recipient"] == json!(t.c.id) && entry["state"] != "cancelled");
    assert!(waiting, "B holds a waiting message for C");
    let outbox_path = crate::outbox::Outbox::path_for(&t.b.dir.0.join("control.sock")).unwrap();
    crate::storage::fail_after_rename::arm(&outbox_path);
    let response =
        t.b.node()
            .request(Request::ContactBlock { contact: t.c.id })
            .await;
    crate::storage::fail_after_rename::disarm(&outbox_path);
    release_worker.notify_one();
    assert!(!response.ok, "the failed cancel save is reported");
    let error = response.error.unwrap_or_default();
    assert!(
        error.contains("block itself was saved")
            && error.contains("waiting messages could not be cancelled"),
        "the contact block error names the saved block and the reason: {error}"
    );
    assert!(state.is_blocked(&t.c.id), "the block stays in force");
    let blocked = request(&t.b, Request::ContactBlocks).await;
    assert!(
        blocked["blocked"]
            .as_array()
            .unwrap()
            .contains(&json!(t.c.id))
    );
    let after = counts();
    assert_eq!(after["inbound"], 0, "{after}");
    assert_eq!(after["closed"], 1, "{after}");
    assert!(!state.has_scoped_route(t.group, t.c.id));
    assert_eq!(state.status()["group_only_exchange"]["routes"], 0);
    let store = state.sessions.as_ref().unwrap();
    assert!(!store.scoped_peers().contains(&t.c.id));
    let guard = store.lock_group(t.c.id, t.group).await.unwrap();
    assert!(!store.scope_exists_locked(&guard).unwrap());
}

/// E-39 (4): the blocked contact's mailbox label is queued even when the cancel save fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_outbox_cancel_save_still_queues_the_mailbox_label_removal() {
    let (a, mut b) = (Peer::new("A"), Peer::new("B"));
    let a_key = a.key;
    start_peer_config(&mut b, |cfg| cfg.contacts = vec![a_key]).await;
    let label = Uuid::new_v4();
    {
        let state = &b.node().state;
        let info = mailbox::store::RedeemedInfo {
            labels: vec![label],
            max_labels: mailbox::DEFAULT_INVITE_LABELS,
            max_wait_ms: mailbox::DEFAULT_WAIT_MS,
        };
        let mut client = state.mailbox_client.lock().unwrap();
        let path = storage::state_path(&state.control_socket, ".test-pickup").unwrap();
        client
            .save_active(
                state.identity.id(),
                MailboxRelay {
                    public_key: Identity::generate().unwrap().public_key(),
                    address: None,
                },
                path,
                &info,
            )
            .unwrap();
        client.set_contact_label(a.id, label).unwrap();
    }
    let state = Arc::clone(&b.node().state);
    let release_worker = b.pause_outbox_worker().await;
    let queued = b
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: a.id,
            message: "waiting".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    let outbox_path = crate::outbox::Outbox::path_for(&b.dir.0.join("control.sock")).unwrap();
    crate::storage::fail_after_rename::arm(&outbox_path);
    let response = b
        .node()
        .request(Request::ContactBlock { contact: a.id })
        .await;
    crate::storage::fail_after_rename::disarm(&outbox_path);
    release_worker.notify_one();
    assert!(!response.ok, "the failed cancel save is reported");
    let error = response.error.unwrap_or_default();
    assert!(
        error.contains("block itself was saved")
            && error.contains("waiting messages could not be cancelled"),
        "the contact block error names the saved block and the reason: {error}"
    );
    assert!(state.is_blocked(&a.id));
    let labels = b
        .node()
        .request(Request::MailboxContactLabels)
        .await
        .result
        .unwrap();
    assert_eq!(labels["contact_labels"], json!([]));
    assert_eq!(labels["pending_removals"], json!([label]));
}

/// Finding 4: the one receipt query of a round is saved before its ratchet step is spent.
async fn steps(peer: &Peer) -> u64 {
    peer.node()
        .state
        .groupmsg
        .counters
        .steps_spent
        .load(Ordering::Relaxed)
}

fn outbox_path(peer: &Peer, group: NodeId) -> std::path::PathBuf {
    peer.node()
        .state
        .groupmsg
        .outboxes
        .lock()
        .unwrap()
        .path(group)
}

/// Put the row back to "no recovery round yet", due in three seconds (and wait for a round
/// already under way): the first round of the recovery is then the one a failing save meets.
async fn defer_first_recovery(
    peer: &Peer,
    group: NodeId,
    message: &str,
    member: NodeId,
    due_in_ms: u64,
) {
    // A round that is due at once (the first one is) runs and is recorded first.
    sleep(Duration::from_millis(1500)).await;
    let id: [u8; 32] = hex::decode(message).unwrap().try_into().unwrap();
    let due = crate::outbox::now_ms().unwrap() + due_in_ms;
    peer.node()
        .state
        .groupmsg
        .outboxes
        .lock()
        .unwrap()
        .defer_recovery_for_test(group, &id, member, due)
        .unwrap();
    // A round that read the row before it was put back finishes in this time.
    sleep(Duration::from_millis(400)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_save_cannot_let_the_scoped_receipt_query_spend_a_step_twice() {
    let t = scoped_ready().await;
    // This test counts live receipt-query ratchet steps; keep automatic catch-up off the session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    let message = written_but_unconfirmed(&t, "query step").await;
    // Whatever recovery already ran is behind us; the first round is due in three seconds.
    defer_first_recovery(&t.b, t.group, &message, t.c.id, 3000).await;
    let path = outbox_path(&t.b, t.group);
    let before = steps(&t.b).await;
    let errors = t.b.events_named("group_message_error").len();
    // From now on every save of the outbox file fails: the first recovery round cannot record
    // its query. The query is saved before it is minted, so no step may be spent, round after
    // round.
    crate::storage::fail_after_rename::arm_after(&path, 0);
    wait_errors(&t.b, errors + 3).await;
    // The deferred round is due after three seconds: let it run (and fail) before counting.
    sleep(Duration::from_millis(3600)).await;
    assert_eq!(
        steps(&t.b).await,
        before,
        "no step was spent for an unsaved query"
    );
    crate::storage::fail_after_rename::disarm(&path);
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    assert!(
        steps(&t.b).await - before <= 1,
        "one query, not one per pass"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_save_cannot_let_the_contact_receipt_query_spend_a_step_twice() {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    super::group_messages::start_secure(&mut a, &[&b]).await;
    super::group_messages::start_secure(&mut b, &[&a]).await;
    let group = super::group_messages::group_of(&a, &[&b]).await;
    // A first copy establishes the personal session, so the query is ratcheted.
    let first = send(&a, group, "establish").await;
    super::group_messages::wait_delivered(&a, group, &first, 1).await;
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(100_000, Ordering::SeqCst);
    let message = send(&a, group, "contact query step").await;
    wait_message(&b, group, "contact query step").await;
    wait_row(&a, group, &message, &b, "unconfirmed").await;
    // Whatever recovery already ran is behind us; the first round is due in three seconds.
    defer_first_recovery(&a, group, &message, b.id, 3000).await;
    let path = outbox_path(&a, group);
    let before = steps(&a).await;
    let errors = a.events_named("group_message_error").len();
    // From now on every save of the outbox file fails: the first recovery round cannot record
    // its query. The query is saved before it is minted, so no step may be spent, round after
    // round.
    crate::storage::fail_after_rename::arm_after(&path, 0);
    wait_errors(&a, errors + 3).await;
    // The deferred round is due after three seconds: let it run (and fail) before counting.
    sleep(Duration::from_millis(3600)).await;
    assert_eq!(
        steps(&a).await,
        before,
        "no step was spent for an unsaved query"
    );
    crate::storage::fail_after_rename::disarm(&path);
    b.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    wait_row(&a, group, &message, &b, "delivered").await;
    assert!(steps(&a).await - before <= 1, "one query, not one per pass");
}

async fn wait_errors(peer: &Peer, at_least: usize) {
    timeout(Duration::from_secs(60), async {
        while peer.events_named("group_message_error").len() < at_least {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("the recovery round was tried and failed again");
}

/// Finding 5: a sender restarted while its dial failed does not stall at `no_proof`: it dials
/// again at a bounded cadence (proof only), and the copy is delivered once the peer is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_during_a_failed_dial_still_ends_with_a_proof_and_a_delivery() {
    let mut t = scoped_ready().await;
    // C is unreachable while B restarts: B's startup dial fails and its announcement is spent,
    // and nobody can rescue the proof.
    t.c.stop().await;
    t.b.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    let message = send(&t.b, t.group, "after the outage").await;
    wait_waiting(&t.b, t.group, &message, &t.c, "no_proof").await;
    let state = Arc::clone(&t.b.node().state);
    let dials = || state.group_network.proof_dials.load(Ordering::Relaxed);
    timeout(Duration::from_secs(40), async {
        while dials() < 2 {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the proof dial is repeated while the proof is missing");
    // The peer comes back; B is not restarted again.
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    assert_eq!(held(&t.c, t.group, "after the outage").await, 1);
}

/// Final fixes, item 3: a copy that was written and waits out its ten-second receipt wait is still
/// "in flight". When its proof goes in that time it gives its place back at once, as unconfirmed
/// (not queued), instead of holding it until the wait ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_lost_during_the_receipt_wait_gives_the_place_back_as_unconfirmed() {
    let mut t = scoped_ready().await;
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(10_000, Ordering::SeqCst);
    let message = send(&t.b, t.group, "written, then the link closes").await;
    wait_message(&t.c, t.group, "written, then the link closes").await;
    let member = t.c.id;
    let state_of = || async { row_of(&outbox(&t.b, t.group).await, &message, member).unwrap() };
    let row = state_of().await;
    assert_eq!(
        row["state"], "in_flight",
        "still inside the receipt wait: {row}"
    );
    let (_, delivery) = packet_of(&t.b, t.group, &message, t.c.id).unwrap();
    let used = || {
        t.b.node()
            .state
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .window_used(t.group)
    };
    assert_eq!(used(), 1);
    t.c.stop().await;
    // Well inside the receipt wait: the proof goes with the link and the place comes back.
    timeout(Duration::from_secs(8), async {
        while packet_of(&t.b, t.group, &message, t.c.id).is_some() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the written copy gave its place back when the proof went");
    assert_eq!(used(), 0, "the window place is free");
    let row = state_of().await;
    assert_eq!(row["state"], "unconfirmed", "not queued: {row}");
    // The delivery ID and the written state are kept in the saved row.
    let id: [u8; 32] = hex::decode(&message).unwrap().try_into().unwrap();
    let boxes = t.b.node().state.groupmsg.outboxes.lock().unwrap();
    let saved = boxes
        .get(t.group)
        .unwrap()
        .record(&id)
        .unwrap()
        .row(t.c.id)
        .unwrap();
    assert!(saved.written, "it was written");
    assert_eq!(saved.delivery_id, delivery);
}

/// Final fixes, item 4: a dial that passed its authorization and then waited for the link pool's
/// dial lock is checked again before it connects. A route cleared while it waited means no
/// connection is opened to that address. (Only the route-clear half of the check is tested here;
/// a block or a removal ends the same `scoped_authorized` test inside it.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dial_queued_behind_the_pool_lock_does_not_connect_after_the_route_is_cleared() {
    let t = scoped_ready().await;
    let state = Arc::clone(&t.b.node().state);
    let via = state.scoped_route(t.group, t.c.id).unwrap();
    // No pooled link: the next dial has to take the dial lock, which is held.
    state.links.forget_pooled_for_test(via);
    let hold = state.links.hold_dial_lock_for_test(via).await;
    assert!(state.links.live_hop(via).is_none());
    let dial = {
        let state = Arc::clone(&state);
        let (group, peer) = (t.group, t.c.id);
        tokio::spawn(async move { state.scoped_link(group, peer).await.map(|_| ()) })
    };
    sleep(Duration::from_millis(300)).await;
    assert!(!dial.is_finished(), "the dial waits for the lock");
    state.clear_scoped_route(t.group, t.c.id).unwrap();
    drop(hold);
    let result = timeout(Duration::from_secs(5), dial)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_err(), "no link for a cleared route");
    sleep(Duration::from_millis(300)).await;
    assert!(
        state.links.live_hop(via).is_none(),
        "nothing was connected to the route after the revocation"
    );
}

/// Finding 2 (second round): the `no_proof` retry puts only the proof on the link. A dial that
/// succeeds while the peer has no route back (so no proof ever returns) repeats, and the scoped
/// ratchet send position does not move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proof_retry_spends_no_ratchet_step_when_nobody_proves_back() {
    let mut t = scoped_ready().await;
    // C has no route to B, so it can never dial back and prove itself.
    request(
        &t.c,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    t.b.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    let message = send(&t.b, t.group, "no proof comes back").await;
    wait_waiting(&t.b, t.group, &message, &t.c, "no_proof").await;
    let state = Arc::clone(&t.b.node().state);
    let dials = || state.group_network.proof_dials.load(Ordering::Relaxed);
    // Other traffic moves the ratchet position too, and none of it is the retry: the startup
    // announcement (one `group_have`), the answers it draws, and above all the group control
    // events (`group_events`) that B's own outbox sends C. C has no route back, so it may never
    // receipt them, and the outbox asks again at its own pace (a ratcheted `receipt_request` plus
    // the packet again: two steps per round). Which of that falls in a measuring window depends
    // on the speed of the machine, so the position cannot be compared over time.
    //
    // Every ratchet step is taken under the peer's session lock. So the test holds that lock for
    // the whole measurement: nothing can take a step meanwhile, and a retry that needed one (an
    // announcement, a query) would block on the lock and never finish. The retry has to run
    // twice, and dial a live link, with the lock held.
    state.group_network.set_interval_ms(3_600_000);
    timeout(Duration::from_secs(20), async {
        let mut idle = 0;
        while idle < 4 {
            sleep(Duration::from_millis(500)).await;
            idle = if state.group_network.exchanges_idle() {
                idle + 1
            } else {
                0
            };
        }
    })
    .await
    .expect("the startup exchange settles");
    let store = state.sessions.as_ref().unwrap();
    let ratchet = store.lock_group(t.c.id, t.group).await.unwrap();
    // An attempt that failed counts as a dial but is no measurement. So the test counts what
    // matters: capability proofs that really went out for this exact group and member, recorded
    // after the lock was taken (the startup ones are not counted), and each on the link that is
    // live to the member's route.
    let offers = || -> Vec<_> {
        state
            .group_network
            .proof_offers
            .lock()
            .unwrap()
            .iter()
            .filter(|(group, peer, _)| *group == t.group && *peer == t.c.id)
            .map(|(_, _, link)| *link)
            .collect()
    };
    let first = dials();
    // The startup link is dropped from the pool, so the retry has to dial a link of its own: a
    // proof that went out on the startup link is no evidence that the retry works.
    let via = state.scoped_route(t.group, t.c.id).unwrap();
    let startup = offers();
    assert!(
        !startup.is_empty(),
        "the startup exchange proved itself on a link"
    );
    state.links.forget_pooled_for_test(via);
    timeout(Duration::from_secs(40), async {
        while dials() < first + 2
            || offers()
                .iter()
                .filter(|link| !startup.contains(link))
                .count()
                < 2
        {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the retry ran twice and put its proof on a fresh link, without a ratchet step");
    let live = state
        .links
        .live_hop(via)
        .expect("the dials reached the member: there was something to measure");
    assert!(
        offers()
            .iter()
            .filter(|link| !startup.contains(link))
            .all(|link| link == live.context().binding()),
        "every proof of the retry went out on the one fresh link that is live now"
    );
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_eq!(row["reason"], "no_proof", "{row}");
    drop(ratchet);
}

/// Finding 1 (second round): a closed link is no proof. The member proves the group, the link
/// closes, and the row goes back to `no_proof`; its sealed copy gives the window place back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_link_is_no_proof_and_the_sealed_copy_gives_its_place_back() {
    let mut t = scoped_ready().await;
    // This test counts live scoped proof and packet place recovery; keep automatic catch-up off
    // the shared scoped session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    let message = written_but_unconfirmed(&t, "sealed on a live proof").await;
    assert!(packet_of(&t.b, t.group, &message, t.c.id).is_some());
    // The row's own recovery is a minute away, so only the loss of the proof can free the place.
    sleep(Duration::from_millis(1500)).await;
    defer_first_recovery(&t.b, t.group, &message, t.c.id, 60_000).await;
    assert!(t.b.node().state.scoped_proven(t.group, t.c.id));
    // C goes away: every link between the two closes.
    t.c.stop().await;
    wait_for("the proof to go with the link", &t.b, || {
        !t.b.node().state.scoped_proven(t.group, t.c.id)
    })
    .await;
    timeout(Duration::from_secs(8), async {
        while packet_of(&t.b, t.group, &message, t.c.id).is_some() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the sealed copy gave its place back when the link closed");
    let used =
        t.b.node()
            .state
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .window_used(t.group);
    assert_eq!(used, 0, "the window place is free");
    // A new copy waits for a proof instead of being sealed on the old one.
    let later = send(&t.b, t.group, "while the member is away").await;
    wait_waiting(&t.b, t.group, &later, &t.c, "no_proof").await;
    assert!(packet_of(&t.b, t.group, &later, t.c.id).is_none());
}

/// Finding 4 (second round): a route that is cleared and restored quickly, again and again, gives
/// the sealed copy back each time it has one, but the replacement is sealed on the reseal
/// schedule, so the ten reseals are not used up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quick_route_clear_and_restore_cycles_do_not_exhaust_the_row() {
    let t = scoped_ready().await;
    // This test cycles live routes and counts reseals; keep automatic catch-up off the session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    let message = written_but_unconfirmed(&t, "cycled").await;
    let (_, delivery) = packet_of(&t.b, t.group, &message, t.c.id).unwrap();
    let nowhere: SocketAddr = "127.0.0.1:9".parse().unwrap();
    // The route comes back pointing at nothing each time: the replacement copy is sealed and its
    // write fails, so the row holds a sealed, unwritten packet again when the route is cleared.
    for _ in 0..12 {
        request(
            &t.b,
            Request::GroupRouteClear {
                group: t.group,
                peer: t.c.id,
            },
        )
        .await;
        request(
            &t.b,
            Request::GroupRoute {
                group: t.group,
                peer: t.c.id,
                via: nowhere,
            },
        )
        .await;
        // The member answers the support probe again at once.
        t.b.node().state.groupmsg.trust_scoped_peer(t.group, t.c.id);
        sleep(Duration::from_millis(300)).await;
    }
    let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    let reseals = row["reseals"].as_u64().unwrap();
    assert!(reseals <= 2, "{reseals} reseals in a few seconds: {row}");
    // The route is right again: the pause ends, the row is sealed again with the same delivery
    // ID, and finishes.
    request(
        &t.b,
        Request::GroupRoute {
            group: t.group,
            peer: t.c.id,
            via: t.c.addr,
        },
    )
    .await;
    t.b.node().state.groupmsg.trust_scoped_peer(t.group, t.c.id);
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    let row = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    assert!(row["reseals"].as_u64().unwrap() <= 4, "{row}");
    if let Some((_, same)) = packet_of(&t.b, t.group, &message, t.c.id) {
        assert_eq!(same, delivery);
    }
}

/// Finding 6: an exact retransmission whose receive was interrupted before the ratchet committed is
/// charged to the frame gate once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retransmission_after_an_interrupted_receive_is_charged_once() {
    let t = scoped_ready().await;
    let (packet, link, _message) = waiting_copy(&t, "interrupted twice").await;
    let state = Arc::clone(&t.c.node().state);
    let position = receive_position(&t.c, &t.b, t.group).await;
    let before = state.groupmsg.frames_charged(t.b.id, t.group);
    state.groupmsg.fail_scoped_intake.store(2, Ordering::SeqCst);
    for _ in 0..2 {
        assert!(state.receive_scoped(&packet, Some(&link)).await.is_err());
        assert_eq!(receive_position(&t.c, &t.b, t.group).await, position);
    }
    assert_eq!(held(&t.c, t.group, "interrupted twice").await, 0);
    // The third try goes through: held, committed, answered.
    state.receive_scoped(&packet, Some(&link)).await.unwrap();
    assert_eq!(held(&t.c, t.group, "interrupted twice").await, 1);
    assert_ne!(receive_position(&t.c, &t.b, t.group).await, position);
    assert_eq!(
        state.groupmsg.frames_charged(t.b.id, t.group),
        before + 1,
        "one sighting, charged once"
    );
}

/// The path of a member changes while a copy is sealed (a group-only member is pinned, then
/// unpinned): the copy sealed for the other path is given back with the same delivery ID, and the
/// row ends delivered on the path that is eligible at the end, held once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_pinned_and_unpinned_mid_send_changes_path_and_is_delivered_once() {
    let t = scoped_ready().await;
    // Live path change test: keep automatic catch-up off the shared scoped session.
    t.b.node().state.quiet_catchup_for_test();
    t.c.node().state.quiet_catchup_for_test();
    let message = written_but_unconfirmed(&t, "path change").await;
    let (old_envelope, delivery) = packet_of(&t.b, t.group, &message, t.c.id).unwrap();
    let first = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
    assert_eq!(first["path"], "group_only", "{first}");
    assert_eq!(first["reseals"], 0, "{first}");
    // C is pinned as a contact: the scoped packet is not for this path any more.
    request(
        &t.b,
        Request::AddContact {
            public_key: t.c.key,
        },
    )
    .await;
    timeout(Duration::from_secs(60), async {
        loop {
            let row = row_of(&outbox(&t.b, t.group).await, &message, t.c.id).unwrap();
            let gone = packet_of(&t.b, t.group, &message, t.c.id)
                .is_none_or(|(envelope, _)| envelope != old_envelope);
            if gone && row["reseals"].as_u64().unwrap_or(0) >= 1 {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the scoped packet was given back when the member was pinned");
    if let Some((_, same)) = packet_of(&t.b, t.group, &message, t.c.id) {
        assert_eq!(same, delivery, "the delivery ID is kept across the change");
    }
    // Unpinned again: the row goes back to the group-only path and the receipts flow.
    t.b.node().state.contacts.write().unwrap().remove(&t.c.id);
    t.b.node().state.groupmsg.wake.notify_one();
    t.c.node()
        .state
        .groupmsg
        .drop_receipts
        .store(0, Ordering::SeqCst);
    let row = wait_row(&t.b, t.group, &message, &t.c, "delivered").await;
    assert_eq!(row["path"], "group_only", "{row}");
    if let Some((_, same)) = packet_of(&t.b, t.group, &message, t.c.id) {
        assert_eq!(same, delivery);
    }
    assert_eq!(held(&t.c, t.group, "path change").await, 1);
}
