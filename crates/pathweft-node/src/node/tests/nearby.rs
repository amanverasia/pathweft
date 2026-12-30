//! Nearby node integration (design G part 4): processes on one computer over
//! discovery links, as in the other node tests.

use super::*;
use crate::AppOperation;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

async fn start_nearby(peer: &mut Peer, links: &[&Peer], nearby: bool) {
    let link_list: Vec<DiscoveryLink> = links
        .iter()
        .map(|p| DiscoveryLink {
            address: p.addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        })
        .collect();
    start_peer_config(peer, |config| {
        config.nearby = nearby;
        config.protected_links = true;
        config.links = link_list;
    })
    .await;
}

async fn nearby(peer: &Peer, request: Request) -> Value {
    let response = peer.node().request(request).await;
    assert!(response.ok, "nearby request failed: {:?}", response.error);
    response.result.unwrap()
}

async fn nearby_status(peer: &Peer) -> Value {
    nearby(peer, Request::NearbyStatus).await
}

async fn read_messages(peer: &Peer) -> Vec<Value> {
    nearby(
        peer,
        Request::NearbyRead {
            after: None,
            limit: Some(200),
        },
    )
    .await["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn wait_text(peer: &Peer, text: &str) {
    timeout(Duration::from_secs(25), async {
        loop {
            if read_messages(peer).await.iter().any(|m| m["text"] == text) {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never read {text:?}", peer.name));
}

async fn set_name_and_send(peer: &Peer, name: &str, text: &str) -> Value {
    nearby(peer, Request::NearbySetName { name: name.into() }).await;
    nearby(peer, Request::NearbySend { text: text.into() }).await
}

/// A-B-C-D chain on one computer: a message from A reaches D, devices and unread are
/// reported, and reading does not clear unread (only mark_read does).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_chain_of_four_processes_spreads_and_reports() {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("NB_A"),
        Peer::new("NB_B"),
        Peer::new("NB_C"),
        Peer::new("NB_D"),
    );
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b, &d], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut d, &[&c], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(2).await;
    d.wait_bound(1).await;

    let sent = set_name_and_send(&a, "Kite", "hello from A").await;
    assert!(sent["id"].as_str().is_some_and(|s| s.len() == 32));
    assert!(sent["seq"].as_u64().is_some_and(|s| s >= 1));

    wait_text(&d, "hello from A").await;
    wait_text(&b, "hello from A").await;
    wait_text(&c, "hello from A").await;

    let d_status = nearby_status(&d).await;
    assert!(d_status["devices"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(d_status["old_devices"], 0);
    assert!(d_status["unread"].as_u64().unwrap_or(0) >= 1, "{d_status}");

    // Reading never changes unread; marking read does.
    let messages = read_messages(&d).await;
    let last_seq = messages.last().unwrap()["seq"].as_u64().unwrap();
    nearby(&d, Request::NearbyMarkRead { seq: last_seq }).await;
    assert_eq!(nearby_status(&d).await["unread"], 0);

    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

/// A late comer fetches the history its neighbour holds, newest sales included.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_late_comer_fetches_history_from_its_neighbour() {
    let (mut a, mut b, mut e) = (
        Peer::new("NB_L_A"),
        Peer::new("NB_L_B"),
        Peer::new("NB_L_E"),
    );
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &e], true).await;
    sleep(Duration::from_millis(1100)).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&a, "Kite", "written before you came").await;
    wait_text(&b, "written before you came").await;

    start_nearby(&mut e, &[&b], true).await;
    e.wait_bound(1).await;
    wait_text(&e, "written before you came").await;

    a.stop().await;
    b.stop().await;
    e.stop().await;
}

/// Notes missed for a while are offered newest first, but are read in the order they were
/// written: after a late arrival, after Nearby was off and on again, and after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_missed_notes_are_read_in_the_order_they_were_written() {
    let (mut a, mut b, mut c) = (
        Peer::new("NB_O_A"),
        Peer::new("NB_O_B"),
        Peer::new("NB_O_C"),
    );
    /// The texts and arrival numbers as read, once there are this many.
    async fn read(peer: &Peer, count: usize) -> (Vec<String>, Vec<u64>) {
        // A neighbour that comes back on the same link with a new key waits for a minute.
        timeout(Duration::from_secs(90), async {
            loop {
                let messages = read_messages(peer).await;
                if messages.len() >= count {
                    return messages
                        .iter()
                        .map(|m| (m["text"].as_str().unwrap().to_owned(), m["seq"].as_u64()))
                        .map(|(text, seq)| (text, seq.unwrap()))
                        .unzip();
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} never read {count} notes", peer.name))
    }
    start_nearby(&mut a, &[&b, &c], true).await;
    let name = "Kite".to_owned();
    nearby(&a, Request::NearbySetName { name }).await;
    for text in ["one", "two", "three"] {
        nearby(&a, Request::NearbySend { text: text.into() }).await;
        sleep(Duration::from_millis(1100)).await;
    }
    start_nearby(&mut b, &[&a], true).await;
    start_nearby(&mut c, &[&a], true).await;
    for peer in [&b, &c] {
        let (texts, came) = read(peer, 3).await;
        assert_eq!(texts, ["one", "two", "three"]);
        assert_eq!(came, [3, 2, 1], "test setup: they come newest first");
        assert_eq!(nearby_status(peer).await["latest"]["text"], "three");
    }
    // Paging still goes by arrival, so nothing is missed.
    let page = |after, limit| Request::NearbyRead { after, limit };
    let first = nearby(&b, page(None, Some(2))).await;
    assert_eq!(first["last_seq"], 2);
    assert_eq!(first["messages"][0]["text"], "two");
    assert_eq!(first["messages"][1]["text"], "three");
    let rest = nearby(&b, page(Some(2), Some(2))).await;
    assert_eq!(rest["last_seq"], 3);
    assert_eq!(rest["messages"][0]["text"], "one");

    // B: off and on again, so nothing is kept. C: a restart, which keeps them.
    b.stop().await;
    c.stop().await;
    start_nearby(&mut b, &[&a], false).await;
    b.stop().await;
    for text in ["four", "five"] {
        nearby(&a, Request::NearbySend { text: text.into() }).await;
        sleep(Duration::from_millis(1100)).await;
    }
    start_nearby(&mut b, &[&a], true).await;
    start_nearby(&mut c, &[&a], true).await;
    assert_eq!(read(&c, 3).await.0[..3], ["one", "two", "three"]);
    let (b_read, c_read) = tokio::join!(read(&b, 5), read(&c, 5));
    let wanted = ["one", "two", "three", "four", "five"];
    assert_eq!(
        (b_read.0, c_read.0),
        (
            wanted.map(str::to_owned).to_vec(),
            wanted.map(str::to_owned).to_vec()
        )
    );
    assert_eq!(b_read.1, [5, 4, 3, 2, 1]);
    assert_eq!(c_read.1, [3, 2, 1, 5, 4]);

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Restarting the middle node restores its sealed Nearby state: held messages, its
/// name, and its ability to send again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_restart_restores_messages_and_name() {
    let (mut a, mut b, mut c) = (
        Peer::new("NB_R_A"),
        Peer::new("NB_R_B"),
        Peer::new("NB_R_C"),
    );
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    set_name_and_send(&b, "Fern", "from the middle").await;
    wait_text(&a, "from the middle").await;
    wait_text(&c, "from the middle").await;

    b.stop().await;
    start_nearby(&mut b, &[&a, &c], true).await;
    b.wait_bound(2).await;
    let messages = read_messages(&b).await;
    assert!(
        messages.iter().any(|m| m["text"] == "from the middle"),
        "restored messages: {messages:?}"
    );
    assert_eq!(nearby_status(&b).await["name"], "Fern");

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// An old node (Nearby off) in the middle carries nothing: it is bound, reports as an
/// old device, and a message never crosses it. With the switch off its Nearby commands
/// answer `nearby_off`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_old_node_in_the_middle_carries_nothing() {
    let (mut a, mut b, mut c) = (
        Peer::new("NB_O_A"),
        Peer::new("NB_O_B"),
        Peer::new("NB_O_C"),
    );
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a, &c], false).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&b], true).await;
    a.wait_bound(1).await;
    b.wait_bound(2).await;
    c.wait_bound(1).await;

    let off = b.node().request(Request::NearbyStatus).await;
    assert!(!off.ok);
    assert_eq!(off.error.as_deref(), Some("nearby_off"));

    set_name_and_send(&a, "Kite", "must not cross B").await;
    // Give the channel its chance, then assert C never got it.
    let crossed = timeout(Duration::from_secs(4), async {
        loop {
            if read_messages(&c)
                .await
                .iter()
                .any(|m| m["text"] == "must not cross B")
            {
                return true;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or(false);
    assert!(
        !crossed,
        "an old node in the middle carried a Nearby message"
    );
    let a_status = nearby_status(&a).await;
    assert_eq!(a_status["devices"], 0);
    assert_eq!(a_status["old_devices"], 1);

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// A link of kind `other` never carries Nearby, even bound, both ways checked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_never_carries_over_other_links() {
    let (mut a, mut b) = (Peer::new("NB_X_A"), Peer::new("NB_X_B"));
    let (a_addr, b_addr) = (a.addr, b.addr);
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Other,
            expected_peer: None,
        }];
    })
    .await;
    start_peer_config(&mut b, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.links = vec![DiscoveryLink {
            address: a_addr,
            kind: DiscoveryLinkKind::Other,
            expected_peer: None,
        }];
    })
    .await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&a, "Kite", "over an other link").await;
    sleep(Duration::from_secs(3)).await;
    assert!(
        read_messages(&b)
            .await
            .iter()
            .all(|m| m["text"] != "over an other link")
    );
    assert_eq!(nearby_status(&a).await["devices"], 0);

    a.stop().await;
    b.stop().await;
}

/// The eligibility table (A9): one test row per link kind and address kind that must
/// not carry Nearby, and the local ones that may.
#[test]
fn nearby_link_eligibility_table() {
    use crate::node::nearby::nearby_eligible;
    use pathweft_core::discovery::LinkKind as CoreKind;
    let tcp = |ip: &str, kind: DiscoveryLinkKind| DiscoveryLinkEntry {
        id: LinkId(0),
        kind,
        transport: None,
        target: DiscoveryTarget::Tcp {
            address: ip.parse().unwrap(),
            expected_peer: None,
        },
        lan_dial: None,
    };
    let adapter = |kind: DiscoveryLinkKind| DiscoveryLinkEntry {
        id: LinkId(0),
        kind,
        transport: None,
        target: DiscoveryTarget::Adapter {
            slot: "slot".into(),
            link_id: 1,
        },
        lan_dial: None,
    };
    // May carry: local addresses on discovery TCP links, radio adapter links.
    assert!(nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("192.168.1.20:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("[fe80::1]:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("127.0.0.1:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(nearby_eligible(
        CoreKind::Ble,
        Some(&adapter(DiscoveryLinkKind::Ble))
    ));
    assert!(nearby_eligible(
        CoreKind::DirectWifi,
        Some(&adapter(DiscoveryLinkKind::DirectWifi))
    ));
    // Must not carry: other, public/fixed remote addresses, and no discovery link at all
    // (a manual route, an internet relay and the iroh trial have no discovery entry).
    assert!(!nearby_eligible(
        CoreKind::Other,
        Some(&adapter(DiscoveryLinkKind::Other))
    ));
    assert!(!nearby_eligible(
        CoreKind::Other,
        Some(&tcp("192.168.1.20:47000", DiscoveryLinkKind::Other))
    ));
    assert!(!nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("203.0.113.9:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(!nearby_eligible(
        CoreKind::Ble,
        Some(&tcp("8.8.8.8:47000", DiscoveryLinkKind::Ble))
    ));
    assert!(!nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("100.64.0.5:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(!nearby_eligible(
        CoreKind::Lan,
        Some(&tcp("[fd7a:115c:a1e0::5]:47000", DiscoveryLinkKind::Lan))
    ));
    assert!(!nearby_eligible(CoreKind::Lan, None));
}

/// The start-up job must leave adapter links alone: it runs late on a busy computer,
/// and a second bring-up without the handshake stopped Nearby on a radio link.
#[test]
fn start_up_brings_up_only_tcp_links() {
    let entry = |id, target| DiscoveryLinkEntry {
        id: pathweft_core::discovery::LinkId(id),
        kind: DiscoveryLinkKind::Ble,
        transport: None,
        target,
        lan_dial: None,
    };
    let links = [
        entry(
            0,
            DiscoveryTarget::Tcp {
                address: "127.0.0.1:47000".parse().unwrap(),
                expected_peer: None,
            },
        ),
        entry(
            1,
            DiscoveryTarget::Adapter {
                slot: "radio".into(),
                link_id: 1,
            },
        ),
    ];
    let ids: Vec<_> = links_to_bring_up_at_start(&links)
        .into_iter()
        .map(|(id, _)| id.0)
        .collect();
    assert_eq!(ids, [0]);
}

/// Other apps cannot use any `nearby_*` command: app operations have no such variant,
/// so the app-facing JSON cannot even name one, and there is no app entry point that
/// takes an owner `Request`.
#[test]
fn nearby_commands_are_not_app_operations() {
    for command in [
        "nearby_status",
        "nearby_read",
        "nearby_mark_read",
        "nearby_set_name",
        "nearby_set_utc_offset",
        "nearby_seen_new_day",
        "nearby_send",
        "nearby_block",
        "nearby_unblock",
        "nearby_blocked",
        "nearby_report_text",
    ] {
        let payload = format!(r#"{{"command":"{command}"}}"#);
        assert!(
            serde_json::from_str::<AppOperation>(&payload).is_err(),
            "{command} must not be an app operation"
        );
    }
}

/// Contract error texts and blocking, on one node with a neighbour to receive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_contract_errors_blocking_and_report() {
    let (mut a, mut b) = (Peer::new("NB_E_A"), Peer::new("NB_E_B"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    sleep(Duration::from_millis(1100)).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let no_name = a
        .node()
        .request(Request::NearbySend { text: "hi".into() })
        .await;
    assert_eq!(no_name.error.as_deref(), Some("nearby_no_name"));

    let reserved = a
        .node()
        .request(Request::NearbySetName {
            name: "Admin".into(),
        })
        .await;
    assert_eq!(reserved.error.as_deref(), Some("nearby_reserved_name"));

    let bad = a
        .node()
        .request(Request::NearbySetName { name: "x".into() })
        .await;
    assert_eq!(bad.error.as_deref(), Some("nearby_bad_name"));

    let sent = set_name_and_send(&a, "Kite", "contract message").await;
    let bad_text = a
        .node()
        .request(Request::NearbySend { text: "   ".into() })
        .await;
    assert_eq!(bad_text.error.as_deref(), Some("nearby_bad_text"));
    wait_text(&b, "contract message").await;

    let report = nearby(
        &b,
        Request::NearbyReportText {
            id: sent["id"].as_str().unwrap().into(),
        },
    )
    .await;
    assert_eq!(report["name"], "Kite");
    assert_eq!(report["text"], "contract message");
    assert!(report["written_at_ms"].as_u64().is_some_and(|ms| ms > 0));

    let unknown = b
        .node()
        .request(Request::NearbyReportText {
            id: "00".repeat(16),
        })
        .await;
    assert_eq!(unknown.error.as_deref(), Some("nearby_unknown"));

    // Block the author on B: held messages disappear from reads, stay listed once.
    let author = read_messages(&b).await[0]["author"]
        .as_str()
        .unwrap()
        .to_owned();
    nearby(
        &b,
        Request::NearbyBlock {
            author: author.clone(),
        },
    )
    .await;
    assert!(
        read_messages(&b)
            .await
            .iter()
            .all(|m| m["text"] != "contract message"),
        "blocked author must not be readable"
    );
    let blocked = nearby(&b, Request::NearbyBlocked).await;
    assert_eq!(blocked["authors"].as_array().unwrap().len(), 1);
    assert_eq!(blocked["authors"][0]["author"], author);
    nearby(&b, Request::NearbyUnblock { author }).await;
    assert!(
        read_messages(&b)
            .await
            .iter()
            .any(|m| m["text"] == "contract message")
    );

    a.stop().await;
    b.stop().await;
}

/// A private message timed with and without a busy Nearby channel on the same
/// protected link: with low frames continuously queued, the private send still
/// completes promptly (it overtakes the low queue).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_private_message_is_not_delayed_by_a_busy_channel() {
    let (mut a, mut b) = (Peer::new("NB_P_A"), Peer::new("NB_P_B"));
    let (a_addr, b_addr) = (a.addr, b.addr);
    start_peer_config(&mut b, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![a.key];
        config.routes = vec![Route {
            destination: a.id,
            via: a_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: a_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![b.key];
        config.routes = vec![Route {
            destination: b.id,
            via: b_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    let started = Instant::now();
    let first = a.send(&b, "baseline private", 5000).await;
    assert!(first.ok, "baseline send failed: {:?}", first.error);
    let baseline = started.elapsed();

    // Feed the low queue nonstop from another task.
    let handle = a
        .node()
        .state
        .links
        .live_tcp(b_addr, None)
        .expect("a live protected link to B");
    let feeding = Arc::new(AtomicBool::new(true));
    let feeder = {
        let feeding = feeding.clone();
        tokio::spawn(async move {
            while feeding.load(Ordering::Relaxed) {
                let _ = handle.queue_low_frame(vec![122_u8; 600]).await;
            }
        })
    };
    let started = Instant::now();
    let busy = a.send(&b, "busy private", 5000).await;
    let busy_elapsed = started.elapsed();
    feeding.store(false, Ordering::Relaxed);
    let _ = timeout(Duration::from_secs(3), feeder).await;
    assert!(busy.ok, "busy send failed: {:?}", busy.error);
    assert!(
        busy_elapsed < Duration::from_secs(2),
        "private send took {busy_elapsed:?} under a busy channel (baseline {baseline:?})"
    );

    a.stop().await;
    b.stop().await;
}

/// A2 (review fix): with Protected Links off, Nearby has no neighbours and carries
/// nothing, while `nearby_status` still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_without_protected_links_has_no_neighbours() {
    let (mut a, mut b) = (Peer::new("NB_U_A"), Peer::new("NB_U_B"));
    let (a_addr, b_addr) = (a.addr, b.addr);
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = false;
        config.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    start_peer_config(&mut b, |config| {
        config.nearby = true;
        config.protected_links = false;
        config.links = vec![DiscoveryLink {
            address: a_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    let status = nearby_status(&a).await;
    assert!(status["on"].as_bool().unwrap_or(false));
    set_name_and_send(&a, "Kite", "plain links must not carry this").await;
    sleep(Duration::from_secs(3)).await;
    assert!(
        read_messages(&b)
            .await
            .iter()
            .all(|m| m["text"] != "plain links must not carry this"),
        "Nearby spread over a plain link"
    );
    a.stop().await;
    b.stop().await;
}

/// B3 (review fix): a damaged, oversized or newer `.nearby.json` is moved aside and
/// the node starts empty instead of failing to start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_damaged_state_file_is_moved_aside_and_node_starts() {
    let mut a = Peer::new("NB_D_A");
    let bad = a.dir.0.join("control.sock.nearby.json");
    std::fs::write(&bad, b"not json at all").unwrap();
    start_nearby(&mut a, &[], true).await;
    let moved = a.dir.0.join("control.sock.nearby.json.bad");
    assert!(moved.exists(), "damaged state was not moved aside");
    assert_eq!(nearby_status(&a).await["name"], Value::Null);
    a.stop().await;
}

/// B1 (review fix): status polling, ticks and reads at the same time must not deadlock
/// (one lock order, never holding the Nearby inner lock and the discovery engine lock
/// together). Workers run on OS threads and report over a channel; the test fails by
/// `recv_timeout` after 20 seconds, so a deadlock ends the test by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_status_ticks_and_reads_do_not_deadlock() {
    let (mut a, mut b) = (Peer::new("NB_O_A2"), Peer::new("NB_O_B2"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&a, "Kite", "lock order probe").await;
    let state = a.node().state.clone();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let mut threads = Vec::new();
    for _ in 0..3 {
        let state = state.clone();
        let stop = stop.clone();
        let tx = tx.clone();
        threads.push(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            while !stop.load(Ordering::Relaxed) {
                let _ = state.nearby_status();
                let _ = state.nearby_read(None, Some(200));
                runtime.block_on(state.nearby_tick());
            }
            let _ = tx.send(());
        }));
    }
    drop(tx);
    sleep(Duration::from_secs(4)).await;
    stop.store(true, Ordering::Relaxed);
    for _ in &threads {
        rx.recv_timeout(Duration::from_secs(20))
            .expect("nearby workers deadlocked (no finish within 20 s)");
    }
    for thread in threads {
        let _ = thread.join();
    }
    a.stop().await;
    b.stop().await;
}

/// Raw protected-stream actor on a 16-byte duplex pipe, attached to `state` as a
/// Bluetooth adapter (the B2 stall staging, shared by the A5/A6 review tests).
async fn attach_actor(
    state: &Arc<State>,
) -> (
    ProtectedStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DuplexOutcome>,
    pathweft_core::link::LinkBinding,
    pathweft_core::discovery::LinkId,
) {
    attach_actor_inner(state, None, 16).await
}

/// Like `attach_actor` but with a pipe big enough that nothing stalls: for
/// tests where the stall is not the point. On the 16-byte pipe a starved
/// actor that does not read the greeting within the link's 10 s write
/// timeout gets the link aborted under it (broken pipe on its next write).
async fn attach_actor_big(
    state: &Arc<State>,
) -> (
    ProtectedStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DuplexOutcome>,
    pathweft_core::link::LinkBinding,
    pathweft_core::discovery::LinkId,
) {
    attach_actor_inner(state, None, 8192).await
}

/// Like `attach_actor`, but the adapter is pinned to a contact: the handle
/// carries the contact identity and the context confirms it, as a real
/// device's radio link would. The actor still proves with its own fresh link
/// key, which is not the contact identity (item 5).
async fn attach_actor_pinned(
    state: &Arc<State>,
    contact: &pathweft_core::PublicKey,
) -> (
    ProtectedStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DuplexOutcome>,
    pathweft_core::link::LinkBinding,
    pathweft_core::discovery::LinkId,
) {
    attach_actor_inner(state, Some(contact), 8192).await
}

async fn attach_actor_inner(
    state: &Arc<State>,
    contact: Option<&pathweft_core::PublicKey>,
    capacity: usize,
) -> (
    ProtectedStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DuplexOutcome>,
    pathweft_core::link::LinkBinding,
    pathweft_core::discovery::LinkId,
) {
    let (actor_end, writer, binding, handle) = actor_connection(state, contact, capacity).await;
    let (link, _) = state
        .register_adapter_discovery_link("stall", DiscoveryLinkKind::Ble, None, handle.id())
        .unwrap();
    handle.context().set_discovery_link(link);
    (actor_end, writer, binding, link)
}

/// One protected connection to a scripted actor, bound to the adapter slot "stall".
async fn actor_connection(
    state: &Arc<State>,
    contact: Option<&pathweft_core::PublicKey>,
    capacity: usize,
) -> (
    ProtectedStream<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<DuplexOutcome>,
    pathweft_core::link::LinkBinding,
    OutboundHandle,
) {
    let (node_io, actor_io) = tokio::io::duplex(capacity);
    let node_end_fut = ProtectedStream::connect_initiator(
        node_io,
        pathweft_core::link::LinkAuthConfig::anonymous(None),
    );
    let actor_end_fut = ProtectedStream::accept_responder(
        actor_io,
        pathweft_core::link::LinkAuthConfig::anonymous(None),
    );
    let (node_end, actor_end) = tokio::try_join!(node_end_fut, actor_end_fut).unwrap();
    let context = node_end.context();
    let binding = *context.binding();
    let (stream, session) = node_end.into_parts();
    let (tx, rx) = tokio::sync::mpsc::channel(LINK_SEND_QUEUE);
    let (low_tx, low_rx) = tokio::sync::mpsc::channel(LINK_LOW_SEND_QUEUE);
    let handle = OutboundHandle::new_with_low(
        state.links.next_link_id(),
        contact.cloned(),
        tx,
        low_tx,
        BLE_HANDSHAKE_TIMEOUT,
        context.clone(),
    );
    if let Some(contact) = contact {
        context.confirm_contact(*contact).unwrap();
    }
    state
        .links
        .bind_adapter("stall".to_owned(), handle.clone())
        .unwrap();
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    // Keep the sender alive for the test's lifetime (forget is fine in a test).
    std::mem::forget(_shutdown_tx);
    let on_frame_state = state.clone();
    let on_frame_handle = handle.clone();
    let bound_handle = handle.clone();
    let writer = tokio::spawn(run_duplex_link(
        stream,
        session,
        rx,
        LaneReceivers {
            low: Some(low_rx),
            ..Default::default()
        },
        BLE_HANDSHAKE_TIMEOUT,
        shutdown_rx,
        move |frame| {
            let state = on_frame_state.clone();
            let handle = on_frame_handle.clone();
            Box::pin(async move {
                let _ = state.dispatch_adapter_frame(&frame, &handle).await;
            })
        },
    ));
    (actor_end, writer, binding, bound_handle)
}

#[derive(Clone, Copy)]
enum ActorScript {
    /// Old-format proof first, then the binding-signed proof 3.5 s later: this runs
    /// unchanged against the pre-fix code (up via the old proof, then the stall
    /// assertions fail there) and against the fixed code (up via the new proof).
    DualFormat,
    /// A bad-signature proof, a valid proof 0.5 s later (must be dropped by the
    /// spacing rule), then the valid proof again after the spacing window.
    InvalidThenValid,
    /// Like DualFormat, plus: when A's private envelope arrives here (A routes a
    /// private message through this actor), offer the item at once and report how
    /// long A's Want took (B5 timing probe).
    TcpPrivateProbe,
    /// A PWN1 item sent before the neighbour is bound-and-capable (must be dropped,
    /// not buffered), then the same item again after NeighbourUp on command.
    PreProofItem,
}

enum ActorEvent {
    InvalidSent,
    ValidSent,
    Proof(Vec<u8>),
    /// InvalidThenValid: the spacing window elapsed with no Want answering the
    /// +0.5 s proofs; the actor waits for the test's ack before resending.
    WindowDone,
    EarlyWant,
    WantDelta(Duration),
}

fn actor_echo(
    heard: &pathweft_core::discovery::Code,
    own: &pathweft_core::discovery::Code,
) -> pathweft_core::discovery::Code {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(b"pathweft/heard/v1")
        .chain_update(heard.0)
        .chain_update(own.0)
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    pathweft_core::discovery::Code(out)
}

fn actor_hello_of(bytes: &[u8]) -> pathweft_core::discovery::Frame {
    use pathweft_core::discovery::{NetworkFrame, parse_network_frame};
    match parse_network_frame(bytes).unwrap() {
        NetworkFrame::Discovery(frame) => frame,
        NetworkFrame::Legacy(_) => panic!("legacy frame instead of a greeting"),
    }
}

async fn actor_send_hello<S>(actor: &mut ProtectedStream<S>, f: pathweft_core::discovery::Frame)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let bytes = f.to_bytes().unwrap();
    actor.send_data(&bytes).await.unwrap();
}

async fn actor_send_have<S>(
    actor: &mut ProtectedStream<S>,
    sender: pathweft_core::discovery::Code,
    entry: &pathweft_core::spread::HaveEntry,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let frame = pathweft_core::spread::SpreadFrame::Have {
        sender,
        class: 1,
        entries: vec![*entry],
    };
    let bytes = frame.encode().unwrap();
    actor.send_data(&bytes).await.unwrap();
}

/// The actor's binding-signed proof, as a neighbour with code `own` sends it to
/// a node whose code on the link is `theirs`.
fn actor_proof(
    identity: &pathweft_core::Identity,
    binding: &pathweft_core::link::LinkBinding,
    own: pathweft_core::discovery::Code,
    theirs: pathweft_core::discovery::Code,
) -> Vec<u8> {
    let public = identity.public_key().to_bytes();
    let mut data = Vec::new();
    data.extend_from_slice(binding.as_bytes());
    data.extend_from_slice(&own.0);
    data.extend_from_slice(&theirs.0);
    data.extend_from_slice(&public);
    let signature = identity
        .sign(b"pathweft/nearby-neighbour/v1", &data)
        .unwrap();
    let mut proof = Vec::new();
    proof.extend_from_slice(b"PWNK");
    proof.push(1);
    proof.extend_from_slice(&own.0);
    proof.extend_from_slice(&public);
    proof.extend_from_slice(&signature);
    proof
}

/// Read until `pick` takes a frame.
async fn actor_wait<T>(
    actor: &mut ProtectedStream<tokio::io::DuplexStream>,
    what: &str,
    mut pick: impl FnMut(Vec<u8>) -> Option<T>,
) -> T {
    timeout(Duration::from_secs(30), async {
        loop {
            let frame = actor.recv_data().await.unwrap().unwrap();
            if let Some(found) = pick(frame) {
                return found;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the node never sent {what}"))
}

/// Offer one message, hand it over when asked, and wait until the node shows it.
async fn actor_delivers(
    actor: &mut ProtectedStream<tokio::io::DuplexStream>,
    peer: &Peer,
    days: &mut pathweft_core::nearby::DayIdentityManager,
    own: pathweft_core::discovery::Code,
    text: &str,
) {
    use pathweft_core::spread::{HaveEntry, SpreadFrame};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (message, _) = days.compose_message(now, |_| 0, None, text).unwrap();
    let entry = HaveEntry {
        id: message.id(),
        author_tag: message.author_tag(),
        hops_left: 8,
        age_secs: 0,
    };
    actor_send_have(actor, own, &entry).await;
    actor_wait(actor, "a Want", |frame| match SpreadFrame::decode(&frame) {
        Ok(SpreadFrame::Want { ids, .. }) if ids.contains(&entry.id) => Some(()),
        _ => None,
    })
    .await;
    let item = SpreadFrame::Item {
        sender: own,
        class: 1,
        hops_left: 8,
        age_secs: 0,
        bytes: message.wire_bytes().to_vec(),
    };
    actor.send_data(&item.encode().unwrap()).await.unwrap();
    wait_text(peer, text).await;
}

/// A new protected connection on a link whose codes stay: the writer and the
/// proof must be renewed for it, and messages must flow over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_renews_writer_and_proof_for_a_replaced_connection() {
    use pathweft_core::discovery::{Code, Frame, Handshake, NetworkFrame, parse_network_frame};
    let mut a = Peer::new("NB_RH_A");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (mut actor, writer, binding, handle) = actor_connection(&state, None, 8192).await;
    let (link, _) = state
        .register_adapter_discovery_link("stall", DiscoveryLinkKind::Ble, None, handle.id())
        .unwrap();
    handle.context().set_discovery_link(link);
    state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    let (code1, code2) = (Code([7; 16]), Code([9; 16]));
    let a_code = actor_wait(&mut actor, "a greeting", |f| match actor_hello_of(&f) {
        Frame::Hello { link, .. } => Some(link),
        _ => None,
    })
    .await;
    for (own, heard) in [
        (code1, vec![]),
        (code1, vec![actor_echo(&a_code, &code1)]),
        (
            code2,
            vec![
                pathweft_core::nearby::capability_echo(code2, a_code),
                actor_echo(&a_code, &code2),
            ],
        ),
    ] {
        let hello = Frame::Hello {
            link: own,
            heard,
            powered: true,
        };
        actor_send_hello(&mut actor, hello).await;
    }
    let neighbour = pathweft_core::Identity::generate().unwrap();
    let mut days = pathweft_core::nearby::DayIdentityManager::new();
    days.accept_rules(pathweft_core::nearby::RULES_VERSION);
    days.set_name("Actor").unwrap();
    // The node proves itself once it has seen the sign.
    let first_proof = actor_wait(&mut actor, "its proof", |f| {
        f.starts_with(b"PWNK").then_some(f)
    })
    .await;
    assert!(matches!(
        parse_network_frame(&first_proof),
        Err(_) | Ok(NetworkFrame::Legacy(_))
    ));
    let proof = actor_proof(&neighbour, &binding, code2, a_code);
    actor.send_data(&proof).await.unwrap();
    actor_delivers(&mut actor, &a, &mut days, code2, "first connection").await;

    // The connection goes and another takes the same link: no LinkDown, same codes.
    drop(actor);
    timeout(Duration::from_secs(20), async {
        while !handle.is_closed() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first connection never closed");
    writer.abort();
    let (mut actor, writer, binding, second) = actor_connection(&state, None, 8192).await;
    second.context().set_discovery_link(link);
    let second_proof = actor_wait(&mut actor, "a proof on the new connection", |f| {
        f.starts_with(b"PWNK").then_some(f)
    })
    .await;
    assert_ne!(second_proof, first_proof, "the proof was not signed again");
    let proof = actor_proof(&neighbour, &binding, code2, a_code);
    actor.send_data(&proof).await.unwrap();
    actor_delivers(&mut actor, &a, &mut days, code2, "second connection").await;
    writer.abort();
    a.stop().await;
}

/// A link already up is not brought up again by the start-up job: an adapter
/// whose slot equals a configured address shares that entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_up_leaves_a_link_that_is_already_up() {
    let mut a = Peer::new("NB_SU_A");
    start_peer_config(&mut a, |config| {
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (_actor, writer, binding, link) = attach_actor_big(&state).await;
    state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(pathweft_core::discovery::Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    let code = || {
        let rt = state.discovery.as_ref().unwrap();
        rt.engine.lock().unwrap().link_code(link)
    };
    let before = code();
    assert!(before.is_some());
    state.bring_up_at_start(link, LinkKind::Ble).await;
    assert_eq!(code(), before, "the link was brought up a second time");
    writer.abort();
    a.stop().await;
}

/// With Nearby off a `PWNK` or `PWN1` frame in mid-link is an unreadable frame as
/// any other: the caller counts it as rejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_off_counts_its_frames_as_rejected() {
    let mut a = Peer::new("NB_OFF_R");
    start_peer_config(&mut a, |config| {
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (_actor, writer, _, link) = attach_actor_big(&state).await;
    let handle = state.links.lookup_adapter("stall", None).unwrap().unwrap();
    assert_eq!(handle.context().discovery_link(), Some(link));
    for magic in [b"PWNK", pathweft_core::spread::PWN1_MAGIC] {
        let mut frame = magic.to_vec();
        frame.extend_from_slice(&[1; 64]);
        assert!(
            state
                .dispatch_network_frame_on(&frame, Some(handle.context()))
                .await
                .is_err()
        );
        assert!(state.dispatch_network_frame_on(&frame, None).await.is_err());
    }
    writer.abort();
    a.stop().await;
}

/// With Nearby off an accepted protected link gets no handle and no entry in the
/// inbound list; with it on it gets both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_off_keeps_no_handle_for_accepted_links() {
    for on in [false, true] {
        let (mut a, mut b) = (Peer::new("NB_IN_A"), Peer::new("NB_IN_B"));
        start_nearby(&mut a, &[&b], on).await;
        start_nearby(&mut b, &[&a], on).await;
        // Bound: B has read A's greetings, so B has accepted A's connection.
        a.wait_bound(1).await;
        b.wait_bound(1).await;
        let held = b.node().state.links.inbound_tcp(a.addr.ip());
        assert_eq!(held.is_some(), on, "nearby on: {on}");
        a.stop().await;
        b.stop().await;
    }
}

/// Receiving a private frame never waits on the Nearby lock, which status, read
/// and save hold while they copy up to 200 messages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_lock_does_not_hold_up_a_received_private_frame() {
    let mut a = Peer::new("NB_LK_A");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (_actor, writer, _, link) = attach_actor_big(&state).await;
    let handle = state.links.lookup_adapter("stall", None).unwrap().unwrap();
    let packet = pathweft_core::Envelope {
        version: 1,
        id: uuid::Uuid::new_v4(),
        source: pathweft_core::Identity::generate().unwrap().id(),
        destination: pathweft_core::Identity::generate().unwrap().id(),
        remaining_hops: 1,
        nonce: [0; 24],
        ciphertext: vec![0; 32],
    };
    let bytes = serde_json::to_vec(&packet).unwrap();
    let held = state.nearby.as_ref().unwrap().hold_inner();
    let receiving = tokio::spawn({
        let state = state.clone();
        let context = handle.context().clone();
        async move {
            // Refused or not: only that it returns matters here.
            let _ = state
                .dispatch_network_frame_on(&bytes, Some(&context))
                .await;
        }
    });
    let received = timeout(Duration::from_secs(10), receiving).await;
    drop(held);
    received
        .expect("receiving a private frame waited for the Nearby lock")
        .unwrap();
    assert!(state.nearby.as_ref().unwrap().activity_noted(link));
    writer.abort();
    a.stop().await;
}

async fn run_actor<S>(
    mut actor: ProtectedStream<S>,
    script: ActorScript,
    events: tokio::sync::mpsc::UnboundedSender<ActorEvent>,
    mut item_cmds: tokio::sync::mpsc::UnboundedReceiver<()>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use pathweft_core::Identity;
    use pathweft_core::discovery::{Code, Frame, NetworkFrame, parse_network_frame};
    use pathweft_core::spread::{HaveEntry, SpreadFrame};
    let actor_identity = Identity::generate().unwrap();
    let code1 = Code([7u8; 16]);
    let code2 = Code([9u8; 16]);
    let hello = actor.recv_data().await.unwrap().unwrap();
    let a_code = match actor_hello_of(&hello) {
        Frame::Hello { link, .. } => link,
        other => panic!("A greeted with {other:?}"),
    };
    actor_send_hello(
        &mut actor,
        Frame::Hello {
            link: code1,
            heard: vec![],
            powered: true,
        },
    )
    .await;
    let _reply = actor.recv_data().await.unwrap().unwrap();
    actor_send_hello(
        &mut actor,
        Frame::Hello {
            link: code1,
            heard: vec![actor_echo(&a_code, &code1)],
            powered: true,
        },
    )
    .await;
    // The item this actor offers (A5/A6 scripts): composed once, offered by Have,
    // sent as Item only when A asks.
    let item: Option<(Vec<u8>, HaveEntry)> = if matches!(
        script,
        ActorScript::PreProofItem | ActorScript::InvalidThenValid | ActorScript::TcpPrivateProbe
    ) {
        let mut days = pathweft_core::nearby::DayIdentityManager::new();
        days.accept_rules(pathweft_core::nearby::RULES_VERSION);
        days.set_name("Actor").unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let text = match script {
            ActorScript::PreProofItem => "before proof",
            ActorScript::TcpPrivateProbe => "private probe",
            _ => "spacing probe",
        };
        let (message, _) = days.compose_message(now, |_| 0, None, text).unwrap();
        let entry = HaveEntry {
            id: message.id(),
            author_tag: message.author_tag(),
            hops_left: 8,
            age_secs: 0,
        };
        let bytes = SpreadFrame::Item {
            sender: code2,
            class: 1,
            hops_left: 8,
            age_secs: 0,
            bytes: message.wire_bytes().to_vec(),
        }
        .encode()
        .unwrap();
        Some((bytes, entry))
    } else {
        None
    };
    if matches!(script, ActorScript::PreProofItem) {
        // Offered now: bound from the echo, but the Nearby sign (sent next, on
        // code2) has not been seen, so this must not be buffered by A.
        let entry = &item.as_ref().unwrap().1;
        actor_send_have(&mut actor, code2, entry).await;
    }
    // A new code greets at once; carry the sign on it so the greet-back is signed.
    actor_send_hello(
        &mut actor,
        Frame::Hello {
            link: code2,
            heard: vec![
                pathweft_core::nearby::capability_echo(code2, a_code),
                actor_echo(&a_code, &code2),
            ],
            powered: true,
        },
    )
    .await;
    let mut saw_sign = false;
    let mut early_proof: Vec<u8> = Vec::new();
    for _ in 0..20 {
        // Wait for the next frame by condition, however long the machine
        // takes: the test's own event waits are the failure detectors, and
        // a fixed recv timeout here only raced them under load (item 11).
        let reply = actor.recv_data().await.unwrap().unwrap();
        if reply.starts_with(b"PWNK") {
            early_proof = reply;
            continue;
        }
        if let Ok(NetworkFrame::Discovery(Frame::Hello { heard, .. })) = parse_network_frame(&reply)
            && heard.contains(&pathweft_core::nearby::capability_echo(a_code, code2))
        {
            saw_sign = true;
            break;
        }
    }
    assert!(saw_sign, "A never signed its greeting for the actor link");
    let binding = *actor.context().binding();
    let proof_new = |identity: &Identity, binding: &pathweft_core::link::LinkBinding| {
        actor_proof(identity, binding, code2, a_code)
    };
    let proof_old = {
        let public = actor_identity.public_key().to_bytes();
        let mut data = Vec::new();
        data.extend_from_slice(&code2.0);
        data.extend_from_slice(&a_code.0);
        data.extend_from_slice(&public);
        let signature = actor_identity
            .sign(b"pathweft/nearby-neighbour/v1", &data)
            .unwrap();
        let mut proof = Vec::new();
        proof.extend_from_slice(b"PWNK");
        proof.push(1);
        proof.extend_from_slice(&code2.0);
        proof.extend_from_slice(&public);
        proof.extend_from_slice(&signature);
        proof
    };
    match script {
        ActorScript::DualFormat | ActorScript::PreProofItem | ActorScript::TcpPrivateProbe => {
            actor.send_data(&proof_old).await.unwrap();
            sleep(Duration::from_millis(3500)).await;
            actor
                .send_data(&proof_new(&actor_identity, &binding))
                .await
                .unwrap();
            let _ = events.send(ActorEvent::ValidSent);
        }
        ActorScript::InvalidThenValid => {
            let mut bad = proof_new(&actor_identity, &binding);
            let last = bad.len() - 1;
            bad[last] ^= 1;
            actor.send_data(&bad).await.unwrap();
            let _ = events.send(ActorEvent::InvalidSent);
            sleep(Duration::from_millis(500)).await;
            // Both formats at +0.5 s: the pre-fix code accepts the old one at once
            // (the spacing failure this test demonstrates), the fixed code drops
            // both inside the spacing window.
            actor.send_data(&proof_old).await.unwrap();
            actor
                .send_data(&proof_new(&actor_identity, &binding))
                .await
                .unwrap();
            let _ = events.send(ActorEvent::ValidSent);
            // Offer the item at once: only an accepted proof lets A ask for it.
            let entry = &item.as_ref().unwrap().1;
            actor_send_have(&mut actor, code2, entry).await;
            // Read during the spacing window: a Want that arrives here means the
            // +0.5 s proof was accepted (the pre-fix behaviour this test catches).
            let window_end = Instant::now() + Duration::from_millis(5000);
            while Instant::now() < window_end {
                let remains = window_end - Instant::now();
                match tokio::time::timeout(remains, actor.recv_data()).await {
                    Ok(Ok(Some(frame))) => {
                        if let Ok(SpreadFrame::Want { ids, .. }) = SpreadFrame::decode(&frame)
                            && ids.contains(&entry.id)
                        {
                            let bytes = item.as_ref().unwrap().0.clone();
                            let _ = actor.send_data(&bytes).await;
                        }
                    }
                    _ => break,
                }
            }
            // WindowDone + ack (item 11): the test checks the not-delivered
            // condition now, then acks; only then is the valid proof resent.
            // No wall-clock race between the test and this actor.
            let _ = events.send(ActorEvent::WindowDone);
            let _ = item_cmds.recv().await;
            actor
                .send_data(&proof_new(&actor_identity, &binding))
                .await
                .unwrap();
            let _ = events.send(ActorEvent::ValidSent);
        }
    }
    // Post-proof loop: capture A's proof, answer Wants with the item once. For the
    // PreProofItem script, a Want that arrives before the command means the early
    // Have was buffered and replayed — reported as EarlyWant.
    let mut proof_reported = false;
    let mut item_sent = false;
    let mut envelope_at: Option<Instant> = None;
    let mut want_reported = false;
    let mut cmd_done = !matches!(script, ActorScript::PreProofItem);
    if !early_proof.is_empty() {
        let _ = events.send(ActorEvent::Proof(early_proof));
        proof_reported = true;
        if matches!(script, ActorScript::DualFormat) {
            std::future::pending::<()>().await;
        }
    }
    loop {
        tokio::select! {
            biased;
            _ = item_cmds.recv(), if matches!(script, ActorScript::PreProofItem) && !cmd_done => {
                cmd_done = true;
                let entry = &item.as_ref().unwrap().1;
                actor_send_have(&mut actor, code2, entry).await;
            }
            got = actor.recv_data() => {
                let Ok(Some(frame)) = got else {
                    return;
                };
                if frame.starts_with(b"PWNK") {
                    if !proof_reported {
                        proof_reported = true;
                        let _ = events.send(ActorEvent::Proof(frame));
                    }
                    if matches!(script, ActorScript::DualFormat) {
                        // B2 stall: park holding the pipe, never reading again.
                        std::future::pending::<()>().await;
                    }
                    continue;
                }
                if matches!(script, ActorScript::TcpPrivateProbe)
                    && envelope_at.is_none()
                    && matches!(parse_network_frame(&frame), Ok(NetworkFrame::Legacy(_)))
                {
                    envelope_at = Some(Instant::now());
                    let entry = &item.as_ref().unwrap().1;
                    actor_send_have(&mut actor, code2, entry).await;
                    continue;
                }
                if let Ok(SpreadFrame::Want { ids, .. }) = SpreadFrame::decode(&frame)
                    && let Some((bytes, entry)) = &item
                    && ids.contains(&entry.id)
                {
                    if cmd_done && !item_sent {
                        item_sent = true;
                        if let Some(at) = envelope_at
                            && !want_reported
                        {
                            want_reported = true;
                            let _ =
                                events.send(ActorEvent::WantDelta(at.elapsed()));
                        }
                        let _ = actor.send_data(bytes).await;
                    } else if !cmd_done {
                        let _ = events.send(ActorEvent::EarlyWant);
                    }
                }
            }
        }
    }
}

async fn next_proof(rx: &mut tokio::sync::mpsc::UnboundedReceiver<ActorEvent>) -> Vec<u8> {
    timeout(Duration::from_secs(30), async {
        loop {
            match rx.recv().await {
                Some(ActorEvent::Proof(bytes)) => return bytes,
                Some(_) => continue,
                None => panic!("actor task ended"),
            }
        }
    })
    .await
    .expect("actor never got A's proof")
}

/// B2 (review fix, most important): a link whose writes hang must not delay the
/// discovery tick, status, or a private message on another link. The actor stops
/// reading after NeighbourUp, so A's writer to it blocks on the 16-byte pipe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_a_stalled_writer_does_not_delay_tick_status_or_private_mail() {
    use pathweft_core::discovery::Handshake;
    let (mut a, mut c) = (Peer::new("NB_S_A"), Peer::new("NB_S_C"));
    let (a_addr, c_addr) = (a.addr, c.addr);
    start_peer_config(&mut c, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![a.key];
        config.routes = vec![Route {
            destination: a.id,
            via: a_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: a_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![c.key];
        config.routes = vec![Route {
            destination: c.id,
            via: c_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: c_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    a.wait_bound(1).await;

    let state = a.node().state.clone();
    let (actor_end, writer, binding, link) = attach_actor(&state).await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_item_tx, item_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let actor_task = tokio::spawn(run_actor(
        actor_end,
        ActorScript::DualFormat,
        events_tx,
        item_rx,
    ));
    state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    let a_proof = next_proof(&mut events_rx).await;
    // Both proofs are in by now; give A's sync tick a moment to bring the
    // neighbour up (on the pre-fix code it came up on the first proof).
    sleep(Duration::from_secs(1)).await;
    timeout(Duration::from_secs(15), async {
        loop {
            if nearby_status(&a).await["devices"].as_u64().unwrap_or(0) >= 1 {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("actor link never came up on A");

    // Sending Nearby now writes (and stalls) on the actor pipe; none of these may wait.
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let sent = timeout(
        Duration::from_secs(3),
        a.node().request(Request::NearbySend {
            text: "stall probe".into(),
        }),
    )
    .await;
    assert!(sent.is_ok(), "nearby_send waited on a stalled writer");
    // Tick repeatedly for two seconds: the queued have comes due inside one of
    // these ticks, and that tick must still return at once (B2).
    for _ in 0..20 {
        let ticked = timeout(Duration::from_secs(3), state.nearby_tick()).await;
        assert!(ticked.is_ok(), "nearby tick waited on a stalled writer");
        sleep(Duration::from_millis(100)).await;
    }
    let private = timeout(
        Duration::from_secs(3),
        a.send(&c, "private while stalled", 2500),
    )
    .await;
    assert!(
        private.as_ref().is_ok_and(|r| r.ok),
        "a private message waited on the stalled Nearby writer: {:?}",
        private.map(|r| r.error)
    );
    let mut found = false;
    for _ in 0..100 {
        if texts(&c).iter().any(|t| t == "private while stalled") {
            found = true;
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(found, "C never received the private message");
    // A1, checked after the stall assertions so a pre-fix run fails on the stall.
    assert!(
        !a_proof
            .windows(64)
            .any(|w| w == a.key.to_bytes().as_slice()),
        "A's proof carries its node identity key"
    );

    actor_task.abort();
    writer.abort();
    a.stop().await;
    c.stop().await;
}

/// A5 (review fix): proof signature work is spaced — a valid proof sent within the
/// spacing window after a failed check is dropped, and the same proof after the
/// window is accepted. On the pre-fix code the first valid proof is accepted at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_proof_checks_are_spaced_per_link() {
    use pathweft_core::discovery::Handshake;
    let mut a = Peer::new("NB_P5_A");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (actor_end, writer, binding, link) = attach_actor_big(&state).await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (item_tx, item_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let actor_task = tokio::spawn(run_actor(
        actor_end,
        ActorScript::InvalidThenValid,
        events_tx,
        item_rx,
    ));
    state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    // Wait for the invalid proof, then the valid one 0.5 s later.
    timeout(Duration::from_secs(20), async {
        loop {
            match events_rx.recv().await {
                Some(ActorEvent::InvalidSent) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("actor never sent the invalid proof");
    timeout(Duration::from_secs(20), async {
        loop {
            match events_rx.recv().await {
                Some(ActorEvent::ValidSent) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("actor never sent the valid proof");
    // Condition, not a clock (item 11): the actor reports when its spacing
    // window has elapsed with no Want answering the +0.5 s proofs, and waits
    // for our ack before resending. At that moment the offered item cannot
    // have been asked for or delivered.
    timeout(Duration::from_secs(20), async {
        loop {
            match events_rx.recv().await {
                Some(ActorEvent::WindowDone) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("actor never finished the spacing window");
    assert!(
        read_messages(&a)
            .await
            .iter()
            .all(|m| m["text"] != "spacing probe"),
        "a proof inside the spacing window was checked and accepted"
    );
    item_tx.send(()).unwrap();
    // The resent valid proof (after the window) brings it up and the item arrives.
    timeout(Duration::from_secs(15), async {
        loop {
            if read_messages(&a)
                .await
                .iter()
                .any(|m| m["text"] == "spacing probe")
            {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("resent valid proof never brought the neighbour up");
    actor_task.abort();
    writer.abort();
    a.stop().await;
}

/// A6 (review fix): a PWN1 frame arriving before the link is bound-and-capable is
/// dropped, not buffered for later replay. On the pre-fix code it was buffered and
/// delivered once the neighbour came up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_frames_before_bound_and_capable_are_dropped_not_buffered() {
    use pathweft_core::discovery::Handshake;
    let mut a = Peer::new("NB_P6_A");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
    })
    .await;
    let state = a.node().state.clone();
    let (actor_end, writer, binding, link) = attach_actor_big(&state).await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (item_tx, item_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let actor_task = tokio::spawn(run_actor(
        actor_end,
        ActorScript::PreProofItem,
        events_tx,
        item_rx,
    ));
    state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    // First the actor's valid proof: that is what brings the neighbour up. `devices`
    // alone only says "capable", which is true seconds earlier.
    timeout(Duration::from_secs(30), async {
        loop {
            match events_rx.recv().await {
                Some(ActorEvent::ValidSent) => break,
                Some(_) => continue,
                None => panic!("actor task ended"),
            }
        }
    })
    .await
    .expect("actor never sent its valid proof");
    timeout(Duration::from_secs(15), async {
        loop {
            if nearby_status(&a).await["devices"].as_u64().unwrap_or(0) >= 1 {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("actor link never came up on A");
    // No Want may arrive before the command below: that would mean the early Have
    // was buffered and replayed at NeighbourUp. This watches for something that must
    // not happen, so it needs a window; a busy computer cannot make it fail.
    let quiet_until = Instant::now() + Duration::from_secs(2);
    while let Ok(Some(event)) = tokio::time::timeout_at(quiet_until.into(), events_rx.recv()).await
    {
        assert!(
            !matches!(event, ActorEvent::EarlyWant),
            "a frame sent before bound-and-capable was buffered and replayed"
        );
    }
    assert!(
        read_messages(&a)
            .await
            .iter()
            .all(|m| m["text"] != "before proof"),
        "a frame sent before bound-and-capable was buffered and replayed"
    );
    // The same item after NeighbourUp is delivered normally. The limit is wide:
    // on a busy computer the actor and node tasks can wait seconds for a turn.
    item_tx.send(()).unwrap();
    timeout(Duration::from_secs(30), async {
        loop {
            if read_messages(&a)
                .await
                .iter()
                .any(|m| m["text"] == "before proof")
            {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the item sent after NeighbourUp was not delivered; events: {:?}",
            a.events.lock().unwrap()
        )
    });
    actor_task.abort();
    writer.abort();
    a.stop().await;
}

/// B5 (review fix): our own private send over a discovery link counts as private
/// activity there, so the next Nearby ask on that link waits about a second. The
/// actor is A's manual-route next hop for a private message to C: it timestamps the
/// envelope, offers its item at once, and reports when A's Want arrives. On the
/// pre-fix code (no activity fed for our own sends) the Want comes back at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_waits_after_our_own_private_send_on_the_link() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let actor_addr = listener.local_addr().unwrap();
    let mut a = Peer::new("NB_V5_A");
    let mut c = Peer::new("NB_V5_C");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![c.key];
        config.routes = vec![Route {
            destination: c.id,
            via: actor_addr,
            expected_peer: None,
        }];
        config.links = vec![DiscoveryLink {
            address: actor_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;
    let _ = &mut c;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_item_tx, item_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let actor_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let actor = ProtectedStream::accept_responder(
            stream,
            pathweft_core::link::LinkAuthConfig::anonymous(None),
        )
        .await
        .unwrap();
        run_actor(actor, ActorScript::TcpPrivateProbe, events_tx, item_rx).await;
    });
    let _proof = next_proof(&mut events_rx).await;
    timeout(Duration::from_secs(15), async {
        loop {
            if nearby_status(&a).await["devices"].as_u64().unwrap_or(0) >= 1 {
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("actor link never came up on A");

    // Let every earlier pause and trickle window expire, so the envelope's own
    // private activity starts a fresh pause (held-back window is 5 s in the core).
    sleep(Duration::from_millis(5500)).await;
    // A private message routed through the actor. No receipt will ever come back
    // (the actor is not C), so the send times out — after the envelope went out.
    let _ = a
        .node()
        .request(Request::Send {
            channel: None,
            to: c.id,
            message: "via actor".into(),
            reply: None,
            timeout_ms: 800,
        })
        .await;
    let delta = timeout(Duration::from_secs(15), async {
        loop {
            match events_rx.recv().await {
                Some(ActorEvent::WantDelta(d)) => return d,
                _ => continue,
            }
        }
    })
    .await
    .expect("A never asked for the offered item");
    assert!(
        delta >= Duration::from_millis(800),
        "A asked {delta:?} after its own private envelope went out on the link"
    );
    actor_task.abort();
    a.stop().await;
}

/// B7 (review fix): `same_name_before_ms` is when another key *last* used the name
/// before this message, and `nearby_mark_read` cannot move the watermark past the
/// last seq given out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_same_name_before_is_the_last_prior_use_and_mark_read_is_capped() {
    let (mut a, mut b, mut c, mut d) = (
        Peer::new("NB_7_A"),
        Peer::new("NB_7_B"),
        Peer::new("NB_7_C"),
        Peer::new("NB_7_D"),
    );
    start_nearby(&mut a, &[&c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut b, &[&c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut d, &[&c], true).await;
    sleep(Duration::from_millis(1100)).await;
    start_nearby(&mut c, &[&a, &b, &d], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    c.wait_bound(3).await;
    d.wait_bound(1).await;

    set_name_and_send(&a, "Kite", "one").await;
    wait_text(&c, "one").await;
    sleep(Duration::from_millis(1300)).await;
    set_name_and_send(&b, "Kite", "two").await;
    wait_text(&c, "two").await;
    sleep(Duration::from_millis(1300)).await;
    set_name_and_send(&d, "Kite", "three").await;
    wait_text(&c, "three").await;

    let messages = read_messages(&c).await;
    let written = |text: &str| {
        messages
            .iter()
            .find(|m| m["text"] == text)
            .and_then(|m| m["written_at_ms"].as_u64())
            .expect("written_at_ms")
    };
    let (t1, t2) = (written("one"), written("two"));
    assert!(t2 > t1, "test setup: sends must land in different seconds");
    let third = messages.iter().find(|m| m["text"] == "three").unwrap();
    assert_eq!(
        third["same_name_before_ms"].as_u64(),
        Some(t2),
        "same_name_before_ms must be the last prior use by another key"
    );

    // Cap: marking a seq that was never given out must not hide later messages.
    let last_seq = messages.last().unwrap()["seq"].as_u64().unwrap();
    nearby(&c, Request::NearbyMarkRead { seq: 9999 }).await;
    assert_eq!(nearby_status(&c).await["unread"], 0);
    set_name_and_send(&a, "Kite", "four").await;
    wait_text(&c, "four").await;
    let _ = last_seq;
    assert!(
        nearby_status(&c).await["unread"].as_u64().unwrap_or(0) >= 1,
        "mark_read past the last given seq hid a later message"
    );

    a.stop().await;
    b.stop().await;
    c.stop().await;
    d.stop().await;
}

/// Signs-name rule: a name ending in a space plus four signs-alphabet
/// characters can fake somebody's signs. Setting such a name is refused with
/// `nearby_bad_name`; a received message carrying one is never shown on the
/// receiving node (read/unread), though it still spreads through the core.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_names_ending_in_signs_are_refused_and_hidden() {
    let (mut a, mut b) = (Peer::new("NB_SG_A"), Peer::new("NB_SG_B"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;

    // Setting such a name is refused.
    let refused = a
        .node()
        .request(Request::NearbySetName {
            name: "Kite K7QD".into(),
        })
        .await;
    assert!(!refused.ok, "signs-like name accepted");
    assert_eq!(refused.error.as_deref(), Some("nearby_bad_name"));
    // Ordinary names work, including "Mary Jane" (item 7: the last four are
    // not all upper-case signs characters).
    let mary = a
        .node()
        .request(Request::NearbySetName {
            name: "Mary Jane".into(),
        })
        .await;
    assert!(mary.ok, "Mary Jane must be accepted");
    // Sending with it is refused the same way (the name can only be in place
    // if it predates the rule; the send check is defence in depth).
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;

    // B's core composes a message with the fake-signs name directly (bypassing
    // the node's set_name refusal, as a foreign node would) and spreads it.
    let mut days = pathweft_core::nearby::DayIdentityManager::new();
    days.set_name("Kite K7QD").unwrap();
    days.accept_rules(pathweft_core::nearby::RULES_VERSION);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (message, _) = days
        .compose_message(now, |_| 0, None, "fake signs name")
        .unwrap();
    b.node()
        .state
        .nearby_input(pathweft_core::spread::Input::LocalMessage { message });

    // A must never show it, and it must not count as unread. Give the spread
    // ample time (a normal message below proves the path works).
    sleep(Duration::from_secs(6)).await;
    assert!(
        !read_messages(&a)
            .await
            .iter()
            .any(|m| m["text"] == "fake signs name"),
        "signs-like message was shown on A"
    );
    assert_eq!(nearby_status(&a).await["unread"], 0);

    // Positive control: an ordinary message from B does arrive.
    set_name_and_send(&b, "Kite", "real message").await;
    wait_text(&a, "real message").await;
    assert!(
        !read_messages(&a)
            .await
            .iter()
            .any(|m| m["text"] == "fake signs name"),
        "signs-like message appeared later on A"
    );
    a.stop().await;
    b.stop().await;
}

/// Item 1 (third review): replacing a link's protected connection must not kill
/// Nearby on that link. The writer, the up neighbour and the proof are keyed by
/// link + connection, so a reconnect gets a fresh proof over the new binding
/// and new messages flow again. Control: a message before the close arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_survives_protected_reconnect_on_the_same_link() {
    let (mut a, mut b) = (Peer::new("NB_RC_A"), Peer::new("NB_RC_B"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&a, "Kite", "before reconnect").await;
    wait_text(&b, "before reconnect").await;

    // Close the pooled protected connections both ways. The discovery links
    // (and their codes) stay; only the connections are replaced when the next
    // hellos dial again.
    a.node().state.links.close_tcp(b.addr);
    b.node().state.links.close_tcp(a.addr);
    set_name_and_send(&a, "Kite", "after reconnect").await;

    // Tick A (and B) while the hellos redial: sync must notice the new
    // connections, re-prove, and flush the queued have over them.
    timeout(Duration::from_secs(150), async {
        loop {
            a.node().state.nearby_tick().await;
            b.node().state.nearby_tick().await;
            if read_messages(&b)
                .await
                .iter()
                .any(|m| m["text"] == "after reconnect")
            {
                return;
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("message after protected reconnect never arrived at B");
    a.stop().await;
    b.stop().await;
}

/// Item 2 (third review): the regular save runs on the tick, not only at stop.
/// A's state file must appear while A keeps running; with writes blocked at
/// stop (so the stop-save cannot be what persisted it), a restart still finds
/// the day key (name/signs), A's own message and the read position.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_regular_save_keeps_state_without_a_stop_save() {
    use std::os::unix::fs::PermissionsExt;
    let (mut a, mut b) = (Peer::new("NB_SV_A"), Peer::new("NB_SV_B"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&b, "Kite", "kept message").await;
    wait_text(&a, "kept message").await;
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    let seq = read_messages(&a).await.last().unwrap()["seq"]
        .as_u64()
        .unwrap();
    nearby(&a, Request::NearbyMarkRead { seq }).await;
    set_name_and_send(&a, "Kite", "own kept message").await;

    let state_file = a.dir.0.join("control.sock.nearby.json");
    timeout(Duration::from_secs(20), async {
        loop {
            a.node().state.nearby_tick().await;
            if state_file.exists() {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("regular save never wrote the state file while running");

    // Block writes so the stop-save cannot persist anything new, then stop.
    std::fs::set_permissions(&a.dir.0, std::fs::Permissions::from_mode(0o500)).unwrap();
    a.stop().await;
    std::fs::set_permissions(&a.dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();

    start_nearby(&mut a, &[&b], true).await;
    a.wait_bound(1).await;
    let status = nearby_status(&a).await;
    assert_eq!(status["name"], "Kite", "day key/name lost: {status}");
    assert_eq!(status["unread"], 0, "read position lost: {status}");
    let texts = read_messages(&a).await;
    assert!(
        texts.iter().any(|m| m["text"] == "own kept message"),
        "own message lost across restart: {texts:?}"
    );
    a.stop().await;
    b.stop().await;
}

/// The process ends and nothing is saved on the way out, as when Android reboots the
/// phone or kills the app: writes are blocked, so the stop-save cannot help.
async fn kill_without_saving(peer: &mut Peer) {
    use std::os::unix::fs::PermissionsExt;
    let mode = |mode| {
        std::fs::set_permissions(&peer.dir.0, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    mode(0o500);
    peer.stop().await;
    std::fs::set_permissions(&peer.dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
}

async fn blocked(peer: &Peer) -> Vec<String> {
    nearby(peer, Request::NearbyBlocked).await["authors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["author"].as_str().unwrap().to_owned())
        .collect()
}

fn some_author() -> String {
    Identity::generate().unwrap().public_key().to_string()
}

/// A name and a block are on disk at once: the block when its request answers, without
/// a stop-save and long before the next regular save.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_own_changes_survive_without_a_stop_save() {
    let mut a = Peer::new("NB_OWN_A");
    start_nearby(&mut a, &[], true).await;
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    // Past the first regular write, after which the next one waits five minutes.
    a.node().state.nearby_tick().await;
    sleep(Duration::from_millis(1500)).await;
    let author = some_author();
    nearby(
        &a,
        Request::NearbySetName {
            name: "Moss".into(),
        },
    )
    .await;
    nearby(
        &a,
        Request::NearbyBlock {
            author: author.clone(),
        },
    )
    .await;
    kill_without_saving(&mut a).await;

    start_nearby(&mut a, &[], true).await;
    assert_eq!(nearby_status(&a).await["name"], "Moss");
    assert_eq!(blocked(&a).await, vec![author.clone()]);
    nearby(&a, Request::NearbyUnblock { author }).await;
    kill_without_saving(&mut a).await;

    start_nearby(&mut a, &[], true).await;
    assert!(blocked(&a).await.is_empty(), "the unblock was forgotten");
    a.stop().await;
}

/// A request that waits for its write never waits for the spacing of the background
/// saves, also while one of those is waiting for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_a_block_right_after_a_name_change_does_not_wait() {
    let mut a = Peer::new("NB_NOW_A");
    start_nearby(&mut a, &[], true).await;
    let runtime = a.node().state.nearby_arc().unwrap();
    runtime.own_spacing_ms.store(600_000, Ordering::Relaxed);
    // The first write is not spaced; the one for the second name waits.
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    timeout(Duration::from_secs(10), async {
        while runtime.writes.load(Ordering::Relaxed) < 1 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the first name was not written");
    nearby(
        &a,
        Request::NearbySetName {
            name: "Moss".into(),
        },
    )
    .await;
    sleep(Duration::from_millis(200)).await;
    let author = some_author();
    timeout(
        Duration::from_secs(10),
        nearby(
            &a,
            Request::NearbyBlock {
                author: author.clone(),
            },
        ),
    )
    .await
    .expect("the block waited for the spacing");
    assert_eq!(runtime.writes.load(Ordering::Relaxed), 2);
    drop(runtime);
    kill_without_saving(&mut a).await;

    start_nearby(&mut a, &[], true).await;
    assert_eq!(nearby_status(&a).await["name"], "Moss");
    assert_eq!(blocked(&a).await, vec![author]);
    a.stop().await;
}

/// A name set while the phone has no trusted clock, over a saved state, is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_a_name_set_without_a_trusted_clock_is_saved() {
    let mut a = Peer::new("NB_NOCLOCK_A");
    start_nearby(&mut a, &[], true).await;
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    a.stop().await;

    start_nearby(&mut a, &[], true).await;
    a.node().state.nearby_arc().unwrap().forget_clock();
    nearby(
        &a,
        Request::NearbySetName {
            name: "Moss".into(),
        },
    )
    .await;
    a.stop().await;

    start_nearby(&mut a, &[], true).await;
    assert_eq!(nearby_status(&a).await["name"], "Moss");
    a.stop().await;
}

/// A block that could not be written answers so, holds meanwhile, and is written later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_a_block_that_cannot_be_saved_says_so_and_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let mut a = Peer::new("NB_NOSAVE_A");
    start_nearby(&mut a, &[], true).await;
    nearby(
        &a,
        Request::NearbySetName {
            name: "Kite".into(),
        },
    )
    .await;
    sleep(Duration::from_millis(1500)).await;
    let writes = |a: &Peer| {
        let runtime = a.node().state.nearby_arc().unwrap();
        runtime.writes.load(Ordering::Relaxed)
    };
    let before = writes(&a);
    std::fs::set_permissions(&a.dir.0, std::fs::Permissions::from_mode(0o500)).unwrap();
    let author = some_author();
    let reply = a
        .node()
        .request(Request::NearbyBlock {
            author: author.clone(),
        })
        .await;
    assert!(!reply.ok);
    assert_eq!(reply.error.as_deref(), Some("nearby_not_saved"));
    assert_eq!(blocked(&a).await, vec![author.clone()]);
    std::fs::set_permissions(&a.dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The tick tries again, ten seconds after the first failure.
    timeout(Duration::from_secs(30), async {
        while writes(&a) < before + 2 {
            a.node().state.nearby_tick().await;
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the failed save was not tried again");
    sleep(Duration::from_millis(500)).await;
    kill_without_saving(&mut a).await;

    start_nearby(&mut a, &[], true).await;
    assert_eq!(blocked(&a).await, vec![author]);
    a.stop().await;
}

/// Nearby alone, with "Find paths by itself" on or off.
async fn start_nearby_alone(peer: &mut Peer, discovery: bool) {
    start_peer_config(peer, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = discovery;
    })
    .await;
}

/// Wait until the file holds `wanted` day keys and notes.
async fn wait_file(peer: &Peer, wanted: (usize, usize), seconds: u64) {
    let state = &peer.node().state;
    let runtime = state.nearby_arc().unwrap();
    timeout(Duration::from_secs(seconds), async {
        while runtime.in_file(&state.identity) != Some(wanted) {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let held = runtime.in_file(&state.identity);
        panic!("the file holds {held:?}, not {wanted:?}")
    });
}

async fn wait_first_write(peer: &Peer) {
    let runtime = peer.node().state.nearby_arc().unwrap();
    timeout(Duration::from_secs(10), async {
        while runtime.writes.load(Ordering::Relaxed) == 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("nothing was saved");
}

const HOUR_MS: u64 = 3_600_000;

/// Notes and day keys whose time ends while Pathweft runs leave the file too, though the
/// process never stops in order. Local time is made noon, so the day key ends in 16 hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_old_notes_and_day_keys_leave_the_file_while_running() {
    let mut a = Peer::new("NB_OLD_A");
    start_nearby_alone(&mut a, true).await;
    let time_of_day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        % 86_400;
    let offset = 43_200 - i32::try_from(time_of_day).unwrap();
    nearby(
        &a,
        Request::NearbySetUtcOffset {
            utc_offset_secs: offset,
        },
    )
    .await;
    set_name_and_send(&a, "Kite", "a note").await;
    let runtime = a.node().state.nearby_arc().unwrap();
    wait_first_write(&a).await;
    wait_file(&a, (1, 1), 10).await;

    // The note ends after 6 hours, and the regular save takes it out of the file.
    runtime.run_on(6 * HOUR_MS + 60_000);
    wait_file(&a, (1, 0), 10).await;
    assert!(read_messages(&a).await.is_empty());

    // Two minutes before the key ends something else is saved, so no regular save is due
    // for five minutes: that the key leaves the file now is the tick's own work.
    runtime.run_on(9 * HOUR_MS + 57 * 60_000);
    let author = some_author();
    nearby(&a, Request::NearbyBlock { author }).await;
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        runtime.in_file(&a.node().state.identity),
        Some((1, 0)),
        "too early"
    );
    let writes = runtime.writes.load(Ordering::Relaxed);
    runtime.run_on(3 * 60_000);
    wait_file(&a, (0, 0), 10).await;
    assert_eq!(runtime.writes.load(Ordering::Relaxed), writes + 1);
    assert_eq!(nearby_status(&a).await["name"], "Kite");

    // A new day starts as usual, and nothing is written while nothing happens.
    let text = "a new day".into();
    nearby(&a, Request::NearbySend { text }).await;
    wait_file(&a, (1, 1), 10).await;
    let writes = runtime.writes.load(Ordering::Relaxed);
    sleep(Duration::from_millis(1500)).await;
    assert_eq!(runtime.writes.load(Ordering::Relaxed), writes);
    drop(runtime);
    a.stop().await;
}

/// A file from two days ago: the started node rewrites it by itself, with "Find paths by
/// itself" on and off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_a_start_on_an_old_file_cleans_it_by_itself() {
    for discovery in [true, false] {
        let mut a = Peer::new(if discovery { "NB_OLDF_A" } else { "NB_OLDF_B" });
        start_nearby_alone(&mut a, discovery).await;
        let runtime = a.node().state.nearby_arc().unwrap();
        runtime.live_in_the_past(48 * HOUR_MS);
        drop(runtime);
        set_name_and_send(&a, "Kite", "an old note").await;
        wait_first_write(&a).await;
        wait_file(&a, (1, 1), 10).await;
        kill_without_saving(&mut a).await;

        start_nearby_alone(&mut a, discovery).await;
        wait_file(&a, (0, 0), 10).await;
        assert_eq!(nearby_status(&a).await["name"], "Kite");
        a.stop().await;
    }
}

/// With "Find paths by itself" off nothing else ticks Nearby: its own slow tick, once a
/// minute, still cleans up, and starts no discovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_cleans_up_without_discovery() {
    let mut a = Peer::new("NB_NODISC_A");
    start_nearby_alone(&mut a, false).await;
    set_name_and_send(&a, "Kite", "a note").await;
    wait_first_write(&a).await;
    wait_file(&a, (1, 1), 10).await;
    let state = &a.node().state;
    assert!(state.discovery.is_none());
    state.nearby_arc().unwrap().run_on(31 * HOUR_MS);
    wait_file(&a, (0, 0), 75).await;
    assert!(a.node().state.discovery.is_none());
    assert!(read_messages(&a).await.is_empty());
    assert_eq!(nearby_status(&a).await["name"], "Kite");
    a.stop().await;
}

/// Strangers cannot cause writes: received notes wait for the regular save.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_received_notes_do_not_cause_writes() {
    let mut a = Peer::new("NB_W_A");
    start_nearby(&mut a, &[], true).await;
    let state = &a.node().state;
    let runtime = state.nearby_arc().unwrap();
    let stranger = Identity::generate().unwrap();
    let now = u32::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    for n in 0..1_000 {
        let message = pathweft_core::nearby::NearbyMessage::sign(
            &stranger,
            now,
            "Fern",
            &format!("note {n}"),
        )
        .unwrap();
        state.nearby_process(vec![pathweft_core::spread::Output::Delivered {
            message,
            shown_wall_secs: Some(u64::from(now)),
            own: false,
        }]);
        state.nearby_tick().await;
    }
    sleep(Duration::from_millis(1500)).await;
    // The first change is written at once, the rest after five minutes.
    let writes = runtime.writes.load(Ordering::Relaxed);
    assert!(writes <= 1, "{writes} writes");
    a.stop().await;
}

/// Item 5 (third review): Nearby must start between two contacts over a radio
/// link. The neighbour's proved link key is deliberately not its contact
/// identity, so no identity equality is demanded of the proof; the session
/// binding stops copied proofs instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_starts_between_contacts_over_a_radio_link() {
    let contact = pathweft_core::Identity::generate().unwrap();
    let mut a = Peer::new("NB_CT_A");
    start_peer_config(&mut a, |config| {
        config.nearby = true;
        config.protected_links = true;
        config.discovery = true;
        config.contacts = vec![contact.public_key()];
    })
    .await;
    let (actor_io, writer, binding, link) =
        attach_actor_pinned(&a.node().state, &contact.public_key()).await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    let (item_tx, item_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let actor_task = tokio::spawn(run_actor(
        actor_io,
        ActorScript::InvalidThenValid,
        events_tx,
        item_rx,
    ));
    a.node()
        .state
        .discover(Input::LinkUp {
            link,
            kind: LinkKind::Ble,
            handshake: Some(pathweft_core::discovery::Handshake {
                binding,
                dialled: true,
            }),
        })
        .await;
    // Condition: bound and capable (devices >= 1). The actor's resent proof
    // after its ack gate brings A up; the delivery poll below acks it.
    timeout(Duration::from_secs(30), async {
        loop {
            while let Ok(event) = events_rx.try_recv() {
                if matches!(event, ActorEvent::WindowDone) {
                    let _ = item_tx.send(());
                }
            }
            if nearby_status(&a).await["devices"].as_u64().unwrap_or(0) >= 1 {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("actor link never became capable on A");
    timeout(Duration::from_secs(25), async {
        loop {
            // Ack the actor's spacing-window gate as soon as it reports done,
            // so its resent proof (which brings A up) is not held back.
            while let Ok(event) = events_rx.try_recv() {
                if matches!(event, ActorEvent::WindowDone) {
                    let _ = item_tx.send(());
                }
            }
            if read_messages(&a)
                .await
                .iter()
                .any(|m| m["text"] == "spacing probe")
            {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("Nearby never came up between contacts (proof key != contact identity)");
    actor_task.abort();
    writer.abort();
    a.stop().await;
}

/// Item 6 (third review): `nearby_read{after: huge}` must not lift the
/// mark-read limit. last_seq comes from the messages that exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_read_after_huge_does_not_lift_the_mark_read_limit() {
    let (mut a, mut b) = (Peer::new("NB_R6_A"), Peer::new("NB_R6_B"));
    start_nearby(&mut a, &[&b], true).await;
    start_nearby(&mut b, &[&a], true).await;
    a.wait_bound(1).await;
    b.wait_bound(1).await;
    set_name_and_send(&b, "Kite", "first for limit").await;
    wait_text(&a, "first for limit").await;
    let read = nearby(
        &a,
        Request::NearbyRead {
            after: Some(u64::MAX),
            limit: None,
        },
    )
    .await;
    let first_seq = read["last_seq"].as_u64().unwrap();
    set_name_and_send(&b, "Kite", "second for limit").await;
    // Wait via status only: a nearby_read here would legitimately give out
    // seq 2 and lift the mark-read limit, which is not what is under test.
    timeout(Duration::from_secs(25), async {
        loop {
            if nearby_status(&a).await["latest"]["text"] == "second for limit" {
                return;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("second message never became unread");
    nearby(&a, Request::NearbyMarkRead { seq: u64::MAX }).await;
    assert_eq!(
        nearby_status(&a).await["unread"],
        1,
        "mark_read past the given-out seq (first_seq={first_seq}) cleared unread"
    );
    a.stop().await;
    b.stop().await;
}

/// The offset given at the start (`utc_offset_secs`) stays when the delivery check is
/// later given other phone values or switched with its default offset of 0; only
/// `nearby_set_utc_offset` changes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_start_utc_offset_survives_later_updates() {
    let mut a = Peer::new("NB_UO_A");
    start_nearby(&mut a, &[], true).await;
    a.node().set_utc_offset_secs(19_800);
    a.node()
        .check_renew_device(crate::node::check::DeviceValues {
            utc_offset_secs: 3600,
            phone_model: Some("test phone".into()),
            android_version: Some("18".into()),
            app_version: Some("0.3.24".into()),
        })
        .await;
    assert_eq!(a.node().state.utc_offset_secs(), 19_800);
    a.node()
        .check_set(false, 0, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(a.node().state.utc_offset_secs(), 19_800);
    nearby(
        &a,
        Request::NearbySetUtcOffset {
            utc_offset_secs: -3600,
        },
    )
    .await;
    assert_eq!(a.node().state.utc_offset_secs(), -3600);
    a.stop().await;
}

/// Item 9 (third review): `nearby_set_utc_offset` takes effect while running;
/// a later value wins over the start-of-process one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_set_utc_offset_takes_effect_while_running() {
    let mut a = Peer::new("NB_O9_A");
    start_nearby(&mut a, &[], true).await;
    nearby(
        &a,
        Request::NearbySetUtcOffset {
            utc_offset_secs: 7200,
        },
    )
    .await;
    assert_eq!(a.node().state.utc_offset_secs(), 7200);
    nearby(
        &a,
        Request::NearbySetUtcOffset {
            utc_offset_secs: -3600,
        },
    )
    .await;
    assert_eq!(a.node().state.utc_offset_secs(), -3600);
    a.stop().await;
}
