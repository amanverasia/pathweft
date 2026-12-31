use super::*;
use crate::{
    Config, DiscoveryLink, DiscoveryLinkKind, FeedsConfig, MailboxConfig, MailboxRelay, Node,
    PublishKind, Request, Route, feeds::FeedPublisher, storage,
};
use pathweft_core::{
    Identity, InviteCard, NodeId, PublicKey,
    discovery::{Code, Frame},
};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixStream},
    time::{sleep, timeout},
};
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = PathBuf::from(format!("/tmp/pw-prot-{tag}-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn free_addr() -> SocketAddr {
    crate::test_ports::free_loopback_addr()
}

struct TestPeer {
    dir: TempDir,
    name: String,
    addr: SocketAddr,
    key: PublicKey,
    id: NodeId,
    events: Arc<Mutex<Vec<Value>>>,
    node: Option<Node>,
}

impl TestPeer {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let identity = Identity::generate().unwrap();
        storage::save_identity(&dir.path("identity.json"), &identity).unwrap();
        Self {
            dir,
            name: name.to_owned(),
            addr: free_addr(),
            key: identity.public_key(),
            id: identity.id(),
            events: Arc::default(),
            node: None,
        }
    }

    fn config(&self, configure: impl FnOnce(&mut Config)) -> Config {
        let mut cfg = Config {
            name: self.name.clone(),
            identity: self.dir.path("identity.json"),
            control_socket: self.dir.path("control.sock"),
            listen: self.addr,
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
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        configure(&mut cfg);
        cfg
    }

    async fn start(&mut self, configure: impl FnOnce(&mut Config)) {
        let cfg = self.config(configure);
        let events = self.events.clone();
        let node = Node::start(cfg, Arc::new(move |ev| events.lock().unwrap().push(ev)))
            .await
            .unwrap();
        self.addr = node.status()["listen"].as_str().unwrap().parse().unwrap();
        self.node = Some(node);
    }

    fn node(&self) -> &Node {
        self.node.as_ref().unwrap()
    }

    async fn stop(&mut self) {
        if let Some(node) = self.node.take() {
            node.shutdown().await.unwrap();
        }
    }

    fn has_event(&self, event: &str) -> bool {
        self.events
            .lock()
            .unwrap()
            .iter()
            .any(|v| v["event"] == event)
    }
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    timeout(Duration::from_secs(6), async {
        while !cond() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"));
}

async fn texts(peer: &TestPeer) -> Vec<String> {
    let list = peer.node().request(Request::Inbox { channel: None }).await;
    assert!(list.ok, "{:?}", list.error);
    let mut out = Vec::new();
    for entry in list.result.unwrap()["entries"].as_array().unwrap() {
        let id: Uuid = entry["message_id"].as_str().unwrap().parse().unwrap();
        let read = peer
            .node()
            .request(Request::InboxRead {
                message_id: id,
                source: None,
                channel: None,
            })
            .await;
        assert!(read.ok, "{:?}", read.error);
        out.push(read.result.unwrap()["text"].as_str().unwrap().to_owned());
    }
    out
}

async fn send_ok(from: &TestPeer, to: &TestPeer, text: &str) {
    let rep = from
        .node()
        .request(Request::Send {
            reply: None,
            to: to.id,
            message: text.into(),
            timeout_ms: 4000,
            channel: None,
        })
        .await;
    assert!(rep.ok, "send `{text}` failed: {:?}", rep.error);
}

#[tokio::test]
async fn manual_abc_forwarding_and_tcp_pool_reuse_with_expected_peer() {
    let (mut a, mut b, mut c) = (TestPeer::new("A"), TestPeer::new("B"), TestPeer::new("C"));

    b.start(|cfg| {
        cfg.public_relay = true;
        cfg.routes = vec![
            Route {
                destination: a.id,
                via: a.addr,
                expected_peer: None,
            },
            Route {
                destination: c.id,
                via: c.addr,
                expected_peer: None,
            },
        ];
    })
    .await;
    a.start(|cfg| {
        cfg.contacts = vec![c.key];
        cfg.routes = vec![Route {
            destination: c.id,
            via: b.addr,
            expected_peer: Some(b.key),
        }];
    })
    .await;
    c.start(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: b.addr,
            expected_peer: None,
        }];
    })
    .await;

    for n in 1..=3 {
        send_ok(&a, &c, &format!("msg-{n}")).await;
    }
    send_ok(&c, &a, "reply-from-c").await;

    assert_eq!(
        texts(&c).await,
        vec!["msg-1".to_owned(), "msg-2".to_owned(), "msg-3".to_owned()]
    );
    assert_eq!(texts(&a).await, vec!["reply-from-c".to_owned()]);
    // Pooled TCP link: A holds 1 outbound persistent link to B across all 3 sends.
    assert_eq!(a.node().status()["active_protected_links"], 1);
    assert_eq!(a.node().status()["link_auth_failures"], 0);
    // B counts a forwarded frame just after writing it, so the last receipt can reach its sender
    // before B counts it; on one CPU wait for the count (E-25).
    timeout(Duration::from_secs(10), async {
        while b.node().status()["forwarded"].as_u64().unwrap() < 8 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B counts all 8 forwarded frames");

    // Pin wrong expected_peer for B on A -> aborted at Msg 2 before Msg 3 or application frame.
    let impostor = Identity::generate().unwrap().public_key();
    let upd = a
        .node()
        .request(Request::Route {
            to: c.id,
            via: b.addr,
            expected_peer: Some(impostor),
        })
        .await;
    assert!(upd.ok, "{:?}", upd.error);
    let fail = a
        .node()
        .request(Request::Send {
            reply: None,
            to: c.id,
            message: "blocked-by-pin".into(),
            timeout_ms: 2000,
            channel: None,
        })
        .await;
    assert!(!fail.ok);
    assert!(a.node().status()["link_auth_failures"].as_u64().unwrap() >= 1);
    assert!(a.has_event("link_auth_failed"));
    assert_eq!(texts(&c).await.len(), 3);

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test]
async fn downgrade_refusal_old_plaintext_frames_are_refused() {
    let mut prot = TestPeer::new("prot");
    prot.start(|_| {}).await;

    // 1. Raw legacy 0x00 frame prefix with stream kept open must be refused immediately at byte 0.
    let mut raw = TcpStream::connect(prot.addr).await.unwrap();
    raw.write_all(&[0x00, 0x00, 0x00, 0x05, b'h', b'e', b'l', b'l', b'o'])
        .await
        .unwrap();
    let mut eof = [0_u8; 1];
    let closed_at_once = timeout(Duration::from_millis(500), raw.read(&mut eof))
        .await
        .expect("protected listener must reject 0x00 prefix immediately without waiting");
    assert!(matches!(closed_at_once, Ok(0) | Err(_)));

    // 2. A plaintext JSON frame without the protected handshake is refused too.
    let mut plain = TcpStream::connect(prot.addr).await.unwrap();
    plain
        .write_all(br#"{"t":"hello","link":"00000000-0000-0000-0000-000000000001","heard":[],"powered":true}"#)
        .await
        .unwrap();
    let mut eof = [0_u8; 128];
    let refused = timeout(Duration::from_millis(500), plain.read(&mut eof))
        .await
        .expect("plaintext JSON must not be answered on the protected listener");
    assert!(matches!(refused, Ok(0) | Err(_)));
    assert_eq!(prot.node().status()["delivered_texts"], 0);

    prot.stop().await;
}

#[tokio::test]
async fn discovered_abc_forwarding_over_protected_links() {
    let (mut a, mut b, mut c) = (TestPeer::new("A"), TestPeer::new("B"), TestPeer::new("C"));
    let (b_addr, c_addr) = (b.addr, c.addr);

    b.start(|cfg| {
        cfg.public_relay = true;
        cfg.discovery = true;
        cfg.links = vec![
            DiscoveryLink {
                address: a.addr,
                kind: DiscoveryLinkKind::Lan,
                expected_peer: None,
            },
            DiscoveryLink {
                address: c_addr,
                kind: DiscoveryLinkKind::Lan,
                expected_peer: None,
            },
        ];
    })
    .await;
    a.start(|cfg| {
        cfg.contacts = vec![c.key];
        cfg.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: Some(b.key),
        }];
    })
    .await;
    c.start(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.links = vec![DiscoveryLink {
            address: b_addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        }];
    })
    .await;

    wait_for("A binds to B", || {
        a.node().status()["discovery"]["neighbours"] == 1
    })
    .await;
    wait_for("B binds to A and C", || {
        b.node().status()["discovery"]["neighbours"] == 2
    })
    .await;
    wait_for("C binds to B", || {
        c.node().status()["discovery"]["neighbours"] == 1
    })
    .await;

    send_ok(&a, &c, "discovered protected A->C").await;
    send_ok(&c, &a, "discovered protected C->A").await;
    assert_eq!(
        texts(&c).await,
        vec!["discovered protected A->C".to_owned()]
    );
    assert_eq!(
        texts(&a).await,
        vec!["discovered protected C->A".to_owned()]
    );

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test]
async fn direct_mailbox_pwm1_and_pma1_over_protected_links_and_peer_mismatch() {
    let (mut relay, mut sender, mut recip) =
        (TestPeer::new("R"), TestPeer::new("S"), TestPeer::new("C"));

    relay
        .start(|cfg| {
            cfg.public_relay = true;
            cfg.mailbox = Some(MailboxConfig {
                max_wait_ms: 120_000,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            });
        })
        .await;
    sender
        .start(|cfg| {
            cfg.contacts = vec![recip.key];
        })
        .await;
    let sender_addr = sender.addr;
    recip
        .start(|cfg| {
            cfg.contacts = vec![sender.key];
            cfg.routes = vec![Route {
                destination: sender.id,
                via: sender_addr,
                expected_peer: None,
            }];
        })
        .await;

    // 1. Invite creation + PMA1 redeem over ProtectedLink.
    let inv = relay
        .node()
        .request(Request::MailboxInviteNew {
            max_labels: Some(2),
            ttl_ms: None,
            no_expiry: false,
            max_wait_ms: None,
            address: Some(relay.addr),
            note: Some("prot".into()),
        })
        .await;
    assert!(inv.ok, "{:?}", inv.error);
    let card_text = inv.result.unwrap()["card"].as_str().unwrap().to_owned();
    let label = Uuid::new_v4();

    let redeem = recip
        .node()
        .request(Request::MailboxRedeem {
            card: card_text.clone(),
            labels: vec![label],
            contact_labels: Vec::new(),
            identity: None,
        })
        .await;
    assert!(redeem.ok, "{:?}", redeem.error);

    // 2. Stop recipient, deposit offline message via PWM1 over ProtectedLink, restart recipient.
    recip.stop().await;
    let dep = sender
        .node()
        .request(Request::QueueMailbox {
            reply: None,
            to: recip.id,
            message: "protected offline mailbox hello".into(),
            relay: MailboxRelay {
                public_key: relay.key,
                address: Some(relay.addr),
            },
            label,
            ttl_ms: 60_000,
            channel: None,
        })
        .await;
    assert!(dep.ok, "{:?}", dep.error);
    let msg_id = dep.result.unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wait_for("relay stores copy", || {
        relay.node().status()["mailbox"]["stored"] == 1
    })
    .await;

    recip
        .start(|cfg| {
            cfg.contacts = vec![sender.key];
            cfg.routes = vec![Route {
                destination: sender.id,
                via: sender_addr,
                expected_peer: None,
            }];
        })
        .await;
    wait_for("recipient collects & acks", || {
        relay.node().status()["mailbox"]["retired"] == 1
    })
    .await;
    wait_for("sender gets receipt", || {
        sender.node().status()["receipts"] == 1
    })
    .await;
    assert_eq!(
        texts(&recip).await,
        vec!["protected offline mailbox hello".to_owned()]
    );
    let outbox = sender.node().request(Request::Outbox).await;
    assert_eq!(
        outbox.result.unwrap()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == msg_id)
            .unwrap()["state"],
        "delivered"
    );

    // 3. Mismatched relay identity at fake relay listener fails at Msg 2 BEFORE sending Msg 3.
    let impostor = Identity::generate().unwrap();
    let fake_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_addr = fake_listener.local_addr().unwrap();
    let fake_task = tokio::spawn(async move {
        let (stream, _) = fake_listener.accept().await.unwrap();
        let res = ProtectedStream::accept_responder(
            stream,
            LinkAuthConfig::public_relay(&impostor, None),
        )
        .await;
        matches!(res, Err(HandshakeError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof)
    });
    let parsed_card = InviteCard::parse(&card_text).unwrap();
    let forged_card = InviteCard::new(relay.key, parsed_card.secret.clone(), Some(fake_addr))
        .unwrap()
        .to_string();
    let mut rogue = TestPeer::new("rogue_client");
    rogue.start(|_| {}).await;
    let rogue_res = rogue
        .node()
        .request(Request::MailboxRedeem {
            card: forged_card,
            labels: vec![Uuid::new_v4()],
            contact_labels: Vec::new(),
            identity: None,
        })
        .await;
    assert!(!rogue_res.ok);
    assert!(rogue.has_event("link_auth_failed"));
    assert!(
        fake_task.await.unwrap(),
        "initiator must abort at Msg 2 without sending Msg 3"
    );

    rogue.stop().await;
    recip.stop().await;
    sender.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn direct_mailbox_accepts_unknown_phone_requests_without_public_relay() {
    let mut relay = TestPeer::new("M");
    relay
        .start(|cfg| {
            cfg.public_relay = false;
            cfg.relay = false;
            cfg.mailbox = Some(MailboxConfig {
                max_wait_ms: 120_000,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            });
        })
        .await;
    assert_eq!(relay.node().status()["public_relay"], false);

    let unknown = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let label = Uuid::new_v4();
    let reg = relay
        .node()
        .request(Request::RegisterMailbox {
            label,
            public_key: recipient.public_key(),
        })
        .await;
    assert!(reg.ok, "{:?}", reg.error);
    let packet = unknown
        .seal(
            recipient.public_key(),
            pathweft_core::Payload::Text {
                text: "from an unknown phone".into(),
                reply: None,
                sent_at_ms: crate::outbox::now_ms().unwrap(),
            },
        )
        .unwrap();
    let deposit = crate::mailbox::Deposit::new(
        MailboxRelay {
            public_key: relay.key,
            address: Some(relay.addr),
        },
        label,
        recipient.public_key(),
        &packet,
    )
    .unwrap();
    // The phone does not know the mailbox before the request: anonymous link handshake.
    let tcp = TcpStream::connect(relay.addr).await.unwrap();
    let link = ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None))
        .await
        .unwrap();
    let stored = crate::mailbox::protocol::deposit(
        crate::mailbox::protocol::Transport::Protected(Box::new(link)),
        &deposit,
        crate::outbox::now_ms().unwrap() + 120_000,
        120_000,
        &|| true,
    )
    .await
    .unwrap();
    assert_eq!(stored, crate::mailbox::DepositResult::Stored);
    assert_eq!(relay.node().status()["mailbox"]["stored"], 1);
    assert_eq!(relay.node().status()["public_relay"], false);

    // The official client pins the mailbox key; a mailbox that is not a public relay still
    // proves its identity on the handshake.
    let mut sender = TestPeer::new("S");
    sender
        .start(|cfg| {
            cfg.contacts = vec![recipient.public_key()];
        })
        .await;
    let queued = sender
        .node()
        .request(Request::QueueMailbox {
            reply: None,
            to: recipient.id(),
            message: "from the pinned client".into(),
            relay: MailboxRelay {
                public_key: relay.key,
                address: Some(relay.addr),
            },
            label,
            ttl_ms: 60_000,
            channel: None,
        })
        .await;
    assert!(queued.ok, "{:?}", queued.error);
    wait_for("mailbox stores the pinned client copy", || {
        relay.node().status()["mailbox"]["stored"] == 2
    })
    .await;
    assert!(!sender.has_event("link_auth_failed"));
    assert_eq!(relay.node().status()["public_relay"], false);
    // Accepting mailbox requests did not make the node a public relay or forward for strangers.
    assert_eq!(relay.node().status()["forwarded"], 0);
    sender.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn personal_mailbox_proves_identity_only_on_accepted_links() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_addr = listener.local_addr().unwrap();
    let contact = Identity::generate().unwrap();
    let mut desktop = TestPeer::new("desk");
    desktop
        .start(|cfg| {
            cfg.public_relay = false;
            cfg.mailbox = Some(MailboxConfig {
                max_wait_ms: 120_000,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            });
            cfg.contacts = vec![contact.public_key()];
            cfg.routes = vec![Route {
                destination: contact.id(),
                via: listener_addr,
                expected_peer: None,
            }];
        })
        .await;
    let accept = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let link = ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None))
            .await
            .unwrap();
        link.peer_identity()
    });
    let send = desktop.node().request(Request::Send {
        reply: None,
        to: contact.id(),
        message: "outgoing".into(),
        timeout_ms: 500,
        channel: None,
    });
    let (sent, peer_identity) = tokio::join!(timeout(Duration::from_secs(3), send), accept);
    let _ = sent;
    assert_eq!(
        peer_identity.unwrap(),
        None,
        "a personal desktop with a mailbox stays anonymous on an outgoing link"
    );
    // Its pinned client still gets the proof on the link it accepts.
    let tcp = TcpStream::connect(desktop.addr).await.unwrap();
    let link =
        ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(Some(desktop.key)))
            .await
            .expect("a mailbox proves its identity on links it accepts");
    assert_eq!(link.peer_identity(), Some(desktop.key));
    desktop.stop().await;
}

#[tokio::test]
async fn personal_phone_without_relay_or_mailbox_does_not_prove_an_identity() {
    let mut phone = TestPeer::new("P");
    phone
        .start(|cfg| {
            cfg.public_relay = false;
            cfg.mailbox = None;
        })
        .await;
    // A pinned client expects the node's key; an anonymous responder cannot satisfy it.
    let tcp = TcpStream::connect(phone.addr).await.unwrap();
    let pinned =
        ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(Some(phone.key))).await;
    assert!(
        pinned.is_err(),
        "an anonymous phone must not present 0x01 identity"
    );
    phone.stop().await;
}

#[tokio::test]
async fn direct_feed_pwf1_push_and_catchup_over_protected_links() {
    let (mut relay, mut sub) = (TestPeer::new("feed_relay"), TestPeer::new("feed_sub"));
    let pub_dir = relay.dir.path("publisher");
    let card = FeedPublisher::create(&pub_dir, Some("prot-news".into())).unwrap();

    // Start subscriber first so we know its address for push, then relay with serve_neighbours.
    sub.start(|cfg| {
        cfg.feeds = Some(FeedsConfig {
            dir: cfg.control_socket.with_file_name("feeds"),
            neighbours: Vec::new(),
            trusted_wall_clock: true,
            sync_from: vec![relay.addr],
            sync_interval_secs: 30,
            serve_neighbours: false,
        });
    })
    .await;
    assert!(
        sub.node()
            .request(Request::FeedFollow {
                card: card.to_string()
            })
            .await
            .ok
    );

    relay
        .start(|cfg| {
            cfg.public_relay = true;
            cfg.feeds = Some(FeedsConfig {
                dir: pub_dir.clone(),
                neighbours: vec![sub.addr],
                trusted_wall_clock: true,
                sync_from: Vec::new(),
                sync_interval_secs: 30,
                serve_neighbours: true,
            });
        })
        .await;

    // 1. Push post 1 over ProtectedLink.
    let p1 = relay
        .node()
        .request(Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "protected push 1".into(),
            hops: Some(3),
            lifetime_ms: None,
        })
        .await;
    assert!(p1.ok, "{:?}", p1.error);
    let feed_key = card.key.to_string();
    wait_for("sub receives pushed feed post 1", || {
        relay.node().status()["feeds"]["forwarded"] == 1
    })
    .await;
    wait_for("sub stores post 1", || {
        sub.node().status()["feeds"]["pushes_stored"] == 1
    })
    .await;

    // 2. Publish post 2 with no push neighbour -> second subscriber catches up via Protected PWF1.
    let mut late = TestPeer::new("feed_late");
    let relay_addr = relay.addr;
    let p2 = relay
        .node()
        .request(Request::FeedPublish {
            kind: PublishKind::Post,
            target: 0,
            text: "protected catchup 2".into(),
            hops: Some(3),
            lifetime_ms: None,
        })
        .await;
    assert!(p2.ok, "{:?}", p2.error);

    late.start(|cfg| {
        cfg.feeds = Some(FeedsConfig {
            dir: cfg.control_socket.with_file_name("feeds"),
            neighbours: Vec::new(),
            trusted_wall_clock: true,
            sync_from: vec![relay_addr],
            sync_interval_secs: 30,
            serve_neighbours: false,
        });
    })
    .await;
    assert!(
        late.node()
            .request(Request::FeedFollow {
                card: card.to_string()
            })
            .await
            .ok
    );
    wait_for("late catches up both posts over protected PWF1", || {
        late.node().status()["feeds"]["synced_items"] == 2
    })
    .await;
    let read = late
        .node()
        .request(Request::FeedRead {
            key: feed_key.clone(),
        })
        .await;
    assert!(read.ok, "{:?}", read.error);
    let posts: Vec<_> = read.result.unwrap()["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(posts, vec!["protected push 1", "protected catchup 2"]);

    late.stop().await;
    sub.stop().await;
    relay.stop().await;
}

async fn write_attach(stream: &mut UnixStream, json_bytes: &[u8]) {
    stream.write_u32(json_bytes.len() as u32).await.unwrap();
    stream.write_all(json_bytes).await.unwrap();
    stream.flush().await.unwrap();
}

async fn spawn_tapped_raw_pipe(
    sock_a: PathBuf,
    attach_a: AdapterAttach,
    sock_b: PathBuf,
    attach_b: AdapterAttach,
) -> (Arc<Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>) {
    let mut ua = UnixStream::connect(&sock_a).await.unwrap();
    let mut ub = UnixStream::connect(&sock_b).await.unwrap();
    write_attach(&mut ua, &serde_json::to_vec(&attach_a).unwrap()).await;
    write_attach(&mut ub, &serde_json::to_vec(&attach_b).unwrap()).await;

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cap_clone = captured.clone();
    let handle = tokio::spawn(async move {
        let (mut ra, mut wa) = ua.into_split();
        let (mut rb, mut wb) = ub.into_split();
        let c1 = cap_clone.clone();
        let t1 = async move {
            let mut buf = [0_u8; 4096];
            while let Ok(n) = ra.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                c1.lock().unwrap().extend_from_slice(&buf[..n]);
                if wb.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            let _ = wb.shutdown().await;
        };
        let c2 = cap_clone;
        let t2 = async move {
            let mut buf = [0_u8; 4096];
            while let Ok(n) = rb.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                c2.lock().unwrap().extend_from_slice(&buf[..n]);
                if wa.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            let _ = wa.shutdown().await;
        };
        let _ = tokio::join!(t1, t2);
    });
    (captured, handle)
}

/// Three nodes over local adapter sockets (raw pipes, as the Bluetooth adapters use them):
/// A (personal, pins C) - B (public relay, no contact, no app grant) - C (personal, pins A).
/// B only forwards, as E-19 requires. A pins B's key (`expected_peer`), so the link comes up only
/// if B proves that key.
#[tokio::test]
async fn adapter_socket_raw_pipe_manual_and_discovery_drop_and_reconnect() {
    let (mut a, mut b, mut c) = (
        TestPeer::new("A_pipe"),
        TestPeer::new("B_pipe"),
        TestPeer::new("C_pipe"),
    );
    let sock_a = a.dir.path("adapter.sock");
    let sock_b = b.dir.path("adapter.sock");
    let sock_c = c.dir.path("adapter.sock");
    // Each side names its end of a pipe by the next-hop address its routes use (a slot).
    let slot_ab: SocketAddr = "127.0.0.1:47101".parse().unwrap(); // A's route to C, via B
    let slot_ba: SocketAddr = "127.0.0.1:47102".parse().unwrap(); // B's route to A
    let slot_cb: SocketAddr = "127.0.0.1:47103".parse().unwrap(); // C's route to A, via B
    let slot_bc: SocketAddr = "127.0.0.1:47104".parse().unwrap(); // B's route to C

    // Point listen at closed sockets or normal ephemeral; manual routes use dead placeholder ports
    // overridden by the matching adapter slot names!
    b.start(|cfg| {
        cfg.public_relay = true;
        cfg.adapter_socket = Some(sock_b.clone());
        cfg.routes = vec![
            Route {
                destination: a.id,
                via: slot_ba,
                expected_peer: None,
            },
            Route {
                destination: c.id,
                via: slot_bc,
                expected_peer: None,
            },
        ];
    })
    .await;
    a.start(|cfg| {
        cfg.adapter_socket = Some(sock_a.clone());
        cfg.contacts = vec![c.key];
        cfg.routes = vec![Route {
            destination: c.id,
            via: slot_ab,
            expected_peer: Some(b.key),
        }];
    })
    .await;
    c.start(|cfg| {
        cfg.adapter_socket = Some(sock_c.clone());
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: slot_cb,
            expected_peer: Some(b.key),
        }];
    })
    .await;

    // 1. Socket permissions must be 0600.
    assert_eq!(
        fs::metadata(&sock_a).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&sock_b).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // 2. Malformed attach headers rejected cleanly without binding an adapter slot.
    let bad_headers: Vec<Vec<u8>> = vec![
        serde_json::to_vec(&json!({
            "adapter": 2, "role": "initiator", "kind": "ble", "slot": "bad-ver"
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "adapter": 1, "role": "initiator", "kind": "ble", "slot": "extra", "bogus": 1
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "adapter": 1, "role": "initiator", "kind": "lan", "slot": "wrong-kind"
        }))
        .unwrap(),
        serde_json::to_vec(&json!({
            "adapter": 1, "role": "initiator", "kind": "ble", "slot": ""
        }))
        .unwrap(),
    ];
    for bad in bad_headers {
        let mut s = UnixStream::connect(&sock_a).await.unwrap();
        write_attach(&mut s, &bad).await;
        let mut eof = [0_u8; 1];
        let n = timeout(Duration::from_secs(1), s.read(&mut eof))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 0);
    }
    // Oversized > 1024B attach length rejected.
    {
        let mut s = UnixStream::connect(&sock_a).await.unwrap();
        s.write_u32((MAX_ATTACH_HEADER_BYTES + 1) as u32)
            .await
            .unwrap();
        let mut eof = [0_u8; 1];
        let n = timeout(Duration::from_secs(1), s.read(&mut eof))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(n, 0);
    }
    assert_eq!(a.node().status()["adapter_links"], 0);

    // 3. Connect the raw pipes, verify zero plaintext in the tapped wire bytes, send both ways
    // through the relay. A and C pinned B's key, so these links come up only if B proves it.
    let attach_a = AdapterAttach {
        adapter: 1,
        role: AdapterRole::Initiator,
        kind: DiscoveryLinkKind::Ble,
        slot: slot_ab.to_string(),
        expected_peer: Some(b.key),
        transport: None,
    };
    let attach_b_for_a = AdapterAttach {
        adapter: 1,
        role: AdapterRole::Responder,
        kind: DiscoveryLinkKind::Ble,
        slot: slot_ba.to_string(),
        expected_peer: None,
        transport: None,
    };
    let attach_c = AdapterAttach {
        adapter: 1,
        role: AdapterRole::Initiator,
        kind: DiscoveryLinkKind::Ble,
        slot: slot_cb.to_string(),
        expected_peer: Some(b.key),
        transport: None,
    };
    let attach_b_for_c = AdapterAttach {
        adapter: 1,
        role: AdapterRole::Responder,
        kind: DiscoveryLinkKind::Ble,
        slot: slot_bc.to_string(),
        expected_peer: None,
        transport: None,
    };
    let (wire_tap_a, pipe_a) = spawn_tapped_raw_pipe(
        sock_a.clone(),
        attach_a.clone(),
        sock_b.clone(),
        attach_b_for_a.clone(),
    )
    .await;
    let (wire_tap_c, pipe_c) =
        spawn_tapped_raw_pipe(sock_c.clone(), attach_c, sock_b.clone(), attach_b_for_c).await;

    wait_for("adapter links bound", || {
        a.node().status()["adapter_links"] == 1
            && c.node().status()["adapter_links"] == 1
            && b.node().status()["adapter_links"] == 2
    })
    .await;

    let secret_msg = "secret raw-pipe payload 42";
    let reply_msg = "secret raw-pipe reply 77";
    send_ok(&a, &c, secret_msg).await;
    send_ok(&c, &a, reply_msg).await;
    assert_eq!(texts(&c).await, vec![secret_msg.to_owned()]);
    assert_eq!(texts(&a).await, vec![reply_msg.to_owned()]);
    // B's key was proven to both pinned links: no authentication failure anywhere.
    for peer in [&a, &b, &c] {
        assert_eq!(peer.node().status()["link_auth_failures"], 0);
    }
    assert_eq!(b.node().status()["public_relay"], true);
    wait_for("B forwarded the texts and receipts", || {
        b.node().status()["forwarded"].as_u64().unwrap() >= 4
    })
    .await;

    // Confirm the raw tapped bytes contain no plaintext JSON, text, or node IDs.
    for wire_tap in [&wire_tap_a, &wire_tap_c] {
        let raw = wire_tap.lock().unwrap();
        assert!(!raw.is_empty());
        for text in [secret_msg, reply_msg] {
            assert!(!raw.windows(text.len()).any(|w| w == text.as_bytes()));
        }
        assert!(!raw.windows(12).any(|w| w == br#""ciphertext""#));
        for id in [a.id.to_string(), c.id.to_string()] {
            assert!(!raw.windows(id.len()).any(|w| w == id.as_bytes()));
        }
    }

    // 4. Abrupt drop of A's pipe clears that adapter slot & aborts its session; reconnect on the
    // same slot restores traffic. C's link to B stays up.
    pipe_a.abort();
    let _ = pipe_a.await;
    wait_for("A's adapter link unbound after drop", || {
        a.node().status()["adapter_links"] == 0 && b.node().status()["adapter_links"] == 1
    })
    .await;
    assert!(a.has_event("adapter_link_down"));
    assert_eq!(c.node().status()["adapter_links"], 1);

    let dropped_send = a
        .node()
        .request(Request::Send {
            reply: None,
            to: c.id,
            message: "while-disconnected".into(),
            timeout_ms: 400,
            channel: None,
        })
        .await;
    assert!(!dropped_send.ok);

    let (_tap2, pipe_a2) = spawn_tapped_raw_pipe(sock_a, attach_a, sock_b, attach_b_for_a).await;
    wait_for("A's adapter link rebound", || {
        a.node().status()["adapter_links"] == 1 && b.node().status()["adapter_links"] == 2
    })
    .await;
    send_ok(&a, &c, "after pipe reconnect").await;
    assert_eq!(
        texts(&c).await,
        vec![secret_msg.to_owned(), "after pipe reconnect".to_owned()]
    );
    for peer in [&a, &b, &c] {
        assert_eq!(peer.node().status()["link_auth_failures"], 0);
    }
    pipe_a2.abort();
    pipe_c.abort();
    a.stop().await;
    b.stop().await;
    c.stop().await;

    // 5. Discovery over dynamic "ble-N" adapter slots (no static addresses), through a public
    // relay D2 that has no contact: D1 pins D3, D3 pins D1.
    let (mut d1, mut d2, mut d3) = (
        TestPeer::new("D1"),
        TestPeer::new("D2"),
        TestPeer::new("D3"),
    );
    let ds1 = d1.dir.path("adapter.sock");
    let ds2 = d2.dir.path("adapter.sock");
    let ds3 = d3.dir.path("adapter.sock");
    d2.start(|cfg| {
        cfg.public_relay = true;
        cfg.discovery = true;
        cfg.adapter_socket = Some(ds2.clone());
    })
    .await;
    d1.start(|cfg| {
        cfg.discovery = true;
        cfg.adapter_socket = Some(ds1.clone());
        cfg.contacts = vec![d3.key];
    })
    .await;
    d3.start(|cfg| {
        cfg.discovery = true;
        cfg.adapter_socket = Some(ds3.clone());
        cfg.contacts = vec![d1.key];
    })
    .await;
    let attach = |role, slot: &str, expected_peer| AdapterAttach {
        adapter: 1,
        role,
        kind: DiscoveryLinkKind::Ble,
        slot: slot.into(),
        expected_peer,
        transport: None,
    };
    let (_dtap1, dpipe1) = spawn_tapped_raw_pipe(
        ds1,
        attach(AdapterRole::Initiator, "ble-0", Some(d2.key)),
        ds2.clone(),
        attach(AdapterRole::Responder, "ble-0", None),
    )
    .await;
    let (_dtap3, dpipe3) = spawn_tapped_raw_pipe(
        ds3,
        attach(AdapterRole::Initiator, "ble-0", Some(d2.key)),
        ds2,
        attach(AdapterRole::Responder, "ble-1", None),
    )
    .await;
    wait_for("discovery neighbours over the ble adapter slots", || {
        d1.node().status()["discovery"]["neighbours"] == 1
            && d2.node().status()["discovery"]["neighbours"] == 2
            && d3.node().status()["discovery"]["neighbours"] == 1
    })
    .await;
    send_ok(&d1, &d3, "discovered over adapter_socket").await;
    send_ok(&d3, &d1, "discovered reply over adapter_socket").await;
    assert_eq!(
        texts(&d3).await,
        vec!["discovered over adapter_socket".to_owned()]
    );
    assert_eq!(
        texts(&d1).await,
        vec!["discovered reply over adapter_socket".to_owned()]
    );
    for peer in [&d1, &d2, &d3] {
        assert_eq!(peer.node().status()["link_auth_failures"], 0);
    }
    dpipe1.abort();
    dpipe3.abort();
    d1.stop().await;
    d2.stop().await;
    d3.stop().await;
}

/// Two phones with no pinned key (E-40, Android Bluetooth central): both nodes are anonymous, no
/// route is written by hand, and discovery is the only way they find each other. The raw pipe
/// joins them as an initiator and a responder; the second round swaps the roles, as the phone
/// runs will when either phone dials. Existing adapter tests always pin the initiator's key, so
/// an anonymous initiator was covered only by the radio runs until this test.
#[tokio::test]
async fn adapter_socket_anonymous_pair_discovery_roles_swapped() {
    let (mut x, mut y) = (TestPeer::new("X_anon"), TestPeer::new("Y_anon"));
    let sock_x = x.dir.path("adapter.sock");
    let sock_y = y.dir.path("adapter.sock");
    x.start(|cfg| {
        cfg.discovery = true;
        cfg.adapter_socket = Some(sock_x.clone());
        cfg.contacts = vec![y.key];
    })
    .await;
    y.start(|cfg| {
        cfg.discovery = true;
        cfg.adapter_socket = Some(sock_y.clone());
        cfg.contacts = vec![x.key];
    })
    .await;
    let attach = |role, slot: &str| AdapterAttach {
        adapter: 1,
        role,
        kind: DiscoveryLinkKind::Ble,
        slot: slot.into(),
        expected_peer: None,
        transport: None,
    };

    // Round 1: X dials (initiator), Y accepts (responder). Neither pins a key.
    let (tap1, pipe1) = spawn_tapped_raw_pipe(
        sock_x.clone(),
        attach(AdapterRole::Initiator, "ble-0"),
        sock_y.clone(),
        attach(AdapterRole::Responder, "ble-0"),
    )
    .await;
    wait_for("round 1: anonymous neighbours found by discovery", || {
        x.node().status()["discovery"]["neighbours"] == 1
            && y.node().status()["discovery"]["neighbours"] == 1
            && x.node().status()["adapter_links"] == 1
            && y.node().status()["adapter_links"] == 1
    })
    .await;
    send_ok(&x, &y, "round 1 X->Y").await;
    send_ok(&y, &x, "round 1 Y->X").await;
    assert_eq!(texts(&y).await, vec!["round 1 X->Y".to_owned()]);
    assert_eq!(texts(&x).await, vec!["round 1 Y->X".to_owned()]);
    for peer in [&x, &y] {
        assert_eq!(peer.node().status()["link_auth_failures"], 0);
    }
    {
        let raw = tap1.lock().unwrap();
        assert!(!raw.is_empty());
        for text in ["round 1 X->Y", "round 1 Y->X"] {
            assert!(!raw.windows(text.len()).any(|w| w == text.as_bytes()));
        }
    }

    // The link ends (a phone leaves range): both adapter slots are freed.
    pipe1.abort();
    let _ = pipe1.await;
    wait_for("round 1 link gone on both nodes", || {
        x.node().status()["adapter_links"] == 0 && y.node().status()["adapter_links"] == 0
    })
    .await;

    // Round 2: roles swapped. Y dials (initiator), X accepts (responder), on new slot names.
    let (tap2, pipe2) = spawn_tapped_raw_pipe(
        sock_y.clone(),
        attach(AdapterRole::Initiator, "ble-1"),
        sock_x.clone(),
        attach(AdapterRole::Responder, "ble-1"),
    )
    .await;
    wait_for("round 2: anonymous neighbours found again", || {
        x.node().status()["discovery"]["neighbours"] == 1
            && y.node().status()["discovery"]["neighbours"] == 1
            && x.node().status()["adapter_links"] == 1
            && y.node().status()["adapter_links"] == 1
    })
    .await;
    send_ok(&y, &x, "round 2 Y->X").await;
    send_ok(&x, &y, "round 2 X->Y").await;
    assert_eq!(
        texts(&x).await,
        vec!["round 1 Y->X".to_owned(), "round 2 Y->X".to_owned()]
    );
    assert_eq!(
        texts(&y).await,
        vec!["round 1 X->Y".to_owned(), "round 2 X->Y".to_owned()]
    );
    for peer in [&x, &y] {
        assert_eq!(peer.node().status()["link_auth_failures"], 0);
    }
    {
        let raw = tap2.lock().unwrap();
        assert!(!raw.is_empty());
        for text in ["round 2 Y->X", "round 2 X->Y"] {
            assert!(!raw.windows(text.len()).any(|w| w == text.as_bytes()));
        }
    }
    pipe2.abort();
    x.stop().await;
    y.stop().await;
}

/// Ask as an adapter does after a link of its own has ended (E-40).
async fn also_on(socket: &PathBuf, ended: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let ask = serde_json::to_vec(&json!({"adapter": 1, "ended": ended})).unwrap();
    write_attach(&mut stream, &ask).await;
    let len = stream.read_u32().await.unwrap();
    let mut body = Vec::new();
    stream.read_to_end(&mut body).await.unwrap();
    assert_eq!(body.len(), len as usize);
    let answer: Value = serde_json::from_slice(&body).unwrap();
    answer["also_on"].as_str().map(str::to_owned)
}

/// E-40: two phones that dial each other have two links. One of them is closed, and the adapter
/// whose link it was learns that its neighbour is still there. What is sent meanwhile arrives at
/// once, not after the pause that follows a lost message.
#[tokio::test]
async fn a_second_bluetooth_link_to_one_neighbour_is_closed() {
    let [mut x, mut y, mut z] = ["X_twice", "Y_twice", "Z_next"].map(TestPeer::new);
    let [sock_x, sock_y, sock_z] = [&x, &y, &z].map(|peer| peer.dir.path("adapter.sock"));
    let (key_x, key_y) = (x.key, y.key);
    for (peer, contact, socket) in [
        (&mut x, key_y, &sock_x),
        (&mut y, key_x, &sock_y),
        (&mut z, key_x, &sock_z),
    ] {
        peer.start(|cfg| {
            cfg.discovery = true;
            cfg.adapter_socket = Some(socket.clone());
            cfg.contacts = vec![contact];
        })
        .await;
    }
    let attach = |dials, slot: String| AdapterAttach {
        adapter: 1,
        role: if dials {
            AdapterRole::Initiator
        } else {
            AdapterRole::Responder
        },
        kind: DiscoveryLinkKind::Ble,
        slot,
        expected_peer: None,
        transport: None,
    };
    let links = |peer: &TestPeer| peer.node().status()["adapter_links"].as_u64().unwrap();
    let count = |peer: &TestPeer, event: &str| {
        let events = peer.events.lock().unwrap();
        events.iter().filter(|row| row["event"] == event).count()
    };
    let slot_x = |n: usize| format!("127.0.0.1:4720{n}");
    let slot_y = |n: usize| format!("127.0.0.1:4721{n}");

    for (round, x_dials) in [[true, true], [true, false], [false, true], [false, false]]
        .into_iter()
        .enumerate()
    {
        let mut pipes = Vec::new();
        for (n, x_dials) in x_dials.into_iter().enumerate() {
            let (_, pipe) = spawn_tapped_raw_pipe(
                sock_x.clone(),
                attach(x_dials, slot_x(n)),
                sock_y.clone(),
                attach(!x_dials, slot_y(n)),
            )
            .await;
            pipes.push(pipe);
            let both = n as u64 + 1;
            wait_for("the link", || links(&x) == both && links(&y) == both).await;
        }
        let began = std::time::Instant::now();
        let mut messages = Vec::new();
        while began.elapsed() < Duration::from_millis(1_600) {
            for (from, to) in [(&x, &y), (&y, &x)] {
                let queued = from.node().request(Request::Queue {
                    reply: None,
                    to: to.id,
                    message: format!("round {round} at {:?}", began.elapsed()),
                    ttl_ms: 60_000,
                    channel: None,
                });
                let id = queued.await.result.unwrap()["message_id"].clone();
                messages.push((from, id));
            }
            sleep(Duration::from_millis(100)).await;
        }
        wait_for("one link to stay", || links(&x) == 1 && links(&y) == 1).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        for (from, id) in &messages {
            loop {
                let rows = from.node().request(Request::Outbox {}).await.result;
                let rows = rows.unwrap()["entries"].as_array().unwrap().clone();
                let row = rows.iter().find(|row| row["message_id"] == *id).unwrap();
                if row["state"] == "delivered" {
                    break;
                }
                let late = std::time::Instant::now() > deadline;
                let events = [&x, &y].map(|peer| peer.events.lock().unwrap().clone());
                assert!(!late, "lost in round {round}: {row} {events:#?}");
                sleep(Duration::from_millis(20)).await;
            }
        }
        let closed = count(&x, "second_link_closed") + count(&y, "second_link_closed");
        assert_eq!(closed, round + 1);
        // Only the pipes that this test cut were aborted, and no link that a node closed.
        assert_eq!(count(&x, "link_aborted"), 2 * round);
        assert_eq!(count(&y, "link_aborted"), round);

        // Each side knows which link is left, whoever closed the other one.
        let gone = usize::from(!pipes[0].is_finished());
        let left = 1 - gone;
        wait_for("the pipe to end", || pipes[gone].is_finished()).await;
        let answers = |gone, left| {
            [
                (&sock_x, slot_x(gone), slot_x(left)),
                (&sock_y, slot_y(gone), slot_y(left)),
            ]
        };
        for (socket, gone, left) in answers(gone, left) {
            assert_eq!(also_on(socket, &gone).await, Some(left.clone()));
            assert_eq!(also_on(socket, &left).await, None);
            assert_eq!(also_on(socket, "127.0.0.1:9").await, None);
        }
        // Even a reuse that fails before authentication retires the old answer.
        let mut failed = UnixStream::connect(&sock_y).await.unwrap();
        write_attach(
            &mut failed,
            &serde_json::to_vec(&attach(false, slot_y(gone))).unwrap(),
        )
        .await;
        failed.shutdown().await.unwrap();
        failed.read_to_end(&mut Vec::new()).await.unwrap();
        assert_eq!(also_on(&sock_y, &slot_y(gone)).await, None);

        // Somebody else gets the free slot. When that link ends, the old answer is not repeated.
        let (_, other) = spawn_tapped_raw_pipe(
            sock_x.clone(),
            attach(true, slot_x(gone)),
            sock_z.clone(),
            attach(false, "ble-0".to_owned()),
        )
        .await;
        wait_for("the other link", || links(&x) == 2).await;
        other.abort();
        wait_for("the other link to end", || links(&x) == 1).await;
        assert_eq!(also_on(&sock_x, &slot_x(gone)).await, None);

        pipes[left].abort();
        wait_for("no link", || links(&x) == 0 && links(&y) == 0).await;
        assert_eq!(also_on(&sock_y, &slot_y(gone)).await, None);
    }
    for peer in [&mut x, &mut y, &mut z] {
        peer.stop().await;
    }
}

/// Two contacts write to each other from the moment their only link is up.
#[tokio::test]
async fn messages_on_a_fresh_link_arrive_at_once() {
    let [mut x, mut y] = ["X_once", "Y_once"].map(TestPeer::new);
    let [sock_x, sock_y] = [&x, &y].map(|peer| peer.dir.path("adapter.sock"));
    let (key_x, key_y) = (x.key, y.key);
    for (peer, contact, socket) in [(&mut x, key_y, &sock_x), (&mut y, key_x, &sock_y)] {
        peer.start(|cfg| {
            cfg.discovery = true;
            cfg.adapter_socket = Some(socket.clone());
            cfg.contacts = vec![contact];
        })
        .await;
    }
    let attach = |role, slot: &str| AdapterAttach {
        adapter: 1,
        role,
        kind: DiscoveryLinkKind::Ble,
        slot: slot.to_owned(),
        expected_peer: None,
        transport: None,
    };
    let links = |peer: &TestPeer| peer.node().status()["adapter_links"].as_u64().unwrap();
    for round in 0..6 {
        let (_, pipe) = spawn_tapped_raw_pipe(
            sock_x.clone(),
            attach(AdapterRole::Initiator, "127.0.0.1:47201"),
            sock_y.clone(),
            attach(AdapterRole::Responder, "127.0.0.1:47211"),
        )
        .await;
        wait_for("the link", || links(&x) == 1 && links(&y) == 1).await;
        let began = std::time::Instant::now();
        let mut messages = Vec::new();
        while began.elapsed() < Duration::from_millis(1_000) {
            for (from, to) in [(&x, &y), (&y, &x)] {
                let queued = from.node().request(Request::Queue {
                    reply: None,
                    to: to.id,
                    message: format!("round {round} at {:?}", began.elapsed()),
                    ttl_ms: 60_000,
                    channel: None,
                });
                let id = queued.await.result.unwrap()["message_id"].clone();
                messages.push((from, id));
            }
            sleep(Duration::from_millis(100)).await;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        for (from, id) in &messages {
            loop {
                let rows = from.node().request(Request::Outbox {}).await.result;
                let rows = rows.unwrap()["entries"].as_array().unwrap().clone();
                let row = rows.iter().find(|row| row["message_id"] == *id).unwrap();
                if row["state"] == "delivered" {
                    break;
                }
                let late = std::time::Instant::now() > deadline;
                let events = [&x, &y].map(|peer| peer.events.lock().unwrap().clone());
                assert!(!late, "lost in round {round}: {row} {events:#?}");
                sleep(Duration::from_millis(20)).await;
            }
        }
        pipe.abort();
        wait_for("no link", || links(&x) == 0 && links(&y) == 0).await;
    }
    x.stop().await;
    y.stop().await;
}

#[test]
fn config_validation_and_backward_compatibility() {
    let own = Identity::generate().unwrap();
    let other = Identity::generate().unwrap();

    // Protected Links are unconditional; an old config naming the removed switch is refused.
    let unset: Config =
        serde_json::from_str(r#"{"name":"n","identity":"id.key","control_socket":"control.sock"}"#)
            .unwrap();
    assert!(unset.validate(own.id()).is_ok());
    let old_switch = serde_json::from_str::<Config>(
        r#"{"name":"n","identity":"id.key","control_socket":"control.sock","protected_links":false}"#,
    );
    assert!(old_switch.is_err());

    // adapter_socket must differ from control_socket.
    let mut cfg = unset;
    assert!(cfg.adapter_socket.is_none());
    cfg.adapter_socket = Some(PathBuf::from("control.sock"));
    assert!(cfg.validate(own.id()).is_err());
    cfg.adapter_socket = Some(PathBuf::from("adapter.sock"));
    assert!(cfg.validate(own.id()).is_ok());

    // expected_peer on Route/DiscoveryLink rejected when it names this node.
    let mut bad_route: Config = serde_json::from_str(&format!(
        r#"{{"name":"n","identity":"i","control_socket":"c","routes":[{{"destination":"{}","via":"127.0.0.1:9000","expected_peer":"{}"}}]}}"#,
        other.id(),
        other.public_key()
    ))
    .unwrap();
    assert!(bad_route.validate(own.id()).is_ok());
    bad_route.routes[0].expected_peer = Some(own.public_key());
    assert!(bad_route.validate(own.id()).is_err());

    // Config::read resolves relative adapter_socket against config directory.
    let dir = TempDir::new("cfgread");
    let cfg_path = dir.path("node.json");
    fs::write(
        &cfg_path,
        r#"{"name":"n","identity":"id.key","control_socket":"c.sock","adapter_socket":"a.sock"}"#,
    )
    .unwrap();
    let loaded = Config::read(&cfg_path).unwrap();
    assert_eq!(loaded.adapter_socket, Some(dir.path("a.sock")));
}

// ---- Security review 2026-11-22: proof-of-concept tests (known failures, ignored) ----

/// Hard-coded copy of `MAX_NETWORK_HANDLERS` in node.rs (private to that module).
const SR_MAX_NETWORK_HANDLERS: usize = 32;

async fn sr_anonymous_tcp_link(addr: SocketAddr) -> ProtectedStream<TcpStream> {
    let tcp = TcpStream::connect(addr)
        .await
        .expect("attacker tcp connect");
    ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None))
        .await
        .unwrap_or_else(|e| panic!("attacker handshake failed (setup): {e}"))
}

/// SR-1 (security review 2026-11-22, fixed on `pathweft/security-review`): before the fix, the
/// protected accept branch skipped the `MAX_NETWORK_HANDLERS` bound and every handshake-completed
/// connection stayed open, so an unauthenticated LAN peer could pile up open sockets.
#[tokio::test]
async fn sr1_protected_listener_bounds_post_handshake_connections() {
    let mut b = TestPeer::new("SR1_B");
    b.start(|_| {}).await;

    // One at a time, so each handshake permit is released before the next connect. A connection
    // B drops at accept fails its handshake; it counts as closed.
    let mut links = Vec::new();
    for _ in 0..48 {
        let tcp = TcpStream::connect(b.addr)
            .await
            .expect("attacker tcp connect");
        if let Ok(Ok(link)) = timeout(
            Duration::from_millis(500),
            ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None)),
        )
        .await
        {
            links.push(link);
        }
    }

    let mut checks = tokio::task::JoinSet::new();
    for mut link in links {
        checks.spawn(async move {
            // true = still open (no close/error observed within 50 ms)
            timeout(Duration::from_millis(50), link.recv_data())
                .await
                .is_err()
        });
    }
    let mut open = 0;
    while let Some(res) = checks.join_next().await {
        if res.unwrap() {
            open += 1;
        }
    }
    assert!(
        open <= SR_MAX_NETWORK_HANDLERS,
        "{open} of 48 idle post-handshake connections stayed open; bound should be {SR_MAX_NETWORK_HANDLERS}"
    );
    b.stop().await;
}

/// SR-2 (security review 2026-11-22, fixed by separate link budgets): idle anonymous inbound links
/// used to exhaust a budget shared with outbound and adapter links.
#[tokio::test]
async fn sr2_idle_anonymous_inbound_links_cannot_starve_outbound_and_adapter_links() {
    let (mut b, mut c) = (TestPeer::new("SR2_B"), TestPeer::new("SR2_C"));
    let sock_b = b.dir.path("adapter.sock");
    let (b_id, b_addr) = (b.id, b.addr);
    c.start(|cfg| {
        cfg.contacts = vec![b.key];
        // Route back to B so C's delivery receipt can return.
        cfg.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    })
    .await;
    b.start(|cfg| {
        cfg.adapter_socket = Some(sock_b.clone());
        cfg.contacts = vec![c.key];
        cfg.routes = vec![Route {
            destination: c.id,
            via: c.addr,
            expected_peer: None,
        }];
    })
    .await;

    // 32 anonymous links, each sending one junk DATA record, then idle.
    let mut held = Vec::new();
    for _ in 0..32 {
        let mut link = sr_anonymous_tcp_link(b.addr).await;
        link.send_data(b"{}").await.expect("attacker send_data");
        held.push(link);
    }
    let rejected_events = || {
        b.events
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["event"] == "rejected")
            .count()
    };
    wait_for("B processed the junk first frames", || {
        rejected_events() >= 32
    })
    .await;

    // (a) B -> C still works end to end. No B->C link has been opened yet, so B needs a new
    // outbound permit; junk first frames are now closed at once, so C's receipt (a new inbound
    // link at B) also gets through.
    let rep = b
        .node()
        .request(Request::Send {
            reply: None,
            to: c.id,
            message: "during-attack".into(),
            timeout_ms: 4000,
            channel: None,
        })
        .await;
    assert!(
        rep.ok,
        "SR-2(a): B -> C send failed while 32 junk-sending anonymous inbound links were opened: {:?}",
        rep.error
    );
    assert!(texts(&c).await.iter().any(|t| t == "during-attack"));

    // (b) a local adapter can still attach to B. The test is the initiator over the Unix socket.
    let mut unix = UnixStream::connect(&sock_b).await.unwrap();
    write_attach(
        &mut unix,
        &serde_json::to_vec(&json!({
            "adapter": 1, "role": "responder", "kind": "ble", "slot": "sr2-slot"
        }))
        .unwrap(),
    )
    .await;
    let hs = ProtectedStream::connect_initiator(unix, LinkAuthConfig::anonymous(None)).await;
    assert!(
        hs.is_ok(),
        "SR-2(b): adapter handshake failed: {:?}",
        hs.err().map(|e| e.to_string())
    );
    wait_for("adapter link bound", || {
        b.node().status()["adapter_links"] == 1
    })
    .await;

    drop(held);
    b.stop().await;
    c.stop().await;
}

/// SR-3 (security review 2026-11-22, fixed by separate link budgets): idle inbound TCP connections
/// used to hold every pending-handshake permit, so adapter attaches were dropped.
#[tokio::test]
async fn sr3_pending_handshake_slots_cannot_be_held_by_idle_tcp_to_block_adapter_attach() {
    let mut b = TestPeer::new("SR3_B");
    let sock_b = b.dir.path("adapter.sock");
    b.start(|cfg| cfg.adapter_socket = Some(sock_b.clone()))
        .await;

    // 16 TCP connections, each sending only the version byte and then idling.
    let mut held = Vec::new();
    for _ in 0..MAX_PENDING_INBOUND_HANDSHAKES {
        let mut tcp = TcpStream::connect(b.addr).await.unwrap();
        tcp.write_all(&[0x01]).await.unwrap();
        tcp.flush().await.unwrap();
        held.push(tcp);
    }
    sleep(Duration::from_millis(200)).await;

    let mut unix = UnixStream::connect(&sock_b).await.unwrap();
    write_attach(
        &mut unix,
        &serde_json::to_vec(&json!({
            "adapter": 1, "role": "responder", "kind": "ble", "slot": "sr3-slot"
        }))
        .unwrap(),
    )
    .await;
    let hs = timeout(
        Duration::from_millis(1500),
        ProtectedStream::connect_initiator(unix, LinkAuthConfig::anonymous(None)),
    )
    .await;
    match hs {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => panic!(
            "SR-3: adapter attach handshake failed while LAN holds all pending-handshake permits: {e}"
        ),
        Err(_) => panic!("SR-3: adapter attach handshake timed out"),
    }
    drop(held);
    b.stop().await;
}

/// Inbound gap after SR-2/SR-3 (security review 2026-11-22): a stranger sending VALID frames
/// keeps at most `MAX_INBOUND_LINKS_PER_IP` held links, junk first frames hold none, and a
/// one-shot sender's first frame (here C's receipt) is processed even when it gets no slot.
#[tokio::test]
async fn inbound_links_are_capped_per_address_and_junk_first_frames_hold_no_slot() {
    let (mut b, mut c) = (TestPeer::new("GAP_B"), TestPeer::new("GAP_C"));
    let (b_id, b_addr) = (b.id, b.addr);
    c.start(|cfg| {
        cfg.contacts = vec![b.key];
        cfg.routes = vec![Route {
            destination: b_id,
            via: b_addr,
            expected_peer: None,
        }];
    })
    .await;
    b.start(|cfg| {
        cfg.contacts = vec![c.key];
        cfg.routes = vec![Route {
            destination: c.id,
            via: c.addr,
            expected_peer: None,
        }];
    })
    .await;
    // Every test peer is 127.0.0.1: count loopback at B like a network address.
    b.node().link_pool().set_exempt_loopback_for_test(false);

    // A junk first frame is closed at once.
    let mut junk = sr_anonymous_tcp_link(b.addr).await;
    junk.send_data(b"{}").await.unwrap();
    let closed = timeout(Duration::from_secs(2), junk.recv_data()).await;
    assert!(
        matches!(closed, Ok(Ok(None)) | Ok(Err(_))),
        "a junk first frame must close the link"
    );

    // 32 links, each with a valid discovery hello, from one address.
    let mut held = Vec::new();
    for i in 0..32_u8 {
        let mut link = sr_anonymous_tcp_link(b.addr).await;
        let hello = pathweft_core::discovery::Frame::Hello {
            link: pathweft_core::discovery::Code([i.wrapping_add(1); 16]),
            heard: Vec::new(),
            powered: true,
        };
        link.send_data(&hello.to_bytes().unwrap()).await.unwrap();
        held.push(link);
    }
    sleep(Duration::from_millis(300)).await;
    let mut checks = tokio::task::JoinSet::new();
    for mut link in held {
        checks.spawn(async move {
            let open = timeout(Duration::from_millis(100), link.recv_data())
                .await
                .is_err();
            (open, link)
        });
    }
    let mut open = 0;
    let mut kept = Vec::new();
    while let Some(res) = checks.join_next().await {
        let (is_open, link) = res.unwrap();
        if is_open {
            open += 1;
            kept.push(link);
        }
    }
    assert!(
        open <= MAX_INBOUND_LINKS_PER_IP,
        "{open} of 32 valid-frame links from one address stayed open; cap is {MAX_INBOUND_LINKS_PER_IP}"
    );

    // C shares the attacker's address and gets no held slot, yet its receipt arrives.
    send_ok(&b, &c, "capped-address").await;
    assert!(texts(&c).await.iter().any(|t| t == "capped-address"));

    drop(kept);
    b.stop().await;
    c.stop().await;
}

/// A handshake can finish just after the node began to stop. Such a link must close like the
/// open ones did. If it stayed open on the old state, the other node would go on sending into it
/// and never notice that its messages reach nobody.
#[tokio::test]
async fn links_opened_while_the_node_is_stopping_close_at_once() {
    let closes = |mut link: ProtectedStream<TcpStream>| async move {
        timeout(Duration::from_secs(3), link.recv_data())
            .await
            .is_ok_and(|end| matches!(end, Ok(None)))
    };
    let mut b = TestPeer::new("STOPPING");
    b.start(|_| {}).await;
    let pool = b.node().link_pool().clone();

    // B dials out, and the other side answers only after B's links were told to close.
    let neighbour = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let key = PoolKey {
        addr: neighbour.local_addr().unwrap(),
        expected_peer: None,
    };
    let dial = tokio::spawn({
        let pool = pool.clone();
        async move { pool.ensure_tcp(key).await.map(drop) }
    });
    let (tcp, _) = neighbour.accept().await.unwrap();
    // The first step of a stop. The listener is still accepting at this point.
    pool.shutdown().await;
    let outbound = ProtectedStream::accept_responder(tcp, LinkAuthConfig::anonymous(None))
        .await
        .expect("the handshake was already under way");
    let _ = dial.await.unwrap();
    assert!(closes(outbound).await, "B's own dial stayed open");

    // A neighbour connects in the same moment. Its first frame is handled, then the link ends.
    let mut inbound = sr_anonymous_tcp_link(b.addr).await;
    let hello = pathweft_core::discovery::Frame::Hello {
        link: pathweft_core::discovery::Code([7; 16]),
        heard: Vec::new(),
        powered: true,
    };
    inbound.send_data(&hello.to_bytes().unwrap()).await.unwrap();
    assert!(closes(inbound).await, "the neighbour's link stayed open");
    b.stop().await;
}

/// S-1 (security review N-2): when the process runs out of file descriptors, `accept()` fails
/// with EMFILE. Before the fix that error ended the node's main loop and the node stopped. The
/// scenario runs in a child copy of this test binary with a lowered open-file limit, so the
/// rest of the suite keeps its descriptors.
#[tokio::test]
async fn s1_running_out_of_file_descriptors_does_not_stop_the_node() {
    const CHILD: &str = "PATHWEFT_S1_FD_CHILD";
    const NAME: &str =
        "protected::protected_tests::s1_running_out_of_file_descriptors_does_not_stop_the_node";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"ulimit -S -n 256 && exec "$0" "$@""#)
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "child run failed:\n{text}");
        assert!(
            text.contains("1 passed"),
            "child did not run the test:\n{text}"
        );
        return;
    }

    let mut b = TestPeer::new("S1_B");
    b.start(|_| {}).await;

    // Use up every descriptor but one, then connect with the last one: the connection waits in
    // the kernel's queue and B's accept() fails with EMFILE.
    let mut filler = Vec::new();
    loop {
        match fs::File::open("/dev/null") {
            Ok(file) => filler.push(file),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(24), "expected EMFILE: {error}");
                break;
            }
        }
    }
    filler.pop();
    let waiting = std::net::TcpStream::connect(b.addr).expect("connect with the last descriptor");
    // Several accept() retries fail while descriptors are still exhausted; B must not stop.
    sleep(Duration::from_millis(450)).await;

    // Descriptors come back: B accepts again and completes a protected handshake.
    drop(filler);
    drop(waiting);
    let link = timeout(Duration::from_secs(3), sr_anonymous_tcp_link(b.addr))
        .await
        .expect("B accepts and handshakes after descriptors are freed");
    drop(link);
    let errors = b
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event["event"] == "accept_error")
        .count();
    assert_eq!(
        errors, 1,
        "one event per run of failures, not one per retry"
    );
    b.node
        .take()
        .unwrap()
        .shutdown()
        .await
        .expect("B's main loop is still running and stops cleanly");
}

#[tokio::test]
async fn direct_wifi_adapter_attaches_delivers_deduplicates_and_coexists_with_ble() {
    let [mut x, mut y] = ["X_dw", "Y_dw"].map(TestPeer::new);
    let [sock_x, sock_y] = [&x, &y].map(|peer| peer.dir.path("adapter.sock"));
    let (key_x, key_y) = (x.key, y.key);
    for (peer, contact, socket) in [(&mut x, key_y, &sock_x), (&mut y, key_x, &sock_y)] {
        peer.start(|cfg| {
            cfg.discovery = true;
            cfg.adapter_socket = Some(socket.clone());
            cfg.contacts = vec![contact];
        })
        .await;
    }
    let attach = |dials, kind: DiscoveryLinkKind, slot: String| AdapterAttach {
        adapter: 1,
        role: if dials {
            AdapterRole::Initiator
        } else {
            AdapterRole::Responder
        },
        kind,
        slot,
        expected_peer: None,
        transport: None,
    };
    let links = |peer: &TestPeer| peer.node().status()["adapter_links"].as_u64().unwrap();

    // 1. Two DirectWifi links to the same neighbour deduplicate to one and report also_on.
    let (_, dw_a) = spawn_tapped_raw_pipe(
        sock_x.clone(),
        attach(true, DiscoveryLinkKind::DirectWifi, "aware:1".into()),
        sock_y.clone(),
        attach(false, DiscoveryLinkKind::DirectWifi, "aware:1".into()),
    )
    .await;
    wait_for("first direct_wifi link", || {
        links(&x) == 1 && links(&y) == 1
    })
    .await;
    let (_, dw_b) = spawn_tapped_raw_pipe(
        sock_x.clone(),
        attach(false, DiscoveryLinkKind::DirectWifi, "aware:2".into()),
        sock_y.clone(),
        attach(true, DiscoveryLinkKind::DirectWifi, "aware:2".into()),
    )
    .await;
    wait_for("both direct_wifi links", || {
        links(&x) == 2 && links(&y) == 2
    })
    .await;
    wait_for("duplicate direct_wifi closed", || {
        links(&x) == 1 && links(&y) == 1
    })
    .await;
    let closed_idx = usize::from(!dw_a.is_finished());
    let (gone_slot, kept_slot) = if closed_idx == 0 {
        ("aware:1", "aware:2")
    } else {
        ("aware:2", "aware:1")
    };
    assert_eq!(
        also_on(&sock_x, gone_slot).await.as_deref(),
        Some(kept_slot)
    );
    assert_eq!(
        also_on(&sock_y, gone_slot).await.as_deref(),
        Some(kept_slot)
    );
    assert_eq!(also_on(&sock_x, kept_slot).await, None);
    let (closed_dw, kept_dw) = if closed_idx == 0 {
        (dw_a, dw_b)
    } else {
        (dw_b, dw_a)
    };
    drop(closed_dw);

    // 2. Attach a BLE link alongside the surviving DirectWifi link: both stay open (cross-kind
    //    links never deduplicate), and DirectWifi (cost 2) is preferred in network view.
    let (_, ble_pipe) = spawn_tapped_raw_pipe(
        sock_x.clone(),
        attach(true, DiscoveryLinkKind::Ble, "127.0.0.1:47301".into()),
        sock_y.clone(),
        attach(false, DiscoveryLinkKind::Ble, "127.0.0.1:47302".into()),
    )
    .await;
    wait_for("ble alongside direct_wifi", || {
        links(&x) == 2 && links(&y) == 2
    })
    .await;
    sleep(Duration::from_millis(1_500)).await;
    assert_eq!(links(&x), 2);
    assert_eq!(links(&y), 2);
    assert_eq!(also_on(&sock_x, kept_slot).await, None);
    assert_eq!(also_on(&sock_x, "127.0.0.1:47301").await, None);

    // 3. Deliver a text end-to-end and verify network view reports "direct_wifi".
    let sent = x
        .node()
        .request(Request::Send {
            reply: None,
            to: y.id,
            message: "over wifi aware".into(),
            timeout_ms: 4_000,
            channel: None,
        })
        .await;
    assert!(sent.ok, "{:?}", sent.error);
    assert!(texts(&y).await.contains(&"over wifi aware".to_string()));
    let net_view = x
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(y.id),
            watching: false,
            start: 0,
        })
        .await
        .result
        .unwrap();
    let row = net_view["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(y.id))
        .unwrap()
        .clone();
    assert_eq!(row["path"]["over"], "direct_wifi");

    ble_pipe.abort();
    kept_dw.abort();
    wait_for("adapters closed", || links(&x) == 0 && links(&y) == 0).await;
    x.stop().await;
    y.stop().await;
}

#[tokio::test]
async fn adapter_hello_validates_direct_wifi_transport() {
    let own = Identity::generate().unwrap().id();
    let parse = |body: Value| async move {
        let raw = serde_json::to_vec(&body).unwrap();
        let mut frame = (raw.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&raw);
        let mut cursor = std::io::Cursor::new(frame);
        AdapterHello::read_from(&mut cursor, own).await
    };

    match parse(json!({
        "adapter": 1,
        "role": "initiator",
        "kind": "direct_wifi",
        "slot": "aware:1",
        "transport": "wifi_aware",
    }))
    .await
    .unwrap()
    {
        AdapterHello::Attach(a) => assert_eq!(a.transport, Some(AdapterTransport::WifiAware)),
        AdapterHello::Ended(_) => panic!("expected Attach"),
    }

    match parse(json!({
        "adapter": 1,
        "role": "responder",
        "kind": "direct_wifi",
        "slot": "p2p:1",
        "transport": "wifi_direct",
    }))
    .await
    .unwrap()
    {
        AdapterHello::Attach(a) => assert_eq!(a.transport, Some(AdapterTransport::WifiDirect)),
        AdapterHello::Ended(_) => panic!("expected Attach"),
    }

    match parse(json!({
        "adapter": 1,
        "role": "initiator",
        "kind": "direct_wifi",
        "slot": "aware:2",
    }))
    .await
    .unwrap()
    {
        AdapterHello::Attach(a) => assert_eq!(a.transport, None),
        AdapterHello::Ended(_) => panic!("expected Attach"),
    }

    assert!(
        parse(json!({
            "adapter": 1,
            "role": "initiator",
            "kind": "ble",
            "slot": "ble:1",
            "transport": "wifi_aware",
        }))
        .await
        .is_err()
    );
    assert!(
        parse(json!({
            "adapter": 1,
            "role": "initiator",
            "kind": "direct_wifi",
            "slot": "aware:1",
            "transport": "ethernet",
        }))
        .await
        .is_err()
    );
}

// ---------- links that stop carrying one direction without closing (F1) ----------

/// A radio link between two adapter sockets. A direction can stop carrying anything, also the end
/// of the link, while both adapters keep their sockets open.
struct Radio {
    /// Whether what end 0 and end 1 send is lost.
    lost: Arc<[AtomicBool; 2]>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Radio {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `ends[0]` dials.
async fn radio(ends: [(PathBuf, u16); 2]) -> Radio {
    let mut streams = Vec::new();
    for (end, (socket, port)) in ends.into_iter().enumerate() {
        let attach = AdapterAttach {
            adapter: 1,
            role: [AdapterRole::Initiator, AdapterRole::Responder][end],
            kind: DiscoveryLinkKind::Ble,
            slot: format!("127.0.0.1:{port}"),
            expected_peer: None,
            transport: None,
        };
        let mut stream = UnixStream::connect(socket).await.unwrap();
        write_attach(&mut stream, &serde_json::to_vec(&attach).unwrap()).await;
        streams.push(stream);
    }
    let lost: Arc<[AtomicBool; 2]> = Arc::default();
    let second = streams.pop().unwrap().into_split();
    let first = streams.pop().unwrap().into_split();
    let carry = |mut from: tokio::net::unix::OwnedReadHalf,
                 mut to: tokio::net::unix::OwnedWriteHalf,
                 lost: Arc<[AtomicBool; 2]>,
                 end: usize| async move {
        let mut buf = [0_u8; 4096];
        loop {
            let n = from.read(&mut buf).await.unwrap_or(0);
            if lost[end].load(Ordering::Relaxed) {
                if n == 0 {
                    // The other side hears nothing of this end either.
                    std::future::pending::<()>().await;
                }
                continue;
            }
            if n == 0 || to.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    };
    let (a, b) = (
        carry(first.0, second.1, lost.clone(), 0),
        carry(second.0, first.1, lost.clone(), 1),
    );
    let task = tokio::spawn(async move {
        tokio::join!(a, b);
    });
    Radio { lost, task }
}

fn neighbours(peer: &TestPeer) -> u64 {
    peer.node().status()["discovery"]["neighbours"]
        .as_u64()
        .unwrap()
}

/// Seconds of the engines' clocks, while frames move on the real one.
async fn pass(peers: [&TestPeer; 2], seconds: u64) {
    for _ in 0..seconds {
        for peer in peers {
            peer.node().pass_discovery_time(1_000).await;
        }
        sleep(Duration::from_millis(4)).await;
    }
}

async fn one_dead_direction(second_link: bool) {
    // The end that dialled stops being heard, or the end that was dialled.
    for dead in [0, 1] {
        for a_dials in [true, false] {
            let case = format!("dead {dead}, A dials {a_dials}");
            let (mut a, mut b) = (TestPeer::new("A_quiet"), TestPeer::new("B_quiet"));
            for peer in [&mut a, &mut b] {
                let socket = peer.dir.path("adapter.sock");
                peer.start(|cfg| {
                    cfg.discovery = true;
                    cfg.adapter_socket = Some(socket);
                })
                .await;
            }
            let ends = |ports: [u16; 2]| {
                let mut ends = [
                    (a.dir.path("adapter.sock"), ports[0]),
                    (b.dir.path("adapter.sock"), ports[1]),
                ];
                if !a_dials {
                    ends.swap(0, 1);
                }
                ends
            };
            let old = radio(ends([47201, 47202])).await;
            wait_for("neighbours", || neighbours(&a) == 1 && neighbours(&b) == 1).await;
            pass([&a, &b], 40).await;
            for peer in [&a, &b] {
                assert!(!peer.has_event("silent_link_closed"), "{case}");
            }

            old.lost[dead].store(true, Ordering::Relaxed);
            let _good = if second_link {
                let good = radio(ends([47203, 47204])).await;
                wait_for("two links", || {
                    a.node().status()["adapter_links"] == 2
                        && b.node().status()["adapter_links"] == 2
                })
                .await;
                Some(good)
            } else {
                None
            };
            pass([&a, &b], 250).await;
            let left = usize::from(second_link);
            wait_for(&format!("{left} link left: {case}"), || {
                [&a, &b].iter().all(|peer| {
                    peer.node().status()["adapter_links"] == left && neighbours(peer) == left as u64
                })
            })
            .await;
            assert!(
                a.has_event("silent_link_closed") || b.has_event("silent_link_closed"),
                "{case}"
            );
            for peer in [&a, &b] {
                assert!(peer.has_event("adapter_link_down"), "{case}");
                // A question is not traffic that this node passed on.
                assert_eq!(peer.node().status()["forwarded"], 0, "{case}");
                assert!(!peer.has_event("forwarded"), "{case}");
            }
            a.stop().await;
            b.stop().await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_dead_in_one_direction_is_closed_by_the_node() {
    one_dead_direction(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_good_link_outlives_the_dead_one() {
    one_dead_direction(true).await;
}

/// A talks to B, and C is a quiet neighbour of A. The step that sends a message also runs the
/// timers, so it can produce a question to C. The message must leave all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_sent_in_the_step_of_a_question_still_leaves() {
    let (mut a, mut b, mut c) = (
        TestPeer::new("A_ask"),
        TestPeer::new("B_ask"),
        TestPeer::new("C_ask"),
    );
    let (ak, bk) = (a.key, b.key);
    for (peer, contact) in [(&mut a, Some(bk)), (&mut b, Some(ak)), (&mut c, None)] {
        let socket = peer.dir.path("adapter.sock");
        peer.start(|cfg| {
            cfg.discovery = true;
            cfg.adapter_socket = Some(socket);
            cfg.contacts = contact.into_iter().collect();
        })
        .await;
    }
    let sock = |peer: &TestPeer| peer.dir.path("adapter.sock");
    let _ab = radio([(sock(&a), 47301), (sock(&b), 47302)]).await;
    let ac = radio([(sock(&a), 47303), (sock(&c), 47304)]).await;
    wait_for("neighbours", || neighbours(&a) == 2 && neighbours(&b) == 1).await;
    send_ok(&a, &b, "first").await;
    ac.lost[1].store(true, Ordering::Relaxed);
    pass([&a, &b], 58).await;
    for i in 0..20 {
        // No tick of our own: the send is what finds the question due.
        a.node().skew_discovery_clock(1_000);
        send_ok(&a, &b, &format!("m{i}")).await;
    }
    assert_eq!(texts(&b).await.len(), 21);
    for mut peer in [a, b, c] {
        peer.stop().await;
    }
}

/// The neighbour here is this test. It greets once and then sends only something that the
/// discovery engine does not read. Handling that takes a long time: the event that reports it
/// does not return.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frame_the_engine_does_not_read_counts_on_arrival_and_after_its_handling() {
    let mut a = TestPeer::new("A_slow");
    let socket = a.dir.path("adapter.sock");
    let cfg = a.config(|cfg| {
        cfg.discovery = true;
        cfg.adapter_socket = Some(socket.clone());
    });
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let events = a.events.clone();
    let node = Node::start(
        cfg,
        Arc::new(move |event| {
            let slow = event["event"] == "rejected";
            events.lock().unwrap().push(event);
            if slow {
                entered_tx.send(()).unwrap();
                let _ = released.lock().unwrap().recv();
            }
        }),
    )
    .await
    .unwrap();
    a.node = Some(node);

    let attach = AdapterAttach {
        adapter: 1,
        role: AdapterRole::Responder,
        kind: DiscoveryLinkKind::Ble,
        slot: "127.0.0.1:47305".into(),
        expected_peer: None,
        transport: None,
    };
    let mut stream = UnixStream::connect(&socket).await.unwrap();
    write_attach(&mut stream, &serde_json::to_vec(&attach).unwrap()).await;
    let mut neighbour = ProtectedStream::connect_initiator(stream, LinkAuthConfig::anonymous(None))
        .await
        .unwrap();
    let greeting = Frame::Hello {
        link: Code([7; 16]),
        heard: Vec::new(),
        powered: false,
    };
    neighbour
        .send_data(&greeting.to_bytes().unwrap())
        .await
        .unwrap();
    // Frames are handled in order: once this one is, the greeting is, too.
    neighbour.send_data(b"{}").await.unwrap();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    release.send(()).unwrap();

    // Whether the node wants the link closed within `seconds` of its engine's clock.
    let closes = |seconds: u64| {
        let asked = (0..seconds).any(|_| a.node().tick_discovery_clock(1_000));
        asked || a.has_event("silent_link_closed")
    };
    assert!(!closes(100));
    neighbour.send_data(b"{}").await.unwrap();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!closes(60), "the frame counts when it arrives");
    release.send(()).unwrap();
    sleep(Duration::from_millis(500)).await;
    assert!(!closes(80), "the time spent handling it is no silence");
    assert!(closes(40), "silence after that closes the link");
    a.stop().await;
}

// --- Bulk lane (large-items design section 4.6, step P2) ---

/// A stream whose every write takes `delay`, so a test can queue frames while one is
/// still being written, as on a slow Bluetooth link.
struct SlowWrite<S> {
    inner: S,
    delay: Duration,
    sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
}

impl<S: AsyncRead + Unpin> AsyncRead for SlowWrite<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for SlowWrite<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let delay = self.delay;
        let sleep = self
            .sleep
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(delay)));
        match sleep.as_mut().poll(cx) {
            std::task::Poll::Ready(()) => {
                self.sleep = None;
                std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// One protected pair over an in-memory duplex: side A writes slowly through `handle`,
/// side B records every frame with the time it arrived. Returns the handle, the
/// arrivals, and the two writer tasks (aborted by the caller at the end).
async fn slow_pair(
    delay: Duration,
    with_bulk: bool,
) -> (
    OutboundHandle,
    Arc<Mutex<Vec<(String, std::time::Instant)>>>,
    tokio::task::JoinHandle<DuplexOutcome>,
    tokio::task::JoinHandle<DuplexOutcome>,
) {
    slow_pair_mode(delay, with_bulk, false).await
}

async fn slow_pair_mode(
    delay: Duration,
    with_bulk: bool,
    bulk_closed: bool,
) -> (
    OutboundHandle,
    Arc<Mutex<Vec<(String, std::time::Instant)>>>,
    tokio::task::JoinHandle<DuplexOutcome>,
    tokio::task::JoinHandle<DuplexOutcome>,
) {
    let (a_io, b_io) = tokio::io::duplex(1 << 16);
    let (a_side, b_side) = tokio::join!(
        ProtectedStream::handshake_as(
            SlowWrite {
                inner: a_io,
                delay,
                sleep: None,
            },
            AdapterRole::Initiator,
            LinkAuthConfig::anonymous(None),
        ),
        ProtectedStream::handshake_as(
            b_io,
            AdapterRole::Responder,
            LinkAuthConfig::anonymous(None)
        ),
    );
    let a_side = a_side.unwrap();
    let b_side = b_side.unwrap();
    let (a_stream, a_session) = a_side.into_parts();
    let (b_stream, b_session) = b_side.into_parts();
    let arrivals: Arc<Mutex<Vec<(String, std::time::Instant)>>> = Arc::default();
    let seen = arrivals.clone();
    let (b_tx, b_rx) = mpsc::channel(LINK_SEND_QUEUE);
    let (b_bulk_tx, b_bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
    let (b_shutdown_tx, shutdown_b) = watch::channel(false);
    // The senders and the shutdown sender stay alive inside the task: dropping them
    // would end B's writer at once.
    let b_task = tokio::spawn(async move {
        let _keepalive = (b_tx, b_bulk_tx, b_shutdown_tx);
        run_duplex_link(
            b_stream,
            b_session,
            b_rx,
            LaneReceivers {
                bulk: Some(b_bulk_rx),
                low: None,
            },
            Duration::from_secs(2),
            shutdown_b,
            move |frame| {
                let seen = seen.clone();
                Box::pin(async move {
                    seen.lock().unwrap().push((
                        String::from_utf8_lossy(&frame).into_owned(),
                        std::time::Instant::now(),
                    ));
                })
            },
        )
        .await
    });
    let (tx, rx) = mpsc::channel(LINK_SEND_QUEUE);
    let context = LinkContext::new(LinkBinding::for_test(3));
    let (handle, bulk_rx) = if bulk_closed {
        // The writer gets a bulk lane whose senders are already gone: the lane
        // is over, the link is not (review point 7).
        let (bulk_tx, bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
        drop(bulk_tx);
        (
            OutboundHandle::new(1, None, tx.clone(), Duration::from_secs(5), context),
            LaneReceivers {
                bulk: Some(bulk_rx),
                low: None,
            },
        )
    } else if with_bulk {
        let (bulk_tx, bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
        (
            OutboundHandle::new_with_bulk(
                1,
                None,
                tx.clone(),
                bulk_tx,
                Duration::from_secs(5),
                context,
            ),
            LaneReceivers {
                bulk: Some(bulk_rx),
                low: None,
            },
        )
    } else {
        (
            OutboundHandle::new(1, None, tx.clone(), Duration::from_secs(5), context),
            LaneReceivers::default(),
        )
    };
    // The handle's own senders keep both lanes open; this extra clone is not needed.
    drop(tx);
    let (a_shutdown_tx, shutdown_a) = watch::channel(false);
    let a_task = tokio::spawn(async move {
        let _keepalive = a_shutdown_tx;
        run_duplex_link(
            a_stream,
            a_session,
            rx,
            bulk_rx,
            Duration::from_secs(2),
            shutdown_a,
            |_frame| Box::pin(async {}),
        )
        .await
    });
    (handle, arrivals, a_task, b_task)
}

#[tokio::test]
async fn bulk_lane_text_overtakes_queued_bulk_and_bulk_paces_itself() {
    let delay = Duration::from_millis(40);
    let (handle, arrivals, a_task, b_task) = slow_pair(delay, true).await;
    // First bulk frame starts (slowly) writing.
    let first = handle.queue_bulk_frame(b"bulk-1".to_vec());
    sleep(Duration::from_millis(10)).await;
    // One more bulk frame may wait (room for one), then a text is queued.
    let second = handle.queue_bulk_frame(b"bulk-2".to_vec());
    let text = handle.queue_frame(b"text-1".to_vec());
    timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), text)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while arrivals.lock().unwrap().len() < 3 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let seen = arrivals.lock().unwrap().clone();
    let order: Vec<&str> = seen.iter().map(|(frame, _)| frame.as_str()).collect();
    assert_eq!(order, ["bulk-1", "text-1", "bulk-2"], "{seen:?}");
    // The text waited only for the bulk frame already being written plus its own write,
    // while the second bulk also waited its own write time again (the half-time rule).
    let text_gap = seen[1].1.duration_since(seen[0].1);
    let bulk_gap = seen[2].1.duration_since(seen[0].1);
    assert!(
        text_gap < delay * 2,
        "text waited {text_gap:?} behind bulk frames"
    );
    assert!(
        bulk_gap >= delay * 3 / 2,
        "second bulk frame came after only {bulk_gap:?}: no half-time wait"
    );
    a_task.abort();
    b_task.abort();
}

#[tokio::test]
async fn normal_frames_without_a_bulk_lane_behave_as_before() {
    // A phone without items: no bulk lane is ever fed (and the writer has none), so
    // frames keep their order and their old timing — no pacing gaps appear.
    let delay = Duration::from_millis(30);
    let (handle, arrivals, a_task, b_task) = slow_pair(delay, false).await;
    let mut pending = Vec::new();
    for n in 1..=4 {
        pending.push(handle.queue_frame(format!("text-{n}").into_bytes()));
    }
    for frame in pending {
        timeout(Duration::from_secs(5), frame)
            .await
            .unwrap()
            .unwrap();
    }
    // Even a bulk-queued frame on a lane-less handle is just the next normal frame.
    let fifth = handle.queue_bulk_frame(b"text-5".to_vec());
    timeout(Duration::from_secs(5), fifth)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while arrivals.lock().unwrap().len() < 5 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let seen = arrivals.lock().unwrap().clone();
    let order: Vec<&str> = seen.iter().map(|(frame, _)| frame.as_str()).collect();
    assert_eq!(
        order,
        ["text-1", "text-2", "text-3", "text-4", "text-5"],
        "{seen:?}"
    );
    for pair in seen.windows(2) {
        let gap = pair[1].1.duration_since(pair[0].1);
        assert!(
            gap < delay * 2,
            "gap {gap:?} between normal frames grew; pacing must not touch them"
        );
    }
    a_task.abort();
    b_task.abort();
}

#[tokio::test]
async fn bulk_lane_holds_one_frame_and_relay_size_chooses_the_lane() {
    let (tx, mut normal_rx) = mpsc::channel(LINK_SEND_QUEUE);
    let (bulk_tx, mut bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
    let context = LinkContext::new(LinkBinding::for_test(9));
    let handle =
        OutboundHandle::new_with_bulk(1, None, tx, bulk_tx, Duration::from_secs(5), context);
    // Room for one bulk frame: the next one is refused at once and never queued.
    let _first = handle.queue_bulk_frame(vec![1]);
    let second = handle.queue_bulk_frame(vec![2]);
    let err = timeout(Duration::from_secs(2), second)
        .await
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("bulk send queue is full"), "{err}");
    match bulk_rx.try_recv().unwrap() {
        Queued::Frame { bytes, .. } => assert_eq!(bytes, vec![1]),
        Queued::Close => panic!("unexpected close"),
    }
    // Relayed frames: at the threshold the normal lane, over it the bulk lane.
    assert!(!relay_frame_is_bulk(&vec![0; RELAY_BULK_THRESHOLD_BYTES]));
    assert!(relay_frame_is_bulk(&vec![
        0;
        RELAY_BULK_THRESHOLD_BYTES + 1
    ]));
    let _small = handle.queue_relay_frame(vec![0; RELAY_BULK_THRESHOLD_BYTES]);
    let _large = handle.queue_relay_frame(vec![0; RELAY_BULK_THRESHOLD_BYTES + 1]);
    match normal_rx.try_recv().unwrap() {
        Queued::Frame { bytes, .. } => assert_eq!(bytes.len(), RELAY_BULK_THRESHOLD_BYTES),
        Queued::Close => panic!("unexpected close"),
    }
    match bulk_rx.try_recv().unwrap() {
        Queued::Frame { bytes, .. } => assert_eq!(bytes.len(), RELAY_BULK_THRESHOLD_BYTES + 1),
        Queued::Close => panic!("unexpected close"),
    }
}

/// Step P4 relay switch: a phone relaying frames that carry no items sends the same
/// bytes in the same order as before the bulk lane existed (frames at or below the
/// threshold take the normal queue exactly as they did).
#[tokio::test]
async fn relayed_frames_arrive_unchanged_in_order() {
    let (mut a, mut b, mut c) = (
        TestPeer::new("RA"),
        TestPeer::new("RB"),
        TestPeer::new("RC"),
    );
    b.start(|cfg| {
        cfg.public_relay = true;
        cfg.routes = vec![
            Route {
                destination: a.id,
                via: a.addr,
                expected_peer: None,
            },
            Route {
                destination: c.id,
                via: c.addr,
                expected_peer: None,
            },
        ];
    })
    .await;
    a.start(|cfg| {
        cfg.contacts = vec![c.key];
        cfg.routes = vec![Route {
            destination: c.id,
            via: b.addr,
            expected_peer: Some(b.key),
        }];
    })
    .await;
    c.start(|cfg| {
        cfg.contacts = vec![a.key];
        cfg.routes = vec![Route {
            destination: a.id,
            via: b.addr,
            expected_peer: None,
        }];
    })
    .await;
    let sent = ["relay-one", "relay-two", "relay-three"];
    for text in sent {
        send_ok(&a, &c, text).await;
    }
    send_ok(&c, &a, "relay-back").await;
    assert_eq!(
        texts(&c).await,
        sent.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );
    assert_eq!(texts(&a).await, vec!["relay-back".to_owned()]);
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

// --- P2 review tests (points 3, 5 and 7): each rule pinned alone ---

/// (5a) Two bulk frames and no text: the gap between their arrivals is at
/// least one and a half write times (the half-time pause). Fails without it.
#[tokio::test]
async fn bulk_only_frames_obey_the_half_time_pause() {
    let delay = Duration::from_millis(40);
    let (handle, arrivals, a_task, b_task) = slow_pair(delay, true).await;
    let first = handle.queue_bulk_frame(b"bulk-a".to_vec());
    timeout(Duration::from_secs(5), first)
        .await
        .unwrap()
        .unwrap();
    // Queue the second the moment the first write finished: without the
    // pause it would arrive one write time later.
    let second = handle.queue_bulk_frame(b"bulk-b".to_vec());
    timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while arrivals.lock().unwrap().len() < 2 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let seen = arrivals.lock().unwrap().clone();
    assert_eq!(seen[0].0, "bulk-a");
    assert_eq!(seen[1].0, "bulk-b");
    let gap = seen[1].1.duration_since(seen[0].1);
    assert!(
        gap >= delay * 3 / 2,
        "bulk gap {gap:?} under 1.5x the {delay:?} write: no half-time pause"
    );
    a_task.abort();
    b_task.abort();
}

/// (5b) Text 1 is being written, bulk 1 becomes due, text 2 is queued: the
/// order is text 1, text 2, bulk 1 (biased select). Repeated rounds, because
/// an unbiased select picks bulk 1 sometimes.
#[tokio::test]
async fn two_texts_beat_a_due_bulk_frame_repeatedly() {
    let delay = Duration::from_millis(40);
    let (handle, arrivals, a_task, b_task) = slow_pair(delay, true).await;
    for round in 0..8 {
        let base = arrivals.lock().unwrap().len();
        let text1 = handle.queue_frame(format!("text1-{round}").into_bytes());
        sleep(Duration::from_millis(10)).await;
        let bulk = handle.queue_bulk_frame(format!("bulk-{round}").into_bytes());
        let text2 = handle.queue_frame(format!("text2-{round}").into_bytes());
        timeout(Duration::from_secs(5), text1)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(5), text2)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(5), bulk)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while arrivals.lock().unwrap().len() < base + 3 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let seen = arrivals.lock().unwrap().clone();
        let order: Vec<&str> = seen[base..]
            .iter()
            .map(|(frame, _)| frame.as_str())
            .collect();
        assert_eq!(
            order,
            [
                format!("text1-{round}").as_str(),
                format!("text2-{round}").as_str(),
                format!("bulk-{round}").as_str()
            ],
            "round {round}"
        );
    }
    a_task.abort();
    b_task.abort();
}

/// (5c) Byte order of normal frames with the production lane present
/// (`Some(bulk_rx)` in the writer, as every real link runs it).
#[tokio::test]
async fn normal_frames_keep_exact_byte_order_with_bulk_lane_present() {
    let (handle, arrivals, a_task, b_task) = slow_pair(Duration::from_millis(5), true).await;
    let sent = ["ord-1", "ord-2", "ord-3", "ord-4", "ord-5"];
    let mut pending = Vec::new();
    for frame in sent {
        pending.push(handle.queue_frame(frame.as_bytes().to_vec()));
    }
    for frame in pending {
        timeout(Duration::from_secs(5), frame)
            .await
            .unwrap()
            .unwrap();
    }
    timeout(Duration::from_secs(5), async {
        while arrivals.lock().unwrap().len() < sent.len() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let seen = arrivals.lock().unwrap().clone();
    let order: Vec<&str> = seen.iter().map(|(frame, _)| frame.as_str()).collect();
    assert_eq!(order, sent);
    a_task.abort();
    b_task.abort();
}

/// (7) A bulk lane whose senders are gone means "lane over", never "link
/// closed": normal frames keep flowing on the same writer.
#[tokio::test]
async fn closed_bulk_lane_leaves_the_link_open() {
    let (handle, arrivals, a_task, b_task) =
        slow_pair_mode(Duration::from_millis(10), false, true).await;
    let frame = handle.queue_frame(b"still-open".to_vec());
    timeout(Duration::from_secs(5), frame)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while arrivals.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(arrivals.lock().unwrap()[0].0, "still-open");
    a_task.abort();
    b_task.abort();
}

/// (3) The relay threshold compares the envelope (for hop frames, the sealed
/// box), on both sides of 14 KiB.
#[tokio::test]
async fn relay_threshold_compares_envelope_and_sealed_hop() {
    use pathweft_core::discovery::{Code, Direction, Frame};
    // Plain frames: exactly the threshold is normal, one over is bulk.
    assert!(!relay_frame_is_bulk(&vec![
        0_u8;
        RELAY_BULK_THRESHOLD_BYTES
    ]));
    assert!(relay_frame_is_bulk(&vec![
        0_u8;
        RELAY_BULK_THRESHOLD_BYTES + 1
    ]));
    // Hop frames: the JSON frame is far larger than the sealed box, but the
    // sealed length decides.
    let hop = |sealed_len: usize| {
        Frame::Hop {
            link: Code([1_u8; 16]),
            label: Code([2_u8; 16]),
            dir: Direction::TowardTarget,
            hops_left: None,
            sealed: vec![7_u8; sealed_len],
        }
        .to_bytes()
        .unwrap()
    };
    let small = hop(RELAY_BULK_THRESHOLD_BYTES);
    assert!(
        small.len() > RELAY_BULK_THRESHOLD_BYTES,
        "frame JSON {small_len} must exceed the threshold for this test to bite",
        small_len = small.len()
    );
    assert!(
        !relay_frame_is_bulk(&small),
        "sealed at threshold stays normal"
    );
    let big = hop(RELAY_BULK_THRESHOLD_BYTES + 1);
    assert!(
        relay_frame_is_bulk(&big),
        "sealed over threshold takes bulk"
    );
}

/// Nearby part 3 (design A7): a private frame overtakes waiting public ones, and a full
/// public queue never makes a private frame fail. The writer is held by a tiny duplex
/// buffer, so the queue order at the moment the private frame arrives is known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_frame_overtakes_waiting_low_frames_and_a_full_low_queue_never_fails_it() {
    let (client_io, server_io) = tokio::io::duplex(64);
    let client_fut = ProtectedStream::connect_initiator(client_io, LinkAuthConfig::anonymous(None));
    let server_fut = ProtectedStream::accept_responder(server_io, LinkAuthConfig::anonymous(None));
    let (client, mut server) = tokio::try_join!(client_fut, server_fut).unwrap();
    let context = client.context();
    let (stream, session) = client.into_parts();
    let (tx, rx) = tokio::sync::mpsc::channel(LINK_SEND_QUEUE);
    let (low_tx, low_rx) = tokio::sync::mpsc::channel(LINK_LOW_SEND_QUEUE);
    let handle = OutboundHandle::new_with_low(1, None, tx, low_tx, Duration::from_secs(5), context);
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let writer = tokio::spawn(run_duplex_link(
        stream,
        session,
        rx,
        LaneReceivers {
            low: Some(low_rx),
            ..Default::default()
        },
        Duration::from_secs(5),
        shutdown_rx,
        |_| Box::pin(async {}),
    ));

    let big = vec![b'x'; 600];
    let first = handle.queue_low_frame(big.clone());
    // Wait until the writer has taken the first frame (its low queue is empty again) and
    // is blocked writing it into the small duplex buffer.
    let low_tx = handle.low_tx.clone().unwrap();
    for _ in 0..500 {
        if low_tx.capacity() == LINK_LOW_SEND_QUEUE {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        low_tx.capacity(),
        LINK_LOW_SEND_QUEUE,
        "writer took the first frame"
    );
    let rest: Vec<_> = (0..LINK_LOW_SEND_QUEUE)
        .map(|_| handle.queue_low_frame(b"low".to_vec()))
        .collect();
    // The low queue holds its 2 waiting frames once the writer took the first; a third
    // waiting low frame is refused and must not fail a private frame queued afterwards.
    let overflow = handle.queue_low_frame(b"overflow".to_vec());
    let private = handle.queue_frame(b"private".to_vec());

    let mut frames = Vec::new();
    for _ in 0..4 {
        let frame = timeout(Duration::from_secs(10), server.recv_data())
            .await
            .expect("frame in time")
            .unwrap()
            .unwrap();
        frames.push(frame);
    }
    assert!(
        timeout(Duration::from_secs(5), first)
            .await
            .unwrap()
            .is_ok()
    );
    for queued in rest {
        assert!(
            timeout(Duration::from_secs(5), queued)
                .await
                .unwrap()
                .is_ok()
        );
    }
    assert!(
        timeout(Duration::from_secs(5), private)
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        overflow.await.is_err(),
        "a third waiting low frame has no place"
    );
    assert_eq!(
        frames[0].len(),
        600,
        "the frame already being written goes first"
    );
    assert_eq!(
        frames[1], b"private",
        "the private frame overtakes waiting low frames"
    );
    assert_eq!(frames[2], b"low");
    assert_eq!(frames[3], b"low");

    // A full normal queue does not stop a low frame from taking its low place either:
    // the writer is blocked on the duplex buffer until the server reads, so both queues
    // stay as they are filled here.
    // Big frames: the writer blocks inside the first one's record write, so the
    // queue stays exactly as filled here (the flake was small frames draining
    // through the duplex buffer at unpredictable speeds).
    let _held: Vec<_> = (0..LINK_SEND_QUEUE)
        .map(|_| handle.queue_frame(vec![b'h'; 600]))
        .collect();
    assert!(handle.tx.capacity() <= 1, "the normal queue is full");
    let _low = handle.queue_low_frame(b"low-after".to_vec());
    assert_eq!(
        low_tx.capacity(),
        LINK_LOW_SEND_QUEUE - 1,
        "the low frame queued"
    );
    writer.abort();
    drop(handle);
}

/// B4 (review fix): a handle with no low queue refuses low frames instead of falling
/// back to the normal queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_low_frame_is_refused_without_a_low_queue() {
    let (client_io, server_io) = tokio::io::duplex(1024);
    let client_fut = ProtectedStream::connect_initiator(client_io, LinkAuthConfig::anonymous(None));
    let server_fut = ProtectedStream::accept_responder(server_io, LinkAuthConfig::anonymous(None));
    let (client, _server) = tokio::try_join!(client_fut, server_fut).unwrap();
    let context = client.context();
    let (stream, session) = client.into_parts();
    let (tx, rx) = tokio::sync::mpsc::channel(LINK_SEND_QUEUE);
    let handle = OutboundHandle::new(7, None, tx, Duration::from_secs(2), context);
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let writer = tokio::spawn(run_duplex_link(
        stream,
        session,
        rx,
        LaneReceivers {
            low: None,
            ..Default::default()
        },
        Duration::from_secs(2),
        shutdown_rx,
        |_| Box::pin(async {}),
    ));
    let refused = timeout(
        Duration::from_secs(3),
        handle.queue_low_frame(b"low".to_vec()),
    )
    .await;
    let refused = refused.is_ok_and(|r| r.is_err());
    assert!(refused, "a low frame without a low queue was not refused");
    // The normal queue still works on the same handle.
    assert!(
        timeout(
            Duration::from_secs(3),
            handle.queue_frame(b"private".to_vec())
        )
        .await
        .is_ok_and(|r| r.is_ok())
    );
    writer.abort();
}

/// Item 3a (third review): a `PWNK`/`PWN1` first frame gets no exception at
/// the inbound gate. With Nearby off (and on) it is just an invalid first
/// frame: the link closes at once and holds no slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_magic_first_frame_closes_the_inbound_link() {
    let mut b = TestPeer::new("GAP_PWN");
    b.start(|cfg| {
        cfg.nearby = false;
    })
    .await;
    let mut link = sr_anonymous_tcp_link(b.addr).await;
    let mut frame = b"PWNK".to_vec();
    frame.extend_from_slice(&[7u8; 200]);
    link.send_data(&frame).await.unwrap();
    let closed = timeout(Duration::from_secs(2), link.recv_data()).await;
    assert!(
        matches!(closed, Ok(Ok(None)) | Ok(Err(_))),
        "a PWNK first frame must close the link like any invalid first frame"
    );
    b.stop().await;
}
