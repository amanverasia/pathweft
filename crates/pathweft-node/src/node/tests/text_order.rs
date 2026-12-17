//! E-71: the texts to one contact leave, and are taken in, in the order in which they were written.
use super::*;

/// B's own texts from A, in the order B took them in.
fn received(b: &Peer) -> Vec<Uuid> {
    let inbox = b.node().state.inbox.lock().unwrap();
    inbox.personal_index().unwrap().map(|row| row.1).collect()
}

/// A has a fixed route to B over a protected link, but B is not there yet. Of three waiting
/// texts the newest one's pause ends first. Before E-71 it went first, and B showed it before the
/// two older ones; now it takes them along.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_newer_text_whose_pause_ends_first_does_not_overtake_the_older_ones() {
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
        config.protected_links = true;
    })
    .await;
    let release = a.pause_outbox_worker().await;
    let mut written = Vec::new();
    for _ in 0..3 {
        written.push(queue_text(a.node(), b_id).await);
    }
    let now = outbox::now_ms().unwrap();
    {
        let mut outbox = a.node().state.outbox.lock().unwrap();
        outbox.set_next_attempt_ms(written[0], now + 6000);
        outbox.set_next_attempt_ms(written[1], now + 6000);
        outbox.set_next_attempt_ms(written[2], now + 2000);
    }
    start_peer_config(&mut b, |config| {
        config.contacts = vec![a_key];
        config.routes = vec![Route {
            destination: a_id,
            via: a_addr,
            expected_peer: None,
        }];
        config.protected_links = true;
    })
    .await;
    release.notify_one();
    for id in &written {
        wait_for_outbox_30(a.node(), *id, "delivered").await;
    }
    assert_eq!(
        received(&b),
        written,
        "in the order in which they were written"
    );
    a.stop().await;
    b.stop().await;
}

/// E-71 review: the newer texts wait for the first one on the direct path, but not for the
/// mailbox. An app's text with a single hop can never be left at a mailbox (the pickup is a second
/// hop), so the same app's next text, which can, goes there when it cannot be delivered directly.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_text_goes_to_the_mailbox_when_the_first_one_cannot() {
    let (mut a, b) = (Peer::new("A"), Peer::new("B"));
    let b_key = b.key;
    start_peer_config(&mut a, |config| config.contacts = vec![b_key]).await;
    // B's mailbox, on a relay that nobody runs: only the drop-off itself is looked at.
    let relay = MailboxRelay {
        address: Some(crate::test_ports::free_loopback_addr()),
        public_key: Identity::generate().unwrap().public_key(),
    };
    let label = Uuid::new_v4();
    let set = Request::MailboxDropSet {
        contact: b.id,
        relay,
        label,
    };
    assert!(a.node().request(set).await.ok);
    a.node().state.outbox.lock().unwrap().set_give_up_tries(1);
    let channel: AppChannel = "org.example.chat".parse().unwrap();
    let to = b.id;
    let queue = |text: &str, hops| {
        let state = a.node().state.clone();
        let (channel, text) = (channel.clone(), text.to_owned());
        async move {
            let queued = state
                .queue_app_text(channel, to, text, None, Some(hops))
                .await
                .unwrap();
            queued["message_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap()
        }
    };
    let one_hop = queue("one hop", 1).await;
    let more_hops = queue("eight hops", 8).await;
    let dropped = |a: &Peer| {
        let events = a.events_named("mailbox_drop_off");
        let ids = events.iter().map(|e| e["details"]["message_id"].clone());
        ids.collect::<Vec<_>>()
    };
    timeout(Duration::from_secs(10), async {
        while dropped(&a).is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the newer text went to the mailbox");
    assert_eq!(dropped(&a), [json!(more_hops.to_string())]);
    // The first one is still waiting for a direct path, first in its queue.
    let list = a.node().request(Request::Outbox).await.result.unwrap();
    let state = |id: Uuid| {
        let entries = list["entries"].as_array().unwrap();
        let entry = entries.iter().find(|e| e["message_id"] == id.to_string());
        entry.unwrap()["state"].clone()
    };
    assert_eq!(state(one_hop), "queued");
    a.stop().await;
}
