//! Group-only exchange over Protected Links (E-7 part 2c, step 3). Real nodes, real links.

use super::*;
use crate::protected::LinkContext;
use pathweft_core::link::LinkBinding;
use pathweft_core::{ScopedGroup, ScopedGroupKind};

/// Start `peer` with Protected Links on, the given pinned contacts and no routes.
async fn start(peer: &mut Peer, contacts: &[&Peer], protected: bool) {
    start_with_sessions(peer, contacts, protected, false).await;
}

pub(super) async fn start_with_sessions(
    peer: &mut Peer,
    contacts: &[&Peer],
    protected: bool,
    forward_secrecy: bool,
) {
    let config = Config {
        name: peer.name.clone(),
        identity: peer.dir.0.join("identity.json"),
        control_socket: peer.dir.0.join("control.sock"),
        listen: peer.addr,
        relay: false,
        contacts: contacts.iter().map(|p| p.key).collect(),
        routes: Vec::new(),
        links: Vec::new(),
        discovery: false,
        powered: true,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds: None,
        forward_secrecy,
        strict_contacts: Vec::new(),
        protected_links: protected,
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

async fn ask(peer: &Peer, request: Request) -> Response {
    peer.node().request(request).await
}

pub(super) async fn ok(peer: &Peer, request: Request) -> Value {
    let response = ask(peer, request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

pub(super) async fn log(peer: &Peer, group: NodeId) -> Vec<String> {
    let value = ok(peer, Request::GroupExport { group, start: 0 }).await;
    serde_json::from_value(value["events"].clone()).unwrap()
}

async fn ingest(peer: &Peer, from: &Peer, group: NodeId, events: &[String]) {
    for event in events {
        ok(
            peer,
            Request::GroupIngest {
                group,
                contact: from.id,
                events: vec![event.clone()],
            },
        )
        .await;
    }
}

pub(super) async fn route(peer: &Peer, other: &Peer, group: NodeId) -> Response {
    ask(
        peer,
        Request::GroupRoute {
            group,
            peer: other.id,
            via: other.addr,
        },
    )
    .await
}

/// A route that points at a closed port: it opts `peer` in to receive from `other` for `group`
/// (D-32) without any real traffic.
async fn route_nowhere(peer: &Peer, other: &Peer, group: NodeId) {
    let routed = ask(
        peer,
        Request::GroupRoute {
            group,
            peer: other.id,
            via: "127.0.0.1:9".parse().unwrap(),
        },
    )
    .await;
    assert!(routed.ok, "{:?}", routed.error);
}

pub(super) async fn wait_for(what: &str, peer: &Peer, mut done: impl FnMut() -> bool) {
    timeout(Duration::from_secs(25), async {
        while !done() {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never saw {what}: {}", peer.name, peer.node().status()));
}

pub(super) fn dropped(peer: &Peer, reason: &str) -> u64 {
    peer.node().status()["group_network"]["dropped"][reason]
        .as_u64()
        .unwrap_or(0)
}

/// A is the admin and pins B and C. B and C pin only A, so they are group-only to each other.
/// A's log has four events (create, add B, add C, promote B). B holds all four. C holds the first
/// three, so C is behind by one event that only B can supply.
pub(super) struct Trio {
    pub(super) a: Peer,
    pub(super) b: Peer,
    pub(super) c: Peer,
    pub(super) group: NodeId,
    pub(super) all: Vec<String>,
}

pub(super) async fn trio(protected: bool) -> Trio {
    let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    start(&mut b, &[&a], protected).await;
    start(&mut c, &[&a], protected).await;
    start(&mut a, &[&b, &c], protected).await;
    let created = ok(
        &a,
        Request::GroupCreate {
            name: "Scoped".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    for member in [&b, &c] {
        ok(
            &a,
            Request::GroupAdd {
                group,
                contact: member.id,
                label: String::new(),
            },
        )
        .await;
    }
    ok(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    let all = log(&a, group).await;
    assert_eq!(all.len(), 4);
    ingest(&b, &a, group, &all).await;
    ingest(&c, &a, group, &all[..3]).await;
    Trio {
        a,
        b,
        c,
        group,
        all,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_group_only_members_converge_over_a_proven_direct_link() {
    let t = trio(true).await;
    assert_eq!(log(&t.c, t.group).await.len(), 3);
    assert!(route(&t.b, &t.c, t.group).await.ok);
    assert!(route(&t.c, &t.b, t.group).await.ok);
    let mut c_log = log(&t.c, t.group).await;
    timeout(Duration::from_secs(25), async {
        while c_log != t.all {
            sleep(Duration::from_millis(50)).await;
            c_log = log(&t.c, t.group).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("C stuck at {} events: {}", c_log.len(), t.c.node().status()));
    assert_eq!(c_log, t.all);
    // The proof was accepted on both sides, over a direct link, with no relay or contact path.
    assert!(!t.c.events_named("group_link_proven").is_empty());
    assert!(!t.b.events_named("group_link_proven").is_empty());
    let status = t.c.node().status();
    assert_eq!(status["group_only_exchange"]["exchange"], "enabled");
}

pub(super) async fn secured_trio() -> Trio {
    let mut t = trio(true).await;
    t.b.stop().await;
    t.c.stop().await;
    start_with_sessions(&mut t.b, &[&t.a], true, true).await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    assert!(route(&t.b, &t.c, t.group).await.ok);
    assert!(route(&t.c, &t.b, t.group).await.ok);
    for peer in [&t.b, &t.c] {
        wait_for("established scoped session", peer, || {
            peer.node().status()["group_only_exchange"]["forward_secrecy"] == true
        })
        .await;
    }
    t
}

pub(super) async fn receive_position(
    peer: &Peer,
    other: &Peer,
    group: NodeId,
) -> ([u8; 32], u32, usize) {
    let store = peer.node().state.sessions.as_ref().unwrap();
    let guard = store.lock_group(other.id, group).await.unwrap();
    store.receiving_position_locked(&guard).unwrap().unwrap()
}

/// Wait until the receive position stops moving (five equal reads, 100 ms apart). Only call it
/// after the other side has stopped sending, so that it settles for good.
pub(super) async fn settled_position(peer: &Peer, other: &Peer, group: NodeId) {
    timeout(Duration::from_secs(25), async {
        let mut last = receive_position(peer, other, group).await;
        let mut equal = 0;
        while equal < 5 {
            sleep(Duration::from_millis(100)).await;
            let now = receive_position(peer, other, group).await;
            if now == last {
                equal += 1;
            } else {
                equal = 0;
                last = now;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} receive position never settled", peer.name));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_ratchet_converges_and_block_discards_its_session() {
    let mut t = secured_trio().await;
    let status = ok(
        &t.c,
        Request::GroupRouteStatus {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    assert_eq!(status["forward_secrecy"], true);
    // The real nodes keep talking, and a live packet that arrives out of order with the packets
    // injected below moves the receive position (it uses up a skipped key). So B stops sending
    // to C first (its route clear keeps the session), and the test waits until C's position
    // stops moving. After that only the injected packets can change it.
    ok(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    settled_position(&t.c, &t.b, t.group).await;
    // Replaying the exact same ratchet packet cannot consume a second receive key.
    let binding = LinkBinding::for_test(2);
    let link = LinkContext::new(binding);
    let state = &t.c.node().state;
    let proof = capability(&t.b, &t.c, t.group, &binding);
    state.receive_scoped(&proof, Some(&link)).await.unwrap();
    let sealed = {
        let store = t.b.node().state.sessions.as_ref().unwrap();
        let guard = store.lock_group(t.c.id, t.group).await.unwrap();
        let inner = Inner::SessionAck {};
        store
            .encrypt_locked(&guard, &inner.to_bytes().unwrap())
            .unwrap()
    };
    let packet = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Secure,
        &Payload::secure(&sealed.header, &sealed.ciphertext),
    );
    state.receive_scoped(&packet, Some(&link)).await.unwrap();
    let received = receive_position(&t.c, &t.b, t.group).await;
    let duplicates = state.counters.duplicates.load(Ordering::Relaxed);
    state.receive_scoped(&packet, Some(&link)).await.unwrap();
    assert_eq!(
        state.counters.duplicates.load(Ordering::Relaxed),
        duplicates + 1
    );

    assert_eq!(receive_position(&t.c, &t.b, t.group).await, received);

    let plain = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    state.receive_scoped(&plain, Some(&link)).await.unwrap();
    assert_eq!(dropped(&t.c, "group_plain_after_secure"), 1);

    // Keep both routes clear during the restart to hold the receive position still. Re-adding
    // the routes restores use of the same saved group session.
    ok(
        &t.c,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.b.id,
        },
    )
    .await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    assert_eq!(t.c.node().status()["group_only_exchange"]["routes"], 0);
    let store = t.c.node().state.sessions.as_ref().unwrap();
    assert!(store.group_established(t.b.id, t.group));
    assert_eq!(receive_position(&t.c, &t.b, t.group).await, received);
    assert!(route(&t.b, &t.c, t.group).await.ok);
    assert!(route(&t.c, &t.b, t.group).await.ok);
    let before = log(&t.c, t.group).await;
    let d = Peer::new("D");
    ok(&t.b, Request::AddContact { public_key: d.key }).await;
    ok(
        &t.b,
        Request::GroupAdd {
            group: t.group,
            contact: d.id,
            label: String::new(),
        },
    )
    .await;
    let expected = log(&t.b, t.group).await;
    assert_eq!(expected.len(), before.len() + 1);
    timeout(Duration::from_secs(25), async {
        while log(&t.c, t.group).await != expected {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("C did not receive secured batch: {}", t.c.node().status()));
    ok(&t.c, Request::ContactBlock { contact: t.b.id }).await;
    let store = t.c.node().state.sessions.as_ref().unwrap();
    let guard = store.lock_group(t.b.id, t.group).await.unwrap();
    assert!(!store.scope_exists_locked(&guard).unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_ratchet_reset_repairs_a_lost_receiver_session() {
    let t = secured_trio().await;
    {
        let store = t.c.node().state.sessions.as_ref().unwrap();
        let guard = store.lock(t.b.id).await.unwrap();
        store
            .retain_group_scopes_locked(&guard, |group| group != t.group)
            .unwrap();
    }

    let d = Peer::new("D");
    ok(&t.b, Request::AddContact { public_key: d.key }).await;
    ok(
        &t.b,
        Request::GroupAdd {
            group: t.group,
            contact: d.id,
            label: String::new(),
        },
    )
    .await;
    wait_for("scoped reset", &t.b, || {
        !t.b.events_named("group_reset_applied").is_empty()
    })
    .await;
    let expected = log(&t.b, t.group).await;
    timeout(Duration::from_secs(25), async {
        while log(&t.c, t.group).await != expected {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "C did not recover its scoped session: {}",
            t.c.node().status()
        )
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_sweep_cleans_ended_scopes_with_both_switches_off() {
    let mut t = secured_trio().await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], false, false).await;
    assert!(t.c.node().state.sessions.is_none());
    t.c.node().state.sweep_scopes().await;
    let dir = SessionStore::dir_for(&t.c.dir.0.join("control.sock")).unwrap();
    let saved = SessionStore::open(dir, t.c.id, MAX_CONTACTS).unwrap();
    let guard = saved.lock_group(t.b.id, t.group).await.unwrap();
    assert!(!saved.scope_exists_locked(&guard).unwrap());
}

#[tokio::test]
async fn scoped_reset_reservations_allow_another_peer_at_the_per_peer_limit() {
    let mut t = trio(true).await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    let state = &t.c.node().state;
    for index in 0..MAX_SESSIONS {
        assert!(state.reserve_reset(t.b.id, Some(t.group), [index as u8; 32]));
    }
    assert!(!state.reserve_reset(t.b.id, Some(t.a.id), [MAX_SESSIONS as u8; 32]));
    assert!(matches!(
        state
            .send_reset(t.a.key, t.a.id, [7; 32], UndecryptableReason::NoSession)
            .await,
        ResetOutcome::Queued
    ));
}

#[tokio::test]
async fn scoped_reset_bound_counts_personal_entries_but_never_limits_them() {
    let mut t = trio(true).await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    let state = &t.c.node().state;
    // Personal reservations keep their older rule: only the global bound limits them.
    for index in 0..=MAX_SESSIONS {
        assert!(state.reserve_reset(t.b.id, None, [index as u8; 32]));
    }
    // That peer's personal entries fill its share, so a group reservation is refused.
    assert!(!state.reserve_reset(t.b.id, Some(t.group), [100; 32]));
    // Another peer is not affected.
    assert!(state.reserve_reset(t.a.id, Some(t.group), [101; 32]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_hello_is_paced_and_the_latest_waits_for_the_next_turn() {
    let mut t = trio(true).await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let state = &t.c.node().state;
    let store = state.sessions.as_ref().unwrap();
    let guard = store.lock_group(t.b.id, t.group).await.unwrap();
    store
        .issue_hello_locked(&guard, state.session_now_ms().unwrap())
        .unwrap()
        .unwrap();
    drop(guard);
    let link = LinkContext::new(LinkBinding::for_test(4));
    state
        .receive_scoped(
            &capability(&t.b, &t.c, t.group, link.binding()),
            Some(&link),
        )
        .await
        .unwrap();
    for id in [1, 3, 2] {
        let hello = scoped(
            &t.b,
            &t.c,
            t.group,
            ScopedGroupKind::Hello,
            &Payload::Hello {
                id,
                hk_public: [1; 32],
            },
        );
        state.receive_scoped(&hello, Some(&link)).await.unwrap();
    }
    let guard = store.lock_group(t.b.id, t.group).await.unwrap();
    assert_eq!(store.peer_hello_locked(&guard).unwrap().unwrap().0, 1);
    drop(guard);
    assert_eq!(dropped(&t.c, "group_hello_paced"), 2);
    timeout(Duration::from_secs(25), async {
        loop {
            let guard = store.lock_group(t.b.id, t.group).await.unwrap();
            if store.peer_hello_locked(&guard).unwrap().unwrap().0 == 3 {
                break;
            }
            drop(guard);
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_hello_without_link_proof_leaves_no_state() {
    let mut t = trio(true).await;
    t.c.stop().await;
    start_with_sessions(&mut t.c, &[&t.a], true, true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let hello = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Hello,
        &Payload::Hello {
            id: 1,
            hk_public: [1; 32],
        },
    );
    let link = LinkContext::new(LinkBinding::for_test(1));
    t.c.node()
        .state
        .receive_scoped(&hello, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "unproven_link"), 1);
    let proof = capability(&t.b, &t.c, t.group, link.binding());
    t.c.node()
        .state
        .receive_scoped(&proof, Some(&link))
        .await
        .unwrap();
    t.c.node()
        .state
        .receive_scoped(&hello, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "group_hello_not_offered"), 1);
    let personal = ratchet::start_session(
        &t.b.node().state.identity,
        t.c.key,
        None,
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (_, header, ciphertext) = personal.encrypt(b"personal first flight").unwrap();
    let packet = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Secure,
        &Payload::secure(&header, &ciphertext),
    );
    t.c.node()
        .state
        .receive_scoped(&packet, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "group_hello_required"), 1);
    let store = t.c.node().state.sessions.as_ref().unwrap();
    let guard = store.lock_group(t.b.id, t.group).await.unwrap();
    assert!(!store.scope_exists_locked(&guard).unwrap());
}

/// A capability from `from` for `to` in `group`, signed over `binding`.
pub(super) fn capability(from: &Peer, to: &Peer, group: NodeId, binding: &LinkBinding) -> Envelope {
    let identity = &from.node().state.identity;
    let proof = ScopedGroup::sign_on_link(
        identity,
        to.key,
        group,
        ScopedGroupKind::Capability,
        b"",
        binding,
    )
    .unwrap();
    identity.seal(to.key, Payload::ScopedGroup(proof)).unwrap()
}

/// A signed, sealed scoped packet of `kind` carrying `payload`.
pub(super) fn scoped(
    from: &Peer,
    to: &Peer,
    group: NodeId,
    kind: ScopedGroupKind,
    payload: &Payload,
) -> Envelope {
    let identity = &from.node().state.identity;
    let body = serde_json::to_vec(payload).unwrap();
    let signed = ScopedGroup::sign(identity, to.key, group, kind, &body).unwrap();
    identity.seal(to.key, Payload::ScopedGroup(signed)).unwrap()
}

fn have_of(group: NodeId) -> Payload {
    Payload::GroupHave {
        group_id: group,
        tips: Vec::new(),
        count: 0,
        digest: [0; 32],
        version_hint: 1,
        after: [0; 32],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_summary_stops_on_silence_and_resumes_after_a_committed_receive() {
    let t = secured_trio().await;
    // Keep C's route and session, but stop B from sending anything back.
    ok(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    settled_position(&t.c, &t.b, t.group).await;
    let state = &t.c.node().state;
    let announce = || state.send_group_control(t.b.id, have_of(t.group));
    for _ in 0..4 {
        if let Err(error) = announce().await {
            assert_eq!(error.downcast_ref(), Some(&SessionError::SummaryExhausted));
            break;
        }
    }
    let sent = state.scoped_sent.load(Ordering::Relaxed);
    let error = announce().await.unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&SessionError::SummaryExhausted));
    assert_eq!(state.scoped_sent.load(Ordering::Relaxed), sent);

    // A link proof alone never replenishes the allowance.
    let binding = LinkBinding::for_test(80);
    let link = LinkContext::new(binding);
    let proof = capability(&t.b, &t.c, t.group, &binding);
    state.receive_scoped(&proof, Some(&link)).await.unwrap();
    assert_eq!(
        announce().await.unwrap_err().downcast_ref(),
        Some(&SessionError::SummaryExhausted)
    );
    let sealed = {
        let store = t.b.node().state.sessions.as_ref().unwrap();
        let guard = store.lock_group(t.c.id, t.group).await.unwrap();
        store
            .encrypt_locked(&guard, &Inner::SessionAck {}.to_bytes().unwrap())
            .unwrap()
    };
    let packet = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Secure,
        &Payload::secure(&sealed.header, &sealed.ciphertext),
    );
    state.receive_scoped(&packet, Some(&link)).await.unwrap();
    wait_for("deferred membership summary", &t.c, || {
        state.scoped_sent.load(Ordering::Relaxed) > sent
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protected_links_off_means_no_group_only_exchange() {
    let t = trio(false).await;
    // The owner cannot even give a route, and the status says why.
    let refused = route(&t.b, &t.c, t.group).await;
    assert!(!refused.ok);
    assert!(
        refused
            .error
            .unwrap()
            .to_string()
            .contains("Protected Links")
    );
    assert_eq!(
        t.b.node().status()["group_only_exchange"]["exchange"],
        "protected_links_required"
    );
    // A scoped packet from a group member is a stranger's packet to a node with them off.
    let packet = capability(&t.b, &t.c, t.group, &LinkBinding::for_test(1));
    let link = LinkContext::new(LinkBinding::for_test(1));
    assert!(
        t.c.node()
            .state
            .received_on(packet, Some(&link))
            .await
            .is_err()
    );
    assert_eq!(log(&t.c, t.group).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_replayed_on_another_link_or_forged_fails_and_confers_nothing() {
    let t = trio(true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let here = LinkContext::new(LinkBinding::for_test(7));
    let elsewhere = LinkContext::new(LinkBinding::for_test(8));
    let packet = capability(&t.b, &t.c, t.group, here.binding());
    // Replayed on another connection: refused, nothing proven there.
    assert!(
        t.c.node()
            .state
            .received_on(packet.clone(), Some(&elsewhere))
            .await
            .is_err()
    );
    assert!(elsewhere.proven(t.group).is_none());
    // A scoped data packet with no proof on its link is dropped before any work.
    let data = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    t.c.node()
        .state
        .received_on(data.clone(), Some(&elsewhere))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "unproven_link"), 1);
    // A packet that arrives with no link at all is not direct.
    t.c.node().state.received_on(data, None).await.unwrap();
    assert_eq!(dropped(&t.c, "non_direct"), 1);
    // On its own link the proof is accepted, and only for the named peer.
    t.c.node()
        .state
        .received_on(packet, Some(&here))
        .await
        .unwrap();
    assert_eq!(here.proven(t.group), Some(t.b.key));
    // A forged source (a packet from A claiming to be B) fails to open.
    let mut forged = capability(&t.a, &t.c, t.group, here.binding());
    forged.source = t.b.id;
    let other = LinkContext::new(LinkBinding::for_test(9));
    assert!(
        t.c.node()
            .state
            .received_on(forged, Some(&other))
            .await
            .is_err()
    );
    assert!(other.proven(t.group).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_group_unaccepted_and_wrong_key_traffic_is_refused() {
    let t = trio(true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let link = LinkContext::new(LinkBinding::for_test(3));
    t.c.node()
        .state
        .received_on(capability(&t.b, &t.c, t.group, link.binding()), Some(&link))
        .await
        .unwrap();
    // A group C never accepted: no proof, no state.
    let strange = Identity::generate().unwrap().id();
    let before = dropped(&t.c, "unauthorised");
    t.c.node()
        .state
        .received_on(capability(&t.b, &t.c, strange, link.binding()), Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "unauthorised"), before + 1);
    assert!(link.proven(strange).is_none());
    // A packet proven for one group but signed for another is refused.
    let wrong = scoped(
        &t.b,
        &t.c,
        strange,
        ScopedGroupKind::Have,
        &have_of(strange),
    );
    t.c.node()
        .state
        .received_on(wrong, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "unauthorised"), before + 2);
    // A packet whose body names another group than its signed group fails the scope check.
    let mismatched = {
        let identity = &t.b.node().state.identity;
        let body = serde_json::to_vec(&have_of(strange)).unwrap();
        let signed =
            ScopedGroup::sign(identity, t.c.key, t.group, ScopedGroupKind::Have, &body).unwrap();
        identity
            .seal(t.c.key, Payload::ScopedGroup(signed))
            .unwrap()
    };
    assert!(
        t.c.node()
            .state
            .received_on(mismatched, Some(&link))
            .await
            .is_err()
    );
    // Wrong key half: an attacker's packet that carries B's node ID as its source is refused,
    // and so is a capability signed by a key that is not B's signing key.
    let attacker = Identity::generate().unwrap();
    let proof = ScopedGroup::sign_on_link(
        &attacker,
        t.c.key,
        t.group,
        ScopedGroupKind::Capability,
        b"",
        link.binding(),
    )
    .unwrap();
    let outer =
        t.b.node()
            .state
            .identity
            .seal(t.c.key, Payload::ScopedGroup(proof))
            .unwrap();
    let fresh = LinkContext::new(LinkBinding::for_test(4));
    assert!(
        t.c.node()
            .state
            .received_on(outer, Some(&fresh))
            .await
            .is_err()
    );
    assert!(fresh.proven(t.group).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_only_peers_get_no_personal_text_app_text_or_contact_rights() {
    let t = trio(true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let link = LinkContext::new(LinkBinding::for_test(5));
    t.c.node()
        .state
        .received_on(capability(&t.b, &t.c, t.group, link.binding()), Some(&link))
        .await
        .unwrap();
    // After a proven group packet, personal text and app text are refused.
    for payload in [
        Payload::Text {
            reply: None,
            text: "hello".into(),
        },
        Payload::Receipt {
            message_id: Uuid::new_v4(),
        },
    ] {
        let packet = t.b.node().state.identity.seal(t.c.key, payload).unwrap();
        assert!(
            t.c.node()
                .state
                .received_on(packet, Some(&link))
                .await
                .is_err()
        );
    }
    assert_eq!(dropped(&t.c, "not_group_scoped"), 2);
    let inbox = ok(&t.c, Request::Inbox { channel: None }).await;
    assert!(inbox["entries"].as_array().unwrap().is_empty());
    // And C cannot send personal text to B: B is not a contact.
    let reply = t.c.send(&t.b, "hi", 500).await;
    assert!(!reply.ok);
    // The group route is refused for a pinned contact (they use the contact path).
    assert!(!route(&t.c, &t.a, t.group).await.ok);
}

fn rows(peer: &Peer) -> Vec<Value> {
    peer.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .clone()
}

/// A finished group copy leaves the outbox by itself (D-23, in the expiry pass that also runs once
/// at start), so a cancelled row may or may not still be listed. What must never exist is a row
/// that is still waiting: queued, in flight or unconfirmed.
fn assert_no_live_rows(peer: &Peer) {
    let rows = rows(peer);
    assert!(
        rows.iter().all(|row| row["state"] == "cancelled"),
        "a scoped row is still live: {rows:?}"
    );
}

/// The rows of `peer`'s outbox that are addressed to `member` and still waiting.
fn live_rows_for(peer: &Peer, member: &Peer) -> Vec<Value> {
    rows(peer)
        .into_iter()
        .filter(|row| row["recipient"] == json!(member.id) && row["state"] != "cancelled")
        .collect()
}

pub(super) fn events_payload(group: NodeId, wire_hex: &str) -> Payload {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    Payload::GroupEvents {
        group_id: group,
        events: vec![URL_SAFE_NO_PAD.encode(hex::decode(wire_hex).unwrap())],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pending_or_rejected_replacement_gets_nothing_until_approved() {
    let t = trio(true).await;
    let new = Identity::generate().unwrap();
    let card = pathweft_core::ContactCard::new(new.public_key(), None)
        .unwrap()
        .to_string();
    ok(
        &t.a,
        Request::GroupReplace {
            group: t.group,
            old: t.c.id,
            new_card: card,
        },
    )
    .await;
    // B learns the replacement from A's log.
    let all = log(&t.a, t.group).await;
    ingest(&t.b, &t.a, t.group, &all[4..]).await;
    let new_id = new.id();
    let state = &t.b.node().state;
    // The replaced identity left the group, and the new one is pending: neither passes the gate.
    assert!(state.scoped_authorized(t.group, t.c.id).is_err());
    assert!(state.scoped_authorized(t.group, new_id).is_err());
    let refused = ask(
        &t.b,
        Request::GroupRoute {
            group: t.group,
            peer: new_id,
            via: t.c.addr,
        },
    )
    .await;
    assert!(!refused.ok);
    assert!(
        state
            .queue_group(new_id, events_payload(t.group, &all[3]))
            .await
            .is_err()
    );
    let keys = ok(
        &t.b,
        Request::GroupKeys {
            group: Some(t.group),
            start: 0,
        },
    )
    .await;
    let event = keys["keys"][0]["event"].as_str().unwrap().to_owned();
    let decide = |approve: bool| {
        let event = event.clone();
        let (group, old) = (t.group, t.c.id);
        async move {
            if approve {
                Request::GroupKeyApprove {
                    group,
                    old,
                    new: new_id,
                    event,
                }
            } else {
                Request::GroupKeyReject {
                    group,
                    old,
                    new: new_id,
                    event,
                }
            }
        }
    };
    ok(&t.b, decide(false).await).await;
    assert!(state.scoped_authorized(t.group, new_id).is_err());
    ok(&t.b, decide(true).await).await;
    assert!(state.scoped_authorized(t.group, new_id).is_ok());
    ok(&t.b, decide(false).await).await;
    assert!(state.scoped_authorized(t.group, new_id).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_block_cancels_scoped_rows_and_unblocking_does_not_revive_them() {
    let t = trio(true).await;
    // The route points nowhere, so the copy waits and says why.
    assert!(
        ask(
            &t.b,
            Request::GroupRoute {
                group: t.group,
                peer: t.c.id,
                via: "127.0.0.1:9".parse().unwrap(),
            },
        )
        .await
        .ok
    );
    let state = &t.b.node().state;
    let id = state
        .queue_group(t.c.id, events_payload(t.group, &t.all[3]))
        .await
        .unwrap();
    wait_for("a waiting scoped row", &t.b, || {
        rows(&t.b)
            .iter()
            .any(|row| row["last_error"] == "group_link_unavailable")
    })
    .await;
    let waiting = rows(&t.b);
    assert_eq!(waiting.len(), 1);
    // The exact reason, never `recipient_not_pinned` and never a write failure: nothing was sent,
    // so the row is still queued.
    assert_eq!(waiting[0]["last_error"], "group_link_unavailable");
    assert_eq!(waiting[0]["state"], "queued", "{waiting:?}");
    // A packet already in flight from the blocked peer is dropped after the block.
    ok(&t.b, Request::ContactBlock { contact: t.c.id }).await;
    assert_no_live_rows(&t.b);
    let rows_now = rows(&t.b);
    assert!(
        rows_now.iter().all(|row| row["state"] == "cancelled"),
        "{rows_now:?} {id}"
    );
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 0);
    let link = LinkContext::new(LinkBinding::for_test(11));
    t.b.node()
        .state
        .received_on(capability(&t.c, &t.b, t.group, link.binding()), Some(&link))
        .await
        .unwrap();
    assert!(link.proven(t.group).is_none());
    assert_eq!(dropped(&t.b, "blocked"), 1);
    ok(&t.b, Request::ContactUnblock { contact: t.c.id }).await;
    sleep(Duration::from_millis(300)).await;
    assert_no_live_rows(&t.b);
    // The route is gone and must be given again.
    assert!(state.scoped_authorized(t.group, t.c.id).is_ok());
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removal_ends_the_scope_and_a_restart_keeps_only_authorised_rows() {
    let mut t = trio(true).await;
    assert!(
        ask(
            &t.b,
            Request::GroupRoute {
                group: t.group,
                peer: t.c.id,
                via: "127.0.0.1:9".parse().unwrap(),
            },
        )
        .await
        .ok
    );
    t.b.node()
        .state
        .queue_group(t.c.id, events_payload(t.group, &t.all[3]))
        .await
        .unwrap();
    // Restart: the row and the route are kept (C is still a member).
    t.b.stop().await;
    start(&mut t.b, &[&t.a], true).await;
    assert_eq!(rows(&t.b).len(), 1);
    assert_ne!(rows(&t.b)[0]["state"], "cancelled");
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 1);
    // A removes C and B takes the removal in: the scope's rows are cancelled.
    ok(
        &t.a,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    let all = log(&t.a, t.group).await;
    ingest(&t.b, &t.a, t.group, &all[4..]).await;
    assert!(t.b.node().state.scoped_authorized(t.group, t.c.id).is_err());
    assert_no_live_rows(&t.b);
    // And after another restart nothing of it is resumed.
    t.b.stop().await;
    start(&mut t.b, &[&t.a], true).await;
    assert_no_live_rows(&t.b);
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 0);
    // The expiry pass (it also runs once at start, in the background) removes finished group
    // copies by design (D-23). Run it now: the cancelled row is gone, and nothing was resumed.
    t.b.node().state.expire_app_outbox();
    assert!(rows(&t.b).is_empty(), "{:?}", rows(&t.b));
}

/// Step 5 regression: the owner's status read the block list, the router and the scoped routes
/// with the block-list guard still held, while a route sweep (`sweep_scopes`, also at start) holds
/// the scoped-route lock and asks the block list about each row. The two must never wait on each
/// other: hammer both at once and require both loops to finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_and_a_route_sweep_never_wait_on_each_other() {
    let t = trio(true).await;
    assert!(
        ask(
            &t.b,
            Request::GroupRoute {
                group: t.group,
                peer: t.c.id,
                via: "127.0.0.1:9".parse().unwrap(),
            },
        )
        .await
        .ok
    );
    let state = t.b.node().state.clone();
    let (done, finished) = std::sync::mpsc::channel();
    for side in 0..2 {
        let state = state.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            for _ in 0..20_000 {
                if side == 0 {
                    let _ = state.status();
                } else {
                    let removed = state
                        .scoped_routes
                        .remove(|group, peer| state.scoped_authorized(group, peer).is_err())
                        .unwrap();
                    assert!(removed.is_empty());
                }
            }
            let _ = done.send(side);
        });
    }
    for _ in 0..2 {
        if finished.recv_timeout(Duration::from_secs(60)).is_err() {
            // Stopping the nodes would wait on the same locks: leave them and fail now.
            std::mem::forget(t);
            std::mem::forget(state);
            panic!("status and the route sweep deadlocked");
        }
    }
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 1);
}

/// The largest live packets fit the existing 32 KiB frame and the 8 KiB sealed plaintext bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_live_packets_fit_the_existing_bounds() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let t = trio(true).await;
    let proof = capability(&t.b, &t.c, t.group, &LinkBinding::for_test(1));
    let proof_frame = serde_json::to_vec(&proof).unwrap().len();
    let batch = Payload::GroupEvents {
        group_id: t.group,
        events: (0..pathweft_core::MAX_GROUP_EVENTS)
            .map(|n| URL_SAFE_NO_PAD.encode(vec![n as u8 + 1; 520]))
            .collect(),
    };
    let packet = scoped(&t.b, &t.c, t.group, ScopedGroupKind::Events, &batch);
    let batch_frame = serde_json::to_vec(&packet).unwrap().len();
    eprintln!(
        "scoped live frames: capability {proof_frame}, plain full batch {batch_frame} of {}",
        wire::MAX_FRAME_BYTES
    );
    assert!(proof_frame < 4096);
    assert!(batch_frame < wire::MAX_FRAME_BYTES);
}

// ---- review fixes (E-7 part 2c step 3, review of 932e697..41e62c2) -------------------------------

/// A is the admin and pins B, C and D. B, C and D pin only A, so they are group-only to each other.
/// A's log has five events (create, add B, add C, add D, promote B). Everyone holds all five.
struct Quartet {
    a: Peer,
    b: Peer,
    c: Peer,
    d: Peer,
    group: NodeId,
}

async fn quartet() -> Quartet {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("A"),
        Peer::new("B"),
        Peer::new("C"),
        Peer::new("D"),
    );
    for peer in [&mut b, &mut c, &mut d] {
        start(peer, &[&a], true).await;
    }
    start(&mut a, &[&b, &c, &d], true).await;
    let created = ok(
        &a,
        Request::GroupCreate {
            name: "Scoped".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    for member in [&b, &c, &d] {
        ok(
            &a,
            Request::GroupAdd {
                group,
                contact: member.id,
                label: String::new(),
            },
        )
        .await;
    }
    ok(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    let all = log(&a, group).await;
    assert_eq!(all.len(), 5);
    for member in [&b, &c, &d] {
        ingest(member, &a, group, &all).await;
    }
    Quartet { a, b, c, d, group }
}

fn received(peer: &Peer) -> u64 {
    peer.node().status()["group_only_exchange"]["received"]
        .as_u64()
        .unwrap()
}

/// D-32: group-only exchange is opt-in per peer, in both directions. A node accepts a proof or any
/// scoped packet only from a peer it has an owner route for, for that exact group.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiving_needs_an_owner_route_for_that_exact_group_and_peer() {
    let t = trio(true).await;
    for (me, other, seed) in [(&t.c, &t.b, 21), (&t.b, &t.c, 22)] {
        // No route: the status does not claim the exchange is enabled, and nothing is accepted.
        assert_eq!(
            me.node().status()["group_only_exchange"]["exchange"],
            "no_routes"
        );
        let link = LinkContext::new(LinkBinding::for_test(seed));
        let proof = capability(other, me, t.group, link.binding());
        me.node()
            .state
            .received_on(proof.clone(), Some(&link))
            .await
            .unwrap();
        assert!(link.proven(t.group).is_none());
        let data = scoped(other, me, t.group, ScopedGroupKind::Have, &have_of(t.group));
        me.node()
            .state
            .received_on(data, Some(&link))
            .await
            .unwrap();
        assert_eq!(dropped(me, "no_route"), 2);
        assert_eq!(dropped(me, "unproven_link"), 0);
        // With the route for this exact group and peer, the same proof is accepted.
        route_nowhere(me, other, t.group).await;
        assert_eq!(
            me.node().status()["group_only_exchange"]["exchange"],
            "enabled"
        );
        me.node()
            .state
            .received_on(proof, Some(&link))
            .await
            .unwrap();
        assert_eq!(link.proven(t.group), Some(other.key));
        // Clearing the route ends it at once, for packets on a link that is already proven.
        ok(
            me,
            Request::GroupRouteClear {
                group: t.group,
                peer: other.id,
            },
        )
        .await;
        let again = scoped(other, me, t.group, ScopedGroupKind::Have, &have_of(t.group));
        me.node()
            .state
            .received_on(again, Some(&link))
            .await
            .unwrap();
        assert_eq!(dropped(me, "no_route"), 3);
        assert_eq!(
            me.node().status()["group_only_exchange"]["exchange"],
            "no_routes"
        );
    }
}

/// A peer that refused the first proof (it had not opted in yet) gets it again with the next send
/// on the very same link. Before the fix the proof was offered once per link and the peer dropped
/// everything as `unproven_link` until the link closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_the_peer_refused_is_offered_again_on_the_same_link() {
    let t = trio(true).await;
    // B can reach C. C has not opted in to B, so it refuses what B sends.
    assert!(route(&t.b, &t.c, t.group).await.ok);
    wait_for("C refusing B", &t.c, || dropped(&t.c, "no_route") >= 2).await;
    let state = &t.b.node().state;
    let first = state.links.live_hop(t.c.addr).expect("a pooled link").id();
    assert!(t.c.events_named("group_link_proven").is_empty());
    // C opts in. B's next send puts its proof on the same link again, and C accepts it.
    assert!(route(&t.c, &t.b, t.group).await.ok);
    let mut c_log = log(&t.c, t.group).await;
    timeout(Duration::from_secs(25), async {
        while c_log.len() < 4 {
            sleep(Duration::from_millis(50)).await;
            c_log = log(&t.c, t.group).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("C stuck at {} events: {}", c_log.len(), t.c.node().status()));
    assert!(!t.c.events_named("group_link_proven").is_empty());
    assert_eq!(state.links.live_hop(t.c.addr).unwrap().id(), first);
}

/// A route that moves to another member at the same address still puts a proof for that member on
/// the pooled link: nothing is remembered per group. B first routes C to D's address, so the pooled
/// link to that address carries a proof sealed for C, which D cannot open. Then B routes D to the
/// same address. D must accept a proof for itself on that very link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_moved_to_another_member_at_the_same_address_is_proven_again() {
    let t = quartet().await;
    let state = &t.b.node().state;
    route_nowhere(&t.d, &t.b, t.group).await;
    ok(
        &t.b,
        Request::GroupRoute {
            group: t.group,
            peer: t.c.id,
            via: t.d.addr,
        },
    )
    .await;
    wait_for("a pooled link to the address", &t.b, || {
        state.links.live_hop(t.d.addr).is_some()
    })
    .await;
    // The proof for C went out on that link and D could not use it.
    wait_for("D rejecting the frames sealed for C", &t.d, || {
        !t.d.events_named("rejected").is_empty()
    })
    .await;
    assert!(t.d.events_named("group_link_proven").is_empty());
    let pooled = state.links.live_hop(t.d.addr).unwrap().id();
    // The same address now stands for D.
    ok(
        &t.b,
        Request::GroupRoute {
            group: t.group,
            peer: t.d.id,
            via: t.d.addr,
        },
    )
    .await;
    state
        .scoped_control(t.group, t.d.id, ScopedGroupKind::Have, have_of(t.group))
        .await
        .unwrap();
    wait_for("D accepting B's proof", &t.d, || {
        !t.d.events_named("group_link_proven").is_empty()
    })
    .await;
    assert_eq!(dropped(&t.d, "unproven_link"), 0);
    assert_eq!(state.links.live_hop(t.d.addr).unwrap().id(), pooled);
}

/// Counters and drop reasons describe only what an authenticated member sent. A forged source
/// fails first and changes nothing, as on the contact path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counters_and_drop_reasons_follow_authentication() {
    let t = trio(true).await;
    let counted = received(&t.c);
    // A's packet for C, with B named as its source: B's key cannot open it.
    let mut forged = scoped(
        &t.a,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    forged.source = t.b.id;
    assert!(
        t.c.node()
            .state
            .received_on(forged.clone(), None)
            .await
            .is_err()
    );
    assert_eq!(dropped(&t.c, "non_direct"), 0);
    assert_eq!(received(&t.c), counted);
    // B's own packet with no link at all is counted, with its reason.
    let genuine = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    t.c.node().state.received_on(genuine, None).await.unwrap();
    assert_eq!(dropped(&t.c, "non_direct"), 1);
    assert_eq!(received(&t.c), counted + 1);
    // A forged packet that names a blocked member adds no `blocked` drop either.
    ok(&t.c, Request::ContactBlock { contact: t.b.id }).await;
    let link = LinkContext::new(LinkBinding::for_test(51));
    assert!(
        t.c.node()
            .state
            .received_on(forged, Some(&link))
            .await
            .is_err()
    );
    assert_eq!(dropped(&t.c, "blocked"), 0);
    let real = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    t.c.node()
        .state
        .received_on(real, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "blocked"), 1);
}

/// A repeated proof is acted on once: one event, one count, one announcement. Receipt requests are
/// answered at most once per spacing for each peer and group, however many fresh IDs they carry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_proof_is_acted_on_once_and_receipt_requests_are_paced() {
    let t = trio(true).await;
    route_nowhere(&t.c, &t.b, t.group).await;
    let link = LinkContext::new(LinkBinding::for_test(61));
    for _ in 0..3 {
        t.c.node()
            .state
            .received_on(capability(&t.b, &t.c, t.group, link.binding()), Some(&link))
            .await
            .unwrap();
    }
    assert_eq!(t.c.events_named("group_link_proven").len(), 1);
    assert_eq!(
        t.c.node().status()["group_only_exchange"]["proofs_accepted"],
        1
    );
    // The receipt of an events copy that B sent earlier is known, and B asks for it three times
    // with fresh envelope IDs.
    let message = Uuid::new_v4();
    t.c.node()
        .state
        .group_network
        .remember_receipt_in_scope(t.b.id, Uuid::new_v4(), message, Some(t.group))
        .await
        .unwrap();
    for _ in 0..3 {
        let request = scoped(
            &t.b,
            &t.c,
            t.group,
            ScopedGroupKind::ReceiptRequest,
            &Payload::ReceiptRequest {
                message_id: message,
            },
        );
        t.c.node()
            .state
            .received_on(request, Some(&link))
            .await
            .unwrap();
    }
    assert_eq!(dropped(&t.c, "receipt_request_paced"), 2);
    // A request for a receipt the node does not hold is not answered and not counted as paced.
    let unknown = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::ReceiptRequest,
        &Payload::ReceiptRequest {
            message_id: Uuid::new_v4(),
        },
    );
    t.c.node()
        .state
        .received_on(unknown, Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "receipt_request_paced"), 2);
    // After the spacing the next request is answered again.
    let network = &t.c.node().state.group_network;
    network.forget_peer_group(t.b.id, t.group);
    network.set_interval_ms(100);
    assert!(network.receipt_answer_due(t.b.id, t.group));
    assert!(!network.receipt_answer_due(t.b.id, t.group));
    sleep(Duration::from_millis(150)).await;
    assert!(network.receipt_answer_due(t.b.id, t.group));
}

/// A proof stays on its link only while its scope lasts. A conflicting second member, a packet from
/// someone else and a replacement key are each handled on a link that another member proved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proof_of_an_ended_scope_is_cleared_so_a_replacement_key_can_prove() {
    let t = quartet().await;
    let state = &t.c.node().state;
    route_nowhere(&t.c, &t.b, t.group).await;
    route_nowhere(&t.c, &t.d, t.group).await;
    let link = LinkContext::new(LinkBinding::for_test(41));
    state.register_link(&link);
    // D proves the group on this link.
    state
        .received_on(capability(&t.d, &t.c, t.group, link.binding()), Some(&link))
        .await
        .unwrap();
    assert_eq!(link.proven(t.group), Some(t.d.key));
    // B cannot take the group on a link D holds it on.
    state
        .received_on(capability(&t.b, &t.c, t.group, link.binding()), Some(&link))
        .await
        .unwrap();
    assert_eq!(dropped(&t.c, "link_proof_conflict"), 1);
    assert_eq!(link.proven(t.group), Some(t.d.key));
    // A packet whose source differs from the proven peer is dropped before any work.
    let from_b = scoped(
        &t.b,
        &t.c,
        t.group,
        ScopedGroupKind::Have,
        &have_of(t.group),
    );
    state.received_on(from_b, Some(&link)).await.unwrap();
    assert_eq!(dropped(&t.c, "unproven_link"), 1);
    // A replaces D by a new key and C takes the change in. D's scope ended, so its proof goes.
    let new = Identity::generate().unwrap();
    let card = pathweft_core::ContactCard::new(new.public_key(), None)
        .unwrap()
        .to_string();
    ok(
        &t.a,
        Request::GroupReplace {
            group: t.group,
            old: t.d.id,
            new_card: card,
        },
    )
    .await;
    let after = log(&t.a, t.group).await;
    ingest(&t.c, &t.a, t.group, &after[5..]).await;
    assert!(state.scoped_authorized(t.group, t.d.id).is_err());
    assert!(
        link.proven(t.group).is_none(),
        "the proof of an ended scope must not stay on the link"
    );
    // The new key proves the same group on the same link once the owner approves it.
    let proof = {
        let signed = ScopedGroup::sign_on_link(
            &new,
            t.c.key,
            t.group,
            ScopedGroupKind::Capability,
            b"",
            link.binding(),
        )
        .unwrap();
        new.seal(t.c.key, Payload::ScopedGroup(signed)).unwrap()
    };
    let new_id = new.id();
    let keys = ok(
        &t.c,
        Request::GroupKeys {
            group: Some(t.group),
            start: 0,
        },
    )
    .await;
    let event = keys["keys"][0]["event"].as_str().unwrap().to_owned();
    ok(
        &t.c,
        Request::GroupKeyApprove {
            group: t.group,
            old: t.d.id,
            new: new_id,
            event,
        },
    )
    .await;
    let routed = ask(
        &t.c,
        Request::GroupRoute {
            group: t.group,
            peer: new_id,
            via: "127.0.0.1:9".parse().unwrap(),
        },
    )
    .await;
    assert!(routed.ok, "{:?}", routed.error);
    state.received_on(proof, Some(&link)).await.unwrap();
    assert_eq!(link.proven(t.group), Some(new.public_key()));
    assert_eq!(dropped(&t.c, "link_proof_conflict"), 1);
}

/// The gate runs again at every retry. A removal that reached the group log without the sweep
/// (the change goes straight to the group store) is still caught when the outbox retries the row:
/// it is cancelled, its route goes, and nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_retry_gate_cancels_a_row_whose_scope_ended() {
    let t = trio(true).await;
    route_nowhere(&t.b, &t.c, t.group).await;
    let state = &t.b.node().state;
    state
        .queue_group(t.c.id, events_payload(t.group, &t.all[3]))
        .await
        .unwrap();
    wait_for("a waiting scoped row", &t.b, || {
        rows(&t.b)
            .iter()
            .any(|row| row["last_error"] == "group_link_unavailable")
    })
    .await;
    // A removes C. B takes the removal into its group store directly, so no sweep runs.
    ok(
        &t.a,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    let all = log(&t.a, t.group).await;
    state
        .groups
        .request(
            Arc::clone(&state.identity),
            Arc::clone(&state.contacts),
            Some(t.group),
            crate::groups::Operation::Ingest {
                sender: t.a.id,
                events: all[4..].to_vec(),
            },
            |contact| state.is_blocked(contact),
            |_, _| {},
        )
        .await
        .unwrap();
    assert!(state.scoped_authorized(t.group, t.c.id).is_err());
    // Nothing swept: the route is still there until the retry runs.
    state.outbox_wake.notify_one();
    wait_for("the retry to cancel the row", &t.b, || {
        rows(&t.b).iter().all(|row| row["state"] == "cancelled")
            && t.b.node().status()["group_only_exchange"]["routes"] == 0
    })
    .await;
}

/// D-32: a removed group-only member gets one removal notice per group, over a link they already
/// proved, and nothing after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_group_only_member_gets_one_removal_notice_over_a_proven_link() {
    let t = trio(true).await;
    assert!(route(&t.b, &t.c, t.group).await.ok);
    assert!(route(&t.c, &t.b, t.group).await.ok);
    let mut c_log = log(&t.c, t.group).await;
    timeout(Duration::from_secs(25), async {
        while c_log != t.all {
            sleep(Duration::from_millis(50)).await;
            c_log = log(&t.c, t.group).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("C stuck at {} events: {}", c_log.len(), t.c.node().status()));
    // Both sides proved: B needs C's proof for the notice, and an open link to C.
    wait_for("C's proof at B", &t.b, || {
        !t.b.events_named("group_link_proven").is_empty()
    })
    .await;
    // The proof sits on a live link (the link registry works), and goes when C is removed.
    let state = &t.b.node().state;
    assert!(state.held_proofs(t.group, t.c.id) >= 1);
    // B is an admin. B removes C.
    ok(
        &t.b,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    let b_log = log(&t.b, t.group).await;
    assert_eq!(b_log.len(), 5);
    // C hears of its removal once, through the notice.
    timeout(Duration::from_secs(25), async {
        while log(&t.c, t.group).await.len() < 5 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("C never learned of its removal: {}", t.c.node().status()));
    assert_eq!(log(&t.c, t.group).await, b_log);
    assert_eq!(t.b.events_named("group_removal_notice").len(), 1);
    assert_eq!(state.held_proofs(t.group, t.c.id), 0);
    assert_eq!(dropped(&t.b, "removal_notice_skipped"), 0);
    // No catch-up: B's scope with C is over, with no route, no row and no owed mark.
    assert!(t.b.node().state.scoped_authorized(t.group, t.c.id).is_err());
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 0);
    assert!(live_rows_for(&t.b, &t.c).is_empty());
    assert!(!t.b.node().state.has_scoped_route(t.group, t.c.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_ratchet_removal_notice_is_delivered_before_both_sessions_are_deleted() {
    let t = secured_trio().await;
    ok(
        &t.b,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    wait_for("the secure removal notice", &t.c, || {
        t.c.node().status()["group_only_exchange"]["routes"] == 0
    })
    .await;
    assert_eq!(log(&t.c, t.group).await, log(&t.b, t.group).await);
    for (peer, other) in [(&t.b, &t.c), (&t.c, &t.b)] {
        let store = peer.node().state.sessions.as_ref().unwrap();
        let guard = store.lock_group(other.id, t.group).await.unwrap();
        assert!(!store.scope_exists_locked(&guard).unwrap());
    }
}

/// Without a link they already proved, a removed group-only member gets nothing and nothing is
/// queued for later: no dial, no row, no owed mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_removal_notice_without_a_proven_link() {
    let t = trio(true).await;
    // B has a route to C that goes nowhere, and C never proved anything to B.
    route_nowhere(&t.b, &t.c, t.group).await;
    ok(
        &t.b,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    assert!(t.b.events_named("group_removal_notice").is_empty());
    assert_eq!(dropped(&t.b, "removal_notice_skipped"), 1);
    assert!(
        rows(&t.b)
            .iter()
            .all(|row| row["recipient"] != json!(t.c.id))
    );
    assert_eq!(log(&t.c, t.group).await.len(), 3);
}

/// The scoped copies take their room under the node's own constant: 32 slots.
#[test]
fn the_group_reserve_is_32_slots() {
    assert_eq!(crate::node::GROUP_RESERVE_SLOTS, 32);
}

#[tokio::test]
async fn saved_group_routes_survive_restart_and_clear_or_forget_stays_cleared() {
    let mut t = trio(true).await;
    let control = t.b.dir.0.join("control.sock");
    let path = storage::state_path(&control, ".group-routes.json").unwrap();
    assert!(!path.exists(), "an old node needs no new file");
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 0);
    route_nowhere(&t.b, &t.c, t.group).await;
    let address = t.b.node().state.scoped_routes.get(t.group, t.c.id);
    assert!(address.is_some());
    t.b.stop().await;
    start(&mut t.b, &[&t.a], true).await;
    assert_eq!(t.b.node().state.scoped_routes.get(t.group, t.c.id), address);
    assert_eq!(t.b.node().status()["group_only_exchange"]["routes"], 1);

    let clear = ok(
        &t.b,
        Request::GroupRouteClear {
            group: t.group,
            peer: t.c.id,
        },
    )
    .await;
    assert_eq!(clear["removed"], true);
    t.b.stop().await;
    start(&mut t.b, &[&t.a], true).await;
    assert_eq!(t.b.node().state.scoped_routes.get(t.group, t.c.id), None);

    route_nowhere(&t.b, &t.c, t.group).await;
    ok(&t.b, Request::GroupForget { group: t.group }).await;
    assert_eq!(t.b.node().state.scoped_routes.get(t.group, t.c.id), None);
    t.b.stop().await;
    let saved = scoped_routes::ScopedRoutes::open(&control, t.b.id, true).unwrap();
    assert!(saved.pairs().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invitation_removal_retries_once_after_the_scope_is_swept() {
    let t = secured_trio().await;
    let state = &t.b.node().state;
    state.skip_next_removal_notice();
    ok(
        &t.b,
        Request::GroupRemove {
            group: t.group,
            member: t.c.id,
        },
    )
    .await;
    assert_eq!(dropped(&t.b, "removal_notice_skipped"), 1);
    assert!(!state.has_scoped_route(t.group, t.c.id));
    assert_eq!(log(&t.c, t.group).await.len(), 4);
    state.retry_removal_notices().await;
    wait_for("the retried removal notice", &t.c, || {
        t.c.node().status()["group_only_exchange"]["routes"] == 0
    })
    .await;
    assert_eq!(log(&t.c, t.group).await, log(&t.b, t.group).await);
    state.retry_removal_notices().await;
    assert_eq!(t.b.events_named("group_removal_notice").len(), 1);
    assert!(live_rows_for(&t.b, &t.c).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invitation_removal_retries_discard_failed_blocked_readded_and_restarted_work() {
    enum Change {
        Disconnect,
        Block,
        Readd,
        Restart,
    }
    for change in [
        Change::Disconnect,
        Change::Block,
        Change::Readd,
        Change::Restart,
    ] {
        let mut t = secured_trio().await;
        t.b.node().state.skip_next_removal_notice();
        ok(
            &t.b,
            Request::GroupRemove {
                group: t.group,
                member: t.c.id,
            },
        )
        .await;
        assert_eq!(dropped(&t.b, "removal_notice_skipped"), 1);
        match change {
            Change::Disconnect => {
                t.c.stop().await;
                wait_for("closed removal link", &t.b, || {
                    t.b.node().state.links.live_hop(t.c.addr).is_none()
                })
                .await;
            }
            Change::Block => {
                ok(&t.b, Request::ContactBlock { contact: t.c.id }).await;
            }
            Change::Readd => {
                t.b.node()
                    .state
                    .group_operation_raw(
                        Some(t.group),
                        crate::groups::Operation::Write(pathweft_core::group::EventBody::Add {
                            identity: t.c.key,
                            replaces: None,
                            label: String::new(),
                        }),
                    )
                    .await
                    .unwrap();
                assert!(t.b.node().state.scoped_authorized(t.group, t.c.id).is_ok());
            }
            Change::Restart => {
                t.b.stop().await;
                start(&mut t.b, &[&t.a], true).await;
            }
        }
        let skipped = dropped(&t.b, "removal_notice_skipped");
        let state = &t.b.node().state;
        state.retry_removal_notices().await;
        let expected = skipped + u64::from(!matches!(change, Change::Restart));
        assert_eq!(dropped(&t.b, "removal_notice_skipped"), expected);
        state.retry_removal_notices().await;
        assert_eq!(dropped(&t.b, "removal_notice_skipped"), expected);
        assert!(t.b.events_named("group_removal_notice").is_empty());
    }
}
