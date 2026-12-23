//! D-62 (E-66): leaving a group and removing a member as the others see it, what the person's own
//! chat can still read after leaving, what blocking a group member who is not a contact does, and
//! what deleting a contact does to what waits for them and to invitations with them. The Android
//! app says exactly what these tests show.
use super::group_messages::{group_of, messages, request, send, wait_message};
use super::*;
use std::collections::BTreeSet;

const CHANNEL: &str = "test.groups";

/// Catch-up runs over Protected Links whose authenticated peer key is the source (D-52).
async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    peer.start_direct_protected(contacts, false).await;
}

pub(super) fn speed_up(peers: &[&Peer]) {
    for peer in peers {
        peer.node().state.speed_up_catchup();
    }
    for from in peers {
        for to in peers {
            if from.id != to.id && from.node().state.contact(&to.id).is_some() {
                from.node().state.groupmsg.set_support_version(to.id, 2);
            }
        }
    }
}

/// A read of the group's chat as the person's own chat (`own_chat`) or as another app with the
/// same channel and the groups permission does it.
async fn read(peer: &Peer, operation: AppOperation, own_chat: bool) -> Response {
    let channel: AppChannel = CHANNEL.parse().unwrap();
    let node = peer.node();
    if own_chat {
        node.request_for_own_chat(channel, &[], true, operation)
            .await
    } else {
        node.request_for_app_grant(channel, &[], true, operation)
            .await
    }
}

/// The rows of the chat as the person's own chat shows them.
async fn chat(peer: &Peer, group: NodeId) -> Vec<Value> {
    let reply = read(
        peer,
        AppOperation::GroupMessages {
            group,
            start: 0,
            since: None,
        },
        true,
    )
    .await;
    assert!(reply.ok, "{}: {:?}", peer.name, reply.error);
    reply.result.unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone()
}

fn texts(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .filter_map(|row| row["text"].as_str().map(str::to_owned))
        .collect()
}

pub(super) async fn members(peer: &Peer, group: NodeId) -> (BTreeSet<NodeId>, bool) {
    let shown = request(peer, Request::GroupShow { group, start: 0 }).await;
    let ids = shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| serde_json::from_value(row["member"].clone()).unwrap())
        .collect();
    (ids, shown["owner_is_member"] == json!(true))
}

pub(super) async fn wait_members(peer: &Peer, group: NodeId, expected: &[&Peer]) {
    let expected: BTreeSet<NodeId> = expected.iter().map(|peer| peer.id).collect();
    timeout(Duration::from_secs(30), async {
        while members(peer, group).await.0 != expected {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw the members change", peer.name));
}

async fn wait_chat(peer: &Peer, group: NodeId, text: &str) {
    timeout(Duration::from_secs(30), async {
        while !texts(&chat(peer, group).await)
            .iter()
            .any(|seen| seen == text)
        {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}'s chat never showed {text}", peer.name));
}

/// The group's signed log as `peer` holds it.
pub(super) async fn log(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = request(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
}

/// What waits in `peer`'s outbox for `to`, as (message ID, kind), in the outbox's order.
pub(super) async fn waiting_for(peer: &Peer, to: NodeId) -> Vec<(String, String)> {
    let listed = request(peer, Request::Outbox).await;
    listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| {
            entry["recipient"] == json!(to)
                && ["queued", "in_flight", "unconfirmed"]
                    .contains(&entry["state"].as_str().unwrap())
        })
        .map(|entry| {
            (
                entry["message_id"].as_str().unwrap().to_owned(),
                entry["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn kinds(rows: &[(String, String)]) -> Vec<&str> {
    let mut kinds: Vec<&str> = rows.iter().map(|(_, kind)| kind.as_str()).collect();
    kinds.sort_unstable();
    kinds
}

/// No group copy of `peer` waits for anybody any more.
pub(super) async fn drained(peer: &Peer) {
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

/// Wait until `peer`'s exchange worker has nothing queued and no send in progress.
pub(super) async fn wait_worker_idle(peer: &Peer) {
    timeout(Duration::from_secs(30), async {
        while !peer.node().state.group_network.worker_idle_test() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}'s exchange worker never went idle", peer.name));
}

/// How many of `peer`'s group copies still wait for anybody.
async fn live_group_copies(peer: &Peer) -> usize {
    let listed = request(peer, Request::Outbox).await;
    listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| {
            entry["kind"] == "group_log"
                && ["queued", "in_flight", "unconfirmed"]
                    .contains(&entry["state"].as_str().unwrap())
        })
        .count()
}

/// Hold the summaries of every peer but `hub`, then wait until the exchange among them is
/// settled: every summary sent was processed, no exchange worker is in the middle of a send,
/// `hub` has nothing queued, and its group copies are delivered. Only then stop `stopping`,
/// and wait for `hub`'s worker to be idle, so a summary `hub` still had to answer cannot queue
/// a group copy for a peer that is gone. `others` are the peers still running afterwards;
/// together with `hub` and `stopping` they must be the whole exchange, because the summary
/// counters are per node. `quiet` first silences automatic catch-up and shortens the exchange
/// interval, for a test that is about neither catch-up nor pacing.
///
/// Group copies still waiting in the other peers' own outboxes are not waited for: only the
/// hub's copies must be gone. A send that failed after its frame went out, or a frame lost on
/// the way, leaves the two totals apart, so it can only cause a false timeout, never a false
/// pass.
pub(super) async fn stop_after_settling(
    hub: &Peer,
    others: &[&Peer],
    stopping: &mut [&mut Peer],
    quiet: bool,
) {
    for peer in others
        .iter()
        .copied()
        .chain(stopping.iter().map(|peer| &**peer))
    {
        peer.node().state.group_network.hold_announces_test(true);
    }
    if quiet {
        for peer in std::iter::once(hub)
            .chain(others.iter().copied())
            .chain(stopping.iter().map(|peer| &**peer))
        {
            peer.node().state.quiet_catchup_for_test();
            peer.node().state.group_network.set_interval_ms(5);
        }
    }
    // Every condition is checked together, after the outbox snapshot, and the summary counts
    // must be the same before and after it: while copies drain, B may still announce its own
    // summary, and a held peer may take in B's and queue an answer it will never send.
    //
    // Nothing can start after the last check: the other peers are held, so they send no
    // summary, and the check needs every sent summary processed with no worker mid-send, so
    // none is in flight. B is held only for the short moment of the stops, to keep its own
    // announcements from waking a peer's catch-up into asking again. That clears no summary B
    // still has to answer: at the last check B was idle and no peer summary was in flight, and
    // a held peer sends none afterwards.
    let counts = |stopping: &[&mut Peer]| {
        let mut nets = vec![&hub.node().state.group_network];
        nets.extend(others.iter().map(|peer| &peer.node().state.group_network));
        nets.extend(stopping.iter().map(|peer| &peer.node().state.group_network));
        let (sent, processed) = groupnet::Network::summary_counts(&nets);
        (sent, processed, groupnet::Network::summaries_settled(&nets))
    };
    let started = Instant::now();
    let mut last = (0u64, 0u64, false, 0usize);
    loop {
        let (sent, processed, settled) = counts(stopping);
        let idle = hub.node().state.group_network.exchanges_idle();
        last = (sent, processed, idle, last.3);
        if settled && idle {
            let copies = live_group_copies(hub).await;
            let (sent_after, processed_after, settled_after) = counts(stopping);
            let idle_after = hub.node().state.group_network.exchanges_idle();
            last = (sent_after, processed_after, idle_after, copies);
            if copies == 0
                && settled_after
                && idle_after
                && (sent_after, processed_after) == (sent, processed)
            {
                break;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the group exchange never settled within 30 s: summaries sent {}, processed {}, hub idle {}, waiting group copies {}",
            last.0,
            last.1,
            last.2,
            last.3
        );
        sleep(Duration::from_millis(10)).await;
    }
    hub.node().state.group_network.hold_announces_test(true);
    for peer in stopping.iter_mut() {
        peer.stop().await;
    }
    hub.node().state.group_network.hold_announces_test(false);
    wait_worker_idle(hub).await;
}

/// The rows of `peer`'s invitations for `group` in one direction, as (peer key, phase).
async fn invitations(peer: &Peer, group: NodeId, outbound: bool) -> Vec<(String, String)> {
    let rows = request(peer, Request::GroupInvitations).await;
    rows["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["group"] == json!(group) && row["outbound"] == outbound)
        .map(|row| {
            (
                row["peer"].as_str().unwrap().to_owned(),
                row["phase"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

async fn invite(peer: &Peer, group: NodeId, contact: &Peer) -> Response {
    peer.node()
        .request(Request::GroupInvite {
            group,
            contact: Some(contact.id),
            card: None,
            label: contact.name.clone(),
            via: None,
            lifetime_ms: None,
        })
        .await
}

/// The owner's own view of a group's history, row by author: a blocked author's message that
/// arrives is kept as a hidden stub with no text.
async fn wait_owner_row(peer: &Peer, group: NodeId, author: NodeId, kind: &str, count: usize) {
    timeout(Duration::from_secs(30), async {
        loop {
            let rows = messages(peer, group).await;
            let found = rows
                .iter()
                .filter(|row| row["author"] == json!(author) && row["kind"] == kind)
                .count();
            if found >= count {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never held {count} {kind} rows", peer.name));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_who_leaves_is_seen_leaving_and_still_reads_the_chat_here() {
    // Everybody is everybody's contact here, so that each change reaches each member directly.
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    send(&b, group, "hello from b").await;
    wait_message(&a, group, "hello from b").await;
    // C reads it later in its own chat, after its removal: it has to have it first.
    wait_message(&c, group, "hello from b").await;
    let own = chat(&b, group).await;
    assert_eq!(own[0]["can_retract"], json!(true), "{own:?}");

    // B leaves. A gets the signed leave and the member is gone there, with the reason "left".
    let left = request(&b, Request::GroupLeave { group }).await;
    assert!(left.is_object(), "{left}");
    wait_members(&a, group, &[&a, &c]).await;
    wait_members(&c, group, &[&a, &c]).await;
    let removed = a.events_named("member_removed");
    assert!(
        removed
            .iter()
            .any(|e| e["details"]["member"] == json!(b.id) && e["details"]["reason"] == "left"),
        "{removed:?}"
    );
    let (_, member) = members(&b, group).await;
    assert!(!member, "B is no member any more");

    // B's own chat still reads the history, and can retract nothing; another app reads nothing.
    let own = chat(&b, group).await;
    assert_eq!(texts(&own), vec!["hello from b".to_owned()]);
    assert_eq!(own[0]["can_retract"], json!(false), "{own:?}");
    let activity = read(&b, AppOperation::GroupActivity { group }, true).await;
    assert!(activity.ok, "{:?}", activity.error);
    assert_eq!(activity.result.unwrap()["last"]["text"], "hello from b");
    for operation in [
        AppOperation::GroupMessages {
            group,
            start: 0,
            since: None,
        },
        AppOperation::GroupActivity { group },
    ] {
        let other = read(&b, operation, false).await;
        assert_eq!(
            other.error.as_deref(),
            Some("group unavailable to this app"),
            "another app must not tell a left group from an unknown one"
        );
    }
    // Nothing can be written or retracted there any more, and nobody is counted as in reach.
    let write = read(
        &b,
        AppOperation::GroupSend {
            group,
            text: "after leaving".into(),
            lifetime_ms: None,
            hops: None,
        },
        true,
    )
    .await;
    assert!(!write.ok, "a left group took a message");
    let retract = read(
        &b,
        AppOperation::GroupRetract {
            group,
            target_msg_id: own[0]["message_id"].as_str().unwrap().into(),
            lifetime_ms: None,
            hops: None,
        },
        true,
    )
    .await;
    assert!(!retract.ok, "a left group took a retraction");
    let reach = b.node().request(Request::GroupReach { group }).await;
    assert_eq!(reach.error.as_deref(), Some("not a member of this group"));

    // What a member writes after B left goes to the members only, and B's chat never shows it.
    let after = send(&a, group, "after b left").await;
    wait_message(&c, group, "after b left").await;
    let sent = super::group_messages::outbox(&a, group).await;
    let record = sent["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["message_id"] == after)
        .unwrap()
        .clone();
    let copies: Vec<&Value> = record["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|copy| &copy["member"])
        .collect();
    assert_eq!(copies, vec![&json!(c.id)], "{record}");
    assert!(
        record["skipped"]
            .as_array()
            .is_none_or(|rows| rows.iter().all(|row| row["member"] != json!(b.id))),
        "{record}"
    );
    assert_eq!(
        texts(&chat(&b, group).await),
        vec!["hello from b".to_owned()]
    );

    // An admin removes C. A and C both see it; C's own chat still reads the history.
    request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&a, group, &[&a]).await;
    timeout(Duration::from_secs(30), async {
        while members(&c, group).await.1 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("C never saw that it was removed");
    assert_eq!(
        texts(&chat(&c, group).await),
        vec!["hello from b".to_owned(), "after b left".to_owned()]
    );

    // The only admin cannot leave: the group always keeps one. Forgetting is still possible.
    let alone = a.node().request(Request::GroupLeave { group }).await;
    assert!(!alone.ok, "the last admin left");
    let forgotten = a.node().request(Request::GroupForget { group }).await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    // Forgetting a left group ends the own chat's reads too.
    let forgotten = b.node().request(Request::GroupForget { group }).await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    let gone = read(
        &b,
        AppOperation::GroupMessages {
            group,
            start: 0,
            since: None,
        },
        true,
    )
    .await;
    assert_eq!(gone.error.as_deref(), Some("group unavailable to this app"));
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// A and C are in a group through B and are not each other's contacts, as on phones (there is no
/// group route on Android, so C's messages reach A only through B). A blocks C.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_member_who_is_not_a_contact_is_hidden_here_and_not_told() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&b]).await;
    let group = group_of(&b, &[&a, &c]).await;
    speed_up(&[&a, &b, &c]);
    let log_before = log(&c, group).await;

    // Before the block C's message reaches A through B.
    send(&c, group, "before the block").await;
    wait_message(&b, group, "before the block").await;
    a.stop().await;
    start(&mut a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_chat(&a, group, "before the block").await;

    // The block hides C's messages in A's chat, also the one already here. C stays a member.
    request(&a, Request::ContactBlock { contact: c.id }).await;
    assert!(texts(&chat(&a, group).await).is_empty());
    let activity = read(&a, AppOperation::GroupActivity { group }, true).await;
    assert!(activity.result.unwrap()["last"].is_null());
    assert!(members(&a, group).await.0.contains(&c.id));

    // A's own message: C is no contact, so A sends C no copy of its own; C gets it through B.
    let mine = send(&a, group, "from a while c is blocked").await;
    let rows = super::group_messages::outbox(&a, group).await;
    let record = rows["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["message_id"] == mine)
        .unwrap()
        .clone();
    assert!(
        record["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|copy| copy["member"] != json!(c.id)),
        "{record}"
    );
    assert!(
        record["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|skip| skip["member"] == json!(c.id)),
        "{record}"
    );
    wait_message(&b, group, "from a while c is blocked").await;
    c.stop().await;
    start(&mut c, &[&b]).await;
    speed_up(&[&b, &c]);
    wait_chat(&c, group, "from a while c is blocked").await;
    // C was not told: all C got from A is A's group message. C's group log is as before the
    // block, C still counts itself and A as members, and nothing from A is in C's inbox.
    assert_eq!(log(&c, group).await, log_before);
    let (seen, member) = members(&c, group).await;
    assert!(member && seen.contains(&a.id), "{seen:?}");
    let inbox = request(&c, Request::Inbox { channel: None }).await;
    assert!(
        inbox["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["source"] != json!(a.id)),
        "{inbox}"
    );

    // C writes while blocked: A keeps only a hidden stub with no text.
    send(&c, group, "while blocked").await;
    wait_message(&b, group, "while blocked").await;
    a.stop().await;
    start(&mut a, &[&b]).await;
    speed_up(&[&a, &b]);
    wait_owner_row(&a, group, c.id, "hidden", 1).await;
    assert!(
        texts(&chat(&a, group).await)
            .iter()
            .all(|text| text != "while blocked" && text != "before the block")
    );

    // Unblocked: the earlier message shows again, the one from the time of the block does not.
    request(&a, Request::ContactUnblock { contact: c.id }).await;
    let shown = texts(&chat(&a, group).await);
    assert!(shown.contains(&"before the block".to_owned()), "{shown:?}");
    assert!(!shown.contains(&"while blocked".to_owned()), "{shown:?}");
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// D-62 item 4 (E-66): deleting a contact cancels everything that waits for them, of every kind
/// (here B's own text, an app's message and the update about B's mailbox), and nothing else: the
/// group's membership copy for them and another contact's entries stay. Their deposit label on B's
/// own mailbox stays while they are a contact, because taking it back would queue an update that
/// tells them; the app's second pass, after the node started without them, revokes it at once when
/// the relay answers. Nothing is queued for them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_contact_cancels_what_waits_for_them_and_revokes_their_mailbox_label() {
    let (mut relay, mut a, mut b, mut c) = (
        Peer::new("R"),
        Peer::new("A"),
        Peer::new("B"),
        Peer::new("C"),
    );
    let relay_addr = relay.addr;
    start_peer_config(&mut relay, |cfg| cfg.mailbox = Some(relay_mailbox_config())).await;
    // A group of B with A and C, both B's contacts. Then A and C go away, so that what B queues
    // for them waits.
    a.start_direct(&[&b], false).await;
    c.start_direct(&[&b], false).await;
    b.start_direct(&[&a, &c], false).await;
    let group = group_of(&b, &[&a, &c]).await;
    // Their logs can agree before B has the receipts for its copies: wait for those too.
    timeout(Duration::from_secs(30), async {
        while !waiting_for(&b, a.id).await.is_empty() || !waiting_for(&b, c.id).await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B's copies of the group never reached A and C");
    // Nothing A or C already announced may still wait at B when they stop: B would answer it
    // into an outbox that can never deliver, and the exact rows compared below would grow.
    // This test is about the outbox, not catch-up or pacing.
    stop_after_settling(&b, &[], &mut [&mut a, &mut c], true).await;
    let invite = request(
        &relay,
        Request::MailboxInviteNew {
            max_labels: Some(8),
            ttl_ms: None,
            no_expiry: false,
            max_wait_ms: None,
            address: Some(relay_addr),
            note: None,
        },
    )
    .await;
    let label = Uuid::new_v4();
    request(
        &b,
        Request::MailboxRedeem {
            card: invite["card"].as_str().unwrap().to_owned(),
            labels: vec![label],
            contact_labels: vec![crate::ContactLabel {
                contact: a.id,
                label,
            }],
            identity: None,
        },
    )
    .await;
    let own = queue_text(b.node(), a.id).await;
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    let app = b
        .node()
        .request_for_app_grant(
            channel,
            &[a.id],
            false,
            AppOperation::Queue {
                to: a.id,
                message: "from an app".into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
    assert!(app.ok, "{:?}", app.error);
    let app = app.result.unwrap()["message_id"].clone();
    // A change of the group (C becomes an admin): its copies wait for A and C.
    request(
        &b,
        Request::GroupPromote {
            group,
            member: c.id,
        },
    )
    .await;
    queue_text(b.node(), c.id).await;
    // Everything waits once the update about B's mailbox that B owes A waits too.
    let before = timeout(Duration::from_secs(30), async {
        loop {
            let rows = waiting_for(&b, a.id).await;
            if kinds(&rows) == ["contact_mailbox", "group_log", "message", "message"] {
                break rows;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("B's entries for A never waited: {}", b.node().status()));
    let for_c = waiting_for(&b, c.id).await;
    assert_eq!(kinds(&for_c), ["group_log", "message"], "{for_c:?}");

    let forgotten = request(&b, Request::ContactForget { contact: a.id }).await;
    assert_eq!(
        forgotten,
        json!({"contact": a.id, "cancelled_messages": 3, "closed_invitations": 0})
    );
    let after = waiting_for(&b, a.id).await;
    assert_eq!(kinds(&after), ["group_log"], "{before:?} {after:?}");
    assert!(before.contains(&after[0]), "the group's own copy stays");
    assert_eq!(
        waiting_for(&b, c.id).await,
        for_c,
        "C's entries are untouched"
    );
    let listed = request(&b, Request::Outbox).await;
    for id in [json!(own), app] {
        let entry = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["message_id"] == id)
            .unwrap()
            .clone();
        assert_eq!(entry["state"], "cancelled", "{entry}");
    }
    // A is still pinned, so the label stays and nothing new is owed to A.
    let map = contact_label_map(b.node()).await;
    let labels = map["contact_labels"].as_array().unwrap();
    assert!(
        labels.len() == 1
            && labels[0]["contact"] == json!(a.id)
            && labels[0]["label"] == json!(label),
        "{map}"
    );
    assert_eq!(map["pending_removals"], json!([]), "{map}");

    // Started without A, as the app starts it: the second pass revokes A's label.
    b.stop().await;
    b.start_direct(&[&c], false).await;
    let again = request(&b, Request::ContactForget { contact: a.id }).await;
    assert_eq!(again["cancelled_messages"], 0, "{again}");
    assert_eq!(again["closed_invitations"], 0, "{again}");
    assert_eq!(again["mailbox_label"], json!(label), "{again}");
    assert_eq!(again["mailbox_label_removed"], true, "{again}");
    let map = contact_label_map(b.node()).await;
    assert_eq!(map["contact_labels"], json!([]), "{map}");
    assert_eq!(map["pending_removals"], json!([]), "{map}");
    // A whole pass of the outbox worker after that: nothing new waits for A.
    let release = b.pause_outbox_worker().await;
    release.notify_one();
    let release = b.pause_outbox_worker().await;
    let rest = waiting_for(&b, a.id).await;
    release.notify_one();
    assert_eq!(rest, after);
    let third = request(&b, Request::ContactForget { contact: a.id }).await;
    assert_eq!(
        third,
        json!({"contact": a.id, "cancelled_messages": 0, "closed_invitations": 0})
    );
    let own_id = b
        .node()
        .request(Request::ContactForget { contact: b.id })
        .await;
    assert!(!own_id.ok);
    for peer in [&mut relay, &mut b] {
        peer.stop().await;
    }
}

/// E-66 review (M1): deleting a contact closes the open invitations to them, as expired, and from
/// them, as declined. One to them can never be sent any more and held a place for an invitation
/// for up to its lifetime; one from them can never finish. Neither is said to them:
/// a closed invitation is never asked about again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_contact_closes_the_invitations_to_and_from_them() {
    use super::invitation_test_support::start;
    let (mut a, mut b, d) = (Peer::new("a"), Peer::new("b"), Peer::new("d"));
    // Routes that name the contact, so that an invitation goes straight between the two nodes.
    start(&mut a, &[&b], false).await;
    start(&mut b, &[&a, &d], false).await;
    let group = group_of(&b, &[]).await;
    // A invites B to A's own group, and B holds the offer, ready to accept.
    let theirs = group_of(&a, &[]).await;
    let sent = invite(&a, theirs, &b).await;
    assert!(sent.ok, "{:?}", sent.error);
    let offer: Uuid = serde_json::from_value(sent.result.unwrap()["offer"].clone()).unwrap();
    let a_key = a.key.to_string();
    timeout(Duration::from_secs(30), async {
        while invitations(&b, theirs, false).await != [(a_key.clone(), "ready".to_owned())] {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("A's invitation never got ready at B"));
    // A goes away. B accepts meanwhile, so its signed accept waits to be sent to A.
    a.stop().await;
    request(
        &b,
        Request::GroupInviteAccept {
            group: theirs,
            offer,
            add_event_id: None,
        },
    )
    .await;
    assert_eq!(
        invitations(&b, theirs, false).await,
        [(a_key.clone(), "accepted".to_owned())]
    );
    // B invites A: it waits, and holds one of the group's places (E-74: one per person).
    let waits = invite(&b, group, &a).await;
    assert!(waits.ok, "{:?}", waits.error);
    assert_eq!(
        invitations(&b, group, true).await,
        [(a_key.clone(), "outbound".to_owned())]
    );
    let twice = invite(&b, group, &a).await;
    assert!(!twice.ok, "a second open invitation to one person");

    let forgotten = request(&b, Request::ContactForget { contact: a.id }).await;
    assert_eq!(forgotten["closed_invitations"], 2, "{forgotten}");
    assert_eq!(
        invitations(&b, group, true).await,
        [(a_key.clone(), "expired".to_owned())]
    );
    assert_eq!(
        invitations(&b, theirs, false).await,
        [(a_key.clone(), "declined".to_owned())]
    );
    // The place is free again, and a second delete finds nothing more.
    let next = invite(&b, group, &d).await;
    assert!(next.ok, "{:?}", next.error);
    let again = request(&b, Request::ContactForget { contact: a.id }).await;
    assert_eq!(again["closed_invitations"], 0, "{again}");
    // A is not told, also after B's invitation worker ran with A back: the accept B had signed is
    // never sent, and A still holds its invitation as one that reached B.
    start(&mut a, &[&b], false).await;
    // Exchanges with one peer are paced (10 s apart, D-36); B's try while A was away would make
    // this pass send nothing, whatever the closed invitation still held.
    b.node()
        .state
        .invitations
        .advance_pacing_for_test(Duration::from_secs(60));
    b.node().state.invitation_pass().await;
    assert_eq!(
        invitations(&b, theirs, false).await,
        [(a_key.clone(), "declined".to_owned())]
    );
    assert_eq!(
        invitations(&a, theirs, true).await,
        [(b.key.to_string(), "delivered".to_owned())]
    );
    for peer in [&mut a, &mut b] {
        peer.stop().await;
    }
}

// D-62 (E-66): an admin removing a member who is not their contact, as the removed member sees it,
// is in `group_removal_notice.rs`: since E-70 (D-65) a member who is their contact passes it on.

/// E-66 review: an admin removes a contact they blocked. Publishing and the retries of owed copies
/// skip a blocked contact, so C gets no copy of its removal while blocked and still counts itself a
/// member. The Remove question says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_contact_who_is_removed_is_not_told_while_blocked() {
    let (mut a, mut c) = (Peer::new("a"), Peer::new("c"));
    start(&mut a, &[&c]).await;
    start(&mut c, &[&a]).await;
    let group = group_of(&a, &[&c]).await;
    timeout(Duration::from_secs(30), async {
        while !waiting_for(&a, c.id).await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("A's copies never reached C");
    request(&a, Request::ContactBlock { contact: c.id }).await;
    request(
        &a,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&a, group, &[&a]).await;
    // The owed copies are tried again and the outbox makes a whole pass: nothing goes to C.
    a.node().state.retry_owed().await;
    let release = a.pause_outbox_worker().await;
    release.notify_one();
    let release = a.pause_outbox_worker().await;
    let waiting = waiting_for(&a, c.id).await;
    release.notify_one();
    assert_eq!(waiting, []);
    assert!(members(&c, group).await.1, "C was told");
    for peer in [&mut a, &mut c] {
        peer.stop().await;
    }
}

/// E-66: an invitation this node sent for a group cannot be completed once the group is forgotten,
/// and it used to refuse the forget until it expired, also after leaving.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forgetting_a_group_closes_the_invitation_this_node_sent_for_it() {
    let (mut a, mut b, d) = (Peer::new("a"), Peer::new("b"), Peer::new("d"));
    start(&mut a, &[&b, &d]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    // D never runs, so the invitation waits.
    let invited = a
        .node()
        .request(Request::GroupInvite {
            group,
            contact: Some(d.id),
            card: None,
            label: "D".into(),
            via: None,
            lifetime_ms: None,
        })
        .await;
    assert!(invited.ok, "{:?}", invited.error);
    let open = |rows: &Value| {
        rows["invitations"].as_array().unwrap().iter().any(|row| {
            row["group"] == json!(group) && row["outbound"] == true && row["phase"] == "outbound"
        })
    };
    assert!(open(&request(&a, Request::GroupInvitations).await));
    // A leaves (with B an admin too), then forgets the group: the invitation closes with it.
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    request(&a, Request::GroupLeave { group }).await;
    let forgotten = a.node().request(Request::GroupForget { group }).await;
    assert!(forgotten.ok, "{:?}", forgotten.error);
    assert!(!open(&request(&a, Request::GroupInvitations).await));
    for peer in [&mut a, &mut b] {
        peer.stop().await;
    }
}

pub(super) async fn role(peer: &Peer, group: NodeId, member: NodeId) -> Option<String> {
    let shown = request(peer, Request::GroupShow { group, start: 0 }).await;
    shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == json!(member))
        .and_then(|row| row["role"].as_str().map(str::to_owned))
}

/// D-62 (E-66), "Make admin": before it only the admin can remove anybody and the only admin cannot
/// leave; after it the new admin sees it and can remove a member, and the former only admin can
/// leave. The last admin then cannot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_made_an_admin_can_remove_and_lets_the_only_admin_leave() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a, &c]).await;
    start(&mut c, &[&a, &b]).await;
    let group = group_of(&a, &[&b, &c]).await;
    assert!(!a.node().request(Request::GroupLeave { group }).await.ok);
    let early = b
        .node()
        .request(Request::GroupRemove {
            group,
            member: c.id,
        })
        .await;
    assert!(!early.ok, "a member who is not an admin removed somebody");
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    assert_eq!(role(&a, group, b.id).await.as_deref(), Some("admin"));
    timeout(Duration::from_secs(30), async {
        while role(&b, group, b.id).await.as_deref() != Some("admin") {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B never saw that it is an admin");
    let changed = b.events_named("role_changed");
    assert!(
        changed
            .iter()
            .any(|e| e["details"]["member"] == json!(b.id) && e["details"]["to"] == "admin"),
        "{changed:?}"
    );
    request(
        &b,
        Request::GroupRemove {
            group,
            member: c.id,
        },
    )
    .await;
    wait_members(&a, group, &[&a, &b]).await;
    request(&a, Request::GroupLeave { group }).await;
    wait_members(&b, group, &[&b]).await;
    assert!(!b.node().request(Request::GroupLeave { group }).await.ok);
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}
