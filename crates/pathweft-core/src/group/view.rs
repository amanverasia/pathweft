//! The membership view a group message cites (docs/group-messages-spec.md §§2, 4, 5; mismatch
//! GM-R9; decision D-41).
//!
//! A message names up to eight 8-byte prefixes of membership events (`log_tips`). The view is
//! the membership resolved from those events and everything they depend on. The evidence must be
//! complete: a prefix that matches no held event, matches more than one, or leads to a parent
//! this node does not hold gives no view, so nothing is claimed from a partial history. The
//! current member list never stands in for it.
use std::collections::{BTreeMap, BTreeSet};

use crate::{NodeId, PublicKey};

use super::message::LogTip;
use super::{Event, EventId, GroupId, MAX_PARENTS, Member, Resolution, Resolver};

/// How many trial resolutions the tip selection may spend on adding hidden (rejected but locally
/// valid) events back (docs/group-messages-spec.md §13, "Step 2 as built"). Every trial is one
/// resolution of a parent-closed subset of the held events. A cited set can name at most
/// [`MAX_PARENTS`] tips, and a kept addition is one more tip, so at most eight additions are ever
/// kept; the other eight trials pay for candidates that did not help. Reaching the bound defers
/// the send, never cites a set that was not checked.
pub const MAX_TIP_TRIALS: usize = 16;

/// Why no view can be drawn from the held history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewError {
    /// The message cited no tips (strict decoding refuses this earlier).
    NoTips,
    /// No held event starts with this prefix. Membership catch-up may supply it.
    UnknownTip(LogTip),
    /// More than one held event starts with this prefix.
    AmbiguousTip(LogTip),
    /// A cited event, or one of its ancestors, has parents this node does not hold.
    MissingAncestry(Vec<EventId>),
}

/// Why an honest author cannot name the whole open frontier of its history (D-41).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipsError {
    /// No membership event is held, or none is accepted yet.
    Empty,
    /// More accepted open branches than a message can name. Only a new membership change joins
    /// them, at most eight per event ([`super::Resolution::next_parents`]).
    TooManyBranches(usize),
    /// The accepted open branches alone resolve to a different membership than everything this
    /// node holds, and no set of at most eight tips that adds back rejected events (within
    /// [`MAX_TIP_TRIALS`] trials) resolves to the same one. Citing any other set would claim a
    /// view the owner does not hold, so the send waits.
    NoEquivalentTips,
    /// Two held events start with the same 8-byte prefix of an open branch.
    AmbiguousPrefix(LogTip),
}

/// Who belonged to the group, and who was an admin, at a cited set of membership events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MembershipView {
    pub members: BTreeMap<NodeId, Member>,
    pub admins: BTreeSet<NodeId>,
    /// The events the 8-byte prefixes matched, ascending.
    pub tips: Vec<EventId>,
}

impl MembershipView {
    /// The key a member's items verify against: the identity their add (or create) event carries.
    pub fn key_of(&self, author: NodeId) -> Option<PublicKey> {
        self.members
            .get(&author)
            .map(|member| member.identity)
            .filter(|key| key.node_id() == author)
    }

    pub fn is_admin(&self, author: NodeId) -> bool {
        self.members.contains_key(&author) && self.admins.contains(&author)
    }
}

/// What a retract needs to be valid (spec §5), given the view cited by the retract itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetractAuthority {
    /// The author is not a member at the cited view.
    Denied,
    /// An admin, who may retract anything. `by_admin` is false for an admin's own message.
    Admin { by_admin: bool },
    /// A member retracting their own message.
    Author,
    /// A member who is not an admin, and the target's author is not known yet: wait for it.
    NeedsTarget,
}

/// Decide a retract. `target_author` is `None` when the target message has not arrived.
pub fn retract_authority(
    view: &MembershipView,
    author: NodeId,
    target_author: Option<NodeId>,
) -> RetractAuthority {
    if !view.members.contains_key(&author) {
        return RetractAuthority::Denied;
    }
    if target_author == Some(author) {
        return RetractAuthority::Author;
    }
    if view.is_admin(author) {
        return RetractAuthority::Admin { by_admin: true };
    }
    match target_author {
        None => RetractAuthority::NeedsTarget,
        Some(_) => RetractAuthority::Denied,
    }
}

/// A set of tips found by [`History::select_tips`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TipSelection {
    /// The 8-byte prefixes to cite, ascending.
    pub tips: Vec<LogTip>,
    /// The events they name, ascending.
    pub ids: Vec<EventId>,
    /// The rejected events added back to the accepted open branches, in the order they were kept.
    pub added: Vec<EventId>,
    /// How many trial resolutions it took (0 when no rejected event is locally valid).
    pub trials: usize,
}

/// Does a receiver of the trial set see the membership of the full held set?
fn equivalent(trial: &Resolution, full: &Resolution) -> bool {
    trial.members == full.members && trial.admins == full.admins
}

/// The events (all in both) the two resolutions do not both accept.
fn differing(trial: &Resolution, full: &Resolution) -> BTreeSet<EventId> {
    trial
        .accepted
        .symmetric_difference(&full.accepted)
        .copied()
        .collect()
}

/// Everything below `from` in the held DAG (not `from` itself).
fn descendants(
    children: &BTreeMap<EventId, Vec<EventId>>,
    from: &BTreeSet<EventId>,
) -> BTreeSet<EventId> {
    let mut seen = BTreeSet::new();
    let mut todo: Vec<EventId> = from.iter().copied().collect();
    while let Some(id) = todo.pop() {
        for child in children.get(&id).into_iter().flatten() {
            if seen.insert(*child) {
                todo.push(*child);
            }
        }
    }
    seen
}

/// Every membership event this node holds (valid structure, accepted or rejected), indexed by ID.
pub struct History<'a> {
    by_id: BTreeMap<EventId, &'a Event>,
    /// How many leading bytes of a cited prefix are compared: 8 outside tests.
    prefix_len: usize,
}

impl<'a> History<'a> {
    pub fn new(events: impl IntoIterator<Item = &'a Event>) -> Self {
        Self {
            by_id: events
                .into_iter()
                .map(|event| (event.id(), event))
                .collect(),
            prefix_len: 8,
        }
    }

    /// Test hook: compare only the first `len` bytes of a prefix, so tests can make two events
    /// share one (a real 8-byte collision cannot be found). Not built outside tests, so
    /// production code cannot shorten the prefix: core's own tests and the node's tests (which
    /// enable `test-support` through a dev-dependency) are the only users.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_prefix_len(mut self, len: usize) -> Self {
        self.prefix_len = len.clamp(1, 8);
        self
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// The one held event whose ID starts with `prefix`.
    fn matching(&self, prefix: LogTip) -> Result<EventId, ViewError> {
        let mut low = [0_u8; 32];
        low[..self.prefix_len].copy_from_slice(&prefix[..self.prefix_len]);
        let mut high = [0xff_u8; 32];
        high[..self.prefix_len].copy_from_slice(&prefix[..self.prefix_len]);
        let mut found = self.by_id.range(low..=high).map(|(id, _)| *id);
        let first = found.next().ok_or(ViewError::UnknownTip(prefix))?;
        if found.next().is_some() {
            return Err(ViewError::AmbiguousTip(prefix));
        }
        Ok(first)
    }

    /// The childless events: nothing held names them as a parent. Ascending.
    pub fn childless(&self) -> Vec<EventId> {
        let cited: BTreeSet<EventId> = self
            .by_id
            .values()
            .flat_map(|event| event.parents().iter().copied())
            .collect();
        self.by_id
            .keys()
            .filter(|id| !cited.contains(*id))
            .copied()
            .collect()
    }

    /// The `log_tips` an honest author signs (D-41; spec §13, "Step 2 as built").
    ///
    /// The set must give a receiver the membership this node holds. It starts with the accepted
    /// open branches (the events an honest membership change cites, [`Resolution::next_parents`]).
    /// Events that are not locally valid never matter (see [`Self::select_tips`]); a rejected but
    /// locally valid event can (a rejected senior shields an older event from its junior's attack,
    /// resolve.rs round two), so the accepted tips are resolved and compared with the resolution of
    /// everything held, and only when they differ are rejected events added back, one tip at a
    /// time, until the two agree. A set that was not checked is never cited. There is no
    /// truncation: more than [`MAX_PARENTS`] accepted branches, or no equivalent set of at most
    /// eight tips, or a prefix two held events share, defers (D-41).
    /// `fresh` makes a resolver for each resolution (see [`Resolver::resolve`]): the caller seeds
    /// it with the signature checks it has already made.
    pub fn send_tips(
        &self,
        group: GroupId,
        fresh: &mut dyn FnMut() -> Resolver,
    ) -> Result<Vec<LogTip>, TipsError> {
        self.select_tips(group, fresh)
            .map(|selection| selection.tips)
    }

    /// [`Self::send_tips`] with the evidence of how the set was found.
    ///
    /// Why events that are not locally valid are never candidates: `resolve_using` hands only
    /// `locally_ok` to `evaluate` (resolve.rs). `validate` marks an event waiting, and later
    /// `ParentNotLocallyOk`, unless every parent is locally valid (`indices.get`), so the locally
    /// valid events are a parent-closed set and a locally valid event never has an invalid
    /// ancestor. `validate_event` reads only the event's own ancestors (`prior[ancestors]`); the
    /// `size` argument only sizes bitsets and `recent_replay` is reused only when its stored past
    /// equals the current one. The order events are validated in is a pop of the smallest ready
    /// `(class, id)`; an invalid event releases no valid child, so the relative order of the
    /// locally valid events is the order they would have without the invalid ones, and so are
    /// their indexes' relative order and every bitset between them. `evaluate`, `protected` and
    /// the replay then see the same input. So dropping events that are not locally valid, and
    /// everything under them, changes no verdict, member or role.
    pub fn select_tips(
        &self,
        group: GroupId,
        fresh: &mut dyn FnMut() -> Resolver,
    ) -> Result<TipSelection, TipsError> {
        if self.by_id.is_empty() {
            return Err(TipsError::Empty);
        }
        let full = fresh().resolve(group, self.by_id.values().copied());
        if full.accepted.is_empty() {
            return Err(TipsError::Empty);
        }
        let accepted_tips = self.maximal(&full.accepted);
        if accepted_tips.len() > MAX_PARENTS {
            return Err(TipsError::TooManyBranches(accepted_tips.len()));
        }
        // The accepted events are parent-closed: a child of a rejected event is rejected.
        let hidden: BTreeSet<EventId> = full
            .locally_ok
            .difference(&full.accepted)
            .copied()
            .collect();
        let mut trials = 0;
        let mut kept: Vec<EventId> = Vec::new();
        let mut cited = accepted_tips;
        // With every locally valid event in the closure the resolution is the full one (above),
        // so nothing needs a trial when no locally valid event is rejected.
        if !hidden.is_empty() {
            let mut state = self.trial(group, fresh, &full.accepted);
            trials += 1;
            if !equivalent(&state, &full) {
                // Which events does the accepted set judge differently? Only a hidden event
                // below one of them can change that.
                let children = self.children();
                let off = differing(&state, &full);
                let wrong: BTreeSet<EventId> =
                    full.accepted.difference(&state.accepted).copied().collect();
                let below_off = descendants(&children, &off);
                let below_wrong = descendants(&children, &wrong);
                let pool = self.candidates(&state, &hidden, &below_wrong, &below_off);
                // The list to thin out, the most likely junk first.
                kept = pool.clone();
                let mut equal = !kept.is_empty() && {
                    state = self.trial(group, fresh, &self.closure_of(&full.accepted, &kept));
                    trials += 1;
                    equivalent(&state, &full)
                };
                if !equal {
                    // Everything locally valid is equivalent without a trial; thin that out.
                    let rest: BTreeSet<EventId> = pool.iter().copied().collect();
                    kept = hidden
                        .iter()
                        .filter(|id| !rest.contains(*id))
                        .copied()
                        .chain(pool)
                        .collect();
                    equal = true;
                }
                debug_assert!(equal);
                let mut granularity = 2;
                while !kept.is_empty() && trials < MAX_TIP_TRIALS {
                    let size = kept.len().div_ceil(granularity);
                    let mut dropped = false;
                    for start in (0..kept.len()).step_by(size) {
                        if trials >= MAX_TIP_TRIALS {
                            break;
                        }
                        let end = (start + size).min(kept.len());
                        if end - start == kept.len() {
                            continue;
                        }
                        let rest: Vec<EventId> =
                            kept[..start].iter().chain(&kept[end..]).copied().collect();
                        let next =
                            self.trial(group, fresh, &self.closure_of(&full.accepted, &rest));
                        trials += 1;
                        if equivalent(&next, &full) {
                            kept = rest;
                            granularity = (granularity - 1).max(2);
                            dropped = true;
                            break;
                        }
                    }
                    if !dropped {
                        if size == 1 {
                            break;
                        }
                        granularity = (granularity * 2).min(kept.len());
                    }
                }
                cited = self.maximal(&self.closure_of(&full.accepted, &kept));
                if cited.len() > MAX_PARENTS {
                    return Err(TipsError::NoEquivalentTips);
                }
            }
        }
        let mut tips = Vec::with_capacity(cited.len());
        for id in &cited {
            let prefix: LogTip = id[..8].try_into().expect("8 of 32 bytes");
            if self.matching(prefix).is_err() {
                return Err(TipsError::AmbiguousPrefix(prefix));
            }
            tips.push(prefix);
        }
        tips.sort_unstable();
        kept.sort_unstable();
        Ok(TipSelection {
            tips,
            ids: cited.into_iter().collect(),
            added: kept,
            trials,
        })
    }

    /// The accepted events and everything below the `extra` events (all held, locally valid).
    fn closure_of(&self, accepted: &BTreeSet<EventId>, extra: &[EventId]) -> BTreeSet<EventId> {
        let mut closure = accepted.clone();
        for id in extra {
            if closure.insert(*id) {
                closure.extend(self.ancestry(*id));
            }
        }
        closure
    }

    /// The accepted events nothing accepted names as a parent.
    fn maximal(&self, accepted: &BTreeSet<EventId>) -> BTreeSet<EventId> {
        let mut tips = accepted.clone();
        for id in accepted {
            for parent in self.by_id[id].parents() {
                tips.remove(parent);
            }
        }
        tips
    }

    /// Resolve the parent-closed subset `closure` of the held events.
    fn trial(
        &self,
        group: GroupId,
        fresh: &mut dyn FnMut() -> Resolver,
        closure: &BTreeSet<EventId>,
    ) -> Resolution {
        fresh().resolve(group, closure.iter().map(|id| self.by_id[id]))
    }

    /// Every held event's children (held events naming it as a parent).
    fn children(&self) -> BTreeMap<EventId, Vec<EventId>> {
        let mut children = BTreeMap::<_, Vec<_>>::new();
        for (id, event) in &self.by_id {
            for parent in event.parents() {
                children.entry(*parent).or_default().push(*id);
            }
        }
        children
    }

    /// The held ancestors of `id` (not `id`).
    fn ancestry(&self, id: EventId) -> BTreeSet<EventId> {
        let mut seen = BTreeSet::new();
        let mut todo: Vec<EventId> = self.by_id[&id].parents().to_vec();
        while let Some(next) = todo.pop() {
            if seen.insert(next)
                && let Some(event) = self.by_id.get(&next)
            {
                todo.extend(event.parents());
            }
        }
        seen
    }

    /// The hidden events (rejected but locally valid) outside `closure` worth adding back, best
    /// first. Only events below a mis-judged event can restore its verdict, so the rest are
    /// never tried. A tier is ordered by event ID.
    ///
    /// 1. A restriction (remove or demote) below an event the accepted set wrongly rejects whose
    ///    author and target are the target and author of an accepted restriction in the trial:
    ///    the rejected senior of a mutual removal that shields the event (round two).
    /// 2. Any restriction below a mis-judged event.
    /// 3. Anything else below a mis-judged event.
    fn candidates(
        &self,
        state: &Resolution,
        hidden: &BTreeSet<EventId>,
        below_wrong: &BTreeSet<EventId>,
        below_off: &BTreeSet<EventId>,
    ) -> Vec<EventId> {
        let reciprocal: BTreeSet<(crate::NodeId, crate::NodeId)> = state
            .accepted
            .iter()
            .filter_map(|id| {
                let event = self.by_id[id];
                event
                    .body()
                    .restricted_target()
                    .map(|target| (event.author(), target))
            })
            .collect();
        let mut tiers: [Vec<EventId>; 3] = Default::default();
        for id in below_off {
            if !hidden.contains(id) {
                continue;
            }
            let event = self.by_id[id];
            let restriction = event
                .body()
                .restricted_target()
                .map(|target| (event.author(), target));
            let tier = match restriction {
                Some((author, target))
                    if below_wrong.contains(id) && reciprocal.contains(&(target, author)) =>
                {
                    0
                }
                Some(_) => 1,
                None => 2,
            };
            tiers[tier].push(*id);
        }
        // Thinned from the front: the likeliest junk goes first.
        tiers.into_iter().rev().flatten().collect()
    }

    /// Resolve the membership at the cited prefixes. `resolver` carries signature checks the
    /// caller already made; events it has not seen are verified here.
    pub fn view_at(
        &self,
        group: GroupId,
        log_tips: &[LogTip],
        resolver: &mut Resolver,
    ) -> Result<MembershipView, ViewError> {
        let (resolution, tips) = self.resolution_at(group, log_tips, resolver)?;
        Ok(MembershipView {
            members: resolution.members,
            admins: resolution.admins,
            tips,
        })
    }

    /// Resolve the same complete history as view_at, including membership effects
    /// for callers that need to distinguish separate periods of membership.
    pub fn resolution_at(
        &self,
        group: GroupId,
        log_tips: &[LogTip],
        resolver: &mut Resolver,
    ) -> Result<(Resolution, Vec<EventId>), ViewError> {
        if log_tips.is_empty() {
            return Err(ViewError::NoTips);
        }
        let mut tips = log_tips
            .iter()
            .map(|prefix| self.matching(*prefix))
            .collect::<Result<Vec<_>, _>>()?;
        tips.sort_unstable();
        tips.dedup();
        let mut closure = BTreeMap::new();
        let mut missing = BTreeSet::new();
        let mut todo = tips.clone();
        while let Some(id) = todo.pop() {
            if closure.contains_key(&id) {
                continue;
            }
            match self.by_id.get(&id) {
                Some(event) => {
                    closure.insert(id, *event);
                    todo.extend(event.parents());
                }
                None => {
                    missing.insert(id);
                }
            }
        }
        if !missing.is_empty() {
            return Err(ViewError::MissingAncestry(missing.into_iter().collect()));
        }
        let resolution = resolver.resolve(group, closure.values().copied());
        Ok((resolution, tips))
    }
}

/// The view of a plain list of events, with no signature cache. For tests and tools.
pub fn view_of(
    group: GroupId,
    events: &[Event],
    log_tips: &[LogTip],
) -> Result<MembershipView, ViewError> {
    let history = History::new(events);
    let mut resolver = Resolver::default();
    history.view_at(group, log_tips, &mut resolver)
}
