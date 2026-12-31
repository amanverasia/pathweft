//! 0.3.23 (E-98): a personal text over 512 bytes goes as several ordinary messages, in order,
//! on every path; room for all parts is checked first; an app's text is never split.
use super::*;
use crate::node::tests::group_messages;

/// What a person's own chat shows for the group, in chat order. (The owner log lists by
/// arrival instead, and parts sent in one burst can arrive in any order; the chat order
/// follows the signed chain, as every screen does.)
async fn chat_texts(peer: &Peer, group: NodeId) -> Vec<String> {
    let channel: AppChannel = "test.groups".parse().unwrap();
    let reply = peer
        .node()
        .request_for_own_chat(
            channel,
            &[],
            true,
            AppOperation::GroupMessages {
                group,
                start: 0,
                since: None,
            },
        )
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    reply.result.unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A text long enough to go as [n] parts, cut at spaces.
fn long_text_of(bytes: usize) -> String {
    let mut text = String::new();
    while text.len() < bytes {
        text.push_str("alpha beta gamma");
        text.push(' ');
    }
    text.trim_end().to_owned()
}

async fn queue(peer: &Peer, to: NodeId, text: &str) -> Response {
    peer.node()
        .request(Request::Queue {
            channel: None,
            to,
            reply: None,
            message: text.to_owned(),
            ttl_ms: 600_000,
        })
        .await
}

async fn queue_ok(peer: &Peer, to: NodeId, text: &str) -> Value {
    let response = queue(peer, to, text).await;
    assert!(response.ok, "{:?}", response.error);
    response.result.unwrap()
}

/// The texts `from` sent that `peer` took in, in the order `peer` took them in.
pub(super) fn received_texts(peer: &Peer, from: NodeId) -> Vec<String> {
    let state = &peer.node().state;
    let inbox = state.inbox.lock().unwrap();
    let ids: Vec<Uuid> = inbox
        .personal_index()
        .unwrap()
        .filter(|row| row.0 == from)
        .map(|row| row.1)
        .collect();
    ids.iter()
        .map(|id| {
            inbox
                .read(*id, Some(from), &state.identity, Scope::Owner(None))
                .unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

fn outbox_len(peer: &Peer) -> usize {
    peer.node().state.outbox.lock().unwrap().list()["entries"]
        .as_array()
        .unwrap()
        .len()
}

/// A with a fixed route to B over a protected link; `forward_secrecy` as given.
async fn routed_pair(forward_secrecy: bool) -> (Peer, Peer) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    let (a_key, a_id, a_addr) = (a.key, a.id, a.addr);
    let (b_key, b_id, b_addr) = (b.key, b.id, b.addr);
    start_peer_config(&mut a, |config| {
        config.contacts = vec![b_key];
        config.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];

        config.forward_secrecy = forward_secrecy;
    })
    .await;
    start_peer_config(&mut b, |config| {
        config.contacts = vec![a_key];
        config.routes = vec![Route {
            destination: a_id,
            via: a_addr,
            expected_peer: None,
        }];

        config.forward_secrecy = forward_secrecy;
    })
    .await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_personal_text_goes_as_parts_in_order_plain_and_secure() {
    for forward_secrecy in [false, true] {
        let (mut a, mut b) = routed_pair(forward_secrecy).await;
        let text = long_text_of(1500);
        let parts = crate::text_split::split_text(&text).unwrap();
        assert!(parts.len() >= 3, "the text really splits: {}", parts.len());
        let reply = queue_ok(&a, b.id, &text).await;
        assert_eq!(reply["parts"], parts.len());
        let ids: Vec<Uuid> = reply["part_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().parse().unwrap())
            .collect();
        assert_eq!(ids.len(), parts.len());
        for id in &ids {
            wait_for_outbox_30(a.node(), *id, "delivered").await;
        }
        assert_eq!(
            received_texts(&b, a.id),
            parts,
            "every part, unchanged and in order (forward_secrecy={forward_secrecy})"
        );
        // The sender's own chat shows the parts in the order written.
        let own = a.node().personal_messages(Some(b.id), 0).unwrap();
        let shown: Vec<String> = own["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["text"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(shown, parts);
        a.stop().await;
        b.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_text_sent_directly_goes_as_parts_in_order() {
    let (mut a, mut b) = routed_pair(false).await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let response = a.send(&b, &text, 4000).await;
    assert!(response.ok, "{:?}", response.error);
    let reply = response.result.unwrap();
    assert_eq!(reply["parts"], parts.len());
    assert_eq!(received_texts(&b, a.id), parts);
    a.stop().await;
    b.stop().await;
}

/// E-132: the parts of one personal text all carry the same sending time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_text_keeps_one_sending_time_on_every_part() {
    let (mut a, mut b) = routed_pair(false).await;
    let before = crate::outbox::now_ms().unwrap();
    let text = long_text_of(1500);
    let response = a.send(&b, &text, 4000).await;
    assert!(response.ok, "{:?}", response.error);
    let reply = response.result.unwrap();
    let count = reply["parts"].as_u64().unwrap() as usize;
    assert!(count >= 3);
    let page = b.node().personal_messages(Some(a.id), 0).unwrap();
    let rows = page["messages"].as_array().unwrap();
    assert_eq!(rows.len(), count);
    let times: Vec<u64> = rows
        .iter()
        .map(|row| row["sent_at_ms"].as_u64().expect("sent_at_ms on each part"))
        .collect();
    assert!(times.windows(2).all(|pair| pair[0] == pair[1]), "{times:?}");
    let after = crate::outbox::now_ms().unwrap();
    assert!(
        times[0] >= before && times[0] <= after,
        "{} not in {before}..={after}",
        times[0]
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn room_for_only_some_parts_saves_none() {
    let (mut a, b) = (Peer::new("A"), Peer::new("B"));
    start_peer_config(&mut a, |config| config.contacts = vec![b.key]).await;
    let release = a.pause_outbox_worker().await;
    // Fill the waiting room for this contact (16), the worker held meanwhile.
    for _ in 0..crate::outbox::WAITING_PER_CONTACT {
        assert!(queue(&a, b.id, "waiting").await.ok);
    }
    assert_eq!(outbox_len(&a), crate::outbox::WAITING_PER_CONTACT);
    let refused = queue(&a, b.id, &long_text_of(1500)).await;
    assert!(!refused.ok);
    let error = refused.error.unwrap();
    assert!(
        error.to_string().contains("parts"),
        "one clear error naming the parts: {error}"
    );
    assert_eq!(
        outbox_len(&a),
        crate::outbox::WAITING_PER_CONTACT,
        "no part was saved"
    );
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_text_over_the_limit_saves_nothing() {
    let (mut a, mut b) = routed_pair(false).await;
    let response = queue(&a, b.id, &"a".repeat(4001)).await;
    assert!(!response.ok);
    assert_eq!(outbox_len(&a), 0);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apps_text_over_512_is_refused_not_split() {
    let (mut a, mut b) = routed_pair(false).await;
    let response = a
        .node()
        .request(Request::Queue {
            channel: Some("org.example.chat".parse().unwrap()),
            to: b.id,
            reply: None,
            message: long_text_of(1500),
            ttl_ms: 600_000,
        })
        .await;
    assert!(!response.ok, "an app text keeps the 512-byte limit");
    assert_eq!(outbox_len(&a), 0, "nothing was saved for the app either");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_survive_a_sender_restart_and_still_arrive_in_order() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    let (a_key, a_id, a_addr) = (a.key, a.id, a.addr);
    let (b_key, b_id, b_addr) = (b.key, b.id, b.addr);
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let ids = {
        start_peer_config(&mut a, |config| {
            config.contacts = vec![b_key];
            config.routes = vec![Route {
                destination: b_id,
                via: b_addr,
                expected_peer: None,
            }];
        })
        .await;
        let reply = queue_ok(&a, b.id, &text).await;
        let ids: Vec<Uuid> = reply["part_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().parse().unwrap())
            .collect();
        assert_eq!(ids.len(), parts.len());
        // Restart the sender before B is ever there: the parts sit in its outbox file.
        a.stop().await;
        start_peer_config(&mut a, |config| {
            config.contacts = vec![b_key];
            config.routes = vec![Route {
                destination: b_id,
                via: b_addr,
                expected_peer: None,
            }];
        })
        .await;
        ids
    };
    start_peer_config(&mut b, |config| {
        config.contacts = vec![a_key];
        config.routes = vec![Route {
            destination: a_id,
            via: a_addr,
            expected_peer: None,
        }];
    })
    .await;
    for id in &ids {
        wait_for_outbox_30(a.node(), *id, "delivered").await;
    }
    assert_eq!(received_texts(&b, a.id), parts);
    a.stop().await;
    b.stop().await;
}

/// The first two parts are delayed (as after two losses): the third must not overtake them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_later_part_does_not_overtake_delayed_earlier_ones() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    let (a_key, a_id, a_addr) = (a.key, a.id, a.addr);
    let (b_key, b_id, b_addr) = (b.key, b.id, b.addr);
    start_peer_config(&mut a, |config| {
        config.contacts = vec![b_key];
        config.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    })
    .await;
    let release = a.pause_outbox_worker().await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let reply = queue_ok(&a, b.id, &text).await;
    let ids: Vec<Uuid> = reply["part_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect();
    let now = crate::outbox::now_ms().unwrap();
    {
        let mut outbox = a.node().state.outbox.lock().unwrap();
        outbox.set_next_attempt_ms(ids[0], now + 6000);
        outbox.set_next_attempt_ms(ids[1], now + 6000);
        outbox.set_next_attempt_ms(ids[2], now);
    }
    start_peer_config(&mut b, |config| {
        config.contacts = vec![a_key];
        config.routes = vec![Route {
            destination: a_id,
            via: a_addr,
            expected_peer: None,
        }];
    })
    .await;
    release.notify_one();
    for id in &ids {
        wait_for_outbox_30(a.node(), *id, "delivered").await;
    }
    assert_eq!(
        received_texts(&b, a.id),
        parts,
        "parts arrive in the order written, even when the first ones had to wait"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_group_text_reaches_every_member_as_parts_in_order() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let group = group_messages::group_of(&a, &[&b]).await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    assert!(parts.len() >= 3);
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(reply["queued"], true, "{reply}");
    assert_eq!(reply["parts"], parts.len());
    let ids: Vec<String> = reply["message_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), parts.len());
    // B's chat shows exactly the parts, in order.
    timeout(Duration::from_secs(30), async {
        loop {
            if chat_texts(&b, group).await == parts {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("B did not show all parts: {}", b.node().status()));
    // And the parts were delivered to B (the copies of the outbox records).
    for id in &ids {
        group_messages::wait_delivered(&a, group, id, 1).await;
    }
    a.stop().await;
    b.stop().await;
}

/// Item 1 of the review: with 16 delivered records in the group outbox, a long text still
/// goes on both paths — delivered records (never waiting ones) make room for every part.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_group_text_makes_room_from_delivered_records_on_both_paths() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let group = group_messages::group_of(&a, &[&b]).await;
    for i in 0..16 {
        let id = group_messages::send(&a, group, &format!("short {i}")).await;
        group_messages::wait_delivered(&a, group, &id, 1).await;
    }
    // Owner path, 1,500 bytes.
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(
        reply["queued"], true,
        "owner path after 16 delivered: {reply}"
    );
    assert_eq!(reply["parts"], parts.len());
    for id in reply["message_ids"].as_array().unwrap() {
        group_messages::wait_delivered(&a, group, id.as_str().unwrap(), 1).await;
    }
    // The outbox is full of delivered records again (13 kept + the parts). Built-in chat
    // path, 4,000 bytes.
    let own_text = "word ".repeat(800).trim_end().to_owned();
    assert_eq!(own_text.len(), 3999);
    let own_parts = crate::text_split::split_text(&own_text).unwrap();
    assert!(own_parts.len() >= 7);
    let channel: AppChannel = "test.groups".parse().unwrap(); // the channel group_of creates with
    let response = a
        .node()
        .request_for_own_chat(
            channel,
            &[],
            true,
            AppOperation::GroupSend {
                group,
                text: own_text.clone(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
    assert!(
        response.ok,
        "own-chat path after 16 delivered: {:?}",
        response.error
    );
    let reply = response.result.unwrap();
    assert_eq!(reply["parts"], own_parts.len(), "{reply}");
    for id in reply["message_ids"].as_array().unwrap() {
        group_messages::wait_delivered(&a, group, id.as_str().unwrap(), 1).await;
    }
    // B's chat ends with the last text's parts, in order.
    let shown = chat_texts(&b, group).await;
    assert_eq!(
        &shown[shown.len() - own_parts.len()..],
        own_parts.as_slice(),
        "the 4,000-byte text arrived whole, in order"
    );
    a.stop().await;
    b.stop().await;
}

/// Item 6 of the review: parts are saved one millisecond apart, so after a restart the
/// sender's own screen shows them in the order written by time alone (no new file field).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_senders_screen_keeps_part_order_after_a_restart() {
    let (mut a, b) = (Peer::new("A"), Peer::new("B"));
    let (b_key, b_id, b_addr) = (b.key, b.id, b.addr);
    start_peer_config(&mut a, |config| {
        config.contacts = vec![b_key];
        config.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    })
    .await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let reply = queue_ok(&a, b.id, &text).await;
    let ids: Vec<Uuid> = reply["part_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect();
    // The parts are saved a millisecond apart, in the order written.
    {
        let outbox = a.node().state.outbox.lock().unwrap();
        let rows: Vec<_> = outbox
            .personal_index()
            .unwrap()
            .filter(|row| ids.contains(&row.id))
            .collect();
        let times: Vec<u64> = rows.iter().map(|row| row.created_at_ms).collect();
        assert!(
            times.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "part times are one millisecond apart in written order: {times:?}"
        );
    }
    a.stop().await;
    start_peer_config(&mut a, |config| {
        config.contacts = vec![b_key];
        config.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    })
    .await;
    let own = a.node().personal_messages(Some(b.id), 0).unwrap();
    let shown: Vec<String> = own["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        shown, parts,
        "the sender's screen keeps the written order after a restart"
    );
    a.stop().await;
}

/// Item 4 of the review, as changed by the second review's N3 (all parts signed and saved
/// in one write): a send whose queueing fails after the save answers ok with `partial` =
/// the whole count and no `rest`, because the repair sends every saved part; nothing is
/// left to send again, so nothing can double.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_group_send_that_fails_after_two_parts_answers_partial_and_the_rest_sends_once() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let group = group_messages::group_of(&a, &[&b]).await;
    let text = long_text_of(1500);
    let ranges = crate::text_split::split_ranges(&text).unwrap();
    let parts: Vec<String> = ranges
        .iter()
        .map(|(start, end)| text[*start..*end].to_owned())
        .collect();
    assert!(parts.len() >= 3);
    // The second part's enqueue fails after its save.
    a.node()
        .state
        .groupmsg
        .fail_enqueue_skip
        .store(1, std::sync::atomic::Ordering::SeqCst);
    a.node()
        .state
        .groupmsg
        .fail_enqueue
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(reply["queued"], true, "{reply}");
    assert_eq!(reply["partial"], parts.len(), "{reply}");
    assert_eq!(reply["parts"], parts.len(), "{reply}");
    assert_eq!(reply["rest"], "", "{reply}");
    assert_eq!(
        reply["message_ids"].as_array().unwrap().len(),
        parts.len(),
        "{reply}"
    );
    // The repair queues every saved part; B shows the whole text once, in order.
    timeout(Duration::from_secs(30), async {
        while chat_texts(&b, group).await != parts {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("B did not show the whole text once"));
    a.stop().await;
    b.stop().await;
}

/// Third review item 3: a restart between the one group write (all parts saved) and the
/// queueing loses no part — after the restart the repair queues them all, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_between_the_group_write_and_queueing_loses_no_part() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let group = group_messages::group_of(&a, &[&b]).await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    // Every queueing fails after the save: the answer is saved-whole, none queued yet.
    a.node()
        .state
        .groupmsg
        .fail_enqueue_skip
        .store(0, std::sync::atomic::Ordering::SeqCst);
    a.node()
        .state
        .groupmsg
        .fail_enqueue
        .store(99, std::sync::atomic::Ordering::SeqCst);
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(reply["partial"], parts.len(), "{reply}");
    assert_eq!(reply["rest"], "", "{reply}");
    assert_eq!(
        chat_texts(&a, group).await,
        parts,
        "saved on the sender's screen"
    );
    // Restart A before any repair can be relied on: the store alone must carry the parts.
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b]).await;
    timeout(Duration::from_secs(30), async {
        while chat_texts(&b, group).await != parts {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B shows the whole text once after A's restart");
    a.stop().await;
    b.stop().await;
}

/// Third review item 3: a member removed between the save and the queueing receives none
/// of the parts; the remaining members still get the whole text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_removed_after_the_save_gets_none_of_the_parts() {
    let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    group_messages::start_secure(&mut a, &[&b, &c]).await;
    group_messages::start_secure(&mut b, &[&a, &c]).await;
    group_messages::start_secure(&mut c, &[&a, &b]).await;
    let group = group_messages::group_of(&a, &[&b, &c]).await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    a.node()
        .state
        .groupmsg
        .fail_enqueue_skip
        .store(0, std::sync::atomic::Ordering::SeqCst);
    a.node()
        .state
        .groupmsg
        .fail_enqueue
        .store(99, std::sync::atomic::Ordering::SeqCst);
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(reply["partial"], parts.len(), "{reply}");
    // B is removed while the parts stand saved but unqueued; then A restarts (hooks clear).
    group_messages::request(
        &a,
        Request::GroupRemove {
            group,
            member: b.id,
        },
    )
    .await;
    a.stop().await;
    group_messages::start_secure(&mut a, &[&b, &c]).await;
    timeout(Duration::from_secs(30), async {
        while chat_texts(&c, group).await != parts {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("C shows the whole text once");
    sleep(Duration::from_secs(2)).await;
    for part in &parts {
        assert!(
            !chat_texts(&b, group).await.contains(part),
            "the removed member got a part"
        );
    }
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Third review item 3: parts sent while a member is away arrive by catch-up, whole and
/// in order, when the member returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_sent_while_a_member_is_away_arrive_by_catchup() {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    group_messages::start_secure(&mut a, &[&b]).await;
    group_messages::start_secure(&mut b, &[&a]).await;
    let group = group_messages::group_of(&a, &[&b]).await;
    b.stop().await;
    let text = long_text_of(1500);
    let parts = crate::text_split::split_text(&text).unwrap();
    let reply = group_messages::request(
        &a,
        Request::GroupMessageSend {
            group,
            text: text.clone(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert_eq!(reply["queued"], true, "{reply}");
    assert_eq!(reply["parts"], parts.len(), "{reply}");
    group_messages::start_secure(&mut b, &[&a]).await;
    for peer in [&a, &b] {
        peer.node().state.speed_up_catchup();
    }
    timeout(Duration::from_secs(30), async {
        while chat_texts(&b, group).await != parts {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("B catches up the whole text in order");
    a.stop().await;
    b.stop().await;
}
