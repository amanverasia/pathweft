use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::{NodeId, PublicKey};

use super::bitset::BitSet;

use super::{
    Event, EventBody, EventId, GroupId, MAX_AUTHOR_EVENTS, MAX_EVENTS, MAX_MEMBERS, MAX_PARENTS,
    RESTRICTION_RESERVE_START,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Member,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub identity: PublicKey,
    pub role: Role,
    pub label: String,
    pub introduced_by: NodeId,
    pub event: EventId,
    pub replaces: Option<NodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    WrongGroup,
    MissingParents(Vec<EventId>),
    ParentNotLocallyOk(EventId),
    UnknownAuthor,
    BadSignature,
    EventCap,
    AuthorCap,
    ReservedCapacity,
    AuthorNotMember,
    AuthorNotAdmin,
    AlreadyMember,
    MemberCap,
    ReplacesCurrentMember,
    ReplacesNeverMember,
    TargetNotMember,
    RemoveSelf,
    TargetAlreadyAdmin,
    TargetNotAdmin,
    LastAdmin,
    ParentRejected(EventId),
    Attacked(EventId),
    Cycle,
}

impl Rejection {
    pub fn is_log_full(&self) -> bool {
        matches!(
            self,
            Self::EventCap | Self::AuthorCap | Self::ReservedCapacity
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalReason {
    Removed,
    Left,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    AuthorFork {
        member: NodeId,
        events: Vec<EventId>,
    },
    MutualRemoval {
        members: [NodeId; 2],
        events: Vec<EventId>,
        senior: Vec<EventId>,
    },
    Cycle {
        events: Vec<EventId>,
    },
    LastAdminKept {
        event: EventId,
    },
    MemberCap {
        event: EventId,
    },
}

/// Deterministic facts about this resolution. The caller scopes reports to the group's ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    MemberAdded {
        member: NodeId,
        introduced_by: NodeId,
        event: EventId,
    },
    MemberRemoved {
        member: NodeId,
        by: NodeId,
        reason: RemovalReason,
    },
    RoleChanged {
        member: NodeId,
        from: Role,
        to: Role,
        by: NodeId,
    },
    KeyChangedPending {
        old: NodeId,
        new: NodeId,
        by: NodeId,
    },
    Conflict(Conflict),
    RejectedEvent {
        event: EventId,
        reason: Rejection,
    },
    LogFull {
        event: EventId,
    },
    /// Missing from this input set. Only catch-up can determine whether the gap is permanent.
    LogGap {
        missing: BTreeSet<EventId>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolution {
    pub locally_ok: BTreeSet<EventId>,
    pub accepted: BTreeSet<EventId>,
    pub rejected: BTreeMap<EventId, Rejection>,
    pub canonical_order: Vec<EventId>,
    pub members: BTreeMap<NodeId, Member>,
    pub admins: BTreeSet<NodeId>,
    pub reports: Vec<Report>,
    /// Membership reports paired with the accepted event that effects the change.
    pub membership_effects: Vec<(EventId, Report)>,
}

impl Resolution {
    /// Parents for an honest next event, in the signed wire order.
    pub fn next_parents<'a>(&self, events: impl IntoIterator<Item = &'a Event>) -> Vec<EventId> {
        let mut tips = self.accepted.clone();
        for event in events
            .into_iter()
            .filter(|e| self.accepted.contains(&e.id()))
        {
            for parent in event.parents() {
                tips.remove(parent);
            }
        }
        tips.into_iter().take(MAX_PARENTS).collect()
    }
}

#[derive(Default)]
struct Replay {
    members: BTreeMap<NodeId, Member>,
    admins: BTreeSet<NodeId>,
    former_or_current: BTreeSet<NodeId>,
}

impl Replay {
    fn apply(&mut self, event: &Event, mut report: impl FnMut(Report)) {
        let by = event.author();
        let id = event.id();
        match event.body() {
            EventBody::Create {
                creator_identity, ..
            } => {
                self.members.clear();
                self.admins.clear();
                self.members.insert(
                    by,
                    Member {
                        identity: *creator_identity,
                        role: Role::Admin,
                        label: String::new(),
                        introduced_by: by,
                        event: id,
                        replaces: None,
                    },
                );
                self.admins.insert(by);
                self.former_or_current.insert(by);
            }
            EventBody::Add {
                identity,
                replaces,
                label,
            } => {
                let member = event.added_member().expect("add has a member ID");
                // Section 4.3 attaches the same report to both add no-op cases.
                if self.members.contains_key(&member) || self.members.len() >= MAX_MEMBERS {
                    report(Report::Conflict(Conflict::MemberCap { event: id }));
                    return;
                }
                self.members.insert(
                    member,
                    Member {
                        identity: *identity,
                        role: Role::Member,
                        label: label.clone(),
                        introduced_by: by,
                        event: id,
                        replaces: *replaces,
                    },
                );
                self.former_or_current.insert(member);
                report(Report::MemberAdded {
                    member,
                    introduced_by: by,
                    event: id,
                });
                if let Some(old) = replaces {
                    report(Report::KeyChangedPending {
                        old: *old,
                        new: member,
                        by,
                    });
                }
            }
            EventBody::Remove(_) | EventBody::Demote(_) | EventBody::Leave => {
                let member = event.body().restricted_target().unwrap_or(by);
                // Section 4.3 applies the first concurrent leave and keeps the second
                // administrator. The sentence about ordering in example 9 says the reverse.
                if self.admins.contains(&member) && self.admins.len() == 1 {
                    report(Report::Conflict(Conflict::LastAdminKept { event: id }));
                    return;
                }
                self.admins.remove(&member);
                if matches!(event.body(), EventBody::Demote(_)) {
                    self.change_role(member, Role::Member, by, report);
                } else if self.members.remove(&member).is_some() {
                    let reason = if matches!(event.body(), EventBody::Leave) {
                        RemovalReason::Left
                    } else {
                        RemovalReason::Removed
                    };
                    report(Report::MemberRemoved { member, by, reason });
                }
            }
            EventBody::Promote(member) => self.change_role(*member, Role::Admin, by, report),
        }
    }

    fn change_role(
        &mut self,
        member: NodeId,
        to: Role,
        by: NodeId,
        mut report: impl FnMut(Report),
    ) {
        if let Some(entry) = self.members.get_mut(&member)
            && entry.role != to
        {
            let from = std::mem::replace(&mut entry.role, to);
            if to == Role::Admin {
                self.admins.insert(member);
            }
            report(Report::RoleChanged {
                member,
                from,
                to,
                by,
            });
        }
    }

    fn check_authority(&self, event: &Event) -> Result<(), Rejection> {
        let author = event.author();
        if !self.members.contains_key(&author) {
            return Err(Rejection::AuthorNotMember);
        }
        let author_admin = self.admins.contains(&author);
        if event.body().admin_only() && !author_admin {
            return Err(Rejection::AuthorNotAdmin);
        }
        match event.body() {
            EventBody::Add { replaces, .. } => {
                let member = event.added_member().expect("add has a member ID");
                if self.members.contains_key(&member) {
                    return Err(Rejection::AlreadyMember);
                }
                if self.members.len() >= MAX_MEMBERS {
                    return Err(Rejection::MemberCap);
                }
                if let Some(old) = replaces {
                    if self.members.contains_key(old) {
                        return Err(Rejection::ReplacesCurrentMember);
                    }
                    if !self.former_or_current.contains(old) {
                        return Err(Rejection::ReplacesNeverMember);
                    }
                }
            }
            EventBody::Remove(target) => {
                if *target == author {
                    return Err(Rejection::RemoveSelf);
                }
                if !self.members.contains_key(target) {
                    return Err(Rejection::TargetNotMember);
                }
                if self.admins.contains(target) && self.admins.len() == 1 {
                    return Err(Rejection::LastAdmin);
                }
            }
            EventBody::Promote(target) => {
                if !self.members.contains_key(target) {
                    return Err(Rejection::TargetNotMember);
                }
                if self.admins.contains(target) {
                    return Err(Rejection::TargetAlreadyAdmin);
                }
            }
            EventBody::Demote(target) => {
                if !self.admins.contains(target) {
                    return Err(Rejection::TargetNotAdmin);
                }
                if self.admins.len() == 1 {
                    return Err(Rejection::LastAdmin);
                }
            }
            EventBody::Leave if author_admin && self.admins.len() == 1 => {
                return Err(Rejection::LastAdmin);
            }
            EventBody::Create { .. } | EventBody::Leave => {}
        }
        Ok(())
    }
}

type Rank = (usize, EventId);

struct Local<'a> {
    added_member: Option<NodeId>,
    event: &'a Event,
    parents: Vec<usize>,
    ancestors: BitSet,
    ancestor_count: usize,
    rank: Option<Rank>,
}

/// Resolve one group from any permutation of its decoded events, including duplicates.
/// Caps are evaluated against each event's own ancestry. The caller owns storage and intake limits.
pub fn resolve(group: GroupId, events: &[Event]) -> Resolution {
    resolve_using(group, events, &mut |event, key| event.verify(key))
}

/// Preview one unsigned add authenticated by a separate invitation offer. The result is
/// for invitation consent only. Normal membership resolution always checks event signatures.
pub fn preview_invitation_add(
    group: GroupId,
    ancestry: &[Event],
    message: &[u8],
    add: EventId,
    inviter: PublicKey,
    recipient: PublicKey,
) -> Result<(Resolution, Vec<EventId>), super::EventError> {
    let proposed = Event::decode_proposed_add(message)?;
    if proposed.id() != add
        || proposed.group_id() != group
        || proposed.author() != inviter.node_id()
        || !matches!(proposed.body(), EventBody::Add { identity, replaces: None, .. } if *identity == recipient)
    {
        return Err(super::EventError::Identity);
    }
    let resolution = resolve_using(
        group,
        ancestry.iter().chain(std::iter::once(&proposed)),
        &mut |event, key| {
            if std::ptr::eq(event, &proposed) {
                *key == inviter
            } else {
                event.verify(key)
            }
        },
    );
    Ok((resolution, proposed.parents().to_vec()))
}

/// Reuses successful signature checks across resolutions of the same evolving log.
/// The signed message ID, exact signature and verification key must all match.
#[derive(Default)]
pub struct Resolver {
    verified: HashMap<EventId, ([u8; 64], Option<PublicKey>)>,
}

impl Resolver {
    /// Restore a successful signature check from trusted private state. The checked
    /// copy includes the author (which binds the public key), message ID and signature.
    pub fn seed_checked(&mut self, event: &Event) {
        self.verified.insert(event.id(), (*event.signature(), None));
    }

    pub fn signature_checked(&self, event: &Event) -> bool {
        self.verified
            .get(&event.id())
            .is_some_and(|(signature, _)| signature == event.signature())
    }

    pub fn resolve<'a>(
        &mut self,
        group: GroupId,
        events: impl IntoIterator<Item = &'a Event>,
    ) -> Resolution {
        let mut verified = HashMap::new();
        let result = resolve_using(group, events, &mut |event, key| {
            let signature = *event.signature();
            let id = event.id();
            if self.verified.get(&id).is_some_and(|(cached, checked_key)| {
                *cached == signature && checked_key.is_none_or(|checked| checked == *key)
            }) || event.verify(key)
            {
                verified.insert(id, (signature, Some(*key)));
                true
            } else {
                false
            }
        });
        self.verified = verified;
        result
    }
}

fn resolve_using<'a>(
    group: GroupId,
    events: impl IntoIterator<Item = &'a Event>,
    verify: &mut impl FnMut(&Event, &PublicKey) -> bool,
) -> Resolution {
    let mut result = Resolution::default();
    let locally_ok = validate(group, events, &mut result.rejected, verify);
    result.locally_ok = locally_ok.iter().map(|entry| entry.event.id()).collect();

    let (states, cycle) = evaluate(&locally_ok, &mut result.reports);
    if !cycle.is_empty() {
        result
            .reports
            .push(Report::Conflict(Conflict::Cycle { events: cycle }));
    }

    let mut replay = Replay::default();
    for (entry, state) in locally_ok.iter().zip(states) {
        let id = entry.event.id();
        if let Verdict::Rejected(reason) = state {
            result.rejected.insert(id, reason);
        } else {
            result.accepted.insert(id);
            result.canonical_order.push(id);
            if matches!(entry.event.body(), EventBody::Create { .. }) {
                result.membership_effects.push((
                    id,
                    Report::MemberAdded {
                        member: entry.event.author(),
                        introduced_by: entry.event.author(),
                        event: id,
                    },
                ));
            }
            replay.apply(entry.event, |report| {
                if matches!(
                    report,
                    Report::MemberAdded { .. }
                        | Report::MemberRemoved { .. }
                        | Report::RoleChanged { .. }
                        | Report::KeyChangedPending { .. }
                ) {
                    result.membership_effects.push((id, report.clone()));
                }
                result.reports.push(report);
            });
        }
    }
    result.members = replay.members;
    result.admins = replay.admins;

    let mut missing = BTreeSet::new();
    for (&event, reason) in &result.rejected {
        if let Rejection::MissingParents(parents) = reason {
            missing.extend(parents);
        }
        if reason.is_log_full() {
            result.reports.push(Report::LogFull { event });
        }
        result.reports.push(Report::RejectedEvent {
            event,
            reason: reason.clone(),
        });
    }
    if !missing.is_empty() {
        result.reports.push(Report::LogGap { missing });
    }
    result
}

fn validate<'a>(
    group: GroupId,
    events: impl IntoIterator<Item = &'a Event>,
    rejected: &mut BTreeMap<EventId, Rejection>,
    verify: &mut impl FnMut(&Event, &PublicKey) -> bool,
) -> Vec<Local<'a>> {
    let mut candidates = BTreeMap::<_, Vec<_>>::new();
    for event in events {
        if event.group_id() == group {
            candidates.entry(event.id()).or_default().push(event);
        } else {
            rejected.insert(event.id(), Rejection::WrongGroup);
        }
    }

    let mut ready = BTreeSet::new();
    let mut children = BTreeMap::<_, Vec<_>>::new();
    let mut waiting = BTreeMap::new();
    for (&id, variants) in &candidates {
        let event = variants[0];
        let missing: Vec<_> = event
            .parents()
            .iter()
            .copied()
            .filter(|parent| !candidates.contains_key(parent) && !rejected.contains_key(parent))
            .collect();
        if !missing.is_empty() {
            rejected.insert(id, Rejection::MissingParents(missing));
            continue;
        }
        let parent_count = event
            .parents()
            .iter()
            .filter(|parent| candidates.contains_key(*parent))
            .count();
        if parent_count == 0 {
            ready.insert((event.body().class(), id));
        } else {
            waiting.insert(id, parent_count);
            for parent in event.parents() {
                children.entry(*parent).or_default().push(id);
            }
        }
    }

    let mut locally_ok = Vec::new();
    let mut indices = BTreeMap::new();
    let mut recent_replay = None;
    while let Some((_, id)) = ready.pop_first() {
        match validate_event(
            &candidates[&id],
            &locally_ok,
            &indices,
            candidates.len(),
            &mut recent_replay,
            verify,
        ) {
            Ok(entry) => {
                indices.insert(id, locally_ok.len());
                locally_ok.push(entry);
            }
            Err(reason) => {
                rejected.insert(id, reason);
            }
        }
        for child in children.remove(&id).unwrap_or_default() {
            let remaining = waiting.get_mut(&child).expect("child waits for parents");
            *remaining -= 1;
            if *remaining == 0 {
                waiting.remove(&child);
                ready.insert((candidates[&child][0].body().class(), child));
            }
        }
    }
    for id in waiting.keys() {
        let parent = candidates[id][0]
            .parents()
            .iter()
            .find(|parent| !indices.contains_key(*parent))
            .expect("waiting event has an unvalidated parent");
        rejected.insert(*id, Rejection::ParentNotLocallyOk(*parent));
    }
    locally_ok
}

fn validate_event<'a>(
    variants: &[&'a Event],
    prior: &[Local<'a>],
    indices: &BTreeMap<EventId, usize>,
    size: usize,
    recent_replay: &mut Option<(BitSet, Replay)>,
    verify: &mut impl FnMut(&Event, &PublicKey) -> bool,
) -> Result<Local<'a>, Rejection> {
    let event = variants[0];
    let parents = event
        .parents()
        .iter()
        .map(|id| {
            indices
                .get(id)
                .copied()
                .ok_or(Rejection::ParentNotLocallyOk(*id))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut ancestors = BitSet::new(size);
    for &parent in &parents {
        ancestors.insert(parent);
        ancestors.union(&prior[parent].ancestors);
    }
    let ancestor_count = ancestors.count();

    let author = event.author();
    let mut author_events = 0;
    let mut key = match event.body() {
        EventBody::Create {
            creator_identity, ..
        } => Some(*creator_identity),
        _ => None,
    };
    let mut rank = None;
    for index in ancestors.iter() {
        let ancestor = &prior[index];
        let grant = (ancestor.ancestor_count, ancestor.event.id());
        author_events += usize::from(ancestor.event.author() == author);
        match ancestor.event.body() {
            EventBody::Create {
                creator_identity, ..
            } if ancestor.event.author() == author => {
                key = Some(*creator_identity);
                rank = Some(grant);
            }
            EventBody::Add { identity, .. }
                if key.is_none() && ancestor.added_member == Some(author) =>
            {
                key = Some(*identity);
            }
            EventBody::Promote(target) if *target == author => {
                rank = Some(rank.map_or(grant, |earliest: Rank| earliest.min(grant)));
            }
            _ => {}
        }
    }
    let key = key.ok_or(Rejection::UnknownAuthor)?;
    // The signature is outside the ID. A forged copy must not hide an authentic copy.
    let event = variants
        .iter()
        .copied()
        .find(|event| verify(event, &key))
        .ok_or(Rejection::BadSignature)?;
    if ancestor_count >= MAX_EVENTS {
        return Err(Rejection::EventCap);
    }
    if author_events >= MAX_AUTHOR_EVENTS {
        return Err(Rejection::AuthorCap);
    }
    if ancestor_count >= RESTRICTION_RESERVE_START
        && !matches!(
            event.body(),
            EventBody::Remove(_) | EventBody::Demote(_) | EventBody::Leave
        )
    {
        return Err(Rejection::ReservedCapacity);
    }

    if !parents.is_empty() {
        // Restricting canonical order to a parent-closed subset preserves its order.
        // Section 3 replays locally valid ancestors here without the attack relation.
        // A batch can contain many different events citing the same past.
        if let Some((past, replay)) = recent_replay
            && let Some((index, last)) = prior
                .len()
                .checked_sub(1)
                .map(|index| (index, &prior[index]))
            && *past == last.ancestors
            && ancestor_count == last.ancestor_count + 1
        {
            // A linear history often extends the last replay by one canonical event.
            let mut extended = past.clone();
            extended.insert(index);
            if extended == ancestors {
                replay.apply(last.event, |_| {});
                *past = extended;
            }
        }
        if recent_replay
            .as_ref()
            .is_none_or(|(past, _)| *past != ancestors)
        {
            let mut replay = Replay::default();
            for index in ancestors.iter() {
                replay.apply(prior[index].event, |_| {});
            }
            *recent_replay = Some((ancestors.clone(), replay));
        }
        recent_replay
            .as_ref()
            .expect("the current past was replayed")
            .1
            .check_authority(event)?;
    }
    Ok(Local {
        added_member: event.added_member(),
        event,
        parents,
        ancestors,
        ancestor_count,
        rank,
    })
}

fn evaluate(locals: &[Local<'_>], reports: &mut Vec<Report>) -> (Vec<Verdict>, Vec<EventId>) {
    let (literal, seniors) = literal_attacks(locals, reports);
    if seniors.iter().all(BitSet::is_empty) {
        return grounded(locals, &literal);
    }

    // Concurrent restrictions often have the same senior set. Share its past union.
    let mut cached = HashMap::new();
    let mut attacks = literal.clone();
    for (junior, senior_set) in seniors.iter().enumerate() {
        if !senior_set.is_empty() {
            let covered = cached
                .entry(senior_set)
                .or_insert_with(|| union_pasts(locals, senior_set.iter()));
            attacks[junior].subtract(covered);
        }
    }
    let (round_one, _) = grounded(locals, &attacks);

    let mut protected = BitSet::new(locals.len());
    for (entry, state) in locals.iter().zip(&round_one) {
        if matches!(state, Verdict::Accepted)
            && let Some(target) = entry.event.body().restricted_target()
            && target != entry.event.author()
        {
            for x in entry.ancestors.iter() {
                if locals[x].event.author() == target {
                    protected.insert(x);
                }
            }
        }
    }
    let mut cached = HashMap::new();
    for (junior, senior_set) in seniors.iter().enumerate() {
        if senior_set.is_empty() {
            continue;
        }
        let restored = cached.entry(senior_set).or_insert_with(|| {
            // An unaccepted senior can restore this edge even if another senior covered it.
            let mut past = union_pasts(
                locals,
                senior_set
                    .iter()
                    .filter(|&senior| !matches!(round_one[senior], Verdict::Accepted)),
            );
            past.subtract(&protected);
            past
        });
        let mut edges = literal[junior].clone();
        edges.intersect(restored);
        attacks[junior].union(&edges);
    }
    grounded(locals, &attacks)
}

fn union_pasts(locals: &[Local<'_>], indices: impl Iterator<Item = usize>) -> BitSet {
    let mut past = BitSet::new(locals.len());
    for index in indices {
        past.union(&locals[index].ancestors);
    }
    past
}

fn literal_attacks(locals: &[Local<'_>], reports: &mut Vec<Report>) -> (Vec<BitSet>, Vec<BitSet>) {
    let n = locals.len();
    let mut by_author = BTreeMap::<_, BitSet>::new();
    let mut restrictions = BTreeMap::<_, BitSet>::new();
    let mut admin_only = BitSet::new(n);
    let mut ranked = Vec::new();
    for (i, entry) in locals.iter().enumerate() {
        let author = entry.event.author();
        by_author
            .entry(author)
            .or_insert_with(|| BitSet::new(n))
            .insert(i);
        if entry.event.body().admin_only() {
            admin_only.insert(i);
        }
        if let Some(target) = entry.event.body().restricted_target() {
            restrictions
                .entry((author, target))
                .or_insert_with(|| BitSet::new(n))
                .insert(i);
            ranked.push((entry.rank, i, (author, target)));
        }
    }

    // Propagate descendants from children to parents in reverse canonical order.
    let mut descendants = vec![BitSet::new(n); n];
    for (i, entry) in locals.iter().enumerate().rev() {
        let (earlier, current) = descendants.split_at_mut(i);
        for &parent in &entry.parents {
            earlier[parent].insert(i);
            earlier[parent].union(&current[0]);
        }
    }

    for (member, authored) in &by_author {
        let mut events = Vec::new();
        for i in authored.iter() {
            let mut concurrent = authored.clone();
            concurrent.subtract(&locals[i].ancestors);
            concurrent.subtract(&descendants[i]);
            concurrent.remove(i);
            if !concurrent.is_empty() {
                events.push(locals[i].event.id());
            }
        }
        if !events.is_empty() {
            events.sort_unstable();
            reports.push(Report::Conflict(Conflict::AuthorFork {
                member: *member,
                events,
            }));
        }
    }

    let mut edges = vec![BitSet::new(n); n];
    let mut seniors = vec![BitSet::new(n); n];
    let mut earlier_rank = BTreeMap::<_, BitSet>::new();
    let mut pairs = BTreeMap::<_, (Vec<EventId>, BitSet)>::new();
    ranked.sort_unstable();
    for same_rank in ranked.chunk_by(|left, right| left.0 == right.0) {
        for &(_, i, (author, target)) in same_rank {
            let mut targets = by_author
                .get(&target)
                .cloned()
                .unwrap_or_else(|| BitSet::new(n));
            targets.subtract(&locals[i].ancestors);
            targets.subtract(&descendants[i]);
            targets.remove(i);
            if matches!(locals[i].event.body(), EventBody::Demote(_)) {
                targets.intersect(&admin_only);
            }
            if let Some(reciprocal) = restrictions.get(&(target, author))
                && targets.intersects(reciprocal)
            {
                let mut members = [author, target];
                members.sort_unstable();
                let (events, winners) = pairs
                    .entry(members)
                    .or_insert_with(|| (Vec::new(), BitSet::new(n)));
                events.push(locals[i].event.id());
                if let Some(earlier) = earlier_rank.get(&(target, author)) {
                    seniors[i] = targets.clone();
                    seniors[i].intersect(earlier);
                    winners.union(&seniors[i]);
                }
                targets.subtract(reciprocal);
            }
            edges[i] = targets;
        }
        // An equal-rank pair has no winner.
        for &(_, i, pair) in same_rank {
            earlier_rank
                .entry(pair)
                .or_insert_with(|| BitSet::new(n))
                .insert(i);
        }
    }
    // Restore the surviving direct edge from each senior to its junior.
    for (junior, senior_set) in seniors.iter().enumerate() {
        for senior in senior_set.iter() {
            edges[senior].insert(junior);
        }
    }
    for (members, (mut events, winners)) in pairs {
        events.sort_unstable();
        let mut senior: Vec<_> = winners.iter().map(|i| locals[i].event.id()).collect();
        senior.sort_unstable();
        reports.push(Report::Conflict(Conflict::MutualRemoval {
            members,
            events,
            senior,
        }));
    }
    (edges, seniors)
}

enum Verdict {
    Undecided,
    Accepted,
    Rejected(Rejection),
}

fn grounded(locals: &[Local<'_>], attacks: &[BitSet]) -> (Vec<Verdict>, Vec<EventId>) {
    let mut children = vec![Vec::new(); locals.len()];
    let mut dependencies = vec![0; locals.len()];
    let mut states: Vec<_> = (0..locals.len()).map(|_| Verdict::Undecided).collect();
    for (index, entry) in locals.iter().enumerate() {
        dependencies[index] += entry.parents.len();
        for &parent in &entry.parents {
            children[parent].push(index);
        }
        for target in attacks[index].iter() {
            dependencies[target] += 1;
        }
    }
    let mut queue: VecDeque<_> = dependencies
        .iter()
        .enumerate()
        .filter_map(|(index, &count)| (count == 0).then_some(index))
        .collect();
    for &index in &queue {
        states[index] = Verdict::Accepted;
    }

    while let Some(index) = queue.pop_front() {
        let id = locals[index].event.id();
        if matches!(states[index], Verdict::Accepted) {
            for target in attacks[index].iter() {
                if matches!(states[target], Verdict::Undecided) {
                    states[target] = Verdict::Rejected(Rejection::Attacked(id));
                    queue.push_back(target);
                }
            }
            for &child in &children[index] {
                satisfy(child, &mut dependencies, &mut states, &mut queue);
            }
        } else {
            for &child in &children[index] {
                if matches!(states[child], Verdict::Undecided) {
                    states[child] = Verdict::Rejected(Rejection::ParentRejected(id));
                    queue.push_back(child);
                }
            }
            for target in attacks[index].iter() {
                satisfy(target, &mut dependencies, &mut states, &mut queue);
            }
        }
    }

    // The first transition settles the verdict; D-20 chooses its reason from
    // the final grounded state. Undecided parents are still outside REJ here.
    let rejected: Vec<_> = states
        .iter()
        .map(|state| matches!(state, Verdict::Rejected(_)))
        .collect();
    for (entry, state) in locals.iter().zip(&mut states) {
        if matches!(state, Verdict::Rejected(_))
            && let Some(&parent) = entry.parents.iter().find(|&&parent| rejected[parent])
        {
            *state = Verdict::Rejected(Rejection::ParentRejected(locals[parent].event.id()));
        }
    }

    // Section 4.2 rejects the entire undecided remainder, including dependents of cycles.
    // An ancestry dependency can be part of the cycle.
    let mut cycle = Vec::new();
    for (entry, state) in locals.iter().zip(&mut states) {
        if matches!(state, Verdict::Undecided) {
            *state = Verdict::Rejected(Rejection::Cycle);
            cycle.push(entry.event.id());
        }
    }
    (states, cycle)
}

fn satisfy(
    index: usize,
    dependencies: &mut [usize],
    states: &mut [Verdict],
    queue: &mut VecDeque<usize>,
) {
    if matches!(states[index], Verdict::Undecided) {
        dependencies[index] -= 1;
        if dependencies[index] == 0 {
            states[index] = Verdict::Accepted;
            queue.push_back(index);
        }
    }
}

#[cfg(test)]
#[path = "transcript.rs"]
mod transcript;
