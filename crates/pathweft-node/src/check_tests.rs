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
        Self {
            dir,
            identity_path,
            addr: crate::test_ports::free_loopback_addr(),
            key: identity.public_key(),
            id: identity.id(),
            events: Arc::default(),
            node: None,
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
        let config = crate::node::Config {
            name: "check-test".into(),
            identity: self.identity_path.clone(),
            control_socket: self.dir.join("control.sock"),
            listen: self.addr,
            relay: true,
            contacts: contacts.iter().map(|(key, _)| *key).collect(),
            routes: contacts
                .iter()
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
            protected_links: false,
            public_relay: false,
            adapter_socket: None,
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
fn expire_outbox_at(node: &TestNode) {
    let now = node.state().check.now();
    let mut outbox = node.state().outbox.lock().unwrap();
    outbox.ready(now).unwrap();
    outbox.sweep_app_entries(now).unwrap();
}

async fn form_pair(a: &TestNode, b: &TestNode) {
    a.set_on(true).await;
    b.set_on(true).await;
    wait_passing("both sides taking part", &[a, b], || {
        a.taking(b.id) && b.taking(a.id)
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
            to: b.id,
            message: "x".into(),
            timeout_ms: 100,
            channel: Some(check.clone()),
        },
        Request::Queue {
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
            .seal(peer.public_key(), Payload::text(text.into(), channel))
            .unwrap()
    };
    // Eight check rows fill the channel's own cap; a ninth is refused.
    for _ in 0..8 {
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
    // Sixteen more rows of other apps fill the all-apps cap of 24.
    for name in ["org.example.a", "org.example.b"] {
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
async fn on_sends_are_paced_and_an_expired_on_retries_at_most_once_a_day() {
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
    // Waiting on/off rows stay under the lower cap (M2) that keeps room for probes...
    let queued = a.outbox_check_entries().len();
    assert!(queued <= MAX_WAITING_ON_OFF, "waiting check rows: {queued}");
    // ...and one pass queues only a few new `on`s.
    a.pass().await;
    let delta = a.outbox_check_entries().len() - queued;
    assert!(delta <= MAX_SENDS_PER_PASS, "one pass queued {delta} ons");
    // The first queued peer's `on` expires unreceived (nowhere to go): forgotten from outbox,
    // no retry the same day...
    let target: NodeId = a.outbox_check_entries()[0]["recipient"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let count_before = a.sent_count_to(target);
    assert_eq!(count_before, 1);
    a.set_now_days(1, 86_399);
    expire_outbox_at(&a);
    a.pass().await;
    assert_eq!(
        a.sent_count_to(target),
        1,
        "retried an expired on the same day"
    );
    a.pass().await;
    assert_eq!(
        a.sent_count_to(target),
        1,
        "retried an expired on the same day"
    );
    // ...but on a later day (past the backoff retry day), it is retried once.
    a.set_now_days(3, 43_200);
    expire_outbox_at(&a);
    wait_passing("the retry to queue", &[&a], || a.sent_count_to(target) >= 2).await;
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

#[test]
fn outbox_file_written_before_the_check_still_opens() {
    let dir = PathBuf::from(format!("/tmp/pw-check-old-{}", Uuid::new_v4().simple()));
    storage::private_directory(&dir).unwrap();
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let path = dir.join("control.sock.outbox.json");
    let now = crate::outbox::now_ms().unwrap();
    {
        let mut outbox = Outbox::open(path.clone(), owner.id(), now).unwrap();
        let packet = owner
            .seal(
                peer.public_key(),
                Payload::AppText {
                    channel: check_channel(),
                    text: "p".into(),
                },
            )
            .unwrap();
        outbox
            .enqueue_app(packet, check_channel(), 60_000, now)
            .unwrap();
    }
    // An older build's file shape: no `left`/`confirmed_ms` on the entry. It still opens, and
    // the version stays at the shipped one (no format change for check rows).
    let raw = std::fs::read_to_string(&path).unwrap();
    let mut document: Value = serde_json::from_str(&raw).unwrap();
    let version = document["version"].clone();
    for entry in document["entries"].as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().remove("left");
        entry.as_object_mut().unwrap().remove("confirmed_ms");
    }
    std::fs::write(&path, serde_json::to_string(&document).unwrap()).unwrap();
    let reopened = Outbox::open(path.clone(), owner.id(), now).unwrap();
    assert_eq!(reopened.list()["entries"].as_array().unwrap().len(), 1);
    assert!(version.as_u64().is_some_and(|v| v <= 15), "{version}");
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
        assert_eq!(inner.stored.reports_today, 8);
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
        a.state().check.inner.lock().unwrap().stored.reports_today,
        3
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
            inner.stored.reports_today as usize,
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
    a.stop().await;
    a.start(&[]).await;
    a.set_now_today(3600);
    a.push_got(2);
    // The pass inside send-now builds the (back-in-time) day's automatic report, taking
    // the next free id on D from the map: 2, never 0 or 1 again.
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(a.report_ids(), [format!("{day_d}-2")]);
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
        Some(&3)
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_store_without_the_day_map_takes_over_the_old_counter() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day = a.today();
    a.drain_reports().await;
    // A 0.3.15 store has no `report_ids_used` field: it still loads (serde default), and
    // its legacy counter (here 3) is taken over so the next id is 3, not 0 again.
    {
        let stored = a.state().check.inner.lock().unwrap().stored.clone();
        let mut value = serde_json::to_value(&stored).unwrap();
        value.as_object_mut().unwrap().remove("report_ids_used");
        value["reports_day"] = json!(day);
        value["reports_today"] = json!(3);
        let loaded: Stored = serde_json::from_value(value).unwrap();
        assert_eq!(loaded.report_count_for(&day), 3);
    }
    {
        let identity = storage::load_identity(&a.identity_path).unwrap();
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.report_ids_used.clear();
        inner.stored.reports_day.clone_from(&day);
        inner.stored.reports_today = 3;
        a.state().check.save_locked(&identity, &mut inner);
    }
    a.stop().await;
    a.start(&[]).await;
    a.set_now_today(3600);
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "made");
    assert_eq!(a.report_ids(), [format!("{day}-3")]);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_counter_taken_over_on_load_survives_the_clock_going_back() {
    let mut a = TestNode::new("A");
    a.start(&[]).await;
    a.set_now_today(3600);
    a.set_on(true).await;
    let day_d = a.today();
    a.drain_reports().await;
    // As a 0.3.15 store would leave it: no map entry, legacy counter at 3 on D. Saved and
    // restarted, the load copies the counter into the map.
    {
        let identity = storage::load_identity(&a.identity_path).unwrap();
        let mut inner = a.state().check.inner.lock().unwrap();
        inner.stored.report_ids_used.clear();
        inner.stored.reports_day.clone_from(&day_d);
        inner.stored.reports_today = 3;
        a.state().check.save_locked(&identity, &mut inner);
    }
    a.stop().await;
    a.start(&[]).await;
    assert_eq!(
        a.state()
            .check
            .inner
            .lock()
            .unwrap()
            .stored
            .report_ids_used
            .get(&day_d),
        Some(&3)
    );
    // First new report on D+1, then the clock back to D: the next id there is D-3.
    a.set_now_days(1, 3600);
    let day_d1 = a.today();
    a.pass().await;
    assert_eq!(a.report_ids(), [format!("{day_d1}-0")]);
    a.drain_reports().await;
    a.set_now_today(3600);
    a.push_got(1);
    assert_eq!(a.send_now_outcome().await, "waiting");
    assert_eq!(a.report_ids(), [format!("{day_d}-3")]);
    a.stop().await;
}
