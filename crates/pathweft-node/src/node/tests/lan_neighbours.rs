//! E-18 step 1: local network discovery and traffic over Protected Links.
//! Every test announces on its own port of the loopback network, so tests that run at the same
//! time, also in other processes, never hear each other.
use super::group_messages::{group_of, messages as group_rows, send as group_send, wait_message};
use super::*;
use crate::node::lan::{Announcement, GROUP, Interface, Setting, open_multicast};

const LOOPBACK: &str = "127.0.0.1/8";

/// The announcement port of one test. The port stays taken on 127.0.0.1 while the test holds
/// this, so no other test, here or in another process, is given it (the group sockets bind the
/// group address, which this does not block).
struct GroupPort {
    _held: std::net::UdpSocket,
    port: u16,
}

fn announcement_port() -> GroupPort {
    let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    // The node's new unicast socket shares 127.0.0.1:port with SO_REUSEADDR. Set it after the
    // bind so this reservation still comes from the kernel's unique ephemeral pool.
    use std::os::fd::AsRawFd;
    let on: libc::c_int = 1;
    // SAFETY: valid held socket and a valid int of the given size.
    let set = unsafe {
        libc::setsockopt(
            held.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(set, 0, "reserve the announcement port with SO_REUSEADDR");
    GroupPort { _held: held, port }
}

/// A socket of the test itself in the group of `port`: it hears every announcement and can make
/// up its own.
fn group_socket(port: u16) -> tokio::net::UdpSocket {
    let interface = Interface::parse(LOOPBACK).unwrap();
    let socket = open_multicast(Setting { interface, port }).unwrap();
    socket.set_nonblocking(true).unwrap();
    tokio::net::UdpSocket::from_std(socket).unwrap()
}

/// A listening TCP port whose accept queue is full, so a fresh connect hangs until its timeout.
struct StalledTarget {
    _listener: std::net::TcpListener,
    _clients: Vec<std::net::TcpStream>,
    addr: SocketAddr,
}

fn stalled_target() -> StalledTarget {
    stalled_target_at(0)
}

/// Like [`stalled_target`], on a chosen port (`0` for any free port).
fn stalled_target_at(chosen_port: u16) -> StalledTarget {
    use std::os::fd::FromRawFd;
    // SAFETY: plain socket(2); the descriptor is owned by the listener right after.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0);
    let on: libc::c_int = 1;
    // SAFETY: valid descriptor and a valid int of the given size.
    let set = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    assert_eq!(set, 0);
    let address = libc::sockaddr_in {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        sin_len: std::mem::size_of::<libc::sockaddr_in>() as u8,
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: chosen_port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes([127, 0, 0, 1]),
        },
        sin_zero: [0; 8],
    };
    // SAFETY: valid descriptor and sockaddr_in of the given size.
    let bound = unsafe {
        libc::bind(
            fd,
            (&address as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    assert_eq!(bound, 0);
    // SAFETY: valid listening descriptor.
    assert_eq!(unsafe { libc::listen(fd, 1) }, 0);
    let mut got: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: valid descriptor and output buffer of the given size.
    let named =
        unsafe { libc::getsockname(fd, (&mut got as *mut libc::sockaddr_in).cast(), &mut length) };
    assert_eq!(named, 0);
    let port = u16::from_be(got.sin_port);
    let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    assert!(port >= 1024);
    let clients = (0..2)
        .map(|_| std::net::TcpStream::connect(addr).unwrap())
        .collect();
    StalledTarget {
        _listener: listener,
        _clients: clients,
        addr,
    }
}

fn listed_ports(peer: &Peer) -> Vec<u16> {
    let rt = peer.node().state.discovery.as_ref().unwrap();
    rt.links
        .lock()
        .unwrap()
        .iter()
        .filter_map(|entry| match &entry.target {
            DiscoveryTarget::Tcp { address, .. } => Some(address.port()),
            _ => None,
        })
        .collect()
}

async fn announce(socket: &tokio::net::UdpSocket, group_port: u16, tcp_port: u16, leaving: bool) {
    let mut nonce = [0_u8; 8];
    nonce.copy_from_slice(&Uuid::new_v4().as_bytes()[..8]);
    let bytes = Announcement {
        port: tcp_port,
        nonce,
        leaving,
    }
    .to_bytes();
    socket.send_to(&bytes, (GROUP, group_port)).await.unwrap();
}

impl Peer {
    /// Start with discovery and Protected Links on, as a phone does, and no links or routes.
    async fn start_lan(&mut self, contacts: &[&Peer]) {
        self.start_lan_with(contacts, false).await;
    }

    async fn start_lan_with(&mut self, contacts: &[&Peer], feeds: bool) {
        let keys: Vec<PublicKey> = contacts.iter().map(|peer| peer.key).collect();
        let config: Config = serde_json::from_value(json!({
            "name": self.name,
            "identity": self.dir.0.join("identity.json"),
            "control_socket": self.dir.0.join("control.sock"),
            "listen": self.addr,
            "adapter_socket": self.dir.0.join("adapter.sock"),
            "contacts": keys,
            "discovery": true,
            "forward_secrecy": false,
            "feeds": feeds.then(|| json!({"dir": self.dir.0.join("feeds")})),
        }))
        .unwrap();
        let events = self.events.clone();
        self.node = Some(
            Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
                .await
                .unwrap(),
        );
    }

    async fn lan(&self, interface: Option<&str>, port: u16) -> Response {
        let request = Request::Lan {
            interface: interface.map(str::to_owned),
            port: Some(port),
        };
        self.node().request(request).await
    }

    fn lan_status(&self) -> Value {
        self.node().status()["discovery"]["lan"].clone()
    }

    fn lan_links(&self) -> u64 {
        self.lan_status()["links"].as_u64().unwrap()
    }
}

/// Waits until `ready` says yes, at most `seconds`.
async fn until(what: &str, seconds: u64, ready: impl Fn() -> bool) {
    let waited = timeout(Duration::from_secs(seconds), async {
        while !ready() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "{what}");
}

/// Wait until `peer`'s LAN socket is open. Naming a network (`Request::Lan`) only sets
/// it; the LAN task opens the multicast socket next, and the status says `on` only just
/// after that. An announcement sent before then reaches nobody, and a stranger in these
/// tests, unlike a real node, announces only once — under load that race lost the one
/// datagram and the node never dialled (about 1 run in 20, always the accept timeout).
async fn until_lan_on(peer: &Peer) {
    until("the node listens on the network", 10, || {
        peer.lan_status()["on"] == true
    })
    .await;
}

fn neighbours(peer: &Peer) -> u64 {
    peer.node().status()["discovery"]["neighbours"]
        .as_u64()
        .unwrap()
}

/// Every event of `peer`, as text.
fn all_events(peer: &Peer) -> String {
    serde_json::to_string(&*peer.events.lock().unwrap()).unwrap()
}

fn id_text(id: NodeId) -> String {
    json!(id).as_str().unwrap().to_owned()
}

fn key_text(key: PublicKey) -> String {
    json!(key).as_str().unwrap().to_owned()
}

/// Two contacts and a stranger on one network, with no link, route or address given: they find
/// each other, the message goes over the Wi-Fi link, and the stranger learns nobody's ID.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_on_one_network_find_each_other_and_deliver_with_no_route() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    c.start_lan(&[]).await;
    // Without the local network nobody is in reach.
    let reply = a.send(&b, "before", 1000).await;
    assert!(!reply.ok, "nothing links them yet");
    let listener = group_socket(port);
    for peer in [&a, &b, &c] {
        let reply = peer.lan(Some(LOOPBACK), port).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(reply.result.unwrap()["on"], true);
    }
    for peer in [&a, &b, &c] {
        until(&format!("{} links to both others", peer.name), 10, || {
            peer.lan_links() == 2 && neighbours(peer) == 2
        })
        .await;
        assert_eq!(peer.node().status()["routes"], 0);
        assert_eq!(peer.lan_status()["on"], true);
    }
    let reply = a.send(&b, "over the Wi-Fi", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(texts(&b), vec!["over the Wi-Fi".to_string()]);
    let reply = b.send(&a, "and back", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(texts(&a), vec!["and back".to_string()]);
    // The Network screen shows a Wi-Fi path.
    let view = a
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(b.id),
            watching: false,
            start: 0,
        })
        .await
        .result
        .unwrap();
    assert_eq!(view["people"][0]["path"]["over"], "lan", "{view}");
    // The announcements say only that a node listens on a port: 17 bytes, a fresh nonce each.
    let mut buffer = [0_u8; 64];
    let mut nonces = HashSet::new();
    let mut ports = HashSet::new();
    while let Ok(Ok((length, _))) =
        timeout(Duration::from_millis(100), listener.recv_from(&mut buffer)).await
    {
        assert_eq!(length, 17);
        let announcement = Announcement::parse(&buffer[..length]).unwrap();
        assert!(
            nonces.insert(announcement.nonce),
            "a nonce is never repeated"
        );
        ports.insert(announcement.port);
    }
    let tcp: HashSet<u16> = [&a, &b, &c].iter().map(|p| p.addr.port()).collect();
    assert_eq!(ports, tcp);
    // The stranger has no contact and saw no ID, key or name of the two.
    assert!(c.node().status()["discovery"]["routes"] == 0);
    let seen = all_events(&c);
    for (id, key, name) in [(a.id, a.key, "\"A\""), (b.id, b.key, "\"B\"")] {
        assert!(!seen.contains(&id_text(id)), "the stranger saw an ID");
        assert!(!seen.contains(&key_text(key)), "the stranger saw a key");
        assert!(!seen.contains(name), "the stranger saw a name");
    }
    for peer in [&mut a, &mut b, &mut c] {
        peer.stop().await;
    }
}

/// A group created over direct routes, then both nodes restart with only LAN discovery.
async fn group_pair_on_lan() -> (Peer, Peer, NodeId, GroupPort) {
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_direct(&[&b], false).await;
    b.start_direct(&[&a], false).await;
    let group = group_of(&a, &[&b]).await;
    a.stop().await;
    b.stop().await;
    let held = announcement_port();
    let port = held.port;
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    // Both discovery routes come up as personal messages connect them.
    assert!(a.send(&b, "warm", 8000).await.ok);
    assert!(b.send(&a, "warm back", 8000).await.ok);
    for peer in [&a, &b] {
        until("both routes", 8, || {
            peer.node().status()["discovery"]["routes"] != 0
        })
        .await;
    }
    (a, b, group, held)
}

/// A group message waiting on its backoff goes out at once when a new LAN link binds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_messages_waiting_go_out_when_a_lan_link_binds() {
    let (mut a, mut b, group, held) = group_pair_on_lan().await;
    let port = held.port;
    // A's network goes; both lose the route.
    assert!(a.lan(None, port).await.ok);
    until("A is off the network", 5, || {
        a.lan_links() == 0 && a.node().status()["discovery"]["routes"] == 0
    })
    .await;
    until("B dropped its route to A", 5, || {
        b.node().status()["discovery"]["routes"] == 0
    })
    .await;
    let message = group_send(&a, group, "written while apart").await;
    // Let the failed tries grow the old backoff.
    sleep(Duration::from_secs(3)).await;
    let rows = group_rows(&b, group).await;
    assert!(
        !rows.iter().any(|row| row["text"] == "written while apart"),
        "not delivered while apart"
    );
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until("A route back", 4, || {
        a.node().status()["discovery"]["routes"] != 0
    })
    .await;
    let started = Instant::now();
    assert!(
        timeout(
            Duration::from_secs(1),
            wait_message(&b, group, "written while apart")
        )
        .await
        .is_ok(),
        "group message waited after the link came back ({message})"
    );
    eprintln!("E-145 group outbox took {:?}", started.elapsed());
    a.stop().await;
    b.stop().await;
}

/// Two live nodes on one address both answer the quick check, so both stay listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_live_nodes_on_one_ip_both_stay_listed() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
    a.start_lan(&[&b, &c]).await;
    b.start_lan(&[&a, &c]).await;
    c.start_lan(&[&a, &b]).await;
    for peer in [&a, &b, &c] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    until("two ports on this address are listed", 10, || {
        a.node().status()["discovery"]["links"] == 2
    })
    .await;
    // Past the 1.5 s check: both live nodes answer, so neither is dropped.
    sleep(Duration::from_millis(2300)).await;
    assert_eq!(a.node().status()["discovery"]["links"], 2);
    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// A check result is for the exact listing it started with; a newer listing on the same address
/// stays, and after a network change nothing from the old run survives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_check_result_removes_neither_a_newer_listing_nor_anything_after_a_network_change() {
    let held = announcement_port();
    let port = held.port;
    let old = stalled_target();
    let live = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live_port = live.local_addr().unwrap().port();
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let socket = group_socket(port);
    // Old listing (its connect hangs).
    announce(&socket, port, old.addr.port(), false).await;
    until("old listing", 5, || {
        listed_ports(&a) == vec![old.addr.port()]
    })
    .await;
    // A new port on the same address is pending while the old listing is checked.
    announce(&socket, port, live_port, false).await;
    // The old listing goes and comes back with a new LinkId before that check finishes.
    announce(&socket, port, old.addr.port(), true).await;
    until("old listing gone", 5, || listed_ports(&a).is_empty()).await;
    announce(&socket, port, old.addr.port(), false).await;
    until("old listing back", 5, || {
        listed_ports(&a) == vec![old.addr.port()]
    })
    .await;
    // The late result for the first listing must not remove the newer one.
    sleep(Duration::from_millis(2300)).await;
    assert_eq!(listed_ports(&a), vec![old.addr.port()]);
    // Network changes while a fresh check of the old listing is in flight.
    announce(&socket, port, live_port, false).await;
    assert!(a.lan(None, port).await.ok);
    until("network off", 5, || a.lan_status()["on"] == false).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    announce(&socket, port, old.addr.port(), false).await;
    until("old listing after network change", 5, || {
        listed_ports(&a) == vec![old.addr.port()]
    })
    .await;
    sleep(Duration::from_millis(2300)).await;
    // The listing after the network change stays; nothing pending from the old run appears.
    assert_eq!(listed_ports(&a), vec![old.addr.port()]);
    assert_eq!(a.node().status()["discovery"]["links"], 1);
    a.stop().await;
}

/// A full address with two dead older listings: the newcomer is held pending, and after the
/// checks remove both dead listings it is listed without a second announcement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quick_returns_are_not_refused_as_address_full_for_good() {
    let held = announcement_port();
    let port = held.port;
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_port = first.local_addr().unwrap().port();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second_port = second.local_addr().unwrap().port();
    let port3 = crate::test_ports::free_loopback_addr().port();
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let socket = group_socket(port);
    announce(&socket, port, first_port, false).await;
    until("first listing", 5, || listed_ports(&a) == vec![first_port]).await;
    announce(&socket, port, second_port, false).await;
    until("two live listings", 5, || {
        let ports = listed_ports(&a);
        ports.len() == 2 && ports.contains(&first_port) && ports.contains(&second_port)
    })
    .await;
    // Both old nodes go away.
    drop(first);
    drop(second);
    // A third port arrives while the address is full: held pending, then listed once both dead
    // older listings are checked and removed, without another announcement.
    announce(&socket, port, port3, false).await;
    until("third listing without a second announcement", 5, || {
        listed_ports(&a) == vec![port3]
    })
    .await;
    assert_eq!(a.node().status()["discovery"]["links"], 1);
    a.stop().await;
}

/// A receive error on the optional unicast socket closes only that socket; multicast goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_unicast_socket_error_does_not_end_the_lan_run() {
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let socket = group_socket(port);
    let new_port = crate::test_ports::free_loopback_addr().port();
    {
        let rt = a.node().state.discovery.as_ref().unwrap();
        rt.lan.fail_unicast_once();
    }
    until("the unicast receive error was taken", 3, || {
        !a.node()
            .state
            .discovery
            .as_ref()
            .unwrap()
            .lan
            .fail_unicast_pending()
    })
    .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(a.lan_status()["on"], true);
    // Multicast still works after the unicast socket is gone.
    announce(&socket, port, new_port, false).await;
    until("multicast listing after the unicast error", 5, || {
        listed_ports(&a) == vec![new_port]
    })
    .await;
    assert_eq!(a.node().status()["discovery"]["links"], 1);
    a.stop().await;
}

/// A LAN connection that ends by error and is refused on redial drops its listing at once, not
/// after the old quiet or bind time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_redial_after_an_error_drops_the_listing_at_once() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    b.node()
        .state
        .discovery
        .as_ref()
        .unwrap()
        .lan
        .silence_leaving();
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    // B's Wi-Fi vanishes without a goodbye; A's connection to it ends by error.
    b.stop().await;
    sleep(Duration::from_millis(300)).await;
    // Model the error end of A's started connection (a vanished network).
    {
        let rt = a.node().state.discovery.as_ref().unwrap();
        let links = rt.links.lock().unwrap();
        links
            .iter()
            .find_map(|entry| entry.lan_dial.as_ref())
            .unwrap()
            .note_error_end();
    }
    // A message makes A redial the old port; it is refused, so the listing goes at once.
    let reply = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "to a gone neighbour".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    until("the dead listing is dropped", 3, || {
        a.node().status()["discovery"]["links"] == 0
    })
    .await;
    a.stop().await;
}

/// Unicast announcements use the same neighbour state: a new one is taken and answered once, a
/// known one is not answered, one from outside the subnet is ignored, and the new-neighbour rate
/// limit still holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unicast_announcements_are_taken_limited_and_only_answered_once() {
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let sender = tokio::net::UdpSocket::bind("127.0.0.2:0").await.unwrap();
    let receiver = tokio::net::UdpSocket::bind(("127.0.0.2", port))
        .await
        .unwrap();
    let tcp_port = crate::test_ports::free_loopback_addr().port();
    let announcement = Announcement {
        port: tcp_port,
        nonce: [1; 8],
        leaving: false,
    }
    .to_bytes();
    sender
        .send_to(&announcement, ("127.0.0.1", port))
        .await
        .unwrap();
    let mut buffer = [0_u8; 64];
    let (length, from) = timeout(Duration::from_secs(3), receiver.recv_from(&mut buffer))
        .await
        .expect("a unicast answer for a new neighbour")
        .unwrap();
    assert_eq!(length, 17);
    let reply = Announcement::parse(&buffer[..length]).unwrap();
    assert_eq!(reply.port, a.addr.port());
    assert!(!reply.leaving);
    assert_eq!(from.port(), port);
    until("the unicast neighbour is listed", 3, || {
        a.node().status()["discovery"]["links"] == 1
    })
    .await;
    // Known: no answer within the gap, so two nodes cannot ping-pong.
    let known = Announcement {
        port: tcp_port,
        nonce: [2; 8],
        leaving: false,
    }
    .to_bytes();
    sender.send_to(&known, ("127.0.0.1", port)).await.unwrap();
    assert!(
        timeout(Duration::from_millis(400), receiver.recv_from(&mut buffer))
            .await
            .is_err(),
        "no unicast answer to a known neighbour"
    );
    a.stop().await;

    // Rate limit on the same second socket: four new neighbours at once, then one per 2 s.
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let tcp_port = crate::test_ports::free_loopback_addr().port();
    let mut senders = Vec::new();
    for i in 0..6_u8 {
        let ip = std::net::Ipv4Addr::new(127, 0, 0, 2 + i);
        let sender = tokio::net::UdpSocket::bind((ip, 0)).await.unwrap();
        let bytes = Announcement {
            port: tcp_port,
            nonce: [10 + i; 8],
            leaving: false,
        }
        .to_bytes();
        sender.send_to(&bytes, ("127.0.0.1", port)).await.unwrap();
        senders.push(sender);
    }
    sleep(Duration::from_millis(200)).await;
    assert_eq!(a.node().status()["discovery"]["links"], 4);
    sleep(Duration::from_millis(2000)).await;
    let ip = std::net::Ipv4Addr::new(127, 0, 0, 8);
    let sender = tokio::net::UdpSocket::bind((ip, 0)).await.unwrap();
    let bytes = Announcement {
        port: tcp_port,
        nonce: [20; 8],
        leaving: false,
    }
    .to_bytes();
    sender.send_to(&bytes, ("127.0.0.1", port)).await.unwrap();
    until("one more after the rate limit", 3, || {
        a.node().status()["discovery"]["links"] == 5
    })
    .await;
    drop(senders);
    a.stop().await;

    // Outside the named subnet: ignored and unanswered over unicast like multicast.
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some("127.0.0.1/30"), port).await.ok);
    until_lan_on(&a).await;
    let sender = tokio::net::UdpSocket::bind("127.0.0.10:0").await.unwrap();
    let receiver = tokio::net::UdpSocket::bind(("127.0.0.10", port))
        .await
        .unwrap();
    let bytes = Announcement {
        port: tcp_port,
        nonce: [30; 8],
        leaving: false,
    }
    .to_bytes();
    sender.send_to(&bytes, ("127.0.0.1", port)).await.unwrap();
    assert!(
        timeout(Duration::from_millis(400), receiver.recv_from(&mut buffer))
            .await
            .is_err(),
        "no answer from outside the subnet"
    );
    assert_eq!(a.node().status()["discovery"]["links"], 0);
    assert_eq!(a.lan_status()["heard"], 0);
    a.stop().await;
}

/// E-145: Wi-Fi can lose every multicast datagram for a while. A returning node greets the
/// neighbours it knew there by unicast, so both list each other at once all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_returning_node_finds_known_neighbours_while_multicast_is_lost() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    b.addr.set_ip("127.0.0.2".parse().unwrap());
    a.start_lan(&[]).await;
    b.start_lan(&[]).await;
    let on_b = Some("127.0.0.2/8");
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    assert!(b.lan(on_b, port).await.ok);
    let both = || listed_ports(&a) == [b.addr.port()] && listed_ports(&b) == [a.addr.port()];
    until("both listed", 5, both).await;
    assert!(b.lan(None, port).await.ok);
    until("B left", 5, || {
        listed_ports(&a).is_empty() && listed_ports(&b).is_empty()
    })
    .await;
    for peer in [&a, &b] {
        let rt = peer.node().state.discovery.as_ref().unwrap();
        rt.lan.lose_multicast(true);
    }
    assert!(b.lan(on_b, port).await.ok);
    until("both listed again without multicast", 2, both).await;
    a.stop().await;
    b.stop().await;
}

/// E-145: one lost announcement after joining must not cost a whole 20-second round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joining_node_repeats_its_announcement_early() {
    let held = announcement_port();
    let port = held.port;
    let socket = group_socket(port);
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    let mut heard = 0;
    let _ = timeout(Duration::from_secs(8), async {
        let mut buffer = [0_u8; 64];
        while heard < 3 {
            socket.recv_from(&mut buffer).await.unwrap();
            heard += 1;
        }
    })
    .await;
    assert_eq!(heard, 3, "announcements at 0, 2 and 5 seconds");
    a.stop().await;
}

/// E-145: a node whose network vanishes without a goodbye returns on the same address with a
/// new port. The other node still lists the old port; both must bind and waiting messages go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_returning_node_on_a_new_port_binds_and_carries_waiting_messages() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        peer.node()
            .state
            .discovery
            .as_ref()
            .unwrap()
            .local_demo_off
            .store(true, Ordering::Relaxed);
    }
    // B's Wi-Fi will vanish without a leaving announcement, as when a phone switches it off.
    b.node()
        .state
        .discovery
        .as_ref()
        .unwrap()
        .lan
        .silence_leaving();
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked before the Wi-Fi goes", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    let old = b.addr;
    b.stop().await;
    // A writes to B while B is away.
    let from_a = Request::Queue {
        reply: None,
        channel: None,
        to: b.id,
        message: "written while B was away".into(),
        ttl_ms: 60_000,
    };
    let reply = a.node().request(from_a).await;
    assert!(reply.ok, "{:?}", reply.error);
    // B returns on the same IP with a new port, and writes back while the network is still off.
    b.addr = crate::test_ports::free_loopback_addr();
    assert_ne!(b.addr, old);
    b.start_lan(&[&a]).await;
    b.node()
        .state
        .discovery
        .as_ref()
        .unwrap()
        .local_demo_off
        .store(true, Ordering::Relaxed);
    let from_b = Request::Queue {
        reply: None,
        channel: None,
        to: a.id,
        message: "written while B was away too".into(),
        ttl_ms: 60_000,
    };
    let reply = b.node().request(from_b).await;
    assert!(reply.ok, "{:?}", reply.error);
    // B comes back onto the Wi-Fi on port2.
    let started = Instant::now();
    assert!(b.lan(Some(LOOPBACK), port).await.ok);
    until(
        "both bind after the return and deliver the waiting messages",
        12,
        || {
            a.lan_links() >= 1
                && b.lan_links() >= 1
                && texts(&b) == vec!["written while B was away".to_string()]
                && texts(&a) == vec!["written while B was away too".to_string()]
        },
    )
    .await;
    eprintln!("E-145: return took {:?}", started.elapsed());
    a.stop().await;
    b.stop().await;
}

/// E-145: the old port swallows connections until the 1.5 s liveness check times out. The newcomer
/// waits for that check; both nodes bind and waiting messages arrive in about three seconds, not
/// thirty.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_returning_node_waits_for_a_slow_check_and_still_binds_within_three_seconds() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        peer.node()
            .state
            .discovery
            .as_ref()
            .unwrap()
            .local_demo_off
            .store(true, Ordering::Relaxed);
    }
    b.node()
        .state
        .discovery
        .as_ref()
        .unwrap()
        .lan
        .silence_leaving();
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked before the Wi-Fi goes", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    let old = b.addr;
    b.stop().await;
    // Any fresh connection to the old port now hangs until its timeout.
    let stalled = stalled_target_at(old.port());
    assert_eq!(stalled.addr.port(), old.port());
    let reply = a
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: b.id,
            message: "written while B was away".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    b.addr = crate::test_ports::free_loopback_addr();
    assert_ne!(b.addr, old);
    b.start_lan(&[&a]).await;
    b.node()
        .state
        .discovery
        .as_ref()
        .unwrap()
        .local_demo_off
        .store(true, Ordering::Relaxed);
    let reply = b
        .node()
        .request(Request::Queue {
            reply: None,
            channel: None,
            to: a.id,
            message: "written while B was away too".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    let started = Instant::now();
    assert!(b.lan(Some(LOOPBACK), port).await.ok);
    until(
        "both bind after the slow check and deliver the waiting messages",
        4,
        || {
            a.lan_links() >= 1
                && b.lan_links() >= 1
                && texts(&b) == vec!["written while B was away".to_string()]
                && texts(&a) == vec!["written while B was away too".to_string()]
        },
    )
    .await;
    let elapsed = started.elapsed();
    eprintln!("E-145 slow check: return took {elapsed:?}");
    assert!(elapsed < Duration::from_secs(4), "return took {elapsed:?}");
    drop(stalled);
    a.stop().await;
    b.stop().await;
}

/// Two quick returns with both old ports dead and fully listed: the third port is listed after
/// the checks without a second announcement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_dead_old_ports_let_the_third_be_listed_without_another_announcement() {
    let held = announcement_port();
    let port = held.port;
    let old = stalled_target();
    let port2 = crate::test_ports::free_loopback_addr().port();
    let port3 = crate::test_ports::free_loopback_addr().port();
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let socket = group_socket(port);
    announce(&socket, port, old.addr.port(), false).await;
    until("first listing", 5, || {
        listed_ports(&a) == vec![old.addr.port()]
    })
    .await;
    // Two quick returns while the check of the first (hanging) port is still running: the third
    // port is the newest pending newcomer, and is listed without another announcement once the
    // checks find the older ports dead.
    announce(&socket, port, port2, false).await;
    announce(&socket, port, port3, false).await;
    until("third listing without a second announcement", 5, || {
        listed_ports(&a) == vec![port3]
    })
    .await;
    assert_eq!(a.node().status()["discovery"]["links"], 1);
    a.stop().await;
}

/// A stranger who announces itself gets a Protected Links handshake from a node, never a plain
/// link, and the greetings that follow carry no ID, key or name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_gets_only_a_protected_link_and_no_identity() {
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("Ann");
    let contact = Identity::generate().unwrap();
    let config_contacts = [contact.public_key()];
    let keys: Vec<PublicKey> = config_contacts.to_vec();
    let config: Config = serde_json::from_value(json!({
        "name": a.name, "identity": a.dir.0.join("identity.json"),
        "control_socket": a.dir.0.join("control.sock"), "listen": a.addr,
        "contacts": keys, "discovery": true, "forward_secrecy": false,
    }))
    .unwrap();
    let events = a.events.clone();
    a.node = Some(
        Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
            .await
            .unwrap(),
    );
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let stranger = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stranger_port = stranger.local_addr().unwrap().port();
    let socket = group_socket(port);
    announce(&socket, port, stranger_port, false).await;
    let (tcp, _) = timeout(Duration::from_secs(5), stranger.accept())
        .await
        .expect("the node dials the stranger")
        .unwrap();
    let mut link = ProtectedStream::accept_responder(
        tcp,
        pathweft_core::link::LinkAuthConfig::anonymous(None),
    )
    .await
    .expect("a Protected Links handshake");
    assert_eq!(link.peer_identity(), None, "the node proves no identity");
    let mut frames = Vec::new();
    while let Ok(Ok(Some(frame))) = timeout(Duration::from_millis(1500), link.recv_data()).await {
        frames.push(frame);
    }
    assert!(!frames.is_empty(), "the node greets the stranger");
    for frame in &frames {
        let NetworkFrame::Discovery(Frame::Hello { .. }) = parse_network_frame(frame).unwrap()
        else {
            panic!("only greetings go to a stranger");
        };
        let text = String::from_utf8_lossy(frame);
        assert!(!text.contains(&id_text(a.id)));
        assert!(!text.contains(&key_text(a.key)));
        assert!(!text.contains(&key_text(contact.public_key())));
        assert!(!text.contains("Ann"));
    }
    assert_eq!(a.node().status()["discovery"]["links"], 1);
    assert_eq!(a.lan_links(), 0, "a listed link never answered");
    // Nothing about the stranger changes who the node's contacts are.
    let contacts = a.node().state.contacts.read().unwrap().len();
    assert_eq!(contacts, 1);
    a.stop().await;
}

/// An unpinned but bound neighbour receives discovery frames without a plaintext identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bound_stranger_receives_anonymous_discovery_frames() {
    use pathweft_core::discovery::Code;
    use sha2::{Digest, Sha256};

    let held = announcement_port();
    let mut a = Peer::new("Local-test-node");
    let contact = Peer::new("Offline-contact");
    a.start_lan(&[&contact]).await;
    assert!(a.lan(Some(LOOPBACK), held.port).await.ok);
    until_lan_on(&a).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let announcements = group_socket(held.port);
    announce(
        &announcements,
        held.port,
        listener.local_addr().unwrap().port(),
        false,
    )
    .await;
    let (tcp, _) = timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut link = ProtectedStream::accept_responder(
        tcp,
        pathweft_core::link::LinkAuthConfig::anonymous(None),
    )
    .await
    .unwrap();
    assert_eq!(link.peer_identity(), None);

    let greeting = timeout(Duration::from_secs(2), link.recv_data())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let NetworkFrame::Discovery(Frame::Hello { link: ours, .. }) =
        parse_network_frame(&greeting).unwrap()
    else {
        panic!("expected a discovery greeting");
    };
    let theirs = Code(*Uuid::new_v4().as_bytes());
    let mut echo = Sha256::new();
    echo.update(b"pathweft/heard/v1");
    echo.update(ours.0);
    echo.update(theirs.0);
    let echo = Code(echo.finalize()[..16].try_into().unwrap());
    let hello = Frame::Hello {
        link: theirs,
        heard: vec![echo],
        powered: true,
    };
    // A valid echo on an accepted connection cannot identify which of
    // two ports on the same address sent it. Only the dialled link is exact.
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    announce(
        &announcements,
        held.port,
        other.local_addr().unwrap().port(),
        false,
    )
    .await;
    until("two targets with the same IP", 5, || {
        a.node().status()["discovery"]["links"] == 2
    })
    .await;
    let state = &a.node().state;
    // Model two ports on one real LAN address, outside the local demo.
    let runtime = state.discovery.as_ref().unwrap();
    let ip = "192.168.1.42".parse().unwrap();
    let set_ip = |ip| {
        for entry in runtime.links.lock().unwrap().iter_mut() {
            if let DiscoveryTarget::Tcp { address, .. } = &mut entry.target {
                address.set_ip(ip);
            }
        }
    };
    set_ip(ip);
    let arrival = DiscoveryTcpArrival::Accepted(ip);
    state
        .dispatch_network_frame_from(&hello.to_bytes().unwrap(), None, Some(arrival))
        .await
        .unwrap();
    assert_eq!(neighbours(&a), 0);
    set_ip("127.0.0.1".parse().unwrap());
    link.send_data(&hello.to_bytes().unwrap()).await.unwrap();
    until("the stranger is bound", 5, || {
        a.lan_links() == 1 && neighbours(&a) == 1
    })
    .await;

    a.node()
        .state
        .discover(Input::Want {
            destination: contact.id,
        })
        .await;
    let received = timeout(Duration::from_secs(4), async {
        let mut received = vec![greeting];
        loop {
            let bytes = link.recv_data().await.unwrap().unwrap();
            let frame = parse_network_frame(&bytes).unwrap();
            assert!(matches!(
                frame,
                NetworkFrame::Discovery(Frame::Hello { .. } | Frame::RouteRequest { .. })
            ));
            received.push(bytes);
            if matches!(frame, NetworkFrame::Discovery(Frame::RouteRequest { .. })) {
                return received;
            }
        }
    })
    .await
    .expect("the bound neighbour receives the search");
    for bytes in received {
        let text = String::from_utf8_lossy(&bytes);
        for peer in [&a, &contact] {
            assert!(!text.contains(&id_text(peer.id)));
            assert!(!text.contains(&key_text(peer.key)));
            assert!(!text.contains(&peer.name));
        }
    }
    assert_eq!(a.node().state.contacts.read().unwrap().len(), 1);
    assert_eq!(a.node().status()["discovery"]["routes"], 0);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lan_neighbours_are_not_added_to_configured_feeds() {
    let held = announcement_port();
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan_with(&[&b], true).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), held.port).await.ok);
    }
    until("a bound LAN neighbour", 10, || a.lan_links() == 1).await;
    assert_eq!(a.node().status()["feeds"]["enabled"], true);
    assert_eq!(a.node().status()["feeds"]["neighbours"], 0);
    // The owner's explicit link command admits the same address to feeds.
    let reply = a
        .node()
        .request(Request::LinkUp {
            address: b.addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        })
        .await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(a.node().status()["feeds"]["neighbours"], 1);
    a.stop().await;
    b.stop().await;
}

/// The protected TCP listener calls the LAN limiter when accepting real non-loopback sockets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tcp_listener_enforces_the_lan_inbound_rate() {
    // Connecting a UDP socket selects a source interface without sending a datagram. The TCP
    // connections below all stay on this machine. A loopback-only host cannot exercise this path.
    let source = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    if source.connect("192.0.2.1:9").is_err() {
        eprintln!("no non-loopback IPv4 route for the LAN inbound test");
        return;
    }
    let ip = source.local_addr().unwrap().ip();
    assert!(!ip.is_loopback());
    let mut a = Peer::new("A");
    let address = SocketAddr::new(ip, a.addr.port());
    a.addr.set_ip(std::net::Ipv4Addr::UNSPECIFIED.into());
    a.start_lan(&[]).await;
    let held = announcement_port();
    assert!(a.lan(Some(LOOPBACK), held.port).await.ok);
    until("the node is announcing", 5, || a.lan_status()["on"] == true).await;
    let tcp = TcpStream::connect(address).await.unwrap();
    let accepted = timeout(
        Duration::from_secs(3),
        ProtectedStream::connect_initiator(
            tcp,
            pathweft_core::link::LinkAuthConfig::anonymous(None),
        ),
    )
    .await
    .expect("first protected connection accepted")
    .unwrap();
    drop(accepted);

    let mut connections = Vec::new();
    for _ in 0..12 {
        connections.push(TcpStream::connect(address).await.unwrap());
    }
    until(
        "the accept loop counts refused inbound TCP connections",
        5,
        || a.lan_status()["inbound_refused"].as_u64().unwrap() > 0,
    )
    .await;
    drop(connections);
    a.stop().await;
}

/// A node hears its own announcements (other nodes on the same machine must), and ignores them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_ignores_its_own_announcements() {
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    let listener = group_socket(port);
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    // The announcement went out on the group that the node is a member of.
    let mut buffer = [0_u8; 64];
    let (length, _) = timeout(Duration::from_secs(5), listener.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    let announcement = Announcement::parse(&buffer[..length]).unwrap();
    assert_eq!(announcement.port, a.addr.port());
    sleep(Duration::from_millis(500)).await;
    let status = a.lan_status();
    assert_eq!(status["announced"], 1, "{status}");
    assert_eq!(status["heard"], 0, "{status}");
    assert_eq!(status["links"], 0, "{status}");
    assert_eq!(status["unreachable"], 0, "{status}");
    assert_eq!(a.node().status()["discovery"]["links"], 0);
    a.stop().await;
}

/// A node caps the listed links from one source IP even if it announces several ports.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_ip_cannot_fill_the_lan_table() {
    let held = announcement_port();
    let port = held.port;
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    assert!(a.lan(Some(LOOPBACK), port).await.ok);
    until_lan_on(&a).await;
    let socket = group_socket(port);
    // Keep the announced ports reserved so the node can dial only this test's listeners.
    let mut listeners = Vec::new();
    for _ in 0..5 {
        listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
    }
    for listener in &listeners {
        announce(&socket, port, listener.local_addr().unwrap().port(), false).await;
    }
    until("two links listed from this address", 5, || {
        a.node().status()["discovery"]["links"] == 2
    })
    .await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(a.node().status()["discovery"]["links"], 2);
    a.stop().await;
}

/// A node that leaves the network, or stops, says so: its neighbours drop their links to it at
/// once instead of a minute later, and find it again when it comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_go_when_a_node_leaves_the_network_or_stops() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    // B's network goes.
    let reply = b.lan(None, port).await;
    assert!(reply.ok);
    assert_eq!(reply.result.unwrap()["on"], false);
    until("B dropped its link", 3, || b.lan_links() == 0).await;
    until("A dropped its link to B", 3, || a.lan_links() == 0).await;
    until("A has no discovery link left", 3, || {
        a.node().status()["discovery"]["links"] == 0
    })
    .await;
    // The status follows the reply a moment later (seen on 24 December 2026: 1 of 240 runs).
    until("B says that it is off", 3, || b.lan_status()["on"] == false).await;
    // B is back, and a message goes again.
    assert!(b.lan(Some(LOOPBACK), port).await.ok);
    for peer in [&a, &b] {
        until("linked again", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    let reply = a.send(&b, "welcome back", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    // B stops: it says so on the way out.
    b.stop().await;
    until("A dropped its link to the stopped B", 3, || {
        a.lan_links() == 0
    })
    .await;
    a.stop().await;
}

/// Connect the private adapter sockets with the same raw byte pipe as the Bluetooth adapters.
async fn bluetooth_pipe(a: &Peer, b: &Peer) -> tokio::task::JoinHandle<()> {
    use tokio::io::AsyncWriteExt;
    let attach = async |peer: &Peer, role| {
        let mut stream = UnixStream::connect(peer.dir.0.join("adapter.sock"))
            .await
            .unwrap();
        let body = serde_json::to_vec(&crate::AdapterAttach {
            adapter: 1,
            role,
            kind: DiscoveryLinkKind::Ble,
            slot: "test-ble".to_owned(),
            expected_peer: None,
            transport: None,
        })
        .unwrap();
        stream.write_u32(body.len() as u32).await.unwrap();
        stream.write_all(&body).await.unwrap();
        stream
    };
    let mut left = attach(a, AdapterRole::Initiator).await;
    let mut right = attach(b, AdapterRole::Responder).await;
    tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut left, &mut right).await;
    })
}

/// The kinds of the links on which `peer` has a neighbour that answers.
fn bound_kinds(peer: &Peer) -> Vec<LinkKind> {
    let rt = peer.node().state.discovery.as_ref().unwrap();
    let engine = rt.engine.lock().unwrap();
    let bound = engine.bound_links(rt.now());
    bound
        .iter()
        .filter_map(|link| engine.link_kind(*link))
        .collect()
}

async fn path_over(peer: &Peer, contact: &Peer) -> Value {
    let view = peer
        .node()
        .request(Request::Network {
            after: None,
            contact: Some(contact.id),
            watching: false,
            start: 0,
        })
        .await
        .result
        .unwrap();
    view["people"][0]["path"]["over"].clone()
}

/// Two phones with a Bluetooth link that come onto the same Wi-Fi send over the Wi-Fi, and over
/// Bluetooth again when the Wi-Fi goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wifi_is_used_before_bluetooth_and_bluetooth_again_without_it() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    let pipe = bluetooth_pipe(&a, &b).await;
    for peer in [&a, &b] {
        until("Bluetooth neighbours", 10, || neighbours(peer) == 1).await;
    }
    let reply = a.send(&b, "over Bluetooth", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(path_over(&a, &b).await, "bluetooth");
    // Both come onto the same Wi-Fi.
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("Wi-Fi links", 10, || peer.lan_links() == 1).await;
    }
    // Both links bind independently and the next search picks Wi-Fi by path cost.
    for peer in [&a, &b] {
        until("bound over both Bluetooth and Wi-Fi", 10, || {
            bound_kinds(peer) == [LinkKind::Ble, LinkKind::Lan]
        })
        .await;
    }
    a.node()
        .state
        .discover(Input::Invalidate { destination: b.id })
        .await;
    let reply = a.send(&b, "over Wi-Fi", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(path_over(&a, &b).await, "lan");
    // The existing Bluetooth binding carries the next message when Wi-Fi goes away.
    for peer in [&a, &b] {
        assert!(peer.lan(None, port).await.ok);
    }
    for peer in [&a, &b] {
        until("no Wi-Fi link", 5, || peer.lan_links() == 0).await;
    }
    for peer in [&a, &b] {
        until("bound over Bluetooth again", 5, || {
            bound_kinds(peer) == [LinkKind::Ble]
        })
        .await;
    }
    let reply = a.send(&b, "Bluetooth again", 8000).await;
    assert!(reply.ok, "{:?}", reply.error);
    assert_eq!(path_over(&a, &b).await, "bluetooth");
    assert_eq!(
        texts(&b),
        vec!["over Bluetooth", "over Wi-Fi", "Bluetooth again"]
    );
    a.stop().await;
    b.stop().await;
    pipe.abort();
}

/// The host names another network in one step (the phone moved to another Wi-Fi): the node
/// leaves the old one and announces on the new one at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_network_is_taken_at_once() {
    let held = (announcement_port(), announcement_port());
    let (first, second) = (held.0.port, held.1.port);
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    assert!(a.lan(Some(LOOPBACK), first).await.ok);
    assert!(b.lan(Some(LOOPBACK), second).await.ok);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(a.lan_links() + b.lan_links(), 0, "two networks");
    assert!(a.lan(Some(LOOPBACK), second).await.ok);
    for peer in [&a, &b] {
        until("linked on the second network", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    assert_eq!(a.lan_status()["port"], second);
    assert_eq!(a.lan_status()["on"], true);
    assert_eq!(a.events_named("lan_on").len(), 2);
    a.stop().await;
    b.stop().await;
}

/// The same setting again changes nothing: the links found so far stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn naming_the_same_network_again_keeps_the_links() {
    let held = announcement_port();
    let port = held.port;
    let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
    a.start_lan(&[&b]).await;
    b.start_lan(&[&a]).await;
    for peer in [&a, &b] {
        assert!(peer.lan(Some(LOOPBACK), port).await.ok);
    }
    for peer in [&a, &b] {
        until("linked", 10, || {
            peer.lan_links() == 1 && neighbours(peer) == 1
        })
        .await;
    }
    let up = a.events_named("lan_link").len();
    for _ in 0..3 {
        assert!(a.lan(Some(LOOPBACK), port).await.ok);
    }
    sleep(Duration::from_millis(300)).await;
    assert_eq!(a.events_named("lan_on").len(), 1);
    assert_eq!(a.events_named("lan_link").len(), up);
    assert_eq!(a.lan_links(), 1);
    a.stop().await;
    b.stop().await;
}

/// Only with discovery, only a local network the node listens on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lan_request_is_refused_without_discovery_or_a_local_network() {
    let held = announcement_port();
    let port = held.port;
    // Discovery off.
    let mut off = Peer::new("off");
    off.start(&[], &[]).await;
    let reply = off.lan(Some(LOOPBACK), port).await;
    assert!(!reply.ok && reply.error.unwrap().contains("discovery is not enabled"));
    off.stop().await;
    // Only private, link-local or loopback networks the node listens on.
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    for (interface, error) in [
        ("8.8.8.8/24", "private"),
        ("100.101.102.103/10", "private"),
        ("192.168.1.20", "prefix"),
        ("192.168.1.20/31", "prefix"),
        ("192.168.1.20/24", "does not listen"),
    ] {
        let reply = a.lan(Some(interface), port).await;
        assert!(!reply.ok, "{interface}");
        let text = reply.error.unwrap();
        assert!(text.contains(error), "{interface}: {text}");
    }
    let reply = a.lan(Some(LOOPBACK), 0).await;
    assert!(!reply.ok && reply.error.unwrap().contains("zero"));
    // Stopping what never started is harmless.
    let reply = a.lan(None, port).await;
    assert!(reply.ok);
    assert_eq!(a.lan_status()["on"], false);
    a.stop().await;
}

#[tokio::test]
async fn closing_the_announced_listener_ends_established_sessions() {
    let mut a = Peer::new("A");
    a.start_lan(&[]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, addr) = listener.accept().await.unwrap();
    let (generation, lifetime) = tokio::sync::watch::channel(());
    let state = a.node().state.clone();
    let permit = state
        .links
        .try_acquire_handshake(LinkClass::InboundTcp)
        .unwrap();
    let handler = tokio::spawn(handle_protected_tcp(
        state,
        server,
        Some(addr.ip()),
        permit,
        Some(lifetime),
    ));
    let mut link = ProtectedStream::connect_initiator(
        client,
        pathweft_core::link::LinkAuthConfig::anonymous(None),
    )
    .await
    .unwrap();
    let hello = Frame::Hello {
        link: pathweft_core::discovery::Code([42; 16]),
        heard: vec![],
        powered: false,
    };
    link.send_data(&hello.to_bytes().unwrap()).await.unwrap();
    timeout(Duration::from_secs(3), handler)
        .await
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::from_millis(50), link.recv_data())
            .await
            .is_err()
    );
    drop(generation);
    assert!(!matches!(
        timeout(Duration::from_secs(2), link.recv_data())
            .await
            .unwrap(),
        Ok(Some(_))
    ));
    a.stop().await;
}
