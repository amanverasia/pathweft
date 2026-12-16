use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::{Identity, NodeId};

fn identity(actor: u8) -> Identity {
    Identity::from_seed([actor; 32]).unwrap()
}

fn node(actor: u8) -> NodeId {
    identity(actor).id()
}

fn create(nonce: u8) -> Event {
    let creator = identity(1);
    Event::sign(
        &creator,
        [0; 32],
        &[],
        EventBody::Create {
            name: "Test Group".into(),
            channel: "fixture.group".parse().unwrap(),
            creator_identity: creator.public_key(),
            nonce: [nonce; 16],
        },
    )
    .unwrap()
}

fn add(actor: u8) -> EventBody {
    EventBody::Add {
        identity: identity(actor).public_key(),
        replaces: None,
        label: format!("M{actor}"),
    }
}

fn sign(group: GroupId, actor: u8, parents: &[EventId], body: EventBody) -> Event {
    let mut parents = parents.to_vec();
    parents.sort_unstable();
    Event::sign(&identity(actor), group, &parents, body).unwrap()
}

struct Log(Vec<Event>);

impl Log {
    fn new() -> Self {
        Self(vec![create(1)])
    }

    fn group(&self) -> GroupId {
        self.0[0].id()
    }

    fn event(&mut self, actor: u8, parents: &[usize], body: EventBody) -> usize {
        let parents = parents.iter().map(|&i| self.0[i].id()).collect::<Vec<_>>();
        self.0.push(sign(self.group(), actor, &parents, body));
        self.0.len() - 1
    }

    fn append(&mut self, actor: u8, body: EventBody) -> usize {
        self.event(actor, &[self.0.len() - 1], body)
    }

    fn admin(&mut self, actor: u8) -> usize {
        self.append(1, add(actor));
        self.append(1, EventBody::Promote(node(actor)))
    }

    fn id(&self, index: usize) -> EventId {
        self.0[index].id()
    }

    fn resolve(&self) -> Resolution {
        resolve(self.group(), &self.0)
    }

    fn check(&self, rejected: &[(usize, Rejection)], members: &[u8], admins: &[u8]) -> Resolution {
        let result = self.resolve();
        let rejected: BTreeMap<_, _> = rejected
            .iter()
            .map(|(i, why)| (self.id(*i), why.clone()))
            .collect();
        let accepted = self
            .0
            .iter()
            .map(Event::id)
            .filter(|id| !rejected.contains_key(id))
            .collect();
        assert_eq!(result.accepted, accepted);
        assert_eq!(result.rejected, rejected);
        assert_eq!(
            result.members.keys().copied().collect::<BTreeSet<_>>(),
            members.iter().map(|&a| node(a)).collect()
        );
        assert_eq!(result.admins, admins.iter().map(|&a| node(a)).collect());
        let rejected_reports = result
            .reports
            .iter()
            .filter_map(|report| match report {
                Report::RejectedEvent { event, reason } => Some((*event, reason.clone())),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(rejected_reports, rejected);
        result
    }
}

fn known_log() -> Log {
    let mut log = Log::new();
    log.admin(2);
    log.append(1, add(3));
    log.append(1, EventBody::Demote(node(2)));
    log.append(2, EventBody::Leave);
    log.append(1, EventBody::Remove(node(3)));
    log.append(
        1,
        EventBody::Add {
            identity: identity(4).public_key(),
            replaces: Some(node(3)),
            label: "M4".into(),
        },
    );
    log
}

#[test]
fn encoding_known_answers() {
    let log = known_log();
    let actual: Vec<_> = log
        .0
        .iter()
        .map(|e| {
            serde_json::json!({
                "M": hex::encode(e.message()),
                "event_id": hex::encode(e.id()),
                "signature": hex::encode(e.signature()),
                "wire": hex::encode(e.wire()),
            })
        })
        .collect();
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("known-answers.json")).unwrap();
    assert_eq!(serde_json::Value::Array(actual), expected);
    let result = log.check(&[], &[1, 4], &[1]);
    assert!(result.reports.contains(&Report::KeyChangedPending {
        old: node(3),
        new: node(4),
        by: node(1)
    }));
    for event in &log.0 {
        assert_eq!(&Event::decode(event.wire()).unwrap(), event);
    }
}

#[test]
fn strict_decoding() {
    let root = create(1);
    let p1 = [1; 32];
    let p2 = [2; 32];
    let event = sign(root.id(), 1, &[p1, p2], add(2));
    let patch = |event: &Event, offset: usize, patch: &[u8], expected| {
        let mut wire = event.wire().to_vec();
        wire[offset..offset + patch.len()].copy_from_slice(patch);
        assert_eq!(Event::decode(&wire), Err(expected));
    };
    patch(&root, 0, &[2], EventError::Version);
    patch(&root, 1, &[7], EventError::Type);
    patch(&root, 2, &[1], EventError::CreateGroupId);
    patch(&root, 34, &[0; 32], EventError::CreateAuthor);
    patch(&root, 66, &[1], EventError::CreateWithParents);
    patch(&event, 66, &[9], EventError::TooManyParents);
    patch(&event, 66, &[0], EventError::NoParents);
    patch(&event, 67, &p2, EventError::ParentOrder);
    patch(&event, 67, &[3; 32], EventError::ParentOrder);
    patch(&root, 67, &[0], EventError::NameLength);
    patch(&root, 67, &[49], EventError::NameLength);
    patch(&root, 68, b" ", EventError::Name);
    patch(&root, 69, b"  ", EventError::Name);
    patch(&root, 77, b" ", EventError::Name);
    patch(&root, 68, &[0x1f], EventError::Name);
    patch(&root, 68, &[0x7f], EventError::Name);
    patch(&root, 68, &[0xff], EventError::Name);
    patch(&root, 78, &[0], EventError::ChannelLength);
    patch(&root, 79, b"Fixture.group", EventError::Channel);
    patch(&root, 79, b"fixture_group", EventError::Channel);
    patch(&root, 79, b"fixture..roup", EventError::Channel);
    patch(&root, 79, &[0xff], EventError::Channel);
    let add_start = 67 + 64;
    patch(&event, add_start, &[0; 32], EventError::Identity);
    patch(&event, add_start + 32, &[0; 32], EventError::Identity);
    let mut small_order = [0; 32];
    small_order[0] = 1;
    patch(&event, add_start + 32, &small_order, EventError::Identity);
    patch(&event, add_start + 32, &[0xff; 32], EventError::Identity);
    patch(&event, add_start + 97, b" ", EventError::Label);
    patch(&event, add_start + 96, &[33], EventError::LabelLength);
    let mut wire = event.wire().to_vec();
    wire.insert(event.message().len(), 0);
    assert_eq!(Event::decode(&wire), Err(EventError::TrailingBytes));
    assert_eq!(
        Event::decode(&wire[..wire.len() - 2]),
        Err(EventError::Length)
    );
    assert_eq!(Event::decode(&[0; 521]), Err(EventError::Oversized));
    assert_eq!(Event::decode(&[]), Err(EventError::TooShort));

    let parents = (1..=8).map(|n| [n; 32]).collect::<Vec<_>>();
    let max_add = sign(
        root.id(),
        1,
        &parents,
        EventBody::Add {
            identity: identity(2).public_key(),
            replaces: None,
            label: "A".repeat(32),
        },
    );
    // The field sizes in section 1 sum to 516 as stated.
    assert_eq!(max_add.wire().len(), 516);
    let mut long_label = max_add.wire().to_vec();
    long_label[67 + 8 * 32 + 96] = 33;
    long_label.insert(max_add.message().len(), b'A');
    assert_eq!(Event::decode(&long_label), Err(EventError::LabelLength));
}

#[test]
fn signatures_and_group_root() {
    let mut log = Log::new();
    let original = log.append(1, add(2));
    let good = log.0.pop().unwrap();
    let mut wire = good.message().to_vec();
    wire.extend_from_slice(&identity(1).sign(b"other/domain", good.message()).unwrap());
    let bad = Event::decode(&wire).unwrap();
    assert_eq!(bad.id(), good.id());
    log.0.push(bad.clone());
    let child = log.append(1, add(3));
    log.check(
        &[
            (original, Rejection::BadSignature),
            (child, Rejection::ParentNotLocallyOk(good.id())),
        ],
        &[1],
        &[1],
    );
    log.0.push(good);
    assert!(log.resolve().rejected.is_empty());
    let mut wire = bad.wire().to_vec();
    *wire.last_mut().unwrap() ^= 1;
    assert!(
        !Event::decode(&wire)
            .unwrap()
            .verify(&identity(1).public_key())
    );

    let wrong_root = create(2);
    let wrong = sign(wrong_root.id(), 1, &[log.group()], add(4));
    let wrong_id = wrong.id();
    log.0.push(wrong);
    log.0.push(wrong_root);
    assert_eq!(
        log.resolve().rejected.get(&wrong_id),
        Some(&Rejection::WrongGroup)
    );
    let foreign_parent = sign(log.group(), 1, &[log.id(log.0.len() - 1)], add(5));
    assert_eq!(
        resolve(
            log.group(),
            &[log.0.last().unwrap().clone(), foreign_parent.clone()]
        )
        .rejected[&foreign_parent.id()],
        Rejection::ParentNotLocallyOk(log.id(log.0.len() - 1)),
    );
}

#[test]
fn local_authority() {
    let mut log = Log::new();
    let member = log.append(1, add(2));
    let promoted = log.append(1, EventBody::Promote(node(2)));
    let demoted = log.append(2, EventBody::Demote(node(2)));
    let left = log.append(2, EventBody::Leave);
    log.append(1, add(3));
    log.append(1, EventBody::Remove(node(3)));
    let bad = [
        (2, member, add(4), Rejection::AuthorNotAdmin),
        (
            2,
            member,
            EventBody::Remove(node(1)),
            Rejection::AuthorNotAdmin,
        ),
        (
            2,
            member,
            EventBody::Promote(node(2)),
            Rejection::AuthorNotAdmin,
        ),
        (
            2,
            member,
            EventBody::Demote(node(1)),
            Rejection::AuthorNotAdmin,
        ),
        (1, member, add(2), Rejection::AlreadyMember),
        (1, member, EventBody::Remove(node(1)), Rejection::RemoveSelf),
        (
            1,
            member,
            EventBody::Remove(node(4)),
            Rejection::TargetNotMember,
        ),
        (
            1,
            member,
            EventBody::Promote(node(4)),
            Rejection::TargetNotMember,
        ),
        (
            1,
            promoted,
            EventBody::Promote(node(2)),
            Rejection::TargetAlreadyAdmin,
        ),
        (
            1,
            demoted,
            EventBody::Demote(node(2)),
            Rejection::TargetNotAdmin,
        ),
        (1, member, EventBody::Demote(node(1)), Rejection::LastAdmin),
        (1, member, EventBody::Leave, Rejection::LastAdmin),
        (2, left, EventBody::Leave, Rejection::AuthorNotMember),
        (2, left, add(4), Rejection::AuthorNotMember),
        (4, member, EventBody::Leave, Rejection::UnknownAuthor),
        (
            1,
            member,
            EventBody::Add {
                identity: identity(4).public_key(),
                replaces: Some(node(2)),
                label: String::new(),
            },
            Rejection::ReplacesCurrentMember,
        ),
        (
            1,
            member,
            EventBody::Add {
                identity: identity(4).public_key(),
                replaces: Some(node(3)),
                label: String::new(),
            },
            Rejection::ReplacesNeverMember,
        ),
    ];
    let rejected: Vec<_> = bad
        .into_iter()
        .map(|(a, p, body, why)| (log.event(a, &[p], body), why))
        .collect();
    log.check(&rejected, &[1], &[1]);
}

#[test]
fn local_and_replay_member_cap() {
    let mut log = Log::new();
    for actor in 2..=24 {
        log.append(1, add(actor));
    }
    let past = log.0.len() - 1;
    let a = log.append(1, add(25));
    let b = log.event(1, &[past], add(26));
    let c = log.event(1, &[a, b], add(27));
    let result = log.resolve();
    assert_eq!(
        result.rejected,
        BTreeMap::from([(log.id(c), Rejection::MemberCap)])
    );
    let later_id = log.id(a).max(log.id(b));
    assert_eq!(result.members.len(), 25);
    assert!(
        result
            .reports
            .contains(&Report::Conflict(Conflict::MemberCap { event: later_id }))
    );
}

#[test]
fn strong_remove_and_seen_add_examples_1_2_3() {
    for seen in [false, true] {
        let mut log = Log::new();
        log.admin(2);
        let past = log.admin(3);
        let added = log.event(3, &[past], add(4));
        let removed = log.event(
            1,
            &[if seen { added } else { past }],
            EventBody::Remove(node(3)),
        );
        if seen {
            let result = log.check(&[], &[1, 2, 4], &[1, 2]);
            assert_eq!(result.members[&node(4)].introduced_by, node(3));
        } else {
            log.check(
                &[(added, Rejection::Attacked(log.id(removed)))],
                &[1, 2],
                &[1, 2],
            );
            let child = log.event(2, &[added], add(5));
            log.event(2, &[removed], add(6));
            let result = log.check(
                &[
                    (added, Rejection::Attacked(log.id(removed))),
                    (child, Rejection::ParentRejected(log.id(added))),
                ],
                &[1, 2, 6],
                &[1, 2],
            );
            assert!(result.reports.contains(&Report::MemberRemoved {
                member: node(3),
                by: node(1),
                reason: RemovalReason::Removed,
            }));
        }
    }
}

#[test]
fn senior_duels_examples_4_5_6_and_6b() {
    for example in [4, 5, 6, 60] {
        let mut log = Log::new();
        let third_admin = example == 5;
        let backdated = example >= 6;
        if backdated {
            log.append(1, add(4));
        }
        let old = log.admin(2);
        let latest = match example {
            5 => log.admin(3),
            6 | 60 => log.append(4, EventBody::Leave),
            _ => old,
        };
        let senior = log.event(
            1,
            &[if example == 60 { old } else { latest }],
            EventBody::Remove(node(2)),
        );
        let junior = log.event(
            2,
            &[if example == 6 { old } else { latest }],
            EventBody::Remove(node(1)),
        );
        let rejected_add = log.event(2, &[old], add(5));
        let result = log.check(
            &[
                (junior, Rejection::Attacked(log.id(senior))),
                (rejected_add, Rejection::Attacked(log.id(senior))),
            ],
            if third_admin { &[1, 3] } else { &[1] },
            if third_admin { &[1, 3] } else { &[1] },
        );
        assert!(
            result
                .reports
                .contains(&mutual_report(&log, senior, junior))
        );
        assert!(result.reports.iter().any(|report| matches!(report, Report::Conflict(Conflict::AuthorFork { events, .. }) if events.contains(&log.id(junior)) && events.contains(&log.id(rejected_add)))));
    }
}

#[test]
fn restriction_chain_and_cycle_examples_7_8() {
    let mut log = Log::new();
    log.admin(2);
    log.admin(3);
    let past = log.admin(4);
    let a = log.event(1, &[past], EventBody::Remove(node(2)));
    let b = log.event(2, &[past], EventBody::Remove(node(3)));
    log.check(
        &[(b, Rejection::Attacked(log.id(a)))],
        &[1, 3, 4],
        &[1, 3, 4],
    );
    let c = log.event(3, &[past], EventBody::Remove(node(1)));
    let result = log.check(
        &[
            (a, Rejection::Cycle),
            (b, Rejection::Cycle),
            (c, Rejection::Cycle),
        ],
        &[1, 2, 3, 4],
        &[1, 2, 3, 4],
    );
    let mut events = vec![log.id(a), log.id(b), log.id(c)];
    events.sort_unstable();
    assert!(
        result
            .reports
            .contains(&Report::Conflict(Conflict::Cycle { events }))
    );
}

#[test]
fn last_admin_and_canonical_order_example_9() {
    let mut log = Log::new();
    let past = log.admin(2);
    let a = log.event(1, &[past], EventBody::Leave);
    let b = log.event(2, &[past], EventBody::Leave);
    let (first, guarded, survivor) = if log.id(a) < log.id(b) {
        (a, b, 2)
    } else {
        (b, a, 1)
    };
    let result = log.check(&[], &[survivor], &[survivor]);
    assert_eq!(
        result.canonical_order[past + 1..],
        [log.id(first), log.id(guarded)]
    );
    assert!(
        result
            .reports
            .contains(&Report::Conflict(Conflict::LastAdminKept {
                event: log.id(guarded)
            }))
    );
    let mut reversed = log.0.clone();
    reversed.reverse();
    assert_eq!(result, resolve(log.group(), &reversed));
}

#[test]
fn rank_uses_own_past_example_11() {
    let mut log = Log::new();
    log.append(1, add(2)); // R
    log.append(1, add(4)); // C already present when R backdates the promotion.
    let early = log.append(1, EventBody::Promote(node(2)));
    log.append(1, add(3)); // B
    log.append(1, add(5));
    log.append(1, EventBody::Promote(node(3)));
    let past = log.append(1, EventBody::Promote(node(4)));
    let remove_r = log.event(1, &[past], EventBody::Remove(node(2)));
    let grant = log.event(2, &[early], EventBody::Promote(node(4)));
    let remove_c = log.event(3, &[past], EventBody::Remove(node(4)));
    let remove_b = log.event(4, &[past], EventBody::Remove(node(3)));
    let result = log.check(
        &[
            (grant, Rejection::Attacked(log.id(remove_r))),
            (remove_b, Rejection::Attacked(log.id(remove_c))),
        ],
        &[1, 3, 5],
        &[1, 3],
    );
    assert!(
        result
            .reports
            .contains(&mutual_report(&log, remove_c, remove_b))
    );
}

#[test]
fn author_cap_counts_own_ancestors() {
    let mut log = Log::new();
    for _ in 0..127 {
        log.append(1, add(2));
        log.append(1, EventBody::Remove(node(2)));
    }
    let past = log.0.len() - 2;
    log.event(1, &[past], add(3)); // Concurrent with event 255; each event sees only 254.
    let over = log.event(1, &[past + 1], add(4));
    let result = log.resolve();
    assert_eq!(result.accepted.len(), 256);
    assert_eq!(
        result.rejected,
        BTreeMap::from([(log.id(over), Rejection::AuthorCap)])
    );
    assert!(result.reports.contains(&Report::LogFull {
        event: log.id(over)
    }));
}

#[test]
fn reserve_and_event_cap_use_ancestry() {
    let mut log = Log::new();
    for actor in 2..=5 {
        log.admin(actor);
    }
    for actor in 8..=11 {
        log.append(1, add(actor));
    }
    while log.0.len() < RESTRICTION_RESERVE_START - 1 {
        let a = (log.0.len() / 2 % 5 + 1) as u8;
        log.append(a, add(7));
        log.append(a, EventBody::Remove(node(7)));
    }
    let base = log.append(5, add(7));
    assert_eq!(base + 1, RESTRICTION_RESERVE_START);
    let reserved = log.event(1, &[base], add(12));
    let mut leaves = Vec::new();
    for earlier in 0..27 {
        leaves.push(log.event(5, &[base, earlier], EventBody::Remove(node(7))));
    }
    let mut merged = Vec::new();
    for (i, parents) in leaves.chunks(7).enumerate() {
        merged.push(log.event(4, parents, EventBody::Remove(node(8 + i as u8))));
    }
    let last = log.event(1, &merged, EventBody::Leave);
    let over = log.event(2, &[last], EventBody::Leave);
    let result = log.resolve();
    assert_eq!(result.accepted.len(), MAX_EVENTS);
    assert_eq!(
        result.rejected,
        BTreeMap::from([
            (log.id(reserved), Rejection::ReservedCapacity),
            (log.id(over), Rejection::EventCap),
        ])
    );
}

#[test]
fn demotion_attacks_admin_actions_and_allows_leave() {
    let mut log = Log::new();
    let past = log.admin(2);
    let demote = log.event(1, &[past], EventBody::Demote(node(2)));
    let add = log.event(2, &[past], add(3));
    let leave = log.event(2, &[past], EventBody::Leave);
    let result = log.check(&[(add, Rejection::Attacked(log.id(demote)))], &[1], &[1]);
    assert!(result.accepted.contains(&log.id(leave)));
}

#[test]
fn canonical_classes_precede_event_ids() {
    let mut log = Log::new();
    log.admin(2);
    let past = log.append(1, add(3));
    let remove = log.event(1, &[past], EventBody::Remove(node(3)));
    let leave = log.event(2, &[past], EventBody::Leave);
    let add = log.event(1, &[past], add(4));
    let result = log.check(&[], &[1, 4], &[1]);
    assert_eq!(
        result.canonical_order[past + 1..],
        [log.id(add), log.id(leave), log.id(remove)]
    );
}

struct Prng(u64);

impl Prng {
    fn pick(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.pick(i + 1));
        }
    }
}

fn ancestors(events: &[Event], id: EventId) -> BTreeSet<EventId> {
    let by_id: BTreeMap<_, _> = events.iter().map(|e| (e.id(), e)).collect();
    let mut result = BTreeSet::new();
    let mut pending = by_id[&id].parents().to_vec();
    while let Some(id) = pending.pop() {
        if result.insert(id) {
            pending.extend(by_id[&id].parents());
        }
    }
    result
}

fn assert_arrival(group: GroupId, events: &[Event], expected: &Resolution) {
    let mut received = BTreeMap::new();
    let mut ready = Vec::new();
    let mut batch = Vec::new();
    for event in events {
        received.insert(event.id(), event);
        batch.push(event.clone());
        while let Some(id) = received.iter().find_map(|(&id, event)| {
            event
                .parents()
                .iter()
                .all(|parent| ready.iter().any(|e: &Event| e.id() == *parent))
                .then_some(id)
        }) {
            ready.push(received.remove(&id).unwrap().clone());
        }
        let incremental = resolve(group, &ready);
        let recomputed = resolve(group, &batch);
        assert_eq!(incremental.accepted, recomputed.accepted);
        assert_eq!(incremental.members, recomputed.members);
        assert_eq!(incremental.canonical_order, recomputed.canonical_order);
    }
    assert!(received.is_empty());
    assert_eq!(&resolve(group, &ready), expected);
}

#[test]
fn out_of_order_example_10() {
    let log = known_log();
    let expected = log.resolve();
    let mut rng = Prng(10);
    let mut order = log.0.clone();
    for round in 0..5 {
        if round == 0 {
            order.reverse();
            let gap = resolve(log.group(), &order[..1]);
            assert_eq!(
                gap.rejected[&order[0].id()],
                Rejection::MissingParents(order[0].parents().to_vec())
            );
            assert!(gap.reports.contains(&Report::LogGap {
                missing: order[0].parents().iter().copied().collect()
            }));
        } else {
            rng.shuffle(&mut order);
        }
        assert_arrival(log.group(), &order, &expected);
    }
}

/// One random log of sparse, diverging views (the generator of the convergence test below).
/// Returns the log and whether it holds a restriction.
fn random_log(rng: &mut Prng, round: u8) -> (Log, bool) {
    let ids: Vec<_> = (1..=8).map(node).collect();
    let mut log = Log(vec![create(round)]);
    log.admin(2);
    log.admin(3);
    // Every actor initially sees the same three administrators. Then their views diverge.
    let shared_prefix = log.0.len();
    let mut saw_restriction = false;
    for _ in 0..24 {
        let mut visible: BTreeSet<_> = log.0[..shared_prefix].iter().map(Event::id).collect();
        for _ in 0..rng.pick(4) {
            let tip = log.id(rng.pick(log.0.len()));
            visible.insert(tip);
            visible.extend(ancestors(&log.0, tip));
        }
        let view: Vec<_> = log
            .0
            .iter()
            .filter(|event| visible.contains(&event.id()))
            .cloned()
            .collect();
        let view_state = resolve(log.group(), &view);
        let actor = 1 + rng.pick(8);
        let author = ids[actor - 1];
        let target_actor = 1 + rng.pick(8);
        let target = ids[target_actor - 1];
        let mut actions = Vec::new();
        if view_state.members.contains_key(&author) {
            if !view_state.admins.contains(&author) || view_state.admins.len() > 1 {
                actions.push(EventBody::Leave);
            }
            if view_state.admins.contains(&author) {
                if let Some(member) = view_state.members.get(&target) {
                    if target != author {
                        actions.push(EventBody::Remove(target));
                    }
                    if member.role == Role::Member {
                        actions.push(EventBody::Promote(target));
                    } else if view_state.admins.len() > 1 {
                        actions.push(EventBody::Demote(target));
                    }
                } else {
                    actions.push(add(target_actor as u8));
                }
            }
        }
        if !actions.is_empty() {
            let action = actions.swap_remove(rng.pick(actions.len()));
            saw_restriction |= action.restricted_target().is_some();
            let event = sign(
                log.group(),
                actor as u8,
                &view_state.next_parents(&view),
                action,
            );
            if !log.0.iter().any(|seen| event.id() == seen.id()) {
                log.0.push(event);
            }
        }
    }
    (log, saw_restriction)
}

#[test]
fn random_sparse_views_converge_and_preserve_invariants() {
    let mut rng = Prng(20261204);
    for round in 0..60 {
        let (log, saw_restriction) = random_log(&mut rng, round);
        let result = log.resolve();
        assert!(!result.admins.is_empty());
        for q in log.0.iter().filter(|e| result.accepted.contains(&e.id())) {
            assert!(q.parents().iter().all(|id| result.accepted.contains(id)));
            let Some(target) = q.body().restricted_target() else {
                continue;
            };
            for x in log.0.iter().filter(|x| {
                x.id() != q.id() && x.author() == target && result.locally_ok.contains(&x.id())
            }) {
                if x.body().restricted_target() == Some(q.author())
                    || ancestors(&log.0, q.id()).contains(&x.id())
                    || ancestors(&log.0, x.id()).contains(&q.id())
                {
                    continue;
                }
                if matches!(q.body(), EventBody::Remove(_)) || x.body().admin_only() {
                    assert!(!result.accepted.contains(&x.id()));
                }
            }
        }
        if round == 0 {
            assert!(saw_restriction);
        }
        for _ in 0..3 {
            let mut reordered = log.0.clone();
            rng.shuffle(&mut reordered);
            assert_eq!(resolve(log.group(), &reordered), result);
            assert_arrival(log.group(), &reordered, &result);
        }
    }
}

#[test]
fn seniority_beats_id_order_on_random_duels() {
    let mut junior_id_first = false;
    for nonce in 0..32 {
        let mut log = Log(vec![create(nonce)]);
        let parent = log.admin(2);
        let senior = log.event(1, &[parent], EventBody::Remove(node(2)));
        let junior = log.event(2, &[parent], EventBody::Remove(node(1)));
        junior_id_first |= log.id(junior) < log.id(senior);
        let result = log.check(&[(junior, Rejection::Attacked(log.id(senior)))], &[1], &[1]);
        let mut reversed = log.0.clone();
        reversed.reverse();
        assert_eq!(resolve(log.group(), &reversed), result);
    }
    assert!(junior_id_first);
}

#[test]
fn a_senior_duel_keeps_its_past_despite_a_concurrent_attack() {
    let mut log = Log::new();
    let old = log.admin(2);
    let add = log.append(1, add(3));
    let senior = log.event(1, &[add], EventBody::Remove(node(2)));
    let junior = log.event(2, &[old], EventBody::Remove(node(1)));
    let result = log.check(
        &[(junior, Rejection::Attacked(log.id(senior)))],
        &[1, 3],
        &[1],
    );
    assert!(
        result
            .reports
            .contains(&mutual_report(&log, senior, junior))
    );
}

#[test]
fn equal_rank_self_demotions_keep_neither_attack() {
    let mut log = Log::new();
    let past = log.admin(2);
    let first = log.event(2, &[past], EventBody::Demote(node(2)));
    let second = log.event(2, &[0, past], EventBody::Demote(node(2)));
    let result = log.check(&[], &[1, 2], &[1]);
    assert!(result.reports.iter().any(|report| matches!(
        report,
        Report::Conflict(Conflict::AuthorFork { events, .. })
            if events.contains(&log.id(first)) && events.contains(&log.id(second))
    )));
    let mut events = vec![log.id(first), log.id(second)];
    events.sort_unstable();
    assert!(
        result
            .reports
            .contains(&Report::Conflict(Conflict::MutualRemoval {
                members: [node(2), node(2)],
                events,
                senior: Vec::new(),
            }))
    );
}

#[test]
fn honest_parents_are_the_eight_smallest_accepted_tips() {
    let mut log = Log::new();
    for actor in 2..=12 {
        log.event(1, &[0], add(actor));
    }
    let result = log.resolve();
    let mut tips: Vec<_> = log.0[1..].iter().map(Event::id).collect();
    tips.sort_unstable();
    assert_eq!(result.next_parents(&log.0), tips[..MAX_PARENTS]);
}

#[test]
fn round_two_restores_a_juniors_attack_when_the_seniors_parent_is_rejected() {
    let mut log = Log::new();
    log.admin(2);
    log.admin(3);
    let past = log.admin(4);
    let x = log.event(1, &[past], add(5));
    let y = log.event(4, &[past], add(6));
    let senior = log.event(1, &[x, y], EventBody::Remove(node(2)));
    let junior = log.event(2, &[past], EventBody::Remove(node(1)));
    let other = log.event(3, &[past], EventBody::Remove(node(4)));
    let result = log.resolve();
    assert_eq!(
        result.rejected[&log.id(x)],
        Rejection::Attacked(log.id(junior))
    );
    assert_eq!(
        result.rejected[&log.id(y)],
        Rejection::Attacked(log.id(other))
    );
    assert!(result.rejected.contains_key(&log.id(senior)));
    assert!(result.accepted.contains(&log.id(junior)));
}

#[test]
fn round_two_preserves_a_past_event_seen_by_an_accepted_non_self_restriction() {
    for remove in [false, true] {
        let mut log = Log::new();
        log.admin(2);
        let past = log.admin(3);
        let x = log.event(1, &[past], add(4));
        let senior = log.event(1, &[x], EventBody::Remove(node(2)));
        let junior = log.event(2, &[past], EventBody::Remove(node(1)));
        let restriction = if remove {
            EventBody::Remove(node(1))
        } else {
            EventBody::Demote(node(1))
        };
        let other = log.event(3, &[x], restriction);
        log.check(
            &[(senior, Rejection::Attacked(log.id(other)))],
            &[2, 3, 4],
            &[2, 3],
        );
        assert!(log.resolve().accepted.contains(&log.id(junior)));
    }
}

#[test]
fn an_ancestry_cycle_is_rejected_in_any_input_order() {
    let mut log = Log::new();
    log.admin(2);
    let past = log.append(1, add(3));
    let leave = log.event(3, &[past], EventBody::Leave);
    let remove = log.event(2, &[past], EventBody::Remove(node(3)));
    let demote = log.event(1, &[leave], EventBody::Demote(node(2)));
    let expected = log.check(
        &[
            (leave, Rejection::Cycle),
            (remove, Rejection::Cycle),
            (demote, Rejection::Cycle),
        ],
        &[1, 2, 3],
        &[1, 2],
    );
    let mut events = log.0.clone();
    let mut rng = Prng(19);
    for _ in 0..32 {
        rng.shuffle(&mut events);
        assert_eq!(resolve(log.group(), &events), expected);
    }
}

#[test]
fn a_bad_signature_cannot_claim_a_batch_id_before_a_good_copy() {
    let root = create(1);
    let good = sign(root.id(), 1, &[root.id()], add(2));
    let child = sign(root.id(), 1, &[good.id()], add(3));
    let mut wire = good.wire().to_vec();
    *wire.last_mut().unwrap() ^= 1;
    let bogus = Event::decode(&wire).unwrap();
    assert_eq!(good.id(), bogus.id());
    let group = root.id();
    let expected = resolve(group, &[root.clone(), good.clone(), child.clone()]);
    assert_eq!(
        resolve(
            group,
            &[bogus.clone(), child.clone(), good.clone(), root.clone()]
        ),
        expected
    );
    assert_eq!(resolve(group, &[root, good, child, bogus]), expected);
}

fn mutual_report(log: &Log, senior: usize, junior: usize) -> Report {
    let mut members = [log.0[senior].author(), log.0[junior].author()];
    members.sort_unstable();
    let mut events = vec![log.id(senior), log.id(junior)];
    events.sort_unstable();
    Report::Conflict(Conflict::MutualRemoval {
        members,
        events,
        senior: vec![log.id(senior)],
    })
}

#[test]
fn malformed_checks_prioritize_framing() {
    let root = create(1);
    assert_eq!(Event::decode(&[0; 130]), Err(EventError::TooShort));
    let mut create = root.wire().to_vec();
    create[2] = 1; // Wrong group ID loses to the parent-count check.
    create[66] = 1;
    assert_eq!(Event::decode(&create), Err(EventError::CreateWithParents));
    let mut create = root.wire().to_vec();
    create[68] = 0; // Bad name loses to channel framing or trailing bytes.
    create[78] = 0;
    assert_eq!(Event::decode(&create), Err(EventError::ChannelLength));
    create[78] = 13;
    create.push(0);
    assert_eq!(Event::decode(&create), Err(EventError::TrailingBytes));
    let add = sign(root.id(), 1, &[root.id()], add(2));
    let mut wire = add.wire().to_vec();
    wire[99..131].fill(0); // Invalid identity loses to label length.
    wire[99 + 96] = 33;
    assert_eq!(Event::decode(&wire), Err(EventError::LabelLength));
}

#[test]
fn rejected_parent_has_priority_over_an_accepted_attacker() {
    let mut log = Log::new();
    log.admin(2);
    log.admin(3);
    let base = log.admin(4);
    let parent = log.event(3, &[base], add(5));
    let child = log.event(2, &[parent], add(6));
    let other_past = log.event(4, &[base], add(7));
    let attack_parent = log.event(1, &[other_past], EventBody::Remove(node(3)));
    let attack_child = log.event(1, &[base], EventBody::Remove(node(2)));
    let result = log.resolve();
    assert!(result.accepted.contains(&log.id(attack_child)));
    assert_eq!(
        result.rejected[&log.id(parent)],
        Rejection::Attacked(log.id(attack_parent))
    );
    assert_eq!(
        result.rejected[&log.id(child)],
        Rejection::ParentRejected(log.id(parent))
    );
}

#[test]
fn conflicts_group_all_concurrent_events_by_author_and_pair() {
    let mut log = Log::new();
    let base = log.admin(2);
    let a = log.event(1, &[base], EventBody::Remove(node(2)));
    let b = log.event(1, &[0, base], EventBody::Demote(node(2)));
    let c = log.event(2, &[base], EventBody::Remove(node(1)));
    let d = log.event(2, &[0, base], EventBody::Demote(node(1)));
    let result = log.resolve();
    let sorted = |events: &[usize]| {
        let mut ids: Vec<_> = events.iter().map(|&event| log.id(event)).collect();
        ids.sort_unstable();
        ids
    };
    let mut members = [node(1), node(2)];
    members.sort_unstable();
    let conflicts: Vec<_> = result
        .reports
        .iter()
        .filter_map(|report| match report {
            Report::Conflict(conflict) => Some(conflict.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(conflicts.len(), 3);
    assert!(conflicts.contains(&Conflict::AuthorFork {
        member: node(1),
        events: sorted(&[a, b])
    }));
    assert!(conflicts.contains(&Conflict::AuthorFork {
        member: node(2),
        events: sorted(&[c, d])
    }));
    assert!(conflicts.contains(&Conflict::MutualRemoval {
        members,
        events: sorted(&[a, b, c, d]),
        senior: sorted(&[a, b]),
    }));
}

#[test]
#[ignore = "release-mode benchmark for adversarial event sets"]
fn resolver_worst_case_timings() {
    use std::time::Instant;

    fn concurrent_duels(size: usize) -> Log {
        let mut log = Log::new();
        log.admin(2);
        for member in 3..=17 {
            log.append(1, add(member));
        }
        let tip = log.0.len() - 1;
        let mut patterns = (0u32..1 << 15).filter(|mask| mask.count_ones() < 8);
        while log.0.len() < size {
            let mask = patterns.next().unwrap();
            let mut parents = vec![tip];
            parents.extend((0..15).filter(|i| mask & (1 << i) != 0));
            for actor in [1, 2] {
                log.event(actor, &parents, EventBody::Remove(node(3 - actor)));
                if log.0.len() == size {
                    break;
                }
            }
        }
        log
    }

    fn deep_eight_parents(size: usize) -> Log {
        fn append(log: &mut Log, actor: u8, body: EventBody) -> usize {
            let parents: Vec<_> = (log.0.len().saturating_sub(8)..log.0.len()).collect();
            log.event(actor, &parents, body)
        }

        let mut log = Log::new();
        for member in 2..=5 {
            append(&mut log, 1, add(member));
            append(&mut log, 1, EventBody::Promote(node(member)));
        }
        while log.0.len() < RESTRICTION_RESERVE_START - 1 {
            let actor = (log.0.len() / 2 % 5 + 1) as u8;
            append(&mut log, actor, add(7));
            append(&mut log, actor, EventBody::Remove(node(7)));
        }
        let tip = append(&mut log, 1, add(7));
        // All leaves have the entire deep spine in their past and seven redundant
        // parents. This keeps them locally valid even when the total exceeds the cap.
        let mut patterns = (0u32..1 << 16).filter(|mask| mask.count_ones() == 7);
        let target = node(7);
        while log.0.len() < size {
            let mask = patterns.next().unwrap();
            let mut parents = vec![tip];
            parents.extend((0..16).filter(|i| mask & (1 << i) != 0));
            log.event(1, &parents, EventBody::Remove(target));
        }
        log
    }

    fn concurrent_adds(size: usize) -> Log {
        let mut log = Log::new();
        let identity = identity(2).public_key();
        for i in 1..size {
            log.event(
                1,
                &[0],
                EventBody::Add {
                    identity,
                    replaces: None,
                    label: format!("m{i}"),
                },
            );
        }
        log
    }

    for size in [1024, 4096] {
        for (label, build) in [
            ("concurrent_duels", concurrent_duels as fn(usize) -> Log),
            ("deep_eight_parents", deep_eight_parents),
            ("concurrent_adds", concurrent_adds),
        ] {
            let log = build(size);
            let timings: Vec<_> = (0..3)
                .map(|_| {
                    let start = Instant::now();
                    let result = log.resolve();
                    let elapsed = start.elapsed();
                    assert_eq!(result.locally_ok.len(), size);
                    let forks = result
                        .reports
                        .iter()
                        .filter(|r| matches!(r, Report::Conflict(Conflict::AuthorFork { .. })))
                        .count();
                    assert_eq!(forks, if label == "concurrent_duels" { 2 } else { 1 });
                    elapsed.as_secs_f64()
                })
                .collect();
            println!("{label} {size} {timings:?}");
        }
    }
}

/// What an honest message's cited set resolves to if some held events are left out of it
/// (E-7 step 2 review, fix 1): the members, admins and accepted events must be unchanged.
fn same_state(group: GroupId, full: &Resolution, kept: &[Event]) -> bool {
    let part = resolve(group, kept);
    part.members == full.members && part.admins == full.admins && part.accepted == full.accepted
}

/// Every held event that is locally valid: only the ones that are not (unverified, unknown
/// author, over a cap, waiting on a missing parent) are left out.
fn locally_ok_events(group: GroupId, events: &[Event]) -> (Resolution, Vec<Event>) {
    let full = resolve(group, events);
    let kept = events
        .iter()
        .filter(|event| full.locally_ok.contains(&event.id()))
        .cloned()
        .collect();
    (full, kept)
}

/// The accepted events only: the closure of the accepted tips, which is what citing "only the
/// accepted childless events" would give a receiver.
fn accepted_events(group: GroupId, events: &[Event]) -> (Resolution, Vec<Event>) {
    let full = resolve(group, events);
    let kept = events
        .iter()
        .filter(|event| full.accepted.contains(&event.id()))
        .cloned()
        .collect();
    (full, kept)
}

/// Finding for the coordinator: citing only the accepted tips is NOT equivalent. A rejected
/// senior still shields an older event from its junior's attack (resolve.rs round two), so a
/// receiver that never sees the rejected senior accepts the attack and loses member 4.
#[test]
fn leaving_rejected_events_out_of_the_cited_set_can_change_the_membership() {
    for remove in [false, true] {
        let mut log = Log::new();
        log.admin(2);
        let past = log.admin(3);
        let x = log.event(1, &[past], add(4));
        let senior = log.event(1, &[x], EventBody::Remove(node(2)));
        let junior = log.event(2, &[past], EventBody::Remove(node(1)));
        let restriction = if remove {
            EventBody::Remove(node(1))
        } else {
            EventBody::Demote(node(1))
        };
        let other = log.event(3, &[x], restriction);
        let (full, accepted) = accepted_events(log.group(), &log.0);
        assert_eq!(
            full.rejected.keys().copied().collect::<Vec<_>>(),
            vec![log.id(senior)]
        );
        assert!(full.accepted.contains(&log.id(junior)) && full.accepted.contains(&log.id(other)));
        assert!(full.members.contains_key(&node(4)));
        let part = resolve(log.group(), &accepted);
        assert!(!same_state(log.group(), &full, &accepted));
        assert!(!part.members.contains_key(&node(4)));
        assert_eq!(
            part.rejected[&log.id(x)],
            Rejection::Attacked(log.id(junior))
        );
        // The locally valid events (here: all of them) give the same state.
        let (full, kept) = locally_ok_events(log.group(), &log.0);
        assert!(same_state(log.group(), &full, &kept));
    }
}

/// Leaving out only the events that are not locally valid never changes the state: those
/// events cannot be ancestors of a locally valid one and take part in no attack.
#[test]
fn leaving_out_events_that_are_not_locally_ok_never_changes_the_membership() {
    let mut rng = Prng(20261207);
    let mut with_rejected = 0;
    for round in 0..60 {
        let (log, _) = random_log(&mut rng, (round % 200) as u8);
        let (full, kept) = locally_ok_events(log.group(), &log.0);
        assert!(same_state(log.group(), &full, &kept), "round {round}");
        with_rejected += usize::from(!full.rejected.is_empty());
    }
    // The generator does produce rejected events, so the check above is not empty.
    assert!(with_rejected > 0);
}

/// Nine events by an outsider (never added: author unknown) are held but not locally valid.
#[test]
fn junk_leaves_that_are_not_locally_ok_do_not_change_the_membership() {
    let mut log = Log::new();
    log.admin(2);
    let tip = log.append(1, add(3));
    for outsider in 20..29u8 {
        log.event(outsider, &[tip], EventBody::Leave);
    }
    let (full, kept) = locally_ok_events(log.group(), &log.0);
    assert_eq!(full.rejected.len(), 9);
    assert!(
        full.rejected
            .values()
            .all(|why| *why == Rejection::UnknownAuthor)
    );
    assert_eq!(kept.len(), log.0.len() - 9);
    assert!(same_state(log.group(), &full, &kept));
}

// ---- E-7 step 2: which membership tips a group message cites (spec §13) ----

fn select(log: &Log) -> Result<TipSelection, TipsError> {
    History::new(&log.0).select_tips(log.group(), &mut Resolver::default)
}

/// The cited set resolves to the full held membership: members (with keys and admission
/// events) and admins.
fn assert_cited_view_is_the_full_one(log: &Log, selection: &TipSelection) {
    let full = log.resolve();
    let view = History::new(&log.0)
        .view_at(log.group(), &selection.tips, &mut Resolver::default())
        .unwrap();
    assert_eq!(view.members, full.members);
    assert_eq!(view.admins, full.admins);
}

/// The counterexample of `leaving_rejected_events_out_of_the_cited_set_can_change_the_membership`.
/// Returns the log and the index of the shielding (rejected) senior.
fn shielded_log(remove: bool) -> (Log, usize) {
    let mut log = Log::new();
    log.admin(2);
    let past = log.admin(3);
    let x = log.event(1, &[past], add(4));
    let senior = log.event(1, &[x], EventBody::Remove(node(2)));
    log.event(2, &[past], EventBody::Remove(node(1)));
    let restriction = if remove {
        EventBody::Remove(node(1))
    } else {
        EventBody::Demote(node(1))
    };
    log.event(3, &[x], restriction);
    (log, senior)
}

#[test]
fn a_send_cites_the_rejected_senior_that_shields_an_older_event() {
    for remove in [false, true] {
        let (log, senior) = shielded_log(remove);
        let full = log.resolve();
        assert_eq!(full.rejected.len(), 1);
        assert!(full.rejected.contains_key(&log.id(senior)));
        assert!(full.locally_ok.contains(&log.id(senior)));
        let selection = select(&log).unwrap();
        // The two accepted open branches (junior, other) and the shield the accepted set lacks.
        assert_eq!(selection.added, vec![log.id(senior)]);
        assert_eq!(selection.tips.len(), 3);
        assert!(selection.trials >= 2);
        assert_cited_view_is_the_full_one(&log, &selection);
        assert!(full.members.contains_key(&node(4)));
        // Without it the view differs (the finding this selection answers).
        let accepted_only = History::new(&log.0)
            .view_at(
                log.group(),
                &log.resolve()
                    .next_parents(&log.0)
                    .iter()
                    .map(|id| id[..8].try_into().unwrap())
                    .collect::<Vec<_>>(),
                &mut Resolver::default(),
            )
            .unwrap();
        assert!(!accepted_only.members.contains_key(&node(4)));
    }
}

#[test]
fn nine_junk_leaves_do_not_hide_the_shield_or_pay_for_it() {
    // The counterexample plus nine rejected leaves of the removed admin 1, signed after the
    // removal of 1 by citing the history before it (locally valid, rejected).
    let (mut log, senior) = shielded_log(true);
    let x = log
        .0
        .iter()
        .position(|e| matches!(e.body(), EventBody::Add { label, .. } if label == "M4"))
        .unwrap();
    for junk in 20..29u8 {
        log.event(1, &[x], add(junk));
    }
    let full = log.resolve();
    assert_eq!(full.rejected.len(), 10);
    assert!(full.rejected.keys().all(|id| full.locally_ok.contains(id)));
    assert!(History::new(&log.0).childless().len() > MAX_PARENTS);
    let selection = select(&log).unwrap();
    assert_eq!(selection.added, vec![log.id(senior)]);
    assert!(selection.trials <= MAX_TIP_TRIALS);
    assert_cited_view_is_the_full_one(&log, &selection);
}

#[test]
fn nine_rejected_leaves_of_a_removed_admin_do_not_block_a_send() {
    let mut log = Log::new();
    log.admin(2);
    let tip = log.admin(3);
    let removal = log.event(3, &[tip], EventBody::Remove(node(2)));
    // The removed admin signs nine more adds from the history before its removal.
    for member in 10..19u8 {
        log.event(2, &[tip], add(member));
    }
    let full = log.resolve();
    assert_eq!(full.rejected.len(), 9);
    for (id, why) in &full.rejected {
        assert!(
            full.locally_ok.contains(id),
            "locally valid in the old view"
        );
        assert_eq!(*why, Rejection::Attacked(log.id(removal)));
    }
    // The old rule counted every childless held event: ten.
    assert_eq!(History::new(&log.0).childless().len(), 10);
    let selection = select(&log).unwrap();
    assert_eq!(selection.ids, vec![log.id(removal)]);
    assert_eq!(selection.trials, 1);
    assert!(selection.added.is_empty());
    assert_cited_view_is_the_full_one(&log, &selection);
}

#[test]
fn nine_leaves_that_are_not_locally_valid_do_not_block_a_send() {
    let mut log = Log::new();
    log.admin(2);
    let tip = log.admin(3);
    let removal = log.event(3, &[tip], EventBody::Remove(node(2)));
    // After its removal the admin signs nine events that cite the removal: not a member in its
    // own past, so not locally valid. Nine outsiders add nine more.
    for member in 10..19u8 {
        log.event(2, &[removal], add(member));
    }
    for outsider in 30..39u8 {
        log.event(outsider, &[tip], EventBody::Leave);
    }
    let full = log.resolve();
    assert_eq!(full.rejected.len(), 18);
    assert!(full.rejected.keys().all(|id| !full.locally_ok.contains(id)));
    let selection = select(&log).unwrap();
    assert_eq!(selection.ids, vec![log.id(removal)]);
    assert_eq!(
        selection.trials, 0,
        "no locally valid event is rejected: nothing to try"
    );
    assert_cited_view_is_the_full_one(&log, &selection);
}

#[test]
fn more_than_eight_accepted_branches_still_defer() {
    let mut log = Log::new();
    for member in 2..10u8 {
        log.event(1, &[0], add(member));
    }
    assert_eq!(select(&log).unwrap().tips.len(), 8);
    log.event(1, &[0], add(10));
    assert_eq!(select(&log).unwrap_err(), TipsError::TooManyBranches(9));
    // Rejected leaves do not count toward it.
    let mut log = Log::new();
    log.admin(2);
    let tip = log.admin(3);
    log.event(3, &[tip], EventBody::Remove(node(2)));
    for member in 10..30u8 {
        log.event(2, &[tip], add(member));
    }
    assert_eq!(select(&log).unwrap().tips.len(), 1);
}

/// Task (d). A rogue admin 1 forks `n` branches (each adds a member), two honest admins remove
/// it at once (2 without having seen the forks, 3 having seen them), and 1 then releases `n`
/// late "1 removes 2" events from the forks. Each is locally valid and rejected, and each shields
/// its fork from 2's removal (round two), so each is needed by itself. An honest admin's next
/// change cites the accepted tips only, so it can never join them.
fn rogue_admin(forks: usize, later_change: bool) -> Log {
    let mut log = Log::new();
    log.admin(2);
    let past = log.admin(3);
    let xs: Vec<usize> = (0..forks)
        .map(|i| log.event(1, &[past], add(10 + i as u8)))
        .collect();
    let junior = log.event(2, &[past], EventBody::Remove(node(1)));
    let other = log.event(3, &xs, EventBody::Remove(node(1)));
    for &x in &xs {
        log.event(1, &[x], EventBody::Remove(node(2)));
    }
    if later_change {
        // An honest admin adds a member after both removals: the one accepted tip.
        log.event(3, &[junior, other], add(60));
    }
    log
}

/// Omit one hidden event (and everything below it) from the full set: does the membership change?
fn omission_changes_the_membership(log: &Log, omitted: EventId) -> bool {
    let full = log.resolve();
    let mut below = BTreeSet::from([omitted]);
    loop {
        let before = below.len();
        for event in &log.0 {
            if event.parents().iter().any(|parent| below.contains(parent)) {
                below.insert(event.id());
            }
        }
        if below.len() == before {
            break;
        }
    }
    let kept: Vec<Event> = log
        .0
        .iter()
        .filter(|event| !below.contains(&event.id()))
        .cloned()
        .collect();
    let part = resolve(log.group(), &kept);
    part.members != full.members || part.admins != full.admins
}

#[test]
fn a_rogue_admin_can_make_more_than_eight_leaves_each_needed() {
    for forks in [1usize, 6, 7, 8] {
        let log = rogue_admin(forks, true);
        let full = log.resolve();
        let hidden: Vec<EventId> = full
            .locally_ok
            .difference(&full.accepted)
            .copied()
            .collect();
        assert_eq!(hidden.len(), forks);
        assert!(hidden.iter().all(|id| full.rejected.contains_key(id)));
        // Each hidden leaf, left out alone, changes the membership: no cited set can omit one
        // unless it also omits the honest change that follows.
        for id in &hidden {
            assert!(omission_changes_the_membership(&log, *id), "{forks} forks");
        }
        // The one accepted tip is the honest change; the shields are one more tip each.
        let result = select(&log);
        if forks < MAX_PARENTS {
            let selection = result.unwrap_or_else(|error| panic!("{forks} forks: {error:?}"));
            assert_eq!(selection.tips.len(), forks + 1);
            assert_cited_view_is_the_full_one(&log, &selection);
        } else {
            assert_eq!(
                result.unwrap_err(),
                TipsError::NoEquivalentTips,
                "{forks} forks"
            );
        }
        // An honest change cites accepted events only, so it never joins a hidden one.
        let honest = full.next_parents(&log.0);
        assert!(honest.iter().all(|id| full.accepted.contains(id)));
    }
}

/// A set that drops accepted open branches can need fewer tips: here 3's removal alone resolves
/// like everything held. The selection does not search there (it keeps every accepted open
/// branch, like an honest membership change), and the next honest change makes the question
/// moot, because it cites both removals.
#[test]
fn citing_only_the_last_removal_is_equivalent_before_a_later_change() {
    let log = rogue_admin(3, false);
    let full = log.resolve();
    let other = log.id(log
        .0
        .iter()
        .position(|e| e.author() == node(3) && matches!(e.body(), EventBody::Remove(_)))
        .unwrap());
    let alone = resolve(
        log.group(),
        &log.0
            .iter()
            .filter(|e| {
                e.id() == other
                    || full.accepted.contains(&e.id()) && ancestors(&log.0, other).contains(&e.id())
            })
            .cloned()
            .collect::<Vec<_>>(),
    );
    assert_eq!(alone.members, full.members);
    assert_eq!(alone.admins, full.admins);
}

/// Whatever the selection returns it has checked: on random logs (many with rejected events)
/// a cited set always resolves to the full membership, or the send defers.
#[test]
fn a_selected_set_always_resolves_to_the_full_membership() {
    let mut rng = Prng(20261208);
    let (mut sent, mut needed_more, mut hidden_logs) = (0, 0, 0);
    for round in 0..120 {
        let (log, _) = random_log(&mut rng, (round % 200) as u8);
        let full = log.resolve();
        hidden_logs += usize::from(full.locally_ok.len() > full.accepted.len());
        match select(&log) {
            Ok(selection) => {
                assert_cited_view_is_the_full_one(&log, &selection);
                assert!(selection.tips.len() <= MAX_PARENTS);
                sent += 1;
                needed_more += usize::from(!selection.added.is_empty());
            }
            Err(error) => assert!(
                matches!(
                    error,
                    TipsError::TooManyBranches(_) | TipsError::NoEquivalentTips
                ),
                "{error:?}"
            ),
        }
    }
    assert!(
        sent > 60 && hidden_logs > 0,
        "{sent} sends, {hidden_logs} logs with hidden events"
    );
    println!(
        "random logs: {sent} sends, {hidden_logs} with hidden events, {needed_more} needed hidden tips"
    );
}

/// What a send costs with 4096 held events (release-mode benchmark: `cargo test --release -- --ignored --nocapture`).
#[test]
#[ignore = "benchmark for the tip selection with 4096 held events"]
fn tip_selection_cost_with_4096_held_events() {
    use std::time::Instant;
    // 1. The shield is needed and 4090 rejected leaves of the removed admin hang below the same event.
    let (mut log, senior) = shielded_log(true);
    let x = log
        .0
        .iter()
        .position(|e| matches!(e.body(), EventBody::Add { label, .. } if label == "M4"))
        .unwrap();
    let identity_of = identity(60).public_key();
    let mut i = 0;
    while log.0.len() < 4096 {
        log.event(
            1,
            &[x],
            EventBody::Add {
                identity: identity_of,
                replaces: None,
                label: format!("junk{i}"),
            },
        );
        i += 1;
    }
    let start = Instant::now();
    let full = log.resolve();
    let resolve_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let selection = select(&log);
    let select_ms = start.elapsed().as_secs_f64() * 1000.0;
    let selection = selection.unwrap();
    assert_eq!(selection.added, vec![log.id(senior)]);
    println!(
        "shield + {} junk leaves: held {}, rejected {}, one full resolve {resolve_ms:.1} ms, selection {select_ms:.1} ms ({} trials, {} tips)",
        i,
        log.0.len(),
        full.rejected.len(),
        selection.trials,
        selection.tips.len()
    );
    // 2. Nothing needs adding: the accepted tips are equivalent (one trial of a small closure).
    let mut log = Log::new();
    log.admin(2);
    let tip = log.admin(3);
    log.event(3, &[tip], EventBody::Remove(node(2)));
    let mut i = 0;
    while log.0.len() < 4096 {
        log.event(
            2,
            &[tip],
            EventBody::Add {
                identity: identity_of,
                replaces: None,
                label: format!("junk{i}"),
            },
        );
        i += 1;
    }
    let start = Instant::now();
    let selection = select(&log).unwrap();
    println!(
        "4096 held, {} rejected leaves, nothing to add: {:.1} ms ({} trials)",
        i,
        start.elapsed().as_secs_f64() * 1000.0,
        selection.trials
    );
    // 4. The search cannot succeed (nine shields are needed): every trial is spent.
    let mut log = rogue_admin(8, true);
    let x0 = log
        .0
        .iter()
        .position(|e| matches!(e.body(), EventBody::Add { label, .. } if label == "M10"))
        .unwrap();
    let mut i = 0;
    while log.0.len() < 4096 {
        log.event(
            1,
            &[x0],
            EventBody::Add {
                identity: identity_of,
                replaces: None,
                label: format!("junk{i}"),
            },
        );
        i += 1;
    }
    let start = Instant::now();
    let result = select(&log);
    println!(
        "8 needed shields + {} junk leaves, {} held: {:?} after {:.1} ms",
        i,
        log.0.len(),
        result.as_ref().map(|_| ()).map_err(Clone::clone),
        start.elapsed().as_secs_f64() * 1000.0
    );
    // 3. Fully accepted history: no trial at all, one full resolution.
    let mut log = Log::new();
    log.admin(2);
    while log.0.len() < 4096 {
        let last = log.0.len() - 1;
        if log.0.len().is_multiple_of(2) {
            log.event(1, &[last], add(7));
        } else {
            log.event(1, &[last], EventBody::Remove(node(7)));
        }
        if log.0.len() >= 900 {
            break;
        }
    }
    let start = Instant::now();
    let selection = select(&log).unwrap();
    println!(
        "{} held, all accepted: {:.1} ms ({} trials)",
        log.0.len(),
        start.elapsed().as_secs_f64() * 1000.0,
        selection.trials
    );
}
