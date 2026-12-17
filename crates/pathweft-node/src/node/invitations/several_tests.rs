//! E-74: an admin has several invitations open in one group at once, one per person, at most
//! `MAX_GROUP_INVITATIONS` in a group and `MAX_INVITATIONS` on the node. Reported by the owner on
//! 17 December 2026: "cannot invite more people in group, until the first invited person accepts
//! it". The invitees here are the admin's contacts on plain links, so offers, decisions and the
//! admin's group copies go straight between the two nodes.
use super::*;
use crate::node::tests::invitation_test_support::*;
use std::collections::BTreeSet;

async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    start_with_transport(peer, contacts, false, false).await;
}

async fn owner(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{}: {:?}", peer.id, response.error);
    response.result.unwrap()
}

async fn create(admin: &Peer) -> NodeId {
    let created = owner(
        admin,
        Request::GroupCreate {
            name: "Several".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    serde_json::from_value(created["group"].clone()).unwrap()
}

async fn invite_for(admin: &Peer, group: NodeId, to: &Peer, lifetime_ms: Option<u64>) -> Response {
    admin
        .node()
        .request(Request::GroupInvite {
            group,
            contact: Some(to.id),
            card: None,
            label: String::new(),
            via: None,
            lifetime_ms,
        })
        .await
}

async fn invite(admin: &Peer, group: NodeId, to: &Peer) -> Uuid {
    let sent = invite_for(admin, group, to, None).await;
    assert!(sent.ok, "invite {}: {:?}", to.id, sent.error);
    serde_json::from_value(sent.result.unwrap()["offer"].clone()).unwrap()
}

/// Let the next exchange through at once and run one invitation pass on every peer.
async fn pass(peers: &[&Peer]) {
    for peer in peers {
        peer.node()
            .state
            .invitations
            .advance_pacing_for_test(SPACING);
    }
    for peer in peers {
        peer.node().state.invitation_pass().await;
    }
}

/// The phase of `offer` in `peer`'s invitation list.
async fn phase(peer: &Peer, group: NodeId, offer: Uuid) -> Option<String> {
    owner(peer, Request::GroupInvitations).await["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["group"] == json!(group) && row["offer"] == json!(offer))
        .map(|row| row["phase"].as_str().unwrap().to_owned())
}

/// Run passes on `peers` until `peer` holds `offer` in `wanted`.
async fn drive_to(peers: &[&Peer], peer: &Peer, group: NodeId, offer: Uuid, wanted: &str) {
    for _ in 0..80 {
        if phase(peer, group, offer).await.as_deref() == Some(wanted) {
            return;
        }
        pass(peers).await;
        sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "{} never held {offer} as {wanted}: {:?}",
        peer.id,
        phase(peer, group, offer).await
    );
}

async fn members(peer: &Peer, group: NodeId) -> BTreeSet<NodeId> {
    owner(peer, Request::GroupShow { group, start: 0 }).await["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| serde_json::from_value(row["member"].clone()).unwrap())
        .collect()
}

/// Run passes until every one of `peers` knows the group with exactly `expected` as members.
async fn wait_members(peers: &[&Peer], group: NodeId, expected: &[&Peer]) {
    let expected: BTreeSet<NodeId> = expected.iter().map(|peer| peer.id).collect();
    for _ in 0..1200 {
        let mut all = true;
        for peer in peers {
            if !peer.node().state.groups.knows_group(group)
                || members(peer, group).await != expected
            {
                all = false;
            }
        }
        if all {
            return;
        }
        pass(peers).await;
        sleep(Duration::from_millis(50)).await;
    }
    for peer in peers {
        eprintln!(
            "{}: knows {} members {:?}",
            peer.id,
            peer.node().state.groups.knows_group(group),
            peer.node()
                .state
                .groups
                .knows_group(group)
                .then(|| peer.node().status()["group_network"].clone())
        );
    }
    panic!("the members never converged");
}

/// The signed membership log as `peer` holds it.
async fn log(peer: &Peer, group: NodeId) -> Vec<Event> {
    let events: Vec<String> = serde_json::from_value(
        owner(peer, Request::GroupExport { group, start: 0 }).await["events"].clone(),
    )
    .unwrap();
    events
        .iter()
        .map(|wire| Event::decode(&hex::decode(wire).unwrap()).unwrap())
        .collect()
}

async fn send(peer: &Peer, group: NodeId, text: &str) {
    let sent = owner(
        peer,
        Request::GroupMessageSend {
            group,
            text: text.into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(sent["queued"], true, "{sent}");
}

async fn wait_message(peer: &Peer, group: NodeId, text: &str) {
    timeout(Duration::from_secs(90), async {
        loop {
            let held = owner(peer, Request::GroupMessages { group, start: 0 }).await;
            if held["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["text"] == text)
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {text}: {}", peer.id, peer.node().status()));
}

/// Accept `offer` at `peer` as its owner does, with the pacing step the tests use.
async fn accept(admin: &Peer, peer: &Peer, group: NodeId, offer: Uuid) -> Response {
    for node in [admin, peer] {
        node.node()
            .state
            .invitations
            .advance_pacing_for_test(SPACING);
    }
    peer.node()
        .request(Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: None,
        })
        .await
}

fn open_outbound(peer: &Peer) -> u64 {
    peer.node().status()["group_invitations"]["outbound"]
        .as_u64()
        .unwrap()
}

/// Three invitations open in one group; all three people accept at the same moment. Each add
/// cites the membership of the moment it was made, so the log takes them as three concurrent
/// branches; all three become members everywhere, a later change joins the branches, and a
/// message after each reaches every member.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_invitations_in_one_group_accepted_at_once_all_join_and_hear_later_messages() {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("a"),
        Peer::new("b"),
        Peer::new("c"),
        Peer::new("d"),
    );
    start(&mut a, &[&b, &c, &d]).await;
    for peer in [&mut b, &mut c, &mut d] {
        start(peer, &[&a]).await;
    }
    let group = create(&a).await;
    let created = log(&a, group).await[0].id();
    let offers = [
        invite(&a, group, &b).await,
        invite(&a, group, &c).await,
        invite(&a, group, &d).await,
    ];
    assert_eq!(open_outbound(&a), 3);
    let everyone = [&a, &b, &c, &d];
    for (peer, offer) in [&b, &c, &d].into_iter().zip(offers) {
        drive_to(&everyone, peer, group, offer, "ready").await;
    }
    let (first, second, third) = tokio::join!(
        accept(&a, &b, group, offers[0]),
        accept(&a, &c, group, offers[1]),
        accept(&a, &d, group, offers[2]),
    );
    for accepted in [first, second, third] {
        assert!(accepted.ok, "{:?}", accepted.error);
    }
    wait_members(&everyone, group, &everyone).await;
    for (peer, offer) in [&b, &c, &d].into_iter().zip(offers) {
        assert_eq!(phase(&a, group, offer).await.as_deref(), Some("published"));
        assert_eq!(phase(peer, group, offer).await.as_deref(), Some("joined"));
    }
    assert_eq!(open_outbound(&a), 0);
    // An accept sent again (its confirmation lost) is answered from the closed history of its
    // own offer, the group's first and a further one alike.
    for (peer, offer) in [(&b, offers[0]), (&d, offers[2])] {
        let state = &peer.node().state;
        let stage = state.invitations.matching(group, offer).unwrap();
        let body = stage.decision_body(state.identity.public_key()).unwrap();
        let decision = state.sign_invite(&stage, Kind::Accept, &body).unwrap();
        for node in [&a, peer] {
            node.node()
                .state
                .invitations
                .advance_pacing_for_test(SPACING);
        }
        let answer = state
            .exchange_invite(&stage, a.addr, decision)
            .await
            .unwrap();
        assert_eq!(answer[0].packet_kind, Kind::Published);
    }
    // The three adds were made against the same membership: three branches from the create.
    let events = log(&a, group).await;
    assert_eq!(events.len(), 4);
    for add in &events[1..] {
        assert_eq!(add.parents(), [created], "an add that cites another add");
    }
    send(&a, group, "welcome, all three").await;
    for peer in [&b, &c, &d] {
        wait_message(peer, group, "welcome, all three").await;
    }
    // A later change cites all three branches, and messages still reach everyone after it.
    owner(
        &a,
        Request::GroupPromote {
            group,
            member: c.id,
        },
    )
    .await;
    let promote = log(&a, group).await.pop().unwrap();
    assert_eq!(
        promote.parents().iter().copied().collect::<BTreeSet<_>>(),
        events[1..].iter().map(Event::id).collect::<BTreeSet<_>>()
    );
    send(&a, group, "after the promotion").await;
    for peer in [&b, &c, &d] {
        wait_message(peer, group, "after the promotion").await;
    }
    for peer in [&mut a, &mut b, &mut c, &mut d] {
        stop(peer).await;
    }
}

/// Four invitations in one group, each ending its own way and in another order than they were
/// sent: D accepts first, C declines, B accepts, E's expires. One person has one open invitation
/// at a time; after C declined, C can be invited again. The group's share is the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invitations_in_one_group_end_one_by_one_and_one_person_has_one_at_a_time() {
    let (mut a, mut b, mut c, mut d, e, f) = (
        Peer::new("a"),
        Peer::new("b"),
        Peer::new("c"),
        Peer::new("d"),
        Peer::new("e"),
        Peer::new("f"),
    );
    start(&mut a, &[&b, &c, &d, &e, &f]).await;
    for peer in [&mut b, &mut c, &mut d] {
        start(peer, &[&a]).await;
    }
    let group = create(&a).await;
    let to_b = invite(&a, group, &b).await;
    let to_c = invite(&a, group, &c).await;
    let to_d = invite(&a, group, &d).await;
    // E never starts: its invitation lives a few seconds and expires.
    let to_e = invite_for(&a, group, &e, Some(3_000)).await;
    assert!(to_e.ok, "{:?}", to_e.error);
    let to_e: Uuid = serde_json::from_value(to_e.result.unwrap()["offer"].clone()).unwrap();
    // One person, one open invitation; and the group's share is full.
    let twice = invite_for(&a, group, &b, None).await;
    assert_eq!(
        twice.error.as_deref(),
        Some("this person already has an outstanding invitation to the group")
    );
    let fifth = invite_for(&a, group, &f, None).await;
    assert!(
        fifth
            .error
            .as_deref()
            .is_some_and(|error| error.contains("open invitations")),
        "{:?}",
        fifth.error
    );
    assert_eq!(open_outbound(&a), MAX_GROUP_INVITATIONS as u64);

    let running = [&a, &b, &c, &d];
    drive_to(&running, &d, group, to_d, "ready").await;
    let accepted = accept(&a, &d, group, to_d).await;
    assert!(accepted.ok, "{:?}", accepted.error);
    wait_members(&[&a, &d], group, &[&a, &d]).await;

    drive_to(&running, &c, group, to_c, "ready").await;
    for node in [&a, &c] {
        node.node()
            .state
            .invitations
            .advance_pacing_for_test(SPACING);
    }
    owner(&c, Request::GroupInviteDecline { group, offer: to_c }).await;
    drive_to(&running, &a, group, to_c, "declined").await;
    assert_eq!(phase(&c, group, to_c).await.as_deref(), Some("declined"));
    // Closing D's and C's took their own files and left B's, the group's first, in place.
    let state = &a.node().state;
    assert!(state.stage_path(group).unwrap().exists());
    for offer in [to_c, to_d] {
        assert!(!state.further_stage_path(group, offer).unwrap().exists());
    }

    drive_to(&running, &b, group, to_b, "ready").await;
    let accepted = accept(&a, &b, group, to_b).await;
    assert!(accepted.ok, "{:?}", accepted.error);
    wait_members(&[&a, &b, &d], group, &[&a, &b, &d]).await;

    // E's invitation expires on its own; nothing else changed with it.
    timeout(Duration::from_secs(20), async {
        while phase(&a, group, to_e).await.as_deref() != Some("expired") {
            a.node().state.invitation_pass().await;
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("E's invitation never expired");
    for (offer, wanted) in [
        (to_b, "published"),
        (to_c, "declined"),
        (to_d, "published"),
        (to_e, "expired"),
    ] {
        assert_eq!(phase(&a, group, offer).await.as_deref(), Some(wanted));
    }
    assert_eq!(open_outbound(&a), 0);
    assert_eq!(members(&a, group).await.len(), 3);
    // C declined, so C may be invited again, and F now fits.
    let again = invite(&a, group, &c).await;
    assert_ne!(again, to_c);
    invite(&a, group, &f).await;
    assert_eq!(open_outbound(&a), 2);
    send(&a, group, "two of four").await;
    for peer in [&b, &d] {
        wait_message(peer, group, "two of four").await;
    }
    for peer in [&mut a, &mut b, &mut c, &mut d] {
        stop(peer).await;
    }
}

/// The node's eight pending invitations count every open one: four in each of two groups fill
/// them, and a third group cannot invite until one closes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_open_invitation_counts_toward_the_eight_of_the_node() {
    let mut a = Peer::new("a");
    let others: Vec<Peer> = (0..MAX_GROUP_INVITATIONS)
        .map(|index| Peer::new(["p0", "p1", "p2", "p3", "p4"][index]))
        .collect();
    start(&mut a, &others.iter().collect::<Vec<_>>()).await;
    let groups = [create(&a).await, create(&a).await, create(&a).await];
    let mut first = None;
    for group in &groups[..2] {
        for other in &others {
            let offer = invite(&a, *group, other).await;
            first.get_or_insert((*group, offer));
        }
    }
    assert_eq!(open_outbound(&a), MAX_INVITATIONS as u64);
    let shown = owner(
        &a,
        Request::GroupShow {
            group: groups[0],
            start: 0,
        },
    )
    .await;
    assert_eq!(
        shown["capacity"]["pending_invitations"],
        json!({"used": MAX_INVITATIONS, "limit": MAX_INVITATIONS})
    );
    assert_eq!(
        shown["invitations"].as_array().unwrap().len(),
        MAX_GROUP_INVITATIONS
    );
    let full = invite_for(&a, groups[2], &others[0], None).await;
    assert_eq!(
        full.error.as_deref(),
        Some("pending invitation limit reached")
    );
    // Forgetting a group closes every invitation it has open, and frees their places.
    let (group, offer) = first.unwrap();
    owner(&a, Request::GroupForget { group }).await;
    assert!(!a.node().state.groups.knows_group(group));
    assert_eq!(phase(&a, group, offer).await.as_deref(), Some("expired"));
    assert_eq!(
        open_outbound(&a),
        (MAX_INVITATIONS - MAX_GROUP_INVITATIONS) as u64
    );
    invite(&a, groups[2], &others[0]).await;
    stop(&mut a).await;
}

/// Fill `group` to `members` members with people who are no contacts, by the admin's own adds.
async fn fill(admin: &Peer, group: NodeId, members: usize) {
    let state = &admin.node().state;
    while state.groups.group_members(group).unwrap().len() < members {
        state
            .group_operation_raw(
                Some(group),
                Operation::Write(pathweft_core::group::EventBody::Add {
                    identity: Identity::generate().unwrap().public_key(),
                    replaces: None,
                    label: String::new(),
                }),
            )
            .await
            .unwrap();
    }
}

/// E-74 review M1: near the member cap, a later acceptance must not take the place of someone who
/// already joined. With 24 members, two offers made against the same membership each fit alone;
/// the resolver applies concurrent adds smallest event ID first, so the second add to be
/// published could take the last place and turn the first one's add into nothing. Whichever is
/// published first stays, and the other is answered stale, for both orders of the two IDs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn near_the_member_cap_a_later_acceptance_cannot_push_out_someone_who_joined() {
    let mut a = Peer::new("a");
    start(&mut a, &[]).await;
    let state = &a.node().state;
    for smaller_first in [false, true] {
        let group = create(&a).await;
        fill(&a, group, MAX_MEMBERS - 1).await;
        // Two offers staged on the same membership, as two invitations open together are.
        let mut offers = Vec::new();
        for _ in 0..2 {
            let recipient = Identity::generate().unwrap().public_key();
            let staged = state
                .group_operation_raw(
                    Some(group),
                    Operation::InviteStage {
                        recipient,
                        label: String::new(),
                    },
                )
                .await
                .unwrap();
            let wire = staged["signed_add"].as_str().unwrap().to_owned();
            offers.push((staged["add"].as_str().unwrap().to_owned(), recipient, wire));
        }
        // By add ID: published first is the smaller one, or the larger one.
        offers.sort_by(|x, y| x.0.cmp(&y.0));
        if !smaller_first {
            offers.reverse();
        }
        let publish = |(_, recipient, wire): &(String, PublicKey, String)| {
            state.group_operation_raw(
                Some(group),
                Operation::InvitePublish {
                    recipient: *recipient,
                    wire: wire.clone(),
                },
            )
        };
        let first = publish(&offers[0]).await.unwrap();
        assert!(first.get("event").is_some(), "{first}");
        let second = publish(&offers[1]).await.unwrap();
        assert_eq!(
            second["stale"], true,
            "smaller first {smaller_first}: {second}"
        );
        let members = state.groups.group_members(group).unwrap();
        assert_eq!(members.len(), MAX_MEMBERS);
        assert!(
            members.contains(&offers[0].1.node_id()),
            "the first to join stays"
        );
        assert!(!members.contains(&offers[1].1.node_id()));
        owner(&a, Request::GroupForget { group }).await;
    }
    stop(&mut a).await;
}

/// E-74 review M1: an offer is refused, in plain words, when the group's members and its open
/// offers would fill it if all were accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn members_and_open_offers_never_exceed_the_member_cap() {
    let (mut a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    let group = create(&a).await;
    fill(&a, group, MAX_MEMBERS - 1).await;
    invite(&a, group, &b).await;
    let full = invite_for(&a, group, &c, None).await;
    assert_eq!(
        full.error.as_deref(),
        Some(
            "the group's members and open invitations already fill its 25 places; invite the \
             next person once an invitation is declined or expires"
        )
    );
    stop(&mut a).await;
}

/// E-74 review L3: blocking someone closes the offers this node sent them, as expired, as deleting
/// the contact does: no exchange with a blocked peer can complete one, and each held one of its
/// group's places and one of the node's eight. Other people's offers stay; after an unblock the
/// person can be invited again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_someone_closes_the_offers_sent_to_them() {
    let (mut a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    let (one, two) = (create(&a).await, create(&a).await);
    let to_b = [invite(&a, one, &b).await, invite(&a, two, &b).await];
    let to_c = invite(&a, one, &c).await;
    assert_eq!(open_outbound(&a), 3);
    owner(&a, Request::ContactBlock { contact: b.id }).await;
    for (group, offer) in [(one, to_b[0]), (two, to_b[1])] {
        assert_eq!(phase(&a, group, offer).await.as_deref(), Some("expired"));
    }
    assert_eq!(phase(&a, one, to_c).await.as_deref(), Some("outbound"));
    assert_eq!(open_outbound(&a), 1);
    owner(&a, Request::ContactUnblock { contact: b.id }).await;
    let again = invite(&a, one, &b).await;
    assert!(!to_b.contains(&again));
    assert_eq!(open_outbound(&a), 2);
    stop(&mut a).await;
}

/// E-74 Android review L2: leaving a group closes the invitations this node sent for it, as
/// forgetting it does: an inviter who is no member can never publish their adds, and they would
/// hold the node's places for up to seven days.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_a_group_closes_the_invitations_sent_for_it() {
    let (mut a, c, d) = (Peer::new("a"), Peer::new("c"), Peer::new("d"));
    start(&mut a, &[&c, &d]).await;
    let group = create(&a).await;
    // Another admin, so that this node may leave.
    let other = Identity::generate().unwrap();
    let state = &a.node().state;
    for body in [
        pathweft_core::group::EventBody::Add {
            identity: other.public_key(),
            replaces: None,
            label: String::new(),
        },
        pathweft_core::group::EventBody::Promote(other.id()),
    ] {
        state
            .group_operation_raw(Some(group), Operation::Write(body))
            .await
            .unwrap();
    }
    let offers = [invite(&a, group, &c).await, invite(&a, group, &d).await];
    let pending = |a: &Peer| {
        a.node().status()["group_network"]["capacity"]["pending_invitations"]["used"].clone()
    };
    assert_eq!(pending(&a), 2);
    owner(&a, Request::GroupLeave { group }).await;
    for offer in offers {
        assert_eq!(phase(&a, group, offer).await.as_deref(), Some("expired"));
    }
    assert_eq!(open_outbound(&a), 0);
    assert_eq!(pending(&a), 0, "the node's eight have room again");
    stop(&mut a).await;
}

/// Several open invitations of one group survive a restart and still complete; a further one
/// whose stage never reached the disk is released, an unreadable one is kept and reported, and a
/// stray file of a further one the store does not list is removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_open_invitations_survive_a_restart_and_complete() {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("a"),
        Peer::new("b"),
        Peer::new("c"),
        Peer::new("d"),
    );
    start(&mut a, &[&b, &c, &d]).await;
    let group = create(&a).await;
    let offers = [
        invite(&a, group, &b).await,
        invite(&a, group, &c).await,
        invite(&a, group, &d).await,
    ];
    let state = Arc::clone(&a.node().state);
    // The first keeps the old file, the others have their own.
    assert!(state.stage_path(group).unwrap().exists());
    for offer in &offers[1..] {
        assert!(state.further_stage_path(group, *offer).unwrap().exists());
    }
    // A further reservation whose stage was never written, as after a crash between the two.
    let lost = Uuid::new_v4();
    state
        .groups
        .admission
        .reserve_invitation(group, lost, true, state.invite_now().unwrap())
        .unwrap();
    // A stray stage file the store does not list.
    let stray = state.further_stage_path(group, Uuid::new_v4()).unwrap();
    fs::copy(state.further_stage_path(group, offers[1]).unwrap(), &stray).unwrap();
    drop(state);
    stop(&mut a).await;
    start(&mut a, &[&b, &c, &d]).await;
    let state = Arc::clone(&a.node().state);
    assert!(!state.groups.admission.is_further_invitation(group, lost));
    assert!(!stray.exists(), "a stray further stage file was kept");
    assert_eq!(open_outbound(&a), 3);
    assert_eq!(
        a.node().status()["group_invitations"]["unreadable"],
        json!(0)
    );
    drop(state);

    for peer in [&mut b, &mut c, &mut d] {
        start(peer, &[&a]).await;
    }
    let everyone = [&a, &b, &c, &d];
    for (peer, offer) in [&b, &c, &d].into_iter().zip(offers) {
        drive_to(&everyone, peer, group, offer, "ready").await;
    }
    // Restart the admin once more with all three delivered and open, then let them accept.
    stop(&mut a).await;
    start(&mut a, &[&b, &c, &d]).await;
    for offer in offers {
        assert_eq!(phase(&a, group, offer).await.as_deref(), Some("delivered"));
    }
    for (peer, offer) in [&c, &d, &b]
        .into_iter()
        .zip([offers[1], offers[2], offers[0]])
    {
        let accepted = accept(&a, peer, group, offer).await;
        assert!(accepted.ok, "{:?}", accepted.error);
    }
    let everyone = [&a, &b, &c, &d];
    wait_members(&everyone, group, &everyone).await;

    // An unreadable further stage is kept and counted, and holds its place.
    let to_e = Peer::new("e");
    let to_f = Peer::new("f");
    stop(&mut a).await;
    start(&mut a, &[&b, &c, &d, &to_e, &to_f]).await;
    invite(&a, group, &to_e).await;
    let further = invite(&a, group, &to_f).await;
    let path = a.node().state.further_stage_path(group, further).unwrap();
    stop(&mut a).await;
    fs::write(&path, b"{").unwrap();
    start(&mut a, &[&b, &c, &d, &to_e, &to_f]).await;
    assert_eq!(
        a.node().status()["group_invitations"]["unreadable"],
        json!(1)
    );
    assert!(path.exists());
    assert!(
        a.node()
            .state
            .groups
            .admission
            .is_further_invitation(group, further)
    );
    for peer in [&mut a, &mut b, &mut c, &mut d] {
        stop(peer).await;
    }
}

/// A pending offer saved before E-74, in the old layout, still works after the update, and a
/// second one can be added beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_offer_in_the_old_layout_keeps_working_beside_a_new_one() {
    let (mut a, mut b, mut c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    start(&mut a, &[&b, &c]).await;
    let group = create(&a).await;
    let old = invite(&a, group, &b).await;
    let stage = a.node().state.stage_path(group).unwrap();
    let store = crate::groups::admission::store_path(&a.node().state.control_socket).unwrap();
    stop(&mut a).await;

    // The files are those of an older node, field for field.
    let saved: Value = serde_json::from_slice(&fs::read(&store).unwrap()).unwrap();
    let keys: BTreeSet<&str> = saved
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert!(
        keys.is_subset(&BTreeSet::from([
            "version",
            "owner",
            "reservations",
            "decisions",
            "invitation_clock_floor",
            "closed_invitations",
            "closed_cutoff_ms",
            "message_notes",
        ])),
        "{keys:?}"
    );
    assert_eq!(saved["version"], 2);
    assert_eq!(
        saved["reservations"],
        json!({group.to_string(): "pending_invitation"})
    );
    let file: Value = serde_json::from_slice(&fs::read(&stage).unwrap()).unwrap();
    assert_eq!(file["version"], 2);
    assert_eq!(file["reference"]["offer"], json!(old));
    let folder = stage.parent().unwrap();
    assert!(
        !fs::read_dir(folder).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".group-offer-")),
        "a further stage file for a single offer"
    );

    start(&mut a, &[&b, &c]).await;
    assert_eq!(phase(&a, group, old).await.as_deref(), Some("outbound"));
    let new = invite(&a, group, &c).await;
    for peer in [&mut b, &mut c] {
        start(peer, &[&a]).await;
    }
    let everyone = [&a, &b, &c];
    drive_to(&everyone, &b, group, old, "ready").await;
    drive_to(&everyone, &c, group, new, "ready").await;
    for (peer, offer) in [(&c, new), (&b, old)] {
        let accepted = accept(&a, peer, group, offer).await;
        assert!(accepted.ok, "{:?}", accepted.error);
    }
    wait_members(&everyone, group, &everyone).await;
    // Nothing is left open, and the store is back to the old layout.
    stop(&mut a).await;
    let saved: Value = serde_json::from_slice(&fs::read(&store).unwrap()).unwrap();
    assert!(saved.get("more_invitations").is_none(), "{saved}");
    assert!(!stage.exists());
    for peer in [&mut b, &mut c] {
        stop(peer).await;
    }
}

/// The conflict rows of `peer`'s `group show` (one page holds them all in these small groups).
async fn conflict_rows(peer: &Peer, group: NodeId) -> Vec<Value> {
    let shown = owner(peer, Request::GroupShow { group, start: 0 }).await;
    assert!(shown["next_start"].is_null(), "{shown}");
    shown["reports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["report"] == "conflict")
        .cloned()
        .collect()
}

/// Run passes on `peers` until `peer` lists `count` conflict rows.
async fn wait_conflicts(peers: &[&Peer], peer: &Peer, group: NodeId, count: usize) -> Vec<Value> {
    for _ in 0..400 {
        let rows = conflict_rows(peer, group).await;
        if rows.len() == count {
            return rows;
        }
        pass(peers).await;
        sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} never listed {count} conflict rows: {:?}",
        peer.id,
        conflict_rows(peer, group).await
    );
}

/// D-67 (E-74 review M2): three invitations accepted at the same moment give three adds of one
/// admin made from the same membership, which the resolver reports as the spec's `author_fork`.
/// Every member's `group show` lists the fork with `accepted_adds_only: true` on each of its rows;
/// the app keys on that and does not count the fork as a conflict. A change the admin makes while
/// a further invitation waits cites the same membership as that invitation's add, so the fork
/// then holds a role change: every row of it says `accepted_adds_only: false`, and it shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invitations_accepted_at_once_give_a_fork_of_accepted_adds_that_the_app_leaves_out() {
    let (mut a, mut b, mut c, mut d, mut e) = (
        Peer::new("a"),
        Peer::new("b"),
        Peer::new("c"),
        Peer::new("d"),
        Peer::new("e"),
    );
    start(&mut a, &[&b, &c, &d, &e]).await;
    for peer in [&mut b, &mut c, &mut d, &mut e] {
        start(peer, &[&a]).await;
    }
    let group = create(&a).await;
    let created = log(&a, group).await[0].id();
    let offers = [
        invite(&a, group, &b).await,
        invite(&a, group, &c).await,
        invite(&a, group, &d).await,
    ];
    let four = [&a, &b, &c, &d];
    for (peer, offer) in [&b, &c, &d].into_iter().zip(offers) {
        drive_to(&four, peer, group, offer, "ready").await;
    }
    let (first, second, third) = tokio::join!(
        accept(&a, &b, group, offers[0]),
        accept(&a, &c, group, offers[1]),
        accept(&a, &d, group, offers[2]),
    );
    for accepted in [first, second, third] {
        assert!(accepted.ok, "{:?}", accepted.error);
    }
    wait_members(&four, group, &four).await;
    let adds: BTreeSet<String> = log(&a, group).await[1..]
        .iter()
        .map(|add| hex::encode(add.id()))
        .collect();
    assert_eq!(adds.len(), 3);
    let listed = |rows: &[Value]| -> BTreeSet<String> {
        rows.iter()
            .map(|row| row["event"].as_str().unwrap().to_owned())
            .collect()
    };
    for peer in four {
        let rows = wait_conflicts(&four, peer, group, 3).await;
        assert_eq!(listed(&rows), adds, "{}", peer.id);
        for row in &rows {
            assert_eq!(row["kind"], "author_fork", "{}: {row}", peer.id);
            assert_eq!(row["member"], json!(a.id), "{}: {row}", peer.id);
            assert_eq!(row["accepted"], true, "{}: {row}", peer.id);
            assert_eq!(row["accepted_adds_only"], true, "{}: {row}", peer.id);
        }
    }

    // E's add is staged from the membership with the three; A promotes C before E accepts.
    let to_e = invite(&a, group, &e).await;
    owner(
        &a,
        Request::GroupPromote {
            group,
            member: c.id,
        },
    )
    .await;
    let promote = log(&a, group).await.pop().unwrap();
    let five = [&a, &b, &c, &d, &e];
    drive_to(&five, &e, group, to_e, "ready").await;
    let accepted = accept(&a, &e, group, to_e).await;
    assert!(accepted.ok, "{:?}", accepted.error);
    wait_members(&five, group, &five).await;
    let mut known = adds.clone();
    known.extend([hex::encode(created), hex::encode(promote.id())]);
    let events = log(&a, group).await;
    let new: Vec<&Event> = events
        .iter()
        .filter(|event| !known.contains(&hex::encode(event.id())))
        .collect();
    let [add_e] = new.as_slice() else {
        panic!("one new event, E's add: {new:?}");
    };
    assert_eq!(
        add_e.parents(),
        promote.parents(),
        "E's add and the promotion"
    );
    // A message citing the promotion brings it to E too.
    send(&a, group, "five of us").await;
    for peer in [&b, &c, &d, &e] {
        wait_message(peer, group, "five of us").await;
    }
    let mut forked = adds.clone();
    forked.extend([hex::encode(promote.id()), hex::encode(add_e.id())]);
    for peer in five {
        let rows = wait_conflicts(&five, peer, group, 5).await;
        assert_eq!(listed(&rows), forked, "{}", peer.id);
        for row in &rows {
            assert_eq!(row["kind"], "author_fork", "{}: {row}", peer.id);
            assert_eq!(row["member"], json!(a.id), "{}: {row}", peer.id);
            assert_eq!(row["accepted_adds_only"], false, "{}: {row}", peer.id);
        }
    }
    for peer in [&mut a, &mut b, &mut c, &mut d, &mut e] {
        stop(peer).await;
    }
}
