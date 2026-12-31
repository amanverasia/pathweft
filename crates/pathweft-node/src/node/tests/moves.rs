//! Step 3 ("Movement"): recent outgoing and incoming own-text and check moves in the
//! owner's full `network` view.
use super::group_messages::{group_of, send, start, wait_delivered};
use super::internet_chat::{now, services, wait_for};
use super::network_view::link;
use super::*;
use crate::internet::publisher::MessageStatus;
use crate::internet::service::chat_relay::{Mock, settings};
use crate::node::network_view::MoveOver;
use pathweft_core::link::LinkAuthConfig;

async fn network_view(peer: &Peer) -> Value {
    let reply = peer
        .node()
        .request(Request::Network {
            after: None,
            contact: None,
            watching: false,
            start: 0,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()
}

async fn person_view(peer: &Peer, contact: &Peer) -> Value {
    let reply = peer
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(contact.id),
            watching: false,
            start: 0,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()
}

async fn outbox_row(peer: &Peer, id: Uuid) -> Value {
    let reply = peer.node().request(Request::Outbox).await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == json!(id))
        .cloned()
        .expect("outbox entry for id")
}

fn moves_of(view: &Value) -> Vec<Value> {
    view["moves"].as_array().unwrap().clone()
}

fn lately_confirmed(view: &Value) -> Vec<Value> {
    view["lately"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["what"] == "confirmed")
        .cloned()
        .collect()
}

async fn until_moves(peer: &Peer, count: usize, what: &str) -> Vec<Value> {
    for _ in 0..300 {
        let view = network_view(peer).await;
        let moves = moves_of(&view);
        if moves.len() >= count {
            return moves;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: {}", network_view(peer).await);
}

async fn link_with_kind(a: &Peer, b: &Peer, kind: DiscoveryLinkKind) {
    for (node, peer) in [(a, b), (b, a)] {
        let up = Request::LinkUp {
            address: peer.addr,
            kind,
            expected_peer: None,
        };
        assert!(node.node().request(up).await.ok);
    }
}

fn assert_move_keys_and_privacy(moves: &[Value], forbidden: &[String]) {
    let allowed = ["at_ms", "contact", "dir", "over", "test"];
    for row in moves {
        let object = row.as_object().unwrap();
        for key in object.keys() {
            assert!(
                allowed.contains(&key.as_str()),
                "unexpected key {key}: {row}"
            );
        }
    }
    let serialized = json!(moves).to_string();
    for secret in forbidden {
        assert!(
            !serialized.contains(secret),
            "moves leaked {secret}: {serialized}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_discovered_and_fixed_routes_record_out_then_in_with_exact_over() {
    // 1. Discovered Bluetooth route through a relay.
    let (mut a, mut b, mut relay) = (Peer::new("A"), Peer::new("B"), Peer::new("R"));
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let moves = until_moves(&a, 2, "bluetooth out and in").await;
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("bluetooth"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("bluetooth"), &json!(false))
    );
    assert_eq!(moves[0]["contact"], json!(b.id));
    assert_eq!(moves[1]["contact"], json!(b.id));
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    assert!(person_view(&a, &b).await.get("moves").is_none());
    assert_move_keys_and_privacy(
        &moves,
        &[
            id.to_string(),
            "durable private".to_owned(),
            a.id.to_string(),
            relay.id.to_string(),
        ],
    );
    for peer in [&mut a, &mut b, &mut relay] {
        peer.stop().await;
    }

    // 2. Discovered direct Wi-Fi route.
    let (mut a, mut b) = (Peer::new("A_wifi"), Peer::new("B_wifi"));
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link_with_kind(&a, &b, DiscoveryLinkKind::DirectWifi).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let moves = until_moves(&a, 2, "direct_wifi out and in").await;
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("direct_wifi"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("direct_wifi"), &json!(false))
    );
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    assert!(person_view(&a, &b).await.get("moves").is_none());
    assert_move_keys_and_privacy(
        &moves,
        &[
            id.to_string(),
            "durable private".to_owned(),
            a.id.to_string(),
        ],
    );
    for peer in [&mut a, &mut b] {
        peer.stop().await;
    }

    // 3. Fixed manual route (both queued and direct send).
    let (mut a, mut b) = (Peer::new("A_fixed"), Peer::new("B_fixed"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let queued_id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), queued_id, "delivered").await;
    let moves = until_moves(&a, 2, "fixed queued out and in").await;
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("fixed"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("fixed"), &json!(false))
    );
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());

    let direct = a
        .node()
        .request(Request::Send {
            reply: None,
            to: b.id,
            message: "direct fixed secret".into(),
            timeout_ms: 3000,
            channel: None,
        })
        .await;
    assert!(direct.ok, "{:?}", direct.error);
    let direct_id = direct.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let moves = until_moves(&a, 4, "fixed direct out and in").await;
    assert_eq!(moves.len(), 4, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("fixed"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("fixed"), &json!(false))
    );
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    assert!(person_view(&a, &b).await.get("moves").is_none());
    assert_move_keys_and_privacy(
        &moves,
        &[
            queued_id.to_string(),
            direct_id,
            "durable private".to_owned(),
            "direct fixed secret".to_owned(),
            a.id.to_string(),
        ],
    );
    for peer in [&mut a, &mut b] {
        peer.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_relay_records_single_out_and_in_and_ignores_hello() {
    let (mut a, mut b) = (Peer::new("A_net"), Peer::new("B_net"));
    a.start_custom(vec![b.key], vec![], true).await;
    b.start_custom(vec![a.key], vec![], true).await;
    let relays = [Mock::new().await, Mock::new().await];
    let (mut sender, mut receiver) = services(&a, &b, &relays, now);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| {
        a.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
            && b.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    wait_for(|| !a.events_named("delivery_confirmed").is_empty()).await;
    assert!(moves_of(&network_view(&a).await).is_empty());

    // Pause the receiver while publishing to both relays so repeated syncs verify single `out`.
    receiver.stop().await;
    let id = queue_text(a.node(), b.id).await;
    sender.sync().await.unwrap();
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::WaitingForRecipient
    );
    sender.sync().await.unwrap();
    let out_only = moves_of(&network_view(&a).await);
    assert_eq!(out_only.len(), 1, "{out_only:?}");
    assert_eq!(
        (
            &out_only[0]["dir"],
            &out_only[0]["over"],
            &out_only[0]["test"]
        ),
        (&json!("out"), &json!("internet"), &json!(false))
    );
    assert_eq!(out_only[0]["contact"], json!(b.id));

    receiver
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    wait_for(|| owner_state(a.node(), id) == "delivered").await;
    sender.sync().await.unwrap();
    until_moves(&a, 2, "internet out and in").await;
    sleep(Duration::from_millis(100)).await;
    let moves = moves_of(&network_view(&a).await);
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("internet"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("internet"), &json!(false))
    );
    assert_eq!(moves[0]["contact"], json!(b.id));
    assert_eq!(moves[1]["contact"], json!(b.id));
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    assert_move_keys_and_privacy(
        &moves,
        &[
            id.to_string(),
            "durable private".to_owned(),
            a.id.to_string(),
            relays[0].url(),
            relays[1].url(),
        ],
    );
    receiver.stop().await;
    sender.stop().await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn moves_are_bounded_at_20_and_keep_order_when_clock_goes_backwards() {
    let (mut a, b) = (Peer::new("A_cap"), Peer::new("B_cap"));
    a.start_with(&[&b], &[], false).await;
    for i in 0..25u64 {
        a.node().state.view.moved_in_at(
            Uuid::new_v4(),
            b.id,
            1_000_000 - i * 1_000,
            Some(MoveOver::Fixed),
            false,
        );
    }
    let moves = moves_of(&network_view(&a).await);
    assert_eq!(moves.len(), 20, "{moves:?}");
    let times: Vec<u64> = moves
        .iter()
        .map(|row| row["at_ms"].as_u64().unwrap())
        .collect();
    let expected: Vec<u64> = (5..25u64).rev().map(|i| 1_000_000 - i * 1_000).collect();
    assert_eq!(times, expected);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocked_and_removed_contacts_are_omitted_from_moves() {
    let (mut a, mut b, mut c) = (Peer::new("A_vis"), Peer::new("B_vis"), Peer::new("C_vis"));
    start(&mut a, &[&b, &c]).await;
    start(&mut b, &[&a]).await;
    start(&mut c, &[&a]).await;
    let id_b = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id_b, "delivered").await;
    let id_c = queue_text(a.node(), c.id).await;
    wait_for_outbox_30(a.node(), id_c, "delivered").await;
    assert_eq!(until_moves(&a, 4, "moves for B and C").await.len(), 4);

    a.node().state.contact_block(b.id).await.unwrap();
    let after_block = moves_of(&network_view(&a).await);
    assert_eq!(after_block.len(), 2, "{after_block:?}");
    assert!(after_block.iter().all(|row| row["contact"] == json!(c.id)));

    a.node().state.contacts.write().unwrap().remove(&c.id);
    assert!(moves_of(&network_view(&a).await).is_empty());
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_send_and_duplicate_receipt_do_not_add_second_row() {
    // Duplicate receipt envelope and repeated direct accept_receipt.
    let (mut a, mut b) = (Peer::new("A_dup"), Peer::new("B_dup"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let id = queue_text(a.node(), b.id).await;
    wait_for_outbox_30(a.node(), id, "delivered").await;
    assert_eq!(until_moves(&a, 2, "initial out and in").await.len(), 2);

    let dup_receipt = b
        .node()
        .state
        .identity
        .seal(a.key, Payload::Receipt { message_id: id })
        .unwrap();
    a.node()
        .state
        .received_on_over(dup_receipt, None, Some(MoveOver::Fixed))
        .await
        .unwrap();
    a.node()
        .state
        .accept_receipt_over(id, b.id, Uuid::new_v4(), Some(MoveOver::Fixed))
        .unwrap();
    a.node().state.view.moved_out(
        id,
        b.id,
        outbox::now_ms().unwrap().saturating_add(1),
        Some(MoveOver::Fixed),
        false,
    );
    assert_eq!(moves_of(&network_view(&a).await).len(), 2);
    a.stop().await;
    b.stop().await;

    // Repeated send through `redeliver` after the first leave adds no second `out` row.
    let (mut a, b) = (Peer::new("A_resend"), Peer::new("B_sink"));
    let sink = TcpListener::bind(b.addr).await.unwrap();
    let accept_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = sink.accept().await {
            if let Ok(link) =
                ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None)).await
            {
                held.push(link);
            }
        }
    });
    start(&mut a, &[&b]).await;
    let id = queue_text(a.node(), b.id).await;
    let first = until_moves(&a, 1, "first out before redeliver").await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        (&first[0]["dir"], &first[0]["over"]),
        (&json!("out"), &json!("fixed"))
    );
    timeout(Duration::from_secs(5), async {
        while owner_state(a.node(), id) == "queued" {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let entry = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .internet_rows()
        .find(|row| row.message_id() == id)
        .cloned()
        .unwrap();
    let _ = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .unconfirmed(entry.packet.id, outbox::Failure::WriteFailed);
    a.node()
        .state
        .redeliver(b.id, id, entry.packet, outbox::now_ms().unwrap(), None)
        .await
        .unwrap();
    assert!(!a.events_named("redelivery_sent").is_empty());
    let after = moves_of(&network_view(&a).await);
    assert_eq!(after.len(), 1, "{after:?}");
    accept_task.abort();
    let _ = accept_task.await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivery_check_channel_records_test_true_without_adding_to_lately() {
    let (mut a, mut b) = (Peer::new("A_chk"), Peer::new("B_chk"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let id = a
        .node()
        .state
        .check_queue(
            b.id,
            json!({"kind": "on", "tester": "23456789"}).to_string(),
            60_000,
        )
        .await
        .unwrap();
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let moves = until_moves(&a, 2, "check out and in").await;
    let view = network_view(&a).await;
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("fixed"), &json!(true))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("fixed"), &json!(true))
    );
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    assert!(lately_confirmed(&view).is_empty(), "{view}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test]
async fn unknown_arrival_way_omits_over() {
    let (mut a, b) = (Peer::new("A_unk"), Peer::new("B_unk"));
    a.start_with(&[&b], &[], false).await;
    let id = queue_text(a.node(), b.id).await;
    a.node()
        .state
        .accept_receipt(id, b.id, Uuid::new_v4())
        .unwrap();
    let moves = moves_of(&network_view(&a).await);
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["dir"], "in");
    assert_eq!(moves[0]["contact"], json!(b.id));
    assert_eq!(moves[0]["test"], false);
    assert!(moves[0].get("over").is_none(), "{moves:?}");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_messages_and_third_party_app_messages_add_no_moves() {
    let (mut a, mut b) = (Peer::new("A_none"), Peer::new("B_none"));
    start(&mut a, &[&b]).await;
    start(&mut b, &[&a]).await;
    let group = group_of(&a, &[&b]).await;
    let message = send(&a, group, "group hello").await;
    wait_delivered(&a, group, &message, 1).await;

    let other: AppChannel = "com.example.other".parse().unwrap();
    let queued = a
        .node()
        .state
        .queue_app_text(other.clone(), b.id, "app queued".into(), Some(60_000), None)
        .await
        .unwrap();
    let queued_id: Uuid = queued["message_id"].as_str().unwrap().parse().unwrap();
    wait_for_outbox_30(a.node(), queued_id, "delivered").await;

    let direct = a
        .node()
        .request(Request::Send {
            reply: None,
            channel: Some(other),
            to: b.id,
            message: "app direct".into(),
            timeout_ms: 3000,
        })
        .await;
    assert!(direct.ok, "{:?}", direct.error);

    sleep(Duration::from_millis(100)).await;
    let a_moves = moves_of(&network_view(&a).await);
    let b_moves = moves_of(&network_view(&b).await);
    assert!(a_moves.is_empty(), "a_moves={a_moves:?}");
    assert!(b_moves.is_empty(), "b_moves={b_moves:?}");
    a.stop().await;
    b.stop().await;
}

async fn wait_for_route(peer: &Peer, destination: NodeId) {
    timeout(Duration::from_secs(20), async {
        loop {
            let _ = peer
                .node()
                .request(Request::Network {
                    after: None,
                    contact: None,
                    watching: true,
                    start: 0,
                })
                .await;
            if peer
                .node()
                .state
                .discovery
                .as_ref()
                .is_some_and(|rt| rt.engine.lock().unwrap().has_route(destination))
            {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("route discovered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_connect_on_resend_does_not_record_left_and_real_send_does() {
    // Discovered Scenario B: mailbox deposit fails so entry.left stays None, then a
    // resend hits Opened::ConnectFailed on a dead relay. Must not emit `out` or mark seen.
    let (mut a, mut b, mut relay) = (Peer::new("A_scB"), Peer::new("B_scB"), Peer::new("R_scB"));
    relay.start_with(&[], &[], true).await;
    b.start_with(&[&a], &[], true).await;
    a.start_with(&[&b], &[], true).await;
    link(&a, &relay).await;
    link(&b, &relay).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    wait_for_route(&a, b.id).await;

    let dead_relay = MailboxRelay {
        address: Some(crate::test_ports::free_loopback_addr()),
        public_key: Identity::generate().unwrap().public_key(),
    };
    let queued = a
        .node()
        .request(Request::QueueMailbox {
            reply: None,
            to: b.id,
            message: "scenario b".into(),
            relay: dead_relay,
            label: Uuid::new_v4(),
            ttl_ms: 120_000,
            channel: None,
        })
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    let id: Uuid = queued.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    wait_for_outbox_30(a.node(), id, "unconfirmed").await;
    let packet = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .ready(outbox::now_ms().unwrap() + 60_000)
        .unwrap()
        .expect("unconfirmed mailbox entry ready")
        .packet;

    // Stop the relay without dropping `a`'s cached route so `open_discovered` returns ConnectFailed.
    relay.stop().await;
    let now_ms = outbox::now_ms().unwrap();
    a.node()
        .state
        .redeliver(b.id, id, packet.clone(), now_ms, None)
        .await
        .unwrap();
    let after_fail = moves_of(&network_view(&a).await);
    assert!(
        after_fail.is_empty(),
        "discovered ConnectFailed recorded bogus move: {after_fail:?}"
    );
    assert_eq!(
        outbox_row(&a, id).await["last_redelivery_error"],
        "redelivery_send_failed"
    );
    for peer in [&a, &b] {
        assert!(
            peer.node()
                .request(Request::LinkDown {
                    address: relay.addr,
                })
                .await
                .ok
        );
    }

    // Now connect `a` directly to `b` over LAN and resend: the real departure must appear once.
    link_with_kind(&a, &b, DiscoveryLinkKind::Lan).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    wait_for_route(&a, b.id).await;
    a.node()
        .state
        .redeliver(b.id, id, packet, outbox::now_ms().unwrap(), None)
        .await
        .unwrap();
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let after_ok = until_moves(&a, 2, "real discovered resend out and in").await;
    assert_eq!(after_ok.len(), 2, "{after_ok:?}");
    assert_eq!(
        (
            &after_ok[0]["dir"],
            &after_ok[0]["over"],
            &after_ok[0]["test"]
        ),
        (&json!("in"), &json!("lan"), &json!(false))
    );
    assert_eq!(
        (
            &after_ok[1]["dir"],
            &after_ok[1]["over"],
            &after_ok[1]["test"]
        ),
        (&json!("out"), &json!("lan"), &json!(false))
    );
    a.stop().await;
    b.stop().await;

    // Fixed-route connect failure before `transmit` succeeds must not emit `out`.
    let (mut a_fix, mut b_dead) = (Peer::new("A_fixfail"), Peer::new("B_dead"));
    a_fix
        .start_custom(
            vec![b_dead.key],
            vec![Route {
                destination: b_dead.id,
                via: b_dead.addr,
                expected_peer: None,
            }],
            false,
        )
        .await;
    let fix_id = queue_text(a_fix.node(), b_dead.id).await;
    let fix_now = outbox::now_ms().unwrap();
    let fix_packet = {
        let mut outbox = a_fix.node().state.outbox.lock().unwrap();
        let entry = outbox
            .ready(fix_now + 30_000)
            .unwrap()
            .expect("fixed queued entry ready");
        assert_eq!(entry.message_id(), fix_id);
        // Simulate an unconfirmed entry with no prior departure (e.g., failed mailbox deposit).
        outbox.attempt(entry.packet.id, fix_now, None).unwrap();
        assert!(outbox.begin_transmission(entry.packet.id, fix_now).unwrap());
        outbox
            .unconfirmed(entry.packet.id, outbox::Failure::WriteFailed)
            .unwrap();
        entry.packet
    };
    a_fix
        .node()
        .state
        .redeliver(
            b_dead.id,
            fix_id,
            fix_packet.clone(),
            outbox::now_ms().unwrap(),
            None,
        )
        .await
        .unwrap();
    let fix_moves = moves_of(&network_view(&a_fix).await);
    assert!(
        fix_moves.is_empty(),
        "fixed connect failure recorded bogus move: {fix_moves:?}"
    );
    assert_eq!(
        outbox_row(&a_fix, fix_id).await["last_redelivery_error"],
        "redelivery_send_failed"
    );
    // Once `b_dead` comes up on the fixed route, pre-existing D-56 already stamped `entry.left`,
    // so no later `out` is recorded while the `in` confirmation still arrives.
    b_dead
        .start_custom(
            vec![a_fix.key],
            vec![Route {
                destination: a_fix.id,
                via: a_fix.addr,
                expected_peer: None,
            }],
            false,
        )
        .await;
    a_fix
        .node()
        .state
        .redeliver(
            b_dead.id,
            fix_id,
            fix_packet,
            outbox::now_ms().unwrap(),
            None,
        )
        .await
        .unwrap();
    wait_for_outbox_30(a_fix.node(), fix_id, "delivered").await;
    let after_fix_ok = until_moves(&a_fix, 1, "fixed resend confirmation").await;
    assert_eq!(after_fix_ok.len(), 1, "{after_fix_ok:?}");
    assert_eq!(
        (
            &after_fix_ok[0]["dir"],
            &after_fix_ok[0]["over"],
            &after_fix_ok[0]["test"]
        ),
        (&json!("in"), &json!("fixed"), &json!(false))
    );
    a_fix.stop().await;
    b_dead.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_with_unconfirmed_test_message_records_no_false_out() {
    let (mut a, mut b) = (Peer::new("A_scA"), Peer::new("B_scA"));
    let routes_a = vec![Route {
        destination: b.id,
        via: b.addr,
        expected_peer: None,
    }];
    let sink = TcpListener::bind(b.addr).await.unwrap();
    let accept_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = sink.accept().await {
            if let Ok(link) =
                ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None)).await
            {
                held.push(link);
            }
        }
    });
    a.start_custom(
        vec![b.key],
        vec![Route {
            destination: b.id,
            via: b.addr,
            expected_peer: None,
        }],
        false,
    )
    .await;
    let id = a
        .node()
        .state
        .check_queue(
            b.id,
            json!({"kind": "on", "tester": "23456789"}).to_string(),
            120_000,
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while owner_state(a.node(), id) == "queued" {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let packet = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .internet_rows()
        .find(|e| e.message_id() == id)
        .unwrap()
        .packet
        .clone();
    a.node()
        .state
        .outbox
        .lock()
        .unwrap()
        .unconfirmed(packet.id, outbox::Failure::WriteFailed)
        .unwrap();
    // Restart `a` while `b` is offline: `check_left` and `moves` are cleared.
    a.stop().await;
    accept_task.abort();
    let _ = accept_task.await;
    a.start_custom(vec![b.key], routes_a, false).await;

    a.node()
        .state
        .redeliver(b.id, id, packet.clone(), outbox::now_ms().unwrap(), None)
        .await
        .unwrap();
    let after_fail = moves_of(&network_view(&a).await);
    assert!(
        after_fail.is_empty(),
        "test resend after restart recorded bogus out: {after_fail:?}"
    );

    // Now bring `b` online and deliver the test message: only `in` may appear, never `out`.
    b.start_custom(
        vec![a.key],
        vec![Route {
            destination: a.id,
            via: a.addr,
            expected_peer: None,
        }],
        false,
    )
    .await;
    a.node()
        .state
        .redeliver(b.id, id, packet, outbox::now_ms().unwrap(), None)
        .await
        .unwrap();
    wait_for_outbox_30(a.node(), id, "delivered").await;
    let moves = until_moves(&a, 1, "test message confirmed after restart").await;
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("fixed"), &json!(true))
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_restart_with_half_published_text_records_no_second_out() {
    use crate::internet::{
        core_adapter::PeerRoute,
        journal::Store,
        publisher::Target,
        service::{InternetService, StaticRoutes},
    };
    use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
    use std::sync::atomic::AtomicU64;

    static CLOCK: AtomicU64 = AtomicU64::new(0);
    CLOCK.store(now(), Ordering::Relaxed);
    let clock = || CLOCK.load(Ordering::Relaxed);

    let (mut a, mut b) = (Peer::new("A_ihalf"), Peer::new("B_ihalf"));
    a.start_custom(vec![b.key], vec![], false).await;
    b.start_custom(vec![a.key], vec![], false).await;
    let relays = [Mock::new().await, Mock::new().await];
    relays[1].refusals.store(1, Ordering::Relaxed);

    let (ak, ap) = TransportMasterSecret::generate()
        .derive(a.id, Purpose::Pairwise(b.id), 1)
        .unwrap();
    let (bk, bp) = TransportMasterSecret::generate()
        .derive(b.id, Purpose::Pairwise(a.id), 1)
        .unwrap();
    let urls: Vec<String> = relays.iter().map(Mock::url).collect();
    let make_sender = |node: &Peer| {
        let routes = Arc::new(StaticRoutes {
            version: 1,
            group_copies: true,
            delay: 0,
            pairs: vec![(
                PeerRoute {
                    receiving_secret: ak.clone(),
                    sender_transport_key: bp,
                    sender_public_key: b.key,
                },
                Target {
                    recipient: bp,
                    signer: ak.clone(),
                    relays: urls.clone(),
                },
            )],
        });
        InternetService::new(
            node.node(),
            Store::new(&node.dir.0, *node.id.as_bytes()),
            routes,
            clock,
        )
    };
    let _ = (bk, ap);

    let id = queue_text(a.node(), b.id).await;
    let mut sender = make_sender(&a);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(relays[0].events.lock().unwrap().len(), 1);
    assert!(relays[1].events.lock().unwrap().is_empty());
    let first = moves_of(&network_view(&a).await);
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        (&first[0]["dir"], &first[0]["over"], &first[0]["test"]),
        (&json!("out"), &json!("internet"), &json!(false))
    );
    assert_eq!(
        sender.status().messages[&id],
        MessageStatus::WaitingForRecipient
    );

    // Stop sender AND restart node `a` so in-memory `moves` and `moves_out_seen` are wiped.
    sender.stop().await;
    a.stop().await;
    a.start_custom(vec![b.key], vec![], false).await;
    relays[1].refusals.store(0, Ordering::Relaxed);
    CLOCK.fetch_add(37, Ordering::Relaxed);

    let mut sender = make_sender(&a);
    sender
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();
    sender.sync().await.unwrap();
    assert_eq!(
        relays[1].events.lock().unwrap().len(),
        1,
        "second relay accepted after restart"
    );
    let after = moves_of(&network_view(&a).await);
    assert!(
        after.is_empty(),
        "second relay after restart recorded bogus out: {after:?}"
    );
    sender.stop().await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mailbox_moves_work_in_both_directions() {
    let (mut relay, mut a, mut b) = (Peer::new("R_mb"), Peer::new("A_mb"), Peer::new("B_mb"));
    start_peer_config(&mut relay, |cfg| {
        cfg.public_relay = true;
        cfg.mailbox = Some(MailboxConfig {
            max_wait_ms: 120_000,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        });
    })
    .await;

    let label_a = Uuid::new_v4();
    let label_b = Uuid::new_v4();
    let pickup_a = Identity::generate().unwrap();
    let pickup_b = Identity::generate().unwrap();
    let pickup_a_path = relay.dir.0.join("pickup_a.key");
    let pickup_b_path = relay.dir.0.join("pickup_b.key");
    storage::save_identity(&pickup_a_path, &pickup_a).unwrap();
    storage::save_identity(&pickup_b_path, &pickup_b).unwrap();
    for (label, key) in [
        (label_a, pickup_a.public_key()),
        (label_b, pickup_b.public_key()),
    ] {
        let registered = relay
            .node()
            .request(Request::RegisterMailbox {
                label,
                public_key: key,
            })
            .await;
        assert!(registered.ok, "{:?}", registered.error);
    }

    let relay_ref = MailboxRelay {
        address: Some(relay.addr),
        public_key: relay.key,
    };
    let (a_id, a_key, a_addr) = (a.id, a.key, a.addr);
    let b_key = b.key;
    start_peer_config(&mut a, |cfg| {
        cfg.forward_secrecy = true;
        cfg.contacts = vec![b_key];
        cfg.pickup = Some(PickupConfig {
            relay: relay_ref,
            identity: pickup_a_path,
            labels: vec![label_a],
        });
    })
    .await;
    // Start B briefly with a route to A so its hello reaches A (hellos record no moves),
    // then restart B with no route to A and pickup on label_b.
    start_peer_config(&mut b, |cfg| {
        cfg.forward_secrecy = true;
        cfg.contacts = vec![a_key];
        cfg.routes = vec![Route {
            destination: a_id,
            via: a_addr,
            expected_peer: None,
        }];
    })
    .await;
    timeout(Duration::from_secs(10), async {
        while !a
            .node()
            .state
            .sessions
            .as_ref()
            .unwrap()
            .view(b.id)
            .peer_speaks_protocol
        {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("a received b hello");
    assert!(moves_of(&network_view(&a).await).is_empty());

    b.stop().await;
    start_peer_config(&mut b, |cfg| {
        cfg.forward_secrecy = true;
        cfg.contacts = vec![a_key];
        cfg.pickup = Some(PickupConfig {
            relay: relay_ref,
            identity: pickup_b_path,
            labels: vec![label_b],
        });
    })
    .await;

    let queued = a
        .node()
        .request(Request::QueueMailbox {
            reply: None,
            to: b.id,
            message: "mail roundtrip".into(),
            relay: relay_ref,
            label: label_b,
            ttl_ms: 120_000,
            channel: None,
        })
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    let id: Uuid = queued.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let out_only = until_moves(&a, 1, "mailbox out").await;
    assert_eq!(out_only.len(), 1, "{out_only:?}");
    assert_eq!(
        (
            &out_only[0]["dir"],
            &out_only[0]["over"],
            &out_only[0]["test"]
        ),
        (&json!("out"), &json!("mailbox"), &json!(false))
    );
    assert_eq!(out_only[0]["contact"], json!(b.id));
    assert_eq!(owner_state(a.node(), id), "unconfirmed");

    // Wait for B to pick up A's mailbox copy and mint/store the secure receipt.
    let receipt_envelope = timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(ReceiptSlot::Stored(envelope)) =
                b.node().state.inbox.lock().unwrap().receipt_slot(a.id, id)
            {
                return envelope;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("b stored secure receipt for mailbox text");

    let deposit =
        crate::mailbox::Deposit::new(relay_ref, label_a, a.key, &receipt_envelope).unwrap();
    let wire = b.node().state.mailbox_transport(relay_ref).await.unwrap();
    let stored = crate::mailbox::protocol::deposit(
        wire,
        &deposit,
        outbox::now_ms().unwrap() + 120_000,
        120_000,
        &|| true,
    )
    .await
    .unwrap();
    assert_eq!(stored, crate::mailbox::DepositResult::Stored);

    wait_for_outbox_30(a.node(), id, "delivered").await;
    let moves = until_moves(&a, 2, "mailbox out and in").await;
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert_eq!(
        (&moves[0]["dir"], &moves[0]["over"], &moves[0]["test"]),
        (&json!("in"), &json!("mailbox"), &json!(false))
    );
    assert_eq!(
        (&moves[1]["dir"], &moves[1]["over"], &moves[1]["test"]),
        (&json!("out"), &json!("mailbox"), &json!(false))
    );
    assert_eq!(moves[0]["contact"], json!(b.id));
    assert_eq!(moves[1]["contact"], json!(b.id));
    assert!(moves[1]["at_ms"].as_u64().unwrap() <= moves[0]["at_ms"].as_u64().unwrap());
    a.stop().await;
    b.stop().await;
    relay.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_write_after_good_connection_still_records_out_once() {
    use std::os::unix::io::AsRawFd;

    let (mut a, b) = (Peer::new("A_rst"), Peer::new("B_rst"));
    let sink = TcpListener::bind(b.addr).await.unwrap();
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = sink.accept().await {
            let linger = libc::linger {
                l_onoff: 1,
                l_linger: 0,
            };
            // SAFETY: `stream.as_raw_fd()` refers to the open TCP socket owned by `stream`,
            // and `linger` is initialized for the lifetime of the call with its exact size.
            let rc = unsafe {
                libc::setsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_LINGER,
                    (&raw const linger).cast(),
                    std::mem::size_of::<libc::linger>() as libc::socklen_t,
                )
            };
            assert_eq!(rc, 0, "setsockopt SO_LINGER failed");
            let link =
                ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None)).await;
            drop(link);
        }
    });
    start(&mut a, &[&b]).await;
    let id = queue_text(a.node(), b.id).await;
    timeout(Duration::from_secs(5), async {
        while owner_state(a.node(), id) != "unconfirmed" {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let outbox_reply = a.node().request(Request::Outbox).await;
    assert!(outbox_reply.ok, "{:?}", outbox_reply.error);
    let outbox_entry = outbox_reply.result.unwrap()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message_id"] == json!(id))
        .cloned()
        .expect("outbox entry for id");
    assert_eq!(outbox_entry["last_error"], "write_failed", "{outbox_entry}");

    let first = until_moves(&a, 1, "first out after failed write").await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        (&first[0]["dir"], &first[0]["over"], &first[0]["test"]),
        (&json!("out"), &json!("fixed"), &json!(false))
    );

    let entry = a
        .node()
        .state
        .outbox
        .lock()
        .unwrap()
        .internet_rows()
        .find(|row| row.message_id() == id)
        .cloned()
        .unwrap();
    a.node()
        .state
        .redeliver(b.id, id, entry.packet, outbox::now_ms().unwrap(), None)
        .await
        .unwrap();
    let after = moves_of(&network_view(&a).await);
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(
        (&after[0]["dir"], &after[0]["over"], &after[0]["test"]),
        (&json!("out"), &json!("fixed"), &json!(false))
    );
    accept_task.abort();
    let _ = accept_task.await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protected_discovery_without_known_link_omits_over_and_out_after_in_is_skipped() {
    let (mut a, mut b) = (Peer::new("A_prot"), Peer::new("B_prot"));
    let (a_key, b_key) = (a.key, b.key);
    start_peer_config(&mut a, |cfg| {
        cfg.contacts = vec![b_key];
        cfg.discovery = true;
    })
    .await;
    start_peer_config(&mut b, |cfg| {
        cfg.contacts = vec![a_key];
        cfg.discovery = true;
    })
    .await;
    link_with_kind(&a, &b, DiscoveryLinkKind::Ble).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let link_id = {
        let rt = a.node().state.discovery.as_ref().unwrap();
        let engine = rt.engine.lock().unwrap();
        *engine
            .bound_links(rt.now())
            .first()
            .expect("one bound link")
    };
    assert!(a.node().state.discovery_arrival_over(None).is_none());
    assert_eq!(
        a.node().state.discovery_arrival_over(Some(link_id)),
        Some(MoveOver::Bluetooth)
    );

    let msg_id = Uuid::new_v4();
    a.node()
        .state
        .view
        .moved_in(msg_id, b.id, Some(MoveOver::Fixed), false);
    a.node().state.view.moved_out(
        msg_id,
        b.id,
        outbox::now_ms().unwrap(),
        Some(MoveOver::Fixed),
        false,
    );
    let moves = moves_of(&network_view(&a).await);
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["dir"], "in");
    assert_eq!(moves[0]["over"], "fixed");
    assert_eq!(moves[0]["test"], false);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn internet_move_out_survives_receipt_during_slow_or_failed_book_save() {
    use crate::internet::{
        core_adapter::PeerRoute,
        journal::Store,
        publisher::Target,
        service::{InternetService, StaticRoutes},
    };
    use pathweft_core::internet::keys::{Purpose, TransportMasterSecret};
    use std::sync::atomic::AtomicBool;

    let (mut a, b) = (Peer::new("A_isave"), Peer::new("B_isave"));
    // `a` has no fixed route to `b` so the text goes via internet; we accept `b`'s receipt
    // on `a` while `a`'s publisher `book.save` is stalled, then fail the rename.
    a.start_custom(vec![b.key], vec![], false).await;
    let relays = [Mock::new().await];
    let urls: Vec<String> = relays.iter().map(Mock::url).collect();

    let (ak, _ap) = TransportMasterSecret::generate()
        .derive(a.id, Purpose::Pairwise(b.id), 1)
        .unwrap();
    let (_bk, bp) = TransportMasterSecret::generate()
        .derive(b.id, Purpose::Pairwise(a.id), 1)
        .unwrap();

    let relay_events = relays[0].events.clone();
    let stalled_once = Arc::new(AtomicBool::new(false));
    let removed = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let publisher_path = a.dir.0.join(hex::encode(a.id.as_bytes())).join("publisher");
    let publisher_tmp = a
        .dir
        .0
        .join(hex::encode(a.id.as_bytes()))
        .join("publisher.tmp");
    let mut store_a = Store::new(&a.dir.0, *a.id.as_bytes());
    {
        let entered = entered.clone();
        let release = release.clone();
        let stalled_once = stalled_once.clone();
        let removed = removed.clone();
        let publisher_tmp = publisher_tmp.clone();
        store_a.before_rename = Some(Arc::new(move || {
            // Only the publisher's own save: the store saves the work journal too, and that
            // can come between the relay taking the event and the publisher hearing of it.
            if relay_events.lock().unwrap().is_empty() || !publisher_tmp.exists() {
                return;
            }
            if !stalled_once.swap(true, Ordering::SeqCst) {
                entered.notify_one();
                let handle = tokio::runtime::Handle::current();
                let _ = handle.block_on(timeout(Duration::from_secs(15), release.notified()));
            }
            // Remove the staged temp file on every rename after relay acceptance so `book.save` fails.
            if std::fs::remove_file(&publisher_tmp).is_ok() {
                removed.store(true, Ordering::SeqCst);
            }
        }));
    }

    let routes_a = Arc::new(StaticRoutes {
        version: 1,
        group_copies: true,
        delay: 0,
        pairs: vec![(
            PeerRoute {
                receiving_secret: ak.clone(),
                sender_transport_key: bp,
                sender_public_key: b.key,
            },
            Target {
                recipient: bp,
                signer: ak,
                relays: urls,
            },
        )],
    });
    let mut sender_a = InternetService::new(a.node(), store_a, routes_a, now);
    sender_a
        .enable(settings(&relays, Default::default()))
        .await
        .unwrap();

    let id = queue_text(a.node(), b.id).await;
    let sync_task = tokio::spawn(async move {
        let res = sender_a.sync().await;
        (sender_a, res)
    });

    timeout(Duration::from_secs(15), entered.notified())
        .await
        .expect("publisher save entered after relay acceptance");

    // Even before `book.save` finishes, `out` is already recorded.
    let while_stalled = moves_of(&network_view(&a).await);
    assert_eq!(while_stalled.len(), 1, "{while_stalled:?}");
    assert_eq!(
        (
            &while_stalled[0]["dir"],
            &while_stalled[0]["over"],
            &while_stalled[0]["test"]
        ),
        (&json!("out"), &json!("internet"), &json!(false))
    );

    // Accept the receipt on `a` while `a`'s publisher `book.save` is still stalled.
    a.node()
        .state
        .accept_receipt(id, b.id, Uuid::new_v4())
        .unwrap();
    assert_eq!(owner_state(a.node(), id), "delivered");
    let both = moves_of(&network_view(&a).await);
    assert_eq!(both.len(), 2, "{both:?}");
    assert_eq!(
        (&both[0]["dir"], &both[0]["test"]),
        (&json!("in"), &json!(false))
    );
    assert!(both[0].get("over").is_none(), "{both:?}");
    assert_eq!(
        (&both[1]["dir"], &both[1]["over"], &both[1]["test"]),
        (&json!("out"), &json!("internet"), &json!(false))
    );

    // Release the stalled save so `fs::rename` fails (`publisher.rs:1045` catches the error);
    // both moves must remain and `publisher` must not have committed `"accepted":true`.
    release.notify_one();
    let (mut sender_a, sync_res) = sync_task.await.unwrap();
    sync_res.unwrap();
    assert!(
        removed.load(Ordering::SeqCst),
        "expected publisher.tmp to be removed before rename"
    );
    let saved = std::fs::read_to_string(&publisher_path).unwrap_or_default();
    assert!(
        !saved.contains("\"accepted\":true"),
        "book.save unexpectedly committed accepted state: {saved}"
    );
    let after_fail = moves_of(&network_view(&a).await);
    assert_eq!(after_fail.len(), 2, "{after_fail:?}");
    assert_eq!(
        (&after_fail[0]["dir"], &after_fail[0]["test"]),
        (&json!("in"), &json!(false))
    );
    assert!(after_fail[0].get("over").is_none(), "{after_fail:?}");
    assert_eq!(
        (
            &after_fail[1]["dir"],
            &after_fail[1]["over"],
            &after_fail[1]["test"]
        ),
        (&json!("out"), &json!("internet"), &json!(false))
    );

    sender_a.stop().await;
    a.stop().await;
}
