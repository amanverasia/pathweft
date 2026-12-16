//! Group-only identity lookup and key-change decisions (E-7 part 2c, step 2; D-24 question 4).
//!
//! A replacement key arrives as an ordinary signed add whose `replaces` names the former member.
//! The log accepts it at once so everyone converges. Locally the replacement stays `pending`
//! until the owner approves the exact introduction (group, old ID, new ID and add event) or
//! pins the exact new identity as a contact. A rejection is kept and is never asked again for the
//! same introduction. Nothing here sends anything: network traffic with a group-only peer is
//! a later step, and part 2b's pinned-contact rules are unchanged.

use super::admission::{Decision, Outcome};
use super::{Group, Introduction, Known};
use anyhow::{Context, Result, ensure};
use pathweft_core::group::EventId;
use pathweft_core::{NodeId, PublicKey};
use serde_json::{Value, json};
use std::collections::HashMap;

/// What the owner has decided about a replacement identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyState {
    /// Nothing decided: nothing is unlocked.
    Pending,
    /// The owner approved this exact introduction.
    Approved,
    /// The owner rejected this exact introduction; it is not asked again.
    Rejected,
    /// The owner has pinned the exact new identity as a contact (an explicit verification).
    Verified,
}

impl KeyState {
    pub(crate) fn allows_exchange(self) -> bool {
        matches!(self, Self::Approved | Self::Verified)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Verified => "verified",
        }
    }
}

/// What the owner decided about one introduction, or `Verified` for a pinned exact identity.
/// A stored decision wins over a pin: an explicit refusal stays until the owner approves.
pub(crate) fn state_of(
    decisions: &[Decision],
    contacts: &HashMap<NodeId, PublicKey>,
    group: NodeId,
    old: NodeId,
    new: NodeId,
    introduction: &Introduction,
) -> KeyState {
    let event = hex::encode(introduction.event);
    if let Some(decision) = decisions
        .iter()
        .find(|decision| decision.names(group, old, new, &event))
    {
        return match decision.outcome {
            Outcome::Approved => KeyState::Approved,
            Outcome::Rejected => KeyState::Rejected,
        };
    }
    if contacts.get(&new) == Some(&introduction.identity) {
        KeyState::Verified
    } else {
        KeyState::Pending
    }
}

/// One group-only peer in one group, from the checked group state.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct PeerEntry {
    pub(crate) group: NodeId,
    pub(crate) introduction: Introduction,
    /// `None` for a member who was not introduced as a replacement.
    pub(crate) key: Option<KeyState>,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn peer_entry(
    group: NodeId,
    peer: NodeId,
    introduction: &Introduction,
    decisions: &[Decision],
    contacts: &HashMap<NodeId, PublicKey>,
) -> PeerEntry {
    PeerEntry {
        group,
        introduction: *introduction,
        key: introduction
            .replaces
            .map(|old| state_of(decisions, contacts, group, old, peer, introduction)),
    }
}

pub(super) fn allows_replacement(
    group: NodeId,
    peer: NodeId,
    introduction: Option<&Introduction>,
    decisions: &[Decision],
    contacts: &HashMap<NodeId, PublicKey>,
) -> bool {
    introduction.is_none_or(|introduction| {
        peer_entry(group, peer, introduction, decisions, contacts)
            .key
            .is_none_or(KeyState::allows_exchange)
    })
}

/// What the keys view needs to know about the owner and the contact book.
pub(super) struct KeyView<'a> {
    pub(super) owner: NodeId,
    pub(super) owner_key: PublicKey,
    pub(super) decisions: &'a [Decision],
    pub(super) contacts: &'a HashMap<NodeId, PublicKey>,
}

fn code(owner: &PublicKey, peer: &PublicKey) -> Value {
    pathweft_core::verification_code(owner, peer).map_or(Value::Null, |code| json!(code))
}

/// The row for a replacement that is a current member. `show` and `group keys` print it. The old
/// identity is the one an accepted create or add event named for the old ID, from `known`.
pub(super) fn current_row(
    group: NodeId,
    known: &Known,
    view: &KeyView,
    new: NodeId,
    introduction: &Introduction,
    old: NodeId,
) -> Value {
    let state = state_of(view.decisions, view.contacts, group, old, new, introduction);
    let old_identity = known.identities.get(&old).copied();
    json!({
        "group": group,
        "old": old,
        "new": new,
        "event": hex::encode(introduction.event),
        "introduced_by": introduction.introduced_by,
        "state": state.name(),
        "current": true,
        "identity": introduction.identity,
        "verification_code": code(&view.owner_key, &introduction.identity),
        "old_identity": old_identity,
        "old_verification_code": old_identity.map_or(Value::Null, |key| code(&view.owner_key, &key)),
    })
}

/// Rows for the group-key list: every replacement who is a current member (only when the owner
/// is a member too), then the stored decisions whose introduction is no longer current.
///
/// `known` is the resolved log as the node remembers it, so listing keys needs no file read.
pub(super) fn rows(group: NodeId, known: &Known, view: &KeyView) -> Vec<Value> {
    let members = &known.peers;
    let mut rows = Vec::new();
    let owner_is_member = members.contains_key(&view.owner);
    if owner_is_member {
        for (id, introduction) in members {
            if let Some(old) = introduction.replaces
                && *id != view.owner
            {
                rows.push(current_row(group, known, view, *id, introduction, old));
            }
        }
    }
    for decision in view
        .decisions
        .iter()
        .filter(|decision| decision.group == group)
    {
        let current = members.get(&decision.new).is_some_and(|member| {
            hex::encode(member.event) == decision.event && member.replaces == Some(decision.old)
        });
        if !current {
            rows.push(json!({
                "group": group,
                "old": decision.old,
                "new": decision.new,
                "event": decision.event,
                "state": match decision.outcome {
                    Outcome::Approved => "approved",
                    Outcome::Rejected => "rejected",
                },
                "current": false,
            }));
        }
    }
    rows
}

impl Group {
    /// The introduction of a current member, from the resolved log.
    pub(super) fn known_introduction(&self, id: NodeId) -> Option<Introduction> {
        self.resolution.members.get(&id).map(|member| Introduction {
            identity: member.identity,
            event: member.event,
            introduced_by: member.introduced_by,
            replaces: member.replaces,
        })
    }
}

/// How many of the current rows are in each state, for `show`.
pub(super) fn counts(rows: &[Value]) -> Value {
    let count = |name: &str| {
        rows.iter()
            .filter(|row| row["current"] == true && row["state"] == name)
            .count()
    };
    json!({
        "pending": count("pending"),
        "approved": count("approved"),
        "rejected": count("rejected"),
        "verified": count("verified"),
    })
}

/// The same counts as `counts(rows(group, known, view))`, using the same `state_of` rules,
/// without building key rows, verification codes or historical decision rows. Used by
/// `group_list` so listing groups does not pay for JSON rows it only counts.
pub(super) fn state_counts(group: NodeId, known: &Known, view: &KeyView) -> Value {
    let (mut pending, mut approved, mut rejected, mut verified) = (0_usize, 0, 0, 0);
    if known.peers.contains_key(&view.owner) {
        for (id, introduction) in &known.peers {
            if let Some(old) = introduction.replaces
                && *id != view.owner
            {
                match state_of(view.decisions, view.contacts, group, old, *id, introduction) {
                    KeyState::Pending => pending += 1,
                    KeyState::Approved => approved += 1,
                    KeyState::Rejected => rejected += 1,
                    KeyState::Verified => verified += 1,
                }
            }
        }
    }
    json!({
        "pending": pending,
        "approved": approved,
        "rejected": rejected,
        "verified": verified,
    })
}

/// Check that the owner names the exact introduction that is current in this group, and that
/// the add event is held, accepted and its signature checked.
pub(super) fn check_introduction(
    group: NodeId,
    owner: NodeId,
    log: &Group,
    old: NodeId,
    new: NodeId,
    event: &str,
) -> Result<Introduction> {
    ensure!(log.held.contains_key(group.as_bytes()), "unknown group");
    ensure!(
        log.resolution.members.contains_key(&owner),
        "you are not a group member"
    );
    ensure!(new != owner, "you cannot decide about your own identity");
    let not_current = "that introduction is not current in this group";
    let introduction = log.known_introduction(new).context(not_current)?;
    ensure!(
        introduction.replaces == Some(old) && hex::encode(introduction.event) == event,
        "{not_current}"
    );
    let held = log.held.get(&introduction.event).context(not_current)?;
    ensure!(
        held.signature_checked && log.resolution.accepted.contains(&introduction.event),
        "{not_current}"
    );
    Ok(introduction)
}

pub(super) fn parse_event(event: &str) -> Result<String> {
    let mut bytes: EventId = [0; 32];
    ensure!(
        event.len() == 64 && hex::decode_to_slice(event, &mut bytes).is_ok(),
        "the add event must be 64 hexadecimal digits"
    );
    Ok(event.to_ascii_lowercase())
}

/// An introduction the owner has already settled is not announced as a pending question again,
/// whether a late event or a restart brings it back. Settled means a stored decision, or a pinned
/// contact with exactly the introduced identity (`verified`, D-28 question 3): `verified` says
/// whether the owner has pinned that identity for this add event.
pub(super) fn without_decided(
    changes: Vec<(&'static str, Value)>,
    group: NodeId,
    decisions: &[Decision],
    verified: impl Fn(NodeId, &str) -> bool,
) -> Vec<(&'static str, Value)> {
    changes
        .into_iter()
        .filter(|(name, row)| {
            *name != "key_changed_pending" || {
                let id = |field: &str| serde_json::from_value::<NodeId>(row[field].clone()).ok();
                let event = row["event"].as_str().unwrap_or_default();
                !matches!((id("old"), id("new")), (Some(old), Some(new))
                    if decisions.iter().any(|decision| decision.names(group, old, new, event))
                        || verified(new, event))
            }
        })
        .collect()
}

/// Does `members` hold the exact introduction `decision` names (same new ID, add event and old ID)?
pub(super) fn is_current(
    members: &std::collections::BTreeMap<NodeId, pathweft_core::group::Member>,
    decision: &Decision,
) -> bool {
    members.get(&decision.new).is_some_and(|member| {
        hex::encode(member.event) == decision.event && member.replaces == Some(decision.old)
    })
}

/// One notice for each decided introduction that became the current one again in this change: a
/// late event reversed the add and a later one restored it. The saved decision applies again
/// without a new question, so the owner is told once (`key_decision_restored`).
pub(super) fn restored(
    group: NodeId,
    before: &std::collections::BTreeMap<NodeId, pathweft_core::group::Member>,
    after: &std::collections::BTreeMap<NodeId, pathweft_core::group::Member>,
    decisions: &[Decision],
) -> Vec<(&'static str, Value)> {
    decisions
        .iter()
        .filter(|decision| is_current(after, decision) && !is_current(before, decision))
        .map(|decision| {
            (
                "key_decision_restored",
                json!({
                    "group": group,
                    "old": decision.old,
                    "new": decision.new,
                    "event": decision.event,
                    "state": match decision.outcome {
                        Outcome::Approved => "approved",
                        Outcome::Rejected => "rejected",
                    },
                }),
            )
        })
        .collect()
}
