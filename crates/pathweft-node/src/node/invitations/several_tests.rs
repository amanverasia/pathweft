//! E-74: an admin has several invitations open in one group at once, one per person, at most
//! `MAX_GROUP_INVITATIONS` in a group and `MAX_INVITATIONS` on the node. Reported by the owner on
//! 17 December 2026: "cannot invite more people in group, until the first invited person accepts
//! it". The invitees here are the admin's contacts over nearby adapter links, so offers, decisions
//! and the admin's group copies go straight between the two nodes.
use super::*;
use crate::node::tests::invitation_test_support::*;
use crate::protected::{LinkContext, OutboundHandle, Queued};
use pathweft_core::link::LinkBinding;
use std::collections::BTreeSet;

async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    let live: Vec<&Peer> = contacts
        .iter()
        .copied()
        .filter(|other| running(other))
        .collect();
    start_adapter(peer, contacts, false).await;
    for other in &live {
        connect_adapters(peer, other).await;
    }
    if !live.is_empty() {
        peer.wait_bound(live.len()).await;
    }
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

/// E-143 (a): a probe answer lost on the link must not silence this side for the rest of the
/// link. A repeated probe from the pinned contact is answered again after a small gap (and not
/// faster than that gap).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_contact_probe_is_answered_again_after_a_small_gap() {
    let mut a = Peer::new("probe-a");
    let mut b = Peer::new("probe-b");
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[], false).await;
    let state = &a.node().state;
    let slot = "127.0.0.1:47301";
    let (tx, mut rx) = mpsc::channel(8);
    let context = LinkContext::new(LinkBinding::for_test(71));
    let handle = OutboundHandle::new(
        state.links.next_link_id(),
        None,
        tx,
        Duration::from_secs(2),
        context,
    );
    state
        .links
        .bind_adapter(slot.into(), handle.clone())
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let pump_seen = seen.clone();
    let pump = tokio::spawn(async move {
        while let Some(Queued::Frame { bytes, ack }) = rx.recv().await {
            let _ = ack.send(Ok(()));
            pump_seen.lock().unwrap().push(bytes);
        }
    });
    let probe = || {
        let mut frame = b"PGC1 ".to_vec();
        frame.extend(
            handle
                .context()
                .binding()
                .contact_probe(&b.node().state.identity, a.key, false)
                .unwrap(),
        );
        frame
    };
    state
        .dispatch_adapter_frame(&probe(), &handle)
        .await
        .unwrap();
    let after_first = seen.lock().unwrap().len();
    assert_eq!(after_first, 1, "the first probe gets one answer");
    // A second probe right away is not answered (small minimum gap on the link).
    state
        .dispatch_adapter_frame(&probe(), &handle)
        .await
        .unwrap();
    assert_eq!(
        seen.lock().unwrap().len(),
        after_first,
        "a probe inside the minimum gap gets no answer"
    );
    sleep(Duration::from_millis(700)).await;
    state
        .dispatch_adapter_frame(&probe(), &handle)
        .await
        .unwrap();
    assert_eq!(
        seen.lock().unwrap().len(),
        after_first + 1,
        "the repeated probe gets another answer once the gap has passed"
    );
    pump.abort();
    state.links.unbind_adapter(slot, handle.id());
    stop(&mut a).await;
    stop(&mut b).await;
}

/// E-143 (a): contact checks on one link repeat after 1, 2, 4, 8 and then 10 seconds, and a
/// fresh link starts due at once.
#[tokio::test(start_paused = true)]
async fn contact_checks_grow_one_two_four_eight_then_ten_seconds_on_a_link() {
    let peer = Identity::generate().unwrap().id();
    let link = LinkContext::new(LinkBinding::for_test(75));
    assert!(link.contact_check_due(peer));
    assert!(!link.contact_check_due(peer));
    for gap_ms in [1000_u64, 2000, 4000, 8000, 10_000, 10_000] {
        tokio::time::advance(Duration::from_millis(gap_ms - 1)).await;
        assert!(!link.contact_check_due(peer), "due before {gap_ms} ms");
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(link.contact_check_due(peer), "not due at {gap_ms} ms");
    }
    let fresh = LinkContext::new(LinkBinding::for_test(76));
    assert!(fresh.contact_check_due(peer), "a new link is due at once");
}

/// E-143 (a): an invitation waits only about a second for the first repeat check on its link,
/// not for the ten-second worker tick plus the ten-second check spacing. The first probe is
/// lost; its early repeat at about one second confirms the contact and the invitation becomes
/// ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_first_contact_probe_is_repeated_early_and_the_invitation_becomes_ready() {
    let mut a = Peer::new("greet-a");
    let mut b = Peer::new("greet-b");
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[&a], false).await;
    let group = create(&a).await;
    let offer = invite(&a, group, &b).await;
    let a_state = a.node().state.clone();
    let b_state = b.node().state.clone();
    let bind = |state: &Arc<State>, slot: &str, seed: u8| {
        let (tx, rx) = mpsc::channel(16);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(seed)),
        );
        state
            .links
            .bind_adapter(slot.to_owned(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let (a_handle, mut a_rx) = bind(&a_state, "127.0.0.1:47401", 41);
    let (b_handle, mut b_rx) = bind(&b_state, "127.0.0.1:47402", 41);
    let drop_first = Arc::new(AtomicBool::new(true));
    let probe_times = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let pump_a = {
        let b_state = b_state.clone();
        let b_handle = b_handle.clone();
        let drop_first = drop_first.clone();
        let probe_times = probe_times.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = a_rx.recv().await {
                let _ = ack.send(Ok(()));
                if bytes.starts_with(b"PGC1 ") {
                    probe_times.lock().unwrap().push(Instant::now());
                    if drop_first.swap(false, Ordering::Relaxed) {
                        continue;
                    }
                }
                let _ = b_state.dispatch_adapter_frame(&bytes, &b_handle).await;
            }
        })
    };
    let pump_b = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = b_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = a_state.dispatch_adapter_frame(&bytes, &a_handle).await;
            }
        })
    };
    let greet = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        tokio::spawn(async move {
            a_state.greet_group_contacts(&a_handle).await;
        })
    };
    let started = Instant::now();
    let mut ready_at = None;
    while started.elapsed() < Duration::from_secs(3) {
        if phase(&b, group, offer).await.as_deref() == Some("ready") {
            ready_at = Some(started.elapsed());
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let times = probe_times.lock().unwrap().clone();
    assert!(
        times.len() >= 2,
        "the first probe was lost and no early repeat was sent: {times:?}"
    );
    let repeat_gap = times[1].duration_since(times[0]);
    assert!(
        repeat_gap >= Duration::from_millis(700) && repeat_gap <= Duration::from_millis(2_200),
        "the first repeat came after {repeat_gap:?}, not about one second"
    );
    let ready_at = ready_at.unwrap_or_else(|| panic!("invitation never became ready: {times:?}"));
    assert!(ready_at < Duration::from_secs(3), "ready took {ready_at:?}");
    greet.abort();
    pump_a.abort();
    pump_b.abort();
    a_state
        .links
        .unbind_adapter("127.0.0.1:47401", a_handle.id());
    b_state
        .links
        .unbind_adapter("127.0.0.1:47402", b_handle.id());
    stop(&mut a).await;
    stop(&mut b).await;
}

/// Run one invitation over a manual adapter link and drop the first frame matching `drop`.
/// Returns how long the invitation took to become ready at the invited side.
async fn ready_with_one_dropped_frame(label: &str, drop: fn(&[u8], bool) -> bool) -> Duration {
    let mut a = Peer::new(&format!("{label}-a"));
    let mut b = Peer::new(&format!("{label}-b"));
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[&a], false).await;
    let a_state = a.node().state.clone();
    let b_state = b.node().state.clone();
    let bind = |state: &Arc<State>, slot: &str, seed: u8| {
        let (tx, rx) = mpsc::channel(64);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(seed)),
        );
        state
            .links
            .bind_adapter(slot.to_owned(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let slot_a = "127.0.0.1:47501";
    let slot_b = "127.0.0.1:47502";
    let (a_handle, mut a_rx) = bind(&a_state, slot_a, 51);
    let (b_handle, mut b_rx) = bind(&b_state, slot_b, 51);
    a_handle.context().confirm_contact(b.key).unwrap();
    b_handle.context().confirm_contact(a.key).unwrap();
    let dropped = Arc::new(AtomicBool::new(false));
    let pump_a = {
        let b_state = b_state.clone();
        let b_handle = b_handle.clone();
        let dropped = dropped.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = a_rx.recv().await {
                let _ = ack.send(Ok(()));
                if !dropped.load(Ordering::Relaxed) && drop(&bytes, true) {
                    dropped.store(true, Ordering::Relaxed);
                    continue;
                }
                let _ = b_state.dispatch_adapter_frame(&bytes, &b_handle).await;
            }
        })
    };
    let pump_b = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        let dropped = dropped.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = b_rx.recv().await {
                let _ = ack.send(Ok(()));
                if !dropped.load(Ordering::Relaxed) && drop(&bytes, false) {
                    dropped.store(true, Ordering::Relaxed);
                    continue;
                }
                let _ = a_state.dispatch_adapter_frame(&bytes, &a_handle).await;
            }
        })
    };
    let group = create(&a).await;
    let offer = invite(&a, group, &b).await;
    let started = Instant::now();
    let mut ready = None;
    while started.elapsed() < Duration::from_secs(5) {
        if phase(&b, group, offer).await.as_deref() == Some("ready") {
            ready = Some(started.elapsed());
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let result = ready.unwrap_or_else(|| panic!("{label}: invitation never became ready"));
    pump_a.abort();
    pump_b.abort();
    a_state.links.unbind_adapter(slot_a, a_handle.id());
    b_state.links.unbind_adapter(slot_b, b_handle.id());
    stop(&mut a).await;
    stop(&mut b).await;
    result
}

/// E-143 (a) goal: from link-up and an open invitation, drop one frame of the exchange. The
/// invitation becomes ready within five seconds for every single frame, including probes.
async fn ready_after_link_up_with_one_dropped_frame(
    label: &str,
    drop: fn(&[u8], bool) -> bool,
) -> Duration {
    let mut a = Peer::new(&format!("{label}-a"));
    let mut b = Peer::new(&format!("{label}-b"));
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[&a], false).await;
    let a_state = a.node().state.clone();
    let b_state = b.node().state.clone();
    let bind = |state: &Arc<State>, slot: &str, seed: u8| {
        let (tx, rx) = mpsc::channel(64);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(seed)),
        );
        state
            .links
            .bind_adapter(slot.to_owned(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let slot_a = "127.0.0.1:47801";
    let slot_b = "127.0.0.1:47802";
    let (a_handle, mut a_rx) = bind(&a_state, slot_a, 81);
    let (b_handle, mut b_rx) = bind(&b_state, slot_b, 81);
    let dropped = Arc::new(AtomicBool::new(false));
    let pump_a = {
        let b_state = b_state.clone();
        let b_handle = b_handle.clone();
        let dropped = dropped.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = a_rx.recv().await {
                let _ = ack.send(Ok(()));
                if !dropped.load(Ordering::Relaxed) && drop(&bytes, true) {
                    dropped.store(true, Ordering::Relaxed);
                    continue;
                }
                let _ = b_state.dispatch_adapter_frame(&bytes, &b_handle).await;
            }
        })
    };
    let pump_b = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        let dropped = dropped.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = b_rx.recv().await {
                let _ = ack.send(Ok(()));
                if !dropped.load(Ordering::Relaxed) && drop(&bytes, false) {
                    dropped.store(true, Ordering::Relaxed);
                    continue;
                }
                let _ = a_state.dispatch_adapter_frame(&bytes, &a_handle).await;
            }
        })
    };
    let greet_a = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        tokio::spawn(async move {
            a_state.greet_group_contacts(&a_handle).await;
        })
    };
    let greet_b = {
        let b_state = b_state.clone();
        let b_handle = b_handle.clone();
        tokio::spawn(async move {
            b_state.greet_group_contacts(&b_handle).await;
        })
    };
    let group = create(&a).await;
    let offer = invite(&a, group, &b).await;
    let started = Instant::now();
    let mut ready = None;
    while started.elapsed() < Duration::from_secs(6) {
        if phase(&b, group, offer).await.as_deref() == Some("ready") {
            ready = Some(started.elapsed());
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let result = ready.unwrap_or_else(|| panic!("{label}: invitation never became ready"));
    greet_a.abort();
    greet_b.abort();
    pump_a.abort();
    pump_b.abort();
    a_state.links.unbind_adapter(slot_a, a_handle.id());
    b_state.links.unbind_adapter(slot_b, b_handle.id());
    stop(&mut a).await;
    stop(&mut b).await;
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_single_frame_of_an_invitation_exchange_lost_once_is_ready_within_five_seconds() {
    type DropCheck = fn(&[u8], bool) -> bool;
    let cases: [(&str, DropCheck); 6] = [
        ("probe-request", |bytes, from_a| {
            from_a && bytes.starts_with(b"PGC1 ")
        }),
        ("probe-answer", |bytes, from_a| {
            !from_a && bytes.starts_with(b"PGC1 ")
        }),
        ("offer", |bytes, from_a| {
            from_a
                && bytes.starts_with(ADAPTER_PREFIX)
                && bytes.get(ADAPTER_PREFIX.len()) == Some(&0)
        }),
        ("offer-answer", |bytes, from_a| {
            !from_a
                && bytes.starts_with(ADAPTER_PREFIX)
                && bytes.get(ADAPTER_PREFIX.len()) == Some(&1)
        }),
        ("fetch", |bytes, from_a| {
            !from_a
                && bytes.starts_with(ADAPTER_PREFIX)
                && bytes.get(ADAPTER_PREFIX.len()) == Some(&0)
        }),
        ("page-answer", |bytes, from_a| {
            from_a
                && bytes.starts_with(ADAPTER_PREFIX)
                && bytes.get(ADAPTER_PREFIX.len()) == Some(&1)
        }),
    ];
    let mut times = Vec::new();
    for (label, drop) in cases {
        let took = ready_after_link_up_with_one_dropped_frame(label, drop).await;
        println!("E-143 goal lost {label}: ready in {took:?}");
        assert!(
            took < Duration::from_secs(5),
            "lost {label}: ready took {took:?}"
        );
        times.push((label, took));
    }
    assert_eq!(times.len(), 6);
}

/// E-143 (a) goal: replace the adapter link in the middle of collecting; after the new link,
/// the invitation becomes ready within five seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replacing_the_link_in_the_middle_is_ready_within_five_seconds_on_the_new_link() {
    let mut a = Peer::new("replace-a");
    let mut b = Peer::new("replace-b");
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[&a], false).await;
    let a_state = a.node().state.clone();
    let b_state = b.node().state.clone();
    let bind = |state: &Arc<State>, slot: &str, seed: u8| {
        let (tx, rx) = mpsc::channel(64);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(seed)),
        );
        state
            .links
            .bind_adapter(slot.to_owned(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let slot_a = "127.0.0.1:47901";
    let slot_b = "127.0.0.1:47902";
    let (old_a, mut old_a_rx) = bind(&a_state, slot_a, 91);
    let (old_b, mut old_b_rx) = bind(&b_state, slot_b, 91);
    let old_pump_a = {
        let b_state = b_state.clone();
        let old_b = old_b.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = old_a_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = b_state.dispatch_adapter_frame(&bytes, &old_b).await;
            }
        })
    };
    let old_pump_b = {
        let a_state = a_state.clone();
        let old_a = old_a.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = old_b_rx.recv().await {
                let _ = ack.send(Ok(()));
                // Hold the old link as collecting: every Fetch request is lost there.
                if bytes.starts_with(ADAPTER_PREFIX) && bytes.get(ADAPTER_PREFIX.len()) == Some(&0)
                {
                    continue;
                }
                let _ = a_state.dispatch_adapter_frame(&bytes, &old_a).await;
            }
        })
    };
    let old_greet_a = {
        let a_state = a_state.clone();
        let old_a = old_a.clone();
        tokio::spawn(async move {
            a_state.greet_group_contacts(&old_a).await;
        })
    };
    let old_greet_b = {
        let b_state = b_state.clone();
        let old_b = old_b.clone();
        tokio::spawn(async move {
            b_state.greet_group_contacts(&old_b).await;
        })
    };
    let group = create(&a).await;
    let offer = invite(&a, group, &b).await;
    let collecting = Instant::now();
    while collecting.elapsed() < Duration::from_secs(6) {
        if phase(&b, group, offer).await.as_deref() == Some("collecting") {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        phase(&b, group, offer).await.as_deref(),
        Some("collecting"),
        "the old link never delivered the offer"
    );
    old_greet_a.abort();
    old_greet_b.abort();
    old_pump_a.abort();
    old_pump_b.abort();
    a_state.links.unbind_adapter(slot_a, old_a.id());
    b_state.links.unbind_adapter(slot_b, old_b.id());

    // A new link with a new binding replaces it.
    let (new_a, mut new_a_rx) = bind(&a_state, slot_a, 92);
    let (new_b, mut new_b_rx) = bind(&b_state, slot_b, 92);
    let new_pump_a = {
        let b_state = b_state.clone();
        let new_b = new_b.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = new_a_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = b_state.dispatch_adapter_frame(&bytes, &new_b).await;
            }
        })
    };
    let new_pump_b = {
        let a_state = a_state.clone();
        let new_a = new_a.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = new_b_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = a_state.dispatch_adapter_frame(&bytes, &new_a).await;
            }
        })
    };
    let new_greet_a = {
        let a_state = a_state.clone();
        let new_a = new_a.clone();
        tokio::spawn(async move {
            a_state.greet_group_contacts(&new_a).await;
        })
    };
    let new_greet_b = {
        let b_state = b_state.clone();
        let new_b = new_b.clone();
        tokio::spawn(async move {
            b_state.greet_group_contacts(&new_b).await;
        })
    };
    let started = Instant::now();
    let mut ready = None;
    while started.elapsed() < Duration::from_secs(6) {
        if phase(&b, group, offer).await.as_deref() == Some("ready") {
            ready = Some(started.elapsed());
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    let took = ready.unwrap_or_else(|| panic!("the invitation never became ready on the new link"));
    println!("E-143 replacement: ready in {took:?} after the new link");
    assert!(took < Duration::from_secs(5), "new link took {took:?}");
    new_greet_a.abort();
    new_greet_b.abort();
    new_pump_a.abort();
    new_pump_b.abort();
    a_state.links.unbind_adapter(slot_a, new_a.id());
    b_state.links.unbind_adapter(slot_b, new_b.id());
    stop(&mut a).await;
    stop(&mut b).await;
}

/// E-143 (a): a lost offer or a lost page is tried again early with a growing gap, not after a
/// ten-second timeout plus ten-second pacing plus the worker tick.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_offer_and_lost_page_are_retried_early() {
    let offer_took = ready_with_one_dropped_frame("lost-offer", |bytes, from_a| {
        from_a && bytes.starts_with(ADAPTER_PREFIX) && bytes.get(ADAPTER_PREFIX.len()) == Some(&0)
    })
    .await;
    assert!(
        offer_took < Duration::from_secs(4),
        "lost offer took {offer_took:?}"
    );
    let page_took = ready_with_one_dropped_frame("lost-page", |bytes, from_a| {
        from_a && bytes.starts_with(ADAPTER_PREFIX) && bytes.get(ADAPTER_PREFIX.len()) == Some(&1)
    })
    .await;
    assert!(
        page_took < Duration::from_secs(4),
        "lost page took {page_took:?}"
    );
}

/// E-143 (a): one side confirmed the contact on the link (its probe answer was lost) and the
/// other did not. A valid LinkProof on exactly this link binding, from the pinned contact,
/// confirms the contact on this link and the invitation proceeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_proof_confirms_a_pinned_contact_on_this_link_when_the_other_side_has_it() {
    let mut a = Peer::new("proof-a");
    let mut b = Peer::new("proof-b");
    start_adapter(&mut a, &[&b], false).await;
    start_adapter(&mut b, &[&a], false).await;
    let a_state = a.node().state.clone();
    let b_state = b.node().state.clone();
    let bind = |state: &Arc<State>, slot: &str, seed: u8| {
        let (tx, rx) = mpsc::channel(64);
        let handle = OutboundHandle::new(
            state.links.next_link_id(),
            None,
            tx,
            IO_TIMEOUT,
            LinkContext::new(LinkBinding::for_test(seed)),
        );
        state
            .links
            .bind_adapter(slot.to_owned(), handle.clone())
            .unwrap();
        (handle, rx)
    };
    let slot_a = "127.0.0.1:47601";
    let slot_b = "127.0.0.1:47602";
    let (a_handle, mut a_rx) = bind(&a_state, slot_a, 61);
    let (b_handle, mut b_rx) = bind(&b_state, slot_b, 61);
    // Only A has confirmed B, as after B's probe answer was lost.
    a_handle.context().confirm_contact(b.key).unwrap();
    assert_eq!(b_handle.context().direct_contact(), None);
    let pump_a = {
        let b_state = b_state.clone();
        let b_handle = b_handle.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = a_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = b_state.dispatch_adapter_frame(&bytes, &b_handle).await;
            }
        })
    };
    let pump_b = {
        let a_state = a_state.clone();
        let a_handle = a_handle.clone();
        tokio::spawn(async move {
            while let Some(Queued::Frame { bytes, ack }) = b_rx.recv().await {
                let _ = ack.send(Ok(()));
                let _ = a_state.dispatch_adapter_frame(&bytes, &a_handle).await;
            }
        })
    };
    let group = create(&a).await;
    let offer = invite(&a, group, &b).await;
    let started = Instant::now();
    let mut ready = false;
    while started.elapsed() < Duration::from_secs(3) {
        if phase(&b, group, offer).await.as_deref() == Some("ready") {
            ready = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(
        ready,
        "the LinkProof did not confirm the contact on the link"
    );
    assert_eq!(b_handle.context().direct_contact(), Some(a.key));
    pump_a.abort();
    pump_b.abort();
    a_state.links.unbind_adapter(slot_a, a_handle.id());
    b_state.links.unbind_adapter(slot_b, b_handle.id());
    stop(&mut a).await;
    stop(&mut b).await;
}

/// E-143 (a): a route through other people must not stop the search for a direct adapter link
/// while an invitation to that person is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_invitation_still_probes_a_direct_adapter_with_a_route_through_others() {
    let mut a = Peer::new("route-a");
    let b = Peer::new("route-b");
    start_adapter(&mut a, &[&b], false).await;
    let state = a.node().state.clone();
    let slot = "127.0.0.1:47701";
    let (tx, mut rx) = mpsc::channel(8);
    let handle = OutboundHandle::new(
        state.links.next_link_id(),
        None,
        tx,
        IO_TIMEOUT,
        LinkContext::new(LinkBinding::for_test(71)),
    );
    state
        .links
        .bind_adapter(slot.into(), handle.clone())
        .unwrap();
    let (link, _) = state
        .register_adapter_discovery_link(slot, DiscoveryLinkKind::Ble, None, handle.id())
        .unwrap();
    handle.context().set_discovery_link(link);
    state
        .router
        .lock()
        .unwrap()
        .set_route(
            b.id,
            RouteHop {
                via: b.addr,
                expected_peer: None,
                adapter_id: None,
            },
        )
        .unwrap();
    let group = create(&a).await;
    let _offer = invite(&a, group, &b).await;
    let seen = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let pump_seen = seen.clone();
    let pump = tokio::spawn(async move {
        while let Some(Queued::Frame { bytes, ack }) = rx.recv().await {
            let _ = ack.send(Ok(()));
            pump_seen.lock().unwrap().push(bytes);
        }
    });
    state.seek_group_adapter(b.id).await;
    let probes = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame.starts_with(b"PGC1 "))
        .count();
    assert_eq!(
        probes, 1,
        "the direct adapter was not probed while a route existed"
    );
    pump.abort();
    state.links.unbind_adapter(slot, handle.id());
    stop(&mut a).await;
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
