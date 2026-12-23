//! E-70 (D-65): a removal reaches the removed person. An admin removes a member who is not their
//! contact; a member who is the removed member's contact passes the admin's signed removal on to
//! them over their own channel, once. The removed member checks it with what it may still ask for
//! (the history up to its removal and nothing written later), applies it and no longer counts
//! itself a member. Before E-70 such a member was never told on a phone (D-32, D-33).
//!
//! The three nodes are as on phones: B created the group with A and C, who know each other only
//! through B; B made A an admin, and A removes C.
use super::group_member_actions::{
    drained, log, members, role, speed_up, stop_after_settling, wait_members, waiting_for,
};
use super::group_messages::{group_of, messages, request, send, wait_message};
use super::*;
use crate::groups::Operation;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::group::Event;
use std::collections::BTreeSet;

/// Catch-up and summaries run over Protected Links (D-52); `secure` turns forward secrecy on, as
/// on phones (E-42).
async fn start(peer: &mut Peer, contacts: &[&Peer], secure: bool) {
    peer.start_direct_protected(contacts, secure).await;
}

/// A, B and C started, the group made by B with A and C, A made an admin, and everything B sent
/// so far delivered.
async fn trio(secure: bool) -> (Peer, Peer, Peer, NodeId) {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b], secure).await;
    start(&mut b, &[&a, &c], secure).await;
    start(&mut c, &[&b], secure).await;
    let group = group_of(&b, &[&a, &c]).await;
    speed_up(&[&a, &b, &c]);
    promote(&a, &b, group).await;
    (a, b, c, group)
}

/// B makes A an admin, and A and C hold everything B sent.
async fn promote(a: &Peer, b: &Peer, group: NodeId) {
    request(
        b,
        Request::GroupPromote {
            group,
            member: a.id,
        },
    )
    .await;
    timeout(Duration::from_secs(30), async {
        while role(a, group, a.id).await.as_deref() != Some("admin") {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("A never saw that it is an admin");
    drained(b).await;
}

/// `peer` owes nobody anything in `group` (its owed marks are cleared once the copies are queued).
async fn nothing_owed(peer: &Peer, group: NodeId) {
    timeout(Duration::from_secs(30), async {
        loop {
            let owed = peer
                .node()
                .state
                .group_operation_raw(Some(group), Operation::Owed)
                .await
                .unwrap();
            if owed["peers"] == json!({}) {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} still owes copies", peer.name));
}

/// The events (hex IDs) that `peer` still owes `to` in `group`.
async fn owed_to(peer: &Peer, group: NodeId, to: NodeId) -> Vec<String> {
    let owed = peer
        .node()
        .state
        .group_operation_raw(Some(group), Operation::Owed)
        .await
        .unwrap();
    owed["peers"][to.to_string()]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The IDs (hex) of the events of a group's log as `peer` holds it.
async fn ids(peer: &Peer, group: NodeId) -> BTreeSet<String> {
    log(peer, group)
        .await
        .iter()
        .map(|wire| hex::encode(Event::decode(&hex::decode(wire).unwrap()).unwrap().id()))
        .collect()
}

/// An admin's change; returns the signed event's ID (hex).
async fn change(admin: &Peer, request_: Request) -> String {
    request(admin, request_).await["event"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn wait_not_member(peer: &Peer, group: NodeId) {
    timeout(Duration::from_secs(60), async {
        while members(peer, group).await.1 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} never learnt that it was removed: {}",
            peer.name,
            peer.node().status()["group_network"]
        )
    });
}

/// How many group copies `peer` queued for `to` so far.
fn copies_queued(peer: &Peer, to: NodeId) -> usize {
    peer.events_named("queued")
        .iter()
        .filter(|event| {
            event["details"]["recipient"] == json!(to) && event["details"]["kind"] == "group_log"
        })
        .count()
}

/// A write in the group as the person's own chat and as the owner make it.
async fn write_refused(peer: &Peer, group: NodeId) {
    let channel: AppChannel = "test.groups".parse().unwrap();
    let own_chat = peer
        .node()
        .request_for_own_chat(
            channel,
            &[],
            true,
            AppOperation::GroupSend {
                group,
                text: "after the removal".into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
    assert!(
        !own_chat.ok,
        "the own chat wrote in a group it was removed from"
    );
    let owner = request(
        peer,
        Request::GroupMessageSend {
            group,
            text: "after the removal".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(
        owner,
        json!({"queued": false, "deferred": "not_a_member"}),
        "the owner wrote in a group it was removed from"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_who_is_the_removed_members_contact_passes_the_removal_on() {
    let (mut a, mut b, mut c, group) = trio(true).await;
    let before = copies_queued(&b, c.id);
    // B's outbox holds its copies for a moment, so that C writes before it learns.
    let release = b.pause_outbox_worker().await;
    let removal = change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&a, group, &[&a, &b]).await;
    wait_members(&b, group, &[&a, &b]).await;
    // A has no way to C.
    assert_eq!(waiting_for(&a, c.id).await, []);
    // Until B's copy reaches C, C counts itself a member, and what C writes reaches nobody: B
    // holds it back as from somebody who is no member (it waits for a witness) and never shows it.
    assert!(members(&c, group).await.1);
    let unaware = send(&c, group, "before C knows").await;
    let refused = || {
        b.node().status()["group_messages"]["refused"]["needs_witness"]
            .as_u64()
            .unwrap_or(0)
    };
    timeout(Duration::from_secs(30), async {
        while refused() < 1 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("C's message never reached B");
    assert!(
        messages(&b, group)
            .await
            .iter()
            .all(|row| row["author"] != json!(c.id)),
        "B shows C's message"
    );
    // B, C's contact, passes the removal on: C sees that A removed it.
    release.notify_one();
    wait_not_member(&c, group).await;
    assert_eq!(
        members(&c, group).await.0,
        BTreeSet::from([a.id, b.id]),
        "C's view of the group"
    );
    assert!(ids(&c, group).await.contains(&removal));
    let removed = c.events_named("member_removed");
    assert!(
        removed
            .iter()
            .any(|event| event["details"]["member"] == json!(c.id)
                && event["details"]["by"] == json!(a.id)
                && event["details"]["reason"] == "removed"),
        "{removed:?}"
    );
    // C's write there is refused on C's own node, and the copy it wrote before it knew stops.
    write_refused(&c, group).await;
    timeout(Duration::from_secs(30), async {
        loop {
            let states = super::group_messages::delivery_states(
                &super::group_messages::outbox(&c, group).await,
                &unaware,
            );
            if states
                .iter()
                .all(|(_, state)| !["queued", "in_flight", "unconfirmed"].contains(&state.as_str()))
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("C kept sending what it wrote before it knew");
    // B's copy is confirmed and leaves B's outbox, and nothing more is owed to C. (A summary C
    // sent before it learnt can still be answered once, with the removal alone.)
    drained(&b).await;
    nothing_owed(&b, group).await;
    assert!(copies_queued(&b, c.id) > before);
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// C is away while A adds D (A's contact) and then removes C: the removal cites an event C does
/// not hold. B's copy of the removal waits for its parent at C, C asks B with its summary, and B
/// answers it only from the removal and what it cites: C gets the add of D and its removal, and not
/// what came after the removal (A makes D an admin) nor A's later message.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_member_missing_a_parent_gets_the_history_up_to_its_removal_and_nothing_after() {
    let (mut a, mut b, mut c, d) = (
        Peer::new("a"),
        Peer::new("b"),
        Peer::new("c"),
        Peer::new("d"),
    );
    start(&mut a, &[&b, &d], false).await;
    start(&mut b, &[&a, &c], false).await;
    start(&mut c, &[&b], false).await;
    let group = group_of(&b, &[&a, &c]).await;
    speed_up(&[&a, &b, &c]);
    promote(&a, &b, group).await;
    let held_by_c = ids(&c, group).await;
    c.stop().await;

    let add = change(
        &a,
        Request::GroupAdd {
            group,
            contact: d.id,
            label: "d".into(),
        },
    )
    .await;
    let removal = change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    let after = change(
        &a,
        Request::GroupPromote {
            group,
            member: d.id,
        },
    )
    .await;
    timeout(Duration::from_secs(30), async {
        while role(&b, group, d.id).await.as_deref() != Some("admin") {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B never saw D made an admin");
    wait_members(&b, group, &[&a, &b, &d]).await;
    send(&a, group, "after the removal").await;
    wait_message(&b, group, "after the removal").await;
    // B owes C the removal; the copy waits while C is away.
    timeout(Duration::from_secs(30), async {
        while !waiting_for(&b, c.id)
            .await
            .iter()
            .any(|(_, kind)| kind == "group_log")
        {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B never queued C's removal");
    let removal_cites_the_add = {
        let wire = log(&b, group)
            .await
            .into_iter()
            .map(|wire| Event::decode(&hex::decode(wire).unwrap()).unwrap())
            .find(|event| hex::encode(event.id()) == removal)
            .unwrap();
        wire.parents()
            .iter()
            .any(|parent| hex::encode(parent) == add)
    };
    assert!(
        removal_cites_the_add,
        "the test needs the removal to cite the add of D"
    );

    start(&mut c, &[&b], false).await;
    speed_up(&[&b, &c]);
    // C's question and B's answer are not held back by the 10-second spacing of answers.
    b.node().state.group_network.set_interval_ms(100);
    wait_not_member(&c, group).await;
    let held = ids(&c, group).await;
    assert!(held.contains(&add) && held.contains(&removal), "{held:?}");
    assert!(
        !held.contains(&after),
        "C got an event written after its removal"
    );
    assert_eq!(
        held.difference(&held_by_c).collect::<BTreeSet<_>>(),
        BTreeSet::from([&add, &removal]),
        "C got more than the history up to its removal"
    );
    assert_eq!(
        members(&c, group).await.0,
        BTreeSet::from([a.id, b.id, d.id])
    );
    // What B sent C is confirmed; after that nothing more comes, and A's message never does.
    drained(&b).await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(ids(&c, group).await, held);
    assert!(
        messages(&c, group)
            .await
            .iter()
            .all(|row| row["text"] != "after the removal")
    );
    write_refused(&c, group).await;
    // C, no member any more, asks nothing.
    assert!(!c.node().state.groups.may_announce(group, c.id, b.id));
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// B has blocked C. B passes nothing on while C is blocked: no copy, and C's summary is dropped. C
/// still counts itself a member, and B keeps the mark. Once B unblocks C, the removal B still owes
/// C goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_contact_gets_no_removal_while_blocked() {
    let (mut a, mut b, mut c, group) = trio(false).await;
    request(&b, Request::ContactBlock { contact: c.id }).await;
    let removal = change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&b, group, &[&a, &b]).await;
    // The owed copies are tried again and the outbox makes a whole pass: nothing goes to C.
    b.node().state.retry_owed().await;
    let release = b.pause_outbox_worker().await;
    release.notify_one();
    let release = b.pause_outbox_worker().await;
    let waiting = waiting_for(&b, c.id).await;
    release.notify_one();
    assert_eq!(waiting, []);
    // C asks B as a member would: B drops it, the sender is blocked.
    let dropped = || {
        b.node().status()["group_network"]["dropped"]["blocked"]
            .as_u64()
            .unwrap_or(0)
    };
    let blocked_before = dropped();
    c.node().state.group_network.announce(b.id, group);
    timeout(Duration::from_secs(30), async {
        while dropped() == blocked_before {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("C's summary never reached B");
    assert!(members(&c, group).await.1, "C was told while blocked");
    assert_eq!(waiting_for(&b, c.id).await, []);
    // B still owes C the removal: the retries skipped C and kept the mark.
    assert_eq!(
        owed_to(&b, group, c.id).await,
        std::slice::from_ref(&removal)
    );

    // Unblocked: the mark B kept goes out at its next retry, and is then settled.
    request(&b, Request::ContactUnblock { contact: c.id }).await;
    b.node().state.retry_owed().await;
    assert_eq!(owed_to(&b, group, c.id).await, Vec::<String>::new());
    wait_not_member(&c, group).await;
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// B stops while it still owes C the removal (C is blocked, so the copy cannot go yet): the mark
/// was saved with the log, so after the restart and the unblock the copy goes out, and then
/// nothing is owed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_still_owed_at_a_restart_goes_out_after_it() {
    let (mut a, mut b, mut c, group) = trio(false).await;
    request(&b, Request::ContactBlock { contact: c.id }).await;
    let removal = change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&b, group, &[&a, &b]).await;
    assert_eq!(
        owed_to(&b, group, c.id).await,
        std::slice::from_ref(&removal)
    );
    let before = copies_queued(&b, c.id);
    b.stop().await;
    start(&mut b, &[&a, &c], false).await;
    speed_up(&[&b]);
    // The restarted node finds the mark in the group file, the startup retry skipped C (still
    // blocked), and the mark is still there.
    let owed_groups = b
        .node()
        .state
        .group_operation_raw(None, Operation::OwedGroups)
        .await
        .unwrap();
    assert_eq!(owed_groups, json!([group]));
    assert_eq!(
        owed_to(&b, group, c.id).await,
        std::slice::from_ref(&removal)
    );
    assert!(members(&c, group).await.1, "C was told while blocked");
    request(&b, Request::ContactUnblock { contact: c.id }).await;
    b.node().state.retry_owed().await;
    assert_eq!(owed_to(&b, group, c.id).await, Vec::<String>::new());
    assert!(copies_queued(&b, c.id) > before, "B queued C nothing");
    wait_not_member(&c, group).await;
    assert!(ids(&c, group).await.contains(&removal));
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// A removal is passed on once: a repeat of the same signed removal (a replay, or the same event
/// from another member) owes nothing new, a restart of B sends nothing again, and a repeat at C
/// changes nothing there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_is_passed_on_once_and_repeats_change_nothing() {
    let (mut a, mut b, mut c, group) = trio(false).await;
    let removal = change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_not_member(&c, group).await;
    drained(&b).await;
    nothing_owed(&b, group).await;
    let wire = log(&b, group)
        .await
        .into_iter()
        .find(|wire| {
            hex::encode(Event::decode(&hex::decode(wire).unwrap()).unwrap().id()) == removal
        })
        .unwrap();
    let copy = URL_SAFE_NO_PAD.encode(hex::decode(&wire).unwrap());
    // B restarts: what it still had in memory (an answer to a summary C sent before it learnt)
    // goes, so the copies counted now are all B ever queues for C.
    b.stop().await;
    let sent = copies_queued(&b, c.id);
    assert!(sent >= 1);
    start(&mut b, &[&a, &c], false).await;

    // The same removal again at B, as from A (a replay, or the event from another member): a
    // duplicate, and nothing is owed.
    let again = b
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a.id,
                events: vec![copy.clone()],
            },
        )
        .await
        .unwrap();
    assert_eq!(again["pass_on"], json!([]), "{again}");
    assert_eq!(again["receipt"], true, "{again}");
    nothing_owed(&b, group).await;
    // What is owed is tried again and the outbox makes a whole pass: nothing goes to C.
    b.node().state.retry_owed().await;
    let release = b.pause_outbox_worker().await;
    release.notify_one();
    let release = b.pause_outbox_worker().await;
    let waiting = waiting_for(&b, c.id).await;
    release.notify_one();
    assert_eq!(waiting, []);
    assert_eq!(copies_queued(&b, c.id), sent, "B queued C another copy");

    // The same removal again at C, as from B: a duplicate; C is still no member and owes nothing.
    let log_before = log(&c, group).await;
    let at_c = c
        .node()
        .state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: b.id,
                events: vec![copy],
            },
        )
        .await
        .unwrap();
    assert_eq!(at_c["pass_on"], json!([]), "{at_c}");
    assert_eq!(log(&c, group).await, log_before);
    assert!(!members(&c, group).await.1);
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// The summary `peer` would send about `group` to `to`.
async fn summary_of(peer: &Peer, to: NodeId, group: NodeId) -> Payload {
    let value = peer
        .node()
        .state
        .group_operation_raw(Some(group), Operation::Summary { peer: to })
        .await
        .unwrap();
    serde_json::from_value(value["have"].clone()).unwrap()
}

struct OwedRemoval {
    b: Peer,
    release: Arc<Notify>,
    group: NodeId,
    a: NodeId,
    c: NodeId,
    removal: Event,
    undo: Event,
    summary: Payload,
}

/// Leave a passed-on removal for the next explicit retry. Optionally keep
/// an earlier change owed to C in the same retry.
async fn owed_removal(rejoin: bool, with_promotion: bool) -> OwedRemoval {
    use pathweft_core::group::EventBody;
    let (mut a, b, mut c, group) = trio(rejoin).await;
    nothing_owed(&b, group).await;
    let a_identity = Arc::clone(&a.node().state.identity);
    let c_identity = Arc::clone(&c.node().state.identity);
    let summary = summary_of(&c, b.id, group).await;
    // No exchange or outbox copy may still be in flight when the outbox worker is paused: an
    // answer to a late summary would otherwise add a copy the test does not expect. A and C are
    // held first, so they cannot start a new exchange while what they already sent settles.
    stop_after_settling(&b, &[], &mut [&mut a, &mut c], true).await;
    let release = b.pause_outbox_worker().await;
    let state = &b.node().state;
    let tip = if with_promotion {
        let change = state
            .group_operation_raw(Some(group), Operation::Write(EventBody::Promote(c.id)))
            .await
            .unwrap();
        hex::decode(change["event"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    } else {
        log(&b, group)
            .await
            .iter()
            .map(|wire| Event::decode(&hex::decode(wire).unwrap()).unwrap())
            .find(|event| matches!(event.body(), EventBody::Promote(peer) if *peer == a.id))
            .unwrap()
            .id()
    };
    let removal = Event::sign(
        &a_identity,
        *group.as_bytes(),
        &[tip],
        EventBody::Remove(c.id),
    )
    .unwrap();
    let undo = if rejoin {
        Event::sign(
            &a_identity,
            *group.as_bytes(),
            &[removal.id()],
            EventBody::Add {
                identity: c_identity.public_key(),
                replaces: None,
                label: "c".into(),
            },
        )
    } else {
        Event::sign(
            &b.node().state.identity,
            *group.as_bytes(),
            &[tip],
            EventBody::Demote(a.id),
        )
    }
    .unwrap();
    // Keep summaries and their catch-up answers out of the paused outbox.
    let intake = state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a.id,
                events: vec![URL_SAFE_NO_PAD.encode(removal.wire())],
            },
        )
        .await
        .unwrap();
    assert_eq!(intake["pass_on"], json!([c.id]));
    OwedRemoval {
        b,
        release,
        group,
        a: a.id,
        c: c.id,
        removal,
        undo,
        summary,
    }
}

/// Hold B's outbox while a second event undoes A's removal of C.
async fn queued_removal_undone(rejoin: bool) {
    use pathweft_core::group::EventBody;
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        removal,
        undo,
        summary: _,
    } = owed_removal(rejoin, false).await;
    let intake = |event: &Event| {
        b.node().state.group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a,
                events: vec![URL_SAFE_NO_PAD.encode(event.wire())],
            },
        )
    };
    b.node().state.retry_owed().await;
    let notices = || b.node().state.outbox.lock().unwrap().removal_notices();
    let queued = notices();
    assert_eq!(queued.len(), 1);
    let envelope = queued[0].packet.id;
    assert_eq!(queued[0].packet.destination, c);
    if !rejoin {
        // C stays out under a different removal. Checking membership alone would miss this.
        let other = Event::sign(
            &b.node().state.identity,
            *group.as_bytes(),
            removal.parents(),
            EventBody::Remove(c),
        )
        .unwrap();
        assert_eq!(intake(&other).await.unwrap()["pass_on"], json!([]));
        assert_eq!(notices()[0].packet.id, envelope);
    }
    intake(&undo).await.unwrap();
    assert_eq!(members(&b, group).await.0.contains(&c), rejoin);
    assert!(notices().is_empty());
    assert!(
        !b.node()
            .state
            .outbox
            .lock()
            .unwrap()
            .group_copy_live(envelope, outbox::now_ms().unwrap())
    );
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn queued_removal_is_cancelled_after_readmission() {
    queued_removal_undone(true).await;
}

#[tokio::test]
async fn queued_removal_is_cancelled_after_rejection() {
    queued_removal_undone(false).await;
}

fn assert_cancelled(state: &State, id: Uuid, c: NodeId) {
    assert_eq!(
        state
            .outbox
            .lock()
            .unwrap()
            .group_entry_for_receipt(id, c)
            .unwrap()
            .state,
        DeliveryState::Cancelled
    );
}

/// Save the readmission without running State's membership sweep. Only the
/// guard under test can cancel the already queued envelope.
async fn readmit_before_sweep(state: &State, group: NodeId, sender: NodeId, undo: &Event) -> Uuid {
    let notices = state.outbox.lock().unwrap().removal_notices();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0];
    assert!(state.removal_holds(notice).unwrap());
    state
        .groups
        .request(
            Arc::clone(&state.identity),
            Arc::clone(&state.contacts),
            Some(group),
            Operation::NetworkEvents {
                sender,
                events: vec![URL_SAFE_NO_PAD.encode(undo.wire())],
            },
            |_| false,
            |_, _| {},
        )
        .await
        .unwrap();
    assert!(!state.removal_holds(notice).unwrap());
    assert_eq!(
        state.outbox.lock().unwrap().removal_notices()[0].packet.id,
        notice.packet.id
    );
    notice.packet.id
}

#[tokio::test]
async fn stale_removal_is_cancelled_before_send() {
    stale_before_send(true).await
}

/// Review L1: C stays out through another removal, so only "this removal still holds" cancels.
#[tokio::test]
async fn rejected_removal_is_cancelled_before_send() {
    stale_before_send(false).await
}

async fn stale_before_send(rejoin: bool) {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        undo,
        ..
    } = owed_removal(rejoin, false).await;
    let state = &b.node().state;
    state.retry_owed().await;
    let id = readmit_before_sweep(state, group, a, &undo).await;
    state.process_outbox().await.unwrap();
    assert_cancelled(state, id, c);
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn stale_removal_is_cancelled_immediately_after_queueing() {
    stale_after_queueing(true).await
}

#[tokio::test]
async fn rejected_removal_is_cancelled_immediately_after_queueing() {
    stale_after_queueing(false).await
}

/// The sweep is skipped to stand in for one that ran before the envelope reached the outbox.
async fn stale_after_queueing(rejoin: bool) {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        undo,
        ..
    } = owed_removal(rejoin, false).await;
    let state = &b.node().state;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let retry =
        groupnet::REMOVAL_QUEUED.scope((arrived.clone(), resume.clone()), state.retry_owed());
    let change = async {
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .unwrap();
        let id = readmit_before_sweep(state, group, a, &undo).await;
        resume.notify_one();
        id
    };
    let ((), id) = tokio::join!(retry, change);
    assert_cancelled(state, id, c);
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn removal_has_its_own_batch_and_cancellation_preserves_the_other_copy() {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        removal,
        undo,
        summary: _,
    } = owed_removal(true, true).await;
    let state = &b.node().state;
    assert_eq!(owed_to(&b, group, c).await.len(), 2);
    state.retry_owed().await;
    let notices = state.outbox.lock().unwrap().removal_notices();
    assert_eq!(notices.len(), 1);
    let events = |entry: &outbox::Entry| {
        entry
            .group_events(&state.identity, state.contact(&c).unwrap())
            .unwrap()
            .1
    };
    assert_eq!(
        events(&notices[0]),
        [URL_SAFE_NO_PAD.encode(removal.wire())]
    );
    state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a,
                events: vec![URL_SAFE_NO_PAD.encode(undo.wire())],
            },
        )
        .await
        .unwrap();
    let waiting: Vec<_> = waiting_for(&b, c)
        .await
        .into_iter()
        .filter(|(_, kind)| kind == "group_log")
        .collect();
    assert_eq!(waiting.len(), 1);
    let id = waiting[0].0.parse().unwrap();
    let remaining = events(
        state
            .outbox
            .lock()
            .unwrap()
            .group_entry_for_receipt(id, c)
            .unwrap(),
    );
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        Event::decode(&URL_SAFE_NO_PAD.decode(&remaining[0]).unwrap())
            .unwrap()
            .id(),
        removal.parents()[0]
    );
    release.notify_one();
    b.stop().await;
}

/// What B owes C is queued and settled, then taken out of the outbox again: the tests below are
/// about the copy the answer or the publication queues.
async fn clear_owed_copy(state: &State) {
    state.retry_owed().await;
    let ids: Vec<Uuid> = state
        .outbox
        .lock()
        .unwrap()
        .removal_notices()
        .iter()
        .map(|entry| entry.packet.id)
        .collect();
    for id in ids {
        state.outbox.lock().unwrap().cancel_removal(id).unwrap();
    }
}

fn removal_notice_of(state: &State, to: NodeId, removal: &Event) -> Uuid {
    let wire = URL_SAFE_NO_PAD.encode(removal.wire());
    state
        .outbox
        .lock()
        .unwrap()
        .removal_notices()
        .iter()
        .find(|entry| {
            entry
                .group_events(&state.identity, state.contact(&to).unwrap())
                .unwrap()
                .1
                == [wire.clone()]
        })
        .unwrap_or_else(|| panic!("no removal notice for {wire}"))
        .packet
        .id
}

/// Waiting group copies for `to`, as (envelope, is a removal notice), in outbox order.
fn waiting_group_entries(state: &State, to: NodeId) -> Vec<(Uuid, bool)> {
    let notices: Vec<Uuid> = state
        .outbox
        .lock()
        .unwrap()
        .removal_notices()
        .iter()
        .map(|entry| entry.packet.id)
        .collect();
    state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["kind"] == "group_log"
                && row["recipient"] == json!(to)
                && ["queued", "in_flight", "unconfirmed"].contains(&row["state"].as_str().unwrap())
        })
        .map(|row| {
            let id: Uuid = row["message_id"].as_str().unwrap().parse().unwrap();
            (id, notices.contains(&id))
        })
        .collect()
}

/// The waiting group copies for `to` themselves, in outbox order.
fn waiting_group_copies(state: &State, to: NodeId) -> Vec<outbox::Entry> {
    let ids: Vec<Uuid> = waiting_group_entries(state, to)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let outbox = state.outbox.lock().unwrap();
    ids.into_iter()
        .map(|id| outbox.group_entry_for_receipt(id, to).unwrap().clone())
        .collect()
}

/// A summary that claims the peer holds only the create event, so an answer has history to send.
fn claims_only_create(group: NodeId) -> Payload {
    Payload::GroupHave {
        group_id: group,
        tips: vec![group],
        count: 1,
        digest: [9; 32],
        version_hint: 1,
        after: [0; 32],
    }
}

#[tokio::test]
async fn an_answer_removal_is_cancelled_when_the_removal_is_undone() {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        removal,
        undo,
        summary,
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    // Another copy for C, not a removal, waits in the same outbox.
    let other = URL_SAFE_NO_PAD.encode(hex::decode(&log(&b, group).await[0]).unwrap());
    let other = state
        .queue_group(
            c,
            Payload::GroupEvents {
                group_id: group,
                events: vec![other],
            },
        )
        .await
        .unwrap();
    state.answer_group(c, group, summary).await.unwrap();
    let id = removal_notice_of(state, c, &removal);
    let waiting = waiting_group_entries(state, c);
    assert!(
        waiting.iter().any(|(_, notice)| !notice),
        "the answer queued no history copy"
    );
    assert!(
        waiting.iter().any(|(_, notice)| *notice),
        "the answer queued no removal notice"
    );
    {
        let outbox = state.outbox.lock().unwrap();
        for (copy, notice) in waiting {
            let entry = outbox.group_entry_for_receipt(copy, c).unwrap();
            assert_eq!(
                entry.removal_answer, notice,
                "only a removal notice is a removal answer"
            );
        }
    }
    state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a,
                events: vec![URL_SAFE_NO_PAD.encode(undo.wire())],
            },
        )
        .await
        .unwrap();
    state.sweep_removal_notices();
    let now = outbox::now_ms().unwrap();
    {
        let outbox = state.outbox.lock().unwrap();
        assert!(
            !outbox.group_copy_live(id, now),
            "the stale answer removal still waits"
        );
        assert!(
            outbox.group_copy_live(other, now),
            "the other waiting copy for C was cancelled"
        );
    }
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn a_published_removal_is_cancelled_when_the_removal_is_undone() {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        removal,
        undo,
        summary: _,
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    let other = URL_SAFE_NO_PAD.encode(hex::decode(&log(&b, group).await[0]).unwrap());
    let other = state
        .queue_group(
            c,
            Payload::GroupEvents {
                group_id: group,
                events: vec![other],
            },
        )
        .await
        .unwrap();
    state
        .publish_group(json!({
            "recipients":[c],
            "removed":[c],
            "payload":Payload::GroupEvents {
                group_id: group,
                events: vec![URL_SAFE_NO_PAD.encode(removal.wire())],
            },
            "events":[hex::encode(removal.id())],
        }))
        .await;
    let id = removal_notice_of(state, c, &removal);
    state
        .group_operation_raw(
            Some(group),
            Operation::NetworkEvents {
                sender: a,
                events: vec![URL_SAFE_NO_PAD.encode(undo.wire())],
            },
        )
        .await
        .unwrap();
    state.sweep_removal_notices();
    let now = outbox::now_ms().unwrap();
    {
        let outbox = state.outbox.lock().unwrap();
        assert!(
            !outbox.group_copy_live(id, now),
            "the stale published removal still waits"
        );
        assert!(
            outbox.group_copy_live(other, now),
            "the other waiting copy for C was cancelled"
        );
    }
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn an_answer_removal_that_still_holds_is_not_cancelled() {
    let OwedRemoval {
        mut b,
        release,
        group,
        c,
        removal,
        summary,
        ..
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    state.answer_group(c, group, summary).await.unwrap();
    let id = removal_notice_of(state, c, &removal);
    state.sweep_removal_notices();
    {
        let outbox = state.outbox.lock().unwrap();
        assert!(
            outbox.group_copy_live(id, outbox::now_ms().unwrap()),
            "a removal that still holds was cancelled"
        );
    }
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn a_published_removal_that_still_holds_is_not_cancelled() {
    let OwedRemoval {
        mut b,
        release,
        group,
        c,
        removal,
        ..
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    state
        .publish_group(json!({
            "recipients":[c],
            "removed":[c],
            "payload":Payload::GroupEvents {
                group_id: group,
                events: vec![URL_SAFE_NO_PAD.encode(removal.wire())],
            },
            "events":[hex::encode(removal.id())],
        }))
        .await;
    let id = removal_notice_of(state, c, &removal);
    state.sweep_removal_notices();
    {
        let outbox = state.outbox.lock().unwrap();
        assert!(
            outbox.group_copy_live(id, outbox::now_ms().unwrap()),
            "a removal that still holds was cancelled"
        );
    }
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn an_answer_removal_is_cancelled_between_queueing_and_its_recheck() {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        undo,
        ..
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let answer = groupnet::REMOVAL_QUEUED.scope(
        (arrived.clone(), resume.clone()),
        state.answer_group(c, group, claims_only_create(group)),
    );
    let change = async {
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .unwrap();
        let id = readmit_before_sweep(state, group, a, &undo).await;
        resume.notify_one();
        id
    };
    let (answer, id) = tokio::join!(answer, change);
    answer.unwrap();
    // The recheck after queueing cancelled it; no sweep ran.
    assert_cancelled(state, id, c);
    let waiting = waiting_group_entries(state, c);
    assert!(
        waiting.iter().any(|(_, notice)| !notice),
        "the answer's history copy was lost"
    );
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn a_published_removal_is_cancelled_between_queueing_and_its_recheck() {
    let OwedRemoval {
        mut b,
        release,
        group,
        a,
        c,
        removal,
        undo,
        ..
    } = owed_removal(true, false).await;
    let state = &b.node().state;
    clear_owed_copy(state).await;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let publish = groupnet::REMOVAL_QUEUED.scope(
        (arrived.clone(), resume.clone()),
        state.publish_group(json!({
            "recipients":[c],
            "removed":[c],
            "payload":Payload::GroupEvents {
                group_id: group,
                events: vec![URL_SAFE_NO_PAD.encode(removal.wire())],
            },
            "events":[hex::encode(removal.id())],
        })),
    );
    let change = async {
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .unwrap();
        let id = readmit_before_sweep(state, group, a, &undo).await;
        resume.notify_one();
        id
    };
    let ((), id) = tokio::join!(publish, change);
    assert_cancelled(state, id, c);
    release.notify_one();
    b.stop().await;
}

#[tokio::test]
async fn a_removed_peer_far_behind_reaches_its_removal_on_the_next_page() {
    use pathweft_core::group::EventBody;
    let (mut a, mut b, mut c, group) = trio(false).await;
    nothing_owed(&b, group).await;
    let a_identity = Arc::clone(&a.node().state.identity);
    let summary = summary_of(&c, b.id, group).await;
    let (a_id, c_id) = (a.id, c.id);
    // C keeps running to take in the first page, but sends B no summary any more: B must not
    // answer on its own, or the final check could pass for the wrong reason. A's summaries are
    // answered and B's copies delivered before A stops, while C can still take them. Catch-up
    // is still running here, so it is not silenced.
    stop_after_settling(&b, &[&c], &mut [&mut a], false).await;
    let release = b.pause_outbox_worker().await;
    let state = &b.node().state;
    let received = || {
        b.node().status()["group_network"]["summaries_received"]
            .as_u64()
            .unwrap()
    };
    let received_before = received();
    // A chain of eleven events after A's promotion, then C's removal: more history than one
    // answer page holds, so the removal is last in order.
    let tip = log(&b, group)
        .await
        .iter()
        .map(|wire| Event::decode(&hex::decode(wire).unwrap()).unwrap())
        .find(|event| matches!(event.body(), EventBody::Promote(peer) if *peer == a_id))
        .unwrap()
        .id();
    let mut parent = tip;
    let mut events = Vec::new();
    for index in 0..11 {
        let event = Event::sign(
            &a_identity,
            *group.as_bytes(),
            &[parent],
            EventBody::Add {
                identity: Identity::generate().unwrap().public_key(),
                replaces: None,
                label: format!("extra{index}"),
            },
        )
        .unwrap();
        parent = event.id();
        events.push(URL_SAFE_NO_PAD.encode(event.wire()));
    }
    let removal = Event::sign(
        &a_identity,
        *group.as_bytes(),
        &[parent],
        EventBody::Remove(c_id),
    )
    .unwrap();
    events.push(URL_SAFE_NO_PAD.encode(removal.wire()));
    for batch in events.chunks(pathweft_core::MAX_GROUP_EVENTS) {
        state
            .group_operation_raw(
                Some(group),
                Operation::NetworkEvents {
                    sender: a_id,
                    events: batch.to_vec(),
                },
            )
            .await
            .unwrap();
    }
    clear_owed_copy(state).await;
    state
        .answer_group(c_id, group, summary.clone())
        .await
        .unwrap();
    let removal_wire = URL_SAFE_NO_PAD.encode(removal.wire());
    assert!(
        !state
            .outbox
            .lock()
            .unwrap()
            .removal_notices()
            .iter()
            .any(|entry| entry
                .group_events(&state.identity, state.contact(&c_id).unwrap())
                .unwrap()
                .1
                == [removal_wire.clone()]),
        "the removal fitted into the first page"
    );
    // The next summary carries the last event of this page as its cursor.
    let answer = state
        .group_operation_raw(
            Some(group),
            Operation::NetworkHave {
                sender: c_id,
                summary: summary.clone(),
                answer: true,
            },
        )
        .await
        .unwrap();
    let page: Vec<String> = serde_json::from_value(answer["events"].clone()).unwrap();
    // Four copies: three full batches and a short one. The removal would be the fifth.
    assert_eq!(page.len(), 11);
    // The first page's copies are delivered (or gone) before the next page can be queued.
    let copies = waiting_group_copies(state, c_id);
    assert_eq!(copies.len(), 4);
    let key = state.contact(&c_id).unwrap();
    let batches: Vec<(Envelope, Uuid, Vec<String>)> = copies
        .iter()
        .map(|entry| {
            let (_, events) = entry.group_events(&state.identity, key).unwrap();
            (entry.packet.clone(), entry.message_id(), events)
        })
        .collect();
    for entry in &copies {
        state
            .outbox
            .lock()
            .unwrap()
            .cancel(entry.message_id())
            .unwrap();
    }
    // C takes in the page as its peer would, so its own exchange keeps the last event as the
    // page cursor.
    for (packet, id, events) in batches {
        c.node()
            .state
            .receive_group_payload(
                b.id,
                &packet,
                id,
                Payload::GroupEvents {
                    group_id: group,
                    events,
                },
                None,
            )
            .await
            .unwrap();
    }
    // C's real cursor on its ORIGINAL summary: B must page by `after`, not by the summary's tip,
    // because that tip makes the whole first page look known.
    let next = c.node().state.with_cursor(b.id, group, summary.clone());
    let cursor = Event::decode(&URL_SAFE_NO_PAD.decode(page.last().unwrap()).unwrap())
        .unwrap()
        .id();
    assert_eq!(
        c.node().state.group_network.exchange_cursor(b.id, group),
        cursor,
        "C's page cursor is not the last event it took in"
    );
    let Payload::GroupHave { after, .. } = &next else {
        unreachable!()
    };
    assert_eq!(after, &cursor, "C's summary lost its cursor");
    // The contrast: the same stale summary without the cursor gives the first page again.
    let repeated = state
        .group_operation_raw(
            Some(group),
            Operation::NetworkHave {
                sender: c_id,
                summary: summary.clone(),
                answer: true,
            },
        )
        .await
        .unwrap();
    let repeated: Vec<String> = serde_json::from_value(repeated["events"].clone()).unwrap();
    assert_eq!(
        repeated, page,
        "the stale summary without its cursor repeats the first page"
    );
    c.stop().await;
    assert_eq!(
        received(),
        received_before,
        "C announced to B between the page and the final answer"
    );
    state.answer_group(c_id, group, next).await.unwrap();
    removal_notice_of(state, c_id, &removal);
    release.notify_one();
    b.stop().await;
}

async fn return_through_member(restart: bool) {
    use pathweft_core::group::EventBody;
    let (mut a, mut b, mut c, group) = trio(true).await;
    change(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_not_member(&c, group).await;
    drained(&b).await;
    let key = c.key;
    if restart {
        c.stop().await;
    } else {
        // No message readiness request should have to prompt the return.
        b.node()
            .state
            .group_network
            .suppress_catchup_announce_test(true);
    }
    // A knows C's public key from the group but has no pinned contact for C.
    assert!(a.node().state.contact(&c.id).is_none());
    a.node()
        .state
        .group_request(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: key,
                replaces: None,
                label: "c".into(),
            }),
        )
        .await
        .unwrap();
    wait_members(&b, group, &[&a, &b, &c]).await;
    if restart {
        b.stop().await;
        start(&mut b, &[&a, &c], true).await;
        start(&mut c, &[&b], true).await;
        speed_up(&[&a, &b, &c]);
    }
    wait_members(&c, group, &[&a, &b, &c]).await;
    assert!(members(&c, group).await.1);
    assert_eq!(
        request(&c, Request::GroupShow { group, start: 0 }).await["owner_added_back"],
        true
    );
    b.node()
        .state
        .group_network
        .suppress_catchup_announce_test(false);
    // A returning writer must finish the ordinary message-number check first.
    timeout(Duration::from_secs(30), async {
        while c
            .node()
            .state
            .groups
            .unchecked_rejoin(group, c.id)
            .is_some()
        {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("message numbers were never checked");
    send(&c, group, "back again").await;
    wait_message(&b, group, "back again").await;
    // A has no route to C. Start its next message catch-up while B holds the post.
    a.node().state.catchup_trigger_test(group);
    wait_message(&a, group, "back again").await;
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_return_reaches_the_removed_person_on_the_existing_link() {
    return_through_member(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_return_reaches_the_removed_person_after_the_member_restarts() {
    return_through_member(true).await;
}

/// A stale summary from C that waits at B is answered, and the copy that answer queues for C
/// is delivered, before C stops. The old order (stop C, then wait for B) left that copy in an
/// outbox that could never reach the stopped peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stale_summary_waiting_at_b_is_answered_and_drained_before_c_stops() {
    use pathweft_core::group::EventBody;
    let (mut a, mut b, mut c, group) = trio(false).await;
    nothing_owed(&b, group).await;
    for peer in [&a, &b, &c] {
        peer.node().state.quiet_catchup_for_test();
    }
    // A and C send nothing automatic; the stale summary is sent by hand below.
    a.node().state.group_network.hold_announces_test(true);
    c.node().state.group_network.hold_announces_test(true);
    // C's summary as it is now: it will not name the promotion B writes next.
    let stale = summary_of(&c, b.id, group).await;
    // B's normal copy of the promotion reaches C first, so B's outbox for C is empty.
    b.node()
        .state
        .group_operation_raw(Some(group), Operation::Write(EventBody::Promote(c.id)))
        .await
        .unwrap();
    timeout(Duration::from_secs(30), async {
        while !waiting_for(&b, c.id).await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B's normal copies never reached C");
    // B holds its answer, so C's stale summary waits there; a fresh answer record for C
    // makes the before/after check below mean something.
    b.node().state.group_network.hold_announces_test(true);
    b.node().state.group_network.forget_peer_group(c.id, group);
    let completed = b.node().state.group_network.completed_len(c.id, group);
    let answered = b.node().state.group_network.answered(c.id, group);
    c.node()
        .state
        .send_group_control(b.id, stale)
        .await
        .unwrap();
    timeout(Duration::from_secs(30), async {
        while !b.node().state.group_network.pending_summary(c.id, group) {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("C's stale summary never waited at B");
    // B's outbox waits, so the copy that the answer queues can be seen.
    let release = b.pause_outbox_worker().await;
    b.node().state.group_network.hold_announces_test(false);
    // The hold does not wake the exchange worker by itself.
    b.node().state.group_network.set_interval_ms(5);
    if timeout(Duration::from_secs(30), async {
        while waiting_for(&b, c.id).await.is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_err()
    {
        panic!(
            "B's answer to C queued no copy: pending {}, answered {}, completed {}, waiting {:?}",
            b.node().state.group_network.pending_summary(c.id, group),
            b.node().state.group_network.answered(c.id, group),
            b.node().state.group_network.completed_len(c.id, group),
            waiting_for(&b, c.id).await,
        );
    }
    release.notify_one();
    stop_after_settling(&b, &[], &mut [&mut c, &mut a], true).await;
    assert!(
        b.node().state.group_network.answered(c.id, group),
        "B never answered C's stale summary"
    );
    assert!(
        b.node().state.group_network.completed_len(c.id, group) > completed,
        "B's answer to C was not recorded: {} was {}",
        answered,
        completed
    );
    assert_eq!(
        waiting_for(&b, c.id).await,
        [],
        "a group copy waits for a stopped C"
    );
    b.stop().await;
}
