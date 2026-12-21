//! E-70 (D-65): a removal reaches the removed person. An admin removes a member who is not their
//! contact; a member who is the removed member's contact passes the admin's signed removal on to
//! them over their own channel, once. The removed member checks it with what it may still ask for
//! (the history up to its removal and nothing written later), applies it and no longer counts
//! itself a member. Before E-70 such a member was never told on a phone (D-32, D-33).
//!
//! The three nodes are as on phones: B created the group with A and C, who know each other only
//! through B; B made A an admin, and A removes C.
use super::group_member_actions::{log, members, role, speed_up, wait_members, waiting_for};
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

/// No group copy of `peer` waits for anybody any more.
async fn drained(peer: &Peer) {
    timeout(Duration::from_secs(60), async {
        loop {
            let listed = request(peer, Request::Outbox).await;
            if listed["entries"].as_array().unwrap().iter().all(|entry| {
                entry["kind"] != "group_log"
                    || !["queued", "in_flight", "unconfirmed"]
                        .contains(&entry["state"].as_str().unwrap())
            }) {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}'s group copies never arrived", peer.name));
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

struct OwedRemoval {
    b: Peer,
    release: Arc<Notify>,
    group: NodeId,
    a: NodeId,
    c: NodeId,
    removal: Event,
    undo: Event,
}

/// Leave a passed-on removal for the next explicit retry. Optionally keep
/// an earlier change owed to C in the same retry.
async fn owed_removal(rejoin: bool, with_promotion: bool) -> OwedRemoval {
    use pathweft_core::group::EventBody;
    let (mut a, b, mut c, group) = trio(rejoin).await;
    nothing_owed(&b, group).await;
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
        &a.node().state.identity,
        *group.as_bytes(),
        &[tip],
        EventBody::Remove(c.id),
    )
    .unwrap();
    let undo = if rejoin {
        Event::sign(
            &a.node().state.identity,
            *group.as_bytes(),
            &[removal.id()],
            EventBody::Add {
                identity: c.node().state.identity.public_key(),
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
    a.stop().await;
    c.stop().await;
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
    let waiting = waiting_for(&b, c).await;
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
