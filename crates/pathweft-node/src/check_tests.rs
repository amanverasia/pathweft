//! Tests for the delivery check (D-94). Deleted together with `check.rs` before the public beta.
use super::*;
use crate::inbox::{Inbox, Scope};
use crate::outbox::Outbox;
use crate::{Request, storage};
use pathweft_core::{Identity, NodeId, Payload, PublicKey};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

const OWNER_SEED: [u8; 32] = [7; 32];

struct TestNode {
    dir: PathBuf,
    identity_path: PathBuf,
    addr: std::net::SocketAddr,
    key: PublicKey,
    id: NodeId,
    events: Arc<Mutex<Vec<Value>>>,
    node: Option<crate::node::Node>,
    /// The phone values the next start brings, as the app does.
    device: Option<DeviceValues>,
}

impl Drop for TestNode {
    fn drop(&mut self) {
        if let Some(node) = self.node.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            let _ = tokio::task::block_in_place(|| handle.block_on(node.shutdown()));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl TestNode {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(format!("/tmp/pw-check-{}-{name}", Uuid::new_v4().simple()));
        storage::private_directory(&dir).unwrap();
        let identity = Identity::generate().unwrap();
        let identity_path = dir.join("identity.json");
        storage::save_identity(&identity_path, &identity).unwrap();
        storage::start_fresh_node_stores(&dir.join("control.sock"), identity.id()).unwrap();
        Self {
            dir,
            identity_path,
            addr: crate::test_ports::free_loopback_addr(),
            key: identity.public_key(),
            id: identity.id(),
            events: Arc::default(),
            node: None,
            device: None,
        }
    }

    async fn start(&mut self, contacts: &[(PublicKey, std::net::SocketAddr)]) {
        self.start_seeded(contacts, Some(OWNER_SEED)).await;
    }

    async fn start_seeded(
        &mut self,
        contacts: &[(PublicKey, std::net::SocketAddr)],
        seed: Option<[u8; 32]>,
    ) {
        self.start_full(contacts, seed, false).await;
    }

    async fn start_full(
        &mut self,
        contacts: &[(PublicKey, std::net::SocketAddr)],
        seed: Option<[u8; 32]>,
        app_access: bool,
    ) {
        self.start_impl(contacts, None, seed, app_access).await;
    }

    /// Like `start`, but only the contacts in `routed` get a route: the others are pinned
    /// with no way to them (the unreachable contacts of the pairing fault).
    async fn start_subset(
        &mut self,
        contacts: &[(PublicKey, std::net::SocketAddr)],
        routed: &[NodeId],
    ) {
        self.start_impl(contacts, Some(routed), Some(OWNER_SEED), false)
            .await;
    }

    async fn start_impl(
        &mut self,
        contacts: &[(PublicKey, std::net::SocketAddr)],
        routed: Option<&[NodeId]>,
        seed: Option<[u8; 32]>,
        app_access: bool,
    ) {
        let config = crate::node::Config {
            name: "check-test".into(),
            identity: self.identity_path.clone(),
            control_socket: self.dir.join("control.sock"),
            listen: self.addr,
            relay: true,
            contacts: contacts.iter().map(|(key, _)| *key).collect(),
            routes: contacts
                .iter()
                .filter(|(key, _)| routed.is_none_or(|ids| ids.contains(&key.node_id())))
                .map(|(key, addr)| crate::node::Route {
                    destination: key.node_id(),
                    via: *addr,
                    expected_peer: None,
                })
                .collect(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: true,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let events = self.events.clone();
        self.node = Some(
            crate::node::Node::start_inner_with(
                config,
                Arc::new(move |value| events.lock().unwrap().push(value)),
                app_access,
                false,
                true,
                seed.map(|s| Identity::from_seed(s).unwrap().public_key()),
                self.device.clone(),
            )
            .await
            .unwrap(),
        );
    }

    async fn stop(&mut self) {
        self.node.take().unwrap().shutdown().await.unwrap();
    }
    fn node(&self) -> &crate::node::Node {
        self.node.as_ref().unwrap()
    }

    fn state(&self) -> &Arc<State> {
        &self.node().state
    }

    fn events_named(&self, name: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == name)
            .cloned()
            .collect()
    }

    async fn set_on(&self, on: bool) {
        let result = self
            .node()
            .check_set(
                on,
                0,
                Some("test phone".into()),
                Some("17".into()),
                Some("0.3.15".into()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(result["on"], json!(on), "{result}");
    }

    async fn pass(&self) {
        self.state().check_pass().await;
    }

    fn taking(&self, peer: NodeId) -> bool {
        let status = self.node().check_status();
        status["taking_part"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row == &json!(peer)))
    }

    fn check_inbox_len(&self) -> usize {
        let channel = check_channel();
        self.state()
            .inbox
            .lock()
            .unwrap()
            .entries(Scope::Owner(Some(&channel)))
            .len()
    }

    fn sent_count_to(&self, peer: NodeId) -> usize {
        self.state()
            .check
            .sent_counts
            .lock()
            .unwrap()
            .get(&peer)
            .copied()
            .unwrap_or(0)
    }

    fn outbox_check_entries(&self) -> Vec<Value> {
        self.state().outbox.lock().unwrap().list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["channel"] == json!(CHECK_CHANNEL))
            .cloned()
            .collect()
    }

    fn set_now_today(&self, secs: u64) {
        let now = crate::outbox::now_ms().unwrap();
        let day = day_string(now, 0);
        self.state().check.set_now(local_ms(&day, secs, 0).unwrap());
    }

    fn set_now_days(&self, days: i64, secs: u64) {
        let now = crate::outbox::now_ms().unwrap();
        let ms = local_days(now, 0) + days;
        let (y, m, d) = civil_from_days(ms);
        let day = format!("{y:04}-{m:02}-{d:02}");
        self.state().check.set_now(local_ms(&day, secs, 0).unwrap());
    }
}

async fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(60), async {
        while !condition() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn wait_passing(what: &str, nodes: &[&TestNode], mut condition: impl FnMut() -> bool) {
    timeout(Duration::from_secs(60), async {
        loop {
            for node in nodes {
                node.pass().await;
            }
            if condition() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Two started nodes that pin each other over a manual route.
async fn pair_nodes() -> (TestNode, TestNode) {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    b.start(&[(a.key, a.addr)]).await;
    a.start(&[(b.key, b.addr)]).await;
    (a, b)
}

/// Pause the node's outbox worker (as the mailbox test does), returning the release handle.
async fn pause_outbox_worker(node: &TestNode) -> Arc<Notify> {
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *node.state().outbox_worker_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
    node.state().outbox_wake.notify_one();
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .expect("worker paused");
    release
}

/// Drain pending reports (opening each) until one contains a sent row with `seq`.
async fn find_report_with_sent_seq(node: &TestNode, seq: u64) -> Value {
    use base64::Engine as _;
    for _ in 0..60 {
        node.pass().await;
        let next = node.node().check_next_upload().await;
        if next["action"] == "put" {
            let id = next["id"].as_str().unwrap().to_owned();
            let sealed = base64::engine::general_purpose::STANDARD
                .decode(next["bytes_base64"].as_str().unwrap())
                .unwrap();
            let opened = Identity::from_seed(OWNER_SEED)
                .unwrap()
                .open_anonymous(&sealed)
                .unwrap();
            let report: Value = serde_json::from_slice(&opened).unwrap();
            node.node().check_uploaded(Some(id), false, true).unwrap();
            if report["sent"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["seq"] == seq))
            {
                return report;
            }
        }
        sleep(Duration::from_millis(30)).await;
    }
    panic!("no pending report contains sent seq {seq}");
}

/// Expire outbox entries at the node's (possibly fake) check clock, as time passing would.
async fn expire_outbox_at(node: &TestNode) {
    // Wait for a running pass: it may have read the test's clock before the test moved it.
    let _pass = node.state().check.pass_lock.lock().await;
    let now = node.state().check.now();
    let mut outbox = node.state().outbox.lock().unwrap();
    outbox.ready(now).unwrap();
    outbox.sweep_app_entries(now).unwrap();
}

async fn form_pair(a: &TestNode, b: &TestNode) {
    a.set_on(true).await;
    b.set_on(true).await;
    // Taking part, with every `on` settled delivered: tests then jump the fake clock
    // by hours, past the 2-hour `on` lifetime, and must not depend on one still flying.
    wait_passing("both sides taking part", &[a, b], || {
        a.taking(b.id)
            && b.taking(a.id)
            && [a, b].iter().all(|node| {
                node.state()
                    .check
                    .inner
                    .lock()
                    .unwrap()
                    .stored
                    .pairs
                    .values()
                    .all(|pair| pair.pending_on.is_none())
            })
    })
    .await;
}

#[test]
fn local_time_helpers_round_trip() {
    assert_eq!(offset_string(19_800), "+05:30");
    assert_eq!(offset_string(-14_400), "-04:00");
    assert_eq!(offset_string(0), "+00:00");
    let ms = local_ms("2026-12-30", 3600, 19_800).unwrap();
    assert_eq!(day_string(ms, 19_800), "2026-12-30");
    assert_eq!(secs_of_day(ms, 19_800), 3600);
    let peer: NodeId = "ab".repeat(32).parse().unwrap();
    for (window, &(start, end)) in WINDOWS.iter().enumerate() {
        let planned = planned_secs(&peer, "2026-12-30", window);
        assert!((start..end).contains(&planned), "{planned}");
        // Deterministic across calls.
        assert_eq!(planned, planned_secs(&peer, "2026-12-30", window));
    }
    assert!(valid_tester("7F3K92QD"));
    assert!(!valid_tester("7F3K-92QD"));
    assert!(!valid_tester("0O1I92QD"));
    assert_eq!(tester_display("7F3K92QD"), "7F3K-92QD");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_lifecycle_is_receipted_hidden_and_leaves_no_trace() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    // A probe in the morning window (planned before 12:00 local).
    a.set_now_today(43_000);
    b.set_now_today(43_000);
    a.pass().await;
    wait_passing("the probe to arrive and be receipted", &[&a, &b], || {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .sent
            .iter()
            .any(|row| row.result.as_deref() == Some("delivered"))
    })
    .await;
    // Wait for any concurrent in-flight probe from B to finish its receipt + forget on A.
    wait_passing("in-flight check rows to be forgotten", &[&a, &b], || {
        a.check_inbox_len() == 0 && b.check_inbox_len() == 0
    })
    .await;
    // Nothing showed anywhere: no chat event, no inbox row, on either phone.
    for node in [&a, &b] {
        assert!(node.events_named("app_text_received").is_empty());
        assert!(node.events_named("text_received").is_empty());
        assert_eq!(node.check_inbox_len(), 0);
        let inbox = node.state().inbox.lock().unwrap().list(None);
        assert_eq!(inbox["entries"], json!([]));
    }
    // The receiver recorded the arrival; the sender recorded over a local way (a route set by
    // hand here), never internet.
    {
        let inner = b.state().check.inner.lock().unwrap();
        assert_eq!(inner.stored.got.len(), 1, "{:?}", inner.stored.got.len());
        assert_eq!(inner.stored.got[0].from, a.id);
    }
    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner
            .stored
            .sent
            .iter()
            .find(|row| row.result.as_deref() == Some("delivered"))
            .unwrap();
        assert_eq!(row.over.as_deref(), Some("other"));
        assert!(row.left_ms.is_some());
        assert!(row.receipt_ms.is_some());
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pair_needs_both_on_and_answers_never_loop() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    // A alone on: its `on` reaches B, is consumed, and is never answered.
    a.set_on(true).await;
    a.pass().await;
    wait_passing("A's on to be delivered", &[&a, &b], || {
        a.sent_count_to(b.id) >= 1
            && a.state()
                .check
                .inner
                .lock()
                .unwrap()
                .stored
                .pairs
                .get(&b.id)
                .is_some_and(|p| p.we_on && p.pending_on.is_none())
    })
    .await;
    b.pass().await;
    assert_eq!(b.sent_count_to(a.id), 0, "an off phone never answers");
    assert!(!a.taking(b.id) && !b.taking(a.id));
    // B turns on: B sends `on`, A answers it once, B never answers the answer.
    b.set_on(true).await;
    wait_passing("the pair to take part", &[&a, &b], || {
        a.taking(b.id) && b.taking(a.id)
    })
    .await;
    // Settle: extra passes add no `on` traffic in either direction.
    let (a_before, b_before) = (a.sent_count_to(b.id), b.sent_count_to(a.id));
    for _ in 0..5 {
        a.pass().await;
        b.pass().await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(a.sent_count_to(b.id), a_before);
    assert_eq!(b.sent_count_to(a.id), b_before);
    // Exactly: A sent its first `on` plus one answer; B sent one `on`.
    assert_eq!(a_before, 2, "{a_before}");
    assert_eq!(b_before, 1, "{b_before}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_stops_the_pair_and_a_probe_to_an_off_phone_is_answered_once_a_day() {
    let (mut a, mut b) = pair_nodes().await;
    form_pair(&a, &b).await;
    // A turns off with deletion not requested: B is told and the pair stops there too.
    a.node()
        .check_set(false, 0, None, None, None, false)
        .await
        .unwrap();
    wait_passing("B to learn of the off", &[&a, &b], || !b.taking(a.id)).await;
    assert!(!a.node().check_status()["on"].as_bool().unwrap());
    // A probe reaches the off phone anyway (queued by hand): discarded, answered `off` once.
    let b_tester = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = a.sent_count_to(b.id);
    b.state()
        .check_queue(
            a.id,
            wire_text("probe", &b_tester, false, Some(99), Some(43_000)),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    wait_passing("the off answer to arrive", &[&a, &b], || {
        a.sent_count_to(b.id) > before || {
            let inner = a.state().check.inner.lock().unwrap();
            inner.stored.off_replies.contains_key(&b.id) && inner.stored.off_sends.is_empty()
        }
    })
    .await;
    let after_first = a.sent_count_to(b.id);
    // A second probe the same day gets no second answer.
    let second = b
        .state()
        .check_queue(
            a.id,
            wire_text("probe", &b_tester, false, Some(100), Some(43_000)),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    wait_passing("the second probe to reach A", &[&a, &b], || {
        a.state().check_was_received(b.id, second)
    })
    .await;
    a.pass().await;
    sleep(Duration::from_millis(150)).await;
    a.pass().await;
    assert_eq!(
        a.sent_count_to(b.id),
        after_first,
        "off answered twice in a day"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_touched_phone_consumes_check_messages_without_a_trace() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_on(true).await;
    a.pass().await;
    wait_passing(
        "A's on to be delivered to the untouched phone",
        &[&a, &b],
        || {
            a.sent_count_to(b.id) >= 1
                && a.state()
                    .check
                    .inner
                    .lock()
                    .unwrap()
                    .stored
                    .pairs
                    .get(&b.id)
                    .is_some_and(|p| p.we_on && p.pending_on.is_none())
        },
    )
    .await;
    b.pass().await;
    assert_eq!(b.check_inbox_len(), 0);
    let list = b.state().inbox.lock().unwrap().list(None);
    assert_eq!(list["entries"], json!([]));
    let shares = b.state().inbox.lock().unwrap().shares();
    assert!(
        shares.iter().all(|s| s["channel"] != json!(CHECK_CHANNEL)),
        "{shares:?}"
    );
    assert!(b.events_named("app_text_received").is_empty());
    assert!(b.events_named("text_received").is_empty());
    let status = b.node().check_status();
    assert_eq!(status["on"], json!(false));
    assert_eq!(status["tester"], Value::Null);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_between_save_and_forget_is_cleaned_at_start() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_on(true).await;
    b.set_on(true).await;
    b.stop().await;
    // A check message lands in B's saved inbox and B dies before consuming it.
    let b_identity = storage::load_identity(&b.identity_path).unwrap();
    let a_identity = storage::load_identity(&a.identity_path).unwrap();
    let packet = a_identity
        .seal(
            b.key,
            Payload::AppText {
                sent_at_ms: 0,
                channel: check_channel(),
                text: wire_text("on", "ABCDEFGH", false, None, None),
            },
        )
        .unwrap();
    let control = b.dir.join("control.sock");
    {
        let mut inbox = Inbox::open(Inbox::path_for(&control).unwrap(), &b_identity).unwrap();
        let now = crate::outbox::now_ms().unwrap();
        inbox
            .accept_flagged(&b_identity, a.key, &packet, now, false)
            .unwrap();
    }
    // B starts again: the leftover is handled and forgotten, never shown.
    b.start(&[(a.key, a.addr)]).await;
    assert_eq!(b.check_inbox_len(), 0);
    assert!(b.events_named("app_text_received").is_empty());
    assert!(b.events_named("text_received").is_empty());
    {
        let inner = b.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&a.id).expect("pair from cleanup");
        assert!(pair.peer_on, "startup cleanup handled the leftover on");
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reserved_channel_is_refused_on_owner_paths() {
    let (mut a, mut b) = pair_nodes().await;
    let check = check_channel();
    let node = a.node();
    for request in [
        Request::Send {
            reply: None,
            to: b.id,
            message: "x".into(),
            timeout_ms: 100,
            channel: Some(check.clone()),
        },
        Request::Queue {
            reply: None,
            to: b.id,
            message: "x".into(),
            ttl_ms: 60_000,
            channel: Some(check.clone()),
        },
        Request::Inbox {
            channel: Some(check.clone()),
        },
        Request::InboxForgetApp {
            channel: check.clone(),
        },
        Request::OutboxCancelApp {
            channel: check.clone(),
        },
        Request::GroupCreate {
            name: "g".into(),
            channel: check.clone(),
        },
    ] {
        let reply = node.request(request).await;
        assert!(!reply.ok, "reserved channel accepted: {:?}", reply.error);
    }
    // A real check entry exists (A on); reading, cancelling or forgetting it by id is refused.
    a.set_on(true).await;
    a.pass().await;
    wait_for("A's on to be queued", || {
        !a.outbox_check_entries().is_empty()
    })
    .await;
    let entry = a.outbox_check_entries()[0].clone();
    let id: Uuid = entry["message_id"].as_str().unwrap().parse().unwrap();
    for request in [
        Request::InboxRead {
            message_id: id,
            source: Some(a.id),
            channel: Some(check.clone()),
        },
        Request::InboxForget {
            message_id: id,
            source: Some(a.id),
            channel: Some(check.clone()),
        },
        Request::Cancel { message_id: id },
        Request::Forget { message_id: id },
    ] {
        let reply = node.request(request).await;
        assert!(!reply.ok, "reserved channel accepted: {:?}", reply.error);
    }
    // The guard is specific: an ordinary app channel still works.
    let ordinary: AppChannel = "org.example.chat".parse().unwrap();
    let reply = node
        .request(Request::Queue {
            reply: None,
            to: b.id,
            message: "hello".into(),
            ttl_ms: 60_000,
            channel: Some(ordinary),
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn damaged_state_file_switches_the_feature_off_and_the_node_still_works() {
    let (mut a, mut b) = pair_nodes().await;
    form_pair(&a, &b).await;
    a.stop().await;
    let file = a.dir.join("control.sock.check").join("state.json");
    std::fs::write(&file, b"not the sealed state").unwrap();
    a.start(&[(b.key, b.addr)]).await;
    let status = a.node().check_status();
    assert_eq!(status["available"], json!(false));
    assert_eq!(status["on"], json!(false));
    assert_eq!(status["damaged"], json!(true));
    // Chats still work.
    let sent = a
        .node()
        .request(Request::Send {
            reply: None,
            to: b.id,
            message: "still here".into(),
            timeout_ms: 3000,
            channel: None,
        })
        .await;
    assert!(sent.ok, "{:?}", sent.error);
    wait_for("B to receive the chat text", || {
        !b.events_named("text_received").is_empty()
    })
    .await;
    a.stop().await;
    b.stop().await;
}

#[test]
fn outbox_caps_keep_forty_places_for_the_person() {
    let dir = PathBuf::from(format!("/tmp/pw-check-outbox-{}", Uuid::new_v4().simple()));
    storage::private_directory(&dir).unwrap();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let path = dir.join("outbox.json");
    let now = crate::outbox::now_ms().unwrap();
    let mut outbox = Outbox::open(path.clone(), owner.id(), now).unwrap();
    let packet = |text: &str, channel: Option<AppChannel>| {
        owner
            .seal(peer.public_key(), Payload::text(text.into(), channel, 0))
            .unwrap()
    };
    // Sixteen check rows fill the channel's own cap (16 for this channel, 8 for
    // others); a seventeenth is refused.
    for _ in 0..16 {
        outbox
            .enqueue_app(
                packet("p", Some(check_channel())),
                check_channel(),
                60_000,
                now,
            )
            .unwrap();
    }
    assert!(
        outbox
            .enqueue_app(
                packet("p", Some(check_channel())),
                check_channel(),
                60_000,
                now
            )
            .is_err()
    );
    // Eight more rows of another app fill the all-apps cap of 24.
    for name in ["org.example.a"] {
        let channel: AppChannel = name.parse().unwrap();
        for _ in 0..8 {
            outbox
                .enqueue_app(
                    packet("p", Some(channel.clone())),
                    channel.clone(),
                    60_000,
                    now,
                )
                .unwrap();
        }
    }
    // The person's own texts still get the remaining forty places.
    for _ in 0..40 {
        outbox.enqueue(packet("mine", None), 60_000, now).unwrap();
    }
    assert_eq!(
        outbox.list()["entries"].as_array().unwrap().len(),
        64,
        "the outbox holds 24 app rows and 40 of the person's"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probes_never_count_toward_the_sixteen_waiting_texts() {
    let (mut a, mut b) = pair_nodes().await;
    b.stop().await;
    // Sixteen of A's own texts wait for the absent B; the seventeenth is refused.
    for _ in 0..16 {
        let reply = a
            .node()
            .request(Request::Queue {
                reply: None,
                to: b.id,
                message: "waiting".into(),
                ttl_ms: 600_000,
                channel: None,
            })
            .await;
        assert!(reply.ok, "{:?}", reply.error);
    }
    let refused = a
        .node()
        .request(Request::Queue {
            reply: None,
            to: b.id,
            message: "one too many".into(),
            ttl_ms: 600_000,
            channel: None,
        })
        .await;
    assert!(!refused.ok);
    // Probes (and `on`) still queue: they never count toward the sixteen.
    a.set_on(true).await;
    a.pass().await;
    assert!(
        !a.outbox_check_entries().is_empty(),
        "check rows were blocked by the waiting-texts cap"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_rows_are_never_dropped_off_at_a_mailbox() {
    let mut a = TestNode::new("A");
    let b = TestNode::new("B");
    // A pins B but has no route to it; a mailbox target is set for B.
    a.start(&[(b.key, b.addr)]).await;
    // B is not started: nothing can be delivered directly.
    let relay = crate::MailboxRelay {
        address: Some(b.addr),
        public_key: Identity::generate().unwrap().public_key(),
    };
    let set = a
        .node()
        .request(Request::MailboxDropSet {
            contact: b.id,
            relay,
            label: Uuid::new_v4(),
        })
        .await;
    assert!(set.ok, "{:?}", set.error);
    // Pause the outbox worker so the entries stay exactly as queued.
    let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *a.state().outbox_worker_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
    a.state().outbox_wake.notify_one();
    timeout(Duration::from_secs(10), arrived.notified())
        .await
        .expect("worker paused");
    let own = a
        .node()
        .request(Request::Queue {
            reply: None,
            to: b.id,
            message: "own".into(),
            ttl_ms: 600_000,
            channel: None,
        })
        .await;
    assert!(own.ok, "{:?}", own.error);
    let check_id = a
        .state()
        .check_queue(
            b.id,
            wire_text("probe", "ABCDEFGH", false, Some(1), Some(100)),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    let own_id: Uuid = own.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let rows: Vec<crate::outbox::Entry> = a
        .state()
        .outbox
        .lock()
        .unwrap()
        .internet_rows()
        .cloned()
        .collect();
    for _ in 0..8 {
        a.state()
            .outbox
            .lock()
            .unwrap()
            .attempt(
                own_id,
                crate::outbox::now_ms().unwrap(),
                Some(crate::outbox::Failure::ConnectFailed),
            )
            .unwrap();
    }
    let own_entry = rows.iter().find(|e| e.message_id() == own_id).unwrap();
    let check_entry = rows.iter().find(|e| e.message_id() == check_id).unwrap();
    let now = crate::outbox::now_ms().unwrap();
    assert!(
        a.state().try_drop_off(own_entry, now),
        "the owner's text should be droppable (the guard must be specific)"
    );
    assert!(
        !a.state().try_drop_off(check_entry, now),
        "a check row was dropped off at a mailbox"
    );
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_is_sealed_correct_and_a_retry_sends_identical_bytes() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    a.set_now_today(43_000);
    b.set_now_today(43_000);
    a.pass().await;
    wait_passing("the probe to be delivered and finalised", &[&a, &b], || {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .sent
            .iter()
            .any(|row| row.result.as_deref() == Some("delivered"))
            && !inner.stored.got.is_empty()
    })
    .await;
    // Restart A while on, so the startup phone row exists for the coming report. (The fake
    // clock is per-node memory, so set it again after the restart.)
    a.stop().await;
    a.start(&[(b.key, b.addr)]).await;
    a.set_now_today(43_000);
    b.set_now_today(43_000);
    // The next local day: the pass builds that day's report. An earlier day's empty report
    // may be waiting first; drain it (as the host would) until tomorrow's is offered.
    a.set_now_days(1, 34_000);
    b.set_now_days(1, 34_000);
    a.pass().await;
    let mut next = a.node().check_next_upload().await;
    for _ in 0..50 {
        if next["action"] == "put"
            && next["id"]
                .as_str()
                .is_some_and(|id| !id.starts_with(&day_string(crate::outbox::now_ms().unwrap(), 0)))
        {
            break;
        }
        if next["action"] == "put" {
            a.node()
                .check_uploaded(Some(next["id"].as_str().unwrap().to_owned()), false, true)
                .unwrap();
        }
        sleep(Duration::from_millis(50)).await;
        a.pass().await;
        next = a.node().check_next_upload().await;
    }
    assert_eq!(next["action"], json!("put"), "{next}");
    let upload_key = next["upload_key"].as_str().unwrap().to_owned();
    assert_eq!(upload_key.len(), 64);
    let id = next["id"].as_str().unwrap().to_owned();
    assert!(id.ends_with("-0"), "{id}");
    assert_eq!(id.len(), 12, "{id}");
    use base64::Engine as _;
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(next["bytes_base64"].as_str().unwrap())
        .unwrap();
    assert!(
        sealed.len() < 64 * 1024,
        "sealed report too large: {}",
        sealed.len()
    );
    let opened = Identity::from_seed(OWNER_SEED)
        .unwrap()
        .open_anonymous(&sealed)
        .unwrap();
    let report: Value = serde_json::from_slice(&opened).unwrap();
    assert_eq!(report["id"], json!(id));
    assert_eq!(report["tester"], a.node().check_status()["tester"]);
    // A new field needs a new text first: see `every_sent_field_has_been_named`.
    assert_eq!(
        sorted_keys(&report),
        [
            "android",
            "app",
            "day",
            "got",
            "id",
            "phone",
            "phone_events",
            "sent",
            "tester",
            "utc_offset",
            "v",
        ]
    );
    let sent = report["sent"].as_array().unwrap();
    assert_eq!(sent.len(), 1, "{report}");
    assert_eq!(sent[0]["result"], json!("delivered"));
    assert_eq!(sent[0]["over"], json!("other"));
    assert!(sent[0]["day"].as_str().unwrap().len() == 10, "{report}");
    assert!(sent[0].get("failure").is_none(), "{report}");
    assert!(sent[0]["left"].is_number() && sent[0]["receipt"].is_number());
    let got = report["got"].as_array().unwrap();
    assert_eq!(got.len(), 1, "{report}");
    assert_eq!(got[0]["from"], sent[0]["to"]);
    assert!(got[0]["day"].as_str().unwrap().len() == 10, "{report}");
    let phone = report["phone_events"].as_array().unwrap();
    assert!(
        phone.iter().all(|e| e["day"].as_str().unwrap().len() == 10),
        "{report}"
    );
    assert!(
        phone
            .iter()
            .any(|e| e["event"] == "app_started" && e["day"].as_str().unwrap().len() == 10),
        "{report}"
    );
    // Nothing identifying is in the report.
    let text = String::from_utf8(opened.to_vec()).unwrap();
    for forbidden in [
        a.id.to_string(),
        b.id.to_string(),
        upload_key,
        "pppp".to_owned(),
        a.key.node_id().to_string(),
    ] {
        assert!(!text.contains(&forbidden), "report leaks {forbidden}");
    }
    // A failed upload keeps the same bytes under the same id; success clears it.
    a.node()
        .check_uploaded(Some(id.clone()), false, false)
        .unwrap();
    let retry = a.node().check_next_upload().await;
    assert_eq!(retry["action"], json!("put"));
    assert_eq!(retry["id"], json!(id));
    assert_eq!(retry["bytes_base64"], next["bytes_base64"]);
    a.node().check_uploaded(Some(id), false, true).unwrap();
    let after = a.node().check_next_upload().await;
    assert_eq!(after["action"], json!("none"), "{after}");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outstanding_deletion_survives_switching_back_on() {
    let (mut a, mut b) = pair_nodes().await;
    form_pair(&a, &b).await;
    let first_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    a.node()
        .check_set(false, 0, None, None, None, true)
        .await
        .unwrap();
    let next = a.node().check_next_upload().await;
    assert_eq!(next["action"], json!("delete"), "{next}");
    assert_eq!(next["tester"], json!(first_tester));
    assert_eq!(next["path"], json!(format!("/v1/{first_tester}")));
    assert_eq!(next["upload_key"].as_str().unwrap().len(), 64);
    // On again meanwhile: a new number and key, but the deletion is not lost.
    a.set_on(true).await;
    let second_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(second_tester, first_tester);
    let next = a.node().check_next_upload().await;
    assert_eq!(next["action"], json!("delete"), "{next}");
    assert_eq!(next["tester"], json!(first_tester));
    a.node().check_uploaded(None, true, true).unwrap();
    let next = a.node().check_next_upload().await;
    assert_ne!(next["action"], json!("delete"), "{next}");
    if next["action"] == "put" {
        assert_eq!(next["tester"], json!(second_tester));
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missed_windows_send_one_probe_not_a_burst() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    // 21:30 local: every window of the day is in the past.
    a.set_now_today(77_400);
    b.set_now_today(77_400);
    a.pass().await;
    let sent_rows = |node: &TestNode| {
        node.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .filter(|row| row.peer == b.id)
            .count()
    };
    let after_catchup = sent_rows(&a);
    assert_eq!(after_catchup, 1, "catching up sent a burst");
    a.pass().await;
    b.pass().await;
    a.pass().await;
    assert_eq!(
        sent_rows(&a),
        after_catchup,
        "a later pass sent more probes"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_sends_are_paced_and_an_expired_on_retries_after_two_hours() {
    let mut a = TestNode::new("A");
    let peers: Vec<TestNode> = (0..6).map(|i| TestNode::new(&format!("P{i}"))).collect();
    let refs: Vec<(PublicKey, std::net::SocketAddr)> =
        peers.iter().map(|p| (p.key, p.addr)).collect();
    a.start(&refs).await;
    // Keep the outbox still: entries age only through expire_outbox_at below.
    let release = pause_outbox_worker(&a).await;
    a.set_on(true).await;
    wait_passing("the first ons to queue", &[&a], || {
        !a.outbox_check_entries().is_empty()
    })
    .await;
    // Waiting first `on`s stay under their own cap (answers and probes have theirs).
    let queued = a.outbox_check_entries().len();
    assert!(
        queued <= MAX_WAITING_FIRST_ON,
        "waiting first ons: {queued}"
    );
    // ...and one pass queues only a few new `on`s.
    a.pass().await;
    let delta = a.outbox_check_entries().len() - queued;
    assert!(delta <= MAX_SENDS_PER_PASS, "one pass queued {delta} ons");
    // The first queued peer's `on` expires unreceived (nowhere to go): no retry until
    // two hours after the expiry...
    let target: NodeId = a.outbox_check_entries()[0]["recipient"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let count_before = a.sent_count_to(target);
    assert_eq!(count_before, 1);
    a.set_now_days(1, 86_399);
    expire_outbox_at(&a).await;
    a.pass().await;
    assert_eq!(
        a.sent_count_to(target),
        1,
        "retried an expired on before two hours"
    );
    a.pass().await;
    assert_eq!(
        a.sent_count_to(target),
        1,
        "retried an expired on before two hours"
    );
    // ...but two hours after the expiry (next morning), it is retried once.
    a.set_now_days(2, 43_200);
    expire_outbox_at(&a).await;
    wait_passing("the retry to queue", &[&a], || a.sent_count_to(target) >= 2).await;
    // The per-day attempts cap: with today's attempts used up, no more first `on`s go
    // to that contact today; clearing the count lets the next pass try again.
    a.set_now_days(2, 86_399);
    expire_outbox_at(&a).await;
    a.pass().await;
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let today = day_string(a.state().check.now(), 0);
        let pair = inner.stored.pairs.get_mut(&target).unwrap();
        pair.on_attempt_day.clone_from(&today);
        pair.on_attempts_today = MAX_ON_ATTEMPTS_PER_DAY;
        pair.on_next_try_ms = None;
        pair.need_on = true;
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    a.pass().await;
    assert_eq!(
        a.sent_count_to(target),
        2,
        "sent past the per-day attempts cap"
    );
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&target).unwrap();
        pair.on_attempts_today = 0;
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    wait_passing("the retry after the cap clears", &[&a], || {
        a.sent_count_to(target) >= 3
    })
    .await;
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn contact_added_later_is_told_on() {
    let (mut a, mut b) = pair_nodes().await;
    let (mut c, _) = (TestNode::new("C"), ());
    // C runs and pins A, but A does not pin C yet when both turn on.
    c.start(&[(a.key, a.addr)]).await;
    c.set_on(true).await;
    form_pair(&a, &b).await;
    assert!(!a.taking(c.id));
    let added = a
        .node()
        .request(Request::AddContact { public_key: c.key })
        .await;
    assert!(added.ok, "{:?}", added.error);
    let routed = a
        .node()
        .request(Request::Route {
            to: c.id,
            via: c.addr,
            expected_peer: None,
        })
        .await;
    assert!(routed.ok, "{:?}", routed.error);
    wait_passing("the late contact to take part", &[&a, &c], || {
        a.taking(c.id) && c.taking(a.id)
    })
    .await;
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[test]
fn keygen_refuses_overwrite_and_open_round_trips() {
    let dir = PathBuf::from(format!("/tmp/pw-check-key-{}", Uuid::new_v4().simple()));
    storage::private_directory(&dir).unwrap();
    let key_path = dir.join("owner.key");
    let public_hex = check_keygen(&key_path).unwrap();
    assert_eq!(public_hex.len(), 128);
    assert!(public_hex.bytes().all(|b| b.is_ascii_hexdigit()));
    let mode = std::fs::metadata(&key_path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "key file mode {mode:o}");
    assert!(check_keygen(&key_path).is_err(), "keygen overwrote a key");
    // Seal a report to that public key and open it back.
    let public: PublicKey = public_hex.parse().unwrap();
    let sealed = seal_anonymous(public, br#"{"v":1}"#).unwrap();
    let sealed_path = dir.join("report.bin");
    std::fs::write(&sealed_path, &sealed).unwrap();
    assert_eq!(
        check_open_report(&key_path, &sealed_path).unwrap(),
        r#"{"v":1}"#
    );
    // A different key cannot open it.
    let other_path = dir.join("other.key");
    check_keygen(&other_path).unwrap();
    assert!(check_open_report(&other_path, &sealed_path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_an_owner_key_the_feature_is_unavailable() {
    let mut a = TestNode::new("A");
    a.start_seeded(&[], None).await;
    // A build without a key, whatever this one has built in.
    *a.state().check.owner_public.lock().unwrap() = None;
    let status = a.node().check_status();
    assert_eq!(status["available"], json!(false));
    assert_eq!(status["on"], json!(false));
    let turned = a.node().check_set(true, 0, None, None, None, false).await;
    assert!(turned.is_err(), "switching on without a key succeeded");
    assert_eq!(a.node().check_status()["on"], json!(false));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switching_on_again_mints_a_new_tester_number() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_on(true).await;
    let first = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    a.node()
        .check_set(false, 0, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(a.node().check_status()["tester"], Value::Null);
    a.set_on(true).await;
    let second = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    assert!(valid_tester(&second));
    a.stop().await;
    b.stop().await;
}

#[test]
fn over_is_recorded_from_the_way_a_check_row_left() {
    use pathweft_core::discovery::LinkKind;
    assert_eq!(over_name(crate::outbox::Over::Bluetooth), "bluetooth");
    assert_eq!(over_name(crate::outbox::Over::Lan), "lan");
    assert_eq!(over_name(crate::outbox::Over::Fixed), "other");
    let dir = PathBuf::from(format!("/tmp/pw-check-over-{}", Uuid::new_v4().simple()));
    storage::private_directory(&dir).unwrap();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let now = crate::outbox::now_ms().unwrap();
    let mut outbox = Outbox::open(dir.join("outbox.json"), owner.id(), now).unwrap();
    let packet = owner
        .seal(
            peer.public_key(),
            Payload::AppText {
                sent_at_ms: 0,
                channel: check_channel(),
                text: "p".into(),
            },
        )
        .unwrap();
    let id = outbox
        .enqueue_app(packet, check_channel(), 60_000, now)
        .unwrap()
        .0["message_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    outbox.attempt(id, now, None).unwrap();
    outbox
        .begin_transmission_over(
            id,
            now,
            Some(crate::outbox::Left::found(now, LinkKind::Ble, None)),
        )
        .unwrap();
    let infos = outbox.check_entry_infos();
    let info = infos.get(&id).unwrap();
    assert_eq!(
        info.left.map(|left| over_name(left.over)),
        Some("bluetooth")
    );
    // The chat still does not list it: check rows are not own texts.
    assert!(outbox.personal_index().unwrap().count() == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reserved_channel_is_refused_on_the_desktop_app_socket() {
    use crate::apps::AppRequest;
    use tokio::net::UnixStream;
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    b.start(&[(a.key, a.addr)]).await;
    a.start_full(&[(b.key, b.addr)], Some(OWNER_SEED), true)
        .await;
    let app_socket = a.dir.join("control.sock.app");
    async fn exchange(sock: &Path, req: &AppRequest) -> crate::Response {
        let mut stream = UnixStream::connect(sock).await.unwrap();
        crate::wire::write(&mut stream, req).await.unwrap();
        crate::wire::read::<crate::Response, _>(&mut stream)
            .await
            .unwrap()
    }
    // Requesting the reserved channel is refused; an ordinary channel is not.
    let refused = exchange(
        &app_socket,
        &AppRequest::RequestAccess {
            channel: check_channel(),
        },
    )
    .await;
    assert!(!refused.ok, "{:?}", refused.error);
    let ordinary: AppChannel = "org.example.chat".parse().unwrap();
    let mut granted = exchange(
        &app_socket,
        &AppRequest::RequestAccess {
            channel: ordinary.clone(),
        },
    )
    .await;
    assert!(granted.ok, "{:?}", granted.error);
    // Even a forged approved grant for the reserved channel (written straight into the
    // registry, as a pre-feature approval could have been) is refused at authentication.
    let forged_pass = {
        let apps = a.state().apps().unwrap().clone();
        let mut registry = apps.lock().unwrap();
        let mut requested = registry.request(check_channel()).unwrap();
        let request_id: Uuid = serde_json::from_value(requested["request_id"].take()).unwrap();
        registry.approve(request_id, vec![b.id]).unwrap();
        serde_json::from_value::<crate::AppPass>(granted.result.as_mut().unwrap()["pass"].take())
            .unwrap()
    };
    let forged = exchange(
        &app_socket,
        &AppRequest::Queue {
            pass: forged_pass,
            to: b.id,
            message: "sneak".into(),
            lifetime_ms: None,
            hops: None,
        },
    )
    .await;
    assert!(!forged.ok, "a forged reserved-channel pass was honoured");
    a.stop().await;
    b.stop().await;
}

/// Fixed format: a probe planned at 23:50 and received after midnight carries its planned
/// day, and its receipt time passes 86400 instead of wrapping.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_times_pass_midnight_for_a_late_probe() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let now = crate::outbox::now_ms().unwrap();
    let day = day_string(now, 0);
    let queued = local_ms(&day, 85_800, 0).unwrap();
    let receipt = queued + 3_600_000;
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.sent.push(SentRow {
            peer: b.id,
            to_tester: "ABCDEFGH".into(),
            seq: 41,
            planned: 85_800,
            queued_ms: queued,
            day: day.clone(),
            message_id: Uuid::new_v4(),
            left_ms: Some(queued + 60_000),
            over: Some("other".into()),
            internet_ms: None,
            receipt_ms: Some(receipt),
            tries: 2,
            last_error: Some("connect_failed".into()),
            result: Some("delivered".into()),
            reported: false,
            by: None,
        });
        inner.stored.got.push(GotRow {
            from: b.id,
            from_tester: "ABCDEFGH".into(),
            seq: 9,
            at_ms: queued + 120_000,
            day: day.clone(),
            reported: false,
        });
    }
    a.set_now_days(1, 7200);
    let (ty, tm, td) = civil_from_days(local_days(now, 0) + 1);
    let tomorrow = format!("{ty:04}-{tm:02}-{td:02}");
    let report = find_report_with_sent_seq(&a, 41).await;
    let sent = report["sent"].as_array().unwrap();
    let row = sent
        .iter()
        .find(|r| r["seq"] == 41)
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(row["day"], json!(day));
    assert_eq!(row["planned"], json!(85_800));
    assert_eq!(row["queued"], json!(85_800));
    assert_eq!(row["left"], json!(85_860));
    assert_eq!(
        row["receipt"],
        json!(89_400),
        "receipt past midnight: {row}"
    );
    assert_eq!(row["failure"], json!("connect_failed"));
    let got = report["got"].as_array().unwrap();
    let grow = got
        .iter()
        .find(|r| r["seq"] == 9)
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(grow["day"], json!(day));
    assert_eq!(grow["at"], json!(85_920));
    assert!(
        report["day"] == json!(tomorrow) || report["day"] == json!(day),
        "{report}"
    );
    assert_eq!(
        report["id"],
        json!(format!("{}-0", report["day"].as_str().unwrap()))
    );
    a.stop().await;
    b.stop().await;
}

/// Fixed format: when the UTC offset changes between queueing and receipt, the recorded
/// delay stays exact (both times are measured from the same day's midnight).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_delays_survive_a_utc_offset_change() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    a.node()
        .check_set(true, 19_800, None, None, None, false)
        .await
        .unwrap();
    let now = crate::outbox::now_ms().unwrap();
    let day = day_string(now, 19_800);
    let queued = local_ms(&day, 70_000, 19_800).unwrap();
    let receipt = queued + 5_400_000;
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.sent.push(SentRow {
            peer: b.id,
            to_tester: "ABCDEFGH".into(),
            seq: 7,
            planned: 70_000,
            queued_ms: queued,
            day: day.clone(),
            message_id: Uuid::new_v4(),
            left_ms: Some(queued + 300_000),
            over: Some("internet".into()),
            internet_ms: Some(queued + 300_000),
            receipt_ms: Some(receipt),
            tries: 3,
            last_error: None,
            result: Some("delivered".into()),
            reported: false,
            by: None,
        });
    }
    // The offset the host reports changes (+05:30 -> -04:00) before the report is built.
    a.set_now_days(2, 43_200);
    a.node()
        .check_set(true, -14_400, None, None, None, false)
        .await
        .unwrap();
    let report = find_report_with_sent_seq(&a, 7).await;
    let sent = report["sent"].as_array().unwrap();
    let row = sent
        .iter()
        .find(|r| r["seq"] == 7)
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(row["day"], json!(day));
    let delay = row["receipt"].as_i64().unwrap() - row["queued"].as_i64().unwrap();
    assert_eq!(delay, 5400, "delay after the offset change: {row}");
    assert_eq!(
        row["receipt"].as_i64().unwrap() - row["left"].as_i64().unwrap(),
        5100,
        "{row}"
    );
    a.stop().await;
    b.stop().await;
}

/// H1 regression: forgetting finished check rows lets a node complete 15 probes across 5 peers
/// and all 3 daily windows without hitting the 8-row per-channel outbox cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_peers_three_windows_complete_all_fifteen_probes() {
    let mut a = TestNode::new("A");
    let mut peers: Vec<TestNode> = (0..5).map(|i| TestNode::new(&format!("P{i}"))).collect();
    let refs: Vec<(PublicKey, std::net::SocketAddr)> =
        peers.iter().map(|p| (p.key, p.addr)).collect();
    a.start(&refs).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    for p in &mut peers {
        p.start(&[(a.key, a.addr)]).await;
        p.set_now_today(3600);
        p.set_on(true).await;
    }
    let mut all_refs: Vec<&TestNode> = Vec::with_capacity(6);
    all_refs.push(&a);
    for p in &peers {
        all_refs.push(p);
    }
    wait_passing("all 5 peers to pair with A", &all_refs, || {
        peers.iter().all(|p| a.taking(p.id) && p.taking(a.id))
            && a.state()
                .check
                .inner
                .lock()
                .unwrap()
                .stored
                .pairs
                .values()
                .all(|pair| pair.pending_on.is_none())
    })
    .await;
    for (idx, time_secs) in [13_000_u64, 44_000, 76_000].into_iter().enumerate() {
        let expected = (idx + 1) * 5;
        a.set_now_today(time_secs);
        for p in &peers {
            p.set_now_today(time_secs);
        }
        wait_passing("window probes to deliver", &all_refs, || {
            let inner = a.state().check.inner.lock().unwrap();
            inner
                .stored
                .sent
                .iter()
                .filter(|r| r.result.as_deref() == Some("delivered"))
                .count()
                >= expected
        })
        .await;
    }
    {
        let inner = a.state().check.inner.lock().unwrap();
        let delivered = inner
            .stored
            .sent
            .iter()
            .filter(|r| r.result.as_deref() == Some("delivered"))
            .count();
        let skipped = inner
            .stored
            .sent
            .iter()
            .filter(|r| r.result.as_deref() == Some("skipped"))
            .count();
        assert_eq!(delivered, 15, "all 15 probes must deliver");
        assert_eq!(skipped, 0, "no probe should be skipped by outbox cap");
    }
    a.stop().await;
    for p in &mut peers {
        p.stop().await;
    }
}

/// H2 regression: an untouched node never creates `.check/state.json`, and an idle on-node does
/// not rewrite it on passes where nothing changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untouched_and_idle_nodes_do_not_write_check_state_file() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    let state_path = CheckState::path_for(&a.dir.join("control.sock")).unwrap();
    for _ in 0..5 {
        a.pass().await;
    }
    assert!(
        !state_path.exists(),
        "untouched node created .check/state.json"
    );
    a.set_now_today(3600);
    a.set_on(true).await;
    a.pass().await;
    assert!(state_path.exists());
    let before = std::fs::metadata(&state_path).unwrap().modified().unwrap();
    sleep(Duration::from_millis(50)).await;
    for _ in 0..5 {
        a.pass().await;
    }
    let after = std::fs::metadata(&state_path).unwrap().modified().unwrap();
    assert_eq!(before, after, "idle pass rewrote .check/state.json");
    a.stop().await;
}

/// M1 regression: a second switch-off with delete keeps the earlier pending deletion as well.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_pending_deletions_are_both_kept_and_confirmed_in_order() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let first = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    a.node()
        .check_set(false, 0, None, None, None, true)
        .await
        .unwrap();
    a.set_on(true).await;
    let second = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    a.node()
        .check_set(false, 0, None, None, None, true)
        .await
        .unwrap();
    let d1 = a.node().check_next_upload().await;
    assert_eq!(d1["action"], "delete");
    assert_eq!(d1["tester"], json!(first));
    a.node().check_uploaded(None, true, true).unwrap();
    let d2 = a.node().check_next_upload().await;
    assert_eq!(d2["action"], "delete");
    assert_eq!(d2["tester"], json!(second));
    a.node().check_uploaded(None, true, true).unwrap();
    assert_eq!(a.node().check_status()["delete_pending"], false);
    assert_eq!(a.node().check_next_upload().await["action"], "none");
    a.stop().await;
}

/// M3, M4, M5 regressions: peer off/on with new tester number records seq 0 again, turning off
/// concurrently with a pass leaves no stray sent row, and a missing outbox row unblocks probes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_restart_concurrent_off_and_missing_outbox_row_recover_cleanly() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    // M3: B sends probe seq 0, then turns off and on (new tester, seq 0 again).
    let b_t1 = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    a.state().check_handle(
        b.id,
        &wire_text("probe", &b_t1, false, Some(0), Some(10_000)),
    );
    b.node()
        .check_set(false, 0, None, None, None, false)
        .await
        .unwrap();
    b.set_on(true).await;
    let b_t2 = b.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(b_t1, b_t2);
    a.state().check_handle(
        b.id,
        &wire_text("probe", &b_t2, false, Some(0), Some(40_000)),
    );
    assert_eq!(
        a.state().check.inner.lock().unwrap().stored.got.len(),
        2,
        "M3: probe under new tester number was dropped as duplicate"
    );
    // M5: a waiting probe whose outbox row disappeared is finalised and releases waiting_probe.
    let ghost = Uuid::new_v4();
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.sent.push(SentRow {
            peer: b.id,
            to_tester: b_t2.clone(),
            seq: 50,
            planned: 10_000,
            queued_ms: a.state().check.now(),
            day: day_string(a.state().check.now(), 0),
            message_id: ghost,
            left_ms: None,
            over: None,
            internet_ms: None,
            receipt_ms: None,
            tries: 0,
            last_error: None,
            result: None,
            reported: false,
            by: None,
        });
        inner.stored.pairs.get_mut(&b.id).unwrap().waiting_probe = Some(ghost);
    }
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner
            .stored
            .sent
            .iter()
            .find(|r| r.message_id == ghost)
            .unwrap();
        assert_eq!(row.result.as_deref(), Some("expired"));
        assert_eq!(inner.stored.pairs.get(&b.id).unwrap().waiting_probe, None);
    }
    // M4: switch off concurrently with check_pass leaves switch off and log empty.
    a.set_now_today(43_000);
    let pass_fut = a.state().check_pass();
    let off_fut = a.node().check_set(false, 0, None, None, None, false);
    let (_, off_res) = tokio::join!(pass_fut, off_fut);
    off_res.unwrap();
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(!inner.stored.on);
        assert!(inner.stored.sent.is_empty());
    }
    a.stop().await;
    b.stop().await;
}

/// The built-in owner key must parse, or the switch would silently never appear.
#[test]
fn the_built_in_owner_key_is_a_valid_public_key() {
    let key: PublicKey = OWNER_KEY.expect("an owner key").parse().unwrap();
    assert!(seal_anonymous(key, b"x").is_ok());
}

// --- "Send now" (check_send_now) -------------------------------------------------------------

impl TestNode {
    async fn send_now_outcome(&self) -> String {
        self.node().check_send_now().await["outcome"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn today(&self) -> String {
        day_string(self.state().check.now(), 0)
    }

    /// Record one received probe directly, as a delivered probe from a peer would leave it.
    fn push_got(&self, seq: u64) {
        let now = self.state().check.now();
        let from: NodeId = "ab".repeat(32).parse().unwrap();
        self.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .got
            .push(GotRow {
                from,
                from_tester: "Q8MZ41TA".into(),
                seq,
                at_ms: now,
                day: day_string(now, 0),
                reported: false,
            });
    }

    fn report_ids(&self) -> Vec<String> {
        self.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .reports
            .iter()
            .map(|report| report.id.clone())
            .collect()
    }

    /// Upload (open and clear) every waiting report, as the host would; returns them opened.
    async fn drain_reports(&self) -> Vec<Value> {
        use base64::Engine as _;
        let mut opened = Vec::new();
        for _ in 0..40 {
            let next = self.node().check_next_upload().await;
            if next["action"] != "put" {
                return opened;
            }
            let sealed = base64::engine::general_purpose::STANDARD
                .decode(next["bytes_base64"].as_str().unwrap())
                .unwrap();
            let plain = Identity::from_seed(OWNER_SEED)
                .unwrap()
                .open_anonymous(&sealed)
                .unwrap();
            opened.push(serde_json::from_slice(&plain).unwrap());
            self.node()
                .check_uploaded(Some(next["id"].as_str().unwrap().to_owned()), false, true)
                .unwrap();
        }
        panic!("reports do not drain");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_outcomes_ids_zero_to_seven_then_limit_and_next_day_automatic() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    // Switching on built the automatic daily report, id 0, still waiting.
    assert_eq!(a.report_ids(), [format!("{day}-0")]);
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(a.drain_reports().await.len(), 1);
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    // Each new finished row makes one more report, ids 1 to 7, never reusing an id.
    for n in 1..=7u64 {
        a.push_got(n);
        assert_eq!(a.send_now_outcome().await, "made", "seq {n}");
        assert_eq!(a.report_ids(), [format!("{day}-{n}")], "seq {n}");
        let drained = a.drain_reports().await;
        assert_eq!(drained.len(), 1, "seq {n}");
        let got = drained[0]["got"].as_array().unwrap();
        assert_eq!(got.len(), 1, "seq {n}: {got:?}");
        assert_eq!(got[0]["seq"], json!(n), "seq {n}");
        assert_eq!(a.send_now_outcome().await, "nothing_new", "seq {n}");
    }
    // Eight ids are used up: a further row stays pending (not lost) and the outcome is limit.
    a.push_got(99);
    assert_eq!(a.send_now_outcome().await, "limit");
    {
        let inner = a.state().check.inner.lock().unwrap();
        let today = day_string(a.state().check.now(), 0);
        assert_eq!(inner.stored.report_ids_used.get(&today), Some(&8));
        let row = inner.stored.got.iter().find(|row| row.seq == 99).unwrap();
        assert!(!row.reported);
    }
    // The next day the automatic report still happens (and takes the pending row), exactly once.
    a.set_now_days(1, 3600);
    let next_day = a.today();
    a.pass().await;
    assert_eq!(a.report_ids(), [format!("{next_day}-0")]);
    let drained = a.drain_reports().await;
    assert_eq!(drained.len(), 1);
    assert_eq!(
        drained[0]["got"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["seq"] == 99)
            .count(),
        1
    );
    a.pass().await;
    assert!(
        a.report_ids().is_empty(),
        "a second automatic report was built"
    );
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_skips_an_open_probe_and_reports_it_once_later() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    a.drain_reports().await;
    // Queue a probe but hold A's outbox worker, so the probe stays open (waiting).
    let release = pause_outbox_worker(&a).await;
    a.set_now_today(43_000);
    b.set_now_today(43_000);
    a.pass().await;
    let open_seq = {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .sent
            .iter()
            .find(|row| row.result.is_none())
            .map(|row| row.seq)
            .expect("an open probe")
    };
    // Sending now must not include the open probe, mark it reported, or build a report for it.
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    assert!(a.report_ids().is_empty());
    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner
            .stored
            .sent
            .iter()
            .find(|row| row.seq == open_seq)
            .unwrap();
        assert!(row.result.is_none() && !row.reported);
    }
    // Let the probe land; the next send-now includes it, exactly once.
    release.notify_one();
    wait_passing("the probe to be delivered and finalised", &[&a, &b], || {
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .any(|row| row.seq == open_seq && row.result.as_deref() == Some("delivered"))
    })
    .await;
    assert_eq!(a.send_now_outcome().await, "made");
    let drained = a.drain_reports().await;
    let occurrences: usize = drained
        .iter()
        .flat_map(|report| report["sent"].as_array().unwrap().iter())
        .filter(|row| row["seq"] == json!(open_seq))
        .count();
    assert_eq!(occurrences, 1, "{drained:?}");
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    assert!(a.report_ids().is_empty());
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_after_a_restart_never_reuses_a_report_id() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    a.drain_reports().await;
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day}-1")]);
    // Restart between the two calls: the counter is on disk, so the next id is 2, not 1 again.
    a.stop().await;
    a.start(&[]).await;
    a.set_now_today(3600);
    a.push_got(2);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day}-1"), format!("{day}-2")]);
    assert_eq!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .report_ids_used
            .get(&day),
        Some(&3)
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_off_or_without_a_key_is_unavailable_and_builds_nothing() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    a.drain_reports().await;
    a.node()
        .check_set(false, 0, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(a.send_now_outcome().await, "unavailable");
    assert!(a.report_ids().is_empty());
    // Switching back on the same day continues the count (id 1, never 0 again that day).
    a.set_on(true).await;
    assert_eq!(a.report_ids(), [format!("{day}-1")]);
    // Without an owner key-building is unavailable too, and the waiting report is untouched.
    *a.state().check.owner_public.lock().unwrap() = None;
    assert_eq!(a.send_now_outcome().await, "unavailable");
    assert_eq!(a.report_ids(), [format!("{day}-1")]);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_send_now_calls_at_once_lose_and_repeat_nothing() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    a.drain_reports().await;
    a.push_got(7);
    // Hold the pass lock, queue both calls on separate tasks, and prove neither can
    // finish (or build anything) until the lock is released: the lock really serialises them.
    let hold = a.state().check.pass_lock.lock().await;
    let first_state = a.state().clone();
    let second_state = a.state().clone();
    let first = tokio::spawn(async move { first_state.check_send_now().await });
    let second = tokio::spawn(async move { second_state.check_send_now().await });
    sleep(Duration::from_millis(200)).await;
    assert!(!first.is_finished() && !second.is_finished());
    assert_eq!(a.report_ids(), Vec::<String>::new());
    drop(hold);
    let first = first.await.unwrap();
    let second = second.await.unwrap();
    let mut outcomes = [
        first["outcome"].as_str().unwrap(),
        second["outcome"].as_str().unwrap(),
    ];
    outcomes.sort_unstable();
    assert_eq!(outcomes, ["made", "waiting"]);
    assert_eq!(a.report_ids(), [format!("{day}-1")]);
    let drained = a.drain_reports().await;
    assert_eq!(drained.len(), 1);
    assert_eq!(
        drained[0]["got"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["seq"] == 7)
            .count(),
        1
    );
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    a.stop().await;
}

// D-121: the two oldest waiting reports may hold test rows, so a full queue
// loses the third, and says so; a head the server no longer takes goes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_queue_keeps_the_two_oldest_reports_while_the_server_takes_them() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let start = crate::outbox::now_ms().unwrap();
    let day = |n: u64| day_string(start + n * 86_400_000, 0);
    let mut ids = Vec::new();
    for n in 0..12 {
        a.state().check.set_now(start + n * 86_400_000);
        a.push_got(n + 1);
        a.state().check_pass().await;
        ids = a.report_ids();
        if n == 8 {
            assert_eq!(ids.len(), MAX_REPORTS_WAITING);
            assert_eq!(ids[..2], [format!("{}-0", day(0)), format!("{}-0", day(1))]);
            assert_eq!(ids[2], format!("{}-0", day(4)));
        }
    }
    assert!(
        !ids.contains(&format!("{}-0", day(0))),
        "too old for the server"
    );
    let inner = a.state().check.inner.lock().unwrap();
    assert!(
        inner
            .stored
            .phone
            .iter()
            .any(|row| row.event == "report_dropped")
    );
}

// D-121 review: with test rows in the two oldest waiting reports, a full
// queue still drops the third report first, so those rows reach the team.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_queue_keeps_test_rows_in_the_two_oldest_reports() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let start = crate::outbox::now_ms().unwrap();
    // Start tomorrow: turning the check on already built today's first report.
    let day = |n: u64| day_string(start + (n + 1) * 86_400_000, 0);
    let peer: NodeId = "cd".repeat(32).parse().unwrap();
    for n in 0..9u64 {
        let now = start + (n + 1) * 86_400_000;
        a.state().check.set_now(now);
        if n < 2 {
            for i in 0..3u64 {
                a.state().direct.insert_test_row(
                    peer,
                    format!("{:032x}", n * 10 + i),
                    day(n),
                    now - 1000,
                );
            }
        }
        a.push_got(n + 1);
        a.state().check_pass().await;
        if n == 0 {
            let last = a.node().check_status()["last_report"].clone();
            assert_eq!(
                last["direct"].as_array().map(Vec::len),
                Some(3),
                "first loop day's report carries its test rows: {last}"
            );
        }
        if n == 1 {
            // Two reports already wait, so this day's rows stay unreported
            // for a later report instead of joining this one.
            assert_eq!(a.state().direct.report_snapshot(0).len(), 3);
        }
        if n == 8 {
            let ids = a.report_ids();
            assert_eq!(ids.len(), MAX_REPORTS_WAITING);
            // ids[0] is the report built when the check was turned on;
            // ids[1] is the first loop day's, the one carrying the rows.
            assert_eq!(
                ids[..2],
                [
                    format!("{}-0", day_string(start, 0)),
                    format!("{}-0", day(0))
                ],
                "the two oldest reports are kept, rows with them"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_with_two_waiting_builds_nothing_and_loses_no_report_or_row() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    // Press without uploading until two sealed reports wait: the automatic report (id 0)
    // plus one forced report (id 1). A forced report builds only below that cap.
    for n in 1..MAX_REPORTS_WAITING_FORCED as u64 {
        a.push_got(n);
        assert_eq!(a.send_now_outcome().await, "made", "seq {n}");
        assert_eq!(a.report_ids().len(), n as usize + 1, "seq {n}");
    }
    let full: Vec<(String, Vec<u8>)> = a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .reports
        .iter()
        .map(|report| (report.id.clone(), report.sealed.clone()))
        .collect();
    assert_eq!(full.len(), MAX_REPORTS_WAITING_FORCED);
    assert_eq!(
        full.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        (0..MAX_REPORTS_WAITING_FORCED as u64)
            .map(|n| format!("{day}-{n}"))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    // One more press with a new finished row: nothing is built, nothing is pushed out.
    let pending_seq = MAX_REPORTS_WAITING_FORCED as u64;
    a.push_got(pending_seq);
    assert_eq!(a.send_now_outcome().await, "waiting");
    {
        let inner = a.state().check.inner.lock().unwrap();
        let now: Vec<(String, Vec<u8>)> = inner
            .stored
            .reports
            .iter()
            .map(|report| (report.id.clone(), report.sealed.clone()))
            .collect();
        assert_eq!(now, full, "a waiting report changed or was pushed out");
        assert_eq!(
            inner.stored.report_ids_used.values().copied().sum::<u32>() as usize,
            MAX_REPORTS_WAITING_FORCED
        );
        let row = inner
            .stored
            .got
            .iter()
            .find(|row| row.seq == pending_seq)
            .unwrap();
        assert!(
            !row.reported,
            "the pending row was marked reported without a report"
        );
    }
    // Every finished row so far is in exactly one waiting report, except the pending one.
    let opened: Vec<Value> = full
        .iter()
        .map(|(_, sealed)| {
            let plain = Identity::from_seed(OWNER_SEED)
                .unwrap()
                .open_anonymous(sealed)
                .unwrap();
            serde_json::from_slice(&plain).unwrap()
        })
        .collect();
    for seq in 1..pending_seq {
        let count: usize = opened
            .iter()
            .flat_map(|report| report["got"].as_array().unwrap().iter())
            .filter(|row| row["seq"] == json!(seq))
            .count();
        assert_eq!(count, 1, "seq {seq}");
    }
    assert_eq!(
        opened
            .iter()
            .flat_map(|report| report["got"].as_array().unwrap().iter())
            .filter(|row| row["seq"] == json!(pending_seq))
            .count(),
        0
    );
    // After the uploads, the next press takes the rest, still within the day's eight ids.
    let drained = a.drain_reports().await;
    assert_eq!(drained.len(), MAX_REPORTS_WAITING_FORCED);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day}-{pending_seq}")]);
    let rest = a.drain_reports().await;
    assert_eq!(rest.len(), 1);
    assert_eq!(
        rest[0]["got"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["seq"] == json!(pending_seq))
            .count(),
        1
    );
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn presses_offline_on_day_one_then_automatic_day_two_loses_nothing() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day_one = a.today();
    // Offline all day: the automatic report waits, one press builds one more, the rest wait.
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "made");
    a.push_got(2);
    a.push_got(3);
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(
        a.report_ids(),
        [format!("{day_one}-0"), format!("{day_one}-1")]
    );
    {
        let inner = a.state().check.inner.lock().unwrap();
        for seq in [2, 3] {
            let row = inner.stored.got.iter().find(|row| row.seq == seq).unwrap();
            assert!(
                !row.reported,
                "seq {seq} was reported with nothing uploaded"
            );
        }
    }
    // Day two: the automatic report builds beside the two waiting ones; nothing is pushed out.
    a.set_now_days(1, 3600);
    let day_two = a.today();
    a.pass().await;
    assert_eq!(
        a.report_ids(),
        [
            format!("{day_one}-0"),
            format!("{day_one}-1"),
            format!("{day_two}-0")
        ]
    );
    let drained = a.drain_reports().await;
    assert_eq!(drained.len(), 3);
    for seq in [1u64, 2, 3] {
        let count: usize = drained
            .iter()
            .flat_map(|report| report["got"].as_array().unwrap().iter())
            .filter(|row| row["seq"] == json!(seq))
            .count();
        assert_eq!(count, 1, "seq {seq}");
    }
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.got.iter().all(|row| row.reported));
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_id_never_reused_when_the_clock_goes_forward_and_back() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day_d = a.today();
    a.drain_reports().await;
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day_d}-1")]);
    a.drain_reports().await;
    // Forward to D+1: a fresh day, its own id 0.
    a.set_now_days(1, 3600);
    let day_d1 = a.today();
    a.pass().await;
    assert_eq!(a.report_ids(), [format!("{day_d1}-0")]);
    a.drain_reports().await;
    // Restart, then the clock back to D: the next id on D continues at 2, never 0 or 1 again.
    // The serve loop may run a pass on the real clock first (also day D): whichever pass
    // comes first builds `-2`, the other builds nothing.
    a.stop().await;
    a.start(&[]).await;
    a.set_now_today(3600);
    a.pass().await;
    assert_eq!(a.report_ids(), [format!("{day_d}-2")]);
    a.drain_reports().await;
    a.push_got(2);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day_d}-3")]);
    let drained = a.drain_reports().await;
    assert_eq!(
        drained[0]["got"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["seq"] == json!(2))
            .count(),
        1
    );
    assert_eq!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .report_ids_used
            .get(&day_d),
        Some(&4)
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn report_id_survives_a_thirty_day_clock_jump() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day_d = a.today();
    a.drain_reports().await;
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day_d}-1")]);
    a.drain_reports().await;
    // Thirty days forward: a report builds there; the cap must not forget D's used ids.
    a.set_now_days(30, 3600);
    let day_d30 = a.today();
    a.pass().await;
    assert_eq!(a.report_ids(), [format!("{day_d30}-0")]);
    a.drain_reports().await;
    // Back to D: the next id on D is new (2), never 0 or 1 again.
    a.set_now_today(3600);
    a.push_got(2);
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(a.report_ids(), [format!("{day_d}-2")]);
    a.stop().await;
}

// --- pairing with unreachable contacts first (the 24 December 2026 fault) -------------------

/// A fresh identity whose NodeId sorts before `limit` (and not in `taken`): a pinned
/// contact that sorts first, as the dead contacts did on the real testers' phones.
fn dead_before(
    limit: NodeId,
    taken: &mut std::collections::BTreeSet<NodeId>,
) -> (PublicKey, NodeId) {
    loop {
        let identity = Identity::generate().unwrap();
        let id = identity.id();
        if id < limit && taken.insert(id) {
            return (identity.public_key(), id);
        }
    }
}

fn people_state(node: &TestNode, peer: NodeId) -> Option<String> {
    let status = node.node().check_status();
    status["people"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == json!(peer))
        .and_then(|row| row["state"].as_str().map(str::to_owned))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_survives_five_dead_contacts_sorting_first() {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut taken = std::collections::BTreeSet::new();
    let dead: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(b.id, &mut taken)).collect();
    let mut a_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead.iter().map(|(key, _)| (*key, b.addr)).collect();
    a_contacts.push((b.key, b.addr));
    // A pins B and the five dead contacts, but only B has a route.
    a.start_subset(&a_contacts, &[b.id]).await;
    b.start(&[(a.key, a.addr)]).await;
    a.set_on(true).await;
    b.set_on(true).await;
    // A few passes must be enough: nothing may wait behind the dead contacts.
    let mut passes = 0;
    while !(a.taking(b.id) && b.taking(a.id)) && passes < 40 {
        a.pass().await;
        b.pass().await;
        passes += 1;
        sleep(Duration::from_millis(30)).await;
    }
    assert!(
        a.taking(b.id) && b.taking(a.id),
        "A and B did not pair within a few passes (dead first-ons took every place)"
    );
    for (key, id) in &dead {
        let _ = key;
        assert_eq!(
            a.sent_count_to(*id),
            0,
            "an `on` went to a contact with no way"
        );
        assert_eq!(people_state(&a, *id).as_deref(), Some("no_way"));
    }
    assert_eq!(people_state(&a, b.id).as_deref(), Some("taking_part"));
    assert_eq!(people_state(&b, a.id).as_deref(), Some("taking_part"));
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answer_survives_five_dead_contacts_on_the_answering_side() {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut taken = std::collections::BTreeSet::new();
    let dead: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(a.id, &mut taken)).collect();
    a.start(&[(b.key, b.addr)]).await;
    let mut b_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead.iter().map(|(key, _)| (*key, a.addr)).collect();
    b_contacts.push((a.key, a.addr));
    b.start_subset(&b_contacts, &[a.id]).await;
    a.set_on(true).await;
    b.set_on(true).await;
    let mut passes = 0;
    while !(a.taking(b.id) && b.taking(a.id)) && passes < 40 {
        a.pass().await;
        b.pass().await;
        passes += 1;
        sleep(Duration::from_millis(30)).await;
    }
    assert!(
        a.taking(b.id) && b.taking(a.id),
        "the answer to A's `on` was blocked by B's dead contacts"
    );
    assert!(b.sent_count_to(a.id) >= 1, "B never answered A");
    for (_, id) in &dead {
        assert_eq!(
            b.sent_count_to(*id),
            0,
            "an `on` went to a contact with no way"
        );
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_turn_on_pairs_despite_dead_contacts_on_both_sides() {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut taken = std::collections::BTreeSet::new();
    let dead_a: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(b.id, &mut taken)).collect();
    let dead_b: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(a.id, &mut taken)).collect();
    let mut a_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead_a.iter().map(|(key, _)| (*key, b.addr)).collect();
    a_contacts.push((b.key, b.addr));
    a.start_subset(&a_contacts, &[b.id]).await;
    let mut b_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead_b.iter().map(|(key, _)| (*key, a.addr)).collect();
    b_contacts.push((a.key, a.addr));
    b.start_subset(&b_contacts, &[a.id]).await;
    // A turns on first, while B is still off: B's phone consumes A's `on` silently.
    a.set_on(true).await;
    a.pass().await;
    sleep(Duration::from_millis(300)).await;
    a.pass().await;
    b.pass().await;
    assert_eq!(b.sent_count_to(a.id), 0, "an off phone answered");
    assert!(!a.taking(b.id) && !b.taking(a.id));
    // B turns on later: B's first `on` must reach A at once, past B's dead contacts,
    // and A's answer must get straight back.
    b.set_on(true).await;
    let mut passes = 0;
    while !(a.taking(b.id) && b.taking(a.id)) && passes < 40 {
        a.pass().await;
        b.pass().await;
        passes += 1;
        sleep(Duration::from_millis(30)).await;
    }
    assert!(
        a.taking(b.id) && b.taking(a.id),
        "the late turn-on did not pair within a few passes"
    );
    for (_, id) in &dead_a {
        assert_eq!(a.sent_count_to(*id), 0);
    }
    for (_, id) in &dead_b {
        assert_eq!(b.sent_count_to(*id), 0);
    }
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_turn_on_at_the_same_moment_never_loop() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    // Hold both outbox workers: both first `on`s queue before either can arrive.
    let release_a = pause_outbox_worker(&a).await;
    let release_b = pause_outbox_worker(&b).await;
    a.set_on(true).await;
    b.set_on(true).await;
    release_a.notify_one();
    release_b.notify_one();
    wait_passing("both sides taking part", &[&a, &b], || {
        a.taking(b.id) && b.taking(a.id)
    })
    .await;
    // Taking part is visible as soon as the peer `on` lands, before the answer to it
    // has queued; wait for both answers too, so the counts below are settled.
    wait_passing("both answers sent", &[&a, &b], || {
        a.sent_count_to(b.id) >= 2 && b.sent_count_to(a.id) >= 2
    })
    .await;
    // Each side: its first `on` plus one answer, then silence (no answer to an answer).
    let (a_mid, b_mid) = (a.sent_count_to(b.id), b.sent_count_to(a.id));
    for _ in 0..6 {
        a.pass().await;
        b.pass().await;
    }
    sleep(Duration::from_millis(300)).await;
    a.pass().await;
    b.pass().await;
    assert_eq!(a.sent_count_to(b.id), a_mid, "extra `on` traffic from A");
    assert_eq!(b.sent_count_to(a.id), b_mid, "extra `on` traffic from B");
    assert_eq!(a_mid, 2, "A sent {a_mid} ons");
    assert_eq!(b_mid, 2, "B sent {b_mid} ons");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_wire_forms_still_pair_with_the_new_code() {
    // No wire format change: texts exactly as a 0.3.15-0.3.17 phone writes them
    // (kind/tester/answer/seq/planned, no padding) must still be handled.
    let (mut a, mut b) = pair_nodes().await;
    a.set_on(true).await;
    // B (switch off, standing in for an older build's sender) sends the old forms.
    b.state()
        .check_queue(
            a.id,
            r#"{"kind":"on","tester":"23456789"}"#.into(),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    wait_passing("A to answer the old-form on", &[&a, &b], || {
        a.sent_count_to(b.id) >= 2
    })
    .await;
    b.state()
        .check_queue(
            a.id,
            r#"{"kind":"probe","tester":"23456789","seq":7,"planned":100}"#.into(),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    wait_passing("A to record the old-form probe", &[&a, &b], || {
        let inner = a.state().check.inner.lock().unwrap();
        inner.stored.got.iter().any(|row| row.seq == 7)
    })
    .await;
    b.state()
        .check_queue(
            a.id,
            r#"{"kind":"off","tester":"23456789"}"#.into(),
            PROBE_TTL_MS, // iroh trial (D-97)
        )
        .await
        .unwrap();
    wait_passing("A to take the old-form off", &[&a, &b], || {
        people_state(&a, b.id).as_deref() == Some("off")
    })
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seventh_contact_still_gets_a_probe_when_six_offline_take_the_places() {
    // Seven taking-part contacts, six offline. All seven probes fall due in one pass
    // with only five probe places: contacts with a way now are scheduled first, so the
    // reachable seventh gets a place in this window and the other offline contacts
    // beyond the places are logged skipped (probe_places_full) instead of silently
    // taking a place or vanishing.
    // (The offline six keep configured routes in most setups and would tie on "has a
    // way", so A restarts pinning all seven but routing only to the seventh.)
    let mut a = TestNode::new("A");
    let mut peers: Vec<TestNode> = (0..7).map(|i| TestNode::new(&format!("P{i}"))).collect();
    let refs: Vec<(PublicKey, std::net::SocketAddr)> =
        peers.iter().map(|p| (p.key, p.addr)).collect();
    a.start(&refs).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    for p in &mut peers {
        p.start(&[(a.key, a.addr)]).await;
        p.set_now_today(3600);
        p.set_on(true).await;
    }
    let seventh = peers[6].id;
    wait_passing("all seven to pair with A", &[&a], || {
        peers.iter().all(|p| a.taking(p.id) && p.taking(a.id))
            && a.state()
                .check
                .inner
                .lock()
                .unwrap()
                .stored
                .pairs
                .values()
                .all(|pair| pair.pending_on.is_none())
    })
    .await;
    for p in peers.iter_mut().take(6) {
        p.stop().await;
    }
    // The serve loop may run a pass on the real clock after the restart: no window may be
    // due for it, so today's windows count as done until the fake clock is set.
    let windows_done = |node: &TestNode, mask: u8| {
        let mut inner = node.state().check.inner.lock().unwrap();
        let today = day_string(crate::outbox::now_ms().unwrap(), 0);
        for pair in inner.stored.pairs.values_mut() {
            pair.prog_day.clone_from(&today);
            pair.prog_mask = mask;
        }
        node.state()
            .check
            .save_locked(&node.state().identity, &mut inner);
    };
    windows_done(&a, 0b111);
    a.stop().await;
    a.start_subset(&refs, &[seventh]).await;
    {
        // No pass in between: one that read the real clock before would find a window due.
        let _pass = a.state().check.pass_lock.lock().await;
        a.set_now_today(76_000);
        windows_done(&a, 0);
    }
    peers[6].set_now_today(76_000);
    wait_passing("the seventh probe to deliver", &[&a, &peers[6]], || {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .sent
            .iter()
            .any(|row| row.peer == seventh && row.result.as_deref() == Some("delivered"))
    })
    .await;
    let (skipped_full, waiting_offline) = {
        let inner = a.state().check.inner.lock().unwrap();
        let skipped_full = inner
            .stored
            .sent
            .iter()
            .filter(|row| {
                row.last_error.as_deref() == Some("probe_places_full")
                    && row.result.as_deref() == Some("skipped")
            })
            .count();
        let waiting_offline = inner
            .stored
            .sent
            .iter()
            .filter(|row| row.peer != seventh && row.result.is_none() && !row.message_id.is_nil())
            .count();
        (skipped_full, waiting_offline)
    };
    assert_eq!(
        skipped_full, 2,
        "two offline probes logged skipped, places full"
    );
    assert_eq!(
        waiting_offline, 4,
        "four offline probes wait in the other places"
    );
    a.stop().await;
    peers[6].stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unanswered_first_note_is_asked_again_once_a_day() {
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    // B also pins five dead contacts (no route to them): its own later first note to A
    // must not be blocked behind them.
    let mut taken = std::collections::BTreeSet::new();
    let dead: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(a.id, &mut taken)).collect();
    a.start(&[(b.key, b.addr)]).await;
    let mut b_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead.iter().map(|(key, _)| (*key, a.addr)).collect();
    b_contacts.push((a.key, a.addr));
    b.start_subset(&b_contacts, &[a.id]).await;
    // While our switch is off there is no people list.
    assert_eq!(a.node().check_status()["people"], json!([]));
    a.set_now_today(3600);
    b.set_now_today(3600);
    a.set_on(true).await;
    wait_passing("A's note delivered with no answer", &[&a, &b], || {
        a.sent_count_to(b.id) >= 1 && people_state(&a, b.id).as_deref() == Some("waiting_answer")
    })
    .await;
    // Same day: never asked again.
    for _ in 0..4 {
        a.pass().await;
        b.pass().await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(a.sent_count_to(b.id), 1, "re-asked twice in one day");
    // Next day: asked again exactly once (B, still off, consumes it silently again).
    a.set_now_days(1, 3600);
    b.set_now_days(1, 3600);
    wait_passing("the daily re-ask", &[&a, &b], || a.sent_count_to(b.id) >= 2).await;
    for _ in 0..4 {
        a.pass().await;
        b.pass().await;
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(a.sent_count_to(b.id), 2, "re-asked more than once that day");
    // Let the re-ask settle before B turns on (the fake day jump is far past the
    // re-ask row's real-time lifetime, so a pass must not expire it mid-flight).
    wait_passing("the re-ask to settle", &[&a, &b], || {
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .pairs
            .get(&b.id)
            .is_some_and(|pair| pair.pending_on.is_none())
    })
    .await;
    // B turns on later: despite its dead contacts it pairs with A promptly.
    b.set_on(true).await;
    wait_passing("the late turn-on to pair", &[&a, &b], || {
        a.taking(b.id) && b.taking(a.id)
    })
    .await;
    for (_, id) in &dead {
        assert_eq!(b.sent_count_to(*id), 0);
    }
    a.stop().await;
    b.stop().await;
}

// --- third-round review corrections ----------------------------------------------------------

/// Install a fake internet endpoint whose static routes give `peers` an ordinary-text
/// relay target but no group capability (internet groups off). Returns the endpoint;
/// keep it alive for the way to exist.
fn install_fake_internet_way(
    node: &TestNode,
    peers: &[(PublicKey, NodeId)],
) -> std::sync::Arc<crate::internet::endpoint::Endpoint> {
    use crate::internet::{
        connector::ConnectorMode, core_adapter::PeerRoute, endpoint::Endpoint, journal::Store,
        publisher::Target, relay_pool::RelayPool, service::StaticRoutes,
    };
    let pairs = peers
        .iter()
        .map(|(key, _)| {
            (
                PeerRoute {
                    receiving_secret: zeroize::Zeroizing::new([7u8; 32]),
                    sender_transport_key: [9u8; 32],
                    sender_public_key: *key,
                },
                Target {
                    relays: vec!["ws://127.0.0.1:9/".into()],
                    recipient: [9u8; 32],
                    signer: zeroize::Zeroizing::new([7u8; 32]),
                },
            )
        })
        .collect();
    let routes: std::sync::Arc<dyn crate::internet::service::RouteSource> =
        std::sync::Arc::new(StaticRoutes {
            version: 1,
            group_copies: false,
            delay: 0,
            pairs,
        });
    let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
    let ep = std::sync::Arc::new(Endpoint {
        #[cfg(test)]
        fail_group_commit: Default::default(),
        #[cfg(test)]
        dispatch_hook: Default::default(),
        node: node.state().clone(),
        store: Store::new(&node.dir.join("internet-journal"), *node.id.as_bytes()),
        routes,
        version: 1,
        policy: pool.token(),
        clock: || 0,
    });
    node.state().install_group_endpoint(&ep);
    ep
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_note_goes_over_internet_way_without_group_bit() {
    // H1: the way for a first note is the ordinary-text rule (a relay target), not the
    // group rule. This contact's link has no group bit: membership refuses, yet the
    // first `on` must still be queued.
    let mut a = TestNode::new("A");
    let dead_identity = Identity::generate().unwrap();
    let (dead_key, dead_id) = (dead_identity.public_key(), dead_identity.id());
    a.start_subset(&[(dead_key, a.addr)], &[]).await;
    let _ep = install_fake_internet_way(&a, &[(dead_key, dead_id)]);
    assert!(
        !a.state().internet_membership(dead_id),
        "group rule must refuse here (no group bit)"
    );
    assert!(
        a.state().internet_text_way(dead_id),
        "ordinary-text way exists"
    );
    a.set_on(true).await;
    wait_passing("first note queued over internet way", &[&a], || {
        a.sent_count_to(dead_id) >= 1
    })
    .await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_with_dead_internet_contacts_sorting_first_on_both_phones() {
    // M2 (the owner's real case): five dead contacts WITH an internet way sort before
    // the live one on both phones; the live one is nearby. Nearby-first ordering must
    // pair the live contact in the first passes, not after the dead places expire.
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    let mut taken = std::collections::BTreeSet::new();
    let dead_a: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(b.id, &mut taken)).collect();
    let dead_b: Vec<(PublicKey, NodeId)> = (0..5).map(|_| dead_before(a.id, &mut taken)).collect();
    let mut a_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead_a.iter().map(|(key, _)| (*key, b.addr)).collect();
    a_contacts.push((b.key, b.addr));
    a.start_subset(&a_contacts, &[b.id]).await;
    let _epa = install_fake_internet_way(&a, &dead_a);
    let mut b_contacts: Vec<(PublicKey, std::net::SocketAddr)> =
        dead_b.iter().map(|(key, _)| (*key, a.addr)).collect();
    b_contacts.push((a.key, a.addr));
    b.start_subset(&b_contacts, &[a.id]).await;
    let _epb = install_fake_internet_way(&b, &dead_b);
    a.set_on(true).await;
    b.set_on(true).await;
    let mut passes = 0;
    while !(a.taking(b.id) && b.taking(a.id)) && passes < 15 {
        a.pass().await;
        b.pass().await;
        passes += 1;
        sleep(Duration::from_millis(30)).await;
    }
    assert!(
        a.taking(b.id) && b.taking(a.id),
        "live pair did not form in the first minutes behind dead internet contacts"
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owed_answer_survives_first_note_expiry_and_expired_answer_retries() {
    // H3: B's `on` arrives while A's first note is still in flight; when that first
    // note expires, the owed answer goes out next pass (no retry wait). When the
    // answer itself later expires, it retries only after the delay (24 h lifetime
    // plus the delay: no fast loop).
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    let release = pause_outbox_worker(&a).await;
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("B's on to reach A", &[&a, &b], || {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .pairs
            .get(&b.id)
            .is_some_and(|p| p.need_on && p.on_answer && p.pending_on.is_some())
    })
    .await;
    // Expire A's in-flight first note (outbox sweep at a fake day ahead).
    a.set_now_days(2, 3600);
    expire_outbox_at(&a).await;
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).expect("pair");
        // The owed answer queued in the very pass that expired the first note:
        // pending is now that answer, with no retry wait in front of it.
        assert!(
            pair.pending_on.is_some() && pair.pending_on_answer,
            "owed answer not queued on expiry: need_on={} on_answer={} pending={} next={:?} we_on={}",
            pair.need_on,
            pair.on_answer,
            pair.pending_on.is_some(),
            pair.on_next_try_ms,
            pair.we_on
        );
        assert!(pair.on_next_try_ms.is_none(), "owed answer must not wait");
    }
    // Second half, worker still held: the answer itself expires (24 h) undelivered,
    // waits the retry delay, and is then tried again — proven by the retry queueing.
    a.set_now_days(4, 3600);
    expire_outbox_at(&a).await;
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).expect("pair");
        assert!(
            pair.pending_on.is_none() && pair.need_on && pair.on_answer,
            "expired answer must be owed again: need_on={} on_answer={} pending={}",
            pair.need_on,
            pair.on_answer,
            pair.pending_on.is_some()
        );
        assert!(
            pair.on_next_try_ms
                .is_some_and(|at| at > a.state().check.now()),
            "expired answer must wait the retry delay"
        );
    }
    let queued_at_expiry = a.sent_count_to(b.id);
    a.pass().await;
    assert_eq!(
        a.sent_count_to(b.id),
        queued_at_expiry,
        "expired answer resent at once (fast loop)"
    );
    a.set_now_days(4, 3600 + 2 * 3600 + 120);
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).expect("pair");
        assert!(
            pair.pending_on.is_some() && pair.pending_on_answer,
            "expired answer was not tried again after the delay"
        );
    }
    assert_eq!(a.sent_count_to(b.id), queued_at_expiry + 1);
    release.notify_one();
    wait_passing("the retried answer to pair both", &[&a, &b], || {
        a.taking(b.id) && b.taking(a.id)
    })
    .await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_first_note_shows_waiting_retry_not_waiting_delivery() {
    // Low: during the retry wait nothing is on its way, so the state is
    // `waiting_retry`; after the wait a fresh note is queued (`waiting_delivery`).
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    let release = pause_outbox_worker(&a).await;
    a.set_on(true).await;
    // Two days on: after 23:00 UTC the note's two real hours reach past 01:00 of the next.
    a.set_now_days(2, 3600);
    expire_outbox_at(&a).await;
    a.pass().await;
    assert_eq!(
        people_state(&a, b.id).as_deref(),
        Some("waiting_retry"),
        "retry wait must show waiting_retry"
    );
    a.set_now_days(2, 3600 + 2 * 3600 + 120);
    a.pass().await;
    assert_eq!(
        people_state(&a, b.id).as_deref(),
        Some("waiting_delivery"),
        "queued retry must show waiting_delivery"
    );
    release.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_on_cancels_waiting_off_notes() {
    // Low: an `off` queued while off (worker held) is cancelled when the switch
    // turns back on, so it cannot land after the fresh `on`.
    let (mut a, mut b) = pair_nodes().await;
    form_pair(&a, &b).await;
    let release = pause_outbox_worker(&a).await;
    a.set_on(false).await;
    // The `off` send runs in a pass after the switch-off pass; give it a pass, then
    // capture the waiting row id.
    a.pass().await;
    let off_id = {
        let inner = a.state().check.inner.lock().unwrap();
        inner
            .stored
            .off_waiting
            .values()
            .copied()
            .next()
            .expect("an off note waiting")
    };
    a.set_on(true).await;
    let state = a
        .state()
        .outbox
        .lock()
        .unwrap()
        .check_entry_infos()
        .get(&off_id)
        .map(|info| format!("{:?}", info.state));
    assert!(
        state.is_none() || state.as_deref() == Some("Cancelled"),
        "waiting off cancelled at turn-on (state: {state:?})"
    );
    release.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_note_past_real_lifetime_expires_even_unconfirmed_or_queued() {
    // H2: a pending note whose outbox row is past its lifetime by the real clock
    // expires in the pass (here: queued 1 ms, worker held), freeing its place.
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    let release = pause_outbox_worker(&a).await;
    a.set_on(true).await;
    // Point the pending record at a fresh row queued with a 1 ms real lifetime
    // (worker held, so it never leaves), then let that lifetime pass.
    let message_id = a
        .state()
        .check_queue(b.id, wire_text("on", "23456789", false, None, None), 1000)
        .await
        .unwrap();
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let today = day_string(a.state().check.now(), 0);
        let pair = inner.stored.pairs.get_mut(&b.id).expect("pair");
        pair.pending_on = Some(PendingSend {
            message_id,
            day: today,
            queued_ms: a.state().check.now(),
        });
        pair.pending_on_answer = false;
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    sleep(Duration::from_millis(1100)).await;
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).expect("pair");
        assert!(
            pair.pending_on.is_none() && pair.need_on,
            "pending note past real lifetime must expire"
        );
    }
    release.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn way_appearing_clears_retry_wait_and_far_next_try_is_ignored() {
    // Lows: any way appearing (here an internet way, no nearby route) clears the
    // retry wait at once; a next-try time far beyond the retry delay (clock
    // corrected) is ignored instead of blocking for days.
    let mut a = TestNode::new("A");
    let mut b = TestNode::new("B");
    a.start_subset(&[(b.key, b.addr)], &[]).await;
    b.start(&[(a.key, a.addr)]).await;
    let ep = install_fake_internet_way(&a, &[(b.key, b.id)]);
    a.set_now_today(3600);
    a.set_on(true).await;
    wait_passing("first note queued over internet way", &[&a], || {
        a.sent_count_to(b.id) >= 1
    })
    .await;
    let release = pause_outbox_worker(&a).await;
    // Expire the first note: retry wait until 03:00 of the fake day two days on. (The next
    // day is too early: after 23:00 UTC the note's two real hours reach past its 01:00.)
    a.set_now_days(2, 3600);
    expire_outbox_at(&a).await;
    a.pass().await;
    let queued_before = a.sent_count_to(b.id);
    // The way disappears, then reappears before the wait ends: retry at once.
    drop(ep);
    a.pass().await;
    assert_eq!(a.sent_count_to(b.id), queued_before, "queued with no way");
    let _ep2 = install_fake_internet_way(&a, &[(b.key, b.id)]);
    a.pass().await;
    assert!(
        a.sent_count_to(b.id) > queued_before,
        "way appearing did not clear the retry wait"
    );
    release.notify_one();
    // Far-future next-try (clock corrected) is ignored: expire the retry, stamp a
    // next-try a month ahead, and the next pass still queues.
    let release2 = pause_outbox_worker(&a).await;
    a.set_now_days(3, 3600);
    expire_outbox_at(&a).await;
    a.pass().await;
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get_mut(&b.id).expect("pair");
        pair.pending_on = None;
        pair.need_on = true;
        pair.we_on = false;
        pair.on_next_try_ms = Some(a.state().check.now() + 30 * 86_400_000);
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).expect("pair");
        assert!(
            pair.pending_on.is_some(),
            "far-future next-try blocked the retry"
        );
    }
    release2.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answer_queues_even_when_daily_attempts_are_used_up() {
    // Six first notes go out and expire within one day (every four hours: two hours of
    // lifetime, two of waiting). Then the contact's `on` arrives: our answer is queued in
    // the next pass, over the daily limit.
    let (mut a, mut b) = pair_nodes().await;
    let release = pause_outbox_worker(&a).await;
    a.set_now_days(2, 0);
    a.set_on(true).await;
    for n in 0..u64::from(MAX_ON_ATTEMPTS_PER_DAY) {
        a.set_now_days(2, n * 4 * 3600);
        a.pass().await;
        assert_eq!(a.sent_count_to(b.id), n as usize + 1);
        a.set_now_days(2, n * 4 * 3600 + 2 * 3600);
        expire_outbox_at(&a).await;
        a.pass().await;
    }
    let pair =
        |node: &TestNode| node.state().check.inner.lock().unwrap().stored.pairs[&b.id].clone();
    assert_eq!(pair(&a).on_attempts_today, MAX_ON_ATTEMPTS_PER_DAY);
    assert!(pair(&a).pending_on.is_none());
    b.set_on(true).await;
    wait_for("B's on to reach A", || pair(&a).peer_on).await;
    a.pass().await;
    assert!(
        pair(&a).pending_on.is_some() && pair(&a).pending_on_answer,
        "answer stopped by the daily limit"
    );
    release.notify_one();
    a.stop().await;
    b.stop().await;
}

/// The node's own check loop runs passes beside the test's steps: one that began before the
/// test moved the clock or gave the node a way can end after it, and then sends with half of the
/// old state. This stops the loop's passes, after one that is running.
async fn hold_check_loop(node: &TestNode) {
    node.state().check.loop_held.store(true, Ordering::Relaxed);
    drop(node.state().check.pass_lock.lock().await);
}

/// A node, switched on, with `dead` contacts sorting before one live contact and its outbox
/// held still. Either the live contact or all the dead ones were heard from. The only way
/// to them (internet) appears last, so the next pass is the first that can send.
async fn internet_only_with_dead(
    dead: usize,
    live_heard: bool,
) -> (
    TestNode,
    NodeId,
    std::sync::Arc<crate::internet::endpoint::Endpoint>,
    Arc<Notify>,
) {
    let mut a = TestNode::new("A");
    let live = Identity::generate().unwrap();
    let mut taken = std::collections::BTreeSet::new();
    let mut all: Vec<(PublicKey, NodeId)> = (0..dead)
        .map(|_| dead_before(live.id(), &mut taken))
        .collect();
    all.push((live.public_key(), live.id()));
    let contacts: Vec<_> = all.iter().map(|(key, _)| (*key, a.addr)).collect();
    a.start_subset(&contacts, &[]).await;
    hold_check_loop(&a).await;
    let release = pause_outbox_worker(&a).await;
    a.set_now_days(2, 3600);
    a.set_on(true).await;
    {
        // After the switch: turning on empties the check's own log.
        let mut inner = a.state().check.inner.lock().unwrap();
        let at_ms = crate::outbox::now_ms().unwrap();
        for (_, id) in all
            .iter()
            .filter(|(_, id)| (*id == live.id()) == live_heard)
        {
            inner.stored.got.push(GotRow {
                from: *id,
                from_tester: "23456789".into(),
                seq: 1,
                at_ms,
                day: day_string(at_ms, 0),
                reported: false,
            });
        }
    }
    let ep = install_fake_internet_way(&a, &all);
    (a, live.id(), ep, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_heard_live_contact_gets_its_first_note_within_four_hours() {
    // Eight dead contacts, all heard from in the past and sorting first, take the four
    // places twice. After four hours the first four could go again, but the live contact
    // has had no attempt today, so it goes before them.
    let (mut a, live, _ep, release) = internet_only_with_dead(8, false).await;
    a.pass().await;
    assert_eq!(a.sent_count_to(live), 0);
    for hours in [2, 4] {
        a.set_now_days(2, 3600 + hours * 3600);
        expire_outbox_at(&a).await;
        a.pass().await;
    }
    assert_eq!(
        a.sent_count_to(live),
        1,
        "live contact starved by dead ones"
    );
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recently_heard_live_contact_gets_its_first_note_at_once() {
    let (mut a, live, _ep, release) = internet_only_with_dead(5, true).await;
    a.pass().await;
    assert_eq!(a.sent_count_to(live), 1, "live contact behind dead ones");
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heard_from_is_worked_out_only_for_a_first_note_to_order() {
    let (mut a, mut b) = pair_nodes().await;
    let scans = |node: &TestNode| node.state().check.heard_scans.load(Ordering::Relaxed);
    a.set_now_today(3600);
    a.pass().await;
    assert_eq!(scans(&a), 0, "worked out while the switch is off");
    a.set_on(true).await;
    wait_passing("A's note delivered with no answer", &[&a], || {
        people_state(&a, b.id).as_deref() == Some("waiting_answer")
    })
    .await;
    let before = scans(&a);
    assert!(before > 0);
    // B never answers: nothing to send to it for the rest of the day.
    for _ in 0..3 {
        a.pass().await;
    }
    assert_eq!(scans(&a), before, "worked out with no first note to order");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_answers_wait_at_once() {
    assert_eq!(
        MAX_WAITING_ANSWERS + MAX_WAITING_FIRST_ON + MAX_WAITING_PROBES,
        14
    );
    let mut a = TestNode::new("A");
    let contacts: Vec<_> = (0..6)
        .map(|_| (Identity::generate().unwrap().public_key(), a.addr))
        .collect();
    a.start_subset(&contacts, &[]).await;
    a.set_on(true).await;
    for pair in a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .pairs
        .values_mut()
    {
        pair.peer_on = true;
        pair.need_on = true;
        pair.on_answer = true;
    }
    a.pass().await;
    let waiting = {
        let inner = a.state().check.inner.lock().unwrap();
        State::waiting_answer_count(&inner.stored)
    };
    assert_eq!(waiting, 5);
    a.stop().await;
}

// --- manual "Send a test message now" (D-101) -----------------------------------------------

fn person_row(node: &TestNode, peer: NodeId) -> Value {
    let status = node.node().check_status();
    status["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(peer))
        .cloned()
        .unwrap_or_else(|| panic!("missing peer {peer} in {status}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_queues_probe_with_present_planned_and_by_button() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(1_000);
    b.set_now_today(1_000);
    form_pair(&a, &b).await;
    let now = a.state().check.now();
    let expected_planned = secs_on(&day_string(now, 0), now, 0).max(0) as u64;
    let a_tester = a.node().check_status()["tester"]
        .as_str()
        .unwrap()
        .to_owned();

    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"], json!([b.id]));
    assert_eq!(reply["later"], json!([]));
    assert_eq!(reply["still_waiting"], json!([]));
    assert_eq!(reply["not_sent"], json!([]));
    assert_eq!(reply["next_press_ms"], json!(now + TEST_NOW_COOLDOWN_MS));

    let (msg_id, seq, planned) = {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner
            .stored
            .sent
            .iter()
            .find(|r| r.peer == b.id && r.by.as_deref() == Some("button"))
            .expect("button sent row");
        assert_eq!(row.by.as_deref(), Some("button"));
        assert!(row.seq >= BUTTON_SEQ_BASE, "seq={}", row.seq);
        assert_eq!(row.planned, expected_planned);
        assert_eq!(row.queued_ms, now);
        (row.message_id, row.seq, row.planned)
    };

    // Wire JSON matches the 0.3.15–0.3.17 probe format with no button-only fields.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldWireMsg {
        kind: String,
        #[serde(default)]
        tester: Option<String>,
        #[serde(default)]
        answer: Option<bool>,
        #[serde(default)]
        seq: Option<u64>,
        #[serde(default)]
        planned: Option<u64>,
        #[serde(default)]
        pad: Option<String>,
    }
    let wire = wire_text("probe", &a_tester, false, Some(seq), Some(planned));
    let wire_val: Value = serde_json::from_str(&wire).unwrap();
    assert!(wire_val.get("by").is_none(), "{wire_val}");
    let old: OldWireMsg = serde_json::from_str(&wire).unwrap();
    assert_eq!(old.kind, "probe");
    assert_eq!(old.tester.as_deref(), Some(a_tester.as_str()));
    assert!(old.answer.is_none());
    assert_eq!(old.seq, Some(seq));
    assert_eq!(old.planned, Some(planned));
    let _ = old.pad;

    // Wait for delivery WITHOUT calling `a.pass()`, so the outbox entry is still present
    // and `check_status()` reads the result from it.
    wait_for("button probe delivery over fixed route", || {
        let delivered = a
            .state()
            .outbox
            .lock()
            .unwrap()
            .check_entry_infos()
            .get(&msg_id)
            .is_some_and(|info| info.state == crate::outbox::DeliveryState::Delivered);
        let received = b
            .state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .got
            .iter()
            .any(|row| row.from == a.id && row.seq == seq);
        delivered && received
    })
    .await;

    let person = person_row(&a, b.id);
    let test = &person["test"];
    assert_eq!(test["started_ms"], json!(now), "{test}");
    assert_eq!(test["stage"], json!("arrived"), "{test}");
    assert_eq!(test["over"], json!("other"), "{test}");
    assert!(test["took_ms"].is_number(), "{test}");
    assert!(test["error"].is_null(), "{test}");

    // Finalise on today's clock, then roll to tomorrow so the report picks up the row.
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner
            .stored
            .sent
            .iter()
            .find(|r| r.message_id == msg_id)
            .unwrap();
        assert_eq!(row.result.as_deref(), Some("delivered"));
        assert_eq!(row.over.as_deref(), Some("other"));
    }
    a.set_now_days(1, 1_000);
    let report = find_report_with_sent_seq(&a, seq).await;
    let rrow = report["sent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["seq"] == json!(seq))
        .unwrap_or_else(|| panic!("{report}"));
    assert_eq!(rrow["by"], json!("button"));
    assert_eq!(rrow["over"], json!("other"));

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_cooldown_and_backwards_clock() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(1_000);
    b.set_now_today(1_000);
    form_pair(&a, &b).await;
    let release = pause_outbox_worker(&a).await;
    let t0 = a.state().check.now();

    let first = a.node().check_test_now().await.unwrap();
    assert_eq!(first["sent"], json!([b.id]));
    assert_eq!(first["next_press_ms"], json!(t0 + TEST_NOW_COOLDOWN_MS));

    a.state().check.set_now(t0 + TEST_NOW_COOLDOWN_MS - 1);
    let err = a.node().check_test_now().await.unwrap_err();
    assert!(err.to_string().contains("cooldown"), "{err}");

    a.state().check.set_now(t0 + TEST_NOW_COOLDOWN_MS);
    let after_cooldown = a.node().check_test_now().await.unwrap();
    assert_eq!(after_cooldown["still_waiting"], json!([b.id]));
    assert_eq!(
        after_cooldown["next_press_ms"],
        json!(t0 + 2 * TEST_NOW_COOLDOWN_MS)
    );

    // Jumping the clock backwards below `last_test_now_ms` must not lock the cooldown.
    a.state().check.set_now(t0 + 10_000);
    let backwards = a.node().check_test_now().await.unwrap();
    assert_eq!(backwards["still_waiting"], json!([b.id]));
    assert_eq!(
        backwards["next_press_ms"],
        json!(t0 + 10_000 + TEST_NOW_COOLDOWN_MS)
    );

    // Cooldown resumes from the new backwards timestamp.
    a.state().check.set_now(t0 + 20_000);
    let err = a.node().check_test_now().await.unwrap_err();
    assert!(err.to_string().contains("cooldown"), "{err}");

    release.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_one_waiting_per_person_and_waiting_limit_drains() {
    let mut a = TestNode::new("A");
    let peers: Vec<TestNode> = (0..8).map(|i| TestNode::new(&format!("P{i}"))).collect();
    let refs: Vec<(PublicKey, std::net::SocketAddr)> =
        peers.iter().map(|p| (p.key, p.addr)).collect();
    a.start(&refs).await;
    let release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    let t0 = a.state().check.now();

    {
        let mut inner = a.state().check.inner.lock().unwrap();
        for p in &peers {
            let pair = inner.stored.pairs.entry(p.id).or_default();
            pair.we_on = true;
            pair.peer_on = true;
            pair.peer_off = false;
            pair.need_on = false;
            pair.pending_on = None;
            pair.peer_tester = Some("23456789".into());
        }
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }

    let first = a.node().check_test_now().await.unwrap();
    let sent_ids: Vec<NodeId> = first["sent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    let later_ids: Vec<NodeId> = first["later"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    assert_eq!(sent_ids.len(), MAX_WAITING_PROBES);
    assert_eq!(later_ids.len(), 3);
    assert_eq!(first["still_waiting"], json!([]));
    assert_eq!(first["not_sent"], json!([]));

    for id in &sent_ids {
        let row = person_row(&a, *id);
        assert_eq!(row["test"]["started_ms"], json!(t0));
        assert_eq!(row["test"]["stage"], json!("not_sent"));
    }
    for id in &later_ids {
        let row = person_row(&a, *id);
        assert_eq!(row["test"]["started_ms"], json!(t0));
        assert_eq!(row["test"]["stage"], json!("not_sent"));
    }

    // Pressing again while all 8 are waiting/deferred puts all 8 in `still_waiting`.
    a.state().check.set_now(t0 + TEST_NOW_COOLDOWN_MS);
    let second = a.node().check_test_now().await.unwrap();
    assert_eq!(second["sent"], json!([]));
    assert_eq!(second["later"], json!([]));
    assert_eq!(second["still_waiting"].as_array().unwrap().len(), 8);
    assert_eq!(a.state().check.inner.lock().unwrap().stored.sent.len(), 5);

    // Cancel one waiting probe and run a pass: one `later` contact drains with original `started_ms`.
    let cancel_msg_id = a.state().check.inner.lock().unwrap().stored.sent[0].message_id;
    let real_now = crate::outbox::now_ms().unwrap();
    a.state()
        .outbox
        .lock()
        .unwrap()
        .cancel_app(&check_channel(), cancel_msg_id, real_now)
        .unwrap();
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert_eq!(inner.stored.sent.len(), 6);
        let drained = inner
            .stored
            .sent
            .iter()
            .find(|r| r.peer == later_ids[0])
            .expect("first later contact drained");
        assert_eq!(drained.by.as_deref(), Some("button"));
        assert_eq!(drained.queued_ms, t0);
        assert_eq!(drained.seq, BUTTON_SEQ_BASE);
        assert_eq!(
            inner.stored.later_button,
            BTreeMap::from([(later_ids[1], t0), (later_ids[2], t0)])
        );
    }

    // Switching off drops what waits and the press itself.
    a.set_on(false).await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.later_button.is_empty());
        assert!(inner.stored.last_button_press_ms.is_none());
    }

    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_does_not_disturb_daily_programme() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(1_000);
    b.set_now_today(1_000);
    form_pair(&a, &b).await;

    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"], json!([b.id]));
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).unwrap();
        assert_eq!(pair.next_seq, 0);
        assert_eq!(pair.prog_mask, 0);
        assert_eq!(pair.button_next_seq, 1);
        assert!(
            !inner
                .stored
                .sent
                .iter()
                .any(|r| r.result.as_deref() == Some("skipped"))
        );
    }

    wait_passing("button probe to deliver", &[&a, &b], || {
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .any(|r| r.by.as_deref() == Some("button") && r.result.as_deref() == Some("delivered"))
    })
    .await;

    // Move past the end of window 0 (03:30 = 12_600 s), before window 1 (09:00 = 32_400 s).
    a.set_now_today(12_700);
    b.set_now_today(12_700);
    wait_passing("daily probe seq 0 to deliver", &[&a, &b], || {
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .any(|r| r.seq == 0 && r.result.as_deref() == Some("delivered"))
    })
    .await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let pair = inner.stored.pairs.get(&b.id).unwrap();
        assert_eq!(pair.next_seq, 1);
        assert_eq!(pair.prog_mask, 1);
        assert!(
            !inner
                .stored
                .sent
                .iter()
                .any(|r| r.result.as_deref() == Some("skipped"))
        );
        let daily = inner.stored.sent.iter().find(|r| r.seq == 0).unwrap();
        assert!(daily.by.is_none());
    }

    a.set_now_days(1, 1_000);
    let report = find_report_with_sent_seq(&a, 0).await;
    let sent = report["sent"].as_array().unwrap();
    let daily = sent.iter().find(|r| r["seq"] == json!(0)).unwrap();
    assert!(daily.get("by").is_none(), "{daily}");
    let btn = sent
        .iter()
        .find(|r| r["seq"] == json!(BUTTON_SEQ_BASE))
        .unwrap();
    assert_eq!(btn["by"], json!("button"));

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_check_status_people_states_last_and_no_disk_writes() {
    let mut a = TestNode::new("A");
    let p_taking = TestNode::new("taking");
    let p_taking2 = TestNode::new("taking2");
    let p_wait_ans = TestNode::new("wait_ans");
    let p_wait_del = TestNode::new("wait_del");
    let p_wait_retry = TestNode::new("wait_retry");
    let p_no_way_inet = TestNode::new("no_way_inet");
    let p_no_way_plain = TestNode::new("no_way_plain");
    let p_off = TestNode::new("off");
    let contacts = vec![
        (p_taking.key, p_taking.addr),
        (p_taking2.key, p_taking2.addr),
        (p_wait_ans.key, p_wait_ans.addr),
        (p_wait_del.key, p_wait_del.addr),
        (p_wait_retry.key, p_wait_retry.addr),
        (p_no_way_inet.key, p_no_way_inet.addr),
        (p_no_way_plain.key, p_no_way_plain.addr),
        (p_off.key, p_off.addr),
    ];
    let routed = [
        p_taking.id,
        p_taking2.id,
        p_wait_ans.id,
        p_wait_del.id,
        p_wait_retry.id,
        p_off.id,
    ];
    a.start_subset(&contacts, &routed).await;
    assert_eq!(a.node().check_status()["people"], json!([]));

    let release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    let now = a.state().check.now();
    let today = day_string(now, 0);
    let t_old = now - 60_000;

    let mut bindings = std::collections::BTreeSet::new();
    bindings.insert(p_no_way_inet.id);
    a.node().check_set_internet_bindings_for_test(bindings);

    let waiting_id = a
        .state()
        .check_queue(
            p_taking2.id,
            wire_text(
                "probe",
                "23456789",
                false,
                Some(BUTTON_SEQ_BASE),
                Some(1_000),
            ),
            PROBE_TTL_MS,
        )
        .await
        .unwrap();

    // Hold `pass_lock` before the state is written: the background check loop must neither change it
    // nor write `.check/state.json` between reads; this also proves `check_status()` never waits on it.
    let _pass_guard = a.state().check.pass_lock.lock().await;
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let stored = &mut inner.stored;
        let p = stored.pairs.entry(p_taking.id).or_default();
        p.we_on = true;
        p.peer_on = true;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;
        p.peer_tester = Some("23456789".into());

        let p = stored.pairs.entry(p_taking2.id).or_default();
        p.we_on = true;
        p.peer_on = true;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;
        p.peer_tester = Some("23456789".into());
        p.waiting_probe = Some(waiting_id);
        p.button_test_ms = Some(t_old);

        let p = stored.pairs.entry(p_wait_ans.id).or_default();
        p.we_on = true;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;

        let p = stored.pairs.entry(p_wait_del.id).or_default();
        p.we_on = false;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = Some(PendingSend {
            message_id: Uuid::new_v4(),
            day: today.clone(),
            queued_ms: now,
        });

        let p = stored.pairs.entry(p_wait_retry.id).or_default();
        p.we_on = false;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = true;
        p.pending_on = None;
        p.on_next_try_ms = Some(now + 60_000);
        p.on_attempt_day.clone_from(&today);
        p.on_attempts_today = 0;

        let p = stored.pairs.entry(p_no_way_inet.id).or_default();
        p.we_on = false;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = true;
        p.pending_on = None;

        let p = stored.pairs.entry(p_no_way_plain.id).or_default();
        p.we_on = false;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = true;
        p.pending_on = None;

        let p = stored.pairs.entry(p_off.id).or_default();
        p.peer_off = true;
        p.pending_on = None;

        // Older finished button test for p_taking (must populate `last` without `failure`,
        // and must NOT populate `test`: the newest press is not about it).
        stored.sent.push(SentRow {
            peer: p_taking.id,
            to_tester: "23456789".into(),
            seq: BUTTON_SEQ_BASE,
            planned: 940,
            queued_ms: t_old,
            day: today.clone(),
            message_id: Uuid::new_v4(),
            left_ms: Some(t_old + 100),
            over: Some("other".into()),
            internet_ms: None,
            receipt_ms: Some(t_old + 500),
            tries: 1,
            last_error: Some("connect_failed".into()),
            result: Some("delivered".into()),
            reported: false,
            by: Some("button".into()),
        });
        // Older still-waiting button probe for p_taking2 (MUST still appear in `test`).
        stored.sent.push(SentRow {
            peer: p_taking2.id,
            to_tester: "23456789".into(),
            seq: BUTTON_SEQ_BASE,
            planned: 940,
            queued_ms: t_old,
            day: today,
            message_id: waiting_id,
            left_ms: None,
            over: None,
            internet_ms: None,
            receipt_ms: None,
            tries: 0,
            last_error: None,
            result: None,
            reported: false,
            by: Some("button".into()),
        });
        stored.last_button_press_ms = Some(now);
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }

    let state_path = CheckState::path_for(&a.dir.join("control.sock")).unwrap();
    let bytes_before = std::fs::read(&state_path).unwrap();
    let mtime_before = std::fs::metadata(&state_path).unwrap().modified().unwrap();
    sleep(Duration::from_millis(50)).await;

    let taking = person_row(&a, p_taking.id);
    assert_eq!(taking["state"], json!("taking_part"));
    assert_eq!(
        taking["last"],
        json!({
            "at_ms": t_old,
            "over": "other",
            "took_ms": 500,
            "result": "delivered",
        })
    );
    assert!(taking["last"].get("failure").is_none());
    assert!(taking["test"].is_null(), "{taking}");

    let taking2 = person_row(&a, p_taking2.id);
    assert_eq!(taking2["state"], json!("taking_part"));
    assert_eq!(taking2["test"]["started_ms"], json!(t_old), "{taking2}");
    assert_eq!(taking2["test"]["stage"], json!("not_sent"), "{taking2}");

    assert_eq!(
        person_row(&a, p_wait_ans.id)["state"],
        json!("waiting_answer")
    );
    assert_eq!(
        person_row(&a, p_wait_del.id)["state"],
        json!("waiting_delivery")
    );
    assert_eq!(
        person_row(&a, p_wait_retry.id)["state"],
        json!("waiting_retry")
    );

    let nw_inet = person_row(&a, p_no_way_inet.id);
    assert_eq!(nw_inet["state"], json!("no_way"));
    assert_eq!(nw_inet["internet_set_up"], json!(true));

    let nw_plain = person_row(&a, p_no_way_plain.id);
    assert_eq!(nw_plain["state"], json!("no_way"));
    assert_eq!(nw_plain["internet_set_up"], json!(false));

    assert_eq!(person_row(&a, p_off.id)["state"], json!("off"));

    let bytes_after = std::fs::read(&state_path).unwrap();
    let mtime_after = std::fs::metadata(&state_path).unwrap().modified().unwrap();
    assert_eq!(
        bytes_before, bytes_after,
        "check_status wrote .check/state.json"
    );
    assert_eq!(
        mtime_before, mtime_after,
        "check_status touched .check/state.json mtime"
    );

    drop(_pass_guard);
    release.notify_one();
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_reasks_waiting_answer_and_waiting_retry_within_limits() {
    let mut a = TestNode::new("A");
    let p_wait_ans = TestNode::new("wait_ans");
    let p_retry = TestNode::new("retry");
    let p_capped = TestNode::new("capped");
    let p_off = TestNode::new("off");
    let p_no_way = TestNode::new("no_way");
    let contacts = vec![
        (p_wait_ans.key, p_wait_ans.addr),
        (p_retry.key, p_retry.addr),
        (p_capped.key, p_capped.addr),
        (p_off.key, p_off.addr),
        (p_no_way.key, p_no_way.addr),
    ];
    a.start_subset(
        &contacts,
        &[p_wait_ans.id, p_retry.id, p_capped.id, p_off.id],
    )
    .await;
    let release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    let now = a.state().check.now();
    let today = day_string(now, 0);

    // Clear initial first `on`s so waiting_first starts at 0.
    {
        let real_now = crate::outbox::now_ms().unwrap();
        let mut outbox = a.state().outbox.lock().unwrap();
        outbox
            .cancel_waiting_for_app(&check_channel(), real_now)
            .unwrap();
        outbox
            .forget_finished_check_rows_except(&std::collections::BTreeSet::new())
            .unwrap();
    }
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let pairs = &mut inner.stored.pairs;

        let p = pairs.entry(p_wait_ans.id).or_default();
        p.we_on = true;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;
        p.on_attempt_day.clone_from(&today);
        p.on_attempts_today = 0;
        p.last_on_try_ms = Some(now - BUTTON_REASK_MS);

        let p = pairs.entry(p_retry.id).or_default();
        p.we_on = false;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = true;
        p.pending_on = None;
        p.on_next_try_ms = Some(now + 60_000);
        p.on_attempt_day.clone_from(&today);
        p.on_attempts_today = 1;
        p.last_on_try_ms = Some(now - BUTTON_REASK_MS);

        let p = pairs.entry(p_capped.id).or_default();
        p.we_on = true;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;
        p.on_attempt_day.clone_from(&today);
        p.on_attempts_today = MAX_ON_ATTEMPTS_PER_DAY;
        p.last_on_try_ms = Some(now - BUTTON_REASK_MS);

        let p = pairs.entry(p_off.id).or_default();
        p.peer_off = true;
        p.need_on = false;
        p.pending_on = None;
        // Long ago, so that only the `off` (and below the missing way) stops the question.
        p.last_on_try_ms = Some(now - BUTTON_REASK_MS);

        let p = pairs.entry(p_no_way.id).or_default();
        p.we_on = true;
        p.peer_on = false;
        p.peer_off = false;
        p.need_on = false;
        p.pending_on = None;
        p.last_on_try_ms = Some(now - BUTTON_REASK_MS);

        a.state().check.save_locked(&a.state().identity, &mut inner);
    }

    let before_ans = a.sent_count_to(p_wait_ans.id);
    let before_retry = a.sent_count_to(p_retry.id);
    let before_capped = a.sent_count_to(p_capped.id);
    let before_off = a.sent_count_to(p_off.id);
    let before_no_way = a.sent_count_to(p_no_way.id);

    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"], json!([]));
    assert_eq!(reply["not_sent"].as_array().unwrap().len(), 5);
    assert_eq!(a.sent_count_to(p_wait_ans.id), before_ans + 1);
    assert_eq!(a.sent_count_to(p_retry.id), before_retry + 1);
    assert_eq!(
        people_state(&a, p_wait_ans.id).as_deref(),
        Some("waiting_delivery")
    );
    assert_eq!(
        people_state(&a, p_retry.id).as_deref(),
        Some("waiting_delivery")
    );
    assert_eq!(a.sent_count_to(p_capped.id), before_capped);
    assert_eq!(
        people_state(&a, p_capped.id).as_deref(),
        Some("waiting_answer")
    );
    assert_eq!(a.sent_count_to(p_off.id), before_off);
    assert_eq!(a.sent_count_to(p_no_way.id), before_no_way);
    assert!(!a.state().check.inner.lock().unwrap().stored.pairs[&p_no_way.id].need_on);

    // Simulate delivered without answer and press again after 30 s (< 10 min): no re-ask.
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        for id in [p_wait_ans.id, p_retry.id] {
            let p = inner.stored.pairs.get_mut(&id).unwrap();
            p.pending_on = None;
            p.pending_on_answer = false;
            p.we_on = true;
            p.need_on = false;
            p.on_next_try_ms = None;
        }
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    a.state().check.set_now(now + TEST_NOW_COOLDOWN_MS);
    a.node().check_test_now().await.unwrap();
    assert_eq!(a.sent_count_to(p_wait_ans.id), before_ans + 1);
    assert_eq!(a.sent_count_to(p_retry.id), before_retry + 1);

    // After 10 minutes the button asks again.
    a.state().check.set_now(now + BUTTON_REASK_MS);
    a.node().check_test_now().await.unwrap();
    assert_eq!(a.sent_count_to(p_wait_ans.id), before_ans + 2);
    assert_eq!(a.sent_count_to(p_retry.id), before_retry + 2);

    release.notify_one();
    a.stop().await;

    // With 5 eligible contacts, at most MAX_WAITING_FIRST_ON (4) re-asks queue at once.
    let mut b = TestNode::new("B");
    let peers: Vec<TestNode> = (0..5).map(|i| TestNode::new(&format!("R{i}"))).collect();
    let refs: Vec<(PublicKey, std::net::SocketAddr)> =
        peers.iter().map(|p| (p.key, p.addr)).collect();
    b.start(&refs).await;
    let release_b = pause_outbox_worker(&b).await;
    b.set_now_today(1_000);
    b.set_on(true).await;
    let b_today = b.today();
    {
        let real_now = crate::outbox::now_ms().unwrap();
        let mut outbox = b.state().outbox.lock().unwrap();
        outbox
            .cancel_waiting_for_app(&check_channel(), real_now)
            .unwrap();
        outbox
            .forget_finished_check_rows_except(&std::collections::BTreeSet::new())
            .unwrap();
    }
    {
        let mut inner = b.state().check.inner.lock().unwrap();
        for p in &peers {
            let pair = inner.stored.pairs.entry(p.id).or_default();
            pair.we_on = true;
            pair.peer_on = false;
            pair.peer_off = false;
            pair.need_on = false;
            pair.pending_on = None;
            pair.on_attempt_day.clone_from(&b_today);
            pair.on_attempts_today = 0;
            pair.last_on_try_ms = None;
        }
        b.state().check.save_locked(&b.state().identity, &mut inner);
    }
    b.node().check_test_now().await.unwrap();
    {
        let inner = b.state().check.inner.lock().unwrap();
        let queued = inner
            .stored
            .pairs
            .values()
            .filter(|pair| pair.pending_on.is_some())
            .count();
        assert_eq!(queued, MAX_WAITING_FIRST_ON);
    }
    release_b.notify_one();
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quick_internet_receipt_upgrades_other_without_inventing() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    let now = a.state().check.now();
    let day = day_string(now, 0);
    let peer: NodeId = "ab".repeat(32).parse().unwrap();

    let id_upgrade = Uuid::new_v4();
    let id_no_seen = Uuid::new_v4();
    let id_bt = Uuid::new_v4();
    let id_lan = Uuid::new_v4();
    let id_reported = Uuid::new_v4();
    let mk = |message_id: Uuid, over: &str, reported: bool| SentRow {
        peer,
        to_tester: "23456789".into(),
        seq: 1,
        planned: 1_000,
        queued_ms: now,
        day: day.clone(),
        message_id,
        left_ms: Some(1_000),
        over: Some(over.into()),
        internet_ms: None,
        receipt_ms: Some(now + 500),
        tries: 1,
        last_error: None,
        result: Some("delivered".into()),
        reported,
        by: Some("button".into()),
    };
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.sent.push(mk(id_upgrade, "other", false));
        inner.stored.sent.push(mk(id_no_seen, "other", false));
        inner.stored.sent.push(mk(id_bt, "bluetooth", false));
        inner.stored.sent.push(mk(id_lan, "lan", false));
        inner.stored.sent.push(mk(id_reported, "other", true));
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    a.state().check_internet_published(id_upgrade, 1);
    a.state().check_internet_published(id_bt, 1);
    a.state().check_internet_published(id_lan, 1);
    a.state().check_internet_published(id_reported, 1);

    a.pass().await;

    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = |id: Uuid| {
            inner
                .stored
                .sent
                .iter()
                .find(|r| r.message_id == id)
                .unwrap()
        };
        let up = row(id_upgrade);
        assert_eq!(up.over.as_deref(), Some("internet"));
        assert_eq!(up.internet_ms, Some(1_000));
        assert_eq!(up.left_ms, Some(1_000));

        let plain = row(id_no_seen);
        assert_eq!(plain.over.as_deref(), Some("other"));
        assert_eq!(plain.internet_ms, None);

        let bt = row(id_bt);
        assert_eq!(bt.over.as_deref(), Some("bluetooth"));
        assert_eq!(bt.internet_ms, None);

        let lan = row(id_lan);
        assert_eq!(lan.over.as_deref(), Some("lan"));
        assert_eq!(lan.internet_ms, None);

        let rep = row(id_reported);
        assert_eq!(rep.over.as_deref(), Some("other"));
        assert_eq!(rep.internet_ms, None);
    }

    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_now_real_delivery_over_nearby_links_and_mock_internet() {
    use pathweft_core::discovery::LinkKind;
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(1_000);
    b.set_now_today(1_000);
    form_pair(&a, &b).await;
    let mut clock = a.state().check.now();

    // Uses `Left::found` directly (there is no in-module discovery listener between TestNodes);
    // real two-node fixed route is covered in `test_now_queues_probe_with_present_planned_and_by_button`.
    for (kind, expected_over) in [
        (LinkKind::Ble, "bluetooth"),
        (LinkKind::Lan, "lan"),
        (LinkKind::DirectWifi, "lan"),
    ] {
        let release = pause_outbox_worker(&a).await;
        a.state().check.set_now(clock);
        let reply = a.node().check_test_now().await.unwrap();
        assert_eq!(reply["sent"], json!([b.id]));
        let msg_id = a
            .state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .sent
            .iter()
            .rev()
            .find(|r| r.peer == b.id && r.by.as_deref() == Some("button"))
            .unwrap()
            .message_id;
        let real_now = crate::outbox::now_ms().unwrap();
        {
            let mut outbox = a.state().outbox.lock().unwrap();
            let env_id = outbox
                .internet_rows()
                .find(|e| e.message_id() == msg_id)
                .unwrap()
                .packet
                .id;
            outbox.attempt(env_id, real_now, None).unwrap();
            assert!(
                outbox
                    .begin_transmission_over(
                        env_id,
                        real_now,
                        Some(crate::outbox::Left::found(real_now, kind, None)),
                    )
                    .unwrap()
            );
            // Move back to Queued (preserving in-memory `check_left`) so the real worker delivers it.
            outbox
                .unwritten(env_id, crate::outbox::Failure::ConnectFailed)
                .unwrap();
            outbox.set_next_attempt_ms(msg_id, real_now);
        }

        let mid = person_row(&a, b.id);
        assert_eq!(mid["test"]["stage"], json!("left"), "{mid}");
        assert_eq!(mid["test"]["over"], json!(expected_over), "{mid}");

        release.notify_one();
        a.state().outbox_wake.notify_one();
        wait_for("button probe delivery over recorded link kind", || {
            a.state()
                .outbox
                .lock()
                .unwrap()
                .check_entry_infos()
                .get(&msg_id)
                .is_some_and(|info| info.state == crate::outbox::DeliveryState::Delivered)
        })
        .await;

        let done = person_row(&a, b.id);
        assert_eq!(done["test"]["stage"], json!("arrived"), "{done}");
        assert_eq!(done["test"]["over"], json!(expected_over), "{done}");
        assert!(done["test"]["took_ms"].is_number(), "{done}");
        assert!(done["test"]["error"].is_null(), "{done}");

        a.pass().await;
        {
            let inner = a.state().check.inner.lock().unwrap();
            let row = inner
                .stored
                .sent
                .iter()
                .find(|r| r.message_id == msg_id)
                .unwrap();
            assert_eq!(row.result.as_deref(), Some("delivered"));
            assert_eq!(row.over.as_deref(), Some(expected_over));
        }
        clock += TEST_NOW_COOLDOWN_MS;
    }

    // Live `at_relay` stage while outbox entry is Unconfirmed and `internet_seen` has its id.
    let release = pause_outbox_worker(&a).await;
    a.state().check.set_now(clock);
    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"], json!([b.id]));
    let msg_id = a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .sent
        .iter()
        .rev()
        .find(|r| r.peer == b.id && r.by.as_deref() == Some("button"))
        .unwrap()
        .message_id;
    let real_now = crate::outbox::now_ms().unwrap();
    {
        let mut outbox = a.state().outbox.lock().unwrap();
        let env_id = outbox
            .internet_rows()
            .find(|e| e.message_id() == msg_id)
            .unwrap()
            .packet
            .id;
        outbox.attempt(env_id, real_now, None).unwrap();
        assert!(outbox.begin_transmission(env_id, real_now).unwrap());
        outbox
            .unconfirmed(env_id, crate::outbox::Failure::ReceiptTimeout)
            .unwrap();
    }
    let seen_secs = real_now / 1000;
    a.state().check_internet_published(msg_id, seen_secs);

    let at_relay = person_row(&a, b.id);
    assert_eq!(at_relay["test"]["stage"], json!("at_relay"), "{at_relay}");
    assert_eq!(at_relay["test"]["over"], json!("internet"), "{at_relay}");
    assert_eq!(
        at_relay["test"]["left_ms"],
        json!(seen_secs * 1000),
        "{at_relay}"
    );
    assert!(at_relay["test"]["took_ms"].is_null(), "{at_relay}");
    assert!(at_relay["test"]["error"].is_null(), "{at_relay}");

    release.notify_one();
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn button_report_respects_size_cap() {
    use base64::Engine as _;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    a.drain_reports().await;
    let now = a.state().check.now();
    let day = day_string(now, 0);
    let peer: NodeId = "ab".repeat(32).parse().unwrap();

    {
        let mut inner = a.state().check.inner.lock().unwrap();
        for i in 0..700u64 {
            inner.stored.sent.push(SentRow {
                peer,
                to_tester: "23456789".into(),
                seq: BUTTON_SEQ_BASE + i,
                planned: 1_000,
                queued_ms: now + i,
                day: day.clone(),
                message_id: Uuid::new_v4(),
                left_ms: Some(now + i),
                over: Some("other".into()),
                internet_ms: None,
                receipt_ms: Some(now + i + 5_000),
                tries: 1,
                last_error: None,
                result: Some("delivered".into()),
                reported: false,
                by: Some("button".into()),
            });
        }
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }

    assert_eq!(a.send_now_outcome().await, "made");
    let next = a.node().check_next_upload().await;
    assert_eq!(next["action"], json!("put"), "{next}");
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(next["bytes_base64"].as_str().unwrap())
        .unwrap();
    assert!(
        sealed.len() <= MAX_REPORT_BYTES,
        "sealed report exceeded cap: {}",
        sealed.len()
    );
    let plain = Identity::from_seed(OWNER_SEED)
        .unwrap()
        .open_anonymous(&sealed)
        .unwrap();
    let report: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(report["trimmed"], json!(true), "{report}");
    let sent = report["sent"].as_array().unwrap();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|row| row["by"] == json!("button")));

    a.stop().await;
}

/// Every contact takes part, with nothing waiting.
fn all_take_part(node: &TestNode) {
    let real_now = crate::outbox::now_ms().unwrap();
    {
        let mut outbox = node.state().outbox.lock().unwrap();
        outbox
            .cancel_waiting_for_app(&check_channel(), real_now)
            .unwrap();
        outbox
            .forget_finished_check_rows_except(&BTreeSet::new())
            .unwrap();
    }
    let mut inner = node.state().check.inner.lock().unwrap();
    for pair in inner.stored.pairs.values_mut() {
        *pair = Pair {
            we_on: true,
            peer_on: true,
            peer_tester: Some("23456789".into()),
            ..Pair::default()
        };
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_waiting_button_test_leaves_the_daily_window_due() {
    // One place short: five button tests wait and the sixth contact's daily probe comes due.
    let mut a = TestNode::new("A");
    let contacts: Vec<_> = (0..6)
        .map(|_| (Identity::generate().unwrap().public_key(), a.addr))
        .collect();
    a.start(&contacts).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"].as_array().unwrap().len(), MAX_WAITING_PROBES);
    assert_eq!(reply["later"].as_array().unwrap().len(), 1);

    // After the end of the first window: nothing is used up, shifted or logged as skipped.
    a.set_now_today(12_700);
    a.pass().await;
    let first = {
        let inner = a.state().check.inner.lock().unwrap();
        assert_eq!(inner.stored.sent.len(), MAX_WAITING_PROBES);
        assert!(inner.stored.sent.iter().all(SentRow::is_button));
        for pair in inner.stored.pairs.values() {
            assert_eq!((pair.next_seq, pair.prog_mask), (0, 0));
        }
        inner.stored.sent[0].message_id
    };

    // One test ends: the due daily probe gets the place, before the button test that waits.
    let real_now = crate::outbox::now_ms().unwrap();
    a.state()
        .outbox
        .lock()
        .unwrap()
        .cancel_app(&check_channel(), first, real_now)
        .unwrap();
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert_eq!(inner.stored.sent.len(), MAX_WAITING_PROBES + 1);
        let daily = inner.stored.sent.last().unwrap();
        assert!(!daily.is_button());
        assert_eq!((daily.seq, daily.result.as_deref()), (0, None));
        assert_eq!(inner.stored.later_button.len(), 1);
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn button_test_without_a_way_holds_no_place_and_ends_after_a_day() {
    let mut a = TestNode::new("A");
    let far = Identity::generate().unwrap().public_key();
    let id = far.node_id();
    a.start_subset(&[(far, a.addr)], &[]).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    let pressed = a.state().check.now();
    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["later"], json!([id]));
    assert!(
        a.state()
            .outbox
            .lock()
            .unwrap()
            .check_entry_infos()
            .is_empty()
    );
    let test = person_row(&a, id)["test"].clone();
    assert_eq!(test["stage"], json!("not_sent"), "{test}");
    assert_eq!(test["started_ms"], json!(pressed), "{test}");

    a.state().check.set_now(pressed + PROBE_TTL_MS);
    a.pass().await;
    let test = person_row(&a, id)["test"].clone();
    assert_eq!(test["stage"], json!("not_arrived"), "{test}");
    assert_eq!(test["error"], json!("no_route"), "{test}");
    assert_eq!(test["started_ms"], json!(pressed), "{test}");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_does_not_call_a_row_lost_that_was_queued_while_it_read() {
    // `check_status` reads the outbox before the check rows. A row queued in between has no
    // outbox entry there; it is waiting, not lost.
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(1_000);
    b.set_now_today(1_000);
    form_pair(&a, &b).await;
    let _release = pause_outbox_worker(&a).await;
    a.node().check_test_now().await.unwrap();
    let _pass = a.state().check.pass_lock.lock().await;
    a.state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .sent
        .last_mut()
        .unwrap()
        .message_id = Uuid::new_v4();
    assert_eq!(person_row(&a, b.id)["test"]["stage"], json!("not_sent"));
    drop(_pass);
    a.stop().await;
    b.stop().await;
}

/// Six people take part and the button has filled the five places: one test waits for a place.
async fn five_places_full(secs: u64) -> (TestNode, Arc<Notify>, u64) {
    let mut a = TestNode::new("A");
    let contacts: Vec<_> = (0..6)
        .map(|_| (Identity::generate().unwrap().public_key(), a.addr))
        .collect();
    a.start(&contacts).await;
    hold_check_loop(&a).await;
    let release = pause_outbox_worker(&a).await;
    a.set_now_today(secs);
    a.set_on(true).await;
    all_take_part(&a);
    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["sent"].as_array().unwrap().len(), MAX_WAITING_PROBES);
    assert_eq!(reply["later"].as_array().unwrap().len(), 1);
    let now = a.state().check.now();
    (a, release, now)
}

fn held_rows(node: &TestNode) -> Vec<SentRow> {
    let inner = node.state().check.inner.lock().unwrap();
    let held = |row: &&SentRow| row.last_error.as_deref() == Some("button_test_waiting");
    inner.stored.sent.iter().filter(held).cloned().collect()
}

fn cancel_row(node: &TestNode, id: Uuid) {
    let real_now = crate::outbox::now_ms().unwrap();
    let mut outbox = node.state().outbox.lock().unwrap();
    outbox.cancel_app(&check_channel(), id, real_now).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_held_by_button_tests_are_logged_once_when_the_day_ends() {
    // The next day, and an app that did not run for two days.
    for days in [1, 3] {
        let (mut a, _release, _) = five_places_full(1_000).await;
        a.set_now_today(12_700);
        let held_at = a.state().check.now();
        let day = day_string(held_at, 0);
        a.pass().await;
        a.pass().await;
        assert!(held_rows(&a).is_empty(), "the windows are still due");

        // Shortly after midnight: no window of the new day is due.
        let later = held_at - 12_700_000 + days * DAY_MS as u64 + 500_000;
        a.state().check.set_now(later);
        a.pass().await;
        a.pass().await;
        let check = |rows: Vec<SentRow>| {
            assert_eq!(rows.len(), 6, "one for each person, those in line too");
            let people: BTreeSet<NodeId> = rows.iter().map(|row| row.peer).collect();
            assert_eq!(people.len(), 6);
            for row in &rows {
                assert_eq!(row.result.as_deref(), Some("skipped"));
                assert_eq!((row.seq, &row.day, row.is_button()), (0, &day, false));
                assert_eq!(row.planned, planned_secs(&row.peer, &day, 0));
                assert!(row.queued_ms <= held_at - 12_700_000 + DAY_MS as u64);
            }
        };
        check(held_rows(&a));

        // The clock is set back to the old day and forward again: not logged twice.
        a.state().check.set_now(held_at);
        a.pass().await;
        a.state().check.set_now(later);
        a.pass().await;
        check(held_rows(&a));
        a.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_freed_place_sends_the_last_held_window_and_logs_the_earlier_one() {
    let (mut a, _release, _) = five_places_full(1_000).await;
    for secs in [12_700, 43_300] {
        a.set_now_today(secs);
        a.pass().await;
    }
    let first = a.state().check.inner.lock().unwrap().stored.sent[0].message_id;
    cancel_row(&a, first);
    a.pass().await;
    let held = held_rows(&a);
    assert_eq!(held.len(), 1);
    {
        let inner = a.state().check.inner.lock().unwrap();
        let sent = inner.stored.sent.last().unwrap();
        assert_eq!((sent.peer, sent.seq), (held[0].peer, 1));
        assert_eq!(sent.planned, planned_secs(&sent.peer, &sent.day, 1));
        assert_eq!(held[0].planned, planned_secs(&sent.peer, &sent.day, 0));
    }
    a.stop().await;
}

fn finished_row(peer: NodeId, seq: u64, queued_ms: u64) -> SentRow {
    SentRow {
        left_ms: Some(queued_ms),
        over: Some("other".into()),
        receipt_ms: Some(queued_ms + 5_000),
        last_error: None,
        result: Some("delivered".into()),
        by: (seq >= BUTTON_SEQ_BASE).then(|| "button".into()),
        ..SentRow::skipped(
            peer,
            "23456789".into(),
            seq,
            (day_string(queued_ms, 0), 1_000),
            queued_ms,
            "",
        )
    }
}

fn got_row(from: NodeId, seq: u64, at_ms: u64) -> GotRow {
    GotRow {
        from,
        from_tester: "23456789".into(),
        seq,
        at_ms,
        day: day_string(at_ms, 0),
        reported: false,
    }
}

#[test]
fn a_full_store_drops_rows_of_button_tests_first() {
    let peer: NodeId = "ab".repeat(32).parse().unwrap();
    let now = 1_800_000_000_000;
    let mut stored = Stored::fresh(peer);
    // The daily rows are the oldest; of the button rows, the received one is.
    for i in 0..MAX_ROWS as u64 - 3 {
        stored.sent.push(finished_row(peer, i, now + i));
    }
    stored.got.push(got_row(peer, 7, now));
    stored
        .got
        .push(got_row(peer, BUTTON_SEQ_BASE, now + 10_000));
    for i in 0..4 {
        let row = finished_row(peer, BUTTON_SEQ_BASE + i, now + 20_000 + i);
        stored.sent.push(row);
    }
    let buttons = |stored: &Stored| -> Vec<u64> {
        let rows = stored.sent.iter().filter(|row| row.is_button());
        rows.map(|row| row.seq - BUTTON_SEQ_BASE).collect()
    };
    stored.prune(now + 30_000);
    assert_eq!(stored.rows(), MAX_ROWS);
    assert_eq!(stored.got.len(), 1);
    assert_eq!(stored.got[0].seq, 7);
    assert_eq!(buttons(&stored), [2, 3]);
    // Without any left, the oldest daily row goes.
    stored.sent.retain(|row| !row.is_button());
    for i in 0..3 {
        stored.got.push(got_row(peer, 8 + i, now + 25_000));
    }
    stored.prune(now + 30_000);
    assert_eq!(stored.sent[0].seq, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_report_drops_rows_of_button_tests_first() {
    use base64::Engine as _;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    a.drain_reports().await;
    let now = a.state().check.now();
    let peer: NodeId = "ab".repeat(32).parse().unwrap();
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        for i in 0..20 {
            inner.stored.sent.push(finished_row(peer, i, now + i));
            inner.stored.got.push(got_row(peer, i, now + i));
        }
        for i in 0..400 {
            let seq = BUTTON_SEQ_BASE + i;
            inner
                .stored
                .sent
                .push(finished_row(peer, seq, now + 100 + i));
            inner.stored.got.push(got_row(peer, seq, now + 100 + i));
        }
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    assert_eq!(a.send_now_outcome().await, "made");
    let next = a.node().check_next_upload().await;
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(next["bytes_base64"].as_str().unwrap())
        .unwrap();
    let owner = Identity::from_seed(OWNER_SEED).unwrap();
    let report: Value = serde_json::from_slice(&owner.open_anonymous(&sealed).unwrap()).unwrap();
    assert_eq!(report["trimmed"], json!(true));
    for list in ["sent", "got"] {
        let rows = report[list].as_array().unwrap();
        let seqs: Vec<u64> = rows
            .iter()
            .map(|row| row["seq"].as_u64().unwrap())
            .collect();
        assert!((0..20).all(|seq| seqs.contains(&seq)), "{list}: {seqs:?}");
        // Of the button rows, the newest are left.
        let buttons: Vec<u64> = seqs
            .into_iter()
            .filter(|seq| *seq >= BUTTON_SEQ_BASE)
            .collect();
        let newest = BUTTON_SEQ_BASE + 399;
        assert!(buttons.len() < 400, "{list}");
        assert!(buttons.contains(&newest), "{list}");
        assert_eq!(newest - buttons[0] + 1, buttons.len() as u64, "{list}");
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_place_without_its_row_is_given_back() {
    let mut a = TestNode::new("A");
    let key = Identity::generate().unwrap().public_key();
    let id = key.node_id();
    a.start(&[(key, a.addr)]).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    // As an older version could store it: the place is taken and its row is gone.
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.pairs.get_mut(&id).unwrap().waiting_probe = Some(Uuid::new_v4());
        a.state().check.save_locked(&a.state().identity, &mut inner);
    }
    a.set_now_today(12_700);
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let row = inner.stored.sent.last().unwrap();
        assert_eq!((row.result.as_deref(), row.seq), (None, 0));
        let pair = &inner.stored.pairs[&id];
        assert_eq!(pair.waiting_probe, Some(row.message_id));
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_shows_the_test_that_waited_at_the_newest_press_until_the_next_one() {
    for daily in [true, false] {
        let mut a = TestNode::new("A");
        let key = Identity::generate().unwrap().public_key();
        let id = key.node_id();
        a.start(&[(key, a.addr)]).await;
        let _release = pause_outbox_worker(&a).await;
        a.set_now_today(1_000);
        a.set_on(true).await;
        all_take_part(&a);
        if daily {
            a.set_now_today(12_700);
            a.pass().await;
            assert_eq!(person_row(&a, id)["test"], Value::Null, "nothing pressed");
        } else {
            a.node().check_test_now().await.unwrap();
        }
        let started = a.state().check.now();
        let row_id = {
            let inner = a.state().check.inner.lock().unwrap();
            let row = inner.stored.sent.last().unwrap();
            assert_eq!(row.is_button(), !daily);
            row.message_id
        };

        a.state().check.set_now(started + 60_000);
        let reply = a.node().check_test_now().await.unwrap();
        assert_eq!(reply["still_waiting"], json!([id]));
        let test = person_row(&a, id)["test"].clone();
        assert_eq!(test["started_ms"], json!(started), "{test}");
        assert_eq!(test["stage"], json!("not_sent"), "{test}");

        // It ends after the press and stays to be seen.
        cancel_row(&a, row_id);
        a.pass().await;
        let test = person_row(&a, id)["test"].clone();
        assert_eq!(test["started_ms"], json!(started), "{test}");
        assert_eq!(test["stage"], json!("not_arrived"), "{test}");

        a.state().check.set_now(started + 120_000);
        let reply = a.node().check_test_now().await.unwrap();
        assert_eq!(reply["sent"], json!([id]));
        let test = person_row(&a, id)["test"].clone();
        assert_eq!(test["started_ms"], json!(started + 120_000), "{test}");
        a.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_test_in_line_for_a_place_never_says_that_there_is_no_way() {
    let (mut a, _release, pressed) = five_places_full(1_000).await;
    let in_line = *a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .later_button
        .keys()
        .next()
        .unwrap();
    let test = person_row(&a, in_line)["test"].clone();
    assert_eq!(test["stage"], json!("not_sent"), "{test}");
    assert_eq!(test["error"], json!("probe_places_full"), "{test}");

    a.state().check.set_now(pressed + PROBE_TTL_MS);
    a.pass().await;
    let test = person_row(&a, in_line)["test"].clone();
    assert_eq!(test["stage"], json!("not_arrived"), "{test}");
    assert_eq!(test["error"], json!("probe_places_full"), "{test}");
    a.stop().await;
}

/// The five that held the places end in the very pass that gives up on the sixth.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_test_that_waited_behind_places_freed_in_the_same_pass_found_them_full() {
    let (mut a, _release, pressed) = five_places_full(1_000).await;
    let (in_line, ids) = {
        let inner = a.state().check.inner.lock().unwrap();
        let stored = &inner.stored;
        (
            *stored.later_button.keys().next().unwrap(),
            stored
                .sent
                .iter()
                .map(|row| row.message_id)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(ids.len(), MAX_WAITING_PROBES);
    a.state().check.set_now(pressed + PROBE_TTL_MS);
    for id in ids {
        cancel_row(&a, id);
    }
    a.pass().await;
    let test = person_row(&a, in_line)["test"].clone();
    assert_eq!(test["stage"], json!("not_arrived"), "{test}");
    assert_eq!(test["error"], json!("probe_places_full"), "{test}");
    a.stop().await;
}

/// E-95: a way that appeared before the next pass is not "No free place".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_test_in_line_with_places_free_does_not_say_that_they_are_full() {
    let mut a = TestNode::new("A");
    let key = Identity::generate().unwrap().public_key();
    let id = key.node_id();
    a.start(&[(key, a.addr)]).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    let now = a.state().check.now();
    a.state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .later_button
        .insert(id, now);
    let test = person_row(&a, id)["test"].clone();
    assert_eq!(test["stage"], json!("not_sent"), "{test}");
    assert_eq!(test["error"], Value::Null, "{test}");
    a.stop().await;
}

/// E-95: the same at the end of the 24 hours, in the reason the report gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_test_given_up_with_places_free_does_not_report_them_as_full() {
    let mut a = TestNode::new("A");
    let key = Identity::generate().unwrap().public_key();
    let id = key.node_id();
    a.start(&[(key, a.addr)]).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    let now = a.state().check.now();
    a.state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .later_button
        .insert(id, now - PROBE_TTL_MS);
    a.pass().await;
    let reason = a.state().check.inner.lock().unwrap().stored.sent[0]
        .last_error
        .clone();
    assert_eq!(reason.as_deref(), Some("no_route"));
    a.stop().await;
}

/// E-95: a window that already has its row, sent, gets no "skipped" row when its day ends,
/// though a button test held it again after the clock went back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_already_sent_is_not_logged_as_held_too() {
    let mut a = TestNode::new("A");
    let key = Identity::generate().unwrap().public_key();
    let id = key.node_id();
    a.start(&[(key, a.addr)]).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(12_700);
    a.set_on(true).await;
    all_take_part(&a);
    a.pass().await;
    let sent = {
        let mut inner = a.state().check.inner.lock().unwrap();
        let stored = &mut inner.stored;
        let pair = stored.pairs.get_mut(&id).unwrap();
        // The windows that have gone out are held a second time.
        pair.held_mask = pair.prog_mask;
        assert_ne!(pair.held_mask, 0);
        stored.sent.len()
    };
    assert_eq!(sent, 1, "one row for the last window due");
    // Only that window has a row, so only that one is under test.
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let stored = &mut inner.stored;
        let planned = stored.sent[0].planned;
        let day = stored.sent[0].day.clone();
        let window = (0..WINDOWS.len())
            .find(|w| planned_secs(&id, &day, *w) == planned)
            .unwrap();
        stored.pairs.get_mut(&id).unwrap().held_mask = 1 << window;
    }
    a.set_now_days(1, 500);
    a.pass().await;
    assert!(held_rows(&a).is_empty(), "{sent}");
    a.stop().await;
}

/// E-95: a clock set back over midnight does not send a window that was logged as skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_logged_as_held_is_not_sent_when_the_clock_goes_back() {
    let (mut a, _release, _) = five_places_full(1_000).await;
    a.set_now_today(12_700);
    let held_at = a.state().check.now();
    let day = day_string(held_at, 0);
    a.pass().await;
    a.state()
        .check
        .set_now(held_at - 12_700_000 + DAY_MS as u64 + 500_000);
    a.pass().await;
    assert_eq!(held_rows(&a).len(), 6);
    let waiting: Vec<Uuid> = a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .sent
        .iter()
        .filter(|row| row.result.is_none())
        .map(|row| row.message_id)
        .collect();
    for id in waiting {
        cancel_row(&a, id);
    }
    a.pass().await;

    a.state().check.set_now(held_at);
    a.pass().await;
    a.pass().await;
    {
        let inner = a.state().check.inner.lock().unwrap();
        let again = inner
            .stored
            .sent
            .iter()
            .filter(|row| !row.is_button() && row.day == day)
            .filter(|row| row.last_error.as_deref() != Some("button_test_waiting"))
            .count();
        assert_eq!(again, 0, "sent after all");
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_button_test_that_cannot_be_queued_saves_nothing() {
    let mut a = TestNode::new("A");
    let key = Identity::generate().unwrap().public_key();
    let id = key.node_id();
    a.start(&[(key, a.addr)]).await;
    let _release = pause_outbox_worker(&a).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    all_take_part(&a);
    // The outbox takes no more of this channel.
    while a
        .state()
        .check_queue(id, "x".into(), PROBE_TTL_MS)
        .await
        .is_ok()
    {}
    let reply = a.node().check_test_now().await.unwrap();
    assert_eq!(reply["later"], json!([id]));
    a.pass().await;
    let path = CheckState::path_for(&a.dir.join("control.sock")).unwrap();
    let before = std::fs::read(&path).unwrap();
    a.pass().await;
    // Sealed with a fresh nonce each time, so any save changes the bytes.
    assert_eq!(before, std::fs::read(&path).unwrap());
    a.stop().await;
}

fn sorted_keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

/// What the report holds for each test message, arrival and phone event. A new
/// field needs a new text for the owner first: the question and both privacy pages
/// name what is sent. (The `direct` rows: direct_check_tests.rs.)
#[test]
fn every_sent_field_has_been_named() {
    let peer = Identity::generate().unwrap().id();
    let text = || Some("x".to_owned());
    let sent = SentRow {
        peer,
        to_tester: "Q8MZ41TA".to_owned(),
        seq: 1,
        planned: 1,
        queued_ms: 1,
        day: "2026-12-25".to_owned(),
        message_id: Uuid::nil(),
        left_ms: Some(1),
        over: text(),
        internet_ms: Some(1),
        receipt_ms: Some(1),
        tries: 1,
        last_error: text(),
        result: text(),
        reported: false,
        by: text(),
    };
    assert_eq!(
        sorted_keys(&sent_value(&sent, 0)),
        [
            "by", "day", "failure", "left", "over", "planned", "queued", "receipt", "result",
            "seq", "to", "tries",
        ]
    );
    let got = GotRow {
        from: peer,
        from_tester: "Q8MZ41TA".to_owned(),
        seq: 1,
        at_ms: 1,
        day: "2026-12-25".to_owned(),
        reported: false,
    };
    assert_eq!(
        sorted_keys(&got_value(&got, 0)),
        ["at", "day", "from", "seq"]
    );
    let phone = |internet: Option<String>| PhoneRow {
        at_ms: 1,
        day: "2026-12-25".to_owned(),
        event: "app_started".to_owned(),
        internet,
        reported: false,
    };
    assert_eq!(
        sorted_keys(&phone_value(&phone(None), 0)),
        ["at", "day", "event"]
    );
    assert_eq!(
        sorted_keys(&phone_value(&phone(text()), 0)),
        ["at", "day", "internet"]
    );
}

/// E-101: the values of an app version that was updated since the switch was turned on.
fn updated_values(utc_offset_secs: i32) -> DeviceValues {
    DeviceValues {
        utc_offset_secs,
        phone_model: Some("test phone".into()),
        android_version: Some("18".into()),
        app_version: Some("0.3.19".into()),
    }
}

fn stored_app(node: &TestNode) -> Option<String> {
    let inner = node.state().check.inner.lock().unwrap();
    inner.stored.device.app.clone()
}

/// E-101: a start brings the values of now. A report made before keeps the ones it was made
/// with, and the test number stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_renews_the_phone_values_and_leaves_the_queued_report() {
    // The start reads the real clock. A change of offset that moves the date ends a day and rightly
    // makes one more report, so the offset is one that keeps today's date.
    let now = crate::outbox::now_ms().unwrap();
    let (offset, text) = if day_string(now, 0) == day_string(now, 19_800) {
        (19_800, "+05:30")
    } else {
        (-19_800, "-05:30")
    };
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_on(true).await;
    let tester = a.node().check_status()["tester"].clone();
    a.stop().await;

    a.device = Some(updated_values(offset));
    a.start(&[]).await;
    assert_eq!(stored_app(&a).as_deref(), Some("0.3.19"));
    let status = a.node().check_status();
    assert_eq!(status["on"], true);
    assert_eq!(status["tester"], tester);
    let queued = a.drain_reports().await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["app"], "0.3.15");
    assert_eq!(queued[0]["android"], "17");
    assert_eq!(queued[0]["utc_offset"], "+00:00");

    a.set_now_days(2, 3600);
    a.pass().await;
    let next = a.drain_reports().await;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0]["app"], "0.3.19");
    assert_eq!(next[0]["android"], "18");
    assert_eq!(next[0]["utc_offset"], text);
    assert_eq!(next[0]["tester"], tester);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phone_values_are_not_stored_while_the_switch_is_off() {
    let mut a = TestNode::new("A");
    a.device = Some(updated_values(19_800));
    a.start(&[]).await;
    a.node().check_renew_device(updated_values(3600)).await;
    assert_eq!(stored_app(&a), None);
    let store = a.dir.join("control.sock.check/state.json");
    assert!(!store.exists(), "nothing is written");

    a.set_on(true).await;
    assert!(store.exists());
    // Just after midnight, switched off together with an offset that moves the date back.
    a.set_now_days(1, 600);
    a.node()
        .check_set(false, -3600, None, None, None, false)
        .await
        .unwrap();
    assert!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .windows_from
            .is_none()
    );
    a.node().check_renew_device(updated_values(3600)).await;
    assert_eq!(stored_app(&a).as_deref(), Some("0.3.15"));
    a.stop().await;
}

/// E-101: a new time zone that moves the date back runs no daily window a second time, and
/// the windows go on when the date is where it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_offset_neither_repeats_nor_loses_daily_windows() {
    let (a, b) = pair_nodes().await;
    form_pair(&a, &b).await;
    let rows = || {
        let inner = a.state().check.inner.lock().unwrap();
        inner.stored.sent.len()
    };
    // Tomorrow 12:30: the first two windows are due.
    a.set_now_days(1, 45_000);
    a.pass().await;
    let before = rows();
    assert!(before > 0);

    // Fifteen hours west it is yesterday evening there, with all its windows past.
    a.node().check_renew_device(updated_values(-54_000)).await;
    a.pass().await;
    assert_eq!(rows(), before, "no window of the day before runs again");
    a.node().check_renew_device(updated_values(0)).await;
    a.pass().await;
    assert_eq!(
        rows(),
        before,
        "nor one of today when the zone changes back"
    );

    // West again, and on until it is 22:00 of the same date there: the third window runs.
    a.node().check_renew_device(updated_values(-54_000)).await;
    a.pass().await;
    a.set_now_days(2, 46_800);
    a.pass().await;
    assert_eq!(rows(), before + 1);
    a.pass().await;
    assert_eq!(rows(), before + 1);
}

/// E-101: after a move west a finished test still shows how long it took.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_west_does_not_change_the_delay_of_a_finished_test() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(1_000);
    a.set_on(true).await;
    a.drain_reports().await;
    // Left at 02:30 and arrived at 04:30.
    a.set_now_today(16_200);
    let arrived = a.state().check.now();
    let day = day_string(arrived, 0);
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let left = arrived - 7_200_000;
        let mut row = SentRow::skipped(a.id, "PEER".into(), 1, (day, 9_000), left, "");
        row.result = Some("delivered".into());
        row.last_error = None;
        row.left_ms = Some(left);
        row.receipt_ms = Some(arrived);
        inner.stored.sent.push(row);
    }
    a.node().check_renew_device(updated_values(-8 * 3600)).await;
    a.set_now_days(2, 40_000);
    a.pass().await;
    let reports = a.drain_reports().await;
    let row = &reports.last().unwrap()["sent"][0];
    assert_eq!(row["queued"], 0, "{row}");
    assert_eq!(row["left"], 0, "{row}");
    assert_eq!(row["receipt"], 7_200, "{row}");
    a.stop().await;
}

/// E-101: a hold set while the clock was a day ahead goes when the clock is corrected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hold_from_a_clock_that_was_ahead_is_dropped() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_on(true).await;
    let held = || {
        let inner = a.state().check.inner.lock().unwrap();
        inner.stored.windows_from.is_some()
    };
    a.set_now_days(2, 600);
    a.node().check_renew_device(updated_values(-3600)).await;
    a.pass().await;
    assert!(held());
    a.set_now_days(1, 40_000);
    a.pass().await;
    assert!(!held());
    a.stop().await;
}

// --- testing telemetry (D-118) tests -----------------------------------------------------------

#[test]
fn telemetry_deny_unknown_fields_and_no_crash_message_field() {
    assert!(serde_json::from_str::<TelemetryInput>(r#"{"unknown_top": 1}"#).is_err());
    assert!(
        serde_json::from_str::<TelemetryInput>(r#"{"device": {"brand": "x", "extra": 1}}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<TelemetryInput>(
            r#"{"crashes": [{"at_ms": 1000, "kind": "kotlin_crash", "message": "secret"}]}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<TelemetryInput>(r#"{}"#).is_ok());
}

#[test]
fn telemetry_bounds_caps_allowlists_and_ascii_sanitization() {
    let mut store = TelemetryStore::default();
    let long_brand = format!("mot\norola\x07-{}", "x".repeat(60));
    let mut ble_errors = BTreeMap::new();
    for i in 0..25 {
        ble_errors.insert(format!("gatt_{i}!@#"), 2);
    }
    let day_ms = local_ms("2026-12-25", 3600, 0).unwrap();
    let mut crashes = Vec::new();
    for i in 0..20 {
        crashes.push(TelemetryCrashInput {
            at_ms: day_ms + i * 1000,
            kind: if i == 0 {
                "bad_kind".into()
            } else {
                "kotlin_crash".into()
            },
            name: Some(format!("Err\n{}\t{}", "A".repeat(100), i)),
            where_: Some(format!("pkg.Cls\x1b:{}", "B".repeat(120))),
            frames: (0..12)
                .map(|j| format!("org.estudely.pathweft.F{j}\n{}", "C".repeat(150)))
                .collect(),
        });
    }
    let mut exits = Vec::new();
    for i in 0..20 {
        exits.push(TelemetryExitInput {
            at_ms: day_ms + i * 1000,
            reason: if i == 0 {
                "made_up".into()
            } else {
                "low_memory".into()
            },
            importance: "foreground_service".into(),
        });
    }
    let mut marks = Vec::new();
    for i in 0..20 {
        marks.push(TelemetryMarkInput {
            at_ms: day_ms + i * 1000,
            tag: if i == 0 {
                "free_text".into()
            } else {
                "message_stuck".into()
            },
        });
    }
    let input = TelemetryInput {
        device: Some(TelemetryDeviceInput {
            brand: Some(long_brand),
            ..Default::default()
        }),
        health: Some(TelemetryHealthInput {
            standby_bucket: Some("invalid_bucket".into()),
            keep_running: Some("allowed".into()),
            free_storage: Some("lt500mb".into()),
            ram_peak_mb: Some(50),
            milestones: Some(TelemetryMilestonesInput {
                guide: Some("done".into()),
                ..Default::default()
            }),
            doze_entries_delta: Some(3),
            ..Default::default()
        }),
        radios: Some(TelemetryRadiosInput {
            ble_peak_links: Some(4),
            ble_errors: Some(ble_errors),
            ..Default::default()
        }),
        crashes,
        exits,
        marks,
        urgent: false,
    };
    assert!(store.ingest(input, 0));
    let brand = store.device.as_ref().unwrap().brand.as_deref().unwrap();
    assert!(brand.len() <= MAX_TELEMETRY_DEVICE_STR_CHARS);
    assert!(brand.chars().all(|c| c.is_ascii_graphic() || c == ' '));
    let health = store.health.as_ref().unwrap();
    assert_eq!(health.standby_bucket, None);
    assert_eq!(health.keep_running.as_deref(), Some("allowed"));
    assert_eq!(health.free_storage.as_deref(), Some("lt500mb"));
    assert_eq!(health.ram_peak_mb, Some(50));
    assert_eq!(health.doze_entries_delta, 3);
    assert_eq!(store.radios.ble_errors.len(), MAX_TELEMETRY_MAP_KEYS);
    assert!(
        store
            .radios
            .ble_errors
            .keys()
            .all(|k| k.len() <= MAX_TELEMETRY_KEY_CHARS && !k.contains('!'))
    );
    assert_eq!(store.crashes.len(), MAX_TELEMETRY_LIST_PER_DAY);
    assert!(store.crashes[0].name.as_deref().unwrap().len() <= MAX_TELEMETRY_CRASH_NAME_CHARS);
    assert!(store.crashes[0].where_.as_deref().unwrap().len() <= MAX_TELEMETRY_CRASH_WHERE_CHARS);
    assert_eq!(store.crashes[0].frames.len(), MAX_TELEMETRY_CRASH_FRAMES);
    assert!(store.crashes[0].frames[0].len() <= MAX_TELEMETRY_CRASH_FRAME_CHARS);
    assert_eq!(store.exits.len(), MAX_TELEMETRY_LIST_PER_DAY);
    assert_eq!(store.marks.len(), MAX_TELEMETRY_LIST_PER_DAY);
    // Max & additive merge check.
    let second = TelemetryInput {
        health: Some(TelemetryHealthInput {
            ram_peak_mb: Some(30),
            doze_entries_delta: Some(4),
            ..Default::default()
        }),
        radios: Some(TelemetryRadiosInput {
            ble_peak_links: Some(2),
            ..Default::default()
        }),
        ..Default::default()
    };
    store.ingest(second, 0);
    assert_eq!(store.health.as_ref().unwrap().ram_peak_mb, Some(50));
    assert_eq!(store.health.as_ref().unwrap().doze_entries_delta, 7);
    assert_eq!(store.radios.ble_peak_links, 4);
}

#[test]
fn telemetry_empty_report_omits_telemetry_key() {
    let store = TelemetryStore::default();
    let counters = TelemetryCounters::default();
    let engine = EngineSnapshot::default();
    let (value, _) = build_telemetry_report(
        &store,
        &counters,
        &engine,
        0,
        "2026-12-25",
        &TelemetrySnapshot::default(),
    );
    assert!(value.is_none());
}

#[test]
fn telemetry_16kib_trimming_order_marks_exits_crashes() {
    let mut store = TelemetryStore::default();
    for i in 0..10 {
        store.marks.push(TelemetryMark {
            at_ms: 1_766_650_000_000 + i,
            day: "2026-12-25".into(),
            tag: "message_stuck".into(),
            reported: false,
        });
        store.exits.push(TelemetryExit {
            at_ms: 1_766_650_000_000 + i,
            day: "2026-12-25".into(),
            reason: "low_memory".into(),
            importance: "foreground_service".into(),
            reported: false,
        });
    }
    for i in 0..25 {
        store.crashes.push(TelemetryCrash {
            at_ms: 1_766_650_000_000 + i,
            day: "2026-12-25".into(),
            kind: "kotlin_crash".into(),
            name: Some("java.lang.IllegalStateException".into()),
            where_: Some("org.estudely.pathweft.MainActivity.onResume:123".into()),
            frames: (0..8)
                .map(|j| format!("org.estudely.pathweft.Frame{j}:{}", "x".repeat(100)))
                .collect(),
            reported: false,
        });
    }
    let counters = TelemetryCounters::default();
    let engine = EngineSnapshot::default();
    let (value, _) = build_telemetry_report(
        &store,
        &counters,
        &engine,
        0,
        "2026-12-25",
        &TelemetrySnapshot::default(),
    );
    let value = value.unwrap();
    let bytes = serde_json::to_vec(&value).unwrap();
    assert!(
        bytes.len() <= MAX_TELEMETRY_REPORT_BYTES,
        "len={}",
        bytes.len()
    );
    // Marks and exits were trimmed before crashes.
    assert!(value.get("marks").is_none());
    assert!(value.get("exits").is_none());
    assert!(value.get("crashes").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_round_trip_ingest_urgent_seal_and_open() {
    use base64::Engine as _;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    // The fixed clock comes before the switch: otherwise the switch reports for the real day, and the pass it
    // wakes in the background builds an ordinary report for the test day ahead of the urgent one.
    let at_ms = local_ms("2026-12-25", 3661, 0).unwrap();
    a.state().check.set_now(at_ms);
    a.set_on(true).await;
    a.node().check_drain_waiting_reports_for_test();
    let reply = a
        .node()
        .check_ingest_telemetry(TelemetryInput {
            device: Some(TelemetryDeviceInput {
                brand: Some("motorola".into()),
                api: Some(37),
                play_services: Some(false),
                ..Default::default()
            }),
            marks: vec![TelemetryMarkInput {
                at_ms,
                tag: "message_stuck".into(),
            }],
            urgent: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(reply["urgent_ready"], json!(true), "{reply}");
    let next = a.node().check_next_upload().await;
    assert_eq!(next["action"], "put");
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(next["bytes_base64"].as_str().unwrap())
        .unwrap();
    let opened = Identity::from_seed(OWNER_SEED)
        .unwrap()
        .open_anonymous(&sealed)
        .unwrap();
    let report: Value = serde_json::from_slice(&opened).unwrap();
    assert_eq!(report["telemetry"]["device"]["brand"], "motorola");
    assert_eq!(report["telemetry"]["marks"][0]["day"], "2026-12-25");
    assert_eq!(report["telemetry"]["marks"][0]["at"], 3661);
    assert_eq!(report["telemetry"]["marks"][0]["tag"], "message_stuck");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_urgent_respects_on_and_limits() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    // Switch off: urgent returns false.
    let off = a
        .node()
        .check_ingest_telemetry(TelemetryInput {
            urgent: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(off["accepted"], json!(false));
    assert_eq!(off["urgent_ready"], json!(false));
    // Native panic while off is also ignored.
    a.state().check_record_native_panic("test_op");
    assert!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .telemetry
            .crashes
            .is_empty()
    );
    a.set_on(true).await;
    a.set_now_today(3600);
    // Invite link app delta accumulates across ingests and resets after sealing.
    let first_inv = a
        .node()
        .check_ingest_telemetry(TelemetryInput {
            health: Some(TelemetryHealthInput {
                milestones: Some(TelemetryMilestonesInput {
                    invite_link_app: Some(2),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(first_inv["accepted"], json!(true));
    let second_inv = a
        .node()
        .check_ingest_telemetry(TelemetryInput {
            health: Some(TelemetryHealthInput {
                milestones: Some(TelemetryMilestonesInput {
                    invite_link_app: Some(0),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            urgent: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(second_inv["accepted"], json!(true));
    assert_eq!(second_inv["urgent_ready"], json!(true));
    let inv_report = a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .last_report
        .clone()
        .unwrap();
    assert_eq!(
        inv_report["telemetry"]["health"]["milestones"]["invite_link_app"],
        json!(2)
    );
    assert_eq!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .telemetry
            .health
            .as_ref()
            .and_then(|h| h.milestones.as_ref())
            .and_then(|m| m.invite_link_app),
        Some(0)
    );
    // Hit 8 reports/day limit.
    {
        let mut inner = a.state().check.inner.lock().unwrap();
        let today = day_string(a.state().check.now(), 0);
        inner.stored.report_ids_used.insert(today.clone(), 8);
    }
    let over_daily = a
        .node()
        .check_ingest_telemetry(TelemetryInput {
            urgent: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(over_daily["urgent_ready"], json!(false));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_check_channel_excluded_from_message_counters() {
    let (mut a, mut b) = pair_nodes().await;
    a.set_now_today(3600);
    b.set_now_today(3600);
    form_pair(&a, &b).await;
    // Check pairing messages must NOT increment dm_sent / dm_delivered.
    assert_eq!(a.state().check.telemetry.dm_sent.load(Ordering::Relaxed), 0);
    assert_eq!(
        a.state()
            .check
            .telemetry
            .dm_delivered
            .load(Ordering::Relaxed),
        0
    );
    a.stop().await;
    b.stop().await;
}

// --- E-131: persistent message/relay counters and way mapping --------------------------------

fn test_left(over: crate::outbox::Over, hops: Option<[u8; 2]>) -> crate::outbox::Left {
    crate::outbox::Left {
        at_ms: 1,
        over,
        hops,
    }
}

fn open_put_report(next: &Value) -> Value {
    use base64::Engine as _;
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(next["bytes_base64"].as_str().unwrap())
        .unwrap();
    let plain = Identity::from_seed(OWNER_SEED)
        .unwrap()
        .open_anonymous(&sealed)
        .unwrap();
    serde_json::from_slice(&plain).unwrap()
}

#[test]
fn telemetry_way_latency_hops_and_relay_counters_in_report() {
    use crate::internet::qualify::Qualification;
    use crate::outbox::Over;
    use std::sync::atomic::Ordering::Relaxed;
    let counters = Arc::new(TelemetryCounters::default());
    let handle = TelemetryHandle::new(Arc::clone(&counters));
    counters.record_dm_sent();
    counters.record_dm_sent();
    // Nearby Bluetooth (one hop), local Wi-Fi (multi-hop), internet, and other (fixed route).
    counters.record_dm_delivered(Some(test_left(Over::Bluetooth, Some([1, 1]))), Some(1_000));
    counters.record_dm_delivered(Some(test_left(Over::Lan, Some([1, 3]))), Some(6_000));
    counters.record_dm_delivered(Some(test_left(Over::Internet, None)), Some(31_000));
    counters.record_dm_delivered(Some(test_left(Over::Fixed, None)), Some(400_000));
    counters.record_dm_expired(Some("no_route"));
    counters.record_grp_sent(3);
    counters.record_grp_delivered(Some(test_left(Over::Bluetooth, Some([1, 1]))), Some(2_000));
    counters.record_grp_expired(Some("receipt_timeout"));
    handle.record_relay_connect();
    handle.record_relay_connect();
    handle.record_relay_disconnect();
    handle.record_relay_429();
    handle.record_relay_pub_fail();
    handle.record_relay_qualification(Some(&Qualification::Open));
    handle.record_relay_qualification(Some(&Qualification::AuthOneKey));
    handle.record_relay_qualification(Some(&Qualification::Refused(
        "wss://secret-relay.example/ blocked".into(),
    )));
    handle.record_relay_qualification(Some(&Qualification::Unreadable(
        "restricted wss://secret-relay.example/".into(),
    )));
    handle.record_relay_qualification(Some(&Qualification::NotStored));
    handle.record_relay_qualification(None);

    let snapshot = counters.take_live();
    let store = TelemetryStore::default();
    let engine = EngineSnapshot::default();
    let (value, _) = build_telemetry_report(&store, &counters, &engine, 0, "2026-12-25", &snapshot);
    let value = value.unwrap();
    let messages = &value["messages"];
    assert_eq!(messages["dm_sent"], json!(2));
    assert_eq!(messages["dm_delivered"], json!(4));
    assert_eq!(messages["dm_expired"], json!(1));
    assert_eq!(messages["dm_fail"]["no_route"], json!(1));
    assert_eq!(
        messages["dm_by_path"],
        json!({"bluetooth": 1, "lan": 1, "direct_wifi": 0, "internet": 1, "other": 1})
    );
    assert_eq!(
        messages["dm_latency"],
        json!({"lt5s": 1, "5_30s": 1, "30s_5m": 1, "5_60m": 1, "gt1h": 0})
    );
    assert_eq!(messages["dm_hops"], json!({"one": 1, "multi": 3}));
    assert_eq!(messages["grp_sent"], json!(3));
    assert_eq!(messages["grp_delivered"], json!(1));
    assert_eq!(messages["grp_expired"], json!(1));
    assert_eq!(messages["grp_by_path"]["bluetooth"], json!(1));
    assert_eq!(messages["grp_latency"]["lt5s"], json!(1));
    assert_eq!(messages["grp_fail"]["receipt_timeout"], json!(1));
    let radios = &value["radios"];
    assert_eq!(radios["relay_connects"], json!(2));
    assert_eq!(radios["relay_disconnects"], json!(1));
    assert_eq!(radios["relay_429"], json!(1));
    assert_eq!(radios["relay_pub_fail"], json!(1));
    // Only fixed outcome codes; no relay address or free reason text becomes a key.
    assert_eq!(
        radios["relay_qualify"],
        json!({
            "open": 1,
            "auth_one_key": 1,
            "refused": 1,
            "unreadable": 1,
            "not_stored": 1,
            "error": 1
        })
    );
    let serialized = value.to_string();
    assert!(!serialized.contains("secret-relay"), "{serialized}");
    assert!(!serialized.contains("blocked"), "{serialized}");
    assert!(!serialized.contains("restricted"), "{serialized}");
    // Taking the live snapshot cleared the live counters; the report is the only holder.
    assert_eq!(counters.dm_sent.load(Relaxed), 0);
    assert_eq!(counters.relay_connects.load(Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_switch_on_sends_no_engine_counts_from_while_off() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3_600);
    for _ in 0..5 {
        a.state().bump_forwarded_for_test();
    }
    a.set_on(true).await;
    a.drain_reports().await;
    for _ in 0..2 {
        a.state().bump_forwarded_for_test();
    }
    a.state().check.telemetry.record_dm_sent();
    assert_eq!(a.send_now_outcome().await, "made");
    let next = a.node().check_next_upload().await;
    let report = open_put_report(&next);
    assert_eq!(report["telemetry"]["engine"]["forwarded"], json!(2));
    assert_eq!(report["telemetry"]["messages"]["dm_sent"], json!(1));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_counters_survive_a_node_restart_and_report_takes_them_once() {
    use crate::outbox::Over;
    use std::sync::atomic::Ordering::Relaxed;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3_600);
    a.set_on(true).await;
    a.drain_reports().await;
    {
        let telemetry = &a.state().check.telemetry;
        telemetry.record_dm_sent();
        telemetry.record_dm_delivered(Some(test_left(Over::Mailbox, None)), Some(6_000));
        telemetry.record_dm_expired(Some("no_route"));
        telemetry.record_grp_sent(2);
        telemetry.record_grp_delivered(Some(test_left(Over::Lan, Some([1, 1]))), Some(1_000));
        a.state().telemetry_handle().record_relay_connect();
        a.state()
            .telemetry_handle()
            .record_relay_qualification(Some(&crate::internet::qualify::Qualification::Open));
    }
    a.pass().await; // the 5 s check pass moves live counters into the saved snapshot
    {
        let inner = a.state().check.inner.lock().unwrap();
        let unreported = &inner.stored.telemetry.unreported;
        assert_eq!(unreported.dm_sent, 1);
        assert_eq!(unreported.dm_delivered, 1);
        assert_eq!(unreported.dm_by_path[3], 1); // internet (mailbox)
        assert_eq!(unreported.dm_latency[1], 1); // 5_30s
        assert_eq!(unreported.relay_connects, 1);
        assert_eq!(unreported.relay_qualify.get("open"), Some(&1));
    }
    a.stop().await;
    // A restart keeps the saved unreported counters without clearing or doubling them.
    a.start(&[]).await;
    a.set_now_today(3_600);
    let telemetry = &a.state().check.telemetry;
    assert_eq!(telemetry.dm_sent.load(Relaxed), 0);
    assert_eq!(telemetry.relay_connects.load(Relaxed), 0);
    {
        let inner = a.state().check.inner.lock().unwrap();
        let unreported = &inner.stored.telemetry.unreported;
        assert_eq!(unreported.dm_sent, 1);
        assert_eq!(unreported.dm_delivered, 1);
        assert_eq!(unreported.dm_expired, 1);
        assert_eq!(unreported.dm_by_path[3], 1);
        assert_eq!(unreported.dm_latency[1], 1);
        assert_eq!(unreported.grp_sent, 2);
        assert_eq!(unreported.grp_delivered, 1);
        assert_eq!(unreported.grp_by_path[1], 1);
        assert_eq!(unreported.relay_connects, 1);
        assert_eq!(unreported.relay_qualify.get("open"), Some(&1));
    }
    assert_eq!(a.send_now_outcome().await, "made");
    // The report now holds the counts; unreported is zero in the same state save.
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.telemetry.unreported.is_zero());
        assert_eq!(inner.stored.reports.len(), 1);
    }
    let next = a.node().check_next_upload().await;
    let report = open_put_report(&next);
    assert_eq!(report["telemetry"]["messages"]["dm_sent"], json!(1));
    assert_eq!(
        report["telemetry"]["messages"]["dm_by_path"]["internet"],
        json!(1)
    );
    assert_eq!(
        report["telemetry"]["messages"]["dm_latency"]["5_30s"],
        json!(1)
    );
    assert_eq!(report["telemetry"]["radios"]["relay_connects"], json!(1));
    assert_eq!(
        report["telemetry"]["radios"]["relay_qualify"]["open"],
        json!(1)
    );
    // Accepting it leaves nothing to report again.
    a.node()
        .check_uploaded(Some(next["id"].as_str().unwrap().to_owned()), false, true)
        .unwrap();
    assert!(a.report_ids().is_empty());
    assert_eq!(telemetry.dm_sent.load(Relaxed), 0);
    assert_eq!(a.send_now_outcome().await, "nothing_new");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_failed_upload_keeps_counts_and_accepted_upload_clears_them_once() {
    use crate::outbox::Over;
    use std::sync::atomic::Ordering::Relaxed;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3_600);
    a.set_on(true).await;
    a.drain_reports().await;
    a.state().check.telemetry.record_dm_sent();
    a.state()
        .check
        .telemetry
        .record_dm_delivered(Some(test_left(Over::Bluetooth, Some([1, 1]))), Some(1_000));
    assert_eq!(a.send_now_outcome().await, "made");
    let next = a.node().check_next_upload().await;
    let id = next["id"].as_str().unwrap().to_owned();
    let report = open_put_report(&next);
    assert_eq!(report["telemetry"]["messages"]["dm_sent"], json!(1));
    assert_eq!(report["telemetry"]["messages"]["dm_delivered"], json!(1));
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.telemetry.unreported.is_zero());
        assert_eq!(inner.stored.reports.len(), 1);
    }
    // A failed upload keeps the same report and its counts for a retry, without counting again.
    a.node()
        .check_uploaded(Some(id.clone()), false, false)
        .unwrap();
    assert_eq!(a.report_ids(), std::slice::from_ref(&id));
    a.stop().await;
    a.start(&[]).await;
    a.set_now_today(3_600);
    let next = a.node().check_next_upload().await;
    assert_eq!(next["id"].as_str(), Some(id.as_str()));
    let report = open_put_report(&next);
    assert_eq!(report["telemetry"]["messages"]["dm_sent"], json!(1));
    assert_eq!(report["telemetry"]["messages"]["dm_delivered"], json!(1));
    // Accepting the upload drops the report; the counts were already cleared at build time.
    a.node().check_uploaded(Some(id), false, true).unwrap();
    assert!(a.report_ids().is_empty());
    assert_eq!(a.state().check.telemetry.dm_sent.load(Relaxed), 0);
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.telemetry.unreported.is_zero());
    }
    match a.send_now_outcome().await.as_str() {
        "nothing_new" => {}
        "made" => {
            // Any later report has none of the accepted counts.
            let next = a.node().check_next_upload().await;
            let report = open_put_report(&next);
            assert!(report["telemetry"].get("messages").is_none(), "{report}");
            assert!(report["telemetry"].get("radios").is_none(), "{report}");
            a.node()
                .check_uploaded(Some(next["id"].as_str().unwrap().to_owned()), false, true)
                .unwrap();
        }
        outcome => panic!("unexpected outcome {outcome}"),
    }

    // Two reports built before either is accepted never carry the same count twice.
    a.state().check.telemetry.record_dm_sent();
    assert_eq!(a.send_now_outcome().await, "made");
    a.state().check.telemetry.record_dm_sent();
    assert_eq!(a.send_now_outcome().await, "made");
    let ids = a.report_ids();
    assert_eq!(ids.len(), 2);
    let mut seen = Vec::new();
    for id in &ids {
        let next = a.node().check_next_upload().await;
        assert_eq!(next["id"].as_str(), Some(id.as_str()));
        let report = open_put_report(&next);
        seen.push(report["telemetry"]["messages"]["dm_sent"].as_u64().unwrap());
        a.node()
            .check_uploaded(Some(id.clone()), false, true)
            .unwrap();
    }
    assert_eq!(seen, [1, 1]);
    assert!(a.report_ids().is_empty());
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.telemetry.unreported.is_zero());
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_build_failure_keeps_counters() {
    use crate::outbox::Over;
    use std::sync::atomic::Ordering::Relaxed;
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3_600);
    a.set_on(true).await;
    a.drain_reports().await;
    a.state().check.telemetry.record_dm_sent();
    a.state()
        .check
        .telemetry
        .record_dm_delivered(Some(test_left(Over::Internet, None)), Some(1_000));
    a.pass().await;
    let credentials = a
        .state()
        .check
        .inner
        .lock()
        .unwrap()
        .stored
        .credentials
        .take();
    assert!(credentials.is_some());
    // New live counts move into `unreported` on the pass; the failed build keeps them all.
    a.state().check.telemetry.record_dm_sent();
    assert_eq!(a.send_now_outcome().await, "unavailable");
    {
        let inner = a.state().check.inner.lock().unwrap();
        let unreported = &inner.stored.telemetry.unreported;
        assert_eq!(unreported.dm_sent, 2);
        assert_eq!(unreported.dm_delivered, 1);
        assert_eq!(unreported.dm_by_path[3], 1);
    }
    assert_eq!(a.state().check.telemetry.dm_sent.load(Relaxed), 0);
    // When the build works again, both counts are in the report; nothing was lost or doubled.
    a.state().check.inner.lock().unwrap().stored.credentials = credentials;
    assert_eq!(a.send_now_outcome().await, "made");
    let next = a.node().check_next_upload().await;
    let report = open_put_report(&next);
    assert_eq!(report["telemetry"]["messages"]["dm_sent"], json!(2));
    assert_eq!(report["telemetry"]["messages"]["dm_delivered"], json!(1));
    assert_eq!(
        report["telemetry"]["messages"]["dm_by_path"],
        json!({"bluetooth": 0, "lan": 0, "direct_wifi": 0, "internet": 1, "other": 0})
    );
    {
        let inner = a.state().check.inner.lock().unwrap();
        assert!(inner.stored.telemetry.unreported.is_zero());
    }
    a.stop().await;
}
