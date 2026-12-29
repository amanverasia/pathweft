use super::*;
use crate::Identity;
use crate::nearby::{MAX_MESSAGE_BYTES, author_tag, validate_name};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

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

impl TestRng {
    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0_u8; 8];
        self.fill(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

fn test_code(seed: u64) -> Code {
    let mut b = [0_u8; 16];
    let mut rng = TestRng(seed);
    rng.fill(&mut b);
    Code(b)
}

fn test_ident(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

fn unique_ident(n: u32) -> Identity {
    let mut seed = [0_u8; 32];
    seed[..4].copy_from_slice(&n.to_be_bytes());
    seed[31] = 1;
    Identity::from_seed(seed).unwrap()
}

fn make_msg(ident: &Identity, sent_secs: u32, name: &str, text: &str) -> NearbyMessage {
    NearbyMessage::sign(ident, sent_secs, name, text).unwrap()
}

fn base_clock(mono_ms: u64) -> Clock {
    Clock {
        mono_ms,
        wall_secs: Some(1_766_600_000 + mono_ms / 1000),
    }
}

struct SimNode {
    s: Spread,
    ident: Identity,
    name: String,
    wall_offset_secs: i64,
    has_clock: bool,
    links: Vec<(LinkId, Code, Code)>,
    delivered: Vec<(MessageId, Option<u64>, bool)>,
    delivered_set: HashSet<MessageId>,
    passed_on: Vec<MessageId>,
    removed: Vec<(MessageId, RemoveReason)>,
    warnings: Vec<Option<ClockSkewDirection>>,
    busy_events: Vec<bool>,
}

impl SimNode {
    fn clock(&self, mono_ms: u64) -> Clock {
        let wall_secs = self.has_clock.then(|| {
            let base = 1_766_600_000_i64 + (mono_ms / 1000) as i64 + self.wall_offset_secs;
            base.max(0) as u64
        });
        Clock { mono_ms, wall_secs }
    }
}

struct SpreadNet {
    nodes: Vec<SimNode>,
    peers: HashMap<(usize, LinkId), (usize, LinkId)>,
    queue: VecDeque<(u64, usize, LinkId, Vec<u8>)>,
    delay_ms: u64,
    now_ms: u64,
    link_bodies: HashMap<(usize, usize), HashMap<MessageId, usize>>,
    link_frames: HashMap<(usize, usize), usize>,
    total_bodies: usize,
    total_frames: usize,
    total_bytes: usize,
}

impl SpreadNet {
    fn new(n: usize, seed: u64, random_eight: bool) -> Self {
        let nodes = (0..n)
            .map(|i| SimNode {
                s: Spread::with_random_eight(Box::new(TestRng(seed + i as u64 * 17)), random_eight),
                ident: unique_ident(i as u32 + 1),
                name: format!("Node{i}"),
                wall_offset_secs: 0,
                has_clock: true,
                links: Vec::new(),
                delivered: Vec::new(),
                delivered_set: HashSet::new(),
                passed_on: Vec::new(),
                removed: Vec::new(),
                warnings: Vec::new(),
                busy_events: Vec::new(),
            })
            .collect();
        Self {
            nodes,
            peers: HashMap::new(),
            queue: VecDeque::new(),
            delay_ms: 0,
            now_ms: 1_000,
            link_bodies: HashMap::new(),
            link_frames: HashMap::new(),
            total_bodies: 0,
            total_frames: 0,
            total_bytes: 0,
        }
    }

    fn connect(&mut self, a: usize, b: usize, medium: LinkMedium) -> (LinkId, LinkId) {
        let la = LinkId(self.nodes[a].links.len() as u32);
        let lb = LinkId(self.nodes[b].links.len() as u32);
        let ca = test_code(100_000 + (a as u64) * 1000 + u64::from(la.0));
        let cb = test_code(200_000 + (b as u64) * 1000 + u64::from(lb.0));
        self.nodes[a].links.push((la, ca, cb));
        self.nodes[b].links.push((lb, cb, ca));
        self.peers.insert((a, la), (b, lb));
        self.peers.insert((b, lb), (a, la));
        self.input(
            a,
            Input::NeighbourUp {
                link: la,
                neighbour: NeighbourKey(cb.0),
                medium,
                own_code: ca,
                peer_code: cb,
            },
        );
        self.input(
            b,
            Input::NeighbourUp {
                link: lb,
                neighbour: NeighbourKey(ca.0),
                medium,
                own_code: cb,
                peer_code: ca,
            },
        );
        self.drain();
        (la, lb)
    }

    fn input(&mut self, n: usize, input: Input) {
        let mut work = VecDeque::from([input]);
        while let Some(input) = work.pop_front() {
            self.step(n, input, &mut work);
        }
    }

    /// Every frame counts as written as soon as it is handed to the link.
    fn step(&mut self, n: usize, input: Input, work: &mut VecDeque<Input>) {
        let clock = self.nodes[n].clock(self.now_ms);
        let outs = self.nodes[n].s.handle(clock, input);
        for out in outs {
            match out {
                Output::Send {
                    link,
                    number,
                    frame,
                } => {
                    work.push_back(Input::Written { link, number });
                    let bytes = frame.encode().unwrap();
                    let Some(&(peer, peer_link)) = self.peers.get(&(n, link)) else {
                        continue;
                    };
                    let key = (n.min(peer), n.max(peer));
                    *self.link_frames.entry(key).or_insert(0) += 1;
                    self.total_frames += 1;
                    self.total_bytes += bytes.len();
                    if let SpreadFrame::Item { bytes: ref raw, .. } = frame
                        && let Some(id) = message_id_from_wire(raw)
                    {
                        let count = self
                            .link_bodies
                            .entry(key)
                            .or_default()
                            .entry(id)
                            .or_insert(0);
                        *count += 1;
                        self.total_bodies += 1;
                    }
                    self.queue
                        .push_back((self.now_ms + self.delay_ms, peer, peer_link, bytes));
                }
                Output::Delivered {
                    message,
                    shown_wall_secs,
                    own,
                } => {
                    let id = message.id();
                    self.nodes[n].delivered.push((id, shown_wall_secs, own));
                    self.nodes[n].delivered_set.insert(id);
                }
                Output::OwnPassedOn { id } => self.nodes[n].passed_on.push(id),
                Output::Removed { id, reason } => self.nodes[n].removed.push((id, reason)),
                Output::ClockWarning(w) => self.nodes[n].warnings.push(w),
                Output::BusyChanged(b) => self.nodes[n].busy_events.push(b),
                Output::Refused { id, reason } => panic!("node {n} refused {id}: {reason:?}"),
            }
        }
    }

    fn drain(&mut self) {
        while self
            .queue
            .front()
            .is_some_and(|(at, ..)| *at <= self.now_ms)
        {
            let Some((_, n, link, bytes)) = self.queue.pop_front() else {
                return;
            };
            let frame = SpreadFrame::decode(&bytes).unwrap();
            self.input(
                n,
                Input::Frame {
                    link: Some(link),
                    frame,
                },
            );
        }
    }

    fn post(&mut self, from: usize, text: &str) -> NearbyMessage {
        let wall = self.nodes[from]
            .clock(self.now_ms)
            .wall_secs
            .unwrap_or(1_766_600_000 + self.now_ms / 1000) as u32;
        let msg = make_msg(&self.nodes[from].ident, wall, &self.nodes[from].name, text);
        self.input(
            from,
            Input::LocalMessage {
                message: msg.clone(),
            },
        );
        self.drain();
        msg
    }

    fn advance_ms(&mut self, ms: u64, step_ms: u64) {
        let end = self.now_ms + ms;
        while self.now_ms < end {
            self.now_ms = (self.now_ms + step_ms).min(end);
            for n in 0..self.nodes.len() {
                self.input(n, Input::Tick);
            }
            self.drain();
        }
    }

    fn settle(&mut self, max_ms: u64) {
        let end = self.now_ms + max_ms;
        while self.now_ms < end {
            let next_q = self.queue.front().map(|(at, ..)| *at);
            let next_t = self
                .nodes
                .iter()
                .filter_map(|node| node.s.next_timer_ms())
                .min();
            let next_ev = match (next_q, next_t) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => break,
            };
            if next_ev > end {
                break;
            }
            self.now_ms = next_ev.max(self.now_ms);
            for n in 0..self.nodes.len() {
                if self.nodes[n]
                    .s
                    .next_timer_ms()
                    .is_some_and(|t| t <= self.now_ms)
                {
                    self.input(n, Input::Tick);
                }
            }
            self.drain();
            if self.queue.is_empty()
                && self.nodes.iter().all(|node| {
                    node.s
                        .neighbours
                        .values()
                        .all(|nb| nb.pending_have.is_empty() && nb.in_flight.is_empty())
                })
            {
                break;
            }
        }
    }

    fn assert_no_duplicate_body_on_any_link(&self) {
        for (&(a, b), per_msg) in &self.link_bodies {
            for (&id, &count) in per_msg {
                assert!(
                    count <= 1,
                    "message {id} sent {count} times across link ({a}, {b})"
                );
            }
        }
    }
}

/// Build a connected deterministic 4-regular graph (every node has exactly 4 distinct links).
fn build_4_regular_edges(n: usize, seed: u64) -> Vec<(usize, usize)> {
    assert!(n >= 6);
    let mut rng = TestRng(seed);
    let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    for i in 0..n {
        let j = (i + 1) % n;
        edge_set.insert((i.min(j), i.max(j)));
    }
    let mut order: Vec<usize> = (0..n).collect();
    for _ in 0..100 {
        rng.shuffle(&mut order);
        let ok = (0..n).all(|idx| {
            let a = order[idx];
            let b = order[(idx + 1) % n];
            let e = (a.min(b), a.max(b));
            a != b && !edge_set.contains(&e)
        });
        if ok {
            for idx in 0..n {
                let a = order[idx];
                let b = order[(idx + 1) % n];
                edge_set.insert((a.min(b), a.max(b)));
            }
            return edge_set.into_iter().collect();
        }
    }
    panic!("failed to build disjoint 4-regular graph for n={n}");
}

fn bfs_distances(n: usize, edges: &[(usize, usize)], start: usize) -> Vec<usize> {
    let mut adj = vec![Vec::new(); n];
    for &(a, b) in edges {
        adj[a].push(b);
        adj[b].push(a);
    }
    let mut dist = vec![usize::MAX; n];
    let mut q = VecDeque::new();
    dist[start] = 0;
    q.push_back(start);
    while let Some(u) = q.pop_front() {
        for &v in &adj[u] {
            if dist[v] == usize::MAX {
                dist[v] = dist[u] + 1;
                q.push_back(v);
            }
        }
    }
    dist
}

#[test]
fn pwn1_frame_roundtrip_and_rejections() {
    let sender = test_code(1);
    let id1 = MessageId([1; 16]);
    let id2 = MessageId([2; 16]);
    let tag = AuthorTag([0xaa, 0xbb, 0xcc, 0xdd]);

    // Exact 50-entry `Have` frame is 1,173 bytes.
    let entries50: Vec<HaveEntry> = (0..MAX_HAVE_ITEMS)
        .map(|i| HaveEntry {
            id: MessageId([i as u8; 16]),
            author_tag: tag,
            hops_left: (i % 9) as u8,
            age_secs: (i * 10) as u16,
        })
        .collect();
    let have50 = SpreadFrame::Have {
        sender,
        class: CLASS_CHANNEL,
        entries: entries50,
    };
    let enc = have50.encode().unwrap();
    assert_eq!(enc.len(), MAX_FRAME_BYTES);
    assert_eq!(SpreadFrame::decode(&enc).unwrap(), have50);

    for frame in [
        SpreadFrame::Want {
            sender,
            class: CLASS_CHANNEL,
            ids: vec![id1, id2],
        },
        SpreadFrame::Item {
            sender,
            class: CLASS_CHANNEL,
            hops_left: 8,
            age_secs: 5,
            bytes: vec![0x42; MAX_MESSAGE_BYTES],
        },
        SpreadFrame::Gone {
            sender,
            ids: vec![id1, id2],
        },
    ] {
        let enc = frame.encode().unwrap();
        assert_eq!(SpreadFrame::decode(&enc).unwrap(), frame);
    }

    // Rejections: bad magic, short, oversize, trailing bytes, duplicate IDs, bad class, empty.
    assert!(matches!(
        SpreadFrame::decode(b"PWN2xxxxxxxxxxxxxxxxxxxx"),
        Err(SpreadFrameError::BadMagic)
    ));
    assert!(matches!(
        SpreadFrame::decode(&[0; 20]),
        Err(SpreadFrameError::TooShort)
    ));
    assert!(matches!(
        SpreadFrame::decode(&[0; MAX_FRAME_BYTES + 1]),
        Err(SpreadFrameError::TooLarge)
    ));
    let mut trailing = SpreadFrame::Gone {
        sender,
        ids: vec![id1],
    }
    .encode()
    .unwrap();
    trailing.push(0);
    assert!(matches!(
        SpreadFrame::decode(&trailing),
        Err(SpreadFrameError::TrailingBytes)
    ));
    assert!(matches!(
        SpreadFrame::Want {
            sender,
            class: CLASS_CHANNEL,
            ids: vec![id1, id1],
        }
        .encode(),
        Err(SpreadFrameError::DuplicateId)
    ));
    assert!(matches!(
        SpreadFrame::Gone {
            sender,
            ids: vec![id1, id1],
        }
        .encode(),
        Err(SpreadFrameError::DuplicateId)
    ));
    assert!(matches!(
        SpreadFrame::Want {
            sender,
            class: 9,
            ids: vec![id1],
        }
        .encode(),
        Err(SpreadFrameError::InvalidClass(9))
    ));
    assert!(matches!(
        SpreadFrame::Have {
            sender,
            class: CLASS_CHANNEL,
            entries: vec![],
        }
        .encode(),
        Err(SpreadFrameError::InvalidCount)
    ));

    // Unbound link / wrong sender code is silently ignored.
    let mut s = Spread::new(Box::new(TestRng(7)));
    let a = test_ident(1);
    let m = make_msg(&a, 1_766_600_000, "Kite", "hi");
    let link = LinkId(0);
    let outs = s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(test_code(20).0),
            medium: LinkMedium::Ble,
            own_code: test_code(10),
            peer_code: test_code(20),
        },
    );
    assert!(outs.is_empty());
    let wrong = SpreadFrame::Have {
        sender: test_code(99),
        class: CLASS_CHANNEL,
        entries: vec![HaveEntry {
            id: m.id(),
            author_tag: m.author_tag(),
            hops_left: 8,
            age_secs: 0,
        }],
    };
    assert!(
        s.handle(
            base_clock(10),
            Input::Frame {
                link: Some(link),
                frame: wrong.clone(),
            },
        )
        .is_empty()
    );
    assert!(
        s.handle(
            base_clock(11),
            Input::Frame {
                link: None,
                frame: wrong,
            },
        )
        .is_empty()
    );
}

#[test]
fn have_batching_newcomer_catchup_and_seen_dedup() {
    let mut net = SpreadNet::new(2, 42, false);
    let m1 = net.post(0, "one");
    net.advance_ms(1_000, 500);
    let m2 = net.post(0, "two");
    net.connect(0, 1, LinkMedium::Ble);
    // Newcomer receives Have immediately, newest first.
    let have_outs = net.nodes[0].s.handle(
        base_clock(2_000),
        Input::NeighbourUp {
            link: LinkId(99),
            neighbour: NeighbourKey(test_code(88).0),
            medium: LinkMedium::Ble,
            own_code: test_code(77),
            peer_code: test_code(88),
        },
    );
    let SpreadFrame::Have { entries, .. } = have_outs
        .iter()
        .find_map(|o| match o {
            Output::Send { frame, .. } => Some(frame),
            _ => None,
        })
        .unwrap()
    else {
        panic!("expected Have");
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, m2.id(), "newcomer Have must be newest first");
    assert_eq!(entries[1].id, m1.id());
    net.settle(2_000);
    assert!(net.nodes[1].delivered_set.contains(&m1.id()));
    assert!(net.nodes[1].delivered_set.contains(&m2.id()));
    assert_eq!(net.nodes[0].passed_on.len(), 2);

    // 250ms Have batching: posting two messages at t=now sends nothing until 250ms elapse.
    let frames_before = net.total_frames;
    let m3 = net.post(0, "three");
    let m4 = net.post(0, "four");
    assert_eq!(net.total_frames, frames_before, "must wait for 250ms batch");
    net.advance_ms(200, 50);
    assert_eq!(net.total_frames, frames_before, "still within 250ms batch");
    net.advance_ms(50, 50);
    assert!(net.total_frames > frames_before, "batch flushed at 250ms");
    assert!(net.nodes[1].delivered_set.contains(&m3.id()));
    assert!(net.nodes[1].delivered_set.contains(&m4.id()));
    net.assert_no_duplicate_body_on_any_link();

    // SeenSet holds 4,096 IDs; an expired message stays in seen and is not re-requested.
    let mut s = Spread::new(Box::new(TestRng(11)));
    let link = LinkId(0);
    let own = test_code(1);
    let peer = test_code(2);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: own,
            peer_code: peer,
        },
    );
    let ident = test_ident(5);
    let old_msg = make_msg(&ident, 1_766_600_000, "Kite", "ephemeral");
    s.handle(
        base_clock(0),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: old_msg.id(),
                    author_tag: old_msg.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(10),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Item {
                sender: peer,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes: old_msg.wire_bytes().to_vec(),
            },
        },
    );
    assert_eq!(s.held_count(), 1);
    // Advance past 6h so it expires, then re-offer it: must not be wanted again.
    let later = base_clock(MESSAGE_LIFETIME_SECS * 1000 + 2_000);
    let outs = s.handle(later, Input::Tick);
    assert!(
        outs.iter()
            .any(|o| matches!(o, Output::Removed { id, reason: RemoveReason::Expired } if *id == old_msg.id()))
    );
    let reoffer = s.handle(
        later,
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: old_msg.id(),
                    author_tag: old_msg.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    assert!(reoffer.is_empty(), "expired ID must remain in seen list");
    assert_eq!(s.seen_count(), 1);
    // Push 4,100 more IDs into seen and confirm bounded capacity 4,096.
    for i in 0..4_100_u32 {
        let mut b = [0_u8; 16];
        b[..4].copy_from_slice(&i.to_be_bytes());
        s.seen.insert(MessageId(b));
    }
    assert_eq!(s.seen_count(), SEEN_CAPACITY);
}

#[test]
fn unsolicited_item_dropped_bad_peer_muted_and_failover_works() {
    let mut s = Spread::new(Box::new(TestRng(3)));
    let l1 = LinkId(1);
    let l2 = LinkId(2);
    let peer1 = test_code(11);
    let peer2 = test_code(12);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link: l1,
            neighbour: NeighbourKey(peer1.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer1,
        },
    );
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link: l2,
            neighbour: NeighbourKey(peer2.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(2),
            peer_code: peer2,
        },
    );
    let ident = test_ident(9);
    let good = make_msg(&ident, 1_766_600_000, "Kite", "legit");

    // Unsolicited item without prior Want is dropped silently.
    let outs = s.handle(
        base_clock(10),
        Input::Frame {
            link: Some(l1),
            frame: SpreadFrame::Item {
                sender: peer1,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes: good.wire_bytes().to_vec(),
            },
        },
    );
    assert!(outs.is_empty());
    assert_eq!(s.held_count(), 0);

    // Both l1 and l2 offer `good`; l1 sends Gone -> immediate failover to l2 without 5s wait!
    let outs1 = s.handle(
        base_clock(20),
        Input::Frame {
            link: Some(l1),
            frame: SpreadFrame::Have {
                sender: peer1,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: good.id(),
                    author_tag: good.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    assert!(outs1.iter().any(
        |o| matches!(o, Output::Send { link, frame: SpreadFrame::Want { .. }, .. } if *link == l1)
    ));
    s.handle(
        base_clock(25),
        Input::Frame {
            link: Some(l2),
            frame: SpreadFrame::Have {
                sender: peer2,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: good.id(),
                    author_tag: good.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    let gone_outs = s.handle(
        base_clock(30),
        Input::Frame {
            link: Some(l1),
            frame: SpreadFrame::Gone {
                sender: peer1,
                ids: vec![good.id()],
            },
        },
    );
    assert!(
        gone_outs.iter().any(
            |o| matches!(o, Output::Send { link, frame: SpreadFrame::Want { .. }, .. } if *link == l2)
        ),
        "expected immediate failover to l2 on Gone"
    );

    // 5s timeout failover when l2 does not reply.
    let m2 = make_msg(&ident, 1_766_600_001, "Kite", "timeout failover");
    let l3 = LinkId(3);
    let peer3 = test_code(13);
    s.handle(
        base_clock(40),
        Input::NeighbourUp {
            link: l3,
            neighbour: NeighbourKey(peer3.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(3),
            peer_code: peer3,
        },
    );
    s.handle(
        base_clock(50),
        Input::Frame {
            link: Some(l2),
            frame: SpreadFrame::Have {
                sender: peer2,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: m2.id(),
                    author_tag: m2.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(51),
        Input::Frame {
            link: Some(l3),
            frame: SpreadFrame::Have {
                sender: peer3,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: m2.id(),
                    author_tag: m2.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    let before = s.handle(base_clock(5_049), Input::Tick);
    assert!(
        !before
            .iter()
            .any(|o| matches!(o, Output::Send { link, .. } if *link == l3))
    );
    let after = s.handle(base_clock(5_050), Input::Tick);
    assert!(after.iter().any(
        |o| matches!(o, Output::Send { link, frame: SpreadFrame::Want { .. }, .. } if *link == l3)
    ));

    // 10 bad items (bad signature or wrong author_tag) mute peer1 for 10 minutes.
    for i in 0..BAD_ITEM_LIMIT {
        let msg = make_msg(
            &ident,
            1_766_606_000 + i as u32,
            "Kite",
            &format!("bad {i}"),
        );
        let offered_tag = if i % 2 == 0 {
            // Wrong author_tag (valid signature, mismatched tag).
            AuthorTag([0xff, 0xff, 0xff, 0xff])
        } else {
            msg.author_tag()
        };
        let mut bytes = msg.wire_bytes().to_vec();
        if i % 2 == 1 {
            // Bad signature.
            let last = bytes.len() - 1;
            bytes[last] ^= 0x01;
        }
        let now = 6_000 + i as u64 * 10;
        s.handle(
            base_clock(now),
            Input::Frame {
                link: Some(l1),
                frame: SpreadFrame::Have {
                    sender: peer1,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: offered_tag,
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        let _ = msg;
        s.handle(
            base_clock(now + 1),
            Input::Frame {
                link: Some(l1),
                frame: SpreadFrame::Item {
                    sender: peer1,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes,
                },
            },
        );
    }
    assert!(s.is_neighbour_muted(l1, 6_200));
    assert!(s.is_neighbour_muted(l1, 6_091 + BAD_PEER_MUTE_MS - 1));
    assert!(!s.is_neighbour_muted(l1, 6_091 + BAD_PEER_MUTE_MS));
}

#[test]
fn hops_cutoff_random_eight_and_hop_raise_without_second_body() {
    // Line of 10 nodes (0..=9), random_eight = false: nodes 0..=8 receive; node 9 does not.
    let mut net = SpreadNet::new(10, 5, false);
    for i in 0..9 {
        net.connect(i, i + 1, LinkMedium::Ble);
    }
    let m = net.post(0, "reach 8");
    net.settle(10_000);
    for (i, node) in net.nodes.iter().enumerate().take(9) {
        assert!(node.delivered_set.contains(&m.id()), "node {i}");
    }
    assert_eq!(net.nodes[8].s.stored_hops(&m.id()), Some(0));
    assert!(!net.nodes[9].delivered_set.contains(&m.id()));
    net.assert_no_duplicate_body_on_any_link();

    // random_eight = true: find a seed where keep_eight triggers, and confirm liar 255 clamps to 7.
    let mut saw_keep_eight = false;
    for seed in 0..32_u64 {
        let mut s = Spread::with_random_eight(Box::new(TestRng(seed)), true);
        let link = LinkId(0);
        let peer = test_code(2);
        s.handle(
            base_clock(0),
            Input::NeighbourUp {
                link,
                neighbour: NeighbourKey(peer.0),
                medium: LinkMedium::Wifi,
                own_code: test_code(1),
                peer_code: peer,
            },
        );
        let msg = make_msg(&test_ident(1), 1_766_600_000, "Kite", "eight");
        s.handle(
            base_clock(1),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        s.handle(
            base_clock(2),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
        if s.stored_hops(&msg.id()) == Some(8) {
            saw_keep_eight = true;
            // A better offer of 255 clamps to 7 (never exceeds 8 or raises above 8).
            let liar_msg = make_msg(&test_ident(2), 1_766_600_001, "Moss", "liar");
            s.handle(
                base_clock(3),
                Input::Frame {
                    link: Some(link),
                    frame: SpreadFrame::Have {
                        sender: peer,
                        class: CLASS_CHANNEL,
                        entries: vec![HaveEntry {
                            id: liar_msg.id(),
                            author_tag: liar_msg.author_tag(),
                            hops_left: 255,
                            age_secs: 0,
                        }],
                    },
                },
            );
            s.handle(
                base_clock(4),
                Input::Frame {
                    link: Some(link),
                    frame: SpreadFrame::Item {
                        sender: peer,
                        class: CLASS_CHANNEL,
                        hops_left: 255,
                        age_secs: 0,
                        bytes: liar_msg.wire_bytes().to_vec(),
                    },
                },
            );
            assert_eq!(s.stored_hops(&liar_msg.id()), Some(7));
            break;
        }
    }
    assert!(saw_keep_eight, "random_eight never kept 8 in 32 seeds");

    // Better offer raises stored hops without requesting/sending a second body.
    let mut s = Spread::with_random_eight(Box::new(TestRng(1)), false);
    let link = LinkId(0);
    let peer = test_code(2);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    let msg = make_msg(&test_ident(3), 1_766_600_000, "Kite", "upgrade");
    s.handle(
        base_clock(1),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: msg.id(),
                    author_tag: msg.author_tag(),
                    hops_left: 2,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(2),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Item {
                sender: peer,
                class: CLASS_CHANNEL,
                hops_left: 2,
                age_secs: 0,
                bytes: msg.wire_bytes().to_vec(),
            },
        },
    );
    assert_eq!(s.stored_hops(&msg.id()), Some(1));
    let raise_outs = s.handle(
        base_clock(3),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: msg.id(),
                    author_tag: msg.author_tag(),
                    hops_left: 6,
                    age_secs: 0,
                }],
            },
        },
    );
    assert_eq!(s.stored_hops(&msg.id()), Some(5));
    assert!(
        !raise_outs.iter().any(|o| matches!(
            o,
            Output::Send {
                frame: SpreadFrame::Want { .. },
                ..
            }
        )),
        "must not re-request held message when hops are raised"
    );
}

#[test]
fn private_activity_pauses_wants_for_one_second() {
    let mut s = Spread::new(Box::new(TestRng(1)));
    let link = LinkId(0);
    let peer = test_code(2);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Ble,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    s.handle(base_clock(100), Input::PrivateActivity { link });
    let msg = make_msg(&test_ident(1), 1_766_600_000, "Kite", "after private");
    let outs = s.handle(
        base_clock(200),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: msg.id(),
                    author_tag: msg.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    assert!(outs.is_empty(), "want must pause during private activity");
    assert!(
        s.handle(base_clock(1_099), Input::Tick).is_empty(),
        "still paused before 1s"
    );
    let after = s.handle(base_clock(1_100), Input::Tick);
    assert!(
        after.iter().any(|o| matches!(
            o,
            Output::Send {
                frame: SpreadFrame::Want { .. },
                ..
            }
        )),
        "want resumes at 1s"
    );
}

#[test]
fn limits_signed_window_arrive_burst_and_author_cap() {
    let mut s = Spread::new(Box::new(TestRng(1)));
    let link = LinkId(0);
    let peer = test_code(2);
    let alice = test_ident(10);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );

    // 5 messages in 60s allowed; 6th refused.
    let t0 = 1_766_600_000_u32;
    for i in 0..5 {
        let m = make_msg(&alice, t0 + i * 10, "Alice", &format!("ok {i}"));
        s.handle(base_clock(0), Input::LocalMessage { message: m });
    }
    assert_eq!(s.held_count(), 5);
    assert_eq!(
        s.own_send_wait_secs(&alice.public_key(), u64::from(t0) + 45),
        15
    );
    let sixth = make_msg(&alice, t0 + 50, "Alice", "too fast");
    s.handle(base_clock(0), Input::LocalMessage { message: sixth });
    assert_eq!(s.held_count(), 5);

    // Valid catch-up: 15 messages across 3 minutes (5 per minute) all accepted,
    // then another 20 backdated messages exceed 30-burst arriving limit!
    let mut s2 = Spread::new(Box::new(TestRng(2)));
    s2.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    let bob = test_ident(11);
    let offer_and_send = |s: &mut Spread, msg: &NearbyMessage, ms: u64| {
        s.handle(
            base_clock(ms),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs: 60,
                    }],
                },
            },
        );
        s.handle(
            base_clock(ms + 1),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 60,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
    };
    let mut accepted = 0;
    for i in 0..40_u32 {
        // Space signed times by 15s (4 per minute -> always <= 5 in 60s).
        let m = make_msg(&bob, t0 - 1_000 + i * 15, "Bob", &format!("hist {i}"));
        let before = s2.held_count();
        offer_and_send(&mut s2, &m, u64::from(i) * 10);
        if s2.held_count() > before {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 30, "author arriving burst must cap at 30");
    assert_eq!(s2.held_count(), 30);

    // After 1 minute, 5 more arrive, and per-author held cap evicts oldest so held stays 30.
    let mut evicted = 0;
    for i in 40..45_u32 {
        let m = make_msg(&bob, t0 - 1_000 + i * 15, "Bob", &format!("more {i}"));
        let ms = 60_000 + u64::from(i) * 10;
        s2.handle(
            base_clock(ms),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: m.id(),
                        author_tag: m.author_tag(),
                        hops_left: 8,
                        age_secs: 60,
                    }],
                },
            },
        );
        let outs = s2.handle(
            base_clock(ms + 1),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 60,
                    bytes: m.wire_bytes().to_vec(),
                },
            },
        );
        evicted += outs
            .iter()
            .filter(|o| {
                matches!(
                    o,
                    Output::Removed {
                        reason: RemoveReason::AuthorCap,
                        ..
                    }
                )
            })
            .count();
    }
    assert_eq!(s2.held_count(), MAX_HELD_PER_AUTHOR);
    assert_eq!(evicted, 5);
}

#[test]
fn limits_global_live_busy_and_eviction_floor() {
    let mut s = Spread::new(Box::new(TestRng(1)));
    let l1 = LinkId(1);
    let l2 = LinkId(2);
    let p1 = test_code(11);
    let p2 = test_code(12);
    for (link, peer) in [(l1, p1), (l2, p2)] {
        s.handle(
            base_clock(0),
            Input::NeighbourUp {
                link,
                neighbour: NeighbourKey(peer.0),
                medium: LinkMedium::Wifi,
                own_code: test_code(link.0 as u64),
                peer_code: peer,
            },
        );
    }

    // Own message must stay when eviction runs.
    let own_msg = make_msg(&test_ident(250), 1_766_600_000, "Owner", "mine");
    s.handle(
        base_clock(0),
        Input::LocalMessage {
            message: own_msg.clone(),
        },
    );

    // Send 35 OLDER messages from l2 FIRST, then 180 NEWER messages from l1 (total 216 > 200).
    // l2 is below the 40-floor, so every eviction must come from l1 despite l2 being older.
    for i in 0..215_u32 {
        let (link, peer, age_secs) = if i < 35 { (l2, p2, 200) } else { (l1, p1, 0) };
        let id = unique_ident(1000 + i);
        let msg = make_msg(&id, 1_766_600_000, "User", &format!("m{i}"));
        let ms = 10_000 + u64::from(i) * 1_100;
        s.handle(
            base_clock(ms),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs,
                    }],
                },
            },
        );
        s.handle(
            base_clock(ms + 1),
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
    }
    assert_eq!(s.held_count(), MAX_HELD_MESSAGES);
    assert!(s.get(&own_msg.id()).is_some(), "own message must stay");
    let l2_key = NeighbourKey(p2.0);
    let l2_held = s.held.values().filter(|h| h.origin == Some(l2_key)).count();
    assert_eq!(l2_held, 35, "peer below 40 floor must not be evicted");

    // Exhaust live bucket (60 burst) and verify BusyChanged(true) when another live offer waits.
    let mut s_busy = Spread::new(Box::new(TestRng(9)));
    s_busy.handle(
        base_clock(0),
        Input::NeighbourUp {
            link: l1,
            neighbour: NeighbourKey(p1.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: p1,
        },
    );
    let mut saw_busy = false;
    for i in 0..62_u32 {
        let id = unique_ident(5000 + i);
        let m = make_msg(&id, 1_766_600_000, "Live", &format!("live {i}"));
        let outs1 = s_busy.handle(
            base_clock(u64::from(i)),
            Input::Frame {
                link: Some(l1),
                frame: SpreadFrame::Have {
                    sender: p1,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: m.id(),
                        author_tag: m.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        let outs2 = s_busy.handle(
            base_clock(u64::from(i)),
            Input::Frame {
                link: Some(l1),
                frame: SpreadFrame::Item {
                    sender: p1,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: m.wire_bytes().to_vec(),
                },
            },
        );
        if outs1
            .iter()
            .chain(outs2.iter())
            .any(|o| matches!(o, Output::BusyChanged(true)))
        {
            saw_busy = true;
        }
    }
    assert!(saw_busy && s_busy.is_busy(), "expected BusyChanged(true)");
}

#[test]
fn same_neighbour_known_vs_new_and_least_taken_turns() {
    let mut s = Spread::new(Box::new(TestRng(1)));
    let link = LinkId(1);
    let peer = test_code(2);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Ble,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    let known_id = unique_ident(1);
    let known_first = make_msg(&known_id, 1_766_600_000, "Known", "early");
    s.handle(
        base_clock(0),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: known_first.id(),
                    author_tag: known_first.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(1),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Item {
                sender: peer,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes: known_first.wire_bytes().to_vec(),
            },
        },
    );

    // 10+ minutes later, Known is a "known" author. New fake offers + one Known offer arrive together.
    let later = KNOWN_AUTHOR_AGE_MS + 10_000;
    let known_msg = make_msg(
        &known_id,
        1_766_600_000 + (later / 1000) as u32,
        "Known",
        "later",
    );
    let new1 = make_msg(
        &unique_ident(2),
        1_766_600_000 + (later / 1000) as u32,
        "NewA",
        "a",
    );
    let new2 = make_msg(
        &unique_ident(3),
        1_766_600_000 + (later / 1000) as u32,
        "NewB",
        "b",
    );
    let outs = s.handle(
        base_clock(later),
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![
                    HaveEntry {
                        id: new1.id(),
                        author_tag: new1.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    },
                    HaveEntry {
                        id: new2.id(),
                        author_tag: new2.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    },
                    HaveEntry {
                        id: known_msg.id(),
                        author_tag: known_msg.author_tag(),
                        hops_left: 8,
                        age_secs: 5,
                    },
                ],
            },
        },
    );
    // BLE allows 2 outstanding: must pick 1 known + 1 new!
    let wanted: Vec<MessageId> = outs
        .iter()
        .flat_map(|o| match o {
            Output::Send {
                frame: SpreadFrame::Want { ids, .. },
                ..
            } => ids.clone(),
            _ => vec![],
        })
        .collect();
    assert_eq!(wanted.len(), 2);
    assert!(
        wanted.contains(&known_msg.id()),
        "known author must get a turn alongside new authors"
    );
    assert!(wanted.contains(&new1.id()) || wanted.contains(&new2.id()));
}

#[test]
fn expiry_shown_time_and_restart_restore_vs_discard() {
    let mut s = Spread::new(Box::new(TestRng(1)));
    let m = make_msg(&test_ident(1), 1_766_600_000, "Kite", "save me");
    s.handle(
        Clock {
            mono_ms: 0,
            wall_secs: Some(1_766_600_030),
        },
        Input::LocalMessage { message: m.clone() },
    );
    let exported = s.export(60_000);
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].age_secs, 60);

    // Restore with 1 hour downtime: still alive, age updated to 3,660s.
    let restored = Spread::restore(
        exported.clone(),
        3_600,
        Clock {
            mono_ms: 0,
            wall_secs: Some(1_766_603_660),
        },
        Box::new(TestRng(2)),
    );
    assert_eq!(restored.held_count(), 1);
    assert_eq!(restored.export(0)[0].age_secs, 3_660);

    // Restore with 6h downtime: expired and dropped.
    let gone = Spread::restore(
        exported,
        MESSAGE_LIFETIME_SECS,
        Clock {
            mono_ms: 0,
            wall_secs: Some(1_766_600_060 + MESSAGE_LIFETIME_SECS),
        },
        Box::new(TestRng(3)),
    );
    assert_eq!(gone.held_count(), 0);

    // Clockless discard_all wipes everything cleanly.
    let mut no_clock = restored;
    no_clock.discard_all();
    assert_eq!(no_clock.held_count(), 0);
    assert_eq!(no_clock.seen_count(), 0);
}

#[test]
fn crowd_10_50_200_phones_4_links() {
    for (n, seed, msg_count) in [(10_usize, 101_u64, 5_usize), (50, 202, 10), (200, 303, 10)] {
        let edges = build_4_regular_edges(n, seed);
        let mut net = SpreadNet::new(n, seed, true);
        net.delay_ms = 20;
        for &(a, b) in &edges {
            net.connect(a, b, LinkMedium::Ble);
        }
        let mut sent = Vec::new();
        for i in 0..msg_count {
            let origin = (i * (n / msg_count.min(n).max(1))) % n;
            let msg = net.post(origin, &format!("hello from {origin} #{i}"));
            sent.push((origin, msg.id()));
            net.advance_ms(300, 50);
        }
        net.settle(15_000);
        net.assert_no_duplicate_body_on_any_link();

        let mut eligible = 0_usize;
        let mut reached_eligible = 0_usize;
        let mut total_pairs = 0_usize;
        let mut total_reached = 0_usize;
        let mut max_hop_reached = 0_usize;
        let mut hop_sum = 0_usize;
        let mut hop_count = 0_usize;
        for &(origin, id) in &sent {
            let dist = bfs_distances(n, &edges, origin);
            for (node_idx, &d) in dist.iter().enumerate() {
                total_pairs += 1;
                let got = net.nodes[node_idx].delivered_set.contains(&id);
                if got {
                    total_reached += 1;
                    if d > 0 {
                        max_hop_reached = max_hop_reached.max(d);
                        hop_sum += d;
                        hop_count += 1;
                    }
                }
                if d <= usize::from(MAX_HOPS) {
                    eligible += 1;
                    if got {
                        reached_eligible += 1;
                    } else {
                        panic!("n={n}: node {node_idx} at {d} hops missed msg from {origin}");
                    }
                }
            }
        }
        let num_links = edges.len() as f64;
        let bodies_per_link = net.total_bodies as f64 / num_links;
        let frames_per_link = net.total_frames as f64 / num_links;
        let avg_hops = hop_sum as f64 / hop_count.max(1) as f64;
        let share_all = 100.0 * total_reached as f64 / total_pairs as f64;
        let share_8 = 100.0 * reached_eligible as f64 / eligible as f64;
        println!(
            "CROWD n={n} links={} msgs={msg_count}: reach_all={share_all:.1}% ({total_reached}/{total_pairs}) \
             reach_le8={share_8:.1}% ({reached_eligible}/{eligible}) max_hops={max_hop_reached} \
             avg_hops={avg_hops:.2} bodies/link={bodies_per_link:.2} frames/link={frames_per_link:.2} \
             total_bytes={}",
            edges.len(),
            net.total_bytes
        );
    }
}

#[test]
fn crowd_two_groups_meet() {
    let mut net = SpreadNet::new(20, 404, false);
    net.delay_ms = 20;
    for &(a, b) in &build_4_regular_edges(10, 405) {
        net.connect(a, b, LinkMedium::Ble);
    }
    for &(a, b) in &build_4_regular_edges(10, 406) {
        net.connect(10 + a, 10 + b, LinkMedium::Ble);
    }
    let mut all_msgs = Vec::new();
    for i in 0..10 {
        all_msgs.push((i, net.post(i, &format!("groupA {i}")).id()));
        all_msgs.push((10 + i, net.post(10 + i, &format!("groupB {i}")).id()));
        net.advance_ms(300, 50);
    }
    net.settle(5_000);
    assert!(!net.nodes[10].delivered_set.contains(&all_msgs[0].1));

    // Bridge the two groups at nodes 0 and 10.
    net.connect(0, 10, LinkMedium::Ble);
    net.settle(15_000);
    net.assert_no_duplicate_body_on_any_link();

    let mut reached = 0_usize;
    let total = 20 * all_msgs.len();
    for node in net.nodes.iter().take(20) {
        for &(_, id) in &all_msgs {
            if node.delivered_set.contains(&id) {
                reached += 1;
            }
        }
    }
    let share = 100.0 * reached as f64 / total as f64;
    let num_links = net.peers.len() / 2;
    println!(
        "CROWD two_groups_meet: reached={share:.1}% ({reached}/{total}) links={num_links} \
         bodies/link={:.2} frames/link={:.2}",
        net.total_bodies as f64 / num_links as f64,
        net.total_frames as f64 / num_links as f64
    );
    assert_eq!(
        reached, total,
        "both groups must converge on all 20 messages"
    );
}

#[test]
fn crowd_hub_with_100_people() {
    // Part A: 1 hub (node 0) connected to 100 people (nodes 1..=100).
    let mut net = SpreadNet::new(101, 505, false);
    for i in 1..=100 {
        net.connect(0, i, LinkMedium::Wifi);
    }
    let mut msgs = Vec::new();
    for i in 0..10 {
        let sender = 1 + i * 10;
        msgs.push(net.post(sender, &format!("hub msg {i}")).id());
        net.advance_ms(300, 50);
    }
    net.settle(10_000);
    net.assert_no_duplicate_body_on_any_link();
    let mut reached = 0_usize;
    for node in net.nodes.iter().skip(1).take(100) {
        for id in &msgs {
            if node.delivered_set.contains(id) {
                reached += 1;
            }
        }
    }
    assert_eq!(reached, 100 * msgs.len());
    println!(
        "CROWD hub_100: reached=100.0% ({reached}/{}) links=100 bodies/link={:.2} frames/link={:.2}",
        100 * msgs.len(),
        net.total_bodies as f64 / 100.0,
        net.total_frames as f64 / 100.0
    );

    // Part B: 1 receiver with 1 busy hub + 2 quiet neighbours receives full 60/min from the hub!
    let mut s = Spread::new(Box::new(TestRng(506)));
    let hub = LinkId(0);
    let q1 = LinkId(1);
    let q2 = LinkId(2);
    let h_code = test_code(1000);
    for (link, peer) in [(hub, h_code), (q1, test_code(1001)), (q2, test_code(1002))] {
        s.handle(
            base_clock(0),
            Input::NeighbourUp {
                link,
                neighbour: NeighbourKey(peer.0),
                medium: LinkMedium::Wifi,
                own_code: test_code(link.0 as u64 + 10),
                peer_code: peer,
            },
        );
    }
    // Deliver 60 live messages immediately, then over the next 60s deliver 60 more through hub alone.
    let mut accepted = 0_usize;
    for i in 0..120_u32 {
        let m = make_msg(
            &unique_ident(2000 + i),
            1_766_600_000 + if i < 60 { 0 } else { i },
            "HubUser",
            &format!("live {i}"),
        );
        let ms = if i < 60 {
            u64::from(i) * 10
        } else {
            1_001 + u64::from(i - 60) * 1_000
        };
        s.handle(
            base_clock(ms),
            Input::Frame {
                link: Some(hub),
                frame: SpreadFrame::Have {
                    sender: h_code,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: m.id(),
                        author_tag: m.author_tag(),
                        hops_left: 7,
                        age_secs: 0,
                    }],
                },
            },
        );
        let outs = s.handle(
            base_clock(ms + 1),
            Input::Frame {
                link: Some(hub),
                frame: SpreadFrame::Item {
                    sender: h_code,
                    class: CLASS_CHANNEL,
                    hops_left: 7,
                    age_secs: 0,
                    bytes: m.wire_bytes().to_vec(),
                },
            },
        );
        if outs.iter().any(|o| matches!(o, Output::Delivered { .. })) {
            accepted += 1;
        }
    }
    assert!(
        accepted >= 119,
        "busy hub with 2 quiet neighbours must use unused share (got {accepted}/120)"
    );
    println!("CROWD hub_100_unthrottled: accepted={accepted}/120 over 61s with 2 quiet neighbours");
}

#[test]
fn crowd_1000_fake_names_behind_one_neighbour() {
    // Node 0 = Victim, Node 1 = Attacker, Node 2 = Honest relay, Node 3 = Quiet Alice.
    let mut net = SpreadNet::new(4, 606, false);
    net.connect(0, 1, LinkMedium::Wifi);
    net.connect(0, 2, LinkMedium::Wifi);
    net.connect(2, 3, LinkMedium::Wifi);

    let alice_msgs_sent = 10_usize;
    let mut alice_ids = Vec::new();
    let mut attacker_ids = Vec::new();
    let base_wall = 1_766_600_000_u32;

    // 1,000 fake identities behind node 1 flood over ~150s while Alice sends 10 quiet messages.
    for i in 0..1_000_u32 {
        let wall = base_wall + (net.now_ms / 1000) as u32;
        let fake = unique_ident(10_000 + i);
        let msg = make_msg(&fake, wall, &format!("Fake{i}"), "spam");
        attacker_ids.push(msg.id());
        net.input(1, Input::LocalMessage { message: msg });
        if i % 100 == 50 {
            let m = net.post(3, &format!("quiet alice #{i}"));
            alice_ids.push(m.id());
        }
        net.advance_ms(150, 50);
    }
    net.settle(5_000);
    net.assert_no_duplicate_body_on_any_link();

    let alice_delivered = alice_ids
        .iter()
        .filter(|id| net.nodes[0].delivered_set.contains(id))
        .count();
    let alice_still_held = alice_ids
        .iter()
        .filter(|id| net.nodes[0].s.get(id).is_some())
        .count();
    assert_eq!(
        alice_delivered, alice_msgs_sent,
        "all quiet Alice msgs delivered"
    );
    assert_eq!(
        alice_still_held, alice_msgs_sent,
        "all quiet Alice msgs remain held (40-slot floor)"
    );
    let attacker_delivered = attacker_ids
        .iter()
        .filter(|id| net.nodes[0].delivered_set.contains(id))
        .count();
    println!(
        "CROWD 1000_fake_names: alice_delivered={alice_delivered}/{alice_msgs_sent} \
         alice_held={alice_still_held}/{alice_msgs_sent} attacker_delivered={attacker_delivered}/1000 \
         victim_held={}",
        net.nodes[0].s.held_count()
    );
}

#[test]
fn crowd_lying_neighbours_age_and_hops() {
    let mut s = Spread::new(Box::new(TestRng(707)));
    let liar = LinkId(1);
    let honest = LinkId(2);
    let l_code = test_code(71);
    let h_code = test_code(72);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link: liar,
            neighbour: NeighbourKey(l_code.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: l_code,
        },
    );
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link: honest,
            neighbour: NeighbourKey(h_code.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(2),
            peer_code: h_code,
        },
    );
    let now_wall = 1_766_600_000_u32;

    // 1. Liar understates age (0) on a 7-hour-old message -> rejected by signed time.
    let old = make_msg(&test_ident(1), now_wall - 7 * 3600, "Old", "stale");
    s.handle(
        base_clock(10),
        Input::Frame {
            link: Some(liar),
            frame: SpreadFrame::Have {
                sender: l_code,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: old.id(),
                    author_tag: old.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(11),
        Input::Frame {
            link: Some(liar),
            frame: SpreadFrame::Item {
                sender: l_code,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes: old.wire_bytes().to_vec(),
            },
        },
    );
    assert!(s.get(&old.id()).is_none());

    // 2. Liar overstates age (21_600) on a fresh message -> ignored.
    let fresh = make_msg(&test_ident(2), now_wall, "Fresh", "live");
    let outs = s.handle(
        base_clock(20),
        Input::Frame {
            link: Some(liar),
            frame: SpreadFrame::Have {
                sender: l_code,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: fresh.id(),
                    author_tag: fresh.author_tag(),
                    hops_left: 8,
                    age_secs: MESSAGE_LIFETIME_SECS as u16,
                }],
            },
        },
    );
    assert!(outs.is_empty());

    // 3. Liar sends hops_left = 0 -> dropped.
    let zero = make_msg(&test_ident(3), now_wall, "Zero", "no reach");
    assert!(
        s.handle(
            base_clock(30),
            Input::Frame {
                link: Some(liar),
                frame: SpreadFrame::Have {
                    sender: l_code,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: zero.id(),
                        author_tag: zero.author_tag(),
                        hops_left: 0,
                        age_secs: 0,
                    }],
                },
            },
        )
        .is_empty()
    );

    // 4. Liar inflates hops to 255 -> clamped to 7!
    let hop_msg = make_msg(&test_ident(4), now_wall, "Hop", "inflated");
    s.handle(
        base_clock(40),
        Input::Frame {
            link: Some(liar),
            frame: SpreadFrame::Have {
                sender: l_code,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: hop_msg.id(),
                    author_tag: hop_msg.author_tag(),
                    hops_left: 255,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(41),
        Input::Frame {
            link: Some(liar),
            frame: SpreadFrame::Item {
                sender: l_code,
                class: CLASS_CHANNEL,
                hops_left: 255,
                age_secs: 0,
                bytes: hop_msg.wire_bytes().to_vec(),
            },
        },
    );
    assert_eq!(s.stored_hops(&hop_msg.id()), Some(MAX_RECEIVED_HOPS));

    // 5. Liar delivers 10 corrupted items -> muted, while honest backup delivers `fresh`.
    for i in 0..BAD_ITEM_LIMIT {
        let m = make_msg(&test_ident(5), now_wall + i as u32, "Bad", &format!("b{i}"));
        let mut raw = m.wire_bytes().to_vec();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        s.handle(
            base_clock(50 + i as u64 * 5),
            Input::Frame {
                link: Some(liar),
                frame: SpreadFrame::Have {
                    sender: l_code,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: m.id(),
                        author_tag: m.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        s.handle(
            base_clock(51 + i as u64 * 5),
            Input::Frame {
                link: Some(liar),
                frame: SpreadFrame::Item {
                    sender: l_code,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: raw,
                },
            },
        );
    }
    assert!(s.is_neighbour_muted(liar, 200));
    s.handle(
        base_clock(200),
        Input::Frame {
            link: Some(honest),
            frame: SpreadFrame::Have {
                sender: h_code,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: fresh.id(),
                    author_tag: fresh.author_tag(),
                    hops_left: 8,
                    age_secs: 0,
                }],
            },
        },
    );
    s.handle(
        base_clock(201),
        Input::Frame {
            link: Some(honest),
            frame: SpreadFrame::Item {
                sender: h_code,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes: fresh.wire_bytes().to_vec(),
            },
        },
    );
    assert!(s.get(&fresh.id()).is_some());
    println!(
        "CROWD lying_neighbours: old=rejected overstated=ignored hop255=clamped_7 liar=muted honest=ok"
    );
}

#[test]
fn crowd_devices_without_right_clock() {
    // 1. Clockless relay carries messages, expires by travelled age (6h), and catches up after restart.
    let mut net = SpreadNet::new(3, 808, false);
    net.nodes[1].has_clock = false;
    net.connect(0, 1, LinkMedium::Ble);
    net.connect(1, 2, LinkMedium::Ble);
    let m = net.post(0, "via clockless");
    net.settle(2_000);
    assert!(net.nodes[1].delivered_set.contains(&m.id()));
    assert!(net.nodes[2].delivered_set.contains(&m.id()));
    net.advance_ms(MESSAGE_LIFETIME_SECS * 1000 + 2_000, 3_600_000);
    assert_eq!(net.nodes[1].s.held_count(), 0);
    assert_eq!(net.nodes[2].s.held_count(), 0);

    // 2. Slightly skewed clocks (±5 min) still accept messages and show sensible order.
    let mut s = Spread::new(Box::new(TestRng(809)));
    let link = LinkId(1);
    let peer = test_code(81);
    let clock = Clock {
        mono_ms: 0,
        wall_secs: Some(1_766_600_000),
    };
    s.handle(
        clock,
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    let skew_msg = make_msg(&test_ident(1), 1_766_600_300, "Skew", "5m ahead");
    s.handle(
        clock,
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Have {
                sender: peer,
                class: CLASS_CHANNEL,
                entries: vec![HaveEntry {
                    id: skew_msg.id(),
                    author_tag: skew_msg.author_tag(),
                    hops_left: 8,
                    age_secs: 10,
                }],
            },
        },
    );
    s.handle(
        clock,
        Input::Frame {
            link: Some(link),
            frame: SpreadFrame::Item {
                sender: peer,
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 10,
                bytes: skew_msg.wire_bytes().to_vec(),
            },
        },
    );
    assert_eq!(s.shown_wall_secs(&skew_msg.id()), Some(1_766_599_990));
    assert_eq!(s.clock_warning(), None);

    // 3. Wrong clock (2h behind -> sees messages in the future): warning triggers at >= 5 msgs / >= 3 authors.
    let mut behind = Spread::new(Box::new(TestRng(810)));
    let behind_clock = Clock {
        mono_ms: 0,
        wall_secs: Some(1_766_600_000 - 2 * 3600),
    };
    behind.handle(
        behind_clock,
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    for (i, a_idx) in [(0, 1_u32), (1, 1), (2, 2), (3, 2), (4, 3)] {
        let msg = make_msg(
            &unique_ident(a_idx),
            1_766_600_000 + i,
            "Auth",
            &format!("f{i}"),
        );
        behind.handle(
            behind_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        behind.handle(
            behind_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
        if i < 4 {
            assert_eq!(behind.clock_warning(), None, "too few messages at i={i}");
        }
    }
    assert_eq!(behind.clock_warning(), Some(ClockSkewDirection::Behind));

    // 4. Wrong clock (12h ahead -> messages with fresh travelled age appear expired).
    let mut ahead = Spread::new(Box::new(TestRng(811)));
    let ahead_clock = Clock {
        mono_ms: 0,
        wall_secs: Some(1_766_600_000 + 12 * 3600),
    };
    ahead.handle(
        ahead_clock,
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    for (i, a_idx) in [(0, 1_u32), (1, 1), (2, 2), (3, 2), (4, 3)] {
        let msg = make_msg(
            &unique_ident(a_idx),
            1_766_600_000 + i,
            "Auth",
            &format!("a{i}"),
        );
        ahead.handle(
            ahead_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs: 5,
                    }],
                },
            },
        );
        ahead.handle(
            ahead_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 5,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
    }
    assert_eq!(ahead.clock_warning(), Some(ClockSkewDirection::Ahead));

    // Fewer than 3 distinct authors (5 msgs from 2 authors) must NOT trigger warning.
    let mut two_authors = Spread::new(Box::new(TestRng(812)));
    two_authors.handle(
        behind_clock,
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Wifi,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    for i in 0..5_u32 {
        let msg = make_msg(
            &unique_ident(1 + i % 2),
            1_766_600_000 + i,
            "Auth",
            &format!("x{i}"),
        );
        two_authors.handle(
            behind_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Have {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    entries: vec![HaveEntry {
                        id: msg.id(),
                        author_tag: msg.author_tag(),
                        hops_left: 8,
                        age_secs: 0,
                    }],
                },
            },
        );
        two_authors.handle(
            behind_clock,
            Input::Frame {
                link: Some(link),
                frame: SpreadFrame::Item {
                    sender: peer,
                    class: CLASS_CHANNEL,
                    hops_left: 8,
                    age_secs: 0,
                    bytes: msg.wire_bytes().to_vec(),
                },
            },
        );
    }
    assert_eq!(two_authors.clock_warning(), None);
    println!(
        "CROWD clocks: clockless_ok skewed_5m_ok behind_warn_ok ahead_warn_ok two_authors_no_warn"
    );
}

#[test]
fn deterministic_pwn1_fuzz_smoke() {
    let mut rng = TestRng(0x1234_5678_9abc_def0);
    let mut s = Spread::new(Box::new(TestRng(99)));
    let link = LinkId(1);
    let peer = test_code(2);
    s.handle(
        base_clock(0),
        Input::NeighbourUp {
            link,
            neighbour: NeighbourKey(peer.0),
            medium: LinkMedium::Ble,
            own_code: test_code(1),
            peer_code: peer,
        },
    );
    for i in 0..1_000_usize {
        let len = i % (MAX_FRAME_BYTES + 20);
        let mut buf = vec![0_u8; len];
        rng.fill(&mut buf);
        if i % 3 == 0 && len >= 4 {
            buf[..4].copy_from_slice(PWN1_MAGIC);
        }
        if let Ok(frame) = SpreadFrame::decode(&buf) {
            let reencoded = frame.encode().unwrap();
            assert_eq!(reencoded, buf);
            let _ = s.handle(
                base_clock(i as u64),
                Input::Frame {
                    link: if i % 2 == 0 { Some(link) } else { None },
                    frame,
                },
            );
        }
        if i % 10 == 0 {
            let _ = s.handle(base_clock(i as u64), Input::Tick);
        }
        if i % 100 == 0 {
            let _ = validate_name("Kite");
            let _ = author_tag(&test_ident(1).public_key());
        }
    }
}

// ---- Short helpers for single-device rule tests ------------------------------------------

/// Wall time at `base_clock(0)`.
const W: u32 = 1_766_600_000;

fn sp(seed: u64) -> Spread {
    Spread::with_random_eight(Box::new(TestRng(seed)), false)
}

fn up(s: &mut Spread, ms: u64, l: u32, medium: LinkMedium) -> Vec<Output> {
    s.handle(
        base_clock(ms),
        Input::NeighbourUp {
            link: LinkId(l),
            neighbour: NeighbourKey(test_code(u64::from(l) + 5000).0),
            medium,
            own_code: test_code(u64::from(l) + 1),
            peer_code: test_code(u64::from(l) + 5000),
        },
    )
}

fn frame(s: &mut Spread, c: Clock, l: u32, frame: SpreadFrame) -> Vec<Output> {
    s.handle(
        c,
        Input::Frame {
            link: Some(LinkId(l)),
            frame,
        },
    )
}

fn entry(m: &NearbyMessage, hops_left: u8, age_secs: u16) -> HaveEntry {
    HaveEntry {
        id: m.id(),
        author_tag: m.author_tag(),
        hops_left,
        age_secs,
    }
}

fn have(s: &mut Spread, c: Clock, l: u32, m: &NearbyMessage, hops: u8, age: u16) -> Vec<Output> {
    let f = SpreadFrame::Have {
        sender: test_code(u64::from(l) + 5000),
        class: CLASS_CHANNEL,
        entries: vec![entry(m, hops, age)],
    };
    frame(s, c, l, f)
}

fn item(s: &mut Spread, c: Clock, l: u32, m: &NearbyMessage, hops: u8, age: u16) -> Vec<Output> {
    let f = SpreadFrame::Item {
        sender: test_code(u64::from(l) + 5000),
        class: CLASS_CHANNEL,
        hops_left: hops,
        age_secs: age,
        bytes: m.wire_bytes().to_vec(),
    };
    frame(s, c, l, f)
}

/// Offer and hand over one fresh message.
fn give(s: &mut Spread, ms: u64, l: u32, m: &NearbyMessage) -> Vec<Output> {
    let mut outs = have(s, base_clock(ms), l, m, 8, 0);
    outs.extend(item(s, base_clock(ms), l, m, 8, 0));
    outs
}

/// The IDs asked for over link `l`.
fn wanted(outs: &[Output], l: u32) -> Vec<MessageId> {
    outs.iter()
        .filter_map(|o| match o {
            Output::Send {
                link,
                frame: SpreadFrame::Want { ids, .. },
                ..
            } if *link == LinkId(l) => Some(ids.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn numbered(n: u32, sent_secs: u32) -> NearbyMessage {
    make_msg(&unique_ident(n), sent_secs, "Nam", &format!("m{n}"))
}

// ---- Rules found broken or untested by the review of cfa3c203 -----------------------------

#[test]
fn a_full_restored_store_still_takes_and_passes_on_new_messages() {
    let records: Vec<ExportedMessage> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| ExportedMessage {
            wire: numbered(i + 1, W - 100).wire_bytes().to_vec(),
            hops: 5,
            age_secs: 100,
            own: false,
            passed_on: false,
            shown_wall_secs: Some(u64::from(W) - 100),
        })
        .collect();
    let mut s = Spread::restore(records, 0, base_clock(0), Box::new(TestRng(1)));
    up(&mut s, 0, 1, LinkMedium::Wifi);
    up(&mut s, 0, 2, LinkMedium::Wifi);
    for i in 0..20_u32 {
        let ms = 1_000 + u64::from(i) * 1_000;
        let m = numbered(900 + i, W + i);
        give(&mut s, ms, 1, &m);
        assert!(s.get(&m.id()).is_some(), "new message {i} was not kept");
    }
    assert_eq!(s.held_count(), MAX_HELD_MESSAGES);
}

#[test]
fn false_hops_or_age_on_an_item_cost_only_the_liar() {
    for (hops, age) in [(0_u8, 0_u16), (8, 21_600), (8, 21_599), (8, 700)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let m = make_msg(&unique_ident(1), W, "Vic", "tim");
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        have(&mut s, base_clock(20), 2, &m, 8, 0);
        let outs = item(&mut s, base_clock(30), 1, &m, hops, age);
        assert!(s.get(&m.id()).is_none(), "hops={hops} age={age}");
        assert_eq!(
            wanted(&outs, 2),
            vec![m.id()],
            "hops={hops} age={age}: ask the next"
        );
        item(&mut s, base_clock(40), 2, &m, 8, 0);
        assert!(
            s.get(&m.id()).is_some(),
            "hops={hops} age={age}: honest copy refused"
        );
    }

    // Hops 0 and an age of 6 hours are things an honest device never sends.
    for (hops, age) in [(0_u8, 0_u16), (8, 21_600)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        for i in 0..BAD_ITEM_LIMIT as u32 {
            let m = numbered(i + 1, W);
            have(&mut s, base_clock(10), 1, &m, 8, 0);
            item(&mut s, base_clock(10), 1, &m, hops, age);
        }
        assert!(s.is_neighbour_muted(LinkId(1), 20), "hops={hops} age={age}");
    }

    // An age above what the signed time allows may be a wrong clock here: not punished.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..BAD_ITEM_LIMIT as u32 {
        let m = numbered(i + 1, W);
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        item(&mut s, base_clock(10), 1, &m, 8, 700);
    }
    assert!(!s.is_neighbour_muted(LinkId(1), 20));
    // Up to 10 minutes above the signed time is accepted.
    let m = numbered(99, W);
    have(&mut s, base_clock(30), 1, &m, 8, 0);
    item(&mut s, base_clock(30), 1, &m, 8, 600);
    assert!(s.get(&m.id()).is_some());
}

#[test]
fn a_slow_only_neighbour_still_delivers() {
    for one_way_ms in [100_u64, 2_400, 2_600, 9_000] {
        let mut net = SpreadNet::new(2, 1, false);
        net.connect(0, 1, LinkMedium::Ble);
        net.delay_ms = one_way_ms;
        let m = net.post(0, "hello");
        net.advance_ms(120_000, 100);
        assert!(
            net.nodes[1].delivered_set.contains(&m.id()),
            "one way {one_way_ms} ms"
        );
    }
}

#[test]
fn a_late_item_is_taken_and_a_lost_want_is_asked_again() {
    let m = numbered(1, W);
    // The reply comes after the 5 seconds.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    s.handle(base_clock(6_000), Input::Tick);
    item(&mut s, base_clock(6_100), 1, &m, 8, 0);
    assert!(s.get(&m.id()).is_some(), "late item refused");

    // No reply at all: the same neighbour is asked again, later.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    let mut asked_at = Vec::new();
    for t in (1_000..600_000).step_by(500) {
        if !wanted(&s.handle(base_clock(t), Input::Tick), 1).is_empty() {
            asked_at.push(t);
        }
    }
    assert!(asked_at.len() >= 2, "never asked again");
    assert!(asked_at.len() < MAX_WANT_ATTEMPTS, "asks for ever");
    assert!(asked_at[0] >= 10_000, "no pause before asking again");

    // With a second neighbour, that one is asked first.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    up(&mut s, 0, 2, LinkMedium::Wifi);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    have(&mut s, base_clock(20), 2, &m, 8, 0);
    let outs = s.handle(base_clock(5_010), Input::Tick);
    assert_eq!(wanted(&outs, 2), vec![m.id()]);
    assert!(wanted(&outs, 1).is_empty());
}

#[test]
fn a_body_is_sent_again_only_after_the_answer_timeout() {
    let m = numbered(1, W);
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
    let ask = |s: &mut Spread, ms: u64| {
        let f = SpreadFrame::Want {
            sender: test_code(5001),
            class: CLASS_CHANNEL,
            ids: vec![m.id()],
        };
        frame(s, base_clock(ms), 1, f)
    };
    let bodies = |outs: &[Output]| {
        outs.iter()
            .filter(|o| {
                matches!(
                    o,
                    Output::Send {
                        frame: SpreadFrame::Item { .. },
                        ..
                    }
                )
            })
            .count()
    };
    assert_eq!(bodies(&ask(&mut s, 100)), 1);
    // Asked again at once: nothing, and no `gone`, which would make the asker give up.
    assert!(ask(&mut s, 200).is_empty());
    assert_eq!(bodies(&ask(&mut s, 100 + WANT_TIMEOUT_MS)), 1);
    let mut total = 2;
    for i in 2..20_u64 {
        total += bodies(&ask(&mut s, 100 + i * WANT_TIMEOUT_MS));
    }
    assert_eq!(total, MAX_BODY_SENDS, "unbounded resending");
}

/// Ticks exactly when asked to; returns how many wake-ups did not move time forward.
fn wakeups_in_the_past(s: &mut Spread, from_ms: u64, wakeups: usize) -> (usize, u64) {
    let mut now = from_ms;
    for n in 0..wakeups {
        s.handle(base_clock(now), Input::Tick);
        match s.next_timer_ms() {
            Some(t) if t <= now => return (wakeups - n, now),
            Some(t) => now = t,
            None => break,
        }
    }
    (0, now)
}

#[test]
fn next_timer_is_never_in_the_past() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    s.handle(base_clock(5), Input::PrivateActivity { link: LinkId(1) });
    for i in 0..90_u32 {
        let m = numbered(i + 1, W);
        have(&mut s, base_clock(2_000), 1, &m, 8, 0);
        if i < 60 {
            item(&mut s, base_clock(2_000), 1, &m, 8, 0);
        }
    }
    assert_eq!(wakeups_in_the_past(&mut s, 2_000, 1_000).0, 0);

    // Muted and unmuted again, between sweeps.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..BAD_ITEM_LIMIT as u32 {
        let m = numbered(i + 1, W);
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        item(&mut s, base_clock(10), 1, &m, 0, 0);
    }
    s.handle(base_clock(BAD_PEER_MUTE_MS - 500), Input::Tick);
    assert_eq!(
        wakeups_in_the_past(&mut s, BAD_PEER_MUTE_MS + 100, 100).0,
        0
    );
}

#[test]
fn an_offer_waiting_for_budget_has_a_timer_for_the_next_place() {
    for (age, per_min, burst) in [
        (0_u16, DEVICE_LIVE_PER_MIN, DEVICE_LIVE_BURST),
        (600, DEVICE_HISTORY_PER_MIN, DEVICE_HISTORY_BURST),
    ] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        for i in 0..burst as u32 {
            let m = numbered(i + 1, W - u32::from(age));
            have(&mut s, base_clock(10), 1, &m, 8, age);
            item(&mut s, base_clock(10), 1, &m, 8, age);
        }
        let m = numbered(10_000, W - u32::from(age));
        assert!(wanted(&have(&mut s, base_clock(10), 1, &m, 8, age), 1).is_empty());
        let next_place = 10 + 60_000 / per_min;
        // Held messages also give timers (their end), which is hours later.
        let mut now = 10;
        let mut asked_at = None;
        for _ in 0..20 {
            now = s.next_timer_ms().expect("no timer for a waiting offer");
            if !wanted(&s.handle(base_clock(now), Input::Tick), 1).is_empty() {
                asked_at = Some(now);
                break;
            }
        }
        assert_eq!(asked_at, Some(next_place), "age {age}, woke up to {now}");
    }
}

#[test]
fn holding_messages_wakes_only_for_their_end() {
    for (wall_left, age) in [(true, 0_u16), (false, 18_000), (true, 18_000)] {
        let clock = |ms: u64| Clock {
            mono_ms: ms,
            wall_secs: wall_left.then(|| u64::from(W) + ms / 1000),
        };
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        let m = numbered(1, W - u32::from(age));
        have(&mut s, clock(10), 1, &m, 8, age);
        item(&mut s, clock(10), 1, &m, 8, age);
        let (mut now, mut wakeups, mut removed_at) = (10, 0, None);
        while let Some(next) = s.next_timer_ms() {
            now = next;
            wakeups += 1;
            assert!(wakeups < 20, "wakes all the time");
            let outs = s.handle(clock(now), Input::Tick);
            if outs.iter().any(|o| matches!(o, Output::Removed { .. })) {
                removed_at = Some(now);
            }
        }
        let left = (MESSAGE_LIFETIME_SECS - u64::from(age)) * 1000;
        let removed_at = removed_at.unwrap_or_else(|| panic!("never removed, at {now}"));
        assert!(
            removed_at.abs_diff(left) <= 1_100,
            "removed at {removed_at}, end {left}"
        );
    }
}

#[test]
fn the_best_of_all_offered_hops_is_kept() {
    for first_is_asked_about in [2_u8, 1] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        up(&mut s, 0, 3, LinkMedium::Wifi);
        let m = make_msg(&unique_ident(1), W, "Vic", "tim");
        have(&mut s, base_clock(10), 1, &m, first_is_asked_about, 0);
        have(&mut s, base_clock(20), 2, &m, 8, 0);
        item(&mut s, base_clock(30), 1, &m, first_is_asked_about, 0);
        assert_eq!(s.stored_hops(&m.id()), Some(MAX_RECEIVED_HOPS));
        // It goes on to the third neighbour with those hops.
        let outs = s.handle(base_clock(30 + HAVE_BATCH_MS), Input::Tick);
        assert!(outs.iter().any(|o| matches!(
            o,
            Output::Send { link: LinkId(3), frame: SpreadFrame::Have { entries, .. }, .. }
                if entries[0].hops_left == MAX_RECEIVED_HOPS
        )));
    }
}

fn count_items_haves(outs: &[Output]) -> (usize, usize) {
    let sends = outs.iter().filter_map(|o| match o {
        Output::Send { frame, .. } => Some(frame),
        _ => None,
    });
    sends.fold((0, 0), |(items, haves), f| match f {
        SpreadFrame::Item { .. } => (items + 1, haves),
        SpreadFrame::Have { .. } => (items, haves + 1),
        _ => (items, haves),
    })
}

/// A store of 200 messages, then one new neighbour of the given kind.
#[test]
fn only_a_few_frames_are_on_the_way_until_they_are_written() {
    for (medium, max_items) in [
        (LinkMedium::Ble, MAX_OUTSTANDING_BLE),
        (LinkMedium::Wifi, MAX_OUTSTANDING_WIFI),
    ] {
        let records = (0..MAX_HELD_MESSAGES as u32)
            .map(|i| ExportedMessage {
                wire: numbered(i + 1, W).wire_bytes().to_vec(),
                hops: 5,
                age_secs: 1,
                own: false,
                passed_on: false,
                shown_wall_secs: None,
            })
            .collect();
        let mut s = Spread::restore(records, 0, base_clock(0), Box::new(TestRng(1)));
        let outs = up(&mut s, 0, 2, medium);
        assert_eq!(count_items_haves(&outs), (0, 1), "one `have` at a time");

        let ids = s.held_ids();
        let mut on_way: VecDeque<u64> = numbers(&outs); // the `have`
        let mut items = 0;
        for chunk in ids.chunks(MAX_WANT_IDS) {
            let f = SpreadFrame::Want {
                sender: test_code(5002),
                class: CLASS_CHANNEL,
                ids: chunk.to_vec(),
            };
            let outs = frame(&mut s, base_clock(10), 2, f);
            let (i, h) = count_items_haves(&outs);
            assert_eq!(h, 0);
            items += i;
            on_way.extend(numbers(&outs));
        }
        assert_eq!(items, max_items, "items on the way");

        // Each write frees one place, until all 200 bodies and all 4 `have` frames are out.
        let mut haves = 1;
        while let Some(number) = on_way.pop_front() {
            let written = Input::Written {
                link: LinkId(2),
                number,
            };
            let outs = s.handle(base_clock(20), written);
            let (i, h) = count_items_haves(&outs);
            items += i;
            haves += h;
            on_way.extend(numbers(&outs));
            assert!(on_way.len() <= max_items + 1);
        }
        assert_eq!((items, haves), (MAX_HELD_MESSAGES, 4));
    }
}

#[test]
fn an_asked_for_item_is_never_dropped_for_lack_of_budget() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    // Use up the history budget.
    for i in 0..DEVICE_HISTORY_BURST as u32 {
        let m = numbered(i + 1, W - 600);
        have(&mut s, base_clock(1), 1, &m, 8, 600);
        item(&mut s, base_clock(1), 1, &m, 8, 600);
    }
    // Offered as fresh, but the author's clock is 3 minutes slow.
    let m = numbered(9_000, W - 180);
    let outs = have(&mut s, base_clock(100), 1, &m, 8, 0);
    assert_eq!(wanted(&outs, 1), vec![m.id()]);
    item(&mut s, base_clock(200), 1, &m, 8, 0);
    assert!(s.get(&m.id()).is_some(), "fetched and thrown away");
}

#[test]
fn every_fetched_body_costs_device_budget() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let one_name = unique_ident(1);
    let mut asked = 0;
    for i in 0..400_u32 {
        let m = make_msg(&one_name, W, "Spm", &format!("{i}"));
        let outs = have(&mut s, base_clock(1), 1, &m, 8, 0);
        asked += wanted(&outs, 1).len();
        item(&mut s, base_clock(1), 1, &m, 8, 0);
    }
    assert_eq!(asked, DEVICE_LIVE_BURST as usize);

    // Also bodies with a broken signature.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..5_u32 {
        let m = numbered(i + 1, W);
        have(&mut s, base_clock(1), 1, &m, 8, 0);
        let mut bytes = m.wire_bytes().to_vec();
        *bytes.last_mut().unwrap() ^= 1;
        let f = SpreadFrame::Item {
            sender: test_code(5001),
            class: CLASS_CHANNEL,
            hops_left: 8,
            age_secs: 0,
            bytes,
        };
        frame(&mut s, base_clock(1), 1, f);
    }
    let left = s
        .live_in_bucket
        .available_tokens(1, DEVICE_LIVE_PER_MIN, DEVICE_LIVE_BURST);
    assert_eq!(left, DEVICE_LIVE_BURST - 5);
}

fn up_as(s: &mut Spread, ms: u64, l: u32, neighbour: u64) {
    s.handle(
        base_clock(ms),
        Input::NeighbourUp {
            link: LinkId(l),
            neighbour: NeighbourKey(test_code(neighbour).0),
            medium: LinkMedium::Wifi,
            own_code: test_code(u64::from(l) + 1),
            peer_code: test_code(u64::from(l) + 5000),
        },
    );
}

fn down(s: &mut Spread, ms: u64, l: u32) {
    s.handle(base_clock(ms), Input::NeighbourDown { link: LinkId(l) });
}

#[test]
fn reconnecting_does_not_reset_mute_or_budgets() {
    let bad = |s: &mut Spread, l: u32, n: u32| {
        let m = numbered(n, W);
        have(s, base_clock(10), l, &m, 8, 0);
        item(s, base_clock(10), l, &m, 0, 0);
    };
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    for n in 1..BAD_ITEM_LIMIT as u32 {
        bad(&mut s, 1, n);
    }
    down(&mut s, 20, 1);
    up_as(&mut s, 30, 2, 77);
    assert!(!s.is_neighbour_muted(LinkId(2), 40));
    bad(&mut s, 2, 100);
    assert!(
        s.is_neighbour_muted(LinkId(2), 40),
        "bad items were forgotten"
    );
    down(&mut s, 50, 2);
    up_as(&mut s, 60, 3, 77);
    assert!(s.is_neighbour_muted(LinkId(3), 70), "mute was forgotten");
    assert!(!s.is_neighbour_muted(LinkId(3), 10 + BAD_PEER_MUTE_MS));
    // Somebody else is not muted.
    up_as(&mut s, 80, 4, 78);
    assert!(!s.is_neighbour_muted(LinkId(4), 90));

    // Offers: 400 at once, then 120 a minute.
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    for i in 0..NEIGHBOUR_OFFER_BURST as u32 {
        have(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
    }
    down(&mut s, 20, 1);
    up_as(&mut s, 30, 2, 77);
    let m = numbered(5_000, W);
    assert!(wanted(&have(&mut s, base_clock(40), 2, &m, 8, 0), 2).is_empty());

    // Given out: 200 at once, then 90 a minute.
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    let ask_all = |s: &mut Spread, ms: u64, l: u32| {
        let mut bodies = 0;
        for chunk in ids.chunks(MAX_WANT_IDS) {
            let f = SpreadFrame::Want {
                sender: test_code(u64::from(l) + 5000),
                class: CLASS_CHANNEL,
                ids: chunk.to_vec(),
            };
            let mut outs = frame(s, base_clock(ms), l, f);
            while !outs.is_empty() {
                bodies += count_items_haves(&outs).0;
                outs = write_all(s, ms, &outs);
            }
        }
        bodies
    };
    up_as(&mut s, 0, 1, 77);
    assert_eq!(ask_all(&mut s, 10, 1), NEIGHBOUR_GIVE_BURST as usize);
    down(&mut s, 20, 1);
    up_as(&mut s, 30, 2, 77);
    assert_eq!(ask_all(&mut s, 40, 2), 0, "give-out budget was reset");
}

#[test]
fn links_with_one_key_share_mute_and_budgets() {
    let bad = |s: &mut Spread, l: u32, n: u32| {
        let m = numbered(n, W);
        have(s, base_clock(10), l, &m, 8, 0);
        item(s, base_clock(10), l, &m, 0, 0);
    };
    // The bad items of both links count together, and the mute holds for both.
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    up_as(&mut s, 0, 2, 77);
    for n in 1..BAD_ITEM_LIMIT as u32 {
        bad(&mut s, 1, n);
    }
    bad(&mut s, 2, 100);
    assert!(s.is_neighbour_muted(LinkId(1), 20), "first link");
    assert!(s.is_neighbour_muted(LinkId(2), 20), "second link");
    // The link that ends last does not overwrite the mute.
    down(&mut s, 30, 1);
    down(&mut s, 40, 2);
    up_as(&mut s, 50, 3, 77);
    assert!(s.is_neighbour_muted(LinkId(3), 60), "mute was forgotten");

    // 400 offers at once per neighbour, however many links it has.
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    up_as(&mut s, 0, 2, 77);
    for i in 0..NEIGHBOUR_OFFER_BURST as u32 {
        have(&mut s, base_clock(10), 1 + i % 2, &numbered(i + 1, W), 8, 0);
    }
    let offers: usize = s.neighbours.values().map(|nb| nb.offers.len()).sum();
    have(&mut s, base_clock(10), 2, &numbered(9_000, W), 8, 0);
    let after: usize = s.neighbours.values().map(|nb| nb.offers.len()).sum();
    assert_eq!(after, offers, "the second link had its own offer budget");

    // 200 bodies at once per neighbour.
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    up_as(&mut s, 0, 1, 77);
    up_as(&mut s, 0, 2, 77);
    assert_eq!(served(&mut s, 10, 1, &ids), NEIGHBOUR_GIVE_BURST as usize);
    assert_eq!(served(&mut s, 10, 2, &ids), 0, "a second give-out budget");
}

#[test]
fn a_reconnecting_flooder_does_not_push_out_a_linked_neighbour() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 1);
    let (mut n, mut ms) = (0_u32, 0_u64);
    let mut next = |ms: &mut u64| {
        n += 1;
        *ms += 1_100;
        numbered(n, W + (*ms / 1000) as u32)
    };
    let honest: Vec<MessageId> = (0..NEIGHBOUR_KEEP_FLOOR)
        .map(|_| {
            let m = next(&mut ms);
            give(&mut s, ms, 1, &m);
            m.id()
        })
        .collect();
    for r in 0..40_u32 {
        let l = 100 + r;
        // A new address each time, so nothing but the grouping helps.
        up_as(&mut s, ms, l, 1_000 + u64::from(r));
        for _ in 0..10 {
            let m = next(&mut ms);
            give(&mut s, ms, l, &m);
        }
        down(&mut s, ms, l);
    }
    assert_eq!(s.held_count(), MAX_HELD_MESSAGES);
    let kept = honest.iter().filter(|id| s.get(id).is_some()).count();
    assert_eq!(kept, NEIGHBOUR_KEEP_FLOOR);
}

#[test]
fn memory_per_name_ends_without_a_wall_clock() {
    let clock = |mono_ms| Clock {
        mono_ms,
        wall_secs: None,
    };
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..3_000_u32 {
        let t = u64::from(i) * 1_100;
        let m = numbered(i + 1, W);
        have(&mut s, clock(t), 1, &m, 8, 0);
        item(&mut s, clock(t), 1, &m, 8, 0);
    }
    s.handle(clock(48 * 3_600_000), Input::Tick);
    assert_eq!(s.held_count(), 0);
    assert_eq!(s.author_signed_times.len(), 0);

    // And it is capped while the names are still young.
    let mut s = sp(1);
    for i in 0..(MAX_TRACKED_AUTHORS as u32 + 50) {
        s.handle(
            clock(u64::from(i)),
            Input::LocalMessage {
                message: numbered(i + 1, W),
            },
        );
    }
    assert_eq!(s.author_signed_times.len(), MAX_TRACKED_AUTHORS);
}

#[test]
fn without_a_clock_a_future_date_does_not_keep_a_message_longer() {
    let clock = |mono_ms| Clock {
        mono_ms,
        wall_secs: None,
    };
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let mut feed = |m: &NearbyMessage, t: u64| {
        have(&mut s, clock(t), 1, m, 8, 0);
        item(&mut s, clock(t), 1, m, 8, 0);
    };
    let future: Vec<NearbyMessage> = (0..100_u32)
        .map(|i| numbered(i + 1, u32::MAX - i))
        .collect();
    for (i, m) in future.iter().enumerate() {
        feed(m, i as u64 * 1_100);
    }
    let later: Vec<NearbyMessage> = (0..300_u32).map(|i| numbered(5_000 + i, W + i)).collect();
    for (i, m) in later.iter().enumerate() {
        feed(m, 120_000 + i as u64 * 1_100);
    }
    let kept = |list: &[NearbyMessage]| list.iter().filter(|m| s.get(&m.id()).is_some()).count();
    assert_eq!((kept(&future), kept(&later)), (0, MAX_HELD_MESSAGES));
    // The screen shows them in the same order.
    let shown: Vec<MessageId> = s.visible_messages().iter().map(|m| m.id()).collect();
    let arrived: Vec<MessageId> = later[100..].iter().map(NearbyMessage::id).collect();
    assert_eq!(shown, arrived);

    // The 30 of one name go by the same rule.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let one = unique_ident(1);
    let mut sent = Vec::new();
    for i in 0..40_u32 {
        // The first ten are dated far ahead.
        let at = if i < 10 {
            u32::MAX - 100_000 + i * 100
        } else {
            W + i * 100
        };
        let m = make_msg(&one, at, "Nam", "x");
        let t = u64::from(i) * 13_000;
        have(&mut s, clock(t), 1, &m, 8, 0);
        item(&mut s, clock(t), 1, &m, 8, 0);
        sent.push(m.id());
    }
    assert!(sent[10..].iter().all(|id| s.get(id).is_some()));
}

#[test]
fn a_flood_of_names_does_not_make_the_phone_forget_known_people() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let alice = unique_ident(999_999);
    give(&mut s, 0, 1, &make_msg(&alice, W, "Ali", "x"));
    let bob = unique_ident(999_998);
    give(&mut s, 1, 1, &make_msg(&bob, W, "Bob", "x"));
    let tag = author_tag(&alice.public_key());
    for i in 0..(MAX_TRACKED_AUTHORS as u32 + 900) {
        let ms = 1_000 + u64::from(i) * 1_010;
        give(&mut s, ms, 1, &numbered(i + 1, W + (ms / 1000) as u32));
        if ms > KNOWN_AUTHOR_AGE_MS {
            assert!(s.is_known_author(&tag, ms), "forgotten at message {i}");
        }
    }
    assert_eq!(s.author_tag_first_seen.len(), MAX_TRACKED_AUTHORS);
}

#[test]
fn a_newer_message_format_is_ignored_and_remembered_but_not_punished() {
    // (byte to change, new value): another version, another kind, and a text a newer version
    // might allow (here: a tab).
    for (at, value) in [(0_usize, 2_u8), (1, 1), (usize::MAX, b'\t')] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let mut asked_again = false;
        for i in 0..BAD_ITEM_LIMIT as u32 + 2 {
            let ident = unique_ident(i + 1);
            let m = make_msg(&ident, W, "New", "xx");
            let mut bytes = m.wire_bytes()[..m.wire_bytes().len() - 64].to_vec();
            let at = at.min(bytes.len() - 1);
            bytes[at] = value;
            let signature = ident.sign(crate::nearby::MSG_SIGN_DOMAIN, &bytes).unwrap();
            bytes.extend_from_slice(&signature);
            let new_id = message_id_from_wire(&bytes).unwrap();
            let offer = HaveEntry {
                id: new_id,
                ..entry(&m, 8, 0)
            };
            let have_it = |l: u32| SpreadFrame::Have {
                sender: test_code(u64::from(l) + 5000),
                class: CLASS_CHANNEL,
                entries: vec![offer],
            };
            frame(&mut s, base_clock(10), 1, have_it(1));
            let f = SpreadFrame::Item {
                sender: test_code(5001),
                class: CLASS_CHANNEL,
                hops_left: 8,
                age_secs: 0,
                bytes,
            };
            frame(&mut s, base_clock(10), 1, f);
            asked_again |= !wanted(&frame(&mut s, base_clock(20), 2, have_it(2)), 2).is_empty();
        }
        assert!(!s.is_neighbour_muted(LinkId(1), 30), "changed byte {value}");
        assert!(!asked_again, "not remembered, changed byte {value}");
    }
}

#[test]
fn every_neighbour_that_offers_a_wanted_id_is_kept_and_asked_in_turn() {
    let mut s = sp(1);
    for l in 1..=6 {
        up(&mut s, 0, l, LinkMedium::Wifi);
    }
    let m = numbered(1, W);
    for l in 1..=6 {
        have(&mut s, base_clock(10), l, &m, 8, 0);
    }
    let mut asked = vec![1];
    for i in 1..6_u64 {
        let outs = s.handle(base_clock(10 + i * WANT_TIMEOUT_MS), Input::Tick);
        asked.extend((1..=6).filter(|&l| !wanted(&outs, l).is_empty()));
    }
    assert_eq!(asked, vec![1, 2, 3, 4, 5, 6]);
}

#[test]
fn silent_neighbours_do_not_keep_a_message_from_an_honest_one() {
    for (liars, one_key) in [(3_u32, false), (4, false), (8, false), (4, true)] {
        let mut s = sp(1);
        for l in 1..=liars {
            let key = if one_key { 77 } else { 100 + u64::from(l) };
            up_as(&mut s, 0, l, key);
        }
        let honest = liars + 1;
        up_as(&mut s, 0, honest, 99);
        let m = numbered(1, W);
        for l in 1..=liars {
            have(&mut s, base_clock(10), l, &m, 8, 0);
        }
        let mut outs = have(&mut s, base_clock(500), honest, &m, 8, 0);
        let mut asked_at = None;
        for ms in (500..120_000_u64).step_by(100) {
            if wanted(&outs, honest).contains(&m.id()) {
                asked_at = Some(ms);
                break;
            }
            outs = s.handle(base_clock(ms + 100), Input::Tick);
        }
        // One silent answer is waited for per neighbour, not per link.
        let keys = if one_key { 1 } else { u64::from(liars) };
        let latest = keys * WANT_TIMEOUT_MS + 1_000;
        assert!(
            asked_at.is_some_and(|at| at <= latest),
            "{liars} liars, one key {one_key}: asked at {asked_at:?}"
        );
    }
}

#[test]
fn saying_gone_and_offering_again_does_not_get_a_silent_neighbour_asked_at_once() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    s.handle(base_clock(5_010), Input::Tick);
    let gone = SpreadFrame::Gone {
        sender: test_code(5001),
        ids: vec![m.id()],
    };
    frame(&mut s, base_clock(5_020), 1, gone);
    assert!(wanted(&have(&mut s, base_clock(5_030), 1, &m, 8, 0), 1).is_empty());
    // The pause still ends.
    let outs = s.handle(base_clock(40_000), Input::Tick);
    assert_eq!(wanted(&outs, 1), vec![m.id()]);
}

/// An ID nobody holds.
fn unknown_id(n: u32) -> MessageId {
    let mut b = [7_u8; 16];
    b[..4].copy_from_slice(&n.to_be_bytes());
    MessageId(b)
}

/// A `want` from link `l` for 8 IDs nobody holds.
fn want_unknown(l: u32, n: u32) -> SpreadFrame {
    SpreadFrame::Want {
        sender: test_code(u64::from(l) + 5000),
        class: CLASS_CHANNEL,
        ids: (0..MAX_WANT_IDS as u32)
            .map(|i| unknown_id(n * MAX_WANT_IDS as u32 + i))
            .collect(),
    }
}

fn sends(outs: &[Output]) -> usize {
    outs.iter()
        .filter(|o| matches!(o, Output::Send { .. }))
        .count()
}

#[test]
fn a_flood_of_want_frames_has_one_gone_waiting_at_most() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let mut sent = 0;
    for n in 0..10_000 {
        sent += sends(&frame(&mut s, base_clock(1), 1, want_unknown(1, n)));
    }
    assert_eq!(sent, 1, "`gone` frames handed to a link that wrote nothing");
}

#[test]
fn a_neighbour_may_send_600_frames_at_once_and_then_600_a_minute() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    up_as(&mut s, 0, 2, 77);
    // Every `gone` is written at once, so only the frame budget holds the answers back.
    let flood = |s: &mut Spread, ms: u64, l: u32| {
        let mut answered = 0;
        for n in 0..1_000 {
            let outs = frame(s, base_clock(ms), l, want_unknown(l, n));
            answered += sends(&outs);
            write_all(s, ms, &outs);
        }
        answered
    };
    assert_eq!(flood(&mut s, 10, 1), NEIGHBOUR_FRAME_BURST as usize);
    assert_eq!(flood(&mut s, 10, 2), 0, "a second link had its own budget");
    assert_eq!(flood(&mut s, 60_010, 1), NEIGHBOUR_FRAME_PER_MIN as usize);

    // `have` and `gone` count too: offering and taking back does not run the scheduler for ever.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    for _ in 0..1_000 {
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        let gone = SpreadFrame::Gone {
            sender: test_code(5001),
            ids: vec![m.id()],
        };
        frame(&mut s, base_clock(10), 1, gone);
    }
    assert!(
        s.schedule_runs <= NEIGHBOUR_FRAME_BURST + 1,
        "{}",
        s.schedule_runs
    );

    // A body that was asked for is taken whatever the frame budget says.
    let other = numbered(2, W);
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    have(&mut s, base_clock(10), 1, &other, 8, 0);
    for n in 0..700 {
        frame(&mut s, base_clock(10), 1, want_unknown(1, n));
    }
    item(&mut s, base_clock(10), 1, &other, 8, 0);
    assert!(s.get(&other.id()).is_some());
}

#[test]
fn what_does_not_fit_the_waiting_gone_is_left_out() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let mut first = Vec::new();
    for n in 0..100 {
        first.extend(frame(&mut s, base_clock(1), 1, want_unknown(1, n)));
    }
    let outs = write_all(&mut s, 2, &first);
    let lens: Vec<usize> = outs
        .iter()
        .filter_map(|o| match o {
            Output::Send {
                frame: SpreadFrame::Gone { ids, .. },
                ..
            } => Some(ids.len()),
            _ => None,
        })
        .collect();
    assert_eq!(lens, vec![MAX_GONE_IDS]);
    assert_eq!(sends(&write_all(&mut s, 3, &outs)), 0);
}

#[test]
fn a_missing_written_report_does_not_stop_the_link() {
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..20)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    up(&mut s, 0, 1, LinkMedium::Ble);
    let want = |ids: &[MessageId]| SpreadFrame::Want {
        sender: test_code(5001),
        class: CLASS_CHANNEL,
        ids: ids.to_vec(),
    };
    // Nothing of this link is ever reported.
    let outs = frame(&mut s, base_clock(10), 1, want(&ids[..2]));
    assert_eq!(count_items_haves(&outs).0, 2);
    let mut bodies = 0;
    for (i, id) in ids.iter().enumerate().skip(2) {
        let ms = i as u64 * 61_000;
        bodies += count_items_haves(&frame(&mut s, base_clock(ms), 1, want(&[*id]))).0;
    }
    assert_eq!(bodies, 18);
}

#[test]
fn an_own_message_is_passed_on_only_once_its_body_is_written() {
    let mut s = sp(1);
    let m = numbered(1, W);
    s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
    up(&mut s, 0, 1, LinkMedium::Ble);
    let want = SpreadFrame::Want {
        sender: test_code(5001),
        class: CLASS_CHANNEL,
        ids: vec![m.id()],
    };
    assert_eq!(
        count_items_haves(&frame(&mut s, base_clock(10), 1, want)).0,
        1
    );
    assert_eq!(s.is_own_passed_on(&m.id()), Some(false));
}

#[test]
fn bodies_that_wait_for_a_lost_report_go_on_by_the_timer_alone() {
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..6)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    up(&mut s, 0, 1, LinkMedium::Ble);
    let want = SpreadFrame::Want {
        sender: test_code(5001),
        class: CLASS_CHANNEL,
        ids,
    };
    let first = frame(&mut s, base_clock(10), 1, want);
    let mut bodies = count_items_haves(&first).0;
    let mut now = 10;
    while bodies < 6 {
        now = s.next_timer_ms().expect("no timer for waiting bodies");
        assert!(now <= 3 * WRITE_LAPSE_MS, "still {bodies} bodies");
        bodies += count_items_haves(&s.handle(base_clock(now), Input::Tick)).0;
    }
    assert!(now >= 2 * WRITE_LAPSE_MS);
    // A report that comes after the place has lapsed still counts.
    assert_eq!(s.is_own_passed_on(&s.held_ids()[0]), Some(false));
    let outs = write_all(&mut s, now + 1, &first);
    assert!(
        outs.iter().any(|o| matches!(o, Output::OwnPassedOn { .. })),
        "{outs:?}"
    );
}

/// The `have` frames of one link up to `until_ms`, waking only by the timer and writing
/// everything at once: when each was sent, and what it listed.
fn haves_by_timer(
    s: &mut Spread,
    mut outs: Vec<Output>,
    mut now: u64,
    until_ms: u64,
) -> Vec<(u64, Vec<MessageId>)> {
    let mut frames = Vec::new();
    loop {
        for o in &outs {
            if let Output::Send {
                frame: SpreadFrame::Have { entries, .. },
                ..
            } = o
            {
                frames.push((now, entries.iter().map(|e| e.id).collect()));
            }
        }
        if !numbers(&outs).is_empty() {
            outs = write_all(s, now, &outs);
            continue;
        }
        match s.next_timer_ms() {
            Some(next) if next <= until_ms => {
                assert!(next > now, "a timer in the past");
                now = next;
                outs = s.handle(base_clock(now), Input::Tick);
            }
            _ => return frames,
        }
    }
}

#[test]
fn what_a_neighbour_has_not_shown_to_have_is_offered_again_slowly() {
    let mut s = sp(1);
    let ids: BTreeSet<MessageId> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    let outs = up(&mut s, 1_000, 1, LinkMedium::Wifi);
    let hour = 3_600_000;
    let frames = haves_by_timer(&mut s, outs, 1_000, hour);
    // The first four are the newcomer's, at once. Then one frame every five minutes for a
    // round of four, and every ten for the next, as nothing is asked for.
    let repeats: Vec<_> = frames.iter().filter(|(at, _)| *at > 1_000).collect();
    assert_eq!(repeats.len(), 8);
    for pair in repeats.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= 300_000);
    }
    let first_cycle: BTreeSet<MessageId> = repeats[..4]
        .iter()
        .flat_map(|(_, ids)| ids.clone())
        .collect();
    assert_eq!(first_cycle, ids, "the whole store in four frames");

    // What the neighbour shows to have is left out; when that is everything, nothing wakes
    // the phone for it.
    let mut rest: Vec<MessageId> = ids.iter().copied().collect();
    let keep = rest.split_off(rest.len() - 3);
    let offer = |ids: &[MessageId]| SpreadFrame::Have {
        sender: test_code(5001),
        class: CLASS_CHANNEL,
        entries: ids
            .iter()
            .map(|&id| HaveEntry {
                id,
                author_tag: AuthorTag([0; 4]),
                hops_left: 1,
                age_secs: 0,
            })
            .collect(),
    };
    let mut outs = Vec::new();
    for chunk in rest.chunks(MAX_HAVE_ITEMS) {
        outs.extend(frame(&mut s, base_clock(hour), 1, offer(chunk)));
    }
    let frames = haves_by_timer(&mut s, outs, hour, hour + 1_800_000);
    assert!(!frames.is_empty());
    for (_, listed) in &frames {
        assert_eq!(
            listed.iter().copied().collect::<BTreeSet<_>>(),
            keep.iter().copied().collect()
        );
    }
    let outs = frame(&mut s, base_clock(hour + 1_800_000), 1, offer(&keep));
    let frames = haves_by_timer(&mut s, outs, hour + 1_800_000, 2 * hour);
    assert_eq!(frames, Vec::new());
    assert!(
        s.next_timer_ms().is_some_and(|t| t > 5 * hour),
        "wakes for nothing"
    );
}

#[test]
fn a_late_answer_does_not_take_the_place_reserved_for_another() {
    for age in [0_u16, 600] {
        let sent = W - u32::from(age);
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let late = numbered(1, sent);
        let in_time = numbered(2, sent);
        have(&mut s, base_clock(10), 1, &late, 8, age);
        s.handle(base_clock(5_010), Input::Tick);
        // One place is left, and it is promised to the second neighbour's answer.
        s.live_in_bucket.units = MS_PER_MIN;
        s.history_in_bucket.units = MS_PER_MIN;
        let outs = have(&mut s, base_clock(5_010), 2, &in_time, 8, age);
        assert_eq!(wanted(&outs, 2), vec![in_time.id()]);
        item(&mut s, base_clock(5_011), 1, &late, 8, age);
        assert!(
            s.get(&late.id()).is_none(),
            "age {age}: took a promised place"
        );
        item(&mut s, base_clock(5_012), 2, &in_time, 8, age);
        assert!(s.get(&in_time.id()).is_some(), "age {age}");
    }
}

/// The same ID as the promised answer is no exception: a neighbour would wait until the next
/// one is asked and then use that place for a copy that is false, without a bad item.
#[test]
fn a_late_false_copy_does_not_take_the_place_of_the_next_neighbour_asked_for_it() {
    for (hops, age) in [(8_u8, 21_599_u16), (0, 0)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let m = numbered(1, W);
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        have(&mut s, base_clock(10), 2, &m, 8, 0);
        let outs = s.handle(base_clock(5_010), Input::Tick);
        assert_eq!(wanted(&outs, 2), vec![m.id()]);
        // The one place left is the one promised to the second.
        s.live_in_bucket.units = MS_PER_MIN;
        s.live_in_bucket.at_ms = 5_011;
        item(&mut s, base_clock(5_011), 1, &m, hops, age);
        item(&mut s, base_clock(5_012), 2, &m, 8, 0);
        assert!(s.get(&m.id()).is_some(), "hops {hops} age {age}");
    }
}

#[test]
fn without_a_clock_no_body_is_believed_older_than_any_offer_of_it() {
    let c = |ms| Clock {
        mono_ms: ms,
        wall_secs: None,
    };
    // What the sender of the body offered, and what another neighbour offered, if any.
    for (own, other) in [(0_u16, None), (0, Some(0_u16)), (21_599, Some(0))] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let m = numbered(1, W);
        have(&mut s, c(10), 1, &m, 8, own);
        if let Some(other) = other {
            have(&mut s, c(20), 2, &m, 8, other);
        }
        item(&mut s, c(30), 1, &m, 8, 21_599);
        assert!(s.get(&m.id()).is_some(), "own {own} other {other:?}");
        s.handle(c(700_000), Input::Tick);
        assert!(
            s.get(&m.id()).is_some(),
            "ended early: own {own} other {other:?}"
        );
    }
    // An honest age is kept as it is.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(2, W);
    have(&mut s, c(10), 1, &m, 8, 5_000);
    item(&mut s, c(2_010), 1, &m, 8, 5_002);
    assert_eq!(s.export(2_010)[0].age_secs, 5_002);
}

#[test]
fn more_hops_offered_while_the_body_is_on_its_way_are_kept() {
    // Raised before the answer is overdue, and after.
    for overdue in [false, true] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        let m = numbered(1, W);
        have(&mut s, base_clock(10), 1, &m, 1, 0);
        if overdue {
            s.handle(base_clock(5_010), Input::Tick);
        }
        have(&mut s, base_clock(5_500), 1, &m, 7, 0);
        item(&mut s, base_clock(5_600), 1, &m, 1, 0);
        assert_eq!(s.stored_hops(&m.id()), Some(6), "overdue {overdue}");
    }
}

#[test]
fn an_author_whose_clock_is_fast_is_still_taken_after_travelling() {
    // The author's clock is 11 minutes fast; this device and the neighbour are right.
    for minutes in [5_u16, 11, 12, 60] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        let m = numbered(1, W + 11 * 60);
        let age = minutes * 60;
        let ms = u64::from(age) * 1_000 + 10;
        have(&mut s, base_clock(ms), 1, &m, 8, age);
        item(&mut s, base_clock(ms), 1, &m, 8, age);
        assert!(s.get(&m.id()).is_some(), "after {minutes} min");
    }
    // A neighbour that lies the same way in its offer and in the body costs 10 minutes of the
    // message's life at most.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(2, W);
    have(&mut s, base_clock(10), 1, &m, 8, 21_599);
    item(&mut s, base_clock(10), 1, &m, 8, 21_599);
    let kept = s.export(10);
    assert_eq!(kept.len(), 1);
    assert!(u64::from(kept[0].age_secs) <= FUTURE_TOLERANCE_SECS);
}

#[test]
fn unbroken_private_traffic_still_lets_a_want_through_now_and_then() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let private = |s: &mut Spread, ms: u64| {
        s.handle(base_clock(ms), Input::PrivateActivity { link: LinkId(1) })
    };
    private(&mut s, 0);
    for i in 0..20 {
        have(&mut s, base_clock(1), 1, &numbered(i + 1, W), 8, 0);
    }
    // A private frame every 0.9 s for a minute. Woken by the timer and by those frames.
    let (mut now, mut next_private, mut asked) = (1_u64, 900_u64, Vec::new());
    while now < 60_000 {
        let timer = s.next_timer_ms().unwrap_or(u64::MAX);
        assert!(timer > now);
        now = timer.min(next_private);
        let outs = if now == next_private {
            next_private += 900;
            private(&mut s, now)
        } else {
            s.handle(base_clock(now), Input::Tick)
        };
        for id in wanted(&outs, 1) {
            asked.push(now);
            // Answer at once, so that only the pause holds the next one back.
            let m = (0..20).map(|i| numbered(i + 1, W)).find(|m| m.id() == id);
            item(&mut s, base_clock(now), 1, &m.unwrap(), 8, 0);
        }
    }
    assert!((10..=12).contains(&asked.len()), "{asked:?}");
    assert!(asked[0] >= PRIVATE_TRICKLE_MS);
    for pair in asked.windows(2) {
        assert!(pair[1] - pair[0] >= PRIVATE_TRICKLE_MS, "{asked:?}");
    }
}

// ---- Bounds that no test guarded --------------------------------------------------------

#[test]
fn an_id_is_given_up_after_five_unanswered_asks_however_often_it_is_offered() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    let mut asked = Vec::new();
    // Offered again every second, woken every second.
    for second in 0..600_u64 {
        let ms = second * 1_000 + 10;
        let mut outs = have(&mut s, base_clock(ms), 1, &m, 8, 0);
        outs.extend(s.handle(base_clock(ms + 1), Input::Tick));
        if !wanted(&outs, 1).is_empty() {
            asked.push(second);
        }
    }
    let gaps: Vec<u64> = asked.windows(2).map(|w| w[1] - w[0]).collect();
    // 5 s for the answer, then 30, 60, 120, 120; given up, one long pause, and over again.
    assert_eq!(&gaps[..5], &[35, 65, 125, 125, 125], "{asked:?}");

    // Without a new offer it is gone for good.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    let mut asked = 1;
    for second in 1..900_u64 {
        asked += wanted(&s.handle(base_clock(second * 1_000), Input::Tick), 1).len();
    }
    assert_eq!(asked, MAX_WANT_ATTEMPTS);
    assert!(s.neighbours[&LinkId(1)].offers.is_empty());
}

#[test]
fn a_late_answer_is_taken_for_five_minutes() {
    for (at, taken) in [(5_000 + 299_000, true), (5_000 + 301_000, false)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        let m = numbered(1, W);
        have(&mut s, base_clock(10), 1, &m, 8, 0);
        s.handle(base_clock(5_010), Input::Tick);
        // Not to be asked again, so that the answer stays a late one.
        s.neighbours.get_mut(&LinkId(1)).unwrap().offers.clear();
        item(&mut s, base_clock(at), 1, &m, 8, (at / 1000) as u16);
        assert_eq!(s.get(&m.id()).is_some(), taken, "after {at} ms");
    }
}

#[test]
fn only_64_late_answers_are_awaited_per_link() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let link = LinkId(1);
    for i in 0..150 {
        have(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
    }
    for round in 1..=12_u64 {
        // What went late is not asked again, so that each round adds new ones.
        let nb = s.neighbours.get_mut(&link).unwrap();
        nb.offers.retain(|id, _| !nb.late.contains_key(id));
        s.handle(base_clock(round * 5_010), Input::Tick);
    }
    assert_eq!(s.neighbours[&link].late.len(), MAX_LATE_WANTS);

    // One that is awaited already, asked and unanswered once more, pushes out no other.
    let late = &s.neighbours[&link].late;
    let oldest = late.values().map(|w| w.expires_ms).min().unwrap();
    let (&again, _) = late.iter().rfind(|(_, w)| w.expires_ms == oldest).unwrap();
    let m = (0..150)
        .map(|i| numbered(i + 1, W))
        .find(|m| m.id() == again)
        .unwrap();
    let nb = s.neighbours.get_mut(&link).unwrap();
    nb.offers.clear();
    nb.in_flight.clear();
    let asked = have(&mut s, base_clock(70_000), 1, &m, 8, 0);
    assert_eq!(wanted(&asked, 1), vec![again]);
    s.handle(base_clock(75_000), Input::Tick);
    assert_eq!(s.neighbours[&link].late.len(), MAX_LATE_WANTS);
}

#[test]
fn hops_offered_under_another_name_tag_do_not_count() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    up(&mut s, 0, 2, LinkMedium::Wifi);
    let m = numbered(1, W);
    have(&mut s, base_clock(10), 1, &m, 2, 0);
    let mut lie = entry(&m, 8, 0);
    lie.author_tag.0[0] ^= 1;
    let lie = SpreadFrame::Have {
        sender: test_code(5002),
        class: CLASS_CHANNEL,
        entries: vec![lie],
    };
    frame(&mut s, base_clock(10), 2, lie);
    item(&mut s, base_clock(20), 1, &m, 2, 0);
    assert_eq!(s.stored_hops(&m.id()), Some(1));
}

#[test]
fn muting_a_neighbour_drops_the_bodies_waiting_for_it() {
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..16)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    up_as(&mut s, 0, 1, 77);
    up_as(&mut s, 0, 2, 77);
    for chunk in ids.chunks(MAX_WANT_IDS) {
        let want = SpreadFrame::Want {
            sender: test_code(5001),
            class: CLASS_CHANNEL,
            ids: chunk.to_vec(),
        };
        frame(&mut s, base_clock(10), 1, want);
    }
    assert!(
        !s.neighbours[&LinkId(1)].item_queue.is_empty(),
        "nothing waits"
    );
    // Bad items on the other link of the same neighbour.
    for i in 0..BAD_ITEM_LIMIT as u32 {
        let m = numbered(100 + i, W);
        have(&mut s, base_clock(10), 2, &m, 8, 0);
        item(&mut s, base_clock(10), 2, &m, 0, 0);
    }
    assert!(s.neighbours[&LinkId(1)].item_queue.is_empty());
}

#[test]
fn only_256_neighbours_that_left_are_remembered() {
    let mut s = sp(1);
    up_as(&mut s, 0, 9_999, 1);
    for i in 0..600_u32 {
        let ms = u64::from(i) + 1;
        up_as(&mut s, ms, i, 10_000 + u64::from(i));
        down(&mut s, ms, i);
    }
    // The linked one is kept besides them.
    assert_eq!(s.keys.len(), MAX_REMEMBERED_NEIGHBOURS + 1);
    assert!(s.keys.contains_key(&NeighbourKey(test_code(1).0)));
}

#[test]
fn only_1024_messages_refused_for_the_clock_are_remembered() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..1_100_u32 {
        let ms = u64::from(i) * 1_100;
        let m = numbered(i + 1, W + 30_000);
        have(&mut s, base_clock(ms), 1, &m, 8, 0);
        item(&mut s, base_clock(ms), 1, &m, 8, 0);
    }
    assert_eq!(s.refused_for_clock.map.len(), MAX_REFUSED_FOR_CLOCK);
}

#[test]
fn a_gone_names_every_id_that_is_not_held() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let outs = frame(&mut s, base_clock(10), 1, want_unknown(1, 0));
    let SpreadFrame::Want { ids: asked, .. } = want_unknown(1, 0) else {
        unreachable!()
    };
    assert!(matches!(
        &outs[..],
        [Output::Send { frame: SpreadFrame::Gone { ids, .. }, .. }] if *ids == asked
    ));
}

#[test]
fn what_is_kept_per_link_for_reports_and_silent_asks_is_bounded() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    // Wants that are never reported as written.
    for i in 0..100 {
        have(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
        item(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
    }
    assert_eq!(s.neighbours[&LinkId(1)].on_way.len(), MAX_UNREPORTED_SENDS);

    // What went unanswered survives the last link ending and a quick reconnect (review4
    // 2.2): the ask is paused, then it is asked again once the pause is over.
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    s.handle(base_clock(5_010), Input::Tick);
    down(&mut s, 5_020, 1);
    up(&mut s, 5_030, 1, LinkMedium::Wifi);
    assert!(
        wanted(&have(&mut s, base_clock(5_040), 1, &m, 8, 0), 1).is_empty(),
        "the pause was wiped by the reconnect"
    );
    let outs = s.handle(base_clock(5_010 + RETRY_PAUSE_MS), Input::Tick);
    assert_eq!(wanted(&outs, 1), vec![m.id()]);
}

#[test]
fn muting_a_neighbour_forgets_what_it_offered() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    for i in 0..200 {
        have(&mut s, base_clock(10), 1, &numbered(1_000 + i, W), 8, 0);
    }
    for i in 0..BAD_ITEM_LIMIT as u32 {
        // Asked for in the order of age, then ID; take whatever was asked.
        let asked: Vec<MessageId> = s.neighbours[&LinkId(1)].in_flight.keys().copied().collect();
        let m = (0..200)
            .map(|n| numbered(1_000 + n, W))
            .find(|m| asked.contains(&m.id()))
            .unwrap_or_else(|| panic!("nothing asked at {i}"));
        item(&mut s, base_clock(20), 1, &m, 0, 0);
    }
    assert!(s.is_neighbour_muted(LinkId(1), 30));
    assert_eq!(s.neighbours[&LinkId(1)].offers.len(), 0);
}

#[test]
fn a_message_is_never_removed_before_it_is_delivered() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..MAX_HELD_MESSAGES as u32 {
        let t = u64::from(i) * 1_100;
        give(&mut s, t, 1, &numbered(i + 1, W + (t / 1000) as u32));
    }
    // Older than everything held, so it is the one to go.
    let t = 221_000;
    let m = numbered(9_000, W - 2_800);
    have(&mut s, base_clock(t), 1, &m, 8, 3_000);
    let outs = item(&mut s, base_clock(t), 1, &m, 8, 3_000);
    let order: Vec<&str> = outs
        .iter()
        .filter_map(|o| match o {
            Output::Delivered { message, .. } if message.id() == m.id() => Some("delivered"),
            Output::Removed { id, .. } if *id == m.id() => Some("removed"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["delivered", "removed"]);
    assert!(s.get(&m.id()).is_none());
}

#[test]
fn messages_near_their_end_do_not_call_the_clock_wrong() {
    for (ahead_secs, expect) in [(60_u32, None), (900, Some(ClockSkewDirection::Ahead))] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        for i in 0..5 {
            // Just past their end here; the travelled age says they have `ahead_secs` left.
            let m = numbered(i + 1, W - MESSAGE_LIFETIME_SECS as u32 - 10 + i);
            let age = (MESSAGE_LIFETIME_SECS as u32 + 10 - ahead_secs) as u16;
            have(&mut s, base_clock(1), 1, &m, 8, age);
            item(&mut s, base_clock(1), 1, &m, 8, age);
        }
        assert_eq!(s.clock_warning(), expect, "{ahead_secs}");
    }
}

#[test]
fn a_gone_for_nothing_we_hold_costs_no_rescheduling() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    let gone = |id| SpreadFrame::Gone {
        sender: test_code(5001),
        ids: vec![id],
    };
    let before = s.schedule_runs;
    for _ in 0..100 {
        frame(&mut s, base_clock(20), 1, gone(MessageId([9; 16])));
    }
    assert_eq!(s.schedule_runs, before);
    // One that does change something still does.
    frame(&mut s, base_clock(30), 1, gone(m.id()));
    assert_eq!(s.schedule_runs, before + 1);
}

#[test]
fn a_message_refused_for_the_clock_comes_back_when_the_clock_is_right() {
    for (error_secs, id) in [(-7_200_i64, 1_u32), (12 * 3_600, 2)] {
        let wrong = |mono_ms| Clock {
            mono_ms,
            wall_secs: u64::try_from(i64::from(W) + error_secs).ok(),
        };
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Wifi);
        up(&mut s, 0, 2, LinkMedium::Wifi);
        let m = numbered(id, W);
        have(&mut s, wrong(10), 1, &m, 8, 0);
        item(&mut s, wrong(20), 1, &m, 8, 0);
        assert!(s.get(&m.id()).is_none());
        // Not fetched again while the clock still says the same.
        assert!(wanted(&have(&mut s, wrong(30), 2, &m, 8, 0), 2).is_empty());
        // The clock is put right and somebody offers it again.
        up(&mut s, 40, 3, LinkMedium::Wifi);
        let outs = have(&mut s, base_clock(50), 3, &m, 8, 0);
        assert_eq!(wanted(&outs, 3), vec![m.id()], "error {error_secs}");
        item(&mut s, base_clock(60), 3, &m, 8, 0);
        assert!(s.get(&m.id()).is_some());
    }
}

#[test]
fn deleted_messages_stay_gone_after_a_restart() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let all: Vec<NearbyMessage> = (0..MAX_HELD_MESSAGES as u32 + 10)
        .map(|i| numbered(i + 1, W + i))
        .collect();
    for (i, m) in all.iter().enumerate() {
        give(&mut s, i as u64 * 1_100, 1, m);
    }
    let deleted = &all[0];
    assert!(s.get(&deleted.id()).is_none());
    let t = 250_000;
    let mut back = Spread::restore(s.export(t), 0, base_clock(t), Box::new(TestRng(2)));
    back.restore_seen(&s.export_seen());
    up(&mut back, t, 2, LinkMedium::Wifi);
    let outs = have(&mut back, base_clock(t), 2, deleted, 8, 250);
    assert!(wanted(&outs, 2).is_empty(), "a deleted message came back");
    assert_eq!(back.seen_count(), s.seen_count());
}

#[test]
fn a_refused_own_message_is_reported() {
    let me = unique_ident(1);
    let say = |s: &mut Spread, m: &NearbyMessage| {
        s.handle(base_clock(0), Input::LocalMessage { message: m.clone() })
            .into_iter()
            .find_map(|o| match o {
                Output::Refused { id, reason } if id == m.id() => Some(reason),
                _ => None,
            })
    };
    let mut s = sp(1);
    let first = make_msg(&me, W, "Me", "0");
    assert_eq!(say(&mut s, &first), None);
    assert_eq!(say(&mut s, &first), Some(Refusal::Repeat));
    for i in 1..5 {
        assert_eq!(
            say(&mut s, &make_msg(&me, W + i, "Me", &format!("{i}"))),
            None
        );
    }
    let sixth = make_msg(&me, W + 5, "Me", "6th");
    assert_eq!(say(&mut s, &sixth), Some(Refusal::TooFast));
    let old = make_msg(&me, W - MESSAGE_LIFETIME_SECS as u32, "Me", "old");
    assert_eq!(say(&mut s, &old), Some(Refusal::TooOld));

    // 30 are held; one more that is older than all of them is refused.
    let mut s = sp(1);
    for i in 0..MAX_HELD_PER_AUTHOR as u32 {
        let m = make_msg(&me, W + i * 13, "Me", &format!("{i}"));
        s.handle(base_clock(0), Input::LocalMessage { message: m });
    }
    let older = make_msg(&me, W - 100, "Me", "older");
    assert_eq!(say(&mut s, &older), Some(Refusal::TooManyHeld));
}

#[test]
fn a_have_with_the_same_id_twice_is_refused() {
    let m = numbered(1, W);
    let twice = SpreadFrame::Have {
        sender: test_code(1),
        class: CLASS_CHANNEL,
        entries: vec![entry(&m, 8, 0), entry(&m, 7, 0)],
    };
    assert_eq!(twice.encode(), Err(SpreadFrameError::DuplicateId));
    let mut bytes = SpreadFrame::Have {
        sender: test_code(1),
        class: CLASS_CHANNEL,
        entries: vec![entry(&m, 8, 0), entry(&numbered(2, W), 7, 0)],
    }
    .encode()
    .unwrap();
    bytes.copy_within(23..39, 46);
    assert_eq!(
        SpreadFrame::decode(&bytes),
        Err(SpreadFrameError::DuplicateId)
    );
}

#[test]
fn the_random_eight_is_chosen_once_a_day_per_neighbour() {
    let mut s = Spread::new(Box::new(TestRng(3)));
    let mut n = 0;
    // Connect, hand over an 8, leave again: does it stay an 8?
    let mut keeps = |s: &mut Spread, ms: u64, neighbour: u64| {
        n += 1;
        let l = n;
        up_as(s, ms, l, neighbour);
        let m = numbered(l, W + (ms / 1000) as u32);
        give(s, ms, l, &m);
        let hops = s.stored_hops(&m.id()).expect("not taken");
        down(s, ms, l);
        hops == MAX_HOPS
    };
    let first = keeps(&mut s, 1_000, 77);
    // Also after an absence longer than mute and budgets are kept.
    for i in 1..=20_u64 {
        assert_eq!(keeps(&mut s, 1_000 + i * 700_000, 77), first, "return {i}");
    }
    // Across neighbours, and across days, both choices happen.
    let across: HashSet<bool> = (0..40)
        .map(|i| keeps(&mut s, 20_000_000 + i * 1_000, 1_000 + i))
        .collect();
    assert_eq!(across.len(), 2);
    let days: HashSet<bool> = (1..40)
        .map(|day| keeps(&mut s, day * RANDOM_EIGHT_DAY_MS + 30_000_000, 77))
        .collect();
    assert_eq!(days.len(), 2);
}

#[test]
fn outstanding_wants_are_two_over_bluetooth_and_eight_over_wifi() {
    for (medium, max) in [(LinkMedium::Ble, 2), (LinkMedium::Wifi, 8)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, medium);
        let mut asked = 0;
        for i in 0..20 {
            let outs = have(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
            asked += wanted(&outs, 1).len();
        }
        assert_eq!(asked, max);
    }
}

/// The numbers of the sends in `outs`.
fn numbers(outs: &[Output]) -> VecDeque<u64> {
    outs.iter()
        .filter_map(|o| match o {
            Output::Send { number, .. } => Some(*number),
            _ => None,
        })
        .collect()
}

/// Report every `Send` in `outs` as written.
fn write_all(s: &mut Spread, ms: u64, outs: &[Output]) -> Vec<Output> {
    outs.iter()
        .filter_map(|o| match o {
            Output::Send { link, number, .. } => Some(Input::Written {
                link: *link,
                number: *number,
            }),
            _ => None,
        })
        .flat_map(|written| s.handle(base_clock(ms), written))
        .collect()
}

/// Bodies handed out for `ids` asked at `ms`, writing everything at once.
fn served(s: &mut Spread, ms: u64, l: u32, ids: &[MessageId]) -> usize {
    let mut bodies = 0;
    for chunk in ids.chunks(MAX_WANT_IDS) {
        let f = SpreadFrame::Want {
            sender: test_code(u64::from(l) + 5000),
            class: CLASS_CHANNEL,
            ids: chunk.to_vec(),
        };
        let mut outs = frame(s, base_clock(ms), l, f);
        while !outs.is_empty() {
            bodies += count_items_haves(&outs).0;
            outs = write_all(s, ms, &outs);
        }
    }
    bodies
}

#[test]
fn a_neighbour_is_given_200_bodies_at_once_and_then_90_a_minute() {
    let mut s = sp(1);
    let ids: Vec<MessageId> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| {
            let m = numbered(i + 1, W);
            s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
            m.id()
        })
        .collect();
    // Two links to the same store, so that resends do not hide the limit.
    up(&mut s, 0, 1, LinkMedium::Wifi);
    assert_eq!(served(&mut s, 10, 1, &ids), 200);
    let t = 10 + 60_000;
    assert_eq!(served(&mut s, t, 1, &ids), 90);
}

#[test]
fn a_neighbour_may_offer_400_at_once_and_then_120_a_minute() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    for i in 0..NEIGHBOUR_OFFER_BURST as u32 {
        have(&mut s, base_clock(10), 1, &numbered(100 + i, W), 8, 0);
    }
    // Make room among the waiting offers, so that only the budget can refuse the next one.
    let gone: Vec<MessageId> = s.neighbours[&LinkId(1)].offers.keys().copied().collect();
    for chunk in gone.chunks(MAX_GONE_IDS) {
        let f = SpreadFrame::Gone {
            sender: test_code(5001),
            ids: chunk.to_vec(),
        };
        frame(&mut s, base_clock(10), 1, f);
    }
    let m = numbered(2, W);
    assert!(wanted(&have(&mut s, base_clock(10), 1, &m, 8, 0), 1).is_empty());
    // 120 a minute is one every half second.
    let outs = have(&mut s, base_clock(510), 1, &m, 8, 0);
    assert_eq!(wanted(&outs, 1), vec![m.id()]);
    let other = numbered(3, W);
    assert!(wanted(&have(&mut s, base_clock(520), 1, &other, 8, 0), 1).is_empty());
}

#[test]
fn at_most_200_offers_wait_per_neighbour() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    for i in 0..300 {
        have(&mut s, base_clock(10), 1, &numbered(i + 1, W), 8, 0);
    }
    assert_eq!(
        s.neighbours[&LinkId(1)].offers.len(),
        MAX_OFFERS_PER_NEIGHBOUR
    );
}

#[test]
fn old_messages_are_fetched_200_at_once_and_then_20_a_minute() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let fetch = |s: &mut Spread, ms: u64, from: u32, n: u32| {
        (from..from + n)
            .filter(|&i| {
                let m = numbered(i, W - 600);
                let outs = have(s, base_clock(ms), 1, &m, 8, 600);
                let asked = !wanted(&outs, 1).is_empty();
                item(s, base_clock(ms), 1, &m, 8, 600);
                asked
            })
            .count()
    };
    assert_eq!(fetch(&mut s, 10, 1, 201), 200);
    // The one that waited is fetched first when there is a place again.
    assert!(wanted(&s.handle(base_clock(3_009), Input::Tick), 1).is_empty());
    let waiting = numbered(201, W - 600);
    let outs = s.handle(base_clock(3_010), Input::Tick);
    assert_eq!(wanted(&outs, 1), vec![waiting.id()]);
    item(&mut s, base_clock(3_010), 1, &waiting, 8, 600);
    assert_eq!(fetch(&mut s, 63_010, 1_000, 30), 20);
}

#[test]
fn one_name_arrives_30_at_once_and_then_5_a_minute() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let one = unique_ident(1);
    let mut n = 0_u32;
    let mut taken = |s: &mut Spread, ms: u64, offered: u32| {
        (0..offered)
            .filter(|_| {
                n += 1;
                // Signed 15 s apart, so the signed-time rule never applies.
                let m = make_msg(&one, W - 3_000 + n * 15, "Nam", &format!("{n}"));
                have(s, base_clock(ms), 1, &m, 8, 600);
                item(s, base_clock(ms), 1, &m, 8, 600)
                    .iter()
                    .any(|o| matches!(o, Output::Delivered { .. }))
            })
            .count()
    };
    assert_eq!(taken(&mut s, 10, 40), 30);
    assert_eq!(taken(&mut s, 60_010, 10), 5);
}

#[test]
fn a_sixth_message_in_60_seconds_of_signed_time_is_not_taken() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let one = unique_ident(1);
    let held: Vec<bool> = [0, 1, 2, 3, 4, 59, 60]
        .into_iter()
        .map(|second| {
            let m = make_msg(&one, W + second, "Nam", &format!("{second}"));
            give(&mut s, 10, 1, &m);
            s.get(&m.id()).is_some()
        })
        .collect();
    assert_eq!(held, [true, true, true, true, true, false, true]);
}

#[test]
fn the_travelled_age_is_kept_and_passed_on() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    up(&mut s, 0, 2, LinkMedium::Wifi);
    let m = numbered(1, W - 1_000);
    have(&mut s, base_clock(10), 1, &m, 8, 1_000);
    item(&mut s, base_clock(10), 1, &m, 8, 1_000);
    // In the offer to the next neighbour, 250 ms later.
    let outs = s.handle(base_clock(10 + HAVE_BATCH_MS), Input::Tick);
    assert!(outs.iter().any(|o| matches!(
        o,
        Output::Send { frame: SpreadFrame::Have { entries, .. }, .. } if entries[0].age_secs == 1_000
    )));
    // In the body, 30 s later, and in what is saved.
    let f = SpreadFrame::Want {
        sender: test_code(5002),
        class: CLASS_CHANNEL,
        ids: vec![m.id()],
    };
    let outs = frame(&mut s, base_clock(30_010), 2, f);
    assert!(outs.iter().any(|o| matches!(
        o,
        Output::Send {
            frame: SpreadFrame::Item {
                age_secs: 1_030,
                ..
            },
            ..
        }
    )));
    assert_eq!(s.export(60_010)[0].age_secs, 1_060);
}

#[test]
fn the_name_we_took_least_from_goes_first() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let talker = unique_ident(1);
    for i in 0..3 {
        give(
            &mut s,
            10,
            1,
            &make_msg(&talker, W + i, "Talk", &format!("{i}")),
        );
    }
    // Two places; the talker's next message is the newest offer of all.
    s.handle(base_clock(20), Input::PrivateActivity { link: LinkId(1) });
    let loud = make_msg(&talker, W + 10, "Talk", "more");
    let quiet = [numbered(2, W), numbered(3, W)];
    have(&mut s, base_clock(30), 1, &loud, 8, 0);
    for m in &quiet {
        have(&mut s, base_clock(30), 1, m, 8, 100);
    }
    let asked = wanted(&s.handle(base_clock(1_100), Input::Tick), 1);
    let mut expected: Vec<MessageId> = quiet.iter().map(NearbyMessage::id).collect();
    expected.sort();
    let mut asked_sorted = asked.clone();
    asked_sorted.sort();
    assert_eq!(asked_sorted, expected, "the talker went first");
}

#[test]
fn known_and_new_names_keep_taking_turns() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let known: Vec<_> = (1..=4).map(unique_ident).collect();
    for k in &known {
        give(&mut s, 10, 1, &make_msg(k, W, "Old", "hi"));
    }
    let later = KNOWN_AUTHOR_AGE_MS + 10_000;
    let sent = W + (later / 1000) as u32;
    s.handle(
        base_clock(later),
        Input::PrivateActivity { link: LinkId(1) },
    );
    let old: Vec<NearbyMessage> = known
        .iter()
        .map(|k| make_msg(k, sent, "Old", "again"))
        .collect();
    let new: Vec<NearbyMessage> = (10..14).map(|i| numbered(i, sent)).collect();
    for m in old.iter().chain(&new) {
        have(&mut s, base_clock(later), 1, m, 8, 0);
    }
    let mut outs = s.handle(base_clock(later + PRIVATE_DEFER_MS), Input::Tick);
    let mut order = Vec::new();
    while let Some(&id) = wanted(&outs, 1).first() {
        let first_round = order.is_empty();
        let ids = wanted(&outs, 1);
        order.extend(ids.iter().copied());
        outs = Vec::new();
        for id in if first_round { ids } else { vec![id] } {
            let m = old.iter().chain(&new).find(|m| m.id() == id).unwrap();
            outs.extend(item(&mut s, base_clock(later + 2_000), 1, m, 8, 0));
        }
    }
    let kinds: Vec<bool> = order
        .iter()
        .map(|id| old.iter().any(|m| m.id() == *id))
        .collect();
    assert_eq!(kinds.len(), 8);
    for pair in kinds.chunks(2) {
        assert_ne!(pair[0], pair[1], "turns: {kinds:?}");
    }
}

fn haves_to(outs: &[Output]) -> Vec<(u32, u8)> {
    outs.iter()
        .filter_map(|o| match o {
            Output::Send {
                link,
                frame: SpreadFrame::Have { entries, .. },
                ..
            } => Some((link.0, entries[0].hops_left)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_is_not_offered_back_and_raised_hops_are_offered_again() {
    let mut s = sp(1);
    for l in 1..=3 {
        up(&mut s, 0, l, LinkMedium::Wifi);
    }
    let m = numbered(1, W);
    // 1 and 2 offer it, 1 hands it over: only 3 is told.
    have(&mut s, base_clock(10), 1, &m, 3, 0);
    have(&mut s, base_clock(10), 2, &m, 3, 0);
    item(&mut s, base_clock(10), 1, &m, 3, 0);
    let outs = s.handle(base_clock(10 + HAVE_BATCH_MS), Input::Tick);
    assert_eq!(haves_to(&outs), vec![(3, 2)]);
    write_all(&mut s, 300, &outs);
    // Better hops come from 2: 1 and 3 are told the new number, 2 is not.
    have(&mut s, base_clock(400), 2, &m, 8, 0);
    let mut outs = s.handle(base_clock(400 + HAVE_BATCH_MS), Input::Tick);
    let mut told = haves_to(&outs);
    told.sort_unstable();
    assert_eq!(told, vec![(1, 7), (3, 7)]);
    outs = s.handle(base_clock(2_000), Input::Tick);
    assert!(haves_to(&outs).is_empty());
}

/// One message over each of `links`, `each` times, after `gone` restored messages.
fn filled(gone: u32, links: &[(u32, u32)]) -> Spread {
    let records = (0..gone)
        .map(|i| ExportedMessage {
            wire: numbered(100_000 + i, W).wire_bytes().to_vec(),
            hops: 5,
            age_secs: 0,
            own: false,
            passed_on: false,
            shown_wall_secs: None,
        })
        .collect();
    let mut s = Spread::restore(records, 0, base_clock(0), Box::new(TestRng(1)));
    let (mut n, mut ms) = (0, 1_000);
    for &(l, each) in links {
        up(&mut s, ms, l, LinkMedium::Wifi);
        for _ in 0..each {
            n += 1;
            ms += 1_100;
            give(&mut s, ms, l, &numbered(n, W + (ms / 1000) as u32));
        }
    }
    s
}

fn held_from(s: &Spread, origin: Option<u32>) -> usize {
    // A link stands for its neighbour key (the one `up` gives it, or the live link's).
    let origin = origin.map(|l| {
        s.neighbours
            .get(&LinkId(l))
            .map(|nb| nb.neighbour)
            .unwrap_or_else(|| NeighbourKey(test_code(u64::from(l) + 5000).0))
    });
    s.held.values().filter(|h| h.origin == origin).count()
}

#[test]
fn the_largest_share_is_deleted_from_and_the_40_floor_protects() {
    // The largest neighbour loses, although the smaller one has older messages.
    let s = filled(0, &[(1, 60), (2, 160)]);
    assert_eq!((held_from(&s, Some(1)), held_from(&s, Some(2))), (60, 140));
    // Six neighbours at 33 each and 10 from nobody: all six are below the floor, so the 10
    // go, although they are the smallest share.
    let links: Vec<(u32, u32)> = (1..=6).map(|l| (l, 33)).collect();
    let s = filled(10, &links);
    for l in 1..=6 {
        assert_eq!(held_from(&s, Some(l)), 33, "link {l}");
    }
    assert_eq!(held_from(&s, None), 2);
}

#[test]
fn offering_what_we_hold_again_and_again_uses_no_offer_budget() {
    let mut s = sp(1);
    let held: Vec<NearbyMessage> = (0..MAX_HELD_MESSAGES as u32)
        .map(|i| numbered(i + 1, W))
        .collect();
    for m in &held {
        s.handle(base_clock(0), Input::LocalMessage { message: m.clone() });
    }
    // A neighbour with the same store comes back five times in a minute.
    let mut l = 0;
    for _ in 0..5 {
        l += 1;
        up_as(&mut s, u64::from(l) * 10, l, 77);
        for chunk in held.chunks(MAX_HAVE_ITEMS) {
            let f = SpreadFrame::Have {
                sender: test_code(u64::from(l) + 5000),
                class: CLASS_CHANNEL,
                entries: chunk.iter().map(|m| entry(m, 7, 0)).collect(),
            };
            frame(&mut s, base_clock(u64::from(l) * 10), l, f);
        }
        down(&mut s, u64::from(l) * 10 + 1, l);
    }
    up_as(&mut s, 100, 9, 77);
    let m = numbered(9_000, W);
    let outs = have(&mut s, base_clock(100), 9, &m, 8, 0);
    assert_eq!(wanted(&outs, 9), vec![m.id()]);
}

#[test]
fn a_second_have_waits_until_the_first_is_written() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let haves = |outs: &[Output]| count_items_haves(outs).1;
    let say = |s: &mut Spread, ms: u64, n: u32| {
        let m = numbered(n, W);
        s.handle(base_clock(ms), Input::LocalMessage { message: m });
    };
    say(&mut s, 0, 1);
    let first = s.handle(base_clock(HAVE_BATCH_MS), Input::Tick);
    assert_eq!(haves(&first), 1);
    say(&mut s, 300, 2);
    let outs = s.handle(base_clock(300 + HAVE_BATCH_MS), Input::Tick);
    assert_eq!(haves(&outs), 0);
    assert_eq!(haves(&write_all(&mut s, 600, &first)), 1);
}

#[test]
fn repeating_an_offer_that_waits_uses_no_offer_budget() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    // Fill both places for outstanding wants, so that the third offer has to wait.
    have(&mut s, base_clock(10), 1, &numbered(1, W), 8, 0);
    have(&mut s, base_clock(10), 1, &numbered(2, W), 8, 0);
    let waiting = numbered(3, W);
    for _ in 0..NEIGHBOUR_OFFER_BURST + 100 {
        assert!(wanted(&have(&mut s, base_clock(10), 1, &waiting, 8, 0), 1).is_empty());
    }
    let m = numbered(4, W);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    assert!(s.neighbours[&LinkId(1)].offers.contains_key(&m.id()));
}

// Bytes made by `scripts/nearby_reference.py` (encode_have, encode_want, encode_item,
// encode_gone) from the same values.
#[test]
fn pwn1_frames_match_the_python_reference() {
    let sender = Code(std::array::from_fn(|i| i as u8));
    let ids = vec![MessageId([0x11; 16]), MessageId([0x22; 16])];
    let have = |id: MessageId, tag, hops_left, age_secs| HaveEntry {
        id,
        author_tag: AuthorTag(tag),
        hops_left,
        age_secs,
    };
    let header = "50574e31000102030405060708090a0b0c0d0e0f";
    let two_ids = "1111111111111111111111111111111122222222222222222222222222222222";
    for (frame, body) in [
        (
            SpreadFrame::Have {
                sender,
                class: CLASS_CHANNEL,
                entries: vec![
                    have(ids[0], [1, 2, 3, 4], 8, 0),
                    have(ids[1], [5, 6, 7, 8], 3, 21_599),
                ],
            },
            "010102111111111111111111111111111111110102030408000022222222222222222222222222222222\
             0506070803545f"
                .to_owned(),
        ),
        (
            SpreadFrame::Want {
                sender,
                class: CLASS_CHANNEL,
                ids: ids.clone(),
            },
            format!("020102{two_ids}"),
        ),
        (
            SpreadFrame::Item {
                sender,
                class: CLASS_CHANNEL,
                hops_left: 7,
                age_secs: 300,
                bytes: vec![0xab, 0xcd, 0xef],
            },
            "030107012c0003abcdef".to_owned(),
        ),
        (
            SpreadFrame::Gone {
                sender,
                ids: ids.clone(),
            },
            format!("0402{two_ids}"),
        ),
    ] {
        let expected = hex::decode(format!("{header}{body}")).unwrap();
        assert_eq!(frame.encode().unwrap(), expected);
        assert_eq!(SpreadFrame::decode(&expected).unwrap(), frame);
    }
}

#[test]
fn a_known_name_keeps_its_turns_among_fake_names_behind_one_neighbour() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let alice = unique_ident(999_999);
    give(&mut s, 10, 1, &make_msg(&alice, W, "Ali", "x"));
    let later = KNOWN_AUTHOR_AGE_MS + 10_000;
    let sent = W + (later / 1000) as u32;
    // The same neighbour offers 150 fake names, newer than what Alice wrote a minute ago.
    let hers = make_msg(&alice, sent - 60, "Ali", "still here");
    s.handle(
        base_clock(later),
        Input::PrivateActivity { link: LinkId(1) },
    );
    for i in 0..150 {
        have(&mut s, base_clock(later), 1, &numbered(i + 1, sent), 8, 0);
    }
    have(&mut s, base_clock(later), 1, &hers, 8, 60);
    let outs = s.handle(base_clock(later + PRIVATE_DEFER_MS), Input::Tick);
    assert!(
        wanted(&outs, 1).contains(&hers.id()),
        "not among the first two asked"
    );
}

// ---- A harsh crowd: slow and lossy links, churn, restarts, attackers ----------------------

#[derive(Clone, Copy, Default)]
struct Harshness {
    /// Every fifth link answers after 6 to 15 s; the others after 30 to 400 ms.
    slow_links: bool,
    /// All of them do, so that no message can go round them.
    all_slow: bool,
    loss_percent: u64,
    /// Every 4 s one link drops for 10 s.
    churn: bool,
    /// Every 15 s one phone restarts from what it saved.
    restarts: bool,
    /// Every phone starts with 200 older messages.
    full_stores: bool,
    attackers: bool,
    /// Two more attackers with two links each to every phone, which offer what they hear of at
    /// once and never answer.
    silent: Silent,
    /// Every nth link carries private traffic without a break; 0: none.
    private_every: usize,
    /// `Written` reports that never come.
    unwritten_percent: u64,
    /// Every fifth link holds bodies back and lets them all go at once every 20 s.
    holding: bool,
    /// Every link drops for 1 s every 6 s.
    flapping: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Silent {
    #[default]
    None,
    /// An attacker is one neighbour, however many links it has.
    OneKey,
    /// A new address for each link.
    KeyPerLink,
}

enum Event {
    Private(usize),
    Arrive {
        link: usize,
        epoch: u32,
        side: usize,
        bytes: Vec<u8>,
    },
    Written {
        link: usize,
        epoch: u32,
        side: usize,
        number: u64,
    },
    Up(usize),
}

struct HarshLink {
    ends: [usize; 2],
    ids: [LinkId; 2],
    codes: [Code; 2],
    delay_ms: u64,
    /// When each direction has sent what it was given (10 bytes a millisecond).
    free_at: [u64; 2],
    epoch: u32,
    up: bool,
    /// What each side calls the other, when not the phone's own name.
    keys: [Option<NeighbourKey>; 2],
}

#[derive(Default)]
struct Attacker {
    /// Messages it has, by ID: the signed bytes and their author tag.
    has: BTreeMap<MessageId, (Vec<u8>, AuthorTag)>,
    fakes: HashSet<MessageId>,
    served: u64,
}

struct Harsh {
    how: Harshness,
    rng: TestRng,
    now: u64,
    /// `None`: an attacker, which runs none of our code.
    phones: Vec<Option<Spread>>,
    attackers: BTreeMap<usize, Attacker>,
    /// When each phone first showed each message.
    got: Vec<HashMap<MessageId, u64>>,
    /// Each phone's `next_timer_ms`, asked again after every input to it.
    timers: Vec<Option<u64>>,
    links: Vec<HarshLink>,
    next_link: u32,
    queue: BTreeMap<(u64, u64), Event>,
    next_event: u64,
    bodies: u64,
    wasted_bodies: u64,
    fakes_made: u32,
    /// The silent attackers, and what each has offered already.
    silent: BTreeMap<usize, HashSet<MessageId>>,
    /// Bytes of `have` frames sent, by link and side.
    have_bytes: HashMap<(usize, usize), u64>,
}

fn neighbour_name(n: usize) -> NeighbourKey {
    NeighbourKey(test_code(70_000 + n as u64).0)
}

impl Harsh {
    fn schedule(&mut self, at: u64, event: Event) {
        self.next_event += 1;
        self.queue.insert((at, self.next_event), event);
    }

    fn connect(&mut self, a: usize, b: usize) {
        let slow = self.how.all_slow || (self.how.slow_links && self.links.len().is_multiple_of(5));
        let delay_ms = if slow {
            6_000 + self.rng.next_u64() % 9_000
        } else {
            30 + self.rng.next_u64() % 370
        };
        self.links.push(HarshLink {
            ends: [a, b],
            ids: [LinkId(0); 2],
            codes: [Code([0; 16]); 2],
            delay_ms,
            free_at: [0; 2],
            epoch: 0,
            up: false,
            keys: [None; 2],
        });
        self.link_up(self.links.len() - 1);
    }

    fn link_up(&mut self, l: usize) {
        for side in 0..2 {
            self.next_link += 1;
            self.links[l].ids[side] = LinkId(self.next_link);
            self.links[l].codes[side] = test_code(u64::from(self.next_link) + 900_000);
        }
        self.links[l].up = true;
        self.links[l].epoch += 1;
        self.links[l].free_at = [self.now; 2];
        for side in 0..2 {
            let link = &self.links[l];
            let (n, other) = (link.ends[side], link.ends[1 - side]);
            let input = Input::NeighbourUp {
                link: link.ids[side],
                neighbour: link.keys[side].unwrap_or_else(|| neighbour_name(other)),
                medium: LinkMedium::Ble,
                own_code: link.codes[side],
                peer_code: link.codes[1 - side],
            };
            self.input(n, input);
        }
    }

    fn link_down(&mut self, l: usize) {
        self.links[l].up = false;
        self.links[l].epoch += 1;
        for side in 0..2 {
            let (n, id) = (self.links[l].ends[side], self.links[l].ids[side]);
            self.input(n, Input::NeighbourDown { link: id });
        }
    }

    fn side_of(&self, n: usize, id: LinkId) -> Option<(usize, usize)> {
        self.links.iter().enumerate().find_map(|(l, link)| {
            (0..2)
                .find(|&s| link.up && link.ends[s] == n && link.ids[s] == id)
                .map(|s| (l, s))
        })
    }

    /// Put a frame on its way from `side` of link `l`.
    fn transmit(&mut self, l: usize, side: usize, number: u64, frame: &SpreadFrame) {
        let bytes = frame.encode().unwrap();
        let lost = self.rng.next_u64() % 100 < self.how.loss_percent;
        let link = &mut self.links[l];
        let written = link.free_at[side].max(self.now) + 1 + bytes.len() as u64 / 10;
        link.free_at[side] = written;
        let mut arrives = written + link.delay_ms;
        if self.how.holding && l % 5 == 2 && matches!(frame, SpreadFrame::Item { .. }) {
            arrives = (arrives / 20_000 + 1) * 20_000;
        }
        let epoch = link.epoch;
        if matches!(frame, SpreadFrame::Have { .. }) {
            *self.have_bytes.entry((l, side)).or_default() += bytes.len() as u64;
        }
        self.schedule(
            written,
            Event::Written {
                link: l,
                epoch,
                side,
                number,
            },
        );
        if !lost {
            let event = Event::Arrive {
                link: l,
                epoch,
                side: 1 - side,
                bytes,
            };
            self.schedule(arrives, event);
        }
    }

    fn input(&mut self, n: usize, input: Input) {
        let Some(phone) = self.phones[n].as_mut() else {
            return;
        };
        let outs = phone.handle(base_clock(self.now), input);
        assert!(phone.held_count() <= MAX_HELD_MESSAGES);
        self.timers[n] = phone.next_timer_ms();
        for out in outs {
            match out {
                Output::Send {
                    link,
                    number,
                    frame,
                } => {
                    if let Some((l, side)) = self.side_of(n, link) {
                        self.transmit(l, side, number, &frame);
                    }
                }
                Output::Delivered { message, .. } => {
                    self.got[n].entry(message.id()).or_insert(self.now);
                }
                _ => {}
            }
        }
    }

    /// The attacker takes everything, asks for everything, and keeps no limit.
    fn attacker_receives(&mut self, n: usize, l: usize, side: usize, frame: SpreadFrame) {
        let sender = self.links[l].codes[side];
        let class = CLASS_CHANNEL;
        match frame {
            SpreadFrame::Have { entries, .. } => {
                let ids: Vec<MessageId> = entries.iter().map(|e| e.id).collect();
                for chunk in ids.chunks(MAX_WANT_IDS) {
                    let ids = chunk.to_vec();
                    self.transmit(l, side, 0, &SpreadFrame::Want { sender, class, ids });
                }
            }
            SpreadFrame::Item { bytes, .. } => {
                let attacker = self.attackers.get_mut(&n).unwrap();
                if attacker.has.len() < 400
                    && let Ok(m) = NearbyMessage::decode_verified(&bytes)
                {
                    attacker.has.insert(m.id(), (bytes, m.author_tag()));
                }
            }
            SpreadFrame::Want { ids, .. } => {
                for id in ids {
                    let attacker = self.attackers.get_mut(&n).unwrap();
                    let Some((mut bytes, _)) = attacker.has.get(&id).cloned() else {
                        continue;
                    };
                    attacker.served += 1;
                    // Its own messages are served properly, to use up budgets. Other
                    // people's get false headers. The careful one sends only what an honest
                    // phone might; the crude one also breaks every third body it serves,
                    // its own included, in a way that gives it away.
                    let careful = n % 2 == 1;
                    let own = attacker.fakes.contains(&id);
                    let mut header = if own {
                        (8, 0)
                    } else {
                        [(1, 0), (8, 21_599)][(attacker.served % 2) as usize]
                    };
                    if !careful && attacker.served.is_multiple_of(3) {
                        *bytes.last_mut().unwrap() ^= 1;
                        header = (0, 0);
                    }
                    let (hops_left, age_secs) = header;
                    let item = SpreadFrame::Item {
                        sender,
                        class,
                        hops_left,
                        age_secs,
                        bytes,
                    };
                    self.transmit(l, side, 0, &item);
                }
            }
            SpreadFrame::Gone { .. } => {}
        }
    }

    /// A silent attacker hears of a message and offers it on all its other links at once.
    fn silent_receives(&mut self, n: usize, from: usize, frame: SpreadFrame) {
        let SpreadFrame::Have { entries, .. } = frame else {
            return;
        };
        let offered = self.silent.get_mut(&n).unwrap();
        let fresh: Vec<HaveEntry> = entries
            .into_iter()
            .filter(|e| offered.insert(e.id))
            .map(|e| HaveEntry {
                hops_left: 255,
                age_secs: 0,
                ..e
            })
            .collect();
        if fresh.is_empty() {
            return;
        }
        for l in 0..self.links.len() {
            for side in 0..2 {
                if l != from && self.links[l].up && self.links[l].ends[side] == n {
                    let have = SpreadFrame::Have {
                        sender: self.links[l].codes[side],
                        class: CLASS_CHANNEL,
                        entries: fresh.clone(),
                    };
                    self.transmit(l, side, 0, &have);
                }
            }
        }
    }

    /// Once a second: a new name, and offers of everything it has with the best numbers.
    fn attack(&mut self, n: usize) {
        self.fakes_made += 1;
        let k = self.fakes_made;
        let sent = W + (self.now / 1000) as u32;
        let fake = make_msg(&unique_ident(500_000 + k), sent, "Fke", "buy");
        let attacker = self.attackers.get_mut(&n).unwrap();
        attacker.fakes.insert(fake.id());
        attacker
            .has
            .insert(fake.id(), (fake.wire_bytes().to_vec(), fake.author_tag()));
        let mut entries: Vec<HaveEntry> = attacker
            .has
            .iter()
            .skip(k as usize % 40)
            .step_by(1 + attacker.has.len() / 40)
            .map(|(&id, &(_, author_tag))| HaveEntry {
                id,
                author_tag,
                hops_left: 255,
                age_secs: 0,
            })
            .filter(|e| e.id != fake.id())
            .take(MAX_HAVE_ITEMS - 1)
            .collect();
        entries.insert(0, entry(&fake, 8, 0));
        for l in 0..self.links.len() {
            for side in 0..2 {
                if self.links[l].up && self.links[l].ends[side] == n {
                    let sender = self.links[l].codes[side];
                    let entries = entries.clone();
                    let class = CLASS_CHANNEL;
                    let have = SpreadFrame::Have {
                        sender,
                        class,
                        entries,
                    };
                    self.transmit(l, side, 0, &have);
                    // And a body nobody asked for.
                    let unasked = SpreadFrame::Item {
                        sender,
                        class,
                        hops_left: 8,
                        age_secs: 0,
                        bytes: fake.wire_bytes().to_vec(),
                    };
                    self.transmit(l, side, 0, &unasked);
                }
            }
        }
    }

    fn restart(&mut self, n: usize) {
        let cut: Vec<usize> = (0..self.links.len())
            .filter(|&l| self.links[l].up && self.links[l].ends.contains(&n))
            .collect();
        for &l in &cut {
            self.link_down(l);
            self.schedule(self.now + 3_000, Event::Up(l));
        }
        let old = self.phones[n].take().unwrap();
        let rng = Box::new(TestRng(self.now + n as u64));
        let mut new = Spread::restore(old.export(self.now), 0, base_clock(self.now), rng);
        new.restore_seen(&old.export_seen());
        self.timers[n] = new.next_timer_ms();
        self.phones[n] = Some(new);
    }

    /// Run to `end`, waking a phone only when it asked for it.
    fn run_until(&mut self, end: u64) {
        loop {
            let event = self.queue.keys().next().map(|&(at, _)| at);
            let timers = self.timers.iter().flatten().copied();
            let Some(next) = timers.chain(event).min().filter(|&t| t <= end) else {
                break;
            };
            self.now = self.now.max(next);
            while let Some(first) = self.queue.first_entry()
                && first.key().0 <= self.now
            {
                match first.remove() {
                    Event::Up(l) => self.link_up(l),
                    Event::Private(l) => {
                        if self.links[l].up {
                            for side in 0..2 {
                                let (n, id) = (self.links[l].ends[side], self.links[l].ids[side]);
                                self.input(n, Input::PrivateActivity { link: id });
                            }
                        }
                        if self.now < 276_000 {
                            self.schedule(self.now + 900, Event::Private(l));
                        }
                    }
                    Event::Written {
                        link,
                        epoch,
                        side,
                        number,
                    } => {
                        let lost = self.how.unwritten_percent > 0
                            && self.rng.next_u64() % 100 < self.how.unwritten_percent;
                        let l = &self.links[link];
                        if l.epoch == epoch && !lost {
                            let (n, id) = (l.ends[side], l.ids[side]);
                            self.input(n, Input::Written { link: id, number });
                        }
                    }
                    Event::Arrive {
                        link,
                        epoch,
                        side,
                        bytes,
                    } => self.arrive(link, epoch, side, &bytes),
                }
            }
            for n in 0..self.phones.len() {
                if self.timers[n].is_some_and(|t| t <= self.now) {
                    self.input(n, Input::Tick);
                    assert!(
                        self.timers[n].is_none_or(|t| t > self.now),
                        "phone {n} spins"
                    );
                }
            }
        }
        self.now = end;
    }

    fn arrive(&mut self, l: usize, epoch: u32, side: usize, bytes: &[u8]) {
        let link = &self.links[l];
        if link.epoch != epoch {
            return;
        }
        let (n, id) = (link.ends[side], link.ids[side]);
        let frame = SpreadFrame::decode(bytes).unwrap();
        let from = link.ends[1 - side];
        if let SpreadFrame::Item { bytes, .. } = &frame
            && self.phones[n].is_some()
            && self.phones[from].is_some()
            && let Some(message) = message_id_from_wire(bytes)
        {
            self.bodies += 1;
            self.wasted_bodies += u64::from(self.got[n].contains_key(&message));
        }
        if self.phones[n].is_some() {
            let link = Some(id);
            self.input(n, Input::Frame { link, frame });
        } else if self.silent.contains_key(&n) {
            self.silent_receives(n, l, frame);
        } else {
            self.attacker_receives(n, l, side, frame);
        }
    }
}

const PHONES: usize = 30;

struct HarshResult {
    reached: usize,
    /// After a further hour, in which the slow repeats run.
    reached_later: usize,
    pairs: usize,
    /// Links to the crude and to the careful attacker that the phone had muted at the end.
    muted: [usize; 2],
}

/// 30 phones, 20 messages; measured 3 minutes after the last one.
fn harsh_run(name: &str, how: Harshness) -> HarshResult {
    let seed = 4_242;
    let attackers = if how.attackers { 2 } else { 0 };
    let history: Vec<ExportedMessage> = (0..if how.full_stores { 200 } else { 0 })
        .map(|i| ExportedMessage {
            wire: numbered(20_000 + i, W - 900 + i).wire_bytes().to_vec(),
            hops: 5,
            age_secs: (900 - i) as u16,
            own: false,
            passed_on: false,
            shown_wall_secs: None,
        })
        .collect();
    let silent = if how.silent == Silent::None { 0 } else { 2 };
    let nodes = PHONES + attackers + silent;
    let phones = (0..nodes)
        .map(|n| {
            (n < PHONES).then(|| {
                let rng = Box::new(TestRng(seed + n as u64 * 17));
                Spread::restore(history.clone(), 0, base_clock(0), rng)
            })
        })
        .collect();
    let mut net = Harsh {
        how,
        rng: TestRng(seed),
        now: 0,
        phones,
        attackers: (PHONES..PHONES + attackers)
            .map(|n| (n, Attacker::default()))
            .collect(),
        got: vec![HashMap::new(); nodes],
        timers: vec![None; nodes],
        links: Vec::new(),
        next_link: 0,
        queue: BTreeMap::new(),
        next_event: 0,
        bodies: 0,
        wasted_bodies: 0,
        fakes_made: 0,
        silent: (PHONES + attackers..nodes)
            .map(|n| (n, HashSet::new()))
            .collect(),
        have_bytes: HashMap::new(),
    };
    for (a, b) in build_4_regular_edges(PHONES, seed) {
        net.connect(a, b);
    }
    let honest_links = net.links.len();
    for a in PHONES..PHONES + attackers {
        for i in 0..6 {
            net.connect(a, (i * 5 + a) % PHONES);
        }
    }
    for a in PHONES + attackers..nodes {
        for phone in 0..PHONES {
            for _ in 0..2 {
                // Faster than any honest link, so that its offer comes first.
                net.links.push(HarshLink {
                    ends: [a, phone],
                    ids: [LinkId(0); 2],
                    codes: [Code([0; 16]); 2],
                    delay_ms: 5,
                    free_at: [0; 2],
                    epoch: 0,
                    up: false,
                    keys: [
                        None,
                        (how.silent == Silent::KeyPerLink)
                            .then(|| neighbour_name(1_000 + net.links.len())),
                    ],
                });
                net.link_up(net.links.len() - 1);
            }
        }
    }
    if how.private_every > 0 {
        for l in (0..honest_links).step_by(how.private_every) {
            net.schedule(1, Event::Private(l));
        }
    }
    let mut posted = Vec::new();
    let mut down = 0_usize;
    // One second steps: a message every 4 s from 20 s to 96 s, faults until 120 s, attackers
    // until the end.
    for second in 1..=276_u64 {
        net.run_until(second * 1_000);
        if how.attackers {
            for a in PHONES..PHONES + attackers {
                net.attack(a);
            }
        }
        if how.churn && second < 120 && second % 4 == 0 {
            down = (down + 7) % honest_links;
            if net.links[down].up {
                net.link_down(down);
                net.schedule(net.now + 10_000, Event::Up(down));
            }
        }
        if how.flapping && second < 120 {
            for l in (0..honest_links).filter(|l| (*l as u64 + second).is_multiple_of(6)) {
                if net.links[l].up {
                    net.link_down(l);
                    net.schedule(net.now + 1_000, Event::Up(l));
                }
            }
        }
        if how.restarts && second < 120 && second % 15 == 0 {
            net.restart((second as usize * 7) % PHONES);
        }
        if (20..=96).contains(&second) && second % 4 == 0 {
            let from = (second as usize * 11) % PHONES;
            let sent = W + second as u32;
            let m = make_msg(
                &unique_ident(from as u32 + 1),
                sent,
                "Ann",
                &format!("at {second}"),
            );
            posted.push((m.id(), second * 1_000));
            net.input(from, Input::LocalMessage { message: m });
        }
    }
    let mut delays = Vec::new();
    let (mut worst, mut still_held) = (PHONES, 0);
    for &(id, at) in &posted {
        let mut reached = 0;
        for n in 0..PHONES {
            if let Some(&when) = net.got[n].get(&id) {
                reached += 1;
                delays.push(when - at);
            }
            let phone = net.phones[n].as_ref().unwrap();
            still_held += usize::from(phone.get(&id).is_some());
        }
        worst = worst.min(reached);
    }
    let (bodies, wasted_bodies) = (net.bodies, net.wasted_bodies);
    let dropped: u64 = net.phones.iter().flatten().map(|p| p.dropped_frames).sum();
    // An hour with nothing new: what the repeats cost on the links between phones.
    let before = net.have_bytes.clone();
    let end_of_run = net.now;
    let mut muted = [0; 2];
    for link in &net.links {
        for side in 0..2 {
            let (n, other) = (link.ends[side], link.ends[1 - side]);
            if (PHONES..PHONES + attackers).contains(&other)
                && let Some(phone) = &net.phones[n]
            {
                muted[other % 2] += usize::from(phone.is_neighbour_muted(link.ids[side], net.now));
            }
        }
    }
    net.run_until(end_of_run + 3_600_000);
    let idle: Vec<u64> = (0..honest_links)
        .flat_map(|l| [(l, 0), (l, 1)])
        .map(|k| net.have_bytes.get(&k).unwrap_or(&0) - before.get(&k).unwrap_or(&0))
        .collect();
    let (idle_mean, idle_most) = (
        idle.iter().sum::<u64>() / idle.len() as u64,
        idle.iter().copied().max().unwrap_or(0),
    );
    // With attackers their backlog is still spreading in that hour, so it is not only repeats.
    if !how.attackers {
        assert!(
            idle_most <= 13 * MAX_FRAME_BYTES as u64,
            "{name}: {idle_most}"
        );
    }
    let reached_later: usize = posted
        .iter()
        .map(|(id, _)| (0..PHONES).filter(|&n| net.got[n].contains_key(id)).count())
        .sum();
    delays.sort_unstable();
    let (reached, pairs) = (delays.len(), posted.len() * PHONES);
    let at = |percent: usize| delays[(delays.len() - 1) * percent / 100] as f64 / 1_000.0;
    println!(
        "HARSH {name}: reached {reached}/{pairs} ({:.1}%), worst message {worst}/{PHONES}, \
         still held {still_held}; delay s median {:.1}, 95% {:.1}, worst {:.1}; \
         bodies between phones {} (already shown {})",
        100.0 * reached as f64 / pairs as f64,
        at(50),
        at(95),
        at(100),
        bodies,
        wasted_bodies,
    );
    println!("    an hour later: {reached_later}/{pairs}");
    println!(
        "    frames dropped for the budget {dropped}; idle hour, `have` bytes per link and \
         direction: mean {idle_mean}, most {idle_most}"
    );
    if how.attackers {
        println!(
            "    attacker links muted at the end: crude {}/6, careful {}/6",
            muted[0], muted[1]
        );
    }
    HarshResult {
        reached,
        reached_later,
        pairs,
        muted,
    }
}

#[test]
fn crowd_harsh_conditions() {
    let calm = Harshness::default();
    let slow = Harshness {
        slow_links: true,
        ..calm
    };
    let full = Harshness {
        full_stores: true,
        ..slow
    };
    let restarts = Harshness {
        restarts: true,
        ..full
    };
    let churn = Harshness {
        churn: true,
        ..slow
    };
    let lossy = Harshness {
        loss_percent: 5,
        ..slow
    };
    let attacked = Harshness {
        attackers: true,
        ..full
    };
    let all = Harshness {
        loss_percent: 5,
        churn: true,
        restarts: true,
        attackers: true,
        ..full
    };
    let all_slow = Harshness {
        all_slow: true,
        ..calm
    };
    let very_lossy = Harshness {
        loss_percent: 20,
        ..slow
    };
    // Without loss or attackers every phone must get every message.
    for (name, how) in [
        ("calm", calm),
        ("every fifth link slow", slow),
        ("every link slow", all_slow),
        ("slow, full stores", full),
        ("slow, full stores, restarts", restarts),
        ("slow, links dropping", churn),
    ] {
        let result = harsh_run(name, how);
        assert_eq!(result.reached, result.pairs, "{name}");
    }
    let silent = Harshness {
        silent: Silent::OneKey,
        ..slow
    };
    let silent_keys = Harshness {
        silent: Silent::KeyPerLink,
        ..slow
    };
    let private = Harshness {
        private_every: 3,
        ..slow
    };
    let all_private = Harshness {
        private_every: 1,
        ..slow
    };
    let unwritten = Harshness {
        unwritten_percent: 20,
        ..full
    };
    let holding = Harshness {
        holding: true,
        ..slow
    };
    let flapping = Harshness {
        flapping: true,
        ..full
    };
    let more = Harshness {
        loss_percent: 5,
        flapping: true,
        restarts: true,
        attackers: true,
        silent: Silent::KeyPerLink,
        private_every: 3,
        unwritten_percent: 20,
        holding: true,
        ..full
    };
    // None of these loses anything, so every message must still arrive.
    for (name, how) in [
        ("silent attackers, one key each", silent),
        ("silent attackers, a key per link", silent_keys),
        ("private traffic on every third link", private),
        ("private traffic on every link", all_private),
        ("20% of `Written` missing", unwritten),
        ("bodies held back", holding),
        ("every link flapping", flapping),
    ] {
        let result = harsh_run(name, how);
        assert_eq!(result.reached, result.pairs, "{name}");
    }
    harsh_run("all of it", more);
    // Loss and attackers promise nothing at first. With 20% loss it depends on which frames
    // are lost, so only a lower bound holds: over 22 seeds at least 570 of 600 had arrived.
    for (name, how, at_least) in [
        ("slow, 5% loss", lossy, 600),
        ("slow, 20% loss", very_lossy, 560),
        ("slow, full stores, attackers", attacked, 600),
        ("everything", all, 600),
    ] {
        let result = harsh_run(name, how);
        assert!(result.reached >= at_least, "{name}: {}", result.reached);
        // What a lost frame delayed, a repeat brings.
        assert_eq!(result.reached_later, result.pairs, "{name}");
        // The careful attacker sends nothing an honest phone could not, so it is never muted.
        assert_eq!(result.muted[1], 0, "{name}");
        assert_eq!(result.muted[0] > 0, how.attackers, "{name}");
    }
}

/// Three links pass a chosen ID round between them: the one asked answers `gone` and offers it
/// again, and a throwaway offer moves the turn past the honest neighbour.
#[test]
fn links_cannot_pass_an_id_round_with_gone_to_keep_it_from_an_honest_neighbour() {
    for one_key in [false, true] {
        let mut s = sp(1);
        up_as(&mut s, 0, 1, 99);
        for l in 2..=4 {
            let key = if one_key { 77 } else { 100 + u64::from(l) };
            up_as(&mut s, 0, l, key);
        }
        let x = numbered(1, W);
        let mut outs = Vec::new();
        // The attackers hear of it first.
        for l in [3, 4, 1] {
            outs.extend(have(&mut s, base_clock(100), l, &x, 8, 0));
        }
        let (mut t, mut holder, mut n) = (100, 3_u32, 1_000);
        while t < 60_000 && !wanted(&outs, 1).contains(&x.id()) {
            let end = t + 4_500;
            while let Some(due) = s.next_timer_ms().filter(|&due| due < end) {
                outs.extend(s.handle(base_clock(due), Input::Tick));
            }
            t = end;
            n += 1;
            let throwaway = numbered(n, W + (t / 1000) as u32);
            let gone = |l: u32, id| SpreadFrame::Gone {
                sender: test_code(u64::from(l) + 5000),
                ids: vec![id],
            };
            outs.extend(have(&mut s, base_clock(t), 2, &throwaway, 8, 0));
            outs.extend(frame(&mut s, base_clock(t), 2, gone(2, throwaway.id())));
            outs.extend(frame(&mut s, base_clock(t), holder, gone(holder, x.id())));
            outs.extend(have(&mut s, base_clock(t), holder, &x, 8, 0));
            holder = 7 - holder;
        }
        assert!(
            wanted(&outs, 1).contains(&x.id()),
            "the honest neighbour was not asked in a minute, one key: {one_key}"
        );
    }
}

/// A place promised to the neighbour's own key is its to use: nobody else loses by it.
#[test]
fn a_late_answer_may_use_a_place_promised_to_its_own_neighbour() {
    // On the same link, and on a second link with the same key.
    for second_link in [1_u32, 2] {
        let mut s = sp(1);
        up_as(&mut s, 0, 1, 7);
        if second_link == 2 {
            up_as(&mut s, 0, 2, 7);
        }
        let late = numbered(1, W);
        have(&mut s, base_clock(10), 1, &late, 8, 0);
        s.handle(base_clock(5_010), Input::Tick);
        s.live_in_bucket.units = MS_PER_MIN;
        s.live_in_bucket.at_ms = 5_010;
        let next = numbered(2, W);
        let outs = have(&mut s, base_clock(5_010), second_link, &next, 8, 0);
        assert_eq!(wanted(&outs, second_link), vec![next.id()]);
        item(&mut s, base_clock(5_011), 1, &late, 8, 0);
        assert!(s.get(&late.id()).is_some(), "link {second_link}");
    }
}

#[test]
fn a_flood_does_not_starve_a_slow_neighbour_that_is_the_only_honest_one() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    up(&mut s, 0, 2, LinkMedium::Wifi);
    s.live_in_bucket.units = 0;
    // Answers on their way: (when, order) to (link, message). The honest one takes 6 s.
    let mut due: BTreeMap<(u64, u64), (u32, NearbyMessage)> = BTreeMap::new();
    let (mut by, mut sends) = (HashMap::new(), HashMap::new());
    let (mut n, mut order, mut honest) = (0_u32, 0, Vec::new());
    for t in (1_000..1_800_000_u64).step_by(100) {
        let mut outs = Vec::new();
        for (link, every, until) in [(1, 10_000, 1_200_000), (2, 500, 1_800_000)] {
            if t % every == 0 && t < until {
                n += 1;
                let m = numbered(n, W + (t / 1000) as u32);
                by.insert(m.id(), m.clone());
                if link == 1 {
                    honest.push(m.id());
                }
                outs.extend(have(&mut s, base_clock(t), link, &m, 8, 0));
            }
        }
        while let Some(entry) = due.first_entry().filter(|e| e.key().0 <= t) {
            let (link, m) = entry.remove();
            let age = (t / 1000) as u32 + W - m.sent_secs();
            outs.extend(item(&mut s, base_clock(t), link, &m, 8, age as u16));
        }
        outs.extend(s.handle(base_clock(t), Input::Tick));
        for link in [1, 2] {
            for id in wanted(&outs, link) {
                let times = sends.entry((link, id)).or_insert(0);
                if *times < MAX_BODY_SENDS {
                    *times += 1;
                    order += 1;
                    let wait = if link == 1 { 6_000 } else { 100 };
                    due.insert((t + wait, order), (link, by[&id].clone()));
                }
            }
        }
    }
    let shown = honest.iter().filter(|id| s.seen.contains(id)).count();
    assert_eq!(shown, honest.len());
}

/// Frames just over the pause apart, and timers that run late, as on a sleeping phone: the
/// pause lapses, but the next private frame comes before anything was asked.
#[test]
fn private_frames_a_little_apart_do_not_stop_the_channel() {
    for (every, tick_late) in [(1_000_u64, 1_u64), (1_020, 30), (3_000, 5_000)] {
        let mut s = sp(1);
        up(&mut s, 0, 1, LinkMedium::Ble);
        let private = || Input::PrivateActivity { link: LinkId(1) };
        s.handle(base_clock(1), private());
        let outs = have(&mut s, base_clock(2), 1, &numbered(1, W), 8, 0);
        let mut asked = wanted(&outs, 1).len();
        let mut next_frame = 1 + every;
        while next_frame < 60_000 {
            while let Some(t) = s
                .next_timer_ms()
                .map(|t| t + tick_late)
                .filter(|&t| t < next_frame)
            {
                asked += wanted(&s.handle(base_clock(t), Input::Tick), 1).len();
            }
            asked += wanted(&s.handle(base_clock(next_frame), private()), 1).len();
            next_frame += every;
        }
        assert!(
            asked > 0,
            "frames {every} ms apart, timers {tick_late} ms late"
        );
    }
}

/// Two phones on one link that stays up, the first `lose` bodies lost on the way. Returns when
/// the message arrived.
fn arrives_after_lost_bodies(lose: usize) -> Option<u64> {
    let m = numbered(1, W);
    let record = ExportedMessage {
        wire: m.wire_bytes().to_vec(),
        hops: 5,
        age_secs: 0,
        own: false,
        passed_on: false,
        shown_wall_secs: None,
    };
    let mut phones = [
        Spread::restore(vec![record], 0, base_clock(0), Box::new(TestRng(1))),
        sp(2),
    ];
    let link_up = |own: u64, peer: u64| Input::NeighbourUp {
        link: LinkId(1),
        neighbour: NeighbourKey(test_code(peer).0),
        medium: LinkMedium::Ble,
        own_code: test_code(own),
        peer_code: test_code(peer),
    };
    let mut queue = VecDeque::from([(1, 1, link_up(2, 1)), (1, 0, link_up(1, 2))]);
    let mut bodies = 0;
    loop {
        let timer = phones.iter().filter_map(Spread::next_timer_ms).min();
        let event = queue.front().map(|e| e.0);
        let t = timer.into_iter().chain(event).min()?;
        if t >= 3_600_000 {
            return None;
        }
        let work = if event == Some(t) {
            let e = queue.pop_front().unwrap();
            vec![(e.1, e.2)]
        } else {
            vec![(0, Input::Tick), (1, Input::Tick)]
        };
        for (who, input) in work {
            for out in phones[who].handle(base_clock(t), input) {
                match out {
                    Output::Send {
                        link,
                        number,
                        frame,
                    } => {
                        queue.push_back((t + 50, who, Input::Written { link, number }));
                        if matches!(frame, SpreadFrame::Item { .. }) {
                            bodies += 1;
                            if bodies <= lose {
                                continue;
                            }
                        }
                        let frame = Input::Frame {
                            link: Some(link),
                            frame,
                        };
                        queue.push_back((t + 50, 1 - who, frame));
                    }
                    Output::Delivered { .. } => return Some(t),
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn four_lost_bodies_are_not_final_while_the_link_stays_up() {
    for lose in [3, 4] {
        assert!(
            arrives_after_lost_bodies(lose).is_some(),
            "{lose} bodies lost"
        );
    }
}

/// Turns for the next free place, and deletion from a full store, go by neighbour: many links
/// with one key get the share of one.
#[test]
fn a_neighbour_with_many_links_gets_the_share_of_one() {
    for links in [1_u32, 4, 11] {
        let mut s = sp(1);
        up_as(&mut s, 0, 1, 99);
        for l in 2..2 + links {
            up_as(&mut s, 0, l, 77);
        }
        s.live_in_bucket.units = 0;
        let (mut bodies, mut n) = ([0_usize; 2], 0_u32);
        let mut asked: Vec<(u32, MessageId)> = Vec::new();
        let mut messages: HashMap<MessageId, NearbyMessage> = HashMap::new();
        let wants = |outs: &[Output]| -> Vec<(u32, MessageId)> {
            let mut all = Vec::new();
            for l in 1..2 + links {
                all.extend(wanted(outs, l).into_iter().map(|id| (l, id)));
            }
            all
        };
        for sec in 1..600_u64 {
            for l in 1..2 + links {
                // Each key offers more than there is room for, within its offer budget.
                let due = l == 1 || sec % u64::from(links) == u64::from(l - 2);
                for _ in 0..if due { 2 } else { 0 } {
                    n += 1;
                    let m = numbered(n, W + sec as u32);
                    messages.insert(m.id(), m.clone());
                    asked.extend(wants(&have(&mut s, base_clock(sec * 1000), l, &m, 8, 0)));
                }
            }
            asked.extend(wants(&s.handle(base_clock(sec * 1000 + 1), Input::Tick)));
            while let Some((l, id)) = asked.pop() {
                bodies[usize::from(l != 1)] += 1;
                let clock = base_clock(sec * 1000 + 2);
                asked.extend(wants(&item(&mut s, clock, l, &messages[&id], 8, 0)));
            }
        }
        let [one, many] = bodies;
        assert!(
            one * 5 >= many * 4,
            "{links} links: bodies {one} and {many}"
        );
        let held = held_from(&s, Some(1));
        assert!(
            held >= 80,
            "{links} links: held {held} of {}",
            s.held_count()
        );
    }
}

/// The author's clock is fast, so the body is older than its signed time allows, as offered.
/// The offer is given up after the fifth silence; the answer to that ask still counts.
#[test]
fn a_late_body_is_judged_by_the_offer_it_was_asked_for_even_when_that_is_gone() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    let mut asks = wanted(&have(&mut s, base_clock(10), 1, &m, 8, 700), 1).len();
    let mut t = 10;
    while s.neighbours[&LinkId(1)].offers.contains_key(&m.id()) {
        t = s.next_timer_ms().expect("a timer");
        asks += wanted(&s.handle(base_clock(t), Input::Tick), 1).len();
    }
    assert_eq!(asks, MAX_WANT_ATTEMPTS);
    let age = 700 + (t / 1000) as u16;
    item(&mut s, base_clock(t + 1), 1, &m, 8, age);
    assert!(s.get(&m.id()).is_some(), "given up after {t} ms");
}

/// The minutes at which the repeats of one message go out, to a neighbour that never asks.
fn repeat_minutes(s: &mut Spread, outs: Vec<Output>, from: u64, until_ms: u64) -> Vec<u64> {
    let frames = haves_by_timer(s, outs, from, until_ms);
    let repeats = frames.iter().filter(|(t, _)| *t >= HAVE_REPEAT_MS);
    repeats.map(|(t, _)| t / 60_000).collect()
}

#[test]
fn repeats_slow_down_while_nobody_asks() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let m = numbered(1, W);
    let outs = s.handle(base_clock(10), Input::LocalMessage { message: m.clone() });
    assert_eq!(
        repeat_minutes(&mut s, outs, 10, 8_000_000),
        vec![5, 15, 35, 75, 115]
    );
    // A `want` brings the short pause back.
    let outs = frame(&mut s, base_clock(8_000_001), 1, want_unknown(1, 1));
    assert_eq!(
        repeat_minutes(&mut s, outs, 8_000_001, 10_000_000),
        vec![135, 145, 165]
    );
    // So does a new message: its first `have` may be lost like any other.
    let next = numbered(2, W + 10_000);
    let outs = s.handle(
        base_clock(10_000_001),
        Input::LocalMessage { message: next },
    );
    assert_eq!(
        repeat_minutes(&mut s, outs, 10_000_001, 11_000_000),
        vec![166, 170, 180]
    );
}

/// Section A2: without a trusted clock the time off is unknown. Start empty and fetch again,
/// so the seen list is not put back either.
#[test]
fn nothing_is_restored_without_a_trusted_clock() {
    let mut old = sp(1);
    let m = numbered(1, W);
    old.handle(base_clock(10), Input::LocalMessage { message: m.clone() });
    let no_clock = Clock {
        mono_ms: 0,
        wall_secs: None,
    };
    let mut new = Spread::restore(old.export(10), 0, no_clock, Box::new(TestRng(2)));
    new.restore_seen(&old.export_seen());
    assert_eq!((new.held_count(), new.seen_count()), (0, 0));
}

/// Random offers, late answers and false ages while places are scarce. Whenever a late answer
/// takes a place, what is promised to the other neighbours is still covered.
#[test]
fn a_late_answer_leaves_every_other_neighbours_places_covered() {
    let mut late_places = 0;
    for seed in 0..200_u64 {
        let mut r = TestRng(seed + 77);
        let mut s = sp(seed);
        let messages: Vec<_> = (0..300).map(|i| numbered(i, W)).collect();
        for l in 1..=5 {
            up(&mut s, 10, l, LinkMedium::Wifi);
        }
        let mut t = 10;
        for _ in 0..500 {
            t += [0, 10, 300, 5_000][(r.next_u64() % 4) as usize];
            let step = r.next_u64() % 4;
            // Room for one new promise when something is offered; else only what is promised.
            for live in [true, false] {
                let wants = s.neighbours.values().flat_map(|nb| nb.in_flight.values());
                let promised = wants.filter(|w| w.is_live == live).count() as u64;
                let bucket = if live {
                    &mut s.live_in_bucket
                } else {
                    &mut s.history_in_bucket
                };
                // Not between two answers: what one takes is gone for the next.
                if step != 2 {
                    bucket.units = (promised + u64::from(step < 2)) * MS_PER_MIN;
                }
                bucket.at_ms = t;
            }
            let l = 1 + (r.next_u64() % 5) as u32;
            // A few IDs at a time, so that several neighbours offer the same ones.
            let m = &messages[(t / 8_000 + r.next_u64() % 2) as usize % 300];
            match step {
                0 | 1 => {
                    have(&mut s, base_clock(t), l, m, 8, 0);
                }
                2 => {
                    // What is due happens first, so that the state read here is the one the
                    // answer meets.
                    s.handle(base_clock(t), Input::Tick);
                    let nb = &s.neighbours[&LinkId(l)];
                    let asked: Vec<_> = nb.in_flight.keys().chain(nb.late.keys()).collect();
                    if asked.is_empty() {
                        continue;
                    }
                    let id = *asked[(r.next_u64() % asked.len() as u64) as usize];
                    let m = messages.iter().find(|m| m.id() == id).unwrap();
                    let late = !nb.in_flight.contains_key(&id);
                    let others = s.neighbours.iter().filter(|(link, _)| link.0 != l);
                    let wants: Vec<_> = others.flat_map(|(_, nb)| nb.in_flight.values()).collect();
                    // Only reserved asks hold a promised place (review4 2.1).
                    let promised = [true, false].map(|live| {
                        wants
                            .iter()
                            .filter(|w| w.reserved && w.is_live == live)
                            .count() as u64
                    });
                    let before = [s.live_in_bucket.units, s.history_in_bucket.units];
                    item(&mut s, base_clock(t), l, m, 8, 21_599);
                    let after = [s.live_in_bucket.units, s.history_in_bucket.units];
                    for class in [0, 1] {
                        if !late || after[class] >= before[class] {
                            continue;
                        }
                        late_places += 1;
                        let left = after[class] / MS_PER_MIN;
                        assert!(
                            left >= promised[class],
                            "seed {seed} at {t}: {} promised, {left} left",
                            promised[class]
                        );
                    }
                }
                _ => {
                    s.handle(base_clock(t), Input::Tick);
                }
            }
        }
    }
    assert!(late_places > 100, "{late_places}");
}

#[test]
fn the_fifth_gone_gives_the_id_up_on_every_link_of_the_neighbour() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 7);
    up_as(&mut s, 0, 2, 7);
    let x = numbered(1, W);
    let offered =
        |s: &Spread| [1, 2].map(|l| s.neighbours[&LinkId(l)].offers.contains_key(&x.id()));
    let mut outs = have(&mut s, base_clock(10), 1, &x, 8, 0);
    outs.extend(have(&mut s, base_clock(10), 2, &x, 8, 0));
    let mut t = 10;
    for round in 1..=MAX_WANT_ATTEMPTS {
        while wanted(&outs, 1).is_empty() && wanted(&outs, 2).is_empty() {
            t = s.next_timer_ms().expect("a timer");
            outs = s.handle(base_clock(t), Input::Tick);
        }
        let l = if wanted(&outs, 1).is_empty() { 2 } else { 1 };
        let gone = SpreadFrame::Gone {
            sender: test_code(u64::from(l) + 5000),
            ids: vec![x.id()],
        };
        outs = frame(&mut s, base_clock(t + 1), l, gone);
        if round < MAX_WANT_ATTEMPTS {
            assert!(offered(&s).contains(&true), "round {round}");
            outs.extend(have(&mut s, base_clock(t + 2), l, &x, 8, 0));
        }
    }
    assert_eq!(offered(&s), [false, false]);
}

/// A dropped link does not turn its neighbour's messages into nobody's while another of its
/// links is up.
#[test]
fn messages_stay_the_neighbours_while_another_of_its_links_is_up() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 7);
    up_as(&mut s, 0, 2, 7);
    let m = numbered(1, W);
    have(&mut s, base_clock(10), 1, &m, 8, 0);
    item(&mut s, base_clock(11), 1, &m, 8, 0);
    assert_eq!(held_from(&s, Some(1)), 1);
    s.handle(base_clock(12), Input::NeighbourDown { link: LinkId(1) });
    assert_eq!(held_from(&s, Some(2)), 1);
    s.handle(base_clock(13), Input::NeighbourDown { link: LinkId(2) });
    // The key is stored on the message, so it stays that neighbour's group even with no
    // link up (and a reconnect on a new link joins the same group: see the test below).
    assert_eq!(held_from(&s, None), 0);
    let key = NeighbourKey(test_code(7).0);
    assert_eq!(s.held.values().filter(|h| h.origin == Some(key)).count(), 1);
}

/// Review4 2.1: a late answer spending its own neighbour's promised place must give that
/// promise up, or the neighbour's own in-time answer steals an honest neighbour's place.
#[test]
fn a_late_answer_gives_up_its_own_place_so_its_next_answer_cannot_steal_an_honest_one() {
    let mut s = sp(1);
    up_as(&mut s, 0, 2, 7);
    up_as(&mut s, 0, 1, 99);
    let late = numbered(1, W);
    have(&mut s, base_clock(10), 2, &late, 8, 0);
    s.handle(base_clock(5_010), Input::Tick);
    assert!(s.neighbours[&LinkId(2)].late.contains_key(&late.id()));
    // Two tokens: one promised to the honest neighbour, one to the attacker.
    s.live_in_bucket.units = 2 * MS_PER_MIN;
    s.live_in_bucket.at_ms = 5_010;
    let honest = numbered(2, W);
    let outs = have(&mut s, base_clock(5_010), 1, &honest, 8, 0);
    assert_eq!(wanted(&outs, 1), vec![honest.id()]);
    let own = numbered(3, W);
    let outs = have(&mut s, base_clock(5_010), 2, &own, 8, 0);
    assert_eq!(wanted(&outs, 2), vec![own.id()]);
    item(&mut s, base_clock(5_011), 2, &late, 8, 0);
    assert!(
        s.get(&late.id()).is_some(),
        "the late answer itself is kept"
    );
    item(&mut s, base_clock(5_012), 2, &own, 8, 0);
    assert!(
        s.get(&own.id()).is_none(),
        "the attacker's own in-time answer took the honest neighbour's place"
    );
    item(&mut s, base_clock(5_013), 1, &honest, 8, 0);
    assert!(
        s.get(&honest.id()).is_some(),
        "the honest neighbour's promised place was stolen"
    );
}

/// Review4 2.2: disconnecting with an ask outstanding counts as no answer, and the record
/// survives the reconnect for the remembering span (bounded, then forgotten).
#[test]
fn disconnecting_with_an_unanswered_ask_counts_and_survives_a_reconnect() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 101);
    let x = numbered(1, W);
    let outs = have(&mut s, base_clock(10), 1, &x, 8, 0);
    assert_eq!(wanted(&outs, 1), vec![x.id()]);
    down(&mut s, 20, 1);
    let key = NeighbourKey(test_code(101).0);
    let mark = s.keys[&key].unanswered.get(&x.id()).expect("unanswered");
    assert_eq!(mark.attempts, 1);
    // A first disconnect is recorded without a pause (ordinary churn); the next one pauses.
    assert_eq!(mark.not_before_ms, 20);
    up_as(&mut s, 30, 2, 101);
    assert!(
        s.keys[&key].unanswered.get(&x.id()).is_some(),
        "a reconnect wiped the record"
    );
    down(&mut s, 40, 2);
    up_as(&mut s, 40 + REMEMBER_NEIGHBOUR_MS, 3, 101);
    assert!(
        s.keys[&key].unanswered.get(&x.id()).is_none(),
        "the record is kept past the remembering span"
    );
}

/// Review4 2.2 end to end: two keys alternating disconnect/reconnect cannot keep a chosen
/// ID from the honest neighbour for ever.
#[test]
fn disconnecting_in_turns_cannot_keep_an_id_from_an_honest_neighbour() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 99);
    up_as(&mut s, 0, 2, 103);
    up_as(&mut s, 0, 3, 101);
    up_as(&mut s, 0, 4, 102);
    let x = numbered(1, W);
    let mut outs = Vec::new();
    for l in [3, 4, 1] {
        outs.extend(have(&mut s, base_clock(100), l, &x, 8, 0));
    }
    let (mut t, mut n) = (100_u64, 1_000);
    while t < 1_800_000 && !wanted(&outs, 1).contains(&x.id()) {
        let end = t + 4_500;
        while let Some(due) = s.next_timer_ms().filter(|&due| due < end) {
            outs.extend(s.handle(base_clock(due), Input::Tick));
        }
        t = end;
        // A throwaway offer and its `gone` move the turn past the honest neighbour, as in
        // the review probe; then whichever attacker was asked disconnects instead of
        // answering, reconnects with the same key and offers the ID again.
        for _ in 0..2 {
            n += 1;
            let throwaway = numbered(n, W + (t / 1000) as u32);
            outs.extend(have(&mut s, base_clock(t), 2, &throwaway, 8, 0));
            let gone = SpreadFrame::Gone {
                sender: test_code(5002),
                ids: vec![throwaway.id()],
            };
            outs.extend(frame(&mut s, base_clock(t), 2, gone));
        }
        let holder = [3, 4]
            .into_iter()
            .find(|&l| s.neighbours[&LinkId(l)].in_flight.contains_key(&x.id()));
        if let Some(holder) = holder {
            let key = if holder == 3 { 101 } else { 102 };
            down(&mut s, t, holder);
            up_as(&mut s, t, holder, key);
            outs.extend(have(&mut s, base_clock(t), holder, &x, 8, 0));
        }
    }
    assert!(
        wanted(&outs, 1).contains(&x.id()),
        "the honest neighbour was not asked within 30 minutes of disconnect rotation"
    );
}

/// Nit: without a clock, a late body whose offer was dropped is judged by the offer it was
/// asked for: false age and hops from the wire alone must not win.
#[test]
fn a_clockless_late_body_uses_the_offer_it_was_asked_for_for_age_and_hops() {
    let no_clock = |mono_ms: u64| Clock {
        mono_ms,
        wall_secs: None,
    };
    let mut s = sp(1);
    s.handle(
        no_clock(0),
        Input::NeighbourUp {
            link: LinkId(1),
            neighbour: NeighbourKey(test_code(5001).0),
            medium: LinkMedium::Wifi,
            own_code: test_code(2),
            peer_code: test_code(5001),
        },
    );
    let m = numbered(1, W);
    have(&mut s, no_clock(10), 1, &m, 8, 0);
    let mut t = 10;
    while s.neighbours[&LinkId(1)].offers.contains_key(&m.id()) {
        t = s.next_timer_ms().expect("a timer");
        s.handle(no_clock(t), Input::Tick);
    }
    item(&mut s, no_clock(t + 1), 1, &m, 1, 21_595);
    assert!(s.get(&m.id()).is_some(), "kept at {t} ms");
    let rec = s
        .export(t + 1)
        .into_iter()
        .find(|r| r.wire == m.wire_bytes())
        .expect("exported");
    assert!(
        rec.age_secs < 10_000,
        "false age 21595 was believed, stored age {}",
        rec.age_secs
    );
    assert_eq!(
        s.stored_hops(&m.id()),
        Some(7),
        "the asked-for offer had 8 hops"
    );
}

/// Nit: overdue wants are expired by private activity too, not only by the next tick.
#[test]
fn private_activity_expires_overdue_wants_without_a_tick() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    let (m1, m2, m3) = (numbered(1, W), numbered(2, W), numbered(3, W));
    have(&mut s, base_clock(10), 1, &m1, 8, 0);
    have(&mut s, base_clock(10), 1, &m2, 8, 0);
    let outs = have(&mut s, base_clock(10), 1, &m3, 8, 0);
    assert!(
        wanted(&outs, 1).is_empty(),
        "both Bluetooth places are taken"
    );
    // No Tick past the 5 s timeout: the private frame itself must free the places.
    let outs = s.handle(
        base_clock(6_010),
        Input::PrivateActivity { link: LinkId(1) },
    );
    assert_eq!(wanted(&outs, 1), vec![m3.id()]);
}

/// Nit: a neighbour that reconnects on a new link keeps one eviction group.
#[test]
fn reconnecting_stays_one_eviction_group() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 77);
    give(&mut s, 10, 1, &numbered(1, W));
    down(&mut s, 12, 1);
    up_as(&mut s, 13, 2, 77);
    give(&mut s, 14, 2, &numbered(2, W));
    assert_eq!(held_from(&s, Some(2)), 2);
    assert_eq!(held_from(&s, None), 0);
}

/// D-116: when the store fills, messages of names already known (first seen at least
/// 10 minutes ago) are deleted last; fresh fake names gain nothing.
#[test]
fn known_names_messages_are_deleted_last_when_the_store_fills() {
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Wifi);
    let known = make_msg(&unique_ident(900), W, "Known", "first");
    give(&mut s, 10, 1, &known);
    let start = 10 + KNOWN_AUTHOR_AGE_MS + 1_000;
    let mut first_unknown = None;
    for i in 0..210_u32 {
        let t = start + u64::from(i) * 1_100;
        let m = numbered(5_000 + i, W + (t / 1000) as u32);
        if i == 0 {
            first_unknown = Some(m.id());
        }
        give(&mut s, t, 1, &m);
    }
    assert_eq!(s.held_count(), MAX_HELD_MESSAGES);
    assert!(
        s.get(&known.id()).is_some(),
        "a known name's message was deleted while fresh names were kept"
    );
    assert!(
        s.get(&first_unknown.unwrap()).is_none(),
        "a fresh fake name was kept over a known name's message"
    );
}

/// D-116 must not invert the fairness rule: the group to delete from is chosen by the
/// plain largest-share rule first, and known names are only spared inside that group.
/// A flooder whose fake names have aged into "known" must not be able to push the
/// deletion onto an honest neighbour's new names.
#[test]
fn known_names_are_spared_only_inside_the_group_chosen_for_deletion() {
    let mut s = sp(1);
    up_as(&mut s, 0, 1, 201);
    up_as(&mut s, 0, 2, 202);
    let mut t = 10_u64;
    for i in 0..160_u32 {
        give(&mut s, t, 1, &numbered(10_000 + i, W + (t / 1000) as u32));
        t += 1_100;
    }
    // Ten minutes after the flooder's last name was first seen: all his names are known.
    t += KNOWN_AUTHOR_AGE_MS;
    for i in 0..45_u32 {
        give(&mut s, t, 2, &numbered(20_000 + i, W + (t / 1000) as u32));
        t += 1_100;
    }
    assert_eq!(s.held_count(), MAX_HELD_MESSAGES);
    assert_eq!(
        held_from(&s, Some(1)),
        155,
        "the largest share (the flooder) did not lose the overflow"
    );
    assert_eq!(
        held_from(&s, Some(2)),
        45,
        "the honest neighbour's new-name messages took the flooder's deletions"
    );
}

/// What a screen shows, oldest first, by text.
fn shown_texts(s: &Spread) -> Vec<String> {
    s.visible_messages()
        .iter()
        .map(|m| m.text().to_owned())
        .collect()
}

/// `item` for a message written at `W + sent`, which comes in at `W + at` with this age.
fn come(s: &mut Spread, at: u64, m: &NearbyMessage, age: u16) {
    let c = Clock {
        mono_ms: at * 1000,
        wall_secs: Some(u64::from(W) + at),
    };
    have(s, c, 1, m, 8, age);
    item(s, c, 1, m, 8, age);
    assert!(s.get(&m.id()).is_some(), "{} was not taken", m.text());
}

#[test]
fn late_messages_stand_where_they_were_written() {
    let (kite, moss) = (unique_ident(1), unique_ident(2));
    let note = |who: &Identity, at: u32, text: &str| make_msg(who, W + at, "Kite", text);
    let notes = [
        note(&kite, 10, "one"),
        note(&moss, 40, "two"),
        note(&kite, 70, "three"),
        note(&kite, 72, "four"),
    ];
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    // Newest first, as a newcomer is offered them.
    for m in notes.iter().rev() {
        come(&mut s, 300, m, (300 - (m.sent_secs() - W)) as u16);
    }
    let written = ["one", "two", "three", "four"];
    assert_eq!(shown_texts(&s), written);
    // One that comes live goes to the end, and an old one that comes last does not.
    come(&mut s, 310, &note(&moss, 310, "five"), 0);
    come(&mut s, 320, &note(&moss, 20, "one and a half"), 300);
    let written = ["one", "one and a half", "two", "three", "four", "five"];
    assert_eq!(shown_texts(&s), written);

    // The same after a restart ten minutes later.
    let clock = Clock {
        mono_ms: 0,
        wall_secs: Some(u64::from(W) + 920),
    };
    let s = Spread::restore(s.export(320_000), 600, clock, Box::new(TestRng(2)));
    assert_eq!(shown_texts(&s), written);
}

#[test]
fn a_slow_link_does_not_turn_round_the_messages_of_one_author() {
    let (kite, moss) = (unique_ident(1), unique_ident(2));
    let note = |who: &Identity, at: u32, text: &str| make_msg(who, W + at, "Kite", text);
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    // The time on the way is in nobody's age: the first body needed 9 seconds longer.
    come(&mut s, 300, &note(&kite, 104, "second"), 196);
    come(&mut s, 309, &note(&kite, 100, "first"), 200);
    assert_eq!(shown_texts(&s), ["first", "second"]);
    // Somebody else's clock is not compared with it: Moss's is 30 seconds slow.
    come(&mut s, 310, &note(&moss, 280, "answer"), 0);
    assert_eq!(shown_texts(&s), ["first", "second", "answer"]);
}

#[test]
fn a_false_time_does_not_hold_a_message_at_the_end_or_move_others() {
    let (kite, moss, liar) = (unique_ident(1), unique_ident(2), unique_ident(3));
    let note = |who: &Identity, at: u32, text: &str| make_msg(who, W + at, "Kite", text);
    let mut s = sp(1);
    up(&mut s, 0, 1, LinkMedium::Ble);
    come(&mut s, 1_000, &note(&kite, 1_000, "one"), 0);
    // Signed as far ahead as this clock takes, and one signed hours back: both arrive live.
    let ahead = FUTURE_TOLERANCE_SECS as u32 - 5;
    come(&mut s, 1_010, &note(&liar, 1_010 + ahead, "ahead"), 0);
    come(&mut s, 1_020, &note(&moss, 1_020, "two"), 0);
    // An old message with a false age of 0 stands where it came in, no later.
    come(&mut s, 1_030, &note(&kite, 5, "old"), 0);
    come(&mut s, 1_040, &note(&moss, 1_040, "three"), 0);
    // The clock of this author was put back in between: the signed order would be wrong.
    come(&mut s, 1_050, &note(&liar, 100, "put back"), 0);
    come(&mut s, 1_060, &note(&kite, 1_060, "four"), 0);
    let written = ["one", "ahead", "two", "old", "three", "put back", "four"];
    assert_eq!(shown_texts(&s), written);
}

#[test]
fn own_messages_keep_their_order_when_this_clock_is_put_back() {
    let own = unique_ident(1);
    let mut s = sp(1);
    for (mono_s, wall, text) in [(10, 1_000, "one"), (40, 970, "two"), (70, 1_000, "three")] {
        let clock = Clock {
            mono_ms: mono_s * 1000,
            wall_secs: Some(u64::from(W) + wall),
        };
        let message = make_msg(&own, W + wall as u32, "Kite", text);
        s.handle(clock, Input::LocalMessage { message });
    }
    assert_eq!(shown_texts(&s), ["one", "two", "three"]);
}
