//! Loopback node tests for the feed exchange. Every socket is 127.0.0.1 on an
//! ephemeral port. Feed files live in private temporary directories.

use super::protocol::Reply;
use super::*;
use crate::protected::ProtectedStream;
use crate::{Config, DiscoveryLinkKind, Node, Request, Response, storage, wire};
use pathweft_core::{FeedCard, Identity, link::LinkAuthConfig};
use std::{fs, path::PathBuf};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    time::{sleep, timeout},
};
use uuid::Uuid;

/// A private temporary directory, removed when the test ends.
struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let path = PathBuf::from(format!("/tmp/pwf-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// An ephemeral loopback address, never one handed out recently (E-28). The port is released
/// before the node binds it.
fn free_address() -> SocketAddr {
    crate::test_ports::free_loopback_addr()
}

fn feeds(dir: PathBuf, neighbours: Vec<SocketAddr>) -> FeedsConfig {
    FeedsConfig {
        dir,
        neighbours,
        trusted_wall_clock: false,
        sync_from: Vec::new(),
        sync_interval_secs: 300,
        serve_neighbours: false,
    }
}

/// A node that answers neighbours truthfully and serves catch-up.
fn serving(dir: PathBuf, neighbours: Vec<SocketAddr>) -> FeedsConfig {
    FeedsConfig {
        serve_neighbours: true,
        ..feeds(dir, neighbours)
    }
}

fn config(root: &Root, name: &str, listen: SocketAddr, feeds: Option<FeedsConfig>) -> Config {
    let identity = root.path(&format!("{name}.identity"));
    if !identity.exists() {
        storage::save_identity(&identity, &Identity::generate().unwrap()).unwrap();
    }
    Config {
        name: name.into(),
        identity,
        control_socket: root.path(&format!("{name}.sock")),
        listen,
        relay: true,
        contacts: Vec::new(),
        routes: Vec::new(),
        links: Vec::new(),
        discovery: false,
        powered: true,
        mailbox: None,
        pickup: None,
        mailbox_route: None,
        mailbox_route_contacts: Vec::new(),
        feeds,
        forward_secrecy: false,
        strict_contacts: Vec::new(),

        public_relay: false,
        adapter_socket: None,
        nearby: false,
    }
}

async fn start(root: &Root, name: &str, listen: SocketAddr, feeds: Option<FeedsConfig>) -> Node {
    Node::start(config(root, name, listen, feeds), Arc::new(|_| {}))
        .await
        .unwrap()
}

/// A publisher's feed directory with a fresh key. Returns the directory and the card.
fn publisher_dir(root: &Root, name: &str) -> (PathBuf, FeedCard) {
    let dir = root.path(name);
    let card = FeedPublisher::create(&dir, Some("news".into())).unwrap();
    (dir, card)
}

async fn call(node: &Node, request: Request) -> Result<Value, String> {
    let response: Response = node.request(request).await;
    if response.ok {
        Ok(response.result.unwrap_or(Value::Null))
    } else {
        Err(response.error.unwrap_or_default())
    }
}

async fn must(node: &Node, request: Request) -> Value {
    call(node, request).await.unwrap()
}

fn stat(node: &Node, name: &str) -> u64 {
    node.status()["feeds"][name].as_u64().unwrap()
}

async fn follow(node: &Node, card: &FeedCard) {
    must(
        node,
        Request::FeedFollow {
            card: card.to_string(),
        },
    )
    .await;
}

async fn publish_as(node: &Node, kind: PublishKind, target: u64, text: &str, hops: u8) -> Value {
    must(
        node,
        Request::FeedPublish {
            kind,
            target,
            text: text.into(),
            hops: Some(hops),
            lifetime_ms: None,
        },
    )
    .await
}

async fn publish(node: &Node, text: &str, hops: u8) -> Value {
    publish_as(node, PublishKind::Post, 0, text, hops).await
}

async fn posts(node: &Node, key: &str) -> Vec<Value> {
    let read = must(
        node,
        Request::FeedRead {
            key: key.to_string(),
        },
    )
    .await;
    read["posts"].as_array().unwrap().clone()
}

async fn post_count(node: &Node, key: &str) -> usize {
    posts(node, key).await.len()
}

async fn post_text(node: &Node, key: &str, number: u64) -> Option<String> {
    posts(node, key)
        .await
        .into_iter()
        .find(|post| post["number"] == number)
        .map(|post| post["text"].as_str().unwrap().to_string())
}

/// One raw `PWF1` exchange on loopback. `None` if the node closed the connection.
async fn raw(address: SocketAddr, body: &[u8]) -> Option<Value> {
    let tcp = TcpStream::connect(address).await.ok()?;
    let mut link = ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None))
        .await
        .ok()?;
    let mut frame = PREFIX.to_vec();
    frame.extend_from_slice(body);
    link.send_data(&frame).await.ok()?;
    let reply = timeout(Duration::from_secs(3), link.recv_data())
        .await
        .ok()?
        .ok()??;
    serde_json::from_slice(&reply).ok()
}

fn push_body(hops_left: u8, age_ms: u64, post_hex: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "kind": "post", "hops_left": hops_left, "age_ms": age_ms, "post": post_hex,
    }))
    .unwrap()
}

fn list_body(key: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"kind": "list", "feed": key})).unwrap()
}

fn outcome(reply: &Option<Value>) -> String {
    reply.as_ref().unwrap()["outcome"]
        .as_str()
        .unwrap()
        .to_string()
}

macro_rules! eventually {
    ($condition:expr) => {{
        let started = Instant::now();
        while !($condition) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {}",
                stringify!($condition)
            );
            sleep(Duration::from_millis(20)).await;
        }
    }};
}

#[test]
fn config_validation_and_defaults() {
    let root = Root::new();
    let base = feeds(root.path("f"), vec![free_address()]);
    base.validate().unwrap();
    let mut bad = base.clone();
    bad.sync_interval_secs = 29;
    assert!(bad.validate().is_err());
    bad.sync_interval_secs = 86_401;
    assert!(bad.validate().is_err());
    let mut many = base.clone();
    many.neighbours = (0..17).map(|_| free_address()).collect();
    assert!(many.validate().is_err());
    let mut duplicate = base.clone();
    duplicate.neighbours = vec![free_address(), free_address()];
    duplicate.neighbours[1] = duplicate.neighbours[0];
    assert!(duplicate.validate().is_err());
    let mut zero = base.clone();
    zero.neighbours = vec!["127.0.0.1:0".parse().unwrap()];
    assert!(zero.validate().is_err());

    let parsed: FeedsConfig = serde_json::from_value(json!({"dir": "feeds"})).unwrap();
    assert!(parsed.sync_from.is_empty() && !parsed.trusted_wall_clock);
    assert!(!parsed.serve_neighbours);
    assert_eq!(parsed.sync_interval_secs, 300);
    assert!(serde_json::from_value::<FeedsConfig>(json!({"dir": "f", "bogus": 1})).is_err());
    // The old boolean is rejected, not silently ignored.
    assert!(serde_json::from_value::<FeedsConfig>(json!({"dir": "f", "sync": true})).is_err());
    assert!(serde_json::from_value::<FeedsConfig>(json!({"dir": "f", "sync": false})).is_err());
}

#[test]
fn sync_from_validation() {
    let root = Root::new();
    let base = feeds(root.path("f"), vec![]);
    let mut ok = base.clone();
    ok.sync_from = (0..8).map(|_| free_address()).collect();
    ok.validate().unwrap();
    let mut many = base.clone();
    many.sync_from = (0..9).map(|_| free_address()).collect();
    assert!(many.validate().is_err(), "at most 8 sync_from entries");
    let mut duplicate = base.clone();
    let relay = free_address();
    duplicate.sync_from = vec![relay, relay];
    assert!(
        duplicate.validate().is_err(),
        "no duplicate sync_from entries"
    );
    let mut zero = base.clone();
    zero.sync_from = vec!["127.0.0.1:0".parse().unwrap()];
    assert!(zero.validate().is_err(), "sync_from port must not be zero");
    // sync_from is independent of neighbours: the same address may be in both.
    let mut both = feeds(root.path("f"), vec![relay]);
    both.sync_from = vec![relay];
    both.validate().unwrap();

    // It parses from JSON, and an empty list is not written back out.
    let parsed: FeedsConfig =
        serde_json::from_value(json!({"dir": "f", "sync_from": ["127.0.0.1:9000"]})).unwrap();
    assert_eq!(parsed.sync_from, vec!["127.0.0.1:9000".parse().unwrap()]);
    assert!(
        serde_json::to_value(&base)
            .unwrap()
            .get("sync_from")
            .is_none()
    );
}

#[test]
fn periodic_rounds_are_due_only_with_sync_from_and_on_schedule() {
    let relay: SocketAddr = "127.0.0.1:9000".parse().unwrap();
    // No relays: never due, however long it has been.
    assert!(!sync_due(&[], None, 0, 30_000));
    assert!(!sync_due(&[], Some(0), u64::MAX, 30_000));
    // With a relay: due at once, then only after the interval.
    assert!(sync_due(&[relay], None, 0, 30_000));
    assert!(!sync_due(&[relay], Some(1_000), 30_999, 30_000));
    assert!(sync_due(&[relay], Some(1_000), 31_000, 30_000));
}

/// A fresh node config with discovery on, so `link_up` control requests work.
fn linkable(root: &Root, name: &str, listen: SocketAddr, feeds: FeedsConfig) -> Config {
    let mut config = config(root, name, listen, Some(feeds));
    config.discovery = true;
    config
}

fn link_up(address: SocketAddr) -> Request {
    Request::LinkUp {
        address,
        kind: DiscoveryLinkKind::Lan,
        expected_peer: None,
    }
}

#[tokio::test]
async fn empty_sync_from_never_runs_a_round_even_with_a_serving_neighbour() {
    let root = Root::new();
    let (_, card) = publisher_dir(&root, "p-feed");
    let (relay_address, n_address) = (free_address(), free_address());
    let relay = Node::start(
        linkable(
            &root,
            "R",
            relay_address,
            serving(root.path("R-feeds"), vec![]),
        ),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    // The serving relay is a static neighbour and also comes up by link_up, yet it is not in sync_from.
    let n = Node::start(
        linkable(
            &root,
            "N",
            n_address,
            feeds(root.path("N-feeds"), vec![relay_address]),
        ),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    for node in [&relay, &n] {
        follow(node, &card).await;
    }
    assert_eq!(n.status()["feeds"]["sync_from"], json!([]));
    must(&n, link_up(relay_address)).await;
    must(&n, link_up(relay_address)).await;
    // Give a (wrongly) triggered round, and the startup tick, ample time to show up.
    sleep(Duration::from_millis(700)).await;
    assert_eq!(stat(&n, "sync_rounds"), 0);
    assert_eq!(stat(&relay, "lists_served"), 0);
    assert_eq!(stat(&relay, "gets_served"), 0);
    assert_eq!(stat(&n, "exchanges_failed"), 0);
}

#[tokio::test]
async fn only_a_sync_from_link_up_triggers_a_round() {
    let root = Root::new();
    let (_, card) = publisher_dir(&root, "p-feed");
    let (relay_address, other_address, n_address) =
        (free_address(), free_address(), free_address());
    let mut servers = Vec::new();
    for (name, address) in [("R", relay_address), ("S", other_address)] {
        let node = Node::start(
            config(
                &root,
                name,
                address,
                Some(serving(root.path(&format!("{name}-feeds")), vec![])),
            ),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        follow(&node, &card).await;
        servers.push(node);
    }
    let (relay, other) = (&servers[0], &servers[1]);
    let n = Node::start(
        linkable(
            &root,
            "N",
            n_address,
            FeedsConfig {
                sync_from: vec![relay_address],
                ..feeds(root.path("N-feeds"), vec![])
            },
        ),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    follow(&n, &card).await;
    assert_eq!(
        n.status()["feeds"]["sync_from"],
        json!([relay_address.to_string()])
    );
    // One round runs against the relay shortly after startup, and only that one.
    eventually!(stat(&n, "sync_rounds") == 1);

    // The second neighbour is added to the push set but does not trigger a round.
    must(&n, link_up(other_address)).await;
    assert_eq!(n.status()["feeds"]["neighbours"], 1);
    sleep(Duration::from_millis(700)).await;
    assert_eq!(stat(&n, "sync_rounds"), 1);
    assert_eq!(stat(other, "lists_served"), 0);
    assert_eq!(stat(other, "catchup_refused"), 0);

    // A link_up for the relay triggers one immediate round, which asks the relay and no one else.
    let before = stat(relay, "lists_served");
    must(&n, link_up(relay_address)).await;
    eventually!(stat(&n, "sync_rounds") == 2);
    eventually!(stat(relay, "lists_served") == before + 1);
    assert_eq!(n.status()["feeds"]["neighbours"], 2);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(stat(&n, "sync_rounds"), 2);
    assert_eq!(stat(other, "lists_served"), 0);
    assert_eq!(stat(other, "gets_served"), 0);
}

#[tokio::test]
async fn startup_and_periodic_rounds_contact_only_sync_from_addresses() {
    let root = Root::new();
    let (_, card) = publisher_dir(&root, "p-feed");
    let relay_address = free_address();
    let relay = start(
        &root,
        "R",
        relay_address,
        Some(serving(root.path("R-feeds"), vec![])),
    )
    .await;
    follow(&relay, &card).await;
    // A static neighbour that counts connections; it must never be dialled for catch-up.
    let decoy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    decoy.set_nonblocking(true).unwrap();
    let decoy_address = decoy.local_addr().unwrap();
    // The node follows the feed before it starts, so its first round has something to ask.
    let n_feeds = root.path("N-feeds");
    {
        let mut follows = NodeFollows::open(&n_feeds, 0, None).unwrap();
        follows.store.follow(card.key).unwrap();
        follows.names.insert(card.key, card.name.clone());
        follows.save(0, None).unwrap();
    }
    let n = start(
        &root,
        "N",
        free_address(),
        Some(FeedsConfig {
            sync_from: vec![relay_address],
            ..feeds(n_feeds, vec![decoy_address])
        }),
    )
    .await;
    // The first scheduled tick is the periodic path: it runs one round, against the relay.
    eventually!(stat(&n, "sync_rounds") == 1 && stat(&relay, "lists_served") == 1);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(stat(&n, "sync_rounds"), 1);
    assert!(
        decoy.accept().is_err(),
        "a non-sync_from neighbour was dialled by a catch-up round"
    );
    assert_eq!(stat(&relay, "lists_served"), 1);
    assert_eq!(stat(&n, "exchanges_failed"), 0);
}

#[tokio::test]
async fn phone_catches_up_from_a_relay_and_refuses_the_relays_own_catch_up() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let (relay_address, phone_address) = (free_address(), free_address());
    // The relay serves, and lists the phone in sync_from (relays may catch up from each other).
    let relay = Node::start(
        linkable(
            &root,
            "R",
            relay_address,
            FeedsConfig {
                sync_from: vec![phone_address],
                ..serving(root.path("R-feeds"), vec![])
            },
        ),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    follow(&relay, &card).await;
    let p = start(
        &root,
        "P",
        free_address(),
        Some(feeds(p_dir, vec![relay_address])),
    )
    .await;
    for n in 1..=5 {
        publish(&p, &format!("post {n}"), 3).await;
    }
    eventually!(post_count(&relay, &key).await == 5);

    // The phone does not serve and keeps the relay out of its push neighbours.
    let phone = Node::start(
        linkable(
            &root,
            "M",
            phone_address,
            FeedsConfig {
                sync_from: vec![relay_address],
                ..feeds(root.path("M-feeds"), vec![])
            },
        ),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    follow(&phone, &card).await;
    assert!(
        !phone.status()["feeds"]["serve_neighbours"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(phone.status()["feeds"]["neighbours"], 0);
    must(&phone, link_up(relay_address)).await;
    eventually!(post_count(&phone, &key).await == 5);
    assert_eq!(stat(&phone, "synced_items"), 5);
    assert_eq!(post_text(&phone, &key, 3).await.as_deref(), Some("post 3"));
    assert!(stat(&relay, "lists_served") >= 1 && stat(&relay, "gets_served") >= 1);

    // The relay's own catch-up request to the phone is refused and counted; nothing is revealed.
    let refused = stat(&phone, "catchup_refused");
    let rounds = stat(&relay, "sync_rounds");
    must(&relay, link_up(phone_address)).await;
    eventually!(stat(&phone, "catchup_refused") > refused);
    eventually!(stat(&relay, "sync_rounds") == rounds + 1);
    assert_eq!(stat(&phone, "lists_served"), 0);
    assert_eq!(stat(&phone, "gets_served"), 0);
    let direct = raw(phone_address, &list_body(&key)).await.unwrap();
    assert_eq!(direct["ok"], false);
    assert_eq!(direct["error"], "not available");
    assert_eq!(stat(&phone, "lists_served"), 0);
}

#[tokio::test]
async fn three_hop_post_reaches_c_not_d_and_duplicates_never_forward() {
    let root = Root::new();
    let (pa, pb, pc, pd, pp) = (
        free_address(),
        free_address(),
        free_address(),
        free_address(),
        free_address(),
    );
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    // Listeners start first so each neighbour is reachable when a sender pushes.
    let d = start(&root, "D", pd, Some(feeds(root.path("D-feeds"), vec![pc]))).await;
    let c = start(
        &root,
        "C",
        pc,
        Some(serving(root.path("C-feeds"), vec![pb, pd])),
    )
    .await;
    let b = start(
        &root,
        "B",
        pb,
        Some(feeds(root.path("B-feeds"), vec![pa, pc])),
    )
    .await;
    let a = start(
        &root,
        "A",
        pa,
        Some(serving(root.path("A-feeds"), vec![pp, pb])),
    )
    .await;
    let p = start(&root, "P", pp, Some(feeds(p_dir, vec![pa]))).await;
    for node in [&a, &b, &c, &d] {
        follow(node, &card).await;
    }

    // P's only neighbour is A. A's neighbours are P (the sender) and B.
    let first = publish(&p, "hello", 3).await;
    assert_eq!(first["number"], 1);
    eventually!(post_count(&a, &key).await == 1 && post_count(&b, &key).await == 1);
    eventually!(post_count(&c, &key).await == 1);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        post_count(&d, &key).await,
        0,
        "D must never hold a hops-3 post"
    );
    assert_eq!(stat(&d, "pushes_received"), 0);
    let from_c = raw(pc, &list_body(&key)).await.unwrap();
    assert_eq!(
        from_c["numbers"],
        json!([]),
        "C holds the post with no reach left"
    );

    // Corrections arrive after their targets, and the corrected text is what shows.
    let draft = publish(&p, "draft", 3).await;
    assert_eq!(draft["number"], 2);
    let fix = publish_as(&p, PublishKind::Correction, 2, "final", 3).await;
    assert_eq!(fix["number"], 3);
    eventually!(post_text(&c, &key, 2).await.as_deref() == Some("final"));
    assert_eq!(post_text(&b, &key, 2).await.as_deref(), Some("final"));

    // A's neighbours are P and B. Posts 1, 2 and 3 each went to both: six forwards.
    eventually!(stat(&a, "forwarded") == 6);
    let forwarded_before = stat(&a, "forwarded");
    let hex = first["post"].as_str().unwrap();
    assert_eq!(outcome(&raw(pa, &push_body(2, 0, hex)).await), "duplicate");
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        stat(&a, "forwarded"),
        forwarded_before,
        "a duplicate never re-forwards"
    );

    // Hops 1 reaches only its direct neighbour: A holds it with no reach, B never gets it.
    let one = publish(&p, "neighbour only", 1).await;
    assert_eq!(one["number"], 4);
    eventually!(post_count(&a, &key).await == 3);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        post_count(&b, &key).await,
        2,
        "hops 1 must not reach beyond A"
    );
    assert_eq!(post_count(&c, &key).await, 2);

    // Status exposes the counters the demo uses.
    assert!(stat(&a, "pushes_stored") >= 3);
    assert!(stat(&p, "forwarded") >= 1);
}

#[tokio::test]
async fn unfollowed_push_is_ignored_without_verification_or_storage() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let p = start(&root, "P", free_address(), Some(feeds(p_dir, vec![]))).await;
    let published = publish(&p, "for followers only", 3).await;
    let hex = published["post"].as_str().unwrap();
    let x_address = free_address();
    let x = start(
        &root,
        "X",
        x_address,
        Some(serving(root.path("X-feeds"), vec![])),
    )
    .await;

    assert_eq!(
        outcome(&raw(x_address, &push_body(3, 0, hex)).await),
        "ignored"
    );
    assert_eq!(stat(&x, "feed_verifications"), 0);
    assert_eq!(stat(&x, "pushes_ignored"), 1);
    assert_eq!(stat(&x, "forwarded"), 0);
    let followed = must(&x, Request::FeedList).await;
    assert_eq!(followed, json!([]));
    assert!(!x.status()["feeds"]["publisher"].as_bool().unwrap());
    let _ = card;
}

#[tokio::test]
async fn late_device_catches_up_across_gaps_and_a_deep_feed() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let (aa, la) = (free_address(), free_address());
    let mut a_config = config(&root, "A", aa, Some(serving(root.path("A-feeds"), vec![])));
    a_config.discovery = true;
    let a = Node::start(a_config, Arc::new(|_| {})).await.unwrap();
    let p = start(&root, "P", free_address(), Some(feeds(p_dir, vec![aa]))).await;
    let mut l_config = config(
        &root,
        "L",
        la,
        Some(FeedsConfig {
            sync_from: vec![aa],
            ..feeds(root.path("L-feeds"), vec![aa])
        }),
    );
    l_config.discovery = true;
    let l = Node::start(l_config, Arc::new(|_| {})).await.unwrap();
    for node in [&a, &l] {
        follow(node, &card).await;
    }
    let link = |address| Request::LinkUp {
        address,
        kind: DiscoveryLinkKind::Lan,
        expected_peer: None,
    };
    let unlink = |address| Request::LinkDown { address };

    // L is linked to A for posts 1-9, then unlinked for 10-20, then linked again for 21-26.
    must(&a, link(la)).await;
    for n in 1..=9 {
        publish(&p, &format!("post {n}"), 3).await;
    }
    eventually!(post_count(&l, &key).await == 9);
    must(&a, unlink(la)).await;
    for n in 10..=20 {
        publish(&p, &format!("post {n}"), 3).await;
    }
    // Forwarding is asynchronous: wait until A has posts 10-20 before L is linked again.
    eventually!(post_count(&a, &key).await == 20);
    must(&a, link(la)).await;
    for n in 21..=26 {
        publish(&p, &format!("post {n}"), 3).await;
    }
    eventually!(post_count(&l, &key).await == 15);
    assert!(post_text(&l, &key, 15).await.is_none(), "L must lack 10-20");
    assert_eq!(stat(&l, "synced_items"), 0);
    eventually!(stat(&l, "forwarded") == 15);

    // A catch-up round from A fills the gap.
    must(&l, link(aa)).await;
    eventually!(post_count(&l, &key).await == 26);
    assert_eq!(post_text(&l, &key, 15).await.as_deref(), Some("post 15"));
    assert!(stat(&l, "synced_items") >= 11);
    // Items fetched by catch-up are never pushed back to the neighbour they came from:
    // L only pushed back the 15 posts that A pushed to it (1-9 and 21-26).
    assert_eq!(
        stat(&l, "forwarded"),
        15,
        "L must not echo synced items to A"
    );

    // A deep feed: thirty more posts that L can only get by sync, in more than one round.
    must(&a, unlink(la)).await;
    for n in 27..=56 {
        publish(&p, &format!("post {n}"), 3).await;
    }
    publish_as(&p, PublishKind::Correction, 12, "post 12, corrected", 3).await;
    eventually!(post_count(&a, &key).await == 56);
    let rounds_before = stat(&l, "sync_rounds");
    must(&l, link(aa)).await;
    eventually!(post_count(&l, &key).await >= 50);
    must(&l, link(aa)).await;
    eventually!(post_count(&l, &key).await == 56);
    assert!(
        stat(&l, "sync_rounds") >= rounds_before + 2,
        "the deep feed needs several rounds"
    );
    assert_eq!(
        post_text(&l, &key, 12).await.as_deref(),
        Some("post 12, corrected")
    );
}

#[tokio::test]
async fn clockless_post_expires_by_its_signed_lifetime_and_cannot_be_traded_back_alive() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let (aa, pa) = (free_address(), free_address());
    let a = start(&root, "A", aa, Some(serving(root.path("A-feeds"), vec![]))).await;
    follow(&a, &card).await;
    let p = start(&root, "P", pa, Some(feeds(p_dir, vec![aa]))).await;
    let short = must(
        &p,
        Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "short lived".into(),
            hops: Some(3),
            lifetime_ms: Some(1000),
        },
    )
    .await;
    eventually!(post_count(&a, &key).await == 1);
    sleep(Duration::from_millis(1400)).await;
    assert_eq!(
        post_count(&a, &key).await,
        0,
        "A must drop it after its lifetime"
    );
    assert_eq!(post_count(&p, &key).await, 0, "the publisher drops it too");

    // Trading the expired post back: a neighbour that reports its age past the lifetime is refused.
    let hex = short["post"].as_str().unwrap();
    assert_eq!(outcome(&raw(aa, &push_body(3, 1000, hex)).await), "expired");
    assert_eq!(post_count(&a, &key).await, 0);

    // A second feed from a node with no neighbours, so A's copies come only from the test.
    let (q_dir, q_card) = publisher_dir(&root, "q-feed");
    let q_key = q_card.key.to_string();
    follow(&a, &q_card).await;
    let q = start(&root, "Q", free_address(), Some(feeds(q_dir, vec![]))).await;
    let fresh = must(
        &q,
        Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "aged on arrival".into(),
            hops: Some(3),
            lifetime_ms: Some(1000),
        },
    )
    .await;
    let fresh_hex = fresh["post"].as_str().unwrap();
    assert_eq!(
        outcome(&raw(aa, &push_body(3, 1500, fresh_hex)).await),
        "expired"
    );
    assert_eq!(post_count(&a, &q_key).await, 0);
    // A bounded age keeps the item while it is still within its lifetime.
    let young = must(
        &q,
        Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "still young".into(),
            hops: Some(3),
            lifetime_ms: Some(5000),
        },
    )
    .await;
    let young_hex = young["post"].as_str().unwrap();
    assert_eq!(
        outcome(&raw(aa, &push_body(3, 100, young_hex)).await),
        "stored"
    );
    assert_eq!(post_count(&a, &q_key).await, 1);
}

#[tokio::test]
async fn clockless_node_discards_items_on_restart_and_trusted_node_keeps_them() {
    let root = Root::new();
    let listen = free_address();
    let (dir, card) = publisher_dir(&root, "clockless");
    let key = card.key.to_string();
    let node = start(&root, "R", listen, Some(feeds(dir.clone(), vec![]))).await;
    publish(&node, "kept until restart", 3).await;
    assert_eq!(post_count(&node, &key).await, 1);
    node.shutdown().await.unwrap();

    let node = start(&root, "R", listen, Some(feeds(dir.clone(), vec![]))).await;
    assert_eq!(
        post_count(&node, &key).await,
        1,
        "the node\'s own feed survives a clockless restart"
    );
    assert_eq!(
        must(&node, Request::FeedList)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let next = publish(&node, "after restart", 3).await;
    assert_eq!(
        next["number"], 2,
        "the publisher counter survives the restart"
    );
    node.shutdown().await.unwrap();

    let trusted_dir = root.path("trusted");
    FeedPublisher::create(&trusted_dir, None).unwrap();
    let trusted_key = FeedPublisher::open(&trusted_dir)
        .unwrap()
        .feed()
        .to_string();
    let trusted = |dir: PathBuf| FeedsConfig {
        trusted_wall_clock: true,
        ..feeds(dir, vec![])
    };
    let listen = free_address();
    let node = start(&root, "T", listen, Some(trusted(trusted_dir.clone()))).await;
    publish(&node, "kept with a clock", 3).await;
    node.shutdown().await.unwrap();
    let node = start(&root, "T", listen, Some(trusted(trusted_dir))).await;
    assert_eq!(post_count(&node, &trusted_key).await, 1);
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn request_flood_is_rate_limited() {
    let root = Root::new();
    let (dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let address = free_address();
    let node = start(&root, "A", address, Some(serving(dir, vec![]))).await;
    let _ = card;
    let started = Instant::now();
    // Protected handshakes cost time, so several clients send at once to outrun the 40/s refill.
    const CLIENTS: usize = 4;
    const PER_CLIENT: usize = 80;
    let body = list_body(&key);
    let mut clients = JoinSet::new();
    for _ in 0..CLIENTS {
        let body = body.clone();
        clients.spawn(async move {
            let (mut ok, mut limited) = (0_u64, 0_u64);
            for _ in 0..PER_CLIENT {
                let reply = raw(address, &body).await.unwrap();
                if reply["ok"] == true {
                    ok += 1;
                } else {
                    assert_eq!(reply["error"], "rate limited");
                    limited += 1;
                }
            }
            (ok, limited)
        });
    }
    let (mut ok, mut limited) = (0_u64, 0_u64);
    while let Some(result) = clients.join_next().await {
        let (client_ok, client_limited) = result.unwrap();
        ok += client_ok;
        limited += client_limited;
    }
    assert_eq!(ok + limited, (CLIENTS * PER_CLIENT) as u64);
    // The burst of 80, plus 40 per second of the run.
    let allowed = 80.0 + 40.0 * started.elapsed().as_secs_f64() + 1.0;
    assert!(
        (ok as f64) <= allowed,
        "more than the bucket allows passed: {ok} > {allowed}"
    );
    assert!(limited >= 1, "the flood was not limited");
    assert_eq!(stat(&node, "rate_limited"), limited);
}

#[tokio::test]
async fn malformed_oversized_and_wrong_kind_frames_are_rejected_and_text_still_works() {
    let root = Root::new();
    let (t1_address, t2_address) = (free_address(), free_address());
    let (_, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let sender_identity = Identity::generate().unwrap();
    let receiver_identity = Identity::generate().unwrap();
    let sender_path = root.path("sender.identity");
    let receiver_path = root.path("receiver.identity");
    storage::save_identity(&sender_path, &sender_identity).unwrap();
    storage::save_identity(&receiver_path, &receiver_identity).unwrap();

    let mut receiver_config = config(
        &root,
        "T1",
        t1_address,
        Some(serving(root.path("T1-feeds"), vec![])),
    );
    receiver_config.identity = receiver_path.clone();
    receiver_config.contacts = vec![sender_identity.public_key()];
    receiver_config.routes = vec![crate::Route {
        destination: sender_identity.id(),
        via: t2_address,
        expected_peer: None,
    }];
    let receiver = Node::start(receiver_config, Arc::new(|_| {}))
        .await
        .unwrap();
    let mut sender_config = config(&root, "T2", t2_address, None);
    sender_config.identity = sender_path.clone();
    sender_config.contacts = vec![receiver_identity.public_key()];
    sender_config.routes = vec![crate::Route {
        destination: receiver_identity.id(),
        via: t1_address,
        expected_peer: None,
    }];
    let sender = Node::start(sender_config, Arc::new(|_| {})).await.unwrap();

    let bad_frames: Vec<Vec<u8>> = vec![
        b"not json".to_vec(),
        br#"{"kind":"mystery"}"#.to_vec(),
        format!(r#"{{"kind":"list","feed":"{key}","extra":1}}"#).into_bytes(),
        format!(r#"{{"kind":"get","feed":"{key}","numbers":[1,2,3,4,5,6]}}"#).into_bytes(),
        format!(
            r#"{{"kind":"post","hops_left":1,"age_ms":0,"post":"{}"}}"#,
            "ab".repeat(MAX_FEED_POST_BYTES + 1)
        )
        .into_bytes(),
    ];
    for body in &bad_frames {
        let reply = raw(t1_address, body).await.unwrap();
        assert_eq!(
            reply["ok"],
            false,
            "accepted {}",
            String::from_utf8_lossy(body)
        );
    }
    // An oversized length prefix is refused before any body is read; the node keeps running.
    let mut stream = TcpStream::connect(t1_address).await.unwrap();
    stream.write_u32(40_000).await.unwrap();
    stream.write_all(&[0_u8; 16]).await.unwrap();
    let closed = timeout(Duration::from_secs(3), wire::read_bytes(&mut stream)).await;
    assert!(
        matches!(closed, Ok(Err(_))),
        "an oversized frame gets no reply"
    );
    assert!(stat(&receiver, "pushes_received") == 0);

    // A normal text message between the same nodes still works.
    let sent = call(
        &sender,
        Request::Send {
            reply: None,
            to: receiver_identity.id(),
            message: "still here".into(),
            timeout_ms: 5000,
            channel: None,
        },
    )
    .await;
    assert!(sent.is_ok(), "text after bad feed frames failed: {sent:?}");
    let inbox = must(&receiver, Request::Inbox { channel: None }).await;
    assert_eq!(inbox["entries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn feed_control_requests_report_clear_errors() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let node = start(&root, "P", free_address(), Some(feeds(p_dir, vec![]))).await;
    let bad_card = call(
        &node,
        Request::FeedFollow {
            card: "pathweft:feed/1/zz".into(),
        },
    )
    .await;
    assert!(bad_card.is_err());
    let unknown = call(
        &node,
        Request::FeedUnfollow {
            key: "ab".repeat(32),
        },
    )
    .await;
    assert!(unknown.unwrap_err().contains("not followed"));
    let hidden = call(
        &node,
        Request::FeedRead {
            key: "ab".repeat(32),
        },
    )
    .await;
    assert!(hidden.unwrap_err().contains("not followed"));
    let key = card.key.to_string();
    let published = publish(&node, "one", 2).await;
    assert_eq!(published["hops"], 2);
    assert_eq!(post_count(&node, &key).await, 1);
    let listed = must(&node, Request::FeedList).await;
    assert_eq!(listed[0]["key"], key);
    must(&node, Request::FeedUnfollow { key: key.clone() }).await;
    assert_eq!(must(&node, Request::FeedList).await, json!([]));

    let bare = start(
        &root,
        "NoKey",
        free_address(),
        Some(feeds(root.path("nokey"), vec![])),
    )
    .await;
    let refused = call(
        &bare,
        Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "x".into(),
            hops: None,
            lifetime_ms: None,
        },
    )
    .await;
    assert!(refused.unwrap_err().contains("no feed key"));
    let no_feeds = start(&root, "Plain", free_address(), None).await;
    assert!(call(&no_feeds, Request::FeedList).await.is_err());
    assert_eq!(no_feeds.status()["feeds"]["enabled"], false);
}

#[tokio::test]
async fn exchange_slots_are_bounded_and_refuse_when_busy() {
    let root = Root::new();
    let runtime = FeedRuntime::open(
        &feeds(root.path("busy"), vec![]),
        Arc::new(Identity::generate().unwrap()),
        false,
        "busy",
        Arc::new(|_| {}),
    )
    .unwrap();
    let held: Vec<_> = (0..MAX_CONCURRENT_EXCHANGES)
        .map(|_| runtime.exchanges.try_acquire().unwrap())
        .collect();
    let (mut client, mut server) = tokio::io::duplex(4096);
    runtime.serve_frame(&mut server, b"{}").await.unwrap();
    let reply: Reply = wire::read(&mut client).await.unwrap();
    assert_eq!(reply.error.as_deref(), Some("busy"));
    drop(held);
    runtime.serve_frame(&mut server, b"{}").await.unwrap();
    let reply: Reply = wire::read(&mut client).await.unwrap();
    assert!(
        reply.error.is_some(),
        "a malformed body is still answered with an error"
    );
    assert_eq!(runtime.status()["busy"], 1);
}

#[tokio::test]
async fn a_running_node_holds_its_feed_directory() {
    let root = Root::new();
    let (dir, _) = publisher_dir(&root, "held");
    let node = start(&root, "H", free_address(), Some(feeds(dir.clone(), vec![]))).await;
    let second = Node::start(
        config(
            &root,
            "H2",
            free_address(),
            Some(feeds(dir.clone(), vec![])),
        ),
        Arc::new(|_| {}),
    )
    .await;
    let message = match second {
        Ok(_) => panic!("a second node opened a held feed directory"),
        Err(error) => format!("{error:#}"),
    };
    assert!(message.contains("holds this feed directory"), "{message}");
    assert!(crate::feeds::check_no_running_node(&dir).is_err());
    node.shutdown().await.unwrap();
    assert!(crate::feeds::check_no_running_node(&dir).is_ok());
}

#[test]
fn relative_feed_dirs_resolve_against_the_config_file() {
    let root = Root::new();
    let path = root.path("node.json");
    fs::write(
        &path,
        json!({
            "name": "R",
            "identity": "id.json",
            "control_socket": "R.sock",
            "listen": "127.0.0.1:0",
            "feeds": {"dir": "feeds"}
        })
        .to_string(),
    )
    .unwrap();
    let parsed = Config::read(&path).unwrap();
    assert_eq!(parsed.feeds.unwrap().dir, root.path("feeds"));
}

/// One `PWF1` exchange over a Protected Link, returning the reply body as it arrived.
async fn raw_frame(address: SocketAddr, body: &[u8]) -> Vec<u8> {
    let tcp = TcpStream::connect(address).await.unwrap();
    let mut link = ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None))
        .await
        .unwrap();
    let mut frame = PREFIX.to_vec();
    frame.extend_from_slice(body);
    link.send_data(&frame).await.unwrap();
    link.recv_data().await.unwrap().unwrap()
}

#[tokio::test]
async fn default_config_answers_every_push_identically_and_refuses_catch_up() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let (q_dir, _) = publisher_dir(&root, "q-feed");
    let key = card.key.to_string();
    let p = start(&root, "P", free_address(), Some(feeds(p_dir, vec![]))).await;
    let q = start(&root, "Q", free_address(), Some(feeds(q_dir, vec![]))).await;
    let x_address = free_address();
    let x = start(
        &root,
        "X",
        x_address,
        Some(feeds(root.path("X-feeds"), vec![])),
    )
    .await;
    follow(&x, &card).await;

    let stored_hex = publish(&p, "one", 3).await["post"]
        .as_str()
        .unwrap()
        .to_string();
    let elsewhere_hex = publish(&q, "elsewhere", 3).await["post"]
        .as_str()
        .unwrap()
        .to_string();
    // Well-formed hex for the followed feed, with the last signature byte flipped.
    let mut tampered = feeds::decode_post_hex(&stored_hex).unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    let tampered_hex = encode_hex(&tampered);

    let replies = [
        raw_frame(x_address, &push_body(3, 0, &stored_hex)).await, // stored
        raw_frame(x_address, &push_body(3, 0, &stored_hex)).await, // duplicate
        raw_frame(x_address, &push_body(3, 0, &elsewhere_hex)).await, // not followed
        raw_frame(x_address, &push_body(3, 0, &tampered_hex)).await, // bad signature
    ];
    let expected = br#"{"ok":true,"outcome":"received"}"#;
    for reply in &replies {
        assert_eq!(
            reply.as_slice(),
            expected,
            "every push gets the same uniform reply"
        );
    }

    // The node's own counters still tell the truth.
    let status = x.status()["feeds"].clone();
    assert_eq!(status["serve_neighbours"], false);
    assert_eq!(status["pushes_received"], 4);
    assert_eq!(status["pushes_stored"], 1, "the new post was stored");
    assert_eq!(
        status["pushes_ignored"], 2,
        "the unfollowed and the tampered post were ignored"
    );
    assert_eq!(
        status["feed_verifications"], 3,
        "only followed posts were verified"
    );
    assert_eq!(status["forwarded"], 0);
    assert_eq!(post_count(&x, &key).await, 1);

    // Catch-up is refused, and counted.
    let listed = raw(x_address, &list_body(&key)).await.unwrap();
    assert_eq!(listed, json!({"ok": false, "error": "not available"}));
    let get_body =
        serde_json::to_vec(&json!({"kind": "get", "feed": key, "numbers": [1]})).unwrap();
    let fetched = raw(x_address, &get_body).await.unwrap();
    assert_eq!(fetched, json!({"ok": false, "error": "not available"}));
    assert_eq!(x.status()["feeds"]["catchup_refused"], 2);
}

#[tokio::test]
async fn publisher_restart_keeps_its_own_posts_and_accepts_corrections() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let (p_address, n_address) = (free_address(), free_address());
    let n = start(
        &root,
        "N",
        n_address,
        Some(feeds(root.path("N-feeds"), vec![])),
    )
    .await;
    follow(&n, &card).await;
    let p = start(
        &root,
        "P",
        p_address,
        Some(feeds(p_dir.clone(), vec![n_address])),
    )
    .await;
    let original = publish(&p, "original", 3).await;
    let number = original["number"].as_u64().unwrap();
    let brief = must(
        &p,
        Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "brief".into(),
            hops: Some(3),
            lifetime_ms: Some(1000),
        },
    )
    .await;
    let brief_number = brief["number"].as_u64().unwrap();
    eventually!(post_text(&n, &key, brief_number).await.is_some());
    eventually!(post_text(&n, &key, number).await.is_some());

    p.shutdown().await.unwrap();
    sleep(Duration::from_millis(1200)).await;
    let p = start(&root, "P", p_address, Some(feeds(p_dir, vec![n_address]))).await;
    assert_eq!(
        post_text(&p, &key, number).await.as_deref(),
        Some("original")
    );
    assert!(
        post_text(&p, &key, brief_number).await.is_none(),
        "an own post past its lifetime is gone after restart"
    );

    // A correction of a pre-restart post is accepted and reaches N, which holds the original.
    let fixed = must(
        &p,
        Request::FeedPublish {
            kind: PublishKind::Correction,
            target: number,
            text: "fixed".into(),
            hops: None,
            lifetime_ms: None,
        },
    )
    .await;
    assert_eq!(fixed["outcome"], "corrected");
    eventually!(post_text(&n, &key, number).await.as_deref() == Some("fixed"));

    // A correction whose target is no longer held is an error that names the cause.
    let refused = call(
        &p,
        Request::FeedPublish {
            kind: PublishKind::Correction,
            target: brief_number,
            text: "too late".into(),
            hops: None,
            lifetime_ms: None,
        },
    )
    .await;
    assert!(refused.unwrap_err().contains("target post still held"));
}

#[tokio::test]
async fn link_down_keeps_a_static_feed_neighbour_and_still_removes_a_dynamic_one() {
    let root = Root::new();
    let (p_dir, card) = publisher_dir(&root, "p-feed");
    let key = card.key.to_string();
    let (p_addr, static_addr, dyn_addr) = (free_address(), free_address(), free_address());
    let s = start(
        &root,
        "S",
        static_addr,
        Some(feeds(root.path("S-feeds"), vec![])),
    )
    .await;
    let d = start(
        &root,
        "D",
        dyn_addr,
        Some(feeds(root.path("D-feeds"), vec![])),
    )
    .await;
    for node in [&s, &d] {
        follow(node, &card).await;
    }

    let p = Node::start(
        linkable(&root, "P", p_addr, feeds(p_dir, vec![static_addr])),
        Arc::new(|_| {}),
    )
    .await
    .unwrap();
    assert_eq!(p.status()["feeds"]["neighbours"], 1);

    must(&p, link_up(static_addr)).await;
    must(&p, link_up(dyn_addr)).await;
    assert_eq!(p.status()["feeds"]["neighbours"], 2);

    publish(&p, "post 1", 3).await;
    eventually!(post_count(&s, &key).await == 1 && post_count(&d, &key).await == 1);

    // Static neighbours remain in the feed neighbour set after link_down.
    must(
        &p,
        Request::LinkDown {
            address: static_addr,
        },
    )
    .await;
    assert_eq!(p.status()["feeds"]["neighbours"], 2);

    publish(&p, "post 2", 3).await;
    eventually!(post_count(&s, &key).await == 2 && post_count(&d, &key).await == 2);

    // Dynamic-only neighbours are removed by link_down.
    must(&p, Request::LinkDown { address: dyn_addr }).await;
    assert_eq!(p.status()["feeds"]["neighbours"], 1);

    publish(&p, "post 3", 3).await;
    eventually!(post_count(&s, &key).await == 3);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(post_count(&d, &key).await, 2);

    // A second link_down when the address is absent from discovery's table still keeps the static neighbour.
    must(
        &p,
        Request::LinkDown {
            address: static_addr,
        },
    )
    .await;
    assert_eq!(p.status()["feeds"]["neighbours"], 1);

    publish(&p, "post 4", 3).await;
    eventually!(post_count(&s, &key).await == 4);

    p.shutdown().await.unwrap();
    s.shutdown().await.unwrap();
    d.shutdown().await.unwrap();
}

#[tokio::test]
async fn feed_new_card_and_ingest_control_requests() {
    let root = Root::new();

    // A node without `feeds` configured refuses all three new requests.
    let plain = start(&root, "Plain", free_address(), None).await;
    assert!(call(&plain, Request::FeedNew { name: None }).await.is_err());
    assert!(call(&plain, Request::FeedCard).await.is_err());
    assert!(
        call(&plain, Request::FeedIngest { hex: "00".into() })
            .await
            .is_err()
    );
    plain.shutdown().await.unwrap();

    // Starting with an empty feeds directory: no feed key yet.
    let p_dir = root.path("p-empty");
    let p_addr = free_address();
    let p = start(&root, "P", p_addr, Some(feeds(p_dir.clone(), vec![]))).await;
    assert_eq!(p.status()["feeds"]["publisher"], false);
    assert!(
        call(&p, Request::FeedCard)
            .await
            .unwrap_err()
            .contains("no feed key")
    );
    assert!(
        call(
            &p,
            Request::FeedNew {
                name: Some("bad name!".into()),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(p.status()["feeds"]["publisher"], false);

    let created = must(
        &p,
        Request::FeedNew {
            name: Some("alice".into()),
        },
    )
    .await;
    assert_eq!(p.status()["feeds"]["publisher"], true);
    let duplicate_new = call(&p, Request::FeedNew { name: None }).await.unwrap_err();
    assert!(duplicate_new.contains("already exists"), "{duplicate_new}");
    assert_eq!(must(&p, Request::FeedCard).await, created);

    let card = FeedCard::parse(created["card"].as_str().unwrap()).unwrap();
    let key = card.key.to_string();

    // Snapshot the fresh key and counter (next == 1) to create an equivocating post later.
    let p_copy_dir = root.path("p-copy");
    storage::private_directory(&p_copy_dir).unwrap();
    fs::copy(p_dir.join("feed.key"), p_copy_dir.join("feed.key")).unwrap();
    fs::copy(p_dir.join("feed.counter"), p_copy_dir.join("feed.counter")).unwrap();

    let post1 = publish(&p, "hello", 3).await;
    assert_eq!(post1["number"], 1);

    // After restart, the publisher and counter survive and continue at post 2.
    p.shutdown().await.unwrap();
    let p = start(&root, "P", p_addr, Some(feeds(p_dir, vec![]))).await;
    assert_eq!(p.status()["feeds"]["publisher"], true);
    assert_eq!(must(&p, Request::FeedCard).await, created);
    let post2 = publish(&p, "after restart", 3).await;
    assert_eq!(post2["number"], 2);
    let post3 = publish(&p, "to retract", 3).await;
    assert_eq!(post3["number"], 3);
    let corr2 = publish_as(&p, PublishKind::Correction, 2, "after restart, fixed", 3).await;
    assert_eq!(corr2["number"], 4);
    let retr3 = publish_as(&p, PublishKind::Retraction, 3, "", 3).await;
    assert_eq!(retr3["number"], 5);

    // Reader node with a static neighbour following the same feed: FeedIngest must not forward or offer.
    let n_addr = free_address();
    let n = start(
        &root,
        "N",
        n_addr,
        Some(feeds(root.path("N-feeds"), vec![])),
    )
    .await;
    follow(&n, &card).await;

    let r_dir = root.path("R-feeds");
    let r_addr = free_address();
    let r_cfg = || FeedsConfig {
        trusted_wall_clock: true,
        ..serving(r_dir.clone(), vec![n_addr])
    };
    let r = start(&root, "R", r_addr, Some(r_cfg())).await;

    let post1_hex = post1["post"].as_str().unwrap();
    let ignored = must(
        &r,
        Request::FeedIngest {
            hex: post1_hex.into(),
        },
    )
    .await;
    assert_eq!(ignored["outcome"], "Ignored(NotFollowed)");
    assert!(ignored["warning"].is_null());

    follow(&r, &card).await;
    let stored = must(
        &r,
        Request::FeedIngest {
            hex: post1_hex.into(),
        },
    )
    .await;
    assert_eq!(stored["outcome"], "Stored");
    assert!(stored["warning"].is_null());
    assert_eq!(post_text(&r, &key, 1).await.as_deref(), Some("hello"));

    // Locally ingested items have 0 hops left: never forwarded, never offered in list.
    sleep(Duration::from_millis(300)).await;
    assert_eq!(stat(&r, "forwarded"), 0);
    assert_eq!(post_count(&n, &key).await, 0);
    let offered = raw(r_addr, &list_body(&key)).await.unwrap();
    assert_eq!(offered["numbers"], json!([]));

    assert_eq!(
        must(
            &r,
            Request::FeedIngest {
                hex: post1_hex.into(),
            },
        )
        .await["outcome"],
        "Duplicate"
    );

    // Bad hex and tampered signature fail without altering state.
    assert!(
        call(
            &r,
            Request::FeedIngest {
                hex: "NOTHEX".into(),
            },
        )
        .await
        .is_err()
    );
    let mut tampered = feeds::decode_post_hex(post1_hex).unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(
        call(
            &r,
            Request::FeedIngest {
                hex: encode_hex(&tampered),
            },
        )
        .await
        .is_err()
    );
    assert_eq!(post_count(&r, &key).await, 1);

    // Corrections, retractions, and late retracted originals behave as in file mode.
    for (hex, expected) in [
        (post2["post"].as_str().unwrap(), "Stored"),
        (post3["post"].as_str().unwrap(), "Stored"),
        (corr2["post"].as_str().unwrap(), "Corrected"),
    ] {
        assert_eq!(
            must(&r, Request::FeedIngest { hex: hex.into() }).await["outcome"],
            expected
        );
    }
    assert_eq!(
        post_text(&r, &key, 2).await.as_deref(),
        Some("after restart, fixed")
    );
    assert_eq!(
        must(
            &r,
            Request::FeedIngest {
                hex: retr3["post"].as_str().unwrap().into(),
            },
        )
        .await["outcome"],
        "Retracted"
    );
    assert!(post_text(&r, &key, 3).await.is_none());
    assert_eq!(
        must(
            &r,
            Request::FeedIngest {
                hex: post3["post"].as_str().unwrap().into(),
            },
        )
        .await["outcome"],
        "Ignored(Retracted)"
    );

    // Equivocation returns Conflict with a warning and shows up in FeedRead and FeedList.
    let alt_post1 = FeedPublisher::open(&p_copy_dir)
        .unwrap()
        .publish(
            FeedPostKind::Post,
            0,
            "forged one",
            None,
            feeds::wall_clock_ms().unwrap(),
        )
        .unwrap();
    let conflict = must(
        &r,
        Request::FeedIngest {
            hex: encode_hex(&alt_post1.bytes),
        },
    )
    .await;
    assert_eq!(conflict["outcome"], "Conflict");
    assert!(
        conflict["warning"]
            .as_str()
            .unwrap()
            .contains("different bytes")
    );
    let read_r = must(&r, Request::FeedRead { key: key.clone() }).await;
    assert!(read_r["warning"].as_str().unwrap().contains("number 1"));
    let list_r = must(&r, Request::FeedList).await;
    assert!(list_r[0]["warning"].as_str().unwrap().contains("number 1"));

    // State and conflict survive node restart when trusted_wall_clock is enabled.
    r.shutdown().await.unwrap();
    let r = start(&root, "R", r_addr, Some(r_cfg())).await;
    assert_eq!(post_count(&r, &key).await, 2);
    assert_eq!(post_text(&r, &key, 1).await.as_deref(), Some("hello"));
    assert_eq!(
        post_text(&r, &key, 2).await.as_deref(),
        Some("after restart, fixed")
    );
    assert!(post_text(&r, &key, 3).await.is_none());
    assert!(
        must(&r, Request::FeedRead { key: key.clone() }).await["warning"]
            .as_str()
            .unwrap()
            .contains("number 1")
    );
    assert_eq!(
        must(
            &r,
            Request::FeedIngest {
                hex: post3["post"].as_str().unwrap().into(),
            },
        )
        .await["outcome"],
        "Ignored(Retracted)"
    );

    p.shutdown().await.unwrap();
    n.shutdown().await.unwrap();
    r.shutdown().await.unwrap();
}

#[test]
fn config_validation_refuses_unspecified_and_multicast_feed_targets() {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let root = Root::new();
    let mut settings = feeds(root.path("f"), vec![]);
    // Build the invalid addresses in memory so they are never written to a config file.
    for (ip, kind) in [
        (Ipv4Addr::UNSPECIFIED.into(), "unspecified"),
        (Ipv6Addr::UNSPECIFIED.into(), "unspecified"),
        (Ipv4Addr::new(224, 0, 0, 1).into(), "multicast"),
        (
            Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1).into(),
            "multicast",
        ),
        (Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().into(), "unspecified"),
        (
            Ipv4Addr::new(224, 0, 0, 1).to_ipv6_mapped().into(),
            "multicast",
        ),
    ] {
        let addr = SocketAddr::new(ip, 1);
        settings.neighbours = vec![addr];
        assert!(
            settings
                .validate()
                .unwrap_err()
                .to_string()
                .contains(&format!("feed neighbour address is {kind}"))
        );
        settings.neighbours.clear();
        settings.sync_from = vec![addr];
        assert!(
            settings
                .validate()
                .unwrap_err()
                .to_string()
                .contains(&format!("feed sync_from address is {kind}"))
        );
    }
}

fn publisher_runtime(root: &Root, neighbours: Vec<SocketAddr>) -> (Arc<FeedRuntime>, FeedCard) {
    let (dir, card) = publisher_dir(root, "publisher");
    let runtime = FeedRuntime::open(
        &feeds(dir, neighbours),
        Arc::new(Identity::generate().unwrap()),
        false,
        "publisher",
        Arc::new(|_| {}),
    )
    .unwrap();
    (runtime, card)
}

fn publish_direct(runtime: &FeedRuntime) -> u64 {
    runtime
        .publish(PublishKind::Post, 0, "news", None, None)
        .unwrap()["number"]
        .as_u64()
        .unwrap()
}

async fn receive_feed_request(
    listener: &tokio::net::TcpListener,
) -> (ProtectedStream<TcpStream>, protocol::Request) {
    timeout(Duration::from_secs(30), async {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut link = ProtectedStream::accept_responder(tcp, LinkAuthConfig::anonymous(None))
            .await
            .unwrap();
        let raw = link.recv_data().await.unwrap().unwrap();
        let request = serde_json::from_slice(raw.strip_prefix(PREFIX).unwrap()).unwrap();
        (link, request)
    })
    .await
    .unwrap()
}

async fn answer_feed(stream: &mut ProtectedStream<TcpStream>, reply: &Reply) {
    stream
        .send_data(&serde_json::to_vec(reply).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
async fn retries_wait_for_the_schedule_and_count_only_the_final_failure() {
    let root = Root::new();
    let relay = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    let (runtime, _) = publisher_runtime(&root, vec![relay.local_addr().unwrap()]);
    let mut jobs = JoinSet::new();
    runtime.spawn_into(&mut jobs);
    publish_direct(&runtime);

    let (mut stream, _) = receive_feed_request(&relay).await;
    tokio::time::pause();
    let mut last_age = 0;
    for delay in [2, 8, 30] {
        answer_feed(&mut stream, &Reply::failure("rate limited")).await;
        // The worker releases its exchange slot when it receives the reply.
        drop(
            runtime
                .exchanges
                .acquire_many(MAX_CONCURRENT_EXCHANGES as u32)
                .await
                .unwrap(),
        );
        assert_eq!(runtime.status()["push_failed"], 0);
        // No retry can open a connection before its wait has elapsed.
        assert!(
            timeout(
                Duration::from_secs(delay) - Duration::from_millis(1),
                relay.accept()
            )
            .await
            .is_err()
        );
        let (next, request) = receive_feed_request(&relay).await;
        let protocol::Request::Post { age_ms, .. } = request else {
            panic!("expected a push")
        };
        assert!(age_ms >= last_age + delay * 1000);
        last_age = age_ms;
        stream = next;
    }
    answer_feed(&mut stream, &Reply::failure("refused")).await;
    drop(
        runtime
            .exchanges
            .acquire_many(MAX_CONCURRENT_EXCHANGES as u32)
            .await
            .unwrap(),
    );
    assert_eq!(runtime.status()["forwarded"], 1);
    assert_eq!(runtime.status()["push_failed"], 1);
    assert!(timeout(EXCHANGE_TIMEOUT, relay.accept()).await.is_err());
    jobs.shutdown().await;
}

#[tokio::test]
async fn link_down_cancels_retries_and_keeps_static_neighbours_usable() {
    let root = Root::new();
    let relay = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    let address = relay.local_addr().unwrap();
    let (runtime, _) = publisher_runtime(&root, vec![address]);
    let mut jobs = JoinSet::new();
    runtime.spawn_into(&mut jobs);
    publish_direct(&runtime);
    let (mut stream, _) = receive_feed_request(&relay).await;
    tokio::time::pause();
    answer_feed(&mut stream, &Reply::failure("refused")).await;
    drop(
        runtime
            .exchanges
            .acquire_many(MAX_CONCURRENT_EXCHANGES as u32)
            .await
            .unwrap(),
    );
    publish_direct(&runtime);
    runtime.neighbour_down(address);
    assert!(
        timeout(
            PUSH_RETRY_DELAYS[0] + Duration::from_secs(1),
            relay.accept()
        )
        .await
        .is_err()
    );
    assert_eq!(runtime.status()["push_failed"], 0);
    assert_eq!(runtime.status()["neighbours"], 1);

    publish_direct(&runtime);
    let (mut stream, _) = receive_feed_request(&relay).await;
    answer_feed(&mut stream, &Reply::outcome(Outcome::Received)).await;
    assert_eq!(runtime.status()["forwarded"], 2);
    jobs.shutdown().await;
}

#[tokio::test]
async fn a_stalled_neighbour_does_not_delay_a_healthy_neighbour() {
    let root = Root::new();
    let first = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    let second = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    // Visit the stalled neighbour first in address order.
    let (slow, fast) = if first.local_addr().unwrap() < second.local_addr().unwrap() {
        (first, second)
    } else {
        (second, first)
    };
    let (runtime, _) = publisher_runtime(
        &root,
        vec![slow.local_addr().unwrap(), fast.local_addr().unwrap()],
    );
    let mut jobs = JoinSet::new();
    runtime.spawn_into(&mut jobs);
    publish_direct(&runtime);
    let (_stalled, _) = receive_feed_request(&slow).await;
    let (mut healthy, _) = receive_feed_request(&fast).await;
    answer_feed(&mut healthy, &Reply::outcome(Outcome::Received)).await;
    assert_eq!(runtime.status()["exchanges_failed"], 0);
    jobs.shutdown().await;
}

#[tokio::test]
async fn a_full_forward_queue_counts_dropped_items() {
    let root = Root::new();
    let relay = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    let (runtime, card) = publisher_runtime(&root, vec![relay.local_addr().unwrap()]);
    let number = publish_direct(&runtime);
    let mut jobs = JoinSet::new();
    runtime.spawn_into(&mut jobs);
    let (_stalled, _) = receive_feed_request(&relay).await;
    for _ in 0..FORWARD_QUEUE {
        runtime.schedule(card.key, number, None);
    }
    assert_eq!(runtime.status()["forward_dropped"], 0);
    runtime.schedule(card.key, number, None);
    assert_eq!(runtime.status()["forward_dropped"], 1);
    jobs.shutdown().await;
}

#[tokio::test]
async fn a_hung_catchup_does_not_delay_the_debounced_save() {
    let root = Root::new();
    let (_, card) = publisher_dir(&root, "publisher");
    let (_, second_card) = publisher_dir(&root, "second");
    let relay = tokio::net::TcpListener::bind(free_address()).await.unwrap();
    let dir = root.path("follower");
    let mut settings = feeds(dir.clone(), vec![]);
    settings.sync_from = vec![relay.local_addr().unwrap()];
    let runtime = FeedRuntime::open(
        &settings,
        Arc::new(Identity::generate().unwrap()),
        false,
        "follower",
        Arc::new(|_| {}),
    )
    .unwrap();
    runtime.follow(&card.to_string()).unwrap();
    runtime.flush();
    let mut jobs = JoinSet::new();
    runtime.spawn_into(&mut jobs);
    let (_stalled, request) = receive_feed_request(&relay).await;
    assert!(matches!(request, protocol::Request::List { .. }));

    tokio::time::pause();
    runtime.follow(&second_card.to_string()).unwrap();
    assert!(runtime.dirty.load(Ordering::Relaxed));
    sleep(Duration::from_millis(SAVE_DEBOUNCE_MS) + Duration::from_secs(1)).await;
    assert_eq!(runtime.status()["exchanges_failed"], 0);
    let saved = NodeFollows::open(&dir, 0, None).unwrap();
    assert!(saved.store.followed().contains(&second_card.key));
    jobs.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_gets_the_feed_reply_after_two_seconds() {
    let root = Root::new();
    let (dir, card) = publisher_dir(&root, "publisher");
    let runtime = FeedRuntime::open(
        &serving(dir, vec![]),
        Arc::new(Identity::generate().unwrap()),
        false,
        "publisher",
        Arc::new(|_| {}),
    )
    .unwrap();
    runtime.follow(&card.to_string()).unwrap();
    let request = serde_json::to_vec(&protocol::Request::List {
        feed: card.key.to_string(),
    })
    .unwrap();
    // A one-byte buffer forces the writer to wait until the reader starts.
    let (mut reader, mut writer) = tokio::io::duplex(1);
    let (served, reply) = tokio::join!(runtime.serve_frame(&mut writer, &request), async {
        sleep(Duration::from_secs(3)).await;
        timeout(Duration::from_secs(1), wire::read::<Reply, _>(&mut reader)).await
    });
    served.unwrap();
    assert_eq!(reply.unwrap().unwrap().numbers, Some(vec![]));
}
