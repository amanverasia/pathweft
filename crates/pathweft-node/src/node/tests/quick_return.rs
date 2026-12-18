//! E-56: when a contact is back in reach, what waits for them goes out at once and not after the
//! rest of its pause.
use super::*;
use pathweft_core::link::LinkBinding;

const HOUR: u64 = 60 * 60 * 1000;

/// Two contacts with discovery on and no link between them. A has looked for B in vain.
async fn out_of_reach() -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_with(&[&b], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    let destination = b.id;
    for _ in 0..2 {
        let search = Input::Want { destination };
        let failed = a.node().state.discover(search).await.failed;
        assert_eq!(failed, [destination]);
        sleep(Duration::from_millis(1100)).await;
    }
    (a, b)
}

/// The next try of these messages is an hour away, and the worker knows it.
async fn pause(peer: &Peer, ids: &[Uuid]) {
    let state = &peer.node().state;
    let at = outbox::now_ms().unwrap() + HOUR;
    for id in ids {
        state.outbox.lock().unwrap().set_next_attempt_ms(*id, at);
    }
    state.outbox_wake.notify_one();
    sleep(Duration::from_millis(300)).await;
}

async fn link(a: &Peer, b: &Peer) {
    for (node, peer) in [(a, b), (b, a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::Ble,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_messages_go_out_when_their_contact_is_back() {
    let (mut a, mut b) = out_of_reach().await;
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push(queue_text(a.node(), b.id).await);
    }
    let answer = queue_text(b.node(), a.id).await;
    pause(&a, &sent).await;
    pause(&b, &[answer]).await;
    link(&a, &b).await;
    for id in &sent {
        wait_for_outbox_30(a.node(), *id, "delivered").await;
    }
    // B answered A's search, so it has a path to A as well.
    wait_for_outbox_30(b.node(), answer, "delivered").await;
    let received: Vec<_> = {
        let inbox = b.node().state.inbox.lock().unwrap();
        inbox.personal_index().unwrap().map(|row| row.1).collect()
    };
    assert_eq!(received, sent, "in the order in which they were written");
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn a_path_that_keeps_breaking_does_not_turn_the_pauses_off() {
    let (mut a, mut b) = out_of_reach().await;
    let id = queue_text(a.node(), b.id).await;
    let paused = |a: &Peer| {
        let outbox = a.node().state.outbox.lock().unwrap();
        // The message itself expires after a minute.
        outbox.wait_ms(outbox::now_ms().unwrap()).unwrap() > 30_000
    };
    pause(&a, &[id]).await;
    assert!(paused(&a));
    let reached = [b.id];
    a.node()
        .state
        .contacts_reached(&[Identity::generate().unwrap().id()]);
    assert!(paused(&a), "somebody else was found");
    a.node().state.contacts_reached(&reached);
    assert!(!paused(&a));
    pause(&a, &[id]).await;
    a.node().state.contacts_reached(&reached);
    assert!(paused(&a), "again within five seconds");
    a.stop().await;
    b.stop().await;
}

/// Nobody is searched for without a reason: not a blocked contact, and not one with a route that
/// was set by hand.
#[tokio::test]
async fn only_contacts_with_waiting_messages_are_searched_for() {
    let (mut a, mut b, c, d) = (
        Peer::new("A"),
        Peer::new("B"),
        Peer::new("C"),
        Peer::new("D"),
    );
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b, &c, &d], &[], true).await;
    let waiting = |a: &Peer| a.node().state.waiting_contacts().collect::<Vec<_>>();
    assert!(waiting(&a).is_empty());
    for to in [c.id, d.id, b.id, c.id] {
        queue_text(a.node(), to).await;
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(waiting(&a), [c.id, d.id, b.id]);
    let route = Request::Route {
        to: d.id,
        via: d.addr,
        expected_peer: None,
    };
    assert!(a.node().request(route).await.ok);
    assert_eq!(waiting(&a), [c.id, b.id]);
    a.node().state.contact_block(c.id).await.unwrap();
    assert_eq!(waiting(&a), [b.id]);
    a.stop().await;
    b.stop().await;
}

/// E-58: a message must not overtake the answer that opens its path, because the neighbour would
/// not know the path yet. So a frame has its place in the link's queue before anybody else can use
/// what the state machine decided.
#[tokio::test]
async fn frames_queue_in_the_order_of_the_decisions() {
    let mut a = Peer::new("a");
    start_peer_config(&mut a, |cfg| {
        cfg.protected_links = true;
        cfg.discovery = true;
    })
    .await;
    let state = &a.node().state;
    let (tx, mut queue) = mpsc::channel(4);
    let context = LinkContext::new(LinkBinding::for_test(1));
    let handle = OutboundHandle::new(state.links.next_link_id(), None, tx, IO_TIMEOUT, context);
    let slot = "127.0.0.1:47101";
    state
        .links
        .bind_adapter(slot.into(), handle.clone())
        .unwrap();
    let kind = DiscoveryLinkKind::Ble;
    let (link, _) = state
        .register_adapter_discovery_link(slot, kind, None, handle.id())
        .unwrap();
    let kind = LinkKind::Ble;
    let handshake = None;
    let up = Input::LinkUp {
        link,
        kind,
        handshake,
    };
    let stepped = state.step(up);
    assert!(queue.try_recv().is_ok(), "the greeting still waits");
    assert_eq!(stepped.sending.len(), 1);
    a.stop().await;
}
