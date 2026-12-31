//! E-64: after a contact accepts an invitation, the creator's membership copy for that new member
//! (an outbox entry of kind `group_log`) must be confirmed. Seen on three virtual phones on 16
//! December 2026: the copy reached the new member before the member's own join was saved, and it
//! was sent again 29 times in 12.5 minutes without ever being confirmed.
//!
//! E-65: the same for a copy that the member refuses by its hourly limit for the sender.
use super::*;

const SPACING: Duration = Duration::from_millis(groupnet::EXCHANGE_INTERVAL_MS);

/// Forward secrecy on, with discovery over the private adapter sockets as on a phone's Bluetooth
/// link (personal peers cannot prove an identity on a fixed route). What failed there is the
/// forward-secret receive of the copy, which is the same over any Protected Link.
async fn start(peer: &mut Peer, contacts: &[&Peer]) {
    let config = Config {
        name: peer.name.clone(),
        identity: peer.dir.0.join("identity.json"),
        control_socket: peer.dir.0.join("control.sock"),
        listen: peer.addr,
        relay: false,
        contacts: contacts.iter().map(|other| other.key).collect(),
        routes: Vec::new(),
        links: Vec::new(),
        discovery: true,
        powered: true,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds: None,
        forward_secrecy: true,
        strict_contacts: Vec::new(),

        public_relay: false,
        adapter_socket: Some(peer.dir.0.join("adapter.sock")),
        nearby: false,
    };
    let events = peer.events.clone();
    peer.node = Some(
        Node::start(
            config,
            Arc::new(move |value| events.lock().unwrap().push(value)),
        )
        .await
        .unwrap(),
    );
}

/// Connect the private adapter sockets with the same raw byte pipe as the Bluetooth adapters.
async fn bluetooth_pipe(a: &Peer, b: &Peer) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncWriteExt;
    let attach = async |peer: &Peer, role, slot: &str| {
        let mut stream = tokio::net::UnixStream::connect(peer.dir.0.join("adapter.sock"))
            .await
            .unwrap();
        let body = serde_json::to_vec(&crate::AdapterAttach {
            adapter: 1,
            role,
            kind: DiscoveryLinkKind::Ble,
            slot: slot.to_owned(),
            expected_peer: None,
            transport: None,
        })
        .unwrap();
        stream.write_u32(body.len() as u32).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream
    };
    let mut left = attach(a, AdapterRole::Initiator, "127.0.0.1:47201").await;
    let mut right = attach(b, AdapterRole::Responder, "127.0.0.1:47202").await;
    tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut left, &mut right).await;
    })
}

async fn request(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

async fn wait_for(limit: Duration, mut ready: impl FnMut() -> bool) -> bool {
    timeout(limit, async {
        while !ready() {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .is_ok()
}

/// Let the next invitation exchange through at once (the tests' usual pacing shortcut).
fn step(peers: &[&Peer]) {
    for peer in peers {
        peer.node()
            .state
            .invitations
            .advance_pacing_for_test(SPACING);
    }
}

/// The message IDs of the membership copies `owner` queued for `member`.
fn copies_for(owner: &Peer, member: &Peer) -> Vec<String> {
    owner
        .events_named("queued")
        .into_iter()
        .filter(|event| {
            event["details"]["kind"] == "group_log"
                && event["details"]["recipient"] == json!(member.id)
        })
        .map(|event| event["details"]["message_id"].as_str().unwrap().to_owned())
        .collect()
}

fn confirmed(owner: &Peer, member: &Peer, id: &str) -> bool {
    owner
        .events_named("delivery_confirmed")
        .iter()
        .any(|event| {
            event["details"]["message_id"] == id
                && event["details"]["recipient"] == json!(member.id)
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_creators_copy_of_the_add_is_confirmed_when_it_reaches_the_invitee_before_the_join() {
    copy_before_the_join_is_confirmed(false).await;
}

/// The same with a session that already carried messages, as on phones whose owners chatted before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_copy_is_confirmed_also_after_the_two_had_chatted() {
    copy_before_the_join_is_confirmed(true).await;
}

/// Two contacts with forward-secret sessions both ways.
async fn pair(chatted_first: bool) -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("a"), Peer::new("b"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let _pipe = bluetooth_pipe(&a, &b).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    // Each side holds the other's hello, so A seals its copies for B on a forward-secret session.
    assert!(
        wait_for(Duration::from_secs(30), || {
            [(&a, &b), (&b, &a)].iter().all(|(me, other)| {
                let sessions = me.node().state.sessions.as_ref().unwrap();
                sessions.view(other.id).peer_speaks_protocol
            })
        })
        .await,
        "the hellos were not exchanged"
    );
    if chatted_first {
        for (from, to) in [(&a, &b), (&b, &a)] {
            let id = queue_text(from.node(), to.id).await;
            wait_for_outbox_30(from.node(), id, "delivered").await;
        }
    }
    (a, b)
}

/// A creates a group and invites B, and B holds the invitation ready to accept: the group, the
/// offer and the add event that B accepts.
async fn ready_invitation(a: &Peer, b: &Peer) -> (NodeId, Uuid, String) {
    let created = request(
        a,
        Request::GroupCreate {
            name: "Camp".into(),
            channel: "test.groups".parse().unwrap(),
        },
    )
    .await;
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    let invited = request(
        a,
        Request::GroupInvite {
            group,
            contact: Some(b.id),
            card: None,
            label: String::new(),
            via: None,
            lifetime_ms: None,
        },
    )
    .await;
    let offer: Uuid = serde_json::from_value(invited["offer"].clone()).unwrap();
    // B receives the offer and fetches its proof until it can be accepted.
    let mut row = Value::Null;
    for _ in 0..40 {
        step(&[a, b]);
        a.node().state.invitation_pass().await;
        step(&[a, b]);
        b.node().state.invitation_pass().await;
        let rows = request(b, Request::GroupInvitations).await;
        if let Some(ready) = rows["invitations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["offer"] == json!(offer) && row["phase"] == "ready")
        {
            row = ready.clone();
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    let add = row["add_event_id"]
        .as_str()
        .unwrap_or_else(|| panic!("B never had the invitation ready: {row}"))
        .to_owned();
    (group, offer, add)
}

async fn copy_before_the_join_is_confirmed(chatted_first: bool) {
    let (a, b) = pair(chatted_first).await;
    let (group, offer, add) = ready_invitation(&a, &b).await;

    // B's join waits at B's transaction lock for the group, while A publishes the add and its
    // outbox sends the copy for B. A payload for a group that B does not hold yet is dropped
    // before that lock, so the copy reaches B first, as it did on the phones on its own.
    let join_held = b.node().state.groups.hold_lock(group).await;
    step(&[&a, &b]);
    let accepting = b.node().request(Request::GroupInviteAccept {
        group,
        offer,
        add_event_id: Some(add),
    });
    let copy_first = async {
        let reached = wait_for(Duration::from_secs(20), || {
            b.node().status()["group_network"]["dropped"]["unknown_group"]
                .as_u64()
                .unwrap_or(0)
                >= 1
        })
        .await;
        assert!(
            reached,
            "A's copy did not reach B before the join: {}",
            b.node().status()["group_network"]
        );
        // The copy for B is a forward-secret one, and it is still waiting for its receipt.
        let copies = copies_for(&a, &b);
        assert_eq!(copies.len(), 1, "{copies:?}");
        let id: Uuid = copies[0].parse().unwrap();
        assert!(
            a.node()
                .state
                .outbox
                .lock()
                .unwrap()
                .group_entry_for_receipt(id, b.id)
                .is_some_and(|entry| entry.has_secure_inner()),
            "A's copy for B is not a waiting Secure group copy"
        );
        drop(join_held);
    };
    let (accepted, ()) = tokio::join!(accepting, copy_first);
    assert!(accepted.ok, "{:?}", accepted.error);
    assert!(
        wait_for(Duration::from_secs(20), || b
            .node()
            .state
            .groups
            .knows_group(group))
        .await,
        "B's join did not finish"
    );
    assert_eq!(
        request(&a, Request::GroupShow { group, start: 0 }).await["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Within the product's normal times: the 10-second receipt wait, one receipt query, then the
    // first resends after 1, 2, 4 and 8 seconds (outbox recovery). Before the fix it never was.
    let copies = copies_for(&a, &b);
    let done = wait_for(Duration::from_secs(45), || {
        copies.iter().all(|id| confirmed(&a, &b, id))
    })
    .await;
    assert!(
        done,
        "A's copy for B was not confirmed.\nA's outbox: {}\nB's receipt answers: {:?}\nB: {}",
        a.node().state.outbox.lock().unwrap().list()["entries"],
        b.events_named("receipt_requested"),
        b.node().status()["group_network"]
    );
    // A confirmed group copy leaves the outbox by itself (D-23).
    assert!(
        a.node().state.outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["kind"] != "group_log"),
        "{}",
        a.node().state.outbox.lock().unwrap().list()
    );
}

/// E-65: B refuses a membership copy from A because A used up its hourly allowance of event
/// batches for the group at B (as in a long catch-up). Once the hour allows it again, a resend of
/// that same sealed copy is read and confirmed. Before the fix B used up the copy's forward-secret
/// key on the refusal, so every resend was a duplicate that B could not read, and the copy was
/// never confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_refused_by_the_hourly_limit_is_confirmed_once_the_limit_allows_it() {
    let (a, b) = pair(true).await;
    let (group, offer, add) = ready_invitation(&a, &b).await;
    step(&[&a, &b]);
    let accepted = b
        .node()
        .request(Request::GroupInviteAccept {
            group,
            offer,
            add_event_id: Some(add),
        })
        .await;
    assert!(accepted.ok, "{:?}", accepted.error);
    assert!(
        wait_for(Duration::from_secs(20), || b
            .node()
            .state
            .groups
            .knows_group(group))
        .await,
        "B's join did not finish"
    );
    let earlier = copies_for(&a, &b);
    assert!(
        wait_for(Duration::from_secs(45), || earlier
            .iter()
            .all(|id| confirmed(&a, &b, id)))
        .await,
        "A's copies for B after the join were not confirmed: {}",
        a.node().state.outbox.lock().unwrap().list()["entries"]
    );

    let limited = |peer: &Peer| {
        peer.node().status()["group_network"]["dropped"]["rate_limit"]
            .as_u64()
            .unwrap_or(0)
    };
    assert_eq!(limited(&b), 0);
    b.node()
        .state
        .groups
        .use_up_event_allowance(group, a.id, true);
    request(
        &a,
        Request::GroupPromote {
            group,
            member: b.id,
        },
    )
    .await;
    assert!(
        wait_for(Duration::from_secs(20), || limited(&b) >= 1).await,
        "B did not refuse A's copy: {}",
        b.node().status()["group_network"]
    );
    // The promotion's copy, and any other copy A queued for B since.
    let copies: Vec<String> = copies_for(&a, &b)
        .into_iter()
        .filter(|id| !earlier.contains(id))
        .collect();
    let waiting = |id: &String| {
        a.node()
            .state
            .outbox
            .lock()
            .unwrap()
            .group_entry_for_receipt(id.parse().unwrap(), b.id)
            .is_some_and(|entry| entry.has_secure_inner())
    };
    assert!(
        copies.iter().any(waiting),
        "no Secure copy of A for B is waiting: {copies:?}\n{}",
        a.node().state.outbox.lock().unwrap().list()["entries"]
    );
    // The hour is over.
    b.node()
        .state
        .groups
        .use_up_event_allowance(group, a.id, false);

    // The 10-second receipt wait, one receipt query, then the first resends (outbox recovery).
    let done = wait_for(Duration::from_secs(45), || {
        copies.iter().all(|id| confirmed(&a, &b, id))
    })
    .await;
    assert!(
        done,
        "A's copy for B was not confirmed.\nA's outbox: {}\nB's receipt answers: {:?}\nB: {}",
        a.node().state.outbox.lock().unwrap().list()["entries"],
        b.events_named("receipt_requested"),
        b.node().status()["group_network"]
    );
    let members = request(&b, Request::GroupShow { group, start: 0 }).await["members"].clone();
    let me = members
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["member"] == json!(b.id))
        .unwrap_or_else(|| panic!("B is not a member: {members}"))
        .clone();
    assert_eq!(
        me["role"], "admin",
        "B does not hold the promotion: {members}"
    );
}
