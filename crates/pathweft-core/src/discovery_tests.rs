use super::*;
use crate::Payload;

struct TestRng(u64);
impl Random for TestRng {
    fn fill(&mut self, buf: &mut [u8]) {
        for b in buf {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *b = (z ^ (z >> 31)) as u8;
        }
    }
}

/// How long a sleeping phone's processor runs for one arriving frame, in the simulation. The
/// budgets of a sleeping neighbour, among them the one for `route_error` answers, refill only then.
const WAKE_MS: u64 = 50;

struct SimNode {
    d: Discovery,
    ident: Identity,
    id: NodeId,
    relay: bool,
    powered: bool,
    seed: u64,
    links: Vec<(LinkId, LinkKind)>,
    delivered: Vec<Envelope>,
    datagrams: Vec<(NodeId, Vec<u8>, u8)>,
    counter_saves: usize,
    save_fails: bool,
    found: Vec<NodeId>,
    failed: Vec<NodeId>,
    invalidated: Vec<NodeId>,
    no_route: Vec<NodeId>,
    /// Links that turned out to lead to one neighbour, and those that the node wants to close.
    same: Vec<Vec<LinkId>>,
    closes: Vec<LinkId>,
    sent: Vec<(LinkId, Frame)>,
}

struct Net {
    nodes: Vec<SimNode>,
    peers: HashMap<(usize, LinkId), (usize, LinkId)>,
    /// The handshakes of the Bluetooth links, and the number of the next one.
    handshakes: HashMap<(usize, LinkId), Handshake>,
    next_handshake: u8,
    cut: HashSet<(usize, usize)>,
    drop_hops_at: HashSet<usize>,
    /// What is on its way, and when it arrives: a frame, or the end of the link.
    queue: VecDeque<(u64, usize, LinkId, Option<Vec<u8>>)>,
    delay_ms: u64,
    /// Directions that carry nothing any more, although nothing says so (F1): what node `.0` sends
    /// on link `.1` is lost, also the end of the link.
    mute: HashSet<(usize, LinkId)>,
    /// Greetings from these directions are lost; everything else arrives.
    lose_greetings: HashSet<(usize, LinkId)>,
    /// Sleeping nodes: no timer runs, and their clock stands still but for the moment in which an
    /// arriving frame is handled.
    asleep: HashSet<usize>,
    /// How long each node's clock has stood still.
    slept: HashMap<usize, u64>,
    /// Stopped processes: their clock goes on, and frames wait for them.
    paused: HashSet<usize>,
    held: Vec<(usize, LinkId, Option<Vec<u8>>)>,
    /// Frames that arrived before this side knew the link. They wait for it, as in a socket.
    early: Vec<(usize, LinkId, Vec<u8>)>,
    now: u64,
}

impl Net {
    fn new(config: &[(bool, bool)]) -> Self {
        let nodes = config
            .iter()
            .enumerate()
            .map(|(i, &(relay, powered))| {
                let ident = Identity::generate().unwrap();
                let seed = 1000 + i as u64;
                SimNode {
                    d: Discovery::new(
                        &ident,
                        [],
                        relay,
                        powered,
                        CounterState::default(),
                        Box::new(TestRng(seed)),
                    )
                    .unwrap(),
                    id: ident.id(),
                    ident,
                    relay,
                    powered,
                    seed,
                    links: Vec::new(),
                    delivered: vec![],
                    datagrams: vec![],
                    counter_saves: 0,
                    save_fails: false,
                    found: vec![],
                    failed: vec![],
                    invalidated: vec![],
                    no_route: vec![],
                    same: vec![],
                    closes: vec![],
                    sent: vec![],
                }
            })
            .collect();
        Self {
            nodes,
            peers: HashMap::new(),
            handshakes: HashMap::new(),
            next_handshake: 100,
            cut: HashSet::new(),
            drop_hops_at: HashSet::new(),
            queue: VecDeque::new(),
            delay_ms: 0,
            mute: HashSet::new(),
            lose_greetings: HashSet::new(),
            asleep: HashSet::new(),
            slept: HashMap::new(),
            paused: HashSet::new(),
            held: Vec::new(),
            early: Vec::new(),
            now: 1_000,
        }
    }
    fn simple(n: usize) -> Self {
        Self::new(&vec![(true, true); n])
    }
    fn pin_one(&mut self, a: usize, b: usize) {
        let pk = self.nodes[b].ident.public_key();
        self.nodes[a].d.add_contact(pk);
    }
    fn pin(&mut self, a: usize, b: usize) {
        self.pin_one(a, b);
        self.pin_one(b, a);
    }
    fn connect(&mut self, a: usize, b: usize, kind: LinkKind) -> (LinkId, LinkId) {
        let la = LinkId(self.nodes[a].links.len() as u32);
        let lb = LinkId(self.nodes[b].links.len() as u32);
        self.nodes[a].links.push((la, kind));
        self.nodes[b].links.push((lb, kind));
        self.peers.insert((a, la), (b, lb));
        self.peers.insert((b, lb), (a, la));
        if matches!(kind, LinkKind::Ble | LinkKind::DirectWifi) {
            let binding = LinkBinding::for_test(self.next_handshake);
            for (end, dialled) in [((a, la), true), ((b, lb), false)] {
                self.handshakes.insert(end, Handshake { binding, dialled });
            }
            self.next_handshake += 1;
        }
        self.link_up(a, la, kind);
        self.link_up(b, lb, kind);
        self.drain();
        (la, lb)
    }
    fn link_up(&mut self, n: usize, link: LinkId, kind: LinkKind) {
        let handshake = self.handshakes.get(&(n, link)).copied();
        let up = Input::LinkUp {
            link,
            kind,
            handshake,
        };
        self.input(n, up);
        let here = |(to, l, _): &mut (usize, LinkId, Vec<u8>)| (*to, *l) == (n, link);
        let early: Vec<_> = self.early.extract_if(.., here).collect();
        for (to, link, bytes) in early.into_iter().rev() {
            self.queue.push_front((self.now, to, link, Some(bytes)));
        }
    }
    /// Carry out what the nodes ask for: close links, at both ends. Returns how many.
    fn close_links(&mut self) -> usize {
        let mut closed = 0;
        for n in 0..self.nodes.len() {
            for link in std::mem::take(&mut self.nodes[n].closes) {
                self.disconnect(n, link);
                closed += 1;
            }
        }
        closed
    }
    /// Node `n` closes a link. It gets nothing from there any more, not even what is on its way.
    /// The other side still gets what came before the end.
    fn disconnect(&mut self, n: usize, link: LinkId) {
        if let Some((peer, peer_link)) = self.peers.remove(&(n, link)) {
            self.queue.retain(|(_, to, l, _)| (*to, *l) != (n, link));
            self.input(n, Input::LinkDown { link });
            if !self.mute.contains(&(n, link)) {
                self.queue
                    .push_back((self.now + self.delay_ms, peer, peer_link, None));
            }
            self.drain();
        }
    }
    fn cut(&mut self, a: usize, b: usize) {
        self.cut.insert((a, b));
        self.cut.insert((b, a));
    }
    fn heal(&mut self, a: usize, b: usize) {
        self.cut.remove(&(a, b));
        self.cut.remove(&(b, a));
    }
    /// The time on node `n`'s clock.
    fn clock(&self, n: usize) -> u64 {
        self.now - self.slept.get(&n).copied().unwrap_or(0)
    }
    fn input(&mut self, n: usize, input: Input) {
        let now = self.clock(n);
        let mut outs = self.nodes[n].d.handle(now, input);
        // As the node does: save the counters before the batch's sends, or drop the sends.
        if outs.iter().any(|o| matches!(o, Output::CountersChanged)) {
            if self.nodes[n].save_fails {
                outs.retain(|o| !matches!(o, Output::Send { .. }));
            } else {
                self.nodes[n].d.counters_saved();
            }
        }
        for out in outs {
            match out {
                Output::Send { link, frame } => {
                    self.nodes[n].sent.push((link, frame.clone()));
                    let hop = matches!(frame, Frame::Hop { .. });
                    if hop && self.drop_hops_at.contains(&n) {
                        continue;
                    }
                    let Some(&(peer, plink)) = self.peers.get(&(n, link)) else {
                        continue;
                    };
                    if self.cut.contains(&(n, peer)) {
                        if hop {
                            self.input(n, Input::ForwardFailed { link, frame });
                        }
                        continue;
                    }
                    let lost = matches!(frame, Frame::Hello { .. })
                        && self.lose_greetings.contains(&(n, link));
                    if lost || self.mute.contains(&(n, link)) {
                        continue;
                    }
                    let bytes = frame.to_bytes().unwrap();
                    self.queue
                        .push_back((self.now + self.delay_ms, peer, plink, Some(bytes)));
                }
                Output::RouteFound { destination } => self.nodes[n].found.push(destination),
                Output::RouteFailed { destination } => self.nodes[n].failed.push(destination),
                Output::RouteInvalidated { destination } => {
                    self.nodes[n].invalidated.push(destination)
                }
                Output::NoRoute { destination } => self.nodes[n].no_route.push(destination),
                Output::SameNeighbour { links } => self.nodes[n].same.push(links),
                Output::CloseLink { link } | Output::CloseSilent { link } => {
                    self.nodes[n].closes.push(link)
                }
                Output::Deliver { envelope } => self.nodes[n].delivered.push(envelope),
                Output::DeliverDatagram {
                    source,
                    bytes,
                    hops_used,
                } => self.nodes[n].datagrams.push((source, bytes, hops_used)),
                Output::CountersChanged => self.nodes[n].counter_saves += 1,
            }
        }
    }
    fn drain(&mut self) {
        while self.queue.front().is_some_and(|(at, ..)| *at <= self.now) {
            let Some((_, n, link, bytes)) = self.queue.pop_front() else {
                return;
            };
            if self.paused.contains(&n) {
                self.held.push((n, link, bytes));
                continue;
            }
            if self.asleep.contains(&n)
                && let Some(slept) = self.slept.get_mut(&n)
            {
                *slept = slept.saturating_sub(WAKE_MS);
            }
            let Some(bytes) = bytes else {
                self.peers.remove(&(n, link));
                self.input(n, Input::LinkDown { link });
                continue;
            };
            if !self.nodes[n].d.links.contains_key(&link) {
                self.early.push((n, link, bytes));
                continue;
            }
            match parse_network_frame(&bytes).unwrap() {
                NetworkFrame::Discovery(frame) => self.input(
                    n,
                    Input::Frame {
                        link: Some(link),
                        frame,
                    },
                ),
                NetworkFrame::Legacy(_) => panic!("unexpected legacy frame"),
            }
        }
    }
    fn advance(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 50;
            for n in &self.asleep {
                *self.slept.entry(*n).or_default() += 50;
            }
            for n in 0..self.nodes.len() {
                if self.asleep.contains(&n) || self.paused.contains(&n) {
                    continue;
                }
                self.input(n, Input::Tick);
            }
            self.drain();
        }
    }
    /// Let time pass and close what the nodes want closed, as the node does.
    fn run(&mut self, ms: u64) -> usize {
        let mut closed = 0;
        for _ in 0..ms / 1_000 {
            self.advance(1_000);
            closed += self.close_links();
        }
        closed
    }
    /// The stopped process runs again and finds what has arrived meanwhile.
    fn resume(&mut self, n: usize) {
        self.paused.remove(&n);
        let now = self.now;
        let held: Vec<_> = self.held.extract_if(.., |(to, ..)| *to == n).collect();
        for (to, link, bytes) in held.into_iter().rev() {
            self.queue.push_front((now, to, link, bytes));
        }
        // A timer may well run before the waiting frames are read.
        self.input(n, Input::Tick);
        self.drain();
    }
    fn links_of(&self, n: usize) -> Vec<LinkId> {
        self.nodes[n].d.links.keys().copied().collect()
    }
    fn neighbours(&self, n: usize) -> usize {
        self.nodes[n].d.neighbour_count(self.clock(n))
    }
    fn want(&mut self, n: usize, dest: usize) {
        let destination = self.nodes[dest].id;
        self.input(n, Input::Want { destination });
        self.drain();
    }
    fn look(&mut self, n: usize, dest: usize) {
        let destination = self.nodes[dest].id;
        self.input(n, Input::Look { destination });
        self.drain();
    }
    fn path(&self, n: usize, dest: usize) -> Path {
        self.nodes[n].d.path(self.nodes[dest].id).unwrap()
    }
    fn send(&mut self, from: usize, to: usize) -> Envelope {
        let env = self.nodes[from]
            .ident
            .seal(
                self.nodes[to].ident.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "hi".into(),
                },
            )
            .unwrap();
        let destination = self.nodes[to].id;
        self.input(
            from,
            Input::SendEnvelope {
                destination,
                envelope: env.clone(),
            },
        );
        self.drain();
        env
    }
    fn discover(&mut self, a: usize, b: usize) {
        self.want(a, b);
        self.advance(1_000);
        assert!(
            self.nodes[a].found.contains(&self.nodes[b].id),
            "route not found"
        );
    }
    fn count_sent(&self, n: usize, pred: impl Fn(&Frame) -> bool) -> usize {
        self.nodes[n].sent.iter().filter(|(_, f)| pred(f)).count()
    }
    fn restart(&mut self, n: usize, counters: CounterState) {
        let node = &mut self.nodes[n];
        node.seed += 100;
        let contacts: Vec<PublicKey> = node.d.by_key.iter().copied().collect();
        node.d = Discovery::new(
            &node.ident,
            contacts,
            node.relay,
            node.powered,
            counters,
            Box::new(TestRng(node.seed)),
        )
        .unwrap();
        for (link, kind) in node.links.clone() {
            self.link_up(n, link, kind);
        }
        self.drain();
    }
}

fn is_request(f: &Frame) -> bool {
    matches!(f, Frame::RouteRequest { .. })
}
fn is_reply(f: &Frame) -> bool {
    matches!(f, Frame::RouteReply { .. })
}

#[test]
fn line_finds_route_and_carries_envelopes_both_ways() {
    let mut net = Net::simple(4);
    for i in 0..3 {
        net.connect(i, i + 1, LinkKind::Lan);
    }
    net.pin(0, 3);
    net.discover(0, 3);
    let env = net.send(0, 3);
    assert_eq!(net.nodes[3].delivered, vec![env.clone()]);
    assert!(
        net.nodes[3]
            .ident
            .open(net.nodes[0].ident.public_key(), &env)
            .is_ok()
    );
    let back = net.send(3, 0);
    assert_eq!(net.nodes[0].delivered, vec![back]);
    // Relays hold one label each and nothing was delivered to them.
    assert_eq!(net.nodes[1].d.label_count(), 1);
    assert!(net.nodes[1].delivered.is_empty() && net.nodes[2].delivered.is_empty());
}

/// E-51: both sides look for each other at the same moment, as they do when a new link comes up.
/// Each then answers the other one before it gets the answer to its own question.
#[test]
fn two_contacts_that_look_for_each_other_at_once_can_both_send() {
    for relays in 0..3 {
        let (a, b) = (0, relays + 1);
        let mut net = Net::simple(b + 1);
        net.pin(a, b);
        for n in a..b {
            net.connect(n, n + 1, LinkKind::Ble);
        }
        let ids = [net.nodes[a].id, net.nodes[b].id];
        for (n, destination) in [(a, ids[1]), (b, ids[0])] {
            net.input(n, Input::Want { destination });
        }
        net.drain();
        net.advance(1_000);
        assert_eq!(net.nodes[a].found, [ids[1]]);
        assert_eq!(net.nodes[b].found, [ids[0]]);
        for round in 1..=3 {
            let to_b = net.send(a, b);
            let to_a = net.send(b, a);
            assert_eq!(net.nodes[b].delivered.len(), round, "{relays} relays");
            assert_eq!(net.nodes[a].delivered.len(), round, "{relays} relays");
            assert_eq!(net.nodes[b].delivered.last(), Some(&to_b));
            assert_eq!(net.nodes[a].delivered.last(), Some(&to_a));
            net.advance(1_000);
        }
        for n in [a, b] {
            assert!(net.nodes[n].invalidated.is_empty());
            assert_eq!(net.count_sent(n, is_request), 1, "no second search");
        }
    }
}

/// E-51: an older version closes the label before the current one. It still gets through to us at
/// once, and one new search gets us through to it.
#[test]
fn one_updated_side_is_enough_to_recover_from_a_crossed_search() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        let destination = ids[1 - n];
        net.input(n, Input::Want { destination });
    }
    net.drain();
    net.advance(1_000);
    let older = &mut net.nodes[1].d;
    for spare in older.spares.values() {
        older.labels.remove(spare).expect("it is still open");
    }
    net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.len(), 1);
    net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.len(), 0);
    assert_eq!(net.nodes[0].invalidated, [ids[1]]);
    net.discover(0, 1);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-51: a contact never holds more than the label in use and the one before it.
#[test]
fn repeated_searches_keep_one_spare_label_per_contact() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    for round in 0..6 {
        let (from, to) = (round % 2, (round + 1) % 2);
        let destination = net.nodes[to].id;
        net.input(from, Input::Invalidate { destination });
        net.discover(from, to);
        for n in [0, 1] {
            assert!(net.nodes[n].d.label_count() <= 2);
        }
        for (from, to) in [(0, 1), (1, 0)] {
            let envelope = net.send(from, to);
            assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
        }
    }
}

/// E-126: invalidating a route keeps its label open as the spare, so a frame the peer
/// still sends on it arrives without a RouteError.
#[test]
fn invalidate_keeps_the_old_label_for_late_frames() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let far = net.nodes[1].id;
    net.discover(0, 1);
    let label = net.nodes[0].d.routes[&far];
    net.input(0, Input::Invalidate { destination: far });
    assert!(!net.nodes[0].d.has_route(far));
    assert!(net.nodes[0].d.labels.contains_key(&label));
    assert_eq!(net.nodes[0].d.spares.get(&far), Some(&label));
    let envelope = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered, [envelope]);
    assert!(
        !net.nodes[0]
            .sent
            .iter()
            .any(|(_, f)| matches!(f, Frame::RouteError { .. })),
        "the late frame did not trigger a RouteError"
    );
    assert!(net.nodes[1].d.has_route(net.nodes[0].id));
}

/// Deliver a RouteError frame from node `n` on `link`, as if its neighbour rejected `label`.
fn route_error_from(net: &mut Net, n: usize, link: LinkId, label: Code) {
    let code = net.nodes[n]
        .d
        .bindings
        .iter()
        .find_map(|(code, binding)| {
            (binding.link == link && binding.expires > net.now).then_some(*code)
        })
        .expect("a binding on the link");
    net.input(
        n,
        Input::Frame {
            link: Some(link),
            frame: Frame::RouteError { link: code, label },
        },
    );
    net.drain();
}

/// E-126: a reply over a slower relay path never replaces a live direct route or holds up the
/// cheaper answer to an explicit look, and traffic from the contact still arrives both ways.
#[test]
fn a_live_direct_route_is_not_downgraded_to_a_relay() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).link, direct_a);
    assert_eq!(net.path(0, 1).hops, (1, 1));
    // The contact has just sent on the direct label, so it is alive.
    let before = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&before));

    net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    // The direct request is lost, so only the more expensive reply through node 2 arrives.
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);

    let path = net.path(0, 1);
    assert_eq!(path.link, direct_a, "the direct link stays in use");
    assert_eq!(path.hops, (1, 1));
    // The contact answered over the new label through C; its next envelope must arrive.
    let after = net.send(1, 0);
    assert_eq!(
        net.nodes[0].delivered.last(),
        Some(&after),
        "the reply label the contact switched to is accepted"
    );
}

/// E-126: a stale cheap LAN route (the contact left 8 minutes ago) is replaced by a BLE answer.
#[test]
fn a_stale_cheap_lan_route_gives_way_to_a_ble_answer() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (lan, _) = net.connect(0, 1, LinkKind::Lan);
    net.advance(1_000);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).link, lan);
    assert_eq!(net.path(0, 1).hops, (1, 1));
    let now = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&now));

    let (ble, _) = net.connect(0, 1, LinkKind::Ble);
    net.advance(1_000);
    // Eight minutes without a sign of the contact on the LAN.
    net.advance(8 * 60 * 1_000);
    net.mute.insert((0, lan));
    net.look(0, 1);
    net.advance(1_000);

    let path = net.path(0, 1);
    assert_eq!(path.link, ble, "the stale cheap route gives way to BLE");
    assert_eq!(path.hops, (1, 1));
    let reply = net.send(1, 0);
    assert_eq!(
        net.nodes[0].delivered.last(),
        Some(&reply),
        "traffic works over the new BLE label"
    );
}

/// Finding 3: with crossed labels, Invalidate keeps the label the contact actually sends on.
#[test]
fn invalidate_keeps_the_spare_the_contact_sends_on() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        let destination = ids[1 - n];
        net.input(n, Input::Want { destination });
    }
    net.drain();
    net.advance(1_000);
    let destination = ids[1];
    let route = net.nodes[0].d.routes[&destination];
    let spare = net.nodes[0].d.spares[&destination];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], spare);

    let first = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&first));
    net.input(0, Input::Invalidate { destination });
    assert!(!net.nodes[0].d.has_route(destination));
    assert!(
        net.nodes[0].d.labels.contains_key(&spare),
        "the label the contact sends on stays open"
    );
    assert!(
        !net.nodes[0].d.labels.contains_key(&route),
        "the retired route label is gone"
    );
    let late = net.send(1, 0);
    assert_eq!(
        net.nodes[0].delivered.last(),
        Some(&late),
        "a late frame on the kept spare arrives"
    );
}

/// Finding 1/3: crossed labels plus a Look lose nothing in either direction.
#[test]
fn crossed_labels_and_a_look_lose_nothing() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        let destination = ids[1 - n];
        net.input(n, Input::Want { destination });
    }
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.look(0, 1);
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(
            net.nodes[to].delivered.last(),
            Some(&envelope),
            "from {from} to {to} after Look"
        );
    }
}

/// Finding 4: a discarded direct label is not brought back by RouteError after failing over.
#[test]
fn drop_label_does_not_bring_back_a_dead_invalidated_spare() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let destination = net.nodes[1].id;
    let heard = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&heard));
    let (via_a, _) = net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    net.input(0, Input::Invalidate { destination });
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    let path = net.path(0, 1);
    assert_eq!(path.link, via_a);
    assert_eq!(path.hops, (2, 2));
    let relay_label = net.nodes[0].d.routes[&destination];

    route_error_from(&mut net, 0, via_a, relay_label);
    assert!(
        !net.nodes[0].d.has_route(destination),
        "the dead direct spare is not restored"
    );
    for _ in 0..5 {
        route_error_from(&mut net, 0, via_a, relay_label);
        assert!(
            !net.nodes[0].d.has_route(destination),
            "repeated RouteErrors do not resurrect a route"
        );
    }
}

/// Finding 4: a spare the contact was actually heard on may still be restored on RouteError.
#[test]
fn drop_label_restores_a_spare_heard_from_the_contact() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let destination = net.nodes[1].id;
    let old = net.nodes[0].d.routes[&destination];
    let to_b = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&to_b));
    let to_a = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&to_a));

    net.look(0, 1);
    net.advance(1_000);
    let new = net.nodes[0].d.routes[&destination];
    assert_ne!(new, old);
    route_error_from(&mut net, 0, direct_a, new);
    assert_eq!(
        net.nodes[0].d.routes.get(&destination),
        Some(&old),
        "the heard spare becomes the route again"
    );
    let envelope = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&envelope));
}

/// E-126: a relay route is installed when there is no route yet, and replaced once the direct
/// path answers more cheaply.
#[test]
fn a_relay_route_gives_way_to_a_faster_direct_one() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    let (via_a, _) = net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));

    net.mute.remove(&(0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    assert_eq!(net.path(0, 1).link, direct_a);
    assert_eq!(net.path(0, 1).hops, (1, 1));
    let envelope = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&envelope));
}

/// N1: both sides Look at once with heard labels; both answers stay usable.
#[test]
fn simultaneous_looks_keep_both_answers_and_late_traffic() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.discover(0, 1);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.input(
        0,
        Input::Look {
            destination: ids[1],
        },
    );
    net.input(
        1,
        Input::Look {
            destination: ids[0],
        },
    );
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(
            net.nodes[to].delivered.last(),
            Some(&envelope),
            "from {from} to {to} after both Look"
        );
    }
}

/// N1 variant: both sides Invalidate while late frames on X arrive, then both search at once.
#[test]
fn simultaneous_invalidates_with_late_frames_on_x_lose_nothing() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.discover(0, 1);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    let late01 = net.nodes[0]
        .ident
        .seal(
            net.nodes[1].ident.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "late-01".into(),
            },
        )
        .unwrap();
    let late10 = net.nodes[1]
        .ident
        .seal(
            net.nodes[0].ident.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "late-10".into(),
            },
        )
        .unwrap();
    net.input(
        0,
        Input::SendEnvelope {
            destination: ids[1],
            envelope: late01.clone(),
        },
    );
    net.input(
        1,
        Input::SendEnvelope {
            destination: ids[0],
            envelope: late10.clone(),
        },
    );
    net.input(
        0,
        Input::Invalidate {
            destination: ids[1],
        },
    );
    net.input(
        1,
        Input::Invalidate {
            destination: ids[0],
        },
    );
    net.drain();
    assert_eq!(net.nodes[1].delivered.last(), Some(&late01));
    assert_eq!(net.nodes[0].delivered.last(), Some(&late10));

    net.input(
        0,
        Input::Want {
            destination: ids[1],
        },
    );
    net.input(
        1,
        Input::Want {
            destination: ids[0],
        },
    );
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(
            net.nodes[to].delivered.last(),
            Some(&envelope),
            "from {from} to {to} after both Invalidate and search"
        );
    }
}

/// N2: Invalidate compares heard times before clearing the retired label, keeping the latest.
#[test]
fn invalidate_keeps_the_latest_heard_spare() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.discover(0, 1);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.look(0, 1);
    net.advance(1_000);
    let destination = ids[1];
    let older = net.nodes[0].d.spares[&destination];
    let current = net.nodes[0].d.routes[&destination];
    assert_ne!(current, older);
    let fresh = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&fresh));

    net.input(0, Input::Invalidate { destination });
    assert!(
        net.nodes[0].d.labels.contains_key(&current),
        "the latest heard label stays open"
    );
    let late = net.send(1, 0);
    assert_eq!(
        net.nodes[0].delivered.last(),
        Some(&late),
        "a send from B on the latest label arrives"
    );
}

/// N4: a spare heard minutes ago is not revived as the route after a RouteError.
#[test]
fn drop_label_does_not_revive_a_stale_heard_spare() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let destination = net.nodes[1].id;
    let heard = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&heard));
    net.look(0, 1);
    net.advance(1_000);
    let current = net.nodes[0].d.routes[&destination];
    // Heard on the current route, so the crossed-state swap must not touch it.
    let fresh = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&fresh));
    net.advance(11_000);
    route_error_from(&mut net, 0, direct_a, current);
    assert!(
        !net.nodes[0].d.has_route(destination),
        "a stale spare is not revived by RouteError"
    );
}

/// Every label a node sends on must be open on the other side of that contact.
fn assert_sending_labels_open(net: &Net, ids: &[NodeId; 2]) {
    for (from, to) in [(0, 1), (1, 0)] {
        let label = net.nodes[from]
            .d
            .routes
            .get(&ids[to])
            .unwrap_or_else(|| panic!("node {from} has no route to {to}"));
        assert!(
            net.nodes[to].d.labels.contains_key(label),
            "node {from} sends on a label closed by {to}"
        );
    }
}

/// E-127: a crossed pair (each sends on a label the other only has as spare) straightens into
/// one shared label within 10 s, for both node-id orders; traffic keeps working.
#[test]
fn crossed_pair_straightens_within_ten_seconds_both_id_orders() {
    let (mut saw_smaller_0, mut saw_smaller_1) = (false, false);
    for _ in 0..64 {
        let mut net = Net::simple(2);
        net.pin(0, 1);
        net.connect(0, 1, LinkKind::Ble);
        let ids = [net.nodes[0].id, net.nodes[1].id];
        for n in [0, 1] {
            net.input(
                n,
                Input::Want {
                    destination: ids[1 - n],
                },
            );
        }
        net.drain();
        net.advance(1_000);
        assert_ne!(
            net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
            "setup must be crossed"
        );
        for (from, to) in [(0, 1), (1, 0)] {
            let envelope = net.send(from, to);
            assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
        }
        // The smaller id swaps after 2 s; traffic after that is on the shared label.
        net.advance(3_000);
        for (from, to) in [(0, 1), (1, 0)] {
            let envelope = net.send(from, to);
            assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
        }
        assert_eq!(
            net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
            "both phones share one label after the swap"
        );
        assert_eq!(
            net.nodes[0].d.spares[&ids[1]],
            net.nodes[1].d.spares[&ids[0]]
        );
        assert_sending_labels_open(&net, &ids);
        if ids[0] < ids[1] {
            saw_smaller_0 = true;
        } else {
            saw_smaller_1 = true;
        }
        if saw_smaller_0 && saw_smaller_1 {
            break;
        }
    }
    assert!(
        saw_smaller_0 && saw_smaller_1,
        "both node-id orders must be exercised"
    );
}

/// E-127: once the smaller side straightens a crossed pair, the larger side must not cross it
/// back after its 10 s wait when no traffic arrived in between.
#[test]
fn crossed_pair_that_straightened_stays_shared_when_quiet() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    assert_ne!(
        net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
        "setup must be crossed"
    );
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.advance(3_000);
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
        "smaller side straightens after 2 s"
    );
    net.advance(8_000);
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
        "quiet pair stays shared after the larger side's 10 s wait"
    );
    assert_sending_labels_open(&net, &ids);
}

/// E-127: a crossed route label that was heard once and then went quiet still straightens.
#[test]
fn crossed_pair_straightens_after_a_stale_heard_route() {
    let (mut saw_smaller, mut saw_larger) = (false, false);
    for _ in 0..64 {
        let mut net = Net::simple(2);
        net.pin(0, 1);
        net.connect(0, 1, LinkKind::Ble);
        let ids = [net.nodes[0].id, net.nodes[1].id];
        for n in [0, 1] {
            net.input(
                n,
                Input::Want {
                    destination: ids[1 - n],
                },
            );
        }
        net.drain();
        net.advance(1_000);
        let smaller = if ids[0] < ids[1] { 0 } else { 1 };
        let larger = 1 - smaller;
        let route = net.nodes[smaller].d.routes[&ids[larger]];
        net.nodes[smaller]
            .d
            .labels
            .get_mut(&route)
            .unwrap()
            .heard_at = Some(net.now);
        // The route goes quiet while the spare is heard only later, from the contact.
        net.advance(11_000);
        let envelope = net.send(larger, smaller);
        assert_eq!(net.nodes[smaller].delivered.last(), Some(&envelope));
        net.advance(100);
        assert_eq!(
            net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
            "a route heard once long ago still straightens"
        );
        assert_sending_labels_open(&net, &ids);
        if smaller == 0 {
            saw_smaller = true;
        } else {
            saw_larger = true;
        }
        if saw_smaller && saw_larger {
            break;
        }
    }
    assert!(
        saw_smaller && saw_larger,
        "both node-id orders must be exercised"
    );
}

/// E-127: the responder to a relay Look on a live shared direct route keeps its route and
/// stores the new answer as spare; both continue direct.
#[test]
fn shared_relay_look_keeps_reply_as_target_route() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], direct_label);
    let a_to_b = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&a_to_b));
    let b_to_a = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&b_to_a));

    net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);

    assert_eq!(
        net.nodes[1].d.routes[&ids[0]], direct_label,
        "responder keeps the live shared route"
    );
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]], direct_label,
        "requester keeps the live shared route"
    );
    assert_sending_labels_open(&net, &ids);
    net.mute.remove(&(0, direct_a));
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-127 leftover: a Look answered over a relay because the direct request missed TARGET_WAIT
/// must not move a live direct link onto the detour. The requester's direct route label has not
/// yet been heard back from the contact (slow link, first receipt not arrived), while the link
/// itself carries traffic and the contact has heard this side. The guard must count frames
/// heard on the link, not refuse because this one label has no heard time yet.
#[test]
fn relay_look_answer_keeps_a_live_direct_link() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], direct_label);
    let to_b = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&to_b));
    let to_a = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&to_a));
    // The contact has just heard this side on the direct label; this side's own direct label
    // has never been heard back yet (the slow BLE link's first receipt is still coming).
    for n in [0, 1] {
        net.nodes[n].d.labels.get_mut(&direct_label).unwrap().cost = (4, 4);
    }
    net.nodes[0]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.nodes[1]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = Some(net.now);

    let (via_a, _) = net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);

    // The direct Look request arrives after TARGET_WAIT (dropped here), so the relay answer
    // is the one the contact answers. The direct link stays bound and alive the whole time.
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));

    // This side's next text goes on the answer it installed (the relay label), which makes
    // the contact follow it onto the detour too. The live direct link stays in use.
    let forward = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&forward));
    let back = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&back));
    assert_eq!(
        net.path(0, 1).link,
        direct_a,
        "live direct link must stay in use"
    );
    assert_eq!(net.path(0, 1).hops, (1, 1));
    net.advance(20_000);
    assert_eq!(
        net.path(0, 1).link,
        direct_a,
        "no timer moves the direct link onto {via_a:?}"
    );
}

/// A direct BLE link with both sides heard, a relay path beside it, and the direct cost known.
fn direct_link_with_relay() -> (Net, LinkId, LinkId, [NodeId; 2]) {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], direct_label);
    for n in [0, 1] {
        net.nodes[n].d.labels.get_mut(&direct_label).unwrap().cost = (4, 4);
    }
    let to_b = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&to_b));
    let to_a = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&to_a));
    let (via_a, _) = net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    (net, direct_a, via_a, ids)
}

/// E-127 leftover: a never-heard direct label on a silent link is dead; the relay answer wins.
#[test]
fn relay_answer_wins_when_direct_link_is_silent() {
    let (mut net, direct_a, via_a, ids) = direct_link_with_relay();
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    net.nodes[0]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.nodes[1]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = Some(net.now);
    net.nodes[0].d.links.get_mut(&direct_a).unwrap().heard_at = 0;
    net.advance(10_000);
    assert!(
        net.now - net.nodes[0].d.links[&direct_a].heard_at >= 10_000,
        "the direct link is silent"
    );
    let direct_b = net.peers[&(0, direct_a)].1;
    net.mute.insert((0, direct_a));
    net.mute.insert((1, direct_b));
    net.look(0, 1);
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    net.mute.remove(&(1, direct_b));
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));
}

/// E-127 leftover: a direct label never heard for 60 s is dead even if its link still greets.
#[test]
fn relay_answer_wins_when_direct_label_never_heard_for_a_minute() {
    let (mut net, direct_a, via_a, ids) = direct_link_with_relay();
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    net.nodes[0]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.nodes[1]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.advance(60_000);
    assert!(
        net.now - net.nodes[0].d.labels[&direct_label].installed_at >= 60_000,
        "label must be at least 60 s old"
    );
    assert!(
        net.now - net.nodes[0].d.links[&direct_a].heard_at < 10_000,
        "the direct link is still alive"
    );
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));
}

/// E-127 leftover: a spare heard since the direct label was installed makes the relay answer win.
#[test]
fn relay_answer_wins_when_spare_was_heard_later() {
    let (mut net, direct_a, via_a, ids) = direct_link_with_relay();
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    net.nodes[0]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.nodes[1]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = Some(net.now);
    let spare = Code([0xAB; 16]);
    let mut spare_entry = LabelEntry::new(
        Role::Endpoint {
            link: via_a,
            peer: ids[1],
            dir: Direction::TowardTarget,
        },
        net.now,
    );
    spare_entry.cost = (8, 8);
    spare_entry.heard_at = Some(net.now);
    net.nodes[0].d.spares.insert(ids[1], spare);
    net.nodes[0].d.labels.insert(spare, spare_entry);
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));
}

/// E-127 leftover: both phones discovering and looking at the same moment end on the direct link.
#[test]
fn both_phones_discovering_and_looking_together_end_on_direct() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, direct_b) = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    for n in [0, 1] {
        let label = net.nodes[n].d.routes[&ids[1 - n]];
        net.nodes[n].d.labels.get_mut(&label).unwrap().cost = (4, 4);
    }
    net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    net.mute.insert((0, direct_a));
    net.mute.insert((1, direct_b));
    net.input(
        0,
        Input::Look {
            destination: ids[1],
        },
    );
    net.input(
        1,
        Input::Look {
            destination: ids[0],
        },
    );
    net.drain();
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    net.mute.remove(&(1, direct_b));
    assert_eq!(net.path(0, 1).link, direct_a);
    assert_eq!(net.path(1, 0).link, direct_b);
    assert_eq!(net.path(0, 1).hops, (1, 1));
    assert_eq!(net.path(1, 0).hops, (1, 1));
    assert_sending_labels_open(&net, &ids);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-127 leftover: both phones looking at the same moment stay on one shared direct route.
#[test]
fn both_phones_looking_at_once_end_on_the_same_direct_route() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, direct_b) = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.discover(0, 1);
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], direct_label);
    for n in [0, 1] {
        let entry = net.nodes[n].d.labels.get_mut(&direct_label).unwrap();
        entry.cost = (4, 4);
        entry.heard_at = None;
    }
    net.connect(0, 2, LinkKind::Ble);
    net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    net.mute.insert((0, direct_a));
    net.mute.insert((1, direct_b));
    net.input(
        0,
        Input::Look {
            destination: ids[1],
        },
    );
    net.input(
        1,
        Input::Look {
            destination: ids[0],
        },
    );
    net.drain();
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    net.mute.remove(&(1, direct_b));
    assert_eq!(net.path(0, 1).link, direct_a);
    assert_eq!(net.path(1, 0).link, direct_b);
    assert_eq!(net.path(0, 1).hops, (1, 1));
    assert_eq!(net.path(1, 0).hops, (1, 1));
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]],
        net.nodes[1].d.routes[&ids[0]]
    );
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-127 leftover: if the kept direct link breaks at once, the relay route takes over quickly.
#[test]
fn kept_direct_link_breaking_falls_back_to_relay_without_losing_text() {
    let (mut net, direct_a, via_a, ids) = direct_link_with_relay();
    let direct_label = net.nodes[0].d.routes[&ids[1]];
    net.nodes[0]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = None;
    net.nodes[1]
        .d
        .labels
        .get_mut(&direct_label)
        .unwrap()
        .heard_at = Some(net.now);
    net.mute.insert((0, direct_a));
    net.look(0, 1);
    net.advance(1_000);
    net.mute.remove(&(0, direct_a));
    assert_eq!(net.path(0, 1).link, direct_a, "direct route was kept");
    net.disconnect(0, direct_a);
    net.look(0, 1);
    net.advance(1_000);
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));
    let forward = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&forward));
    let back = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&back));
}

/// E-127 (3): a spare refused after a RouteError must not stay open.
#[test]
fn drop_label_refused_spare_closes_its_label() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let destination = net.nodes[1].id;
    let old = net.nodes[0].d.routes[&destination];
    let to_a = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&to_a));
    net.look(0, 1);
    net.advance(1_000);
    let current = net.nodes[0].d.routes[&destination];
    assert_ne!(current, old);
    // Let the old label's heard time go stale, then RouteError on the current route.
    net.advance(11_000);
    route_error_from(&mut net, 0, direct_a, current);
    assert!(!net.nodes[0].d.has_route(destination));
    assert!(
        !net.nodes[0].d.labels.contains_key(&old),
        "the refused spare label must be closed"
    );
}

/// E-127: a Look in the first 2 s of a crossed pair still loses nothing in either direction.
#[test]
fn look_in_first_two_seconds_of_crossed_pair_loses_nothing() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.advance(500);
    net.look(0, 1);
    net.advance(1_000);
    assert_sending_labels_open(&net, &ids);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-127: with an old peer (0.3.27 or 0.3.26 rule flags) the new phone straightens the crossed
/// pair within 10 s, whichever side has the smaller id.
#[test]
fn crossed_pair_straightens_with_old_peer_both_id_orders() {
    for legacy in [27_u8, 26_u8] {
        let (mut saw_smaller, mut saw_larger) = (false, false);
        for _ in 0..64 {
            let mut net = Net::simple(2);
            net.pin(0, 1);
            net.connect(0, 1, LinkKind::Ble);
            let ids = [net.nodes[0].id, net.nodes[1].id];
            let new_node = if (saw_smaller && !saw_larger) || (!saw_smaller && saw_larger && false)
            {
                1
            } else {
                0
            };
            let old_node = 1 - new_node;
            net.nodes[old_node].d.legacy = legacy;
            for n in [0, 1] {
                net.input(
                    n,
                    Input::Want {
                        destination: ids[1 - n],
                    },
                );
            }
            net.drain();
            net.advance(1_000);
            for (from, to) in [(0, 1), (1, 0)] {
                let envelope = net.send(from, to);
                assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
            }
            // Keep the pair active while the larger side waits out its 10 s.
            net.advance(8_000);
            for (from, to) in [(0, 1), (1, 0)] {
                let envelope = net.send(from, to);
                assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
            }
            net.advance(2_000);
            assert_eq!(
                net.nodes[0].d.routes[&ids[1]], net.nodes[1].d.routes[&ids[0]],
                "new phone straightened with old {legacy}"
            );
            assert_sending_labels_open(&net, &ids);
            for (from, to) in [(0, 1), (1, 0)] {
                let envelope = net.send(from, to);
                assert_eq!(
                    net.nodes[to].delivered.last(),
                    Some(&envelope),
                    "traffic after straighten old {legacy}"
                );
            }
            if ids[new_node] < ids[old_node] {
                saw_smaller = true;
            } else {
                saw_larger = true;
            }
            if saw_smaller && saw_larger {
                break;
            }
        }
        assert!(
            saw_smaller && saw_larger,
            "old {legacy}: both id orders must be exercised"
        );
    }
}

/// E-127 table check: for every N/27/26 pair, shared and crossed, after every Look and send a
/// side never sends on a label the other side has closed.
#[test]
fn mixed_version_look_table_labels_stay_open() {
    for a_legacy in [0_u8, 27, 26] {
        for b_legacy in [0_u8, 27, 26] {
            for crossed in [false, true] {
                let mut net = Net::simple(3);
                net.nodes[0].d.legacy = a_legacy;
                net.nodes[1].d.legacy = b_legacy;
                net.pin(0, 1);
                let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
                let ids = [net.nodes[0].id, net.nodes[1].id];
                if crossed {
                    for n in [0, 1] {
                        net.input(
                            n,
                            Input::Want {
                                destination: ids[1 - n],
                            },
                        );
                    }
                    net.drain();
                    net.advance(1_000);
                } else {
                    net.discover(0, 1);
                }
                for (from, to) in [(0, 1), (1, 0)] {
                    let envelope = net.send(from, to);
                    assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
                    assert_sending_labels_open(&net, &ids);
                }
                net.connect(0, 2, LinkKind::Ble);
                net.connect(2, 1, LinkKind::Ble);
                net.advance(1_000);
                assert_sending_labels_open(&net, &ids);
                net.mute.insert((0, direct_a));
                net.look(0, 1);
                net.advance(1_000);
                assert_sending_labels_open(&net, &ids);
                net.mute.remove(&(0, direct_a));
                for (from, to) in [(0, 1), (1, 0)] {
                    let envelope = net.send(from, to);
                    assert_eq!(
                        net.nodes[to].delivered.last(),
                        Some(&envelope),
                        "after Look A{a_legacy} B{b_legacy} crossed={crossed} from {from} to {to}"
                    );
                    assert_sending_labels_open(&net, &ids);
                }
                for (from, to) in [(0, 1), (1, 0)] {
                    let envelope = net.send(from, to);
                    assert_eq!(
                        net.nodes[to].delivered.last(),
                        Some(&envelope),
                        "after direct restore A{a_legacy} B{b_legacy} crossed={crossed} from {from} to {to}"
                    );
                    assert_sending_labels_open(&net, &ids);
                }
            }
        }
    }
}

/// E-127: swap waits while a search or pending answer for that contact is running.
#[test]
fn crossed_swap_waits_for_running_search() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    let before = (
        net.nodes[0].d.routes[&ids[1]],
        net.nodes[1].d.routes[&ids[0]],
    );
    net.mute.insert((0, direct_a));
    net.mute.insert((1, direct_a));
    net.look(0, 1);
    net.advance(2_000);
    assert!(
        net.nodes[0].d.is_searching(ids[1]),
        "the search must still be running"
    );
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]], before.0,
        "the searching node does not swap while its search runs"
    );
}

/// E-127: a link that closes during the first 2 s leaves no route and no swap.
#[test]
fn link_gone_during_crossed_wait_makes_no_route() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    net.advance(500);
    net.disconnect(0, direct_a);
    net.advance(3_000);
    assert!(!net.nodes[0].d.has_route(ids[1]));
    assert!(!net.nodes[1].d.has_route(ids[0]));
}

/// E-127: the crossed swap only uses a spare on the same link as the route.
#[test]
fn crossed_swap_requires_spare_on_the_same_link() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let _ = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    for n in [0, 1] {
        net.input(
            n,
            Input::Want {
                destination: ids[1 - n],
            },
        );
    }
    net.drain();
    net.advance(1_000);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
    let spare = net.nodes[0].d.spares[&ids[1]];
    let entry = net.nodes[0].d.labels.get_mut(&spare).unwrap();
    if let Role::Endpoint { link, .. } = &mut entry.role {
        *link = LinkId(999);
    }
    let before = net.nodes[0].d.routes[&ids[1]];
    net.advance(3_000);
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]], before,
        "a spare on another link must not be swapped in"
    );
}

/// E-127 (4): when make_room drops the old answer, on_reply must not enter it as a spare.
#[test]
fn on_reply_does_not_keep_a_make_room_dropped_old_answer() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (link, _) = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    // Only node 1 looks first, so node 0's route is its own answer (TowardRequester, unheard).
    net.discover(1, 0);
    let old = net.nodes[0].d.routes[&ids[1]];
    assert!(net.nodes[0].d.labels[&old].heard_at.is_none());
    // Fill node 0's local table; make_room can only give way with the old answer label.
    let d = &mut net.nodes[0].d;
    let mut n = 0_u128;
    while d.labels.len() - 1 < MAX_LABELS_PER_NEIGHBOUR - 1 {
        let role = Role::Relay {
            toward_requester: LinkId(99),
            toward_target: link,
        };
        let code = Code((n + 1).to_be_bytes());
        n += 1;
        if d.labels.contains_key(&code) {
            continue;
        }
        d.labels.insert(code, LabelEntry::new(role, net.now));
    }
    net.look(0, 1);
    net.advance(1_000);
    let spare = net.nodes[0].d.spares.get(&ids[1]).copied();
    assert!(
        spare.is_none_or(|s| net.nodes[0].d.labels.contains_key(&s)),
        "spare must stay open or not be kept: {spare:?}"
    );
}

/// E-127: a route change during a Look must not close a label the contact still sends on.
/// The old route label was heard from the contact a moment ago; a newer, never-heard spare
/// must not cause it to be closed and answered with RouteError.
#[test]
fn look_route_change_keeps_a_recently_heard_old_route_label_open() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let _ = net.connect(0, 1, LinkKind::Ble);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.discover(0, 1);
    let old = net.nodes[0].d.routes[&ids[1]];
    assert_eq!(net.nodes[1].d.routes[&ids[0]], old, "shared direct route");
    let envelope = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&envelope));
    assert!(net.nodes[1].d.labels[&old].heard_at.is_some());
    // A newer old spare (never heard since install), then a new answer replaces node 1's route.
    net.advance(100);
    let spare = Code([0x5a; 16]);
    let (link, peer, dir) = match &net.nodes[1].d.labels[&old].role {
        Role::Endpoint { link, peer, dir } => (*link, *peer, *dir),
        _ => panic!("endpoint role"),
    };
    let mut spare_entry = LabelEntry::new(Role::Endpoint { link, peer, dir }, net.now);
    spare_entry.heard_at = None;
    net.nodes[1].d.labels.insert(spare, spare_entry);
    net.nodes[1].d.spares.insert(ids[0], spare);
    let new_label = Code([0x77; 16]);
    net.nodes[1].d.install_path(
        net.now,
        ids[0],
        new_label,
        Role::Endpoint { link, peer, dir },
        (1, 1),
    );
    assert!(
        net.nodes[1].d.labels.contains_key(&old),
        "a recently heard route label stays open for the contact's traffic"
    );
    // Node 0 still sends on the old label until it learns the new one.
    let envelope = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&envelope));
}

fn behind_one_neighbour(contacts: std::ops::Range<usize>) -> Net {
    // Nodes 2 to 5 share the contacts out because a node greets at most 16 neighbours.
    let mut net = Net::simple(contacts.end);
    net.connect(0, 1, LinkKind::Ble);
    for relay in 2..6 {
        net.connect(1, relay, LinkKind::Ble);
    }
    for contact in contacts.clone() {
        net.pin(0, contact);
        net.connect(2 + contact % 4, contact, LinkKind::Ble);
    }
    net.advance(HELLO_INTERVAL_MS);
    net
}

#[test]
fn a_new_contact_gets_the_oldest_unused_path_even_after_an_older_path_carried_a_message() {
    let contacts = 6..6 + MAX_LABELS_PER_NEIGHBOUR + 1;
    let mut net = behind_one_neighbour(contacts.clone());
    for contact in contacts.clone() {
        net.discover(0, contact);
        if contact == 6 {
            let message = net.send(0, contact);
            assert_eq!(net.nodes[contact].delivered.last(), Some(&message));
        }
    }
    assert_eq!(net.nodes[0].invalidated, [net.nodes[7].id]);
    for contact in contacts {
        assert_eq!(
            net.nodes[0].d.has_route(net.nodes[contact].id),
            contact != 7
        );
    }
    assert_eq!(net.nodes[0].d.label_count(), MAX_LABELS_PER_NEIGHBOUR);
}

#[test]
fn a_full_neighbour_keeps_both_crossed_labels_and_transit_labels() {
    let mut net = Net::simple(3);
    let other = net.nodes[2].id;
    net.pin(0, 1);
    let (link, _) = net.connect(0, 1, LinkKind::Ble);
    for n in [0, 1] {
        let destination = net.nodes[1 - n].id;
        net.input(n, Input::Want { destination });
    }
    net.drain();
    net.advance(1_000);
    let d = &mut net.nodes[0].d;
    assert_eq!(d.label_count(), 2);
    for n in 2..MAX_LABELS_PER_NEIGHBOUR {
        let role = Role::Relay {
            toward_requester: LinkId(99),
            toward_target: link,
        };
        d.labels.insert(
            Code((n as u128).to_be_bytes()),
            LabelEntry::new(role, net.now),
        );
    }
    assert!(!d.make_room(link, None, &mut Vec::new()));
    assert!(!d.make_room(link, Some(other), &mut Vec::new()));
    for (from, to) in [(1, 0), (0, 1)] {
        let message = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&message));
    }
}

/// E-51: spare labels do not use up the labels a neighbour may have.
#[test]
fn spare_labels_give_way_to_new_paths_through_the_same_neighbour() {
    let routes = MAX_LABELS_PER_NEIGHBOUR - 1;
    let contacts = 6..6 + routes;
    let mut net = behind_one_neighbour(contacts.clone());
    // First node 0 looks for everybody, then everybody looks for node 0.
    for contact in contacts.clone() {
        net.discover(0, contact);
    }
    assert_eq!(net.nodes[0].d.label_count(), routes);
    for contact in contacts.clone() {
        let destination = net.nodes[0].id;
        net.input(contact, Input::Invalidate { destination });
        net.discover(contact, 0);
        assert!(net.nodes[0].d.label_count() <= MAX_LABELS_PER_NEIGHBOUR);
    }
    assert_eq!(net.nodes[0].d.route_count(), routes);
    for contact in contacts {
        for (from, to) in [(0, contact), (contact, 0)] {
            let envelope = net.send(from, to);
            assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
        }
    }
}

/// E-61: a spare gives way also after it carried messages, once the answers no longer cross.
#[test]
fn spares_that_carried_messages_still_give_way() {
    let routes = MAX_LABELS_PER_NEIGHBOUR - 1;
    let contacts = 6..6 + routes;
    let mut net = behind_one_neighbour(contacts.clone());
    for contact in contacts.clone() {
        net.discover(0, contact);
        let envelope = net.send(0, contact);
        assert_eq!(net.nodes[contact].delivered.last(), Some(&envelope));
    }
    net.advance(61_000);
    for contact in contacts.clone() {
        let destination = net.nodes[0].id;
        net.input(contact, Input::Invalidate { destination });
        net.discover(contact, 0);
        assert!(net.nodes[0].d.label_count() <= MAX_LABELS_PER_NEIGHBOUR);
    }
    assert_eq!(net.nodes[0].d.route_count(), routes);
    for contact in contacts {
        for (from, to) in [(0, contact), (contact, 0)] {
            let envelope = net.send(from, to);
            assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
        }
    }
}

/// E-61: a label passed on for others takes only the place of a spare, never one of our paths.
/// A new path of our own to somebody else takes the place of an unused one.
#[test]
fn only_our_own_new_paths_push_out_an_unused_path() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (link, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let (contact, other) = (net.nodes[1].id, net.nodes[2].id);
    let d = &mut net.nodes[0].d;
    // Labels passed on for others; the far link need not exist for this check.
    for n in 1..MAX_LABELS_PER_NEIGHBOUR {
        let role = Role::Relay {
            toward_requester: LinkId(99),
            toward_target: link,
        };
        d.labels.insert(
            Code((n as u128).to_be_bytes()),
            LabelEntry::new(role, net.now),
        );
    }
    assert!(d.routes(net.now)[&contact].1, "never carried anything");
    assert!(!d.make_room(link, None, &mut Vec::new()));
    assert!(d.has_route(contact));
    let mut outs = Vec::new();
    assert!(d.make_room(link, Some(other), &mut outs));
    assert!(!d.has_route(contact));
    assert!(
        outs.iter().any(
            |o| matches!(o, Output::RouteInvalidated { destination } if *destination == contact)
        )
    );
}

/// E-61: a new path to a contact whose spare goes through another neighbour, through a neighbour
/// that is full, fails and leaves the spare open.
#[test]
fn a_failed_install_keeps_the_contacts_spare() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let destination = net.nodes[0].id;
    net.input(1, Input::Invalidate { destination });
    net.discover(1, 0);
    let contact = net.nodes[1].id;
    let d = &mut net.nodes[0].d;
    assert_eq!(d.label_count(), 2);
    let spare = d.spares[&contact];
    // Another neighbour, full of labels passed on for others (the far link need not exist).
    let full = LinkId(500);
    for n in 0..MAX_LABELS_PER_NEIGHBOUR {
        let role = Role::Relay {
            toward_requester: LinkId(99),
            toward_target: full,
        };
        d.labels.insert(
            Code((n as u128).to_be_bytes()),
            LabelEntry::new(role, net.now),
        );
    }
    assert!(!d.make_room(full, Some(contact), &mut Vec::new()));
    assert!(d.labels.contains_key(&spare));
    assert_eq!(d.spares.get(&contact), Some(&spare));
}

/// E-51: when the whole table is full, a spare label gives way, also one of another neighbour.
#[test]
fn a_spare_label_gives_way_when_the_whole_table_is_full() {
    let mut net = Net::simple(3);
    for contact in [1, 2] {
        net.pin(0, contact);
        net.connect(0, contact, LinkKind::Ble);
    }
    // Both sides have looked for each other, so node 0 has a spare label for contact 1.
    net.discover(0, 1);
    let destination = net.nodes[0].id;
    net.input(1, Input::Invalidate { destination });
    net.discover(1, 0);
    assert_eq!(net.nodes[0].d.label_count(), 2);
    // Paths of others through node 0 take all the other labels, few for each neighbour.
    let labels = &mut net.nodes[0].d.labels;
    for n in 0..MAX_LABELS - 2 {
        let link = LinkId(1_000 + n as u32 / 16);
        let role = Role::Relay {
            toward_requester: link,
            toward_target: link,
        };
        let code = Code((n as u128).to_be_bytes());
        labels.insert(code, LabelEntry::new(role, net.now));
    }
    net.discover(0, 2);
    assert_eq!(net.nodes[0].d.label_count(), MAX_LABELS);
    for (from, to) in [(0, 1), (1, 0), (0, 2), (2, 0)] {
        let envelope = net.send(from, to);
        assert_eq!(net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// E-56: after many failed searches the next one waits up to 30 s. A neighbour that appears may be
/// the way, or the contact itself, so the search can start again at once.
#[test]
fn a_new_neighbour_ends_the_pause_after_failed_searches() {
    for relays in 0..2 {
        let contact = relays + 1;
        let mut net = Net::simple(contact + 1);
        net.pin(0, contact);
        if relays == 1 {
            net.connect(1, contact, LinkKind::Ble);
        }
        for _ in 0..40 {
            net.want(0, contact);
            net.advance(1_000);
        }
        let failed = net.nodes[0].failed.len();
        net.want(0, contact);
        assert_eq!(net.nodes[0].failed.len(), failed + 1, "still pausing");
        net.connect(0, 1, LinkKind::Ble);
        net.discover(0, contact);
    }
}

/// E-56: a search that is already running does not know the new neighbour. It starts again by
/// itself, because somebody may be waiting for its result.
#[test]
fn a_running_search_also_asks_a_neighbour_that_appears() {
    let mut net = Net::simple(4);
    net.pin(0, 3);
    net.connect(0, 1, LinkKind::Ble); // Node 1 leads nowhere.
    net.connect(2, 3, LinkKind::Ble);
    net.want(0, 3);
    net.advance(1_000);
    assert!(net.nodes[0].found.is_empty() && net.nodes[0].failed.is_empty());
    net.connect(0, 2, LinkKind::Ble);
    net.advance(1_000);
    assert_eq!(net.nodes[0].found, [net.nodes[3].id]);
    let envelope = net.send(0, 3);
    assert_eq!(net.nodes[3].delivered, [envelope]);
}

/// E-56: a neighbour that stays greets us every 30 s. That is no reason to search again.
#[test]
fn a_neighbour_that_stays_does_not_end_the_pauses() {
    let mut net = Net::simple(3);
    net.pin(0, 2); // Nobody can reach node 2.
    net.connect(0, 1, LinkKind::Ble);
    for _ in 0..180 {
        net.want(0, 2);
        net.advance(1_000);
    }
    let searches = net.count_sent(0, is_request);
    assert!((8..=10).contains(&searches), "{searches} searches");
}

/// E-56: a link that comes and goes does not turn the pauses between searches off.
#[test]
fn a_neighbour_that_comes_and_goes_cannot_make_us_flood() {
    let mut net = Net::simple(3);
    net.pin(0, 2); // Nobody can reach node 2.
    let (link, _) = net.connect(0, 1, LinkKind::Ble);
    let searches = |net: &Net| net.count_sent(0, is_request);
    let before = searches(&net);
    for _ in 0..100 {
        net.input(0, Input::LinkDown { link });
        net.link_up(0, link, LinkKind::Ble);
        net.drain();
        net.want(0, 2);
        net.advance(1_000);
    }
    let searches = searches(&net) - before;
    assert!((10..=45).contains(&searches), "{searches} searches");
}

/// Two Bluetooth links between nodes 0 and 1, in every way that this can happen: either side
/// dialled either link, either handshake is the smaller one, and the two sides number the links in
/// the same order or not (`crossed`).
fn doubled(mut check: impl FnMut(&mut Net, &str)) {
    for case in 0..16 {
        let bit = |n: u32| case & (1 << n) != 0;
        let (crossed, swapped) = (bit(0), bit(1));
        let name = format!(
            "crossed {crossed}, swapped {swapped}, dialled by {}{}",
            bit(2),
            bit(3)
        );
        let mut net = Net::simple(4);
        for (n, other_dials) in [(0, bit(2)), (1, bit(3))] {
            let binding = LinkBinding::for_test(if (n == 0) == swapped { 8 } else { 9 });
            let (here, there) = (LinkId(n), LinkId(if crossed { 1 - n } else { n }));
            net.peers.insert((0, here), (1, there));
            net.peers.insert((1, there), (0, here));
            for (end, dialled) in [((0, here), !other_dials), ((1, there), other_dials)] {
                net.handshakes.insert(end, Handshake { binding, dialled });
            }
        }
        for n in [0, 1] {
            net.nodes[n].links = vec![(LinkId(0), LinkKind::Ble), (LinkId(1), LinkKind::Ble)];
        }
        check(&mut net, &name);
    }
}

/// Open one link of [`doubled`] at both ends, as node 0 numbers it. If the two are crossed, node 1
/// gives them the other numbers.
fn open(net: &mut Net, link: LinkId) {
    let (_, there) = net.peers[&(0, link)];
    net.link_up(0, link, LinkKind::Ble);
    net.link_up(1, there, LinkKind::Ble);
    net.drain();
}

fn open_both(net: &mut Net, apart_ms: u64) {
    open(net, LinkId(0));
    net.advance(apart_ms);
    open(net, LinkId(1));
}

/// E-40: two phones that dial each other have two links, and each link takes a seat on both. The
/// greetings show that both lead to the same neighbour, and one side closes one of them.
#[test]
fn two_bluetooth_links_to_one_neighbour_become_one() {
    for apart_ms in [0, 400, 5_000] {
        doubled(|net, name| {
            net.pin(0, 1);
            open_both(net, apart_ms);
            net.advance(500);
            for n in [0, 1] {
                let mut same = net.nodes[n].same.clone();
                same.iter_mut().for_each(|links| links.sort());
                assert_eq!(
                    same,
                    [[LinkId(0), LinkId(1)]],
                    "{name}: both must know, and be told once"
                );
                assert!(net.nodes[n].closes.is_empty(), "{name}: not at once");
            }
            net.advance(CLOSE_TWIN_MS + 1_000);
            assert_eq!(net.close_links(), 1, "{name}");
            net.advance(60_000);
            assert_eq!(net.close_links(), 0, "{name}: one link is left alone");
            for (from, to) in [(0, 1), (1, 0)] {
                assert_eq!(net.nodes[from].d.bound_links(net.now).len(), 1, "{name}");
                net.discover(from, to);
                let envelope = net.send(from, to);
                assert_eq!(net.nodes[to].delivered.last(), Some(&envelope), "{name}");
            }
        });
    }
}

/// E-40: a handshake ends a moment earlier on one side than on the other. So two links can have
/// opened together for one side and not for the other, and each side wants to keep another one.
/// The side that closes links goes by its own view, and the other one follows when the link ends.
#[test]
fn one_link_is_left_when_the_two_sides_disagree_about_which_one() {
    let mut disagreed = 0;
    for sees_it_late in [0, 1] {
        doubled(|net, name| {
            net.pin(0, 1);
            open(net, LinkId(0));
            let (_, there) = net.peers[&(0, LinkId(1))];
            let ends = [LinkId(1), there];
            net.advance(TOGETHER_MS - 100);
            net.link_up(1 - sees_it_late, ends[1 - sees_it_late], LinkKind::Ble);
            net.drain();
            net.advance(200);
            net.link_up(sees_it_late, ends[sees_it_late], LinkKind::Ble);
            net.drain();
            net.advance(500);
            let kept = [0, 1].map(|n| net.nodes[n].d.stays(LinkId(0)));
            disagreed += usize::from(net.peers[&(0, kept[0])].1 != kept[1]);
            net.advance(CLOSE_TWIN_MS + 1_000);
            assert_eq!(net.close_links(), 1, "{name}");
            net.advance(60_000);
            assert_eq!(net.close_links(), 0, "{name}");
            for (from, to) in [(0, 1), (1, 0)] {
                assert_eq!(net.nodes[from].d.links.len(), 1, "{name}");
                net.discover(from, to);
                let envelope = net.send(from, to);
                assert_eq!(net.nodes[to].delivered.last(), Some(&envelope), "{name}");
            }
        });
    }
    assert_eq!(
        disagreed, 16,
        "in every case where the newer handshake is the smaller one"
    );
}

/// E-40: everything arrives that two contacts send while a second link opens and one of the two
/// closes, and nobody has to search again. Either they already have a path, or both links open at
/// the same time and the search starts then. Node 1 also relays between nodes 0 and 2. A frame is
/// under way for up to 200 ms, which is slow for Bluetooth.
#[test]
fn nothing_is_lost_when_a_second_link_opens_and_closes() {
    for (delay_ms, paths_first) in [(50, false), (200, false), (50, true), (200, true)] {
        doubled(|net, name| {
            let name = format!("{name}, {delay_ms} ms under way, paths first {paths_first}");
            let crossed = name.starts_with("crossed true");
            let ends = [LinkId(0), LinkId(1)].map(|link| (link, net.peers[&(0, link)].1));
            net.delay_ms = delay_ms;
            net.pin(0, 1);
            net.pin(0, 2);
            net.connect(1, 2, LinkKind::Ble);
            net.advance(1_000);
            // The steps of 50 ms at which nodes 0 and 1 see the two links open: node 1 a little
            // later than node 0, or the second one a little earlier.
            let opens = match (paths_first, crossed) {
                (false, false) => [(0, 4), (0, 4)],
                (false, true) => [(0, 4), (4, 0)],
                (true, false) => [(0, 4), (40, 44)],
                (true, true) => [(0, 4), (40, 36)],
            };
            let pairs = [(0, 1), (1, 0), (0, 2), (2, 0)];
            let (mut sent, mut closed) = ([0; 4], 0);
            for step in 0..90 {
                for ((at_0, at_1), (here, there)) in opens.into_iter().zip(ends) {
                    for (n, at, link) in [(0, at_0, here), (1, at_1, there)] {
                        if step == at {
                            net.link_up(n, link, LinkKind::Ble);
                        }
                    }
                }
                for (pair, (from, to)) in pairs.into_iter().enumerate() {
                    let destination = net.nodes[to].id;
                    if !net.nodes[from].d.has_route(destination) {
                        net.input(from, Input::Want { destination });
                    } else if !paths_first || step > 35 {
                        net.send(from, to);
                        sent[pair] += 1;
                    }
                }
                net.advance(50);
                closed += net.close_links();
            }
            net.advance(1_000);
            assert_eq!(closed, 1, "{name}");
            for (pair, (from, to)) in pairs.into_iter().enumerate() {
                let (source, got) = (net.nodes[from].id, &net.nodes[to].delivered);
                let got = got.iter().filter(|e| e.source == source).count();
                assert!(sent[pair] > 30, "{name}: from {from} to {to} found no path");
                assert_eq!(got, sent[pair], "{name}: from {from} to {to}");
            }
            let lost_paths = net.nodes.iter().map(|n| n.invalidated.len()).sum::<usize>();
            assert_eq!(lost_paths, 0, "{name}");
        });
    }
}

/// E-40: a side that finds out tells the other one at once, because it uses only one of the links
/// from then on. Here node 1 has just answered somebody else, so its next answer to a greeting is a
/// second away.
#[test]
fn the_neighbour_learns_at_once_that_two_links_are_the_same() {
    doubled(|net, name| {
        net.delay_ms = 50;
        for (n, peer) in [
            ((1, LinkId(2)), (3, LinkId(0))),
            ((3, LinkId(0)), (1, LinkId(2))),
        ] {
            net.peers.insert(n, peer);
            let (binding, dialled) = (LinkBinding::for_test(50), n.0 == 3);
            net.handshakes.insert(n, Handshake { binding, dialled });
        }
        net.link_up(3, LinkId(0), LinkKind::Ble);
        net.link_up(1, LinkId(2), LinkKind::Ble);
        open_both(net, 0);
        net.advance(250);
        for n in [0, 1] {
            assert_eq!(net.nodes[n].same.len(), 1, "{name}: node {n}");
        }
    });
}

/// E-40: a link may also close between a question and its answer.
#[test]
fn a_running_search_survives_when_a_second_link_closes() {
    for (target, closing) in [(1, 0), (1, 1), (2, 0), (2, 1)] {
        doubled(|net, name| {
            net.pin(0, target);
            net.connect(1, 2, LinkKind::Ble);
            open_both(net, 0);
            net.advance(300);
            net.want(0, target);
            assert_eq!(
                net.nodes[0].found,
                [],
                "the target still waits for a better path"
            );
            net.disconnect(0, LinkId(closing));
            net.advance(1_000);
            let found = net.nodes[target].id;
            assert_eq!(net.nodes[0].found, [found], "{name}: to {target}");
            let envelope = net.send(0, target);
            assert_eq!(net.nodes[target].delivered, [envelope], "{name}");
        });
    }
}

/// E-40: a phone that changes its Bluetooth address is dialled again. The link that was there
/// first stays.
#[test]
fn the_older_link_stays() {
    for dialler in [0, 1] {
        for later_is_smaller in [false, true] {
            let mut net = Net::simple(2);
            let (first, _) = net.connect(dialler, 1 - dialler, LinkKind::Ble);
            net.advance(60_000);
            net.next_handshake = if later_is_smaller { 1 } else { 200 };
            let (second, _) = net.connect(0, 1, LinkKind::Ble);
            net.advance(CLOSE_TWIN_MS + 50);
            let closes: Vec<_> = net.nodes.iter().flat_map(|n| n.closes.clone()).collect();
            assert_eq!(closes, [second], "{dialler} {later_is_smaller}");
            assert_eq!(net.nodes[0].same, [vec![first, second]]);
        }
    }
}

/// E-40: if the link that was to stay ends first, the other one is needed. It is then an ordinary
/// link, also when there is a second one again.
#[test]
fn the_last_link_to_a_neighbour_is_never_closed() {
    doubled(|net, name| {
        let wanted = |net: &Net| net.nodes.iter().map(|n| n.closes.len()).sum::<usize>();
        open_both(net, 0);
        net.advance(300);
        net.disconnect(0, LinkId(0));
        net.advance(CLOSE_TWIN_MS * 3);
        assert_eq!(wanted(net), 0, "{name}");
        assert_eq!(net.nodes[0].d.bound_links(net.now).len(), 1, "{name}");
        net.connect(0, 1, LinkKind::Ble);
        net.advance(CLOSE_TWIN_MS * 3);
        assert_eq!(wanted(net), 1, "{name}");
    });
}

/// E-40: a phone that comes back is dialled again, perhaps before the old link is known to be
/// dead. Nobody may close the new link because of it.
#[test]
fn a_dead_link_does_not_replace_a_working_one() {
    for dialler in [0, 1] {
        for later_is_smaller in [false, true] {
            let mut net = Net::simple(2);
            let (dead, there) = net.connect(dialler, 1 - dialler, LinkKind::Ble);
            net.advance(60_000);
            // Nothing arrives over it any more, but neither side has noticed.
            net.peers.remove(&(0, dead));
            net.peers.remove(&(1, there));
            net.next_handshake = if later_is_smaller { 1 } else { 200 };
            net.connect(0, 1, LinkKind::Ble);
            net.advance(100_000);
            for node in &net.nodes {
                assert_eq!(node.same.len(), 1);
                assert!(node.closes.is_empty(), "{dialler} {later_is_smaller}");
            }
        }
    }
}

/// E-40 and E-56: a new neighbour ends the pause between searches. The same one on a second link
/// is not new.
#[test]
fn a_second_link_to_a_neighbour_starts_no_search() {
    let mut net = Net::simple(4);
    net.connect(0, 1, LinkKind::Ble);
    net.pin(0, 3);
    for _ in 0..3 {
        net.want(0, 3);
        net.advance(5_000);
    }
    let searches = |net: &Net| net.count_sent(0, is_request);
    let want_for_a_while = |net: &mut Net| {
        for _ in 0..4 {
            net.want(0, 3);
            net.advance(50);
        }
    };
    let before = searches(&net);
    want_for_a_while(&mut net);
    assert_eq!(searches(&net), before, "the pause is running");
    net.connect(0, 1, LinkKind::Ble);
    want_for_a_while(&mut net);
    assert_eq!(searches(&net), before);
    net.connect(0, 2, LinkKind::Ble);
    want_for_a_while(&mut net);
    assert!(searches(&net) > before, "a new neighbour does end it");
}

/// E-40: the Bluetooth helper of a computer dials again at once. Its second link may stay after a
/// few tries, because a new link each second costs both sides more.
#[test]
fn an_adapter_that_keeps_dialling_keeps_its_link() {
    let mut net = Net::simple(2);
    net.connect(0, 1, LinkKind::Ble);
    net.advance(60_000);
    let mut closed = 0;
    for _ in 0..6 {
        net.connect(1, 0, LinkKind::Ble);
        net.advance(CLOSE_TWIN_MS + 500);
        closed += net.close_links();
    }
    assert_eq!(closed, MAX_CLOSED_TWINS);
    // With no closing left, there is nothing to ask for.
    let asked = |net: &Net| net.count_sent(0, |f| matches!(f, Frame::Hop { .. }));
    let asked_before = (
        asked(&net),
        net.count_sent(1, |f| matches!(f, Frame::Hop { .. })),
    );
    net.advance(4 * HELLO_INTERVAL_MS);
    assert_eq!(
        (
            asked(&net),
            net.count_sent(1, |f| matches!(f, Frame::Hop { .. }))
        ),
        asked_before
    );
    // Later it is tried again, for the links that are left as well.
    net.advance(CLOSED_TWINS_MS + 2 * HELLO_INTERVAL_MS);
    assert_eq!(net.close_links(), 2);
    assert_eq!(net.nodes[0].d.links.len(), 1);
}

/// E-40: links to different neighbours stay, and so do two ways to reach the same one.
#[test]
fn only_bluetooth_links_to_the_same_neighbour_are_closed() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Ble);
    net.connect(0, 2, LinkKind::Ble);
    net.connect(1, 2, LinkKind::Ble);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 0, LinkKind::Lan);
    net.advance(60_000);
    for node in &net.nodes {
        assert!(node.same.is_empty() && node.closes.is_empty());
    }
}

/// E-40: node 1 is linked to nodes 0 and 2 and wants node 0 to close its own link to node 2. It
/// passes on everything that it gets from node 2 and from node 0 itself, and adds what it can
/// work out. That must not look like a second link to node 2.
#[test]
fn a_neighbour_cannot_get_a_link_to_somebody_else_closed() {
    for copier_first in [false, true] {
        let mut net = Net::simple(3);
        let connect_copier = |net: &mut Net| net.connect(0, 1, LinkKind::Ble);
        let early = copier_first.then(|| connect_copier(&mut net));
        net.connect(0, 2, LinkKind::Ble);
        net.connect(1, 2, LinkKind::Ble);
        let (to_copier, _) = early.unwrap_or_else(|| connect_copier(&mut net));
        net.advance(31_000);
        let hellos = |n: usize, to: usize| -> Vec<(Code, Vec<Code>)> {
            let sent = net.nodes[n].sent.iter();
            sent.filter(|(link, _)| net.peers[&(n, *link)].0 == to)
                .filter_map(|(_, frame)| match frame {
                    Frame::Hello { link, heard, .. } => Some((*link, heard.clone())),
                    _ => None,
                })
                .collect()
        };
        let (from_victim, from_other) = (hellos(0, 1), hellos(2, 1));
        assert!(from_victim.iter().any(|(_, heard)| heard.len() > 2));
        // Node 0's code on this link, which node 1 rightly knows.
        let known = net.nodes[0].d.links[&to_copier].code;
        let copied: Vec<Code> = [&from_victim, &from_other]
            .into_iter()
            .flatten()
            .flat_map(|(_, heard)| heard.clone())
            .collect();
        for (code, _) in from_other.iter().chain(&from_victim) {
            for entries in copied.chunks(MAX_HEARD - 1) {
                let mut heard = entries.to_vec();
                heard.push(echo(&known, code));
                let frame = Frame::Hello {
                    link: *code,
                    heard,
                    powered: true,
                };
                let link = Some(to_copier);
                net.input(0, Input::Frame { link, frame });
            }
        }
        net.advance(CLOSE_TWIN_MS * 2);
        assert!(net.nodes[0].same.is_empty() && net.nodes[0].closes.is_empty());
    }
}

/// E-40: a version that knows nothing about this sends no such entries. Both links stay.
#[test]
fn an_older_neighbour_keeps_both_links() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    for n in 0..2 {
        let (here, there) = net.connect(0, 1, LinkKind::Ble);
        assert_eq!((here, there), (LinkId(n), LinkId(n)));
        // Without the handshake the other side neither proves nor finds anything.
        let up = Input::LinkUp {
            link: there,
            kind: LinkKind::Ble,
            handshake: None,
        };
        net.input(1, up);
        net.drain();
    }
    net.advance(60_000);
    for node in &net.nodes {
        assert!(node.same.is_empty() && node.closes.is_empty());
    }
    net.discover(0, 1);
    let envelope = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered, [envelope]);
}

/// E-100: a phone with more than four Bluetooth links still notices a second link to a neighbour
/// among them, with both links newer than all the others, and with one of them an old one.
#[test]
fn a_doubled_link_is_found_among_many_links() {
    for others in [3, 5, 6] {
        for first_link_early in [false, true] {
            let mut net = Net::simple(2 + 2 * others);
            if first_link_early {
                net.connect(0, 1, LinkKind::Ble);
            }
            for n in 0..others {
                net.connect(0, 2 + n, LinkKind::Ble);
                net.connect(1, 2 + others + n, LinkKind::Ble);
            }
            net.advance(60_000);
            if !first_link_early {
                net.connect(0, 1, LinkKind::Ble);
                net.advance(400);
            }
            net.connect(1, 0, LinkKind::Ble);
            net.advance(HELLO_INTERVAL_MS + CLOSE_TWIN_MS + 1_000);
            assert_eq!(
                net.close_links(),
                1,
                "{others} other links, first link early: {first_link_early}"
            );
        }
    }
}

/// E-40 and discovery review D-2: the new entries leave room for the codes of real neighbours,
/// also while strangers flood us with codes.
#[test]
fn a_full_greeting_keeps_real_neighbours() {
    let mut net = Net::simple(8);
    for n in 0..20 {
        let frame = Frame::Hello {
            link: Code([n; 16]),
            heard: vec![],
            powered: true,
        };
        net.input(0, Input::Frame { link: None, frame });
    }
    let links: Vec<LinkId> = (1..8).map(|n| net.connect(0, n, LinkKind::Ble).0).collect();
    net.advance(2_000);
    let sent = net.nodes[0].sent.len();
    net.advance(HELLO_INTERVAL_MS);
    for (n, link) in links.into_iter().enumerate() {
        let hello = |(to, frame): &(LinkId, Frame)| match frame {
            Frame::Hello { heard, .. } if *to == link => Some(heard.clone()),
            _ => None,
        };
        let heard = net.nodes[0].sent[sent..].iter().find_map(hello).unwrap();
        let (code, own) = (
            net.nodes[n + 1].d.links[&LinkId(0)].code,
            net.nodes[0].d.links[&link].code,
        );
        assert!(
            heard.contains(&echo(&code, &own)),
            "neighbour {n} is left out"
        );
        assert_eq!(heard.len(), MAX_HEARD);
    }
}

#[test]
fn cheaper_path_is_chosen() {
    let mut net = Net::simple(4);
    net.connect(0, 1, LinkKind::Ble);
    net.connect(1, 3, LinkKind::Ble);
    let (via_c, _) = net.connect(0, 2, LinkKind::Lan);
    net.connect(2, 3, LinkKind::Lan);
    net.pin(0, 3);
    net.discover(0, 3);
    let (_, link, _) = net.nodes[0].d.endpoint_route(net.nodes[3].id).unwrap();
    assert_eq!(link, via_c);
    let env = net.send(0, 3);
    assert_eq!(net.nodes[3].delivered, vec![env]);
    assert_eq!(net.nodes[1].d.label_count(), 0);
}

#[test]
fn unpowered_relay_is_penalised() {
    // Equal link kinds; only the relay's power differs (cost 4 versus 2).
    let mut net = Net::new(&[(true, true), (true, false), (true, true), (true, true)]);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 3, LinkKind::Lan);
    let (via_powered, _) = net.connect(0, 2, LinkKind::Lan);
    net.connect(2, 3, LinkKind::Lan);
    net.pin(0, 3);
    net.discover(0, 3);
    let (_, link, _) = net.nodes[0].d.endpoint_route(net.nodes[3].id).unwrap();
    assert_eq!(link, via_powered);
}

#[test]
fn partition_then_heal_rediscovers() {
    let mut net = Net::simple(4);
    for i in 0..3 {
        net.connect(i, i + 1, LinkKind::Lan);
    }
    net.pin(0, 3);
    net.discover(0, 3);
    net.cut(1, 2);
    net.send(0, 3);
    assert!(net.nodes[3].delivered.is_empty());
    let d_id = net.nodes[3].id;
    assert!(
        net.nodes[0].invalidated.contains(&d_id),
        "route_error reached the requester"
    );
    assert!(!net.nodes[0].d.has_route(d_id));
    net.want(0, 3);
    net.advance(5_000);
    assert!(net.nodes[0].failed.contains(&d_id));
    net.heal(1, 2);
    net.want(0, 3);
    net.advance(1_000);
    assert!(net.nodes[0].d.has_route(d_id));
    let env = net.send(0, 3);
    assert_eq!(net.nodes[3].delivered, vec![env]);
}

#[test]
fn relay_off_answers_for_itself_but_never_forwards() {
    let mut net = Net::new(&[(true, true), (false, true), (true, true)]);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    net.pin(0, 1);
    net.want(0, 2);
    net.advance(4_000);
    assert!(net.nodes[0].failed.contains(&net.nodes[2].id));
    assert_eq!(net.count_sent(1, is_request), 0);
    assert_eq!(net.nodes[2].d.cache.len(), 0);
    net.want(0, 1);
    net.advance(1_000);
    assert!(net.nodes[0].d.has_route(net.nodes[1].id));
    let env = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered, vec![env]);
}

#[test]
fn relay_dropping_hops_blocks_delivery_but_allows_retry() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    net.discover(0, 2);
    let dest = net.nodes[2].id;
    let first_label = net.nodes[0].d.routes[&dest];
    net.drop_hops_at.insert(1);
    net.send(0, 2);
    assert!(net.nodes[2].delivered.is_empty());
    net.drop_hops_at.clear();
    // The node's receipt timeout fires: it invalidates and rediscovers.
    net.input(0, Input::Invalidate { destination: dest });
    assert!(!net.nodes[0].d.has_route(dest));
    net.want(0, 2);
    net.advance(1_000);
    assert!(net.nodes[0].d.has_route(dest));
    assert_ne!(net.nodes[0].d.routes[&dest], first_label);
    let env = net.send(0, 2);
    assert_eq!(net.nodes[2].delivered, vec![env]);
}

#[test]
fn flooding_neighbour_is_rate_limited_and_others_still_work() {
    // 0=Q, 1=R(relay), 2=T, 3=X (flooder)
    let mut net = Net::simple(4);
    net.connect(0, 1, LinkKind::Lan);
    let (r_to_t, _) = {
        let (a, b) = net.connect(1, 2, LinkKind::Lan);
        (a, b)
    };
    let (x_link, r_from_x) = net.connect(3, 1, LinkKind::Lan);
    net.pin(0, 2);
    let xcode = net.nodes[3].d.link_code(x_link).unwrap();
    for i in 0..100_u32 {
        let mut req = [0_u8; 16];
        req[..4].copy_from_slice(&(i + 1).to_be_bytes());
        let frame = Frame::RouteRequest {
            req: Code(req),
            link: xcode,
            tag: Code([9; 16]),
            sealed: vec![7; 100],
            hops_left: 6,
            cost: 0,
            powered_path: true,
        };
        net.input(
            1,
            Input::Frame {
                link: Some(r_from_x),
                frame,
            },
        );
    }
    net.drain();
    let forwarded = net.nodes[1]
        .sent
        .iter()
        .filter(|(l, f)| *l == r_to_t && is_request(f))
        .count();
    assert_eq!(
        forwarded, 20,
        "burst of 20 then nothing at the same instant"
    );
    // T's own per-neighbour bucket for R was drained by the 20 forwarded copies,
    // so a legitimate request must wait for the 10/s refill.
    net.advance(1_000);
    net.discover(0, 2);
}

#[test]
fn unpinned_requester_gets_silence() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin_one(0, 2); // requester knows the target; target does not pin the requester
    net.want(0, 2);
    net.advance(4_000);
    assert!(net.nodes[0].found.is_empty());
    assert!(net.nodes[0].failed.contains(&net.nodes[2].id));
    assert_eq!(net.count_sent(2, is_reply), 0);
    assert!(net.nodes[2].d.counters().highest_seen.is_empty());
    assert_eq!(net.nodes[2].d.label_count(), 0);
}

#[test]
fn replayed_request_after_cache_expiry_is_silent() {
    let mut net = Net::simple(3);
    let (_, m_from_r) = net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    net.discover(0, 2);
    let captured = net.nodes[0]
        .sent
        .iter()
        .find(|(_, f)| is_request(f))
        .unwrap()
        .1
        .clone();
    net.advance(70_000);
    let replies = net.count_sent(2, is_reply);
    let forwarded = net.count_sent(1, is_request);
    net.input(
        1,
        Input::Frame {
            link: Some(m_from_r),
            frame: captured,
        },
    );
    net.drain();
    net.advance(1_000);
    assert!(
        net.count_sent(1, is_request) > forwarded,
        "relay did forward the replay"
    );
    assert_eq!(net.count_sent(2, is_reply), replies, "target stayed silent");
    assert_eq!(net.nodes[2].d.counters().highest_seen[&net.nodes[0].id], 1);
}

#[test]
fn forged_reply_is_rejected() {
    let mut net = Net::simple(3); // 0=A, 1=X attacker, 2=D (unconnected)
    let (la, lx) = net.connect(0, 1, LinkKind::Lan);
    net.pin_one(0, 2);
    net.want(0, 2);
    let req = match net.nodes[0]
        .sent
        .iter()
        .find(|(_, f)| is_request(f))
        .unwrap()
        .1
        .clone()
    {
        Frame::RouteRequest { req, .. } => req,
        _ => unreachable!(),
    };
    let xcode = net.nodes[1].d.link_code(lx).unwrap();
    let label = Code([5; 16]);
    let a_key = net.nodes[0].ident.public_key();
    let good_shape = net.nodes[1]
        .ident
        .box_to(a_key, &proof_plain(&req, &label, 1))
        .unwrap();
    for proof in [vec![1_u8; 99], good_shape] {
        let frame = Frame::RouteReply {
            req,
            link: xcode,
            label,
            cost: 1,
            proof,
        };
        net.input(
            0,
            Input::Frame {
                link: Some(la),
                frame,
            },
        );
    }
    net.drain();
    assert!(net.nodes[0].found.is_empty());
    assert!(!net.nodes[0].d.has_route(net.nodes[2].id));
    assert_eq!(net.nodes[0].d.label_count(), 0);
}

#[test]
fn copied_hello_binds_nothing_to_the_copier() {
    let mut net = Net::simple(3);
    let (a_b, _) = net.connect(0, 1, LinkKind::Lan);
    let (a_c, _) = net.connect(0, 2, LinkKind::Lan);
    let (hello, b_code) = net.nodes[1]
        .sent
        .iter()
        .rev()
        .find_map(|(_, f)| match f {
            Frame::Hello { link, .. } => Some((f.clone(), *link)),
            _ => None,
        })
        .unwrap();
    assert_eq!(net.nodes[0].d.bindings[&b_code].link, a_b);
    // C replays B's hello verbatim at A over C's link.
    net.input(
        0,
        Input::Frame {
            link: Some(a_c),
            frame: hello,
        },
    );
    assert_eq!(net.nodes[0].d.bindings[&b_code].link, a_b);
    assert_eq!(net.nodes[0].d.resolve(net.now, &b_code), Some(a_b));

    // A hello that echoes nothing of ours (B talking to C only, copied to A) binds nothing.
    let mut net = Net::simple(3);
    net.connect(1, 2, LinkKind::Lan);
    let (a_c, _) = net.connect(0, 2, LinkKind::Lan);
    let (hello, b_code) = net.nodes[1]
        .sent
        .iter()
        .rev()
        .find_map(|(_, f)| match f {
            Frame::Hello { link, .. } => Some((f.clone(), *link)),
            _ => None,
        })
        .unwrap();
    net.input(
        0,
        Input::Frame {
            link: Some(a_c),
            frame: hello,
        },
    );
    assert!(!net.nodes[0].d.bindings.contains_key(&b_code));
}

#[test]
fn hello_binds_to_its_arrival_link_when_another_link_is_echoed() {
    let mut net = Net::simple(3);
    let (a_c, _) = net.connect(0, 2, LinkKind::Lan);
    let (a_b, b_a) = net.connect(0, 1, LinkKind::Ble);
    let (_, b_c) = net.connect(2, 1, LinkKind::Lan);
    let other_code = net.nodes[0].d.links[&a_c].code;
    let b_code = net.nodes[1].d.links[&b_a].code;
    assert_eq!(net.nodes[0].d.resolve(net.now, &b_code), Some(a_b));

    // B has heard the code from A's other link through its third neighbour.
    net.input(
        1,
        Input::Frame {
            link: Some(b_c),
            frame: Frame::Hello {
                link: other_code,
                heard: vec![],
                powered: true,
            },
        },
    );
    net.advance(1_000);
    assert!(net.nodes[1].sent.iter().any(|(link, frame)| {
        *link == b_a
            && matches!(frame, Frame::Hello { heard, .. }
            if heard.contains(&echo(&other_code, &b_code)))
    }));
    assert_eq!(net.nodes[0].d.resolve(net.now, &b_code), Some(a_b));
}

#[test]
fn nearby_sign_is_first_in_heard_only_when_switched_on_and_clears_when_it_stops() {
    let mut net = Net::simple(2);
    let (la, lb) = net.connect(0, 1, LinkKind::Lan);
    net.advance(2_000);
    assert!(!net.nodes[0].d.nearby_capable(la), "off by default");
    assert!(!net.nodes[1].d.nearby_capable(lb), "off by default");

    net.nodes[0].d.set_nearby_enabled(true);
    net.nodes[1].d.set_nearby_enabled(true);
    net.advance(35_000);
    assert!(net.nodes[0].d.nearby_capable(la));
    assert!(net.nodes[1].d.nearby_capable(lb));
    // The sign for this link is the first heard value of a greeting from the neighbour.
    let b_code = net.nodes[1].d.link_code(lb).unwrap();
    let a_code = net.nodes[0].d.link_code(la).unwrap();
    assert!(net.nodes[0].sent.iter().any(|(link, frame)| {
        *link == la
            && matches!(frame, Frame::Hello { heard, .. }
            if heard.first() == Some(&capability_echo(a_code, b_code))
                && heard.len() <= MAX_HEARD)
    }));
    assert_eq!(net.nodes[0].d.peer_code(la), Some(b_code));
    assert_eq!(net.nodes[1].d.peer_code(lb), Some(a_code));

    // One side switching off stops its sign; the other's next greeting without it clears
    // the capability there, so nothing new is sent to it any more.
    net.nodes[1].d.set_nearby_enabled(false);
    net.advance(35_000);
    assert!(!net.nodes[0].d.nearby_capable(la));
}

#[test]
fn bindings_expire_without_hellos() {
    let mut net = Net::simple(2);
    net.connect(0, 1, LinkKind::Lan);
    assert_eq!(net.nodes[0].d.bound_links(net.now).len(), 1);
    net.cut(0, 1);
    net.advance(100_000);
    assert!(net.nodes[0].d.bound_links(net.now).is_empty());
}

/// Expected behaviour only: the simulator brings both ends of a link up together, so it does not
/// reproduce the start-up race behind the owed-hello fix. scripts/discovery_demo.py (nodes started
/// back to back) is the regression check: it fails without the fix and passes with it.
#[test]
fn two_neighbours_arriving_together_are_both_bound_quickly() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.advance(200); // well inside the 1 s reply limit
    net.connect(0, 2, LinkKind::Lan);
    net.advance(1_500); // the owed hello goes out once the limit allows
    assert_eq!(
        net.nodes[0].d.bound_links(net.now).len(),
        2,
        "node 0 binds both within ~1.5 s"
    );
    for n in [1, 2] {
        assert_eq!(
            net.nodes[n].d.bound_links(net.now).len(),
            1,
            "node {n} binds node 0 within ~1.5 s, not 30 s"
        );
    }
}

#[test]
fn backoff_limits_repeat_discovery() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.pin_one(0, 2); // never reachable
    for _ in 0..5 {
        net.want(0, 2);
    }
    assert_eq!(net.count_sent(0, is_request), 1, "one discovery in flight");
    net.advance(3_100);
    assert_eq!(net.nodes[0].failed.len(), 1);
    net.want(0, 2);
    assert_eq!(net.count_sent(0, is_request), 1, "inside the 1 s backoff");
    net.advance(1_100);
    net.want(0, 2);
    assert_eq!(net.count_sent(0, is_request), 2);
}

#[test]
fn legacy_and_discovery_frames_are_classified_and_bounded() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let env = a
        .seal(
            b.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "x".into(),
            },
        )
        .unwrap();
    let legacy = serde_json::to_vec(&env).unwrap();
    assert_eq!(
        parse_network_frame(&legacy).unwrap(),
        NetworkFrame::Legacy(env.clone())
    );

    let hello = Frame::Hello {
        link: Code([1; 16]),
        heard: vec![Code([2; 16])],
        powered: true,
    };
    let bytes = hello.to_bytes().unwrap();
    assert!(
        std::str::from_utf8(&bytes)
            .unwrap()
            .contains("\"frame\":\"hello\"")
    );
    assert_eq!(
        parse_network_frame(&bytes).unwrap(),
        NetworkFrame::Discovery(hello)
    );

    let hop = Frame::Hop {
        link: Code([1; 16]),
        label: Code([3; 16]),
        dir: Direction::TowardTarget,
        hops_left: None,
        sealed: crypto::seal_anonymous(b.public_key(), b"sealed").unwrap(),
    };
    let hop_bytes = hop.to_bytes().unwrap();
    assert!(!hop_bytes.is_empty());
    assert_eq!(
        parse_network_frame(&hop_bytes).unwrap(),
        NetworkFrame::Discovery(hop)
    );

    let good =
        br#"{"frame":"hello","link":"01010101010101010101010101010101","heard":[],"powered":true}"#;
    assert!(parse_network_frame(good).is_ok());
    let unknown = br#"{"frame":"hello","link":"01010101010101010101010101010101","heard":[],"powered":true,"x":1}"#;
    assert!(parse_network_frame(unknown).is_err());
    let unknown_kind = br#"{"frame":"bogus"}"#;
    assert!(parse_network_frame(unknown_kind).is_err());
    let short_code = br#"{"frame":"hello","link":"0101","heard":[],"powered":true}"#;
    assert!(parse_network_frame(short_code).is_err());
    let mut padded = good.to_vec();
    padded.extend(std::iter::repeat_n(b' ', MAX_CONTROL_FRAME_BYTES));
    assert!(parse_network_frame(&padded).is_err());
    let mut huge = legacy.clone();
    huge.extend(std::iter::repeat_n(b' ', MAX_FRAME_BYTES));
    assert!(parse_network_frame(&huge).is_err());
    let many: Vec<String> = (0..17)
        .map(|_| format!("\"{}\"", "ab".repeat(16)))
        .collect();
    let too_many = format!(
        r#"{{"frame":"hello","link":"{}","heard":[{}],"powered":true}}"#,
        "01".repeat(16),
        many.join(",")
    );
    assert!(parse_network_frame(too_many.as_bytes()).is_err());
}

#[test]
fn counters_survive_restart_and_still_reject_replays() {
    let mut net = Net::simple(3);
    let (_, b_from_a) = net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    net.discover(0, 2);
    let (a_id, d_id) = (net.nodes[0].id, net.nodes[2].id);
    let a_counters = net.nodes[0].d.counters();
    let d_counters = net.nodes[2].d.counters();
    // The saved counter is ahead of the one used (E-61).
    assert_eq!(a_counters.outgoing[&d_id], COUNTER_STEP);
    assert_eq!(d_counters.highest_seen[&a_id], 1);
    // The state serialises for the node to save.
    let saved: CounterState =
        serde_json::from_str(&serde_json::to_string(&d_counters).unwrap()).unwrap();
    assert_eq!(saved, d_counters);
    let captured = net.nodes[0]
        .sent
        .iter()
        .find(|(_, f)| is_request(f))
        .unwrap()
        .1
        .clone();

    net.advance(61_000);
    net.restart(2, saved);
    net.advance(2_000);
    let replies = net.count_sent(2, is_reply);
    net.input(
        1,
        Input::Frame {
            link: Some(b_from_a),
            frame: captured,
        },
    );
    net.drain();
    net.advance(1_000);
    assert_eq!(
        net.count_sent(2, is_reply),
        replies,
        "replay rejected after restart"
    );

    // A restarted requester that lost its counter is ignored; one that kept it succeeds.
    net.restart(0, CounterState::default());
    net.advance(2_000);
    net.want(0, 2);
    net.advance(4_000);
    assert!(!net.nodes[0].d.has_route(d_id));
    net.restart(0, a_counters);
    net.advance(2_000);
    net.want(0, 2);
    net.advance(1_000);
    assert!(net.nodes[0].d.has_route(d_id));
    // It starts above the saved counter, and saves the next one ahead.
    assert_eq!(
        net.nodes[2].d.counters().highest_seen[&a_id],
        COUNTER_STEP + 1
    );
    assert_eq!(net.nodes[0].d.counters().outgoing[&d_id], 2 * COUNTER_STEP);
}

#[test]
fn searches_save_the_counter_once_per_step() {
    // E-61: an open Network screen searches for absent contacts often. Each search must not
    // save the counter file.
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    let d_id = net.nodes[2].id;
    let searches = COUNTER_STEP as usize + 2;
    for _ in 0..searches {
        net.look(0, 2);
        // Past any back-off, so that each look searches.
        net.advance(BACKOFF_MS[BACKOFF_MS.len() - 1] + 1_000);
    }
    assert_eq!(net.nodes[0].d.counters_used[&d_id], searches as u64);
    assert_eq!(net.nodes[0].counter_saves, 2);
    assert_eq!(net.nodes[0].d.counters().outgoing[&d_id], 2 * COUNTER_STEP);
}

#[test]
fn a_failed_counter_save_is_asked_for_again_and_nothing_goes_out_meanwhile() {
    // Review of E-61: after one failed save the in-memory counter is already ahead. Searches
    // must not send counters that the disk does not cover, until a save works.
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    let d_id = net.nodes[2].id;
    net.nodes[0].save_fails = true;
    for _ in 0..3 {
        net.look(0, 2);
        net.advance(BACKOFF_MS[BACKOFF_MS.len() - 1] + 1_000);
    }
    assert_eq!(
        net.nodes[0].counter_saves, 3,
        "every search asked for the save"
    );
    assert_eq!(net.count_sent(0, is_request), 0, "and sent nothing");
    assert!(
        !net.nodes[2]
            .d
            .counters()
            .highest_seen
            .contains_key(&net.nodes[0].id)
    );
    // Saving works again: the next search saves once and goes out; the one after needs no save.
    net.nodes[0].save_fails = false;
    net.look(0, 2);
    net.advance(BACKOFF_MS[BACKOFF_MS.len() - 1] + 1_000);
    assert_eq!(net.nodes[0].counter_saves, 4);
    assert!(net.count_sent(0, is_request) >= 1);
    net.look(0, 2);
    net.advance(BACKOFF_MS[BACKOFF_MS.len() - 1] + 1_000);
    assert_eq!(net.nodes[0].counter_saves, 4);
    assert!(net.nodes[0].d.counters().outgoing[&d_id] >= net.nodes[0].d.counters_used[&d_id]);
}

#[test]
fn fake_reply_racing_the_real_one_does_not_block_discovery() {
    // 0=R requester, 1=M relay, 2=T target, 3=F malicious neighbour of M.
    let mut net = Net::simple(4);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    let (f_link, _) = net.connect(3, 1, LinkKind::Lan);
    net.pin(0, 2);
    net.want(0, 2);
    let req = match net.nodes[0].sent.iter().find(|(_, f)| is_request(f)) {
        Some((_, Frame::RouteRequest { req, .. })) => *req,
        _ => panic!("R never sent the request"),
    };
    let fcode = net.nodes[3].d.link_code(f_link).unwrap();
    // Fake reply reaches M before T's 300 ms wait is over.
    let fake = Frame::RouteReply {
        req,
        link: fcode,
        label: Code([0xEE; 16]),
        cost: 1,
        proof: vec![3; 99],
    };
    net.input(
        1,
        Input::Frame {
            link: None,
            frame: fake,
        },
    );
    net.drain();
    assert_eq!(
        net.nodes[1].d.label_count(),
        1,
        "relay installed the fake label"
    );
    assert!(net.nodes[0].found.is_empty());
    assert!(
        net.nodes[0].d.pending.contains_key(&req),
        "fake reply must not clear pending"
    );
    net.advance(1_000);
    assert!(net.nodes[0].d.has_route(net.nodes[2].id));
    let env = net.send(0, 2);
    assert_eq!(net.nodes[2].delivered, vec![env]);
    // Fake label forwards only toward the requester and leads nowhere for hops.
    assert_eq!(net.nodes[1].d.label_count(), 2);
}

/// A real hop frame as it reached node 3 on the line 0-1-2-3, plus its envelope.
fn hop_fixture() -> (Net, Frame) {
    let mut net = Net::simple(4);
    for i in 0..3 {
        net.connect(i, i + 1, LinkKind::Lan);
    }
    net.pin(0, 3);
    net.discover(0, 3);
    let env = net.send(0, 3);
    assert_eq!(net.nodes[3].delivered, vec![env]);
    let genuine = net.nodes[2]
        .sent
        .iter()
        .find_map(|(_, f)| matches!(f, Frame::Hop { .. }).then(|| f.clone()))
        .unwrap();
    (net, genuine)
}

fn with_sealed(frame: &Frame, new_sealed: Vec<u8>) -> Frame {
    let Frame::Hop {
        link,
        label,
        dir,
        hops_left,
        ..
    } = frame.clone()
    else {
        panic!("not a hop")
    };
    Frame::Hop {
        link,
        label,
        dir,
        hops_left,
        sealed: new_sealed,
    }
}

fn hop_plain(envelope: &Envelope, purpose: &[u8]) -> Vec<u8> {
    let mut plain = purpose.to_vec();
    plain.extend(serde_json::to_vec(envelope).unwrap());
    plain
}

#[test]
fn endpoint_accepts_only_hops_sealed_to_it_with_the_right_purpose_and_destination() {
    let (mut net, genuine) = hop_fixture();
    let key3 = net.nodes[3].ident.public_key();
    let key0 = net.nodes[0].ident.public_key();
    let mine = net.nodes[0]
        .ident
        .seal(
            key3,
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "again".into(),
            },
        )
        .unwrap();
    let to_other = net.nodes[0]
        .ident
        .seal(
            net.nodes[1].ident.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "misdirected".into(),
            },
        )
        .unwrap();
    let before = net.nodes[3].delivered.len();

    // Rejected: sealed to another node's key, wrong purpose, no purpose, garbage,
    // inner destination is someone else, oversized.
    let wrong_key = crypto::seal_anonymous(key0, &hop_plain(&mine, HOP_PURPOSE)).unwrap();
    let wrong_purpose =
        crypto::seal_anonymous(key3, &hop_plain(&mine, b"pathweft/hop/v2")).unwrap();
    let no_purpose = crypto::seal_anonymous(key3, &serde_json::to_vec(&mine).unwrap()).unwrap();
    let garbage = crypto::seal_anonymous(key3, HOP_PURPOSE).unwrap();
    let wrong_dest = crypto::seal_anonymous(key3, &hop_plain(&to_other, HOP_PURPOSE)).unwrap();
    let oversized = crypto::seal_anonymous(key3, &vec![b'x'; MAX_SEALED_HOP_BYTES]).unwrap();
    assert!(oversized.len() > MAX_SEALED_HOP_BYTES);
    for bad in [
        wrong_key,
        wrong_purpose,
        no_purpose,
        garbage,
        wrong_dest,
        oversized,
    ] {
        let frame = with_sealed(&genuine, bad);
        net.input(3, Input::Frame { link: None, frame });
        net.drain();
    }
    assert_eq!(
        net.nodes[3].delivered.len(),
        before,
        "nothing was delivered"
    );

    // The oversized frame is also refused before it is even parsed on the wire.
    let too_big = with_sealed(&genuine, vec![0; MAX_SEALED_HOP_BYTES + 1]);
    assert!(too_big.to_bytes().is_err());

    // Control: the same label, with a correct box, is delivered.
    let good = crypto::seal_anonymous(key3, &hop_plain(&mine, HOP_PURPOSE)).unwrap();
    net.input(
        3,
        Input::Frame {
            link: None,
            frame: with_sealed(&genuine, good),
        },
    );
    net.drain();
    assert_eq!(net.nodes[3].delivered.last(), Some(&mine));
    assert_eq!(net.nodes[3].delivered.len(), before + 1);
}

#[test]
fn relays_forward_sealed_hops_unchanged_without_opening_them() {
    let (net, genuine) = hop_fixture();
    let Frame::Hop { sealed, .. } = &genuine else {
        panic!()
    };
    // Every relay sent the same opaque bytes on, and cannot open them.
    for relay in [1, 2] {
        let hops: Vec<&Vec<u8>> = net.nodes[relay]
            .sent
            .iter()
            .filter_map(|(_, f)| match f {
                Frame::Hop { sealed, .. } => Some(sealed),
                _ => None,
            })
            .collect();
        assert_eq!(hops, vec![sealed]);
        assert!(net.nodes[relay].ident.open_anonymous(sealed).is_err());
    }
}

#[test]
fn largest_realistic_envelopes_fit_in_a_sealed_hop_frame() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let original = a
        .seal(
            b.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "🌍".repeat(crate::MAX_TEXT_BYTES / 4),
            },
        )
        .unwrap();
    assert!(original.ciphertext.len() > 500);
    // The node builds a redelivery as a fresh envelope around the original.
    let redelivery = a
        .seal(
            b.public_key(),
            Payload::Redelivery {
                packet: original.clone(),
            },
        )
        .unwrap();
    for (name, envelope) in [("text", &original), ("redelivery", &redelivery)] {
        let sealed =
            crypto::seal_anonymous(b.public_key(), &hop_plain(envelope, HOP_PURPOSE)).unwrap();
        assert!(sealed.len() <= MAX_SEALED_HOP_BYTES, "{name}");
        let frame = Frame::Hop {
            link: Code([1; 16]),
            label: Code([2; 16]),
            dir: Direction::TowardRequester,
            hops_left: None,
            sealed,
        };
        let bytes = frame.to_bytes().unwrap();
        println!(
            "{name}: envelope {} B, frame {} B",
            serde_json::to_vec(envelope).unwrap().len(),
            bytes.len()
        );
        assert!(
            bytes.len() <= MAX_FRAME_BYTES,
            "{name} frame is {} bytes",
            bytes.len()
        );
        assert_eq!(
            parse_network_frame(&bytes).unwrap(),
            NetworkFrame::Discovery(frame)
        );
    }
    // Hop frames beyond the cap are refused at both ends of the wire.
    let worst = Frame::Hop {
        link: Code([1; 16]),
        label: Code([2; 16]),
        dir: Direction::TowardTarget,
        hops_left: None,
        sealed: vec![0xff; MAX_SEALED_HOP_BYTES],
    };
    assert!(worst.to_bytes().unwrap().len() <= MAX_FRAME_BYTES);
}

#[test]
fn base64_round_trips_and_rejects_non_canonical_input() {
    for len in 0..40_usize {
        let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let text = b64vec::encode(&data);
        assert_eq!(b64vec::decode(&text).unwrap(), data);
    }
    assert_eq!(b64vec::encode(b"Man"), "TWFu");
    assert_eq!(b64vec::encode(b"Ma"), "TWE=");
    assert_eq!(b64vec::encode(b"M"), "TQ==");
    for bad in [
        "TWF", "TWE", "T===", "TW=u", "TWE*", "TWF=\n", "TQ=A", "TWF u", "TR==", "TWF=TWFu",
    ] {
        assert!(b64vec::decode(bad).is_err(), "{bad}");
    }
}

#[test]
fn contact_asking_first_restores_reachability_after_a_counter_loss() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    net.pin(0, 2);
    net.discover(0, 2);
    let (a_id, d_id) = (net.nodes[0].id, net.nodes[2].id);
    let d_counters = net.nodes[2].d.counters();
    assert_eq!(d_counters.highest_seen[&a_id], 1);

    // A loses its counter file but keeps its identity; D keeps its state.
    net.restart(0, CounterState::default());
    net.restart(2, d_counters);
    net.advance(2_000);
    net.want(0, 2);
    net.advance(4_000);
    assert!(!net.nodes[0].d.has_route(d_id), "A is ignored by D");

    // D asks first: A has no memory of D, accepts, and both can now send.
    net.advance(30_000);
    net.want(2, 0);
    net.advance(1_000);
    assert!(net.nodes[2].d.has_route(a_id));
    assert!(net.nodes[0].d.has_route(d_id));
    let env = net.send(0, 2);
    assert_eq!(net.nodes[2].delivered.last(), Some(&env));
}

#[test]
fn datagrams_count_each_handoff_and_return_to_the_separate_route_key() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    let alias = Identity::generate().unwrap();
    let alias_key = alias.public_key();
    let target = net.nodes[2].ident.public_key();
    net.nodes[0].d.set_route_identity(target, alias);
    net.nodes[2].d.add_contact(alias_key);
    net.discover(0, 2);
    assert!(!net.nodes[2].d.has_route(net.nodes[0].id));
    assert!(net.nodes[2].d.has_route(alias_key.node_id()));

    net.input(
        0,
        Input::SendDatagram {
            destination: target.node_id(),
            bytes: vec![1],
            max_hops: 1,
        },
    );
    net.drain();
    assert!(net.nodes[2].datagrams.is_empty());

    net.input(
        0,
        Input::SendDatagram {
            destination: target.node_id(),
            bytes: vec![2],
            max_hops: 2,
        },
    );
    net.drain();
    assert_eq!(
        net.nodes[2].datagrams,
        vec![(alias_key.node_id(), vec![2], 2)]
    );
    assert!(net.nodes[1].datagrams.is_empty());

    net.input(
        2,
        Input::SendDatagram {
            destination: alias_key.node_id(),
            bytes: vec![3],
            max_hops: 3,
        },
    );
    net.drain();
    assert_eq!(net.nodes[0].datagrams, vec![(target.node_id(), vec![3], 2)]);

    net.nodes[1].d.set_relay(false);
    net.input(
        0,
        Input::SendDatagram {
            destination: target.node_id(),
            bytes: vec![4],
            max_hops: 2,
        },
    );
    net.drain();
    assert_eq!(net.nodes[2].datagrams.len(), 1);
}

#[test]
fn route_request_carries_both_requester_keys_within_the_frame_bounds() {
    let mut net = Net::simple(2);
    net.connect(0, 1, LinkKind::Lan);
    net.pin_one(0, 1);
    net.want(0, 1);
    let frame = net.nodes[0]
        .sent
        .iter()
        .find(|(_, f)| is_request(f))
        .expect("the request was sent")
        .1
        .clone();
    let Frame::RouteRequest { sealed, .. } = &frame else {
        unreachable!()
    };
    // Sealed plaintext: 64-byte public identity + 8-byte counter + auth box (24 nonce + 16 MAC
    // + 46 text) = 158 bytes, plus 48 bytes of anonymous sealed-box overhead.
    assert_eq!(sealed.len(), 64 + 8 + 86 + 48);
    assert!(sealed.len() <= MAX_SEALED_BYTES);
    let bytes = frame.to_bytes().unwrap();
    assert!(
        bytes.len() <= MAX_CONTROL_FRAME_BYTES,
        "{} bytes",
        bytes.len()
    );
    assert_eq!(
        parse_network_frame(&bytes).unwrap(),
        NetworkFrame::Discovery(frame)
    );
}

// ----- Discovery review, 23 Nov 2026 (work/security-review-discovery-2026-11-23.md) -----------
// These state the wanted behaviour and fail today, so they are ignored until a fix is approved.

/// D-1 regression (S-11). 0 = A and 2 = B are X's two neighbours; 1 = X. Someone who holds X's public
/// key (for example from its contact card) but is not pinned by X sends a request tagged for X from
/// one neighbour position and watches the other. Before the fix X forwarded nothing when the tag
/// was its own (this test failed 1 of 1), which told the observer that X was that person. A target
/// now forwards like any relay.
#[test]
fn a_request_tagged_for_a_node_is_forwarded_like_any_other() {
    let mut net = Net::simple(3);
    let (a_x, _) = net.connect(0, 1, LinkKind::Lan);
    let (x_b, _) = net.connect(1, 2, LinkKind::Lan);
    let a_code = net.nodes[0].d.link_code(a_x).unwrap();
    let x_pk = net.nodes[1].ident.public_key();
    let mut forwarded = Vec::new();
    for (i, tagged_for_x) in [(1_u8, false), (2, true)] {
        let req = Code([i; 16]);
        let tag = if tagged_for_x {
            request_tag(&x_pk, &req)
        } else {
            Code([0xAB; 16])
        };
        let before = net.nodes[1]
            .sent
            .iter()
            .filter(|(l, f)| *l == x_b && is_request(f))
            .count();
        let frame = Frame::RouteRequest {
            req,
            link: a_code,
            tag,
            sealed: vec![7; 100],
            hops_left: 6,
            cost: 0,
            powered_path: true,
        };
        net.input(1, Input::Frame { link: None, frame });
        let after = net.nodes[1]
            .sent
            .iter()
            .filter(|(l, f)| *l == x_b && is_request(f))
            .count();
        forwarded.push(after - before);
    }
    assert_eq!(forwarded[0], 1, "control: an ordinary request is forwarded");
    assert_eq!(
        forwarded[1], forwarded[0],
        "a request tagged for X must look the same from outside"
    );
}

/// D-2 regression (S-12; before the fix this failed, now real neighbours' codes are kept). Anyone who can deliver frames to X's listener can send `hello` frames with fresh codes;
/// no binding is needed. X keeps only the 16 most recent codes it heard and echoes those, so a
/// steady flood of 40 small frames a second pushes the real neighbour A out before X's next
/// (rate-limited) hello. A then cannot refresh its binding of X, which expires after 90 s, and X
/// drops out of A's discovery. Run unignored on 23 Nov: fails at 40 and 400 a second; passes at
/// 20 a second, and when the flood is exactly in step with A's hellos (a simulation artefact).
#[test]
fn a_hello_flood_from_strangers_does_not_unbind_real_neighbours() {
    const PHASE_MS: u64 = 500;
    let mut net = Net::simple(2);
    let (_, x_a) = net.connect(0, 1, LinkKind::Lan);
    net.pin(0, 1);
    net.discover(0, 1);
    let x_code = net.nodes[1].d.link_code(x_a).unwrap();
    const FLOOD_PER_TICK: usize = 2;
    // The simulation moves in 50 ms steps and X answers new hellos at most once a second. Start
    // the flood half a second out of step with A's 30 s hellos, as on a real network, rather than
    // on the same beat (where the first flood hello after X's 1 s limit would carry A's echo).
    net.advance(PHASE_MS);
    let mut n: u32 = 0;
    let end = net.now + 200_000;
    while net.now < end {
        for _ in 0..FLOOD_PER_TICK {
            n += 1;
            let mut code = [0xEE_u8; 16];
            code[..4].copy_from_slice(&n.to_be_bytes());
            let frame = Frame::Hello {
                link: Code(code),
                heard: vec![],
                powered: true,
            };
            net.input(1, Input::Frame { link: None, frame });
        }
        net.advance(50);
    }
    assert_eq!(
        net.nodes[0].d.resolve(net.now, &x_code),
        Some(net.nodes[0].links[0].0),
        "A must still recognise X's frames"
    );
}

/// D-4 regression (S-12; before the fix this failed; now a full cache makes room by dropping the oldest
/// entry of the neighbour holding the most places). Each neighbour may send 10 requests a second, and every request a relay forwards takes
/// one of 1,024 places in its request cache for 60 s. Two neighbours sending fresh requests at
/// that rate fill the cache within a minute, and the relay then refuses everyone else's requests.
#[test]
fn two_flooding_neighbours_cannot_fill_the_request_cache_for_everyone() {
    const FLOODERS: usize = 2;
    // 0 = Q (requester), 1 = R (relay), 2 = T (target), 3 and 4 = flooders.
    let mut net = Net::simple(5);
    net.connect(0, 1, LinkKind::Lan);
    net.connect(1, 2, LinkKind::Lan);
    let (f1, _) = net.connect(3, 1, LinkKind::Lan);
    let (f2, _) = net.connect(4, 1, LinkKind::Lan);
    net.pin(0, 2);
    let codes = [
        net.nodes[3].d.link_code(f1).unwrap(),
        net.nodes[4].d.link_code(f2).unwrap(),
    ];
    let mut n: u32 = 0;
    let end = net.now + 58_000;
    while net.now < end {
        // One request per flooder every 100 ms: exactly the 10 a second each is allowed.
        if net.now.is_multiple_of(100) {
            for code in codes.iter().take(FLOODERS) {
                n += 1;
                let mut req = [0x5A_u8; 16];
                req[..4].copy_from_slice(&n.to_be_bytes());
                let frame = Frame::RouteRequest {
                    req: Code(req),
                    link: *code,
                    tag: Code([9; 16]),
                    sealed: vec![7; 100],
                    hops_left: 6,
                    cost: 0,
                    powered_path: true,
                };
                net.input(1, Input::Frame { link: None, frame });
            }
        }
        net.advance(50);
    }
    // Stop, and let every rate-limit bucket refill (the cache entries live for 60 s).
    net.advance(1_500);
    net.discover(0, 2);
}

/// S-23: route identities are boxed in the map (this does not compile otherwise), so growing the
/// map never leaves their secrets in a freed table.
#[allow(dead_code)]
fn route_identities_are_boxed(discovery: &Discovery) -> &HashMap<NodeId, Box<Identity>> {
    &discovery.route_identities
}

// ---------- E-5: hop frame limits ----------

/// Queue `count` envelopes from `from` to `to` at the current instant, then deliver them all.
fn burst(net: &mut Net, from: usize, to: usize, count: usize) {
    let destination = net.nodes[to].id;
    for i in 0..count {
        let envelope = net.nodes[from]
            .ident
            .seal(
                net.nodes[to].ident.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: format!("burst {i}"),
                },
            )
            .unwrap();
        net.input(
            from,
            Input::SendEnvelope {
                destination,
                envelope,
            },
        );
    }
    net.drain();
}

/// The neighbour's request bucket at node `n`, as (tokens in thousandths, last refill).
fn request_budget(net: &Net, n: usize, link: LinkId) -> Option<(u64, u64)> {
    net.nodes[n].d.limiters.get(&link).map(|b| (b.milli, b.at))
}

fn hops_on(net: &Net, n: usize, link: LinkId, label: Code) -> usize {
    net.nodes[n]
        .sent
        .iter()
        .filter(|(l, f)| *l == link && matches!(f, Frame::Hop { label: x, .. } if *x == label))
        .count()
}

#[test]
fn a_hop_flood_on_one_path_is_bounded_and_other_paths_through_the_relay_still_deliver() {
    // 0 = Q (honest), 1 = R (relay), 2 = T (pins both), 3 = X (floods its own valid path).
    let mut net = Net::simple(4);
    net.connect(0, 1, LinkKind::Lan);
    let (r_to_t, _) = net.connect(1, 2, LinkKind::Lan);
    let (_, r_from_x) = net.connect(3, 1, LinkKind::Lan);
    net.pin(0, 2);
    net.pin(3, 2);
    net.discover(0, 2);
    net.discover(3, 2);
    let t_id = net.nodes[2].id;
    let x_label = net.nodes[3].d.routes[&t_id];
    let q_label = net.nodes[0].d.routes[&t_id];
    assert_ne!(x_label, q_label);

    // At one instant X sends five times the burst on its own path.
    let requests_before = request_budget(&net, 1, r_from_x);
    burst(&mut net, 3, 2, 5 * HOP_BURST as usize);
    assert_eq!(hops_on(&net, 1, r_to_t, x_label), HOP_BURST as usize);
    assert_eq!(net.nodes[1].d.hops_rate_limited(), 4 * HOP_BURST);
    assert_eq!(net.nodes[2].delivered.len(), HOP_BURST as usize);
    // The flood spent nothing from X's request budget at R.
    assert_eq!(request_budget(&net, 1, r_from_x), requests_before);

    // A dropped frame does not keep the label alive.
    let last_used = net.nodes[1].d.labels[&x_label].last_used;
    net.now += 1;
    burst(&mut net, 3, 2, 1);
    assert_eq!(net.nodes[1].d.labels[&x_label].last_used, last_used);

    // Q's path through the same relay and the same R-T link is untouched, at the same instant.
    let before = net.nodes[2].delivered.len();
    burst(&mut net, 0, 2, 64);
    assert_eq!(hops_on(&net, 1, r_to_t, q_label), 64);
    assert_eq!(net.nodes[2].delivered.len(), before + 64);
    assert_eq!(net.nodes[2].d.hops_rate_limited(), 0);

    // After a second the flooder gets the steady rate again, and no more.
    net.advance(1_000);
    let forwarded = hops_on(&net, 1, r_to_t, x_label);
    burst(&mut net, 3, 2, 5 * HOP_BURST as usize);
    let more = hops_on(&net, 1, r_to_t, x_label) - forwarded;
    assert!(
        (HOP_RATE_PER_SEC as usize..=HOP_RATE_PER_SEC as usize + 1).contains(&more),
        "{more} forwarded after one second"
    );
}

#[test]
fn an_honest_burst_of_a_full_outbox_and_its_receipts_passes_without_drops() {
    let mut net = Net::simple(4);
    for i in 0..3 {
        net.connect(i, i + 1, LinkKind::Lan);
    }
    net.pin(0, 3);
    net.discover(0, 3);
    net.discover(3, 0);
    // 64 messages (the outbox capacity) one way and 64 answers back, all at one instant.
    burst(&mut net, 0, 3, 64);
    burst(&mut net, 3, 0, 64);
    assert_eq!(net.nodes[3].delivered.len(), 64);
    assert_eq!(net.nodes[0].delivered.len(), 64);
    for (n, node) in net.nodes.iter().enumerate() {
        assert_eq!(node.d.hops_rate_limited(), 0, "node {n} dropped frames");
    }
}

#[test]
fn an_endpoint_opens_at_most_the_burst_of_hop_frames_on_one_label_at_once() {
    // Node 2 relays for this path, so it could inject frames on the label: node 3 opens (and
    // delivers) at most the burst of them before the box is even opened.
    let (mut net, genuine) = hop_fixture();
    let before = net.nodes[3].delivered.len();
    for _ in 0..3 * HOP_BURST {
        net.input(
            3,
            Input::Frame {
                link: None,
                frame: genuine.clone(),
            },
        );
    }
    let opened = net.nodes[3].delivered.len() - before;
    assert_eq!(opened, HOP_BURST as usize - 1, "the genuine frame used one");
    assert_eq!(
        net.nodes[3].d.hops_rate_limited(),
        3 * HOP_BURST - opened as u64
    );
}

#[test]
fn hop_frames_on_unknown_labels_get_a_bounded_number_of_errors() {
    let mut net = Net::simple(2);
    let (x_link, r_from_x) = net.connect(0, 1, LinkKind::Lan);
    let xcode = net.nodes[0].d.link_code(x_link).unwrap();
    let errors_before = net.count_sent(1, |f| matches!(f, Frame::RouteError { .. }));
    let requests_before = request_budget(&net, 1, r_from_x);
    for i in 0..200_u32 {
        let mut label = [0xE5_u8; 16];
        label[..4].copy_from_slice(&i.to_be_bytes());
        let frame = Frame::Hop {
            link: xcode,
            label: Code(label),
            dir: Direction::TowardTarget,
            hops_left: None,
            sealed: vec![1; 64],
        };
        net.input(1, Input::Frame { link: None, frame });
    }
    let errors = net.count_sent(1, |f| matches!(f, Frame::RouteError { .. })) - errors_before;
    assert_eq!(errors, UNKNOWN_LABEL_ERROR_BURST as usize);
    // Separate from the request budget.
    assert_eq!(request_budget(&net, 1, r_from_x), requests_before);
    // The answers come back at the steady rate.
    net.advance(1_000);
    let before = net.count_sent(1, |f| matches!(f, Frame::RouteError { .. }));
    for i in 0..200_u32 {
        let mut label = [0xE6_u8; 16];
        label[..4].copy_from_slice(&i.to_be_bytes());
        let frame = Frame::Hop {
            link: xcode,
            label: Code(label),
            dir: Direction::TowardTarget,
            hops_left: None,
            sealed: vec![1; 64],
        };
        net.input(1, Input::Frame { link: None, frame });
    }
    let more = net.count_sent(1, |f| matches!(f, Frame::RouteError { .. })) - before;
    assert!(
        (UNKNOWN_LABEL_ERRORS_PER_SEC as usize..=UNKNOWN_LABEL_ERRORS_PER_SEC as usize + 1)
            .contains(&more),
        "{more} errors after one second"
    );
}

#[test]
fn the_length_of_a_path_is_the_fewest_links_that_cost_as_much() {
    let phones = [(0, 1), (6, 2), (12, 3), (18, 4), (24, 5)];
    let powered_relays = [(4, 2), (8, 3)];
    let with_lan_links = [(1, 2), (2, 3), (3, 2), (7, 3)];
    let nonsense = [(1_000, 8), (u32::MAX, 8)];
    let all = [&phones[..], &powered_relays, &with_lan_links, &nonsense].concat();
    for (rest, links) in all {
        assert_eq!(fewest_links(rest), links, "{rest}");
    }
}

/// D-56: who asked for a path knows how long it is, because it knows what its request started with.
/// The other end finds it out by looking itself. Then both know it.
#[test]
fn both_ends_find_out_how_long_their_path_is() {
    for links in 1..=4_u8 {
        let last = usize::from(links);
        let mut net = Net::new(&vec![(true, false); last + 1]); // Phones run on their batteries.
        net.pin(0, last);
        for n in 0..last {
            net.connect(n, n + 1, LinkKind::Ble);
        }
        net.advance(1_000);
        net.discover(0, last);
        let path = net.path(0, last);
        assert_eq!((path.hops, path.kind), ((links, links), LinkKind::Ble));
        let (fewest, most) = net.path(last, 0).hops;
        assert!(
            (fewest..=most).contains(&links),
            "{fewest} to {most}, not {links}"
        );
        for _ in 0..5 {
            for (n, to) in [(last, 0), (0, last)] {
                net.look(n, to);
                net.advance(1_000);
                assert!(net.path(n, to).length_is_known());
                let path = net.path(to, n);
                assert_eq!(path.hops, (links, links), "node {to} still knows it");
            }
        }
        let envelope = net.send(0, last);
        assert_eq!(net.nodes[last].delivered, [envelope]);
    }
}

/// D-56: with two equally good ways the question of the other end can come in on the other one.
/// The length is still the same.
#[test]
fn two_equally_good_ways_do_not_make_the_length_unknown() {
    let mut net = Net::new(&[(true, false); 4]);
    net.pin(0, 3);
    for (a, b) in [(0, 1), (0, 2), (1, 3), (2, 3)] {
        net.connect(a, b, LinkKind::Ble);
    }
    net.advance(1_000);
    net.discover(0, 3);
    let mut first_links = HashSet::new();
    for round in 0..6 {
        let relay = 1 + round % 2;
        net.cut(3, relay); // So the question takes the other one.
        net.look(3, 0);
        net.advance(1_000);
        net.heal(3, relay);
        first_links.insert(net.path(0, 3).link);
        assert_eq!((net.path(0, 3).hops, net.path(3, 0).hops), ((2, 2), (2, 2)));
    }
    assert_eq!(first_links.len(), 2, "both ways were used");
}

/// D-56: looking again and again for somebody who is away costs no more than trying to send to them.
#[test]
fn looking_keeps_to_the_pauses_between_searches() {
    let mut net = Net::simple(3);
    net.pin(0, 2);
    net.connect(0, 1, LinkKind::Ble);
    net.look(0, 2);
    assert!(net.nodes[0].d.is_searching(net.nodes[2].id));
    for _ in 0..180 {
        net.look(0, 2);
        net.advance(1_000);
    }
    net.advance(DISCOVERY_TIMEOUT_MS);
    assert!(!net.nodes[0].d.is_searching(net.nodes[2].id));
    let searches = net.count_sent(0, is_request);
    assert!((8..=10).contains(&searches), "{searches} searches");
    net.connect(1, 2, LinkKind::Ble);
    net.advance(31_000);
    net.look(0, 2);
    net.advance(1_000);
    net.path(0, 2);
    net.disconnect(0, LinkId(0));
    assert_eq!(net.nodes[0].d.path(net.nodes[2].id), None);
}

/// D-56: from the moment of its answer a contact sends on the new label, also when the answer takes
/// longer than a search waits, or when the search has begun anew meanwhile. So such an answer
/// counts, too. Otherwise a question about a path that works would break it.
#[test]
fn a_late_answer_counts() {
    for new_neighbour in [false, true] {
        let mut net = Net::simple(4);
        net.pin(0, 2);
        net.connect(0, 1, LinkKind::Ble);
        net.connect(1, 2, LinkKind::Ble);
        net.advance(1_000);
        net.discover(2, 0);
        let label = |net: &Net, n: usize, to: usize| net.nodes[n].d.routes[&net.nodes[to].id];
        let before = label(&net, 0, 2);
        net.delay_ms = if new_neighbour { 400 } else { 1_000 }; // Over two links and back.
        net.look(0, 2);
        if new_neighbour {
            net.connect(0, 3, LinkKind::Ble);
            net.advance(1_200);
        } else {
            net.advance(DISCOVERY_TIMEOUT_MS + 100);
        }
        assert!(!net.nodes[0].d.is_searching(net.nodes[2].id));
        assert_eq!(label(&net, 0, 2), before, "the answer is not here yet");
        net.advance(1_500);
        assert_ne!(label(&net, 0, 2), before);
        assert_eq!(label(&net, 0, 2), label(&net, 2, 0), "both use the new one");
        assert_eq!(net.path(0, 2).hops, (2, 2));
        for (from, to) in [(0, 2), (2, 0)] {
            let envelope = net.send(from, to);
            net.advance(2_100);
            assert_eq!(net.nodes[to].delivered, [envelope]);
        }
    }
}

/// D-56: an answer is forgotten together with its request, and when a later request was answered.
#[test]
fn an_answer_that_is_too_old_does_not_count() {
    let mut net = Net::simple(3);
    net.pin(0, 2);
    net.connect(0, 1, LinkKind::Ble);
    net.connect(1, 2, LinkKind::Ble);
    net.advance(1_000);
    net.look(0, 2);
    net.advance(TARGET_WAIT_MS - 50);
    let way_back = net.peers.remove(&(1, LinkId(0))).unwrap();
    net.advance(1_000);
    let is_answer = |(_, frame): &&(LinkId, Frame)| is_reply(frame);
    let late = net.nodes[1].sent.iter().find(is_answer).cloned().unwrap();
    net.peers.insert((1, LinkId(0)), way_back);
    net.advance(DISCOVERY_TIMEOUT_MS);
    let arrives = |net: &mut Net| {
        let (_, frame) = late.clone();
        let link = Some(LinkId(0));
        net.input(0, Input::Frame { link, frame });
    };
    net.discover(0, 2);
    let label = net.nodes[0].d.routes[&net.nodes[2].id];
    arrives(&mut net);
    assert_eq!(net.nodes[0].d.routes[&net.nodes[2].id], label);
    net.advance(REQUEST_CACHE_TTL_MS + SWEEP_INTERVAL_MS);
    assert!(net.nodes[0].d.pending.is_empty());
}

/// D-56: a question about the length of a path can stay without an answer. The path is still good,
/// and if it breaks, the search for a new one starts at once.
#[test]
fn an_unanswered_look_does_not_hold_back_the_next_search() {
    let mut net = Net::simple(3);
    net.pin(0, 2);
    net.connect(0, 1, LinkKind::Ble);
    net.connect(1, 2, LinkKind::Ble);
    net.advance(1_000);
    net.discover(2, 0); // Node 0 does not know how long the path is.
    assert!(!net.path(0, 2).length_is_known());
    let peer = net.peers.remove(&(1, LinkId(1))).unwrap(); // Nothing gets to node 2 any more.
    for _ in 0..5 {
        net.look(0, 2);
        net.advance(DISCOVERY_TIMEOUT_MS + 100);
    }
    assert_eq!(net.nodes[0].failed, [], "there is a path");
    net.peers.insert((1, LinkId(1)), peer);
    net.nodes[0].d.labels.clear(); // The path breaks.
    net.advance(1_000);
    net.discover(0, 2);
    assert_eq!(net.path(0, 2).hops, (2, 2));
}

/// E-18: two phones on one Wi-Fi that also have a Bluetooth link use the Wi-Fi link, whichever
/// came first. Both links bind and the search picks the cheaper path.
#[test]
fn wifi_is_preferred_over_bluetooth_to_the_same_neighbour() {
    for wifi_first in [false, true] {
        let mut net = Net::simple(2);
        let (ble, lan) = if wifi_first {
            let lan = net.connect(0, 1, LinkKind::Lan);
            (net.connect(0, 1, LinkKind::Ble), lan)
        } else {
            let ble = net.connect(0, 1, LinkKind::Ble);
            (ble, net.connect(0, 1, LinkKind::Lan))
        };
        // Both sides greet on every link before anyone searches.
        net.advance(31_000);
        for node in &net.nodes {
            assert_eq!(node.d.bound_links(net.now).len(), 2);
        }
        net.pin(0, 1);
        net.discover(0, 1);
        let path = net.path(0, 1);
        assert_eq!(path.kind, LinkKind::Lan, "wifi_first {wifi_first}");
        assert_eq!(path.link, lan.0, "wifi_first {wifi_first}");
        // The answer went back over Wi-Fi too, and a message goes over it.
        let before = net.nodes[0].sent.len();
        let env = net.send(0, 1);
        assert_eq!(net.nodes[1].delivered, vec![env]);
        assert!(
            net.nodes[0].sent[before..]
                .iter()
                .all(|(link, _)| *link == lan.0 && *link != ble.0),
            "wifi_first {wifi_first}"
        );
        // Without Wi-Fi the Bluetooth link carries it again.
        net.disconnect(0, lan.0);
        net.advance(31_000);
        net.discover(0, 1);
        assert_eq!(
            net.path(0, 1).kind,
            LinkKind::Ble,
            "wifi_first {wifi_first}"
        );
    }
}

/// E-18: when the Wi-Fi link to a neighbour ends at both ends, the Bluetooth link to it carries
/// the next search using the existing Bluetooth binding.
#[test]
fn bluetooth_takes_over_at_once_when_the_wifi_link_ends() {
    let mut net = Net::simple(2);
    net.connect(0, 1, LinkKind::Ble);
    let (lan, _) = net.connect(0, 1, LinkKind::Lan);
    net.advance(31_000);
    net.pin(0, 1);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).kind, LinkKind::Lan);
    let hellos = |net: &Net, n: usize| net.count_sent(n, |f| matches!(f, Frame::Hello { .. }));
    let before = [hellos(&net, 0), hellos(&net, 1)];
    net.disconnect(0, lan);
    net.advance(1_000);
    // Losing Wi-Fi needs no extra greetings on the remaining link.
    assert_eq!([hellos(&net, 0), hellos(&net, 1)], before);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).kind, LinkKind::Ble);
    let env = net.send(0, 1);
    assert!(net.nodes[1].delivered.contains(&env));
}

#[test]
fn direct_wifi_is_preferred_over_bluetooth_and_after_lan() {
    for wifi_first in [false, true] {
        let mut net = Net::simple(2);
        let (ble, dw) = if wifi_first {
            let dw = net.connect(0, 1, LinkKind::DirectWifi);
            (net.connect(0, 1, LinkKind::Ble), dw)
        } else {
            let ble = net.connect(0, 1, LinkKind::Ble);
            (ble, net.connect(0, 1, LinkKind::DirectWifi))
        };
        net.advance(31_000);
        for node in &net.nodes {
            assert_eq!(node.d.bound_links(net.now).len(), 2);
        }
        net.pin(0, 1);
        net.discover(0, 1);
        let path = net.path(0, 1);
        assert_eq!(path.kind, LinkKind::DirectWifi, "wifi_first {wifi_first}");
        assert_eq!(path.link, dw.0, "wifi_first {wifi_first}");
        let before = net.nodes[0].sent.len();
        let env = net.send(0, 1);
        assert_eq!(net.nodes[1].delivered, vec![env]);
        assert!(
            net.nodes[0].sent[before..]
                .iter()
                .all(|(link, _)| *link == dw.0 && *link != ble.0),
            "wifi_first {wifi_first}"
        );
        // Same-router LAN (cost 1) is preferred over DirectWifi (cost 2) when looking again,
        // and failover steps cleanly down LAN -> DirectWifi -> Ble.
        let (lan, _) = net.connect(0, 1, LinkKind::Lan);
        net.advance(31_000);
        net.look(0, 1);
        net.advance(1_000);
        assert_eq!(net.path(0, 1).kind, LinkKind::Lan);
        assert_eq!(net.path(0, 1).link, lan);
        // Drop LAN -> DirectWifi; drop DirectWifi -> Ble.
        net.disconnect(0, lan);
        net.advance(1_000);
        net.discover(0, 1);
        assert_eq!(net.path(0, 1).kind, LinkKind::DirectWifi);
        net.disconnect(0, dw.0);
        net.advance(1_000);
        net.discover(0, 1);
        assert_eq!(net.path(0, 1).kind, LinkKind::Ble);
    }
}

#[test]
fn two_direct_wifi_links_to_same_neighbour_deduplicate_to_one() {
    let mut net = Net::simple(2);
    let (a, _) = net.connect(0, 1, LinkKind::DirectWifi);
    net.advance(50);
    let (b, _) = net.connect(1, 0, LinkKind::DirectWifi);
    net.advance(CLOSE_TWIN_MS + 50);
    assert_eq!(net.nodes[0].same, [vec![a, b]]);
    let closed = net.close_links();
    assert_eq!(closed, 1);
    net.advance(1_000);
    assert_eq!(net.nodes[0].d.bound_links(net.now).len(), 1);
    assert_eq!(net.nodes[1].d.bound_links(net.now).len(), 1);
}

#[test]
fn ble_and_direct_wifi_to_same_neighbour_both_stay_and_direct_wifi_is_preferred() {
    let mut net = Net::simple(2);
    let (ble, _) = net.connect(0, 1, LinkKind::Ble);
    let (dw, _) = net.connect(1, 0, LinkKind::DirectWifi);
    net.advance(CLOSE_TWIN_MS * 3 + 31_000);
    assert_eq!(net.close_links(), 0);
    for node in &net.nodes {
        assert!(node.same.is_empty());
        assert!(node.closes.is_empty());
        assert_eq!(node.d.bound_links(net.now).len(), 2);
    }
    net.pin(0, 1);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).kind, LinkKind::DirectWifi);
    assert_eq!(net.path(0, 1).link, dw);
    let env1 = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered, vec![env1.clone()]);
    // Dropping DirectWifi leaves Ble intact and takes over cleanly.
    net.disconnect(0, dw);
    net.advance(1_000);
    net.discover(0, 1);
    assert_eq!(net.path(0, 1).kind, LinkKind::Ble);
    assert_eq!(net.path(0, 1).link, ble);
    let env2 = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered, vec![env1, env2]);
}

// ---------- links that stop carrying one direction without closing (F1) ----------

/// Two phones with one Bluetooth link, which node 0 dialled.
fn bluetooth_pair() -> (Net, LinkId, LinkId) {
    let mut net = Net::simple(2);
    let (a, b) = net.connect(0, 1, LinkKind::Ble);
    assert_eq!(net.run(60_000), 0);
    assert_eq!((net.neighbours(0), net.neighbours(1)), (1, 1));
    (net, a, b)
}

#[test]
fn a_link_dead_in_one_direction_is_closed_at_both_ends() {
    // Node 0 dialled: its direction and the other one.
    for dead in [0, 1] {
        let (mut net, a, b) = bluetooth_pair();
        net.mute.insert((dead, [a, b][dead]));
        assert_eq!(
            net.run(75_000),
            0,
            "not before two greetings are long overdue"
        );
        // The end that hears nothing closes first; its close reaches the other end here.
        net.run(75_000);
        assert_eq!(net.links_of(0), [], "dead from {dead}");
        assert_eq!(net.links_of(1), [], "dead from {dead}");
    }
}

#[test]
fn a_dead_link_gives_way_to_a_second_good_one() {
    // Which direction of the old link is dead, which link has the smaller handshake, and how long
    // after the failure the second link opens: at once (while echoes still live) or much later.
    for dead in [0, 1] {
        for new_is_smaller in [false, true] {
            for after in [2_000, 40_000, 80_000, 200_000] {
                for new_dialler in [0, 1] {
                    let case = format!("{dead} {new_is_smaller} {after} {new_dialler}");
                    let (mut net, a, b) = bluetooth_pair();
                    net.mute.insert((dead, [a, b][dead]));
                    net.run(after);
                    if new_is_smaller {
                        net.next_handshake = 1;
                    }
                    let other = 1 - new_dialler;
                    let (from, to) = net.connect(new_dialler, other, LinkKind::Ble);
                    let good = if new_dialler == 0 {
                        [from, to]
                    } else {
                        [to, from]
                    };
                    net.close_links();
                    net.run(300_000);
                    assert_eq!(net.links_of(0), [good[0]], "{case}");
                    assert_eq!(net.links_of(1), [good[1]], "{case}");
                    assert_eq!((net.neighbours(0), net.neighbours(1)), (1, 1), "{case}");
                }
            }
        }
    }
}

#[test]
fn a_link_that_never_carried_our_greetings_is_closed_by_who_hears_them_lack_us() {
    let mut net = Net::simple(2);
    net.mute.insert((0, LinkId(0)));
    net.connect(0, 1, LinkKind::Ble);
    net.advance(200_000);
    // Node 0 hears greetings that never echo it. Node 1 never heard one, so it cannot tell
    // whether this neighbour greets at all.
    assert!(!net.nodes[0].closes.is_empty());
    assert_eq!(net.nodes[1].closes, []);
}

#[test]
fn an_answer_on_the_other_link_closes_no_second_link() {
    for on_asked_link in [false, true] {
        let (mut net, stays, _) = bluetooth_pair();
        let (other, _) = net.connect(0, 1, LinkKind::Ble);
        // Both links are kept, as if the second one had not been closed yet.
        net.advance(100);
        net.nodes[0].closes.clear();
        for l in net.nodes[0].d.links.values_mut() {
            l.close_at = None;
        }
        // Node 1 falls quiet, and node 0 asks it on the link that stays.
        net.paused.insert(1);
        net.advance(QUIET_ASK_MS + 1_000);
        let label = net.nodes[0].d.links[&stays].question.expect("asked");
        let answer = Frame::RouteError {
            link: Code([0; 16]),
            label,
        };
        let link = Some(if on_asked_link { stays } else { other });
        net.input(
            0,
            Input::Frame {
                link,
                frame: answer,
            },
        );
        let closing = net.nodes[0].d.links[&other].close_at.is_some();
        assert_eq!(closing, on_asked_link);
    }
}

#[test]
fn an_end_whose_greetings_are_lost_closes_by_itself() {
    // The other end closes nothing, as if it ran an earlier version: by the missing echo.
    for dead in [0, 1] {
        let (mut net, a, b) = bluetooth_pair();
        net.nodes[1 - dead].d.before_silence_rules = true;
        net.mute.insert((dead, [a, b][dead]));
        // The echo lasts 90 s, then greetings without it have to come for 180 s.
        assert_eq!(net.run(250_000), 0, "{dead}");
        net.run(100_000);
        assert_eq!(net.links_of(dead), [], "{dead}");
    }
}

#[test]
fn an_end_that_hears_nothing_closes_beside_an_earlier_version() {
    for dead in [0, 1] {
        let (mut net, a, b) = bluetooth_pair();
        net.nodes[dead].d.before_silence_rules = true;
        net.mute.insert((dead, [a, b][dead]));
        net.run(150_000);
        assert_eq!(net.links_of(1 - dead), [], "{dead}");
    }
}

#[test]
fn an_earlier_version_neighbour_keeps_its_link_also_while_it_sleeps() {
    for old in [0, 1] {
        let (mut net, ..) = bluetooth_pair();
        net.nodes[old].d.before_silence_rules = true;
        let mut closed = net.run(3_600_000);
        net.asleep.insert(old);
        closed += net.run(3_600_000);
        net.asleep = [1 - old].into();
        closed += net.run(3_600_000);
        net.asleep.clear();
        closed += net.run(600_000);
        assert_eq!(closed, 0, "{old}");
        assert_eq!((net.neighbours(0), net.neighbours(1)), (1, 1));
    }
}

#[test]
fn what_the_engine_does_not_read_is_no_silence_either() {
    let (mut net, a, b) = bluetooth_pair();
    net.mute.insert((1, b));
    for _ in 0..300 {
        net.nodes[0].d.arrived(net.now, a);
        net.advance(1_000);
    }
    assert_eq!(net.nodes[0].closes, []);
}

#[test]
fn an_answer_shows_that_we_are_heard_whatever_the_greetings_say() {
    let (mut net, a, b) = bluetooth_pair();
    let code = net.nodes[1].d.link_code(b).unwrap();
    net.lose_greetings.insert((1, b));
    for _ in 0..20 {
        let frame = Frame::Hello {
            link: code,
            heard: Vec::new(),
            powered: true,
        };
        net.input(
            0,
            Input::Frame {
                link: Some(a),
                frame,
            },
        );
        assert_eq!(net.run(30_000), 0);
    }
}

#[test]
fn a_neighbour_that_floods_cannot_get_a_link_to_somebody_else_closed() {
    let mut net = Net::simple(3);
    net.connect(0, 1, LinkKind::Ble);
    let (to_flooder, _) = net.connect(1, 2, LinkKind::Ble);
    net.advance(60_000);
    let own = net.nodes[1].d.link_code(to_flooder).unwrap();
    for round in 0..60_u8 {
        // Codes that all bind, so that they push everybody else out of the list.
        for i in 0..2 * MAX_HEARD as u8 {
            let code = Code([round.wrapping_mul(40).wrapping_add(i); 16]);
            let frame = Frame::Hello {
                link: code,
                heard: vec![echo(&own, &code)],
                powered: true,
            };
            net.input(
                1,
                Input::Frame {
                    link: Some(to_flooder),
                    frame,
                },
            );
        }
        net.advance(20_000);
        assert_eq!(net.nodes[0].closes, [], "round {round}");
        assert_eq!(net.nodes[1].closes, [], "round {round}");
    }
}

#[test]
fn one_dead_link_in_a_room_closes_and_the_others_stay() {
    let mut net = Net::simple(4);
    let mut first = None;
    for a in 0..4 {
        for b in a + 1..4 {
            let links = net.connect(a, b, LinkKind::Ble);
            first.get_or_insert(links);
        }
    }
    net.run(60_000);
    net.mute.insert((0, first.unwrap().0));
    assert_eq!(net.run(1_800_000), 1);
    for (n, linked) in [2, 2, 3, 3].into_iter().enumerate() {
        assert_eq!(net.links_of(n).len(), linked, "phone {n}");
        assert_eq!(net.neighbours(n), linked, "phone {n}");
    }
}

/// The neighbour must know our code to answer, also when we have long forgotten its greeting.
#[test]
fn a_question_echoes_the_neighbour_that_fell_quiet() {
    let (mut net, a, b) = bluetooth_pair();
    let ours = net.nodes[0].d.link_code(a).unwrap();
    let theirs = net.nodes[1].d.link_code(b).unwrap();
    net.mute.insert((1, b));
    net.advance(100_000);
    let sent = &net.nodes[0].sent;
    let question = sent
        .iter()
        .rposition(|(_, f)| matches!(f, Frame::Hop { .. }))
        .unwrap();
    let Frame::Hello { heard, .. } = &sent[question - 1].1 else {
        panic!("a greeting goes before the question");
    };
    assert!(heard.contains(&echo(&theirs, &ours)));
}

#[test]
fn a_healthy_link_asks_nothing_and_is_never_closed() {
    let (mut net, ..) = bluetooth_pair();
    assert_eq!(net.run(3 * 3_600_000), 0);
    for n in 0..2 {
        assert_eq!(net.count_sent(n, |f| matches!(f, Frame::Hop { .. })), 0);
        assert_eq!(net.neighbours(n), 1);
    }
}

#[test]
fn sleeping_phones_keep_their_links() {
    let (mut net, ..) = bluetooth_pair();
    let mut closed = 0;
    for _ in 0..6 {
        // One sleeps and the other is awake, the other way round, both sleep, both are awake.
        for sleeping in [vec![1], vec![0], vec![0, 1], vec![]] {
            net.asleep = sleeping.into_iter().collect();
            closed += net.run(600_000);
        }
    }
    assert_eq!(closed, 0);
    net.run(120_000);
    assert_eq!((net.neighbours(0), net.neighbours(1)), (1, 1));
    // The sleeper was quiet long enough to be asked, and it answered.
    for n in 0..2 {
        assert!(net.count_sent(n, |f| matches!(f, Frame::Hop { .. })) > 0);
        assert!(net.count_sent(n, |f| matches!(f, Frame::RouteError { .. })) > 0);
    }
}

#[test]
fn a_phone_that_wakes_only_now_and_then_keeps_its_link() {
    for sleeper in [0, 1] {
        for (asleep, awake) in [(97_000, 3_000), (300_000, 20_000), (100_000, 70_000)] {
            let (mut net, ..) = bluetooth_pair();
            for _ in 0..30 {
                net.asleep.insert(sleeper);
                assert_eq!(net.run(asleep), 0, "{sleeper} {asleep}");
                net.asleep.clear();
                assert_eq!(net.run(awake), 0, "{sleeper} {awake}");
            }
        }
    }
}

#[test]
fn lost_greetings_do_not_close_a_link() {
    let (mut net, a, b) = bluetooth_pair();
    for round in 0..120 {
        // Two greetings in a row are lost, first one way, then the other, then both.
        let lost: &[(usize, LinkId)] = match round % 3 {
            0 => &[(0, a)],
            1 => &[(1, b)],
            _ => &[(0, a), (1, b)],
        };
        net.lose_greetings.extend(lost);
        assert_eq!(net.run(60_000), 0, "round {round}");
        net.lose_greetings.clear();
        assert_eq!(net.run(45_000), 0, "round {round}");
    }
}

#[test]
fn a_stopped_process_reads_what_waited_before_it_judges() {
    let (mut net, ..) = bluetooth_pair();
    net.paused.insert(1);
    net.advance(1_200_000);
    net.nodes[1].closes.clear();
    net.resume(1);
    net.advance(60_000);
    assert_eq!(net.nodes[1].closes, []);

    // The whole computer stood still.
    let (mut net, ..) = bluetooth_pair();
    net.paused.extend([0, 1]);
    net.advance(1_200_000);
    net.resume(0);
    net.resume(1);
    assert_eq!(net.run(120_000), 0);
}

#[test]
fn a_neighbour_that_never_greets_is_left_alone() {
    // Its discovery is off: it sends nothing that this engine sees.
    let mut net = Net::simple(2);
    net.mute.insert((1, LinkId(0)));
    net.connect(0, 1, LinkKind::Ble);
    net.advance(3_600_000);
    assert_eq!(net.nodes[0].closes, []);
}

#[test]
fn a_full_greeting_without_our_echo_proves_nothing() {
    for (entries, closes) in [(MAX_HEARD, false), (MAX_HEARD - 1, true)] {
        let (mut net, a, b) = bluetooth_pair();
        let code = net.nodes[1].d.link_code(b).unwrap();
        net.mute.insert((1, b));
        for round in 0..20_u8 {
            let heard = (0..entries).map(|i| Code([round ^ i as u8; 16])).collect();
            let frame = Frame::Hello {
                link: code,
                heard,
                powered: true,
            };
            net.input(
                0,
                Input::Frame {
                    link: Some(a),
                    frame,
                },
            );
            net.advance(30_000);
        }
        assert_eq!(!net.nodes[0].closes.is_empty(), closes, "{entries}");
    }
}

#[test]
fn links_that_are_not_bluetooth_links_of_an_adapter_are_never_closed_for_silence() {
    for kind in [LinkKind::Lan, LinkKind::DirectWifi, LinkKind::Other] {
        let mut net = Net::simple(2);
        let (a, _) = net.connect(0, 1, kind);
        net.run(60_000);
        net.mute.insert((0, a));
        assert_eq!(net.run(600_000), 0, "{kind:?}");
    }
    // A Bluetooth route without a handshake of its own.
    let mut net = Net::simple(2);
    net.handshakes.clear();
    let (a, b) = (LinkId(0), LinkId(0));
    net.peers.insert((0, a), (1, b));
    net.peers.insert((1, b), (0, a));
    net.link_up(0, a, LinkKind::Ble);
    net.handshakes.clear();
    net.link_up(1, b, LinkKind::Ble);
    net.drain();
    net.run(60_000);
    net.mute.insert((0, a));
    assert_eq!(net.run(600_000), 0);
}

#[test]
fn full_rooms_stay_linked_while_phones_sleep_and_wake() {
    for size in [4, 6] {
        let mut net = Net::simple(size);
        for a in 0..size {
            for b in a + 1..size {
                net.connect(a, b, LinkKind::Ble);
            }
        }
        net.run(60_000);
        for round in 0..3 * size {
            net.asleep = [round % size, (round + 1) % size].into();
            assert_eq!(net.run(400_000), 0, "{size} phones, round {round}");
        }
        net.asleep.clear();
        assert_eq!(net.run(200_000), 0);
        for n in 0..size {
            assert_eq!(net.neighbours(n), size - 1, "{size} phones, phone {n}");
        }
    }
}

/// A7 (review fix): the greet-back that teaches a neighbour our code after an
/// unattributed greeting is limited per link. A neighbour cycling fresh codes every
/// 100 ms must not be able to force a greeting flood (the ordinary new-neighbour
/// reply is separately limited to one per second, so a handful is allowed).
#[test]
fn greet_back_per_link_is_limited_when_codes_cycle() {
    let mut net = Net::simple(2);
    let (la, _lb) = net.connect(0, 1, LinkKind::Lan);
    net.advance(2_000);
    let own = net.nodes[0].d.link_code(la).unwrap();
    let mut hellos = 0;
    for i in 0..20u8 {
        let code = Code([i + 40; 16]);
        let now = net.now + u64::from(i) * 100;
        let outs = net.nodes[0].d.handle(
            now,
            Input::Frame {
                link: None,
                frame: Frame::Hello {
                    link: code,
                    heard: vec![echo(&own, &code)],
                    powered: true,
                },
            },
        );
        hellos += outs
            .iter()
            .filter(|o| {
                matches!(
                    o,
                    Output::Send {
                        frame: Frame::Hello { .. },
                        ..
                    }
                )
            })
            .count();
    }
    assert!(
        hellos <= 4,
        "greet-backs flooded by cycling codes: {hellos} in 2 s"
    );
}

/// Item 3b (third review): the greet-back that records `theirs` for an
/// unattributed greeting runs only with Nearby enabled. With it off, no
/// `theirs` is recorded there and no extra greeting goes out (the pre-Nearby
/// behaviour); with it on, the reply names the neighbour at once.
#[test]
fn greet_back_only_when_nearby_enabled() {
    let mut net = Net::simple(3);
    let (la, _lb) = net.connect(0, 1, LinkKind::Lan);
    let (lc, _ld) = net.connect(0, 2, LinkKind::Lan);
    net.advance(2_000);
    let d = &mut net.nodes[0].d;
    let own_a = d.link_code(la).unwrap();
    let own_c = d.link_code(lc).unwrap();
    let code = Code([77; 16]);
    let hello = |heard: Vec<Code>| Input::Frame {
        link: None,
        frame: Frame::Hello {
            link: code,
            heard,
            powered: true,
        },
    };
    // An unattributed greeting echoing link C binds the code there; a second
    // one (no longer new) is where the greet-back would fire.
    let now = net.now;
    let _ = own_a;
    d.handle(now, hello(vec![echo(&own_c, &code)]));
    let outs = d.handle(now + 100, hello(vec![echo(&own_c, &code)]));
    let greeted_c = outs
        .iter()
        .any(|o| matches!(o, Output::Send { link, frame: Frame::Hello { .. }, .. } if *link == lc));
    assert_ne!(
        d.peer_code(lc),
        Some(code),
        "with Nearby off, unattributed greet-back must not set theirs"
    );
    assert!(
        !greeted_c,
        "with Nearby off, no greet-back greeting may be sent"
    );

    // With Nearby enabled, the same greeting records theirs and greets at once.
    d.set_nearby_enabled(true);
    let outs = d.handle(now + 200, hello(vec![echo(&own_c, &code)]));
    assert_eq!(d.peer_code(lc), Some(code));
    assert!(
        outs.iter().any(|o| {
            matches!(o, Output::Send { link, frame: Frame::Hello { .. }, .. } if *link == lc)
        }),
        "with Nearby enabled, the greet-back greeting must go out at once"
    );
}

/// What an engine with Nearby off puts out for a fixed script: a second engine as a
/// neighbour, a neighbour that signs its greetings for Nearby, greetings with no known
/// arrival link, and a link that comes again.
/// No route search: its sealed part takes libsodium's own randomness. Everything random comes from `TestRng`.
fn nearby_off_transcript() -> String {
    use std::fmt::Write as _;
    let identity = |seed| Identity::from_seed([seed; 32]).unwrap();
    let (me, other) = (identity(1), identity(2));
    let engine = |own: &Identity, contact: &Identity, seed| {
        Discovery::new(
            own,
            [contact.public_key()],
            true,
            true,
            Default::default(),
            Box::new(TestRng(seed)),
        )
        .unwrap()
    };
    let mut a = engine(&me, &other, 11);
    let mut b = engine(&other, &me, 22);
    let (l0, l1, l2) = (LinkId(0), LinkId(1), LinkId(2));
    let mut log = String::new();
    let mut to_a: Vec<Input> = vec![
        Input::LinkUp {
            link: l0,
            kind: LinkKind::Lan,
            handshake: None,
        },
        Input::LinkUp {
            link: l1,
            kind: LinkKind::Ble,
            handshake: Some(Handshake {
                binding: LinkBinding::for_test(5),
                dialled: true,
            }),
        },
        Input::LinkUp {
            link: l2,
            kind: LinkKind::Lan,
            handshake: None,
        },
    ];
    let mut to_b: Vec<Input> = vec![Input::LinkUp {
        link: l0,
        kind: LinkKind::Lan,
        handshake: None,
    }];
    let (signing, unattributed) = (Code([31; 16]), Code([32; 16]));
    for step in 0..1_200u64 {
        let now = 1_000 + step * 100;
        // The neighbour that signs for Nearby, on the radio link.
        if step % 50 == 3
            && let Some(own) = a.link_code(l1)
        {
            to_a.push(Input::Frame {
                link: Some(l1),
                frame: Frame::Hello {
                    link: signing,
                    heard: vec![
                        crate::nearby::capability_echo(signing, own),
                        echo(&own, &signing),
                    ],
                    powered: true,
                },
            });
        }
        // Greetings whose arrival link the node does not know.
        if step % 70 == 7 {
            let own = a.link_code(l2).unwrap();
            to_a.push(Input::Frame {
                link: None,
                frame: Frame::Hello {
                    link: unattributed,
                    heard: vec![
                        crate::nearby::capability_echo(unattributed, own),
                        echo(&own, &unattributed),
                    ],
                    powered: true,
                },
            });
        }
        // The radio link goes and comes again.
        if step == 800 {
            to_a.push(Input::LinkDown { link: l1 });
        }
        if step == 850 {
            to_a.push(Input::LinkUp {
                link: l1,
                kind: LinkKind::Ble,
                handshake: Some(Handshake {
                    binding: LinkBinding::for_test(6),
                    dialled: true,
                }),
            });
        }
        to_a.push(Input::Tick);
        to_b.push(Input::Tick);
        let (mut next_a, mut next_b) = (Vec::new(), Vec::new());
        for input in to_a.drain(..) {
            for output in a.handle(now, input) {
                match output {
                    Output::Send { link, frame } => {
                        let bytes = frame.to_bytes().unwrap();
                        writeln!(log, "{now} send {} {}", link.0, hex(&bytes)).unwrap();
                        if link == l0 {
                            next_b.push(Input::Frame {
                                link: Some(l0),
                                frame,
                            });
                        }
                    }
                    output => writeln!(log, "{now} {output:?}").unwrap(),
                }
            }
        }
        for input in to_b.drain(..) {
            for output in b.handle(now, input) {
                if let Output::Send { link, frame } = output
                    && link == l0
                {
                    next_a.push(Input::Frame {
                        link: Some(l0),
                        frame,
                    });
                }
            }
        }
        to_a = next_a;
        to_b = next_b;
    }
    log
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// With Nearby off the engine puts out, byte for byte, what it did before Nearby.
/// The recording was made on main at 3221e4e0: `nearby_off_transcript` and its
/// helper were added unchanged to this file there, and a throwaway test wrote the
/// returned text to the file (three runs, identical).
#[test]
fn with_nearby_off_the_engine_behaves_as_recorded_on_main() {
    let recorded = include_str!("../testdata/discovery_nearby_off.txt");
    assert_eq!(nearby_off_transcript(), recorded);
}

#[test]
fn with_nearby_off_a_signed_greeting_is_not_looked_at() {
    let mut net = Net::simple(2);
    let (la, _lb) = net.connect(0, 1, LinkKind::Lan);
    net.advance(2_000);
    let own = net.nodes[0].d.link_code(la).unwrap();
    let code = net.nodes[0].d.peer_code(la).unwrap();
    net.nodes[0].d.handle(
        net.now,
        Input::Frame {
            link: Some(la),
            frame: Frame::Hello {
                link: code,
                heard: vec![capability_echo(code, own), echo(&own, &code)],
                powered: true,
            },
        },
    );
    assert!(!net.nodes[0].d.nearby_capable(la));
}

struct LateTriangle {
    net: Net,
    direct_a: LinkId,
    direct_b: LinkId,
    via_a: LinkId,
    via_b: LinkId,
    ids: [NodeId; 2],
}

/// A pinned pair with a direct BLE link and a relay path through node 2.
fn late_triangle() -> LateTriangle {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, direct_b) = net.connect(0, 1, LinkKind::Ble);
    let (via_a, _) = net.connect(0, 2, LinkKind::Ble);
    let (_c_to_b, via_b) = net.connect(2, 1, LinkKind::Ble);
    net.advance(1_000);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    LateTriangle {
        net,
        direct_a,
        direct_b,
        via_a,
        via_b,
        ids,
    }
}

fn request_sent_on(net: &Net, n: usize, link: LinkId) -> Frame {
    net.nodes[n]
        .sent
        .iter()
        .rev()
        .find(|(l, f)| *l == link && is_request(f))
        .expect("a route request was sent on the link")
        .1
        .clone()
}

fn deliver_frame(net: &mut Net, to: usize, link: LinkId, frame: Frame) {
    net.input(
        to,
        Input::Frame {
            link: Some(link),
            frame,
        },
    );
    net.drain();
}

/// T/R: the relay copy is answered first; a late, strictly cheaper direct copy gets one more
/// answer and both ends move to the direct route.
#[test]
fn late_cheaper_copy_moves_both_ends_to_the_direct_route() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    assert_eq!(t.net.path(0, 1).link, t.via_a);
    assert_eq!(t.net.path(1, 0).link, t.via_b);
    assert_eq!(t.net.count_sent(1, is_reply), 1);

    t.net.mute.remove(&(0, t.direct_a));
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request.clone());
    assert_eq!(t.net.count_sent(1, is_reply), 2, "one late answer");
    assert_eq!(t.net.path(0, 1).link, t.direct_a);
    assert_eq!(t.net.path(1, 0).link, t.direct_b);
    assert_eq!(t.net.path(0, 1).hops, (1, 1));
    assert_eq!(t.net.path(1, 0).hops.0, 1);
    assert_eq!(
        t.net.nodes[0].d.routes[&t.ids[1]],
        t.net.nodes[1].d.routes[&t.ids[0]]
    );
    let forward = t.net.send(0, 1);
    assert_eq!(t.net.nodes[1].delivered.last(), Some(&forward));
    let back = t.net.send(1, 0);
    assert_eq!(t.net.nodes[0].delivered.last(), Some(&back));
}

/// T: a late copy that costs the same or more gets no second answer.
#[test]
fn late_dearer_or_equal_copy_gets_no_second_answer() {
    let mut t = late_triangle();
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    let relayed_request = t.net.nodes[2]
        .sent
        .iter()
        .rev()
        .find(|(_, f)| is_request(f))
        .expect("the relay forwarded the request")
        .1
        .clone();
    t.net.advance(1_000);
    assert_eq!(t.net.path(0, 1).link, t.direct_a);
    assert_eq!(t.net.count_sent(1, is_reply), 1);

    // Same link and same cost as the first copy: equal arrival cost.
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request);
    assert_eq!(t.net.count_sent(1, is_reply), 1, "equal copy ignored");
    // The relayed copy has the same request with a higher cost: dearer.
    deliver_frame(&mut t.net, 1, t.via_b, relayed_request);
    assert_eq!(t.net.count_sent(1, is_reply), 1, "dearer copy ignored");
}

/// T: at most one late answer per request; a third copy gets nothing.
#[test]
fn third_copy_gets_no_third_answer() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    t.net.mute.remove(&(0, t.direct_a));
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request.clone());
    assert_eq!(t.net.count_sent(1, is_reply), 2);
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request);
    assert_eq!(t.net.count_sent(1, is_reply), 2, "only one late answer");
}

/// T: after 30 s the answered request is forgotten; a cheaper copy gets nothing.
#[test]
fn copy_after_thirty_seconds_gets_no_answer() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    assert_eq!(t.net.count_sent(1, is_reply), 1);
    t.net.advance(ANSWERED_TTL_MS + 1_000);
    assert!(t.net.nodes[1].d.target_answers.is_empty());
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request);
    assert_eq!(t.net.count_sent(1, is_reply), 1, "nothing after 30 s");
}

/// T: a replayed old request stays silent after the cache expired; the counter rule remains.
#[test]
fn replayed_old_request_after_late_answer_gets_nothing() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    t.net.mute.remove(&(0, t.direct_a));
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request.clone());
    assert_eq!(t.net.count_sent(1, is_reply), 2);
    t.net.advance(REQUEST_CACHE_TTL_MS + 1_000);
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request);
    assert_eq!(t.net.count_sent(1, is_reply), 2, "replay is silent");
    assert_eq!(t.net.nodes[1].d.counters().highest_seen[&t.ids[0]], 1);
}

/// R/T with a relay in between: the cheaper copy arrives through the relay and the relay
/// forwards the second answer back to the requester.
#[test]
fn relay_in_between_handles_the_second_answer() {
    let mut net = Net::simple(3);
    net.pin(0, 1);
    let (direct_a, _) = net.connect(0, 1, LinkKind::Ble);
    let (via_a, c_from_a) = net.connect(0, 2, LinkKind::Lan);
    let (_c_to_b, via_b) = net.connect(2, 1, LinkKind::Lan);
    net.advance(1_000);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    net.mute.insert((0, via_a));
    net.look(0, 1);
    let relay_request = request_sent_on(&net, 0, via_a);
    net.advance(1_000);
    assert_eq!(net.path(0, 1).link, direct_a);
    assert_eq!(net.count_sent(1, is_reply), 1);

    net.mute.remove(&(0, via_a));
    deliver_frame(&mut net, 2, c_from_a, relay_request);
    assert_eq!(net.count_sent(1, is_reply), 2, "second answer over relay");
    assert_eq!(net.path(0, 1).link, via_a);
    assert_eq!(net.path(0, 1).hops, (2, 2));
    assert_eq!(net.path(1, 0).link, via_b);
    assert_eq!(
        net.nodes[0].d.routes[&ids[1]],
        net.nodes[1].d.routes[&ids[0]]
    );
    let forward = net.send(0, 1);
    assert_eq!(net.nodes[1].delivered.last(), Some(&forward));
    let back = net.send(1, 0);
    assert_eq!(net.nodes[0].delivered.last(), Some(&back));
}

/// T/R: both phones look at the same moment; both answer over the relay first and then over
/// the direct link when the cheaper direct copies arrive late.
#[test]
fn both_phones_looking_at_once_take_the_late_direct_answers() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.mute.insert((1, t.direct_b));
    t.net.input(
        0,
        Input::Look {
            destination: t.ids[1],
        },
    );
    let from_a = request_sent_on(&t.net, 0, t.direct_a);
    t.net.input(
        1,
        Input::Look {
            destination: t.ids[0],
        },
    );
    let from_b = request_sent_on(&t.net, 1, t.direct_b);
    t.net.drain();
    t.net.advance(1_000);
    assert_eq!(t.net.path(0, 1).link, t.via_a);
    assert_eq!(t.net.path(1, 0).link, t.via_b);
    t.net.mute.remove(&(0, t.direct_a));
    t.net.mute.remove(&(1, t.direct_b));
    deliver_frame(&mut t.net, 1, t.direct_b, from_a);
    deliver_frame(&mut t.net, 0, t.direct_a, from_b);
    assert_eq!(t.net.path(0, 1).link, t.direct_a);
    assert_eq!(t.net.path(1, 0).link, t.direct_b);
    assert_eq!(t.net.path(0, 1).hops, (1, 1));
    assert_eq!(t.net.path(1, 0).hops, (1, 1));
    assert_sending_labels_open(&t.net, &t.ids);
    for (from, to) in [(0, 1), (1, 0)] {
        let envelope = t.net.send(from, to);
        assert_eq!(t.net.nodes[to].delivered.last(), Some(&envelope));
    }
}

/// R/T: the direct link breaks right after the late answer; the relay route heard a moment
/// before takes over and no text is lost.
#[test]
fn direct_link_break_after_late_answer_falls_back_to_relay() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let direct_request = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    // Traffic on the first (relay) answer makes that label heard at both ends.
    let first = t.net.send(0, 1);
    assert_eq!(t.net.nodes[1].delivered.last(), Some(&first));
    let first_back = t.net.send(1, 0);
    assert_eq!(t.net.nodes[0].delivered.last(), Some(&first_back));
    t.net.mute.remove(&(0, t.direct_a));
    deliver_frame(&mut t.net, 1, t.direct_b, direct_request);
    assert_eq!(t.net.path(0, 1).link, t.direct_a);
    assert_eq!(t.net.path(1, 0).link, t.direct_b);

    t.net.disconnect(0, t.direct_a);
    t.net.drain();
    assert_eq!(t.net.path(0, 1).link, t.via_a);
    assert_eq!(t.net.path(1, 0).link, t.via_b);
    let forward = t.net.send(0, 1);
    assert_eq!(t.net.nodes[1].delivered.last(), Some(&forward));
    let back = t.net.send(1, 0);
    assert_eq!(t.net.nodes[0].delivered.last(), Some(&back));
}

/// T: the target remembers a bounded number of answered requests; 1000 requests keep it bounded.
#[test]
fn many_answered_requests_keep_memory_bounded() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let requester = net.nodes[0].ident.public_key();
    let now = net.now;
    for i in 0..1000_u32 {
        let mut bytes = [0_u8; 16];
        bytes[..4].copy_from_slice(&i.to_be_bytes());
        net.nodes[1]
            .d
            .remember_target_answer(now, Code(bytes), requester, 4);
        assert!(
            net.nodes[1].d.target_answers.len() <= MAX_TARGET_ANSWERS,
            "answered request memory is bounded"
        );
    }
    assert_eq!(net.nodes[1].d.target_answers.len(), MAX_TARGET_ANSWERS);
    assert!(!net.nodes[1].d.target_answers.contains_key(&Code([0; 16])));
}

/// S: a label left open when the spare pointer moves stays open for the contact's traffic, ends
/// by the normal idle expiry, and counts towards the label limits.
#[test]
fn label_left_open_by_spare_swap_expires_idle_and_counts_for_limits() {
    let mut net = Net::simple(2);
    net.pin(0, 1);
    let (link, _) = net.connect(0, 1, LinkKind::Ble);
    net.discover(0, 1);
    let ids = [net.nodes[0].id, net.nodes[1].id];
    let now = net.now;
    let old = Code([0xA1; 16]);
    let new = Code([0xB2; 16]);
    {
        let d = &mut net.nodes[0].d;
        let role = Role::Endpoint {
            link,
            peer: ids[1],
            dir: Direction::TowardTarget,
        };
        d.labels.insert(old, LabelEntry::new(role, now));
        d.spares.insert(ids[1], old);
        d.set_spare_leaving_old_open(ids[1], new);
        let mut entry = LabelEntry::new(
            Role::Endpoint {
                link,
                peer: ids[1],
                dir: Direction::TowardTarget,
            },
            now,
        );
        entry.cost = (4, 4);
        d.labels.insert(new, entry);
        assert!(d.labels.contains_key(&old), "earlier label stays open");
        assert_eq!(d.spares[&ids[1]], new);
        assert_eq!(d.labels.len(), 3, "route + earlier label + new spare");

        // Fill the neighbour's table to the limit; the open labels count and the spare gives way.
        let mut n = 0_u128;
        while d.labels.values().filter(|l| l.neighbour() == link).count() < MAX_LABELS_PER_NEIGHBOUR
        {
            let code = Code((n + 1).to_be_bytes());
            n += 1;
            if d.labels.contains_key(&code) {
                continue;
            }
            let role = Role::Endpoint {
                link,
                peer: ids[1],
                dir: Direction::TowardTarget,
            };
            d.labels.insert(code, LabelEntry::new(role, now));
        }
        let before = d.labels.len();
        let mut outs = Vec::new();
        assert!(d.make_room(link, Some(ids[1]), &mut outs));
        assert_eq!(d.labels.len(), before - 1);
        assert!(
            d.labels.contains_key(&old),
            "the earlier open label is still one of the limits"
        );
    }
    net.advance(LABEL_IDLE_MS + 2_000);
    assert!(
        !net.nodes[0].d.labels.contains_key(&old),
        "the label left open ends by the normal idle expiry"
    );
    assert!(!net.nodes[0].d.labels.contains_key(&new));
}

/// R: when a newer request was answered in between, a late cheaper answer to the older request
/// is not taken as the route, but its fresh label stays open for the contact's sends, so the
/// target's route does not break; a late answer to the newest request still restores direct.
#[test]
fn newer_answer_in_between_keeps_the_newer_route_and_the_late_label_open() {
    let mut t = late_triangle();
    t.net.mute.insert((0, t.direct_a));
    t.net.look(0, 1);
    let first_direct = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    assert_eq!(t.net.path(0, 1).link, t.via_a);
    t.net.look(0, 1);
    let second_direct = request_sent_on(&t.net, 0, t.direct_a);
    t.net.advance(1_000);
    assert_eq!(t.net.path(0, 1).link, t.via_a);
    assert_eq!(t.net.count_sent(1, is_reply), 2);
    t.net.mute.remove(&(0, t.direct_a));
    deliver_frame(&mut t.net, 1, t.direct_b, first_direct);
    assert_eq!(t.net.count_sent(1, is_reply), 3, "late answer still sent");
    assert_eq!(
        t.net.path(0, 1).link,
        t.via_a,
        "the newer answered request keeps the route"
    );
    let target_route = t.net.nodes[1].d.routes[&t.ids[0]];
    assert!(
        t.net.nodes[0].d.labels.contains_key(&target_route),
        "the late label is open for the target's sends"
    );
    let forward = t.net.send(0, 1);
    assert_eq!(t.net.nodes[1].delivered.last(), Some(&forward));
    let back = t.net.send(1, 0);
    assert_eq!(t.net.nodes[0].delivered.last(), Some(&back));

    deliver_frame(&mut t.net, 1, t.direct_b, second_direct);
    assert_eq!(t.net.count_sent(1, is_reply), 4);
    assert_eq!(t.net.path(0, 1).link, t.direct_a);
    assert_eq!(t.net.path(1, 0).link, t.direct_b);
}
