use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::group::{Event, EventBody, EventId, MAX_EVENT_WIRE, Resolution, Resolver, Role};
use pathweft_core::{Identity, NodeId, Payload, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Instant;
use uuid::Uuid;

pub(crate) mod admission;
pub(crate) mod invitations;
mod keys;
// Group message storage (E-7 group messages, step 2) and its live delivery (step 3a). Catch-up,
// stubs and expiry (step 4) are not reached by the network yet, so those entry points are
// allowed to sit unused outside tests.
pub(crate) mod message_outbox;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod messages;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod messages_api;
mod reports;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_admission;
#[cfg(test)]
mod tests_message_lifecycle;
#[cfg(test)]
mod tests_repair;

use admission::{Admission, Decision, Outcome, Reserved};
pub(crate) use admission::{
    MAX_GROUP_FILES, MAX_GROUP_INVITATIONS, MAX_INVITATIONS, Reconciled, saved_state,
};
use keys::{KeyState, KeyView};
pub(crate) use messages_api::saved_stores;

const MAX_STORED: usize = 4096; // Membership spec §10
const MAX_WAITING: usize = 64; // §7
const MAX_WAITING_BYTES: usize = 64 * 1024; // §7
const MAX_WAITING_PER_CONTACT: usize = 16; // §7
const MAX_BATCH: usize = pathweft_core::MAX_GROUP_EVENTS; // §7
const HOUR_MS: u64 = 60 * 60 * 1000; // §10
pub(crate) const MAX_WAIT_MS: u64 = 7 * 24 * HOUR_MS; // §7
const MALFORMED_LIMIT: usize = 20; // §10
pub(crate) const BATCH_LIMIT: usize = 64; // §10
/// Most events one peer can be owed per group: the same 12 an answer may carry (three per batch,
/// four live batches per peer). No new number.
const OWED_EVENTS: usize = MAX_BATCH * crate::outbox::GROUP_LIVE_PER_PEER;
// File read bound derived from wire hex, JSON row overhead and the existing contact limit. The
// owed marks add at most `OWED_EVENTS` event IDs (64 hex digits plus quotes and a comma) for each
// contact.
const STATE_BYTES: usize = MAX_STORED * (2 * MAX_EVENT_WIRE + 256)
    + crate::node::MAX_CONTACTS
        * ((BATCH_LIMIT + MALFORMED_LIMIT + 1) * 21 + 256 + OWED_EVENTS * 70 + 100);

/// The group a file name stands for: exactly 64 lowercase hexadecimal digits and `.json`. The node
/// writes only such names. A node ID also parses from uppercase digits, but the node never opens
/// a file named that way, so it must not count it, list it or let it block a public relay.
fn group_file_id(path: &Path) -> Option<NodeId> {
    if path.extension().is_none_or(|ext| ext != "json") {
        return None;
    }
    let name = path.file_stem()?.to_str()?;
    if name.len() != 64
        || !name
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    name.parse().ok()
}

#[derive(Clone, Copy)]
struct Now {
    wall: Option<u64>,
    start: Uuid,
    elapsed: u64,
}

impl Now {
    fn tick(self) -> u64 {
        self.wall.unwrap_or(self.elapsed)
    }

    fn epoch(self) -> Option<Uuid> {
        self.wall.is_none().then_some(self.start)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    epoch: Option<Uuid>,
    batches: VecDeque<u64>,
    malformed: VecDeque<u64>,
    ignored_since: Option<u64>,
}

impl Rate {
    fn refresh(&mut self, now: Now) {
        if self.epoch != now.epoch() {
            *self = Self {
                epoch: now.epoch(),
                ..Self::default()
            };
        }
        self.batches
            .retain(|time| now.tick().saturating_sub(*time) < HOUR_MS);
        self.malformed
            .retain(|time| now.tick().saturating_sub(*time) < HOUR_MS);
        if self
            .ignored_since
            .is_some_and(|time| now.tick().saturating_sub(time) >= HOUR_MS)
        {
            self.ignored_since = None;
        }
    }

    fn malformed(&mut self, now: Now) {
        self.refresh(now);
        if self.ignored_since.is_none() {
            self.malformed.push_back(now.tick());
            if self.malformed.len() == MALFORMED_LIMIT {
                self.ignored_since = Some(now.tick());
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitingTime {
    epoch: Option<Uuid>,
    received: u64,
    age_at_receive: u64,
}

impl WaitingTime {
    fn refresh(&mut self, now: Now) -> u64 {
        if self.epoch != now.epoch() {
            self.epoch = now.epoch();
            self.received = now.tick();
        }
        // Retain observed running time even if this process restarts with an unset clock.
        self.age_at_receive = self
            .age_at_receive
            .saturating_add(now.tick().saturating_sub(self.received));
        self.received = self.received.max(now.tick());
        self.age_at_receive
    }
}

#[derive(Clone)]
struct Held {
    event: Event,
    arrival: u64,
    signature_checked: bool,
}

#[derive(Clone)]
struct Waiting {
    event: Event,
    arrival: u64,
    sender: NodeId,
    time: WaitingTime,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldFile {
    wire: String,
    arrival: u64,
    signature_checked: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitingFile {
    wire: String,
    arrival: u64,
    sender: NodeId,
    time: WaitingTime,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupFile {
    version: u8,
    owner: NodeId,
    group: NodeId,
    // These two lists are also the last reported snapshot. Reports are deterministic from them.
    held: Vec<HeldFile>,
    waiting: Vec<WaitingFile>,
    rates: BTreeMap<NodeId, Rate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owed: BTreeMap<NodeId, Vec<String>>,
}

#[derive(Default)]
struct Group {
    held: BTreeMap<EventId, Held>,
    waiting: Vec<Waiting>,
    rates: BTreeMap<NodeId, Rate>,
    /// Events a peer is owed because their copy was skipped or never sent (at most `OWED_EVENTS`
    /// per peer, oldest first). Saved with the log so a crash cannot lose them.
    owed: BTreeMap<NodeId, Vec<EventId>>,
    resolution: Resolution,
    resolver: Resolver,
    dirty: bool,
    change_authors: BTreeSet<NodeId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupEvents {
    group_id: NodeId,
    events: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
struct Verdict {
    index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    verdict: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

impl Verdict {
    fn new(
        index: usize,
        id: Option<EventId>,
        verdict: &'static str,
        reason: Option<&'static str>,
    ) -> Self {
        Self {
            index,
            id: id.map(hex::encode),
            verdict,
            reason,
        }
    }
}

#[derive(Debug, Default)]
struct Intake {
    verdicts: Vec<Verdict>,
    dropped: Vec<(EventId, &'static str)>,
}

impl Group {
    fn recompute(&mut self, group: EventId) -> bool {
        for held in self.held.values() {
            if held.signature_checked && !self.resolver.signature_checked(&held.event) {
                self.resolver.seed_checked(&held.event);
            }
        }
        let resolution = self
            .resolver
            .resolve(group, self.held.values().map(|entry| &entry.event));
        for held in self.held.values_mut() {
            if !held.signature_checked && self.resolver.signature_checked(&held.event) {
                held.signature_checked = true;
                self.dirty = true;
            }
        }
        let accepted_changed = self.resolution.accepted != resolution.accepted;
        self.resolution = resolution;
        accepted_changed
    }

    #[cfg(test)]
    fn open(path: &Path, owner: NodeId, group: NodeId) -> Result<Self> {
        let mut log = Self::load(storage::read_private_json(path, STATE_BYTES)?, owner, group)?;
        log.recompute(*group.as_bytes());
        Ok(log)
    }

    fn load(file: Option<GroupFile>, owner: NodeId, group: NodeId) -> Result<Self> {
        let Some(file) = file else {
            return Ok(Self::default());
        };
        ensure!(file.version == 1, "unsupported group state version");
        ensure!(
            file.owner == owner && file.group == group,
            "group state belongs to a different owner or group"
        );
        ensure!(
            file.held.len() + file.waiting.len() <= MAX_STORED && file.waiting.len() <= MAX_WAITING,
            "too many events in group state"
        );
        ensure!(
            file.rates.len() <= crate::node::MAX_CONTACTS
                && file
                    .rates
                    .values()
                    .all(|rate| rate.batches.len() <= BATCH_LIMIT
                        && rate.malformed.len() <= MALFORMED_LIMIT),
            "group state rate history exceeds its limit"
        );
        ensure!(
            file.owed.len() <= crate::node::MAX_CONTACTS
                && file.owed.values().all(|ids| ids.len() <= OWED_EVENTS),
            "group state owed marks exceed their limit"
        );
        let mut owed = BTreeMap::new();
        for (peer, ids) in file.owed {
            let ids = ids
                .iter()
                .map(|id| {
                    let mut bytes = [0_u8; 32];
                    ensure!(id.len() == 64, "invalid owed event in group state");
                    hex::decode_to_slice(id, &mut bytes)
                        .context("invalid owed event in group state")?;
                    Ok(bytes)
                })
                .collect::<Result<Vec<_>>>()?;
            if !ids.is_empty() {
                owed.insert(peer, ids);
            }
        }
        let mut log = Self {
            rates: file.rates,
            owed,
            ..Self::default()
        };
        let mut arrivals = BTreeSet::new();
        for row in file.held {
            let event = Event::decode(&hex::decode(row.wire)?)?;
            ensure!(
                event.group_id() == *group.as_bytes() && arrivals.insert(row.arrival),
                "invalid held event in group state"
            );
            ensure!(
                log.held
                    .insert(
                        event.id(),
                        Held {
                            event,
                            arrival: row.arrival,
                            signature_checked: row.signature_checked,
                        }
                    )
                    .is_none(),
                "duplicate held event in group state"
            );
        }
        for row in file.waiting {
            let event = Event::decode(&hex::decode(row.wire)?)?;
            ensure!(
                event.group_id() == *group.as_bytes() && arrivals.insert(row.arrival),
                "invalid waiting event in group state"
            );
            log.waiting.push(Waiting {
                event,
                arrival: row.arrival,
                sender: row.sender,
                time: row.time,
            });
        }
        ensure!(
            log.waiting
                .iter()
                .map(|copy| copy.event.wire().len())
                .sum::<usize>()
                <= MAX_WAITING_BYTES
                && log.waiting.iter().all(|copy| log
                    .waiting
                    .iter()
                    .filter(|other| other.sender == copy.sender)
                    .count()
                    <= MAX_WAITING_PER_CONTACT),
            "waiting group state exceeds its limit"
        );
        log.waiting.sort_by_key(|copy| copy.arrival);
        Ok(log)
    }

    fn file(&self, owner: NodeId, group: NodeId) -> GroupFile {
        GroupFile {
            version: 1,
            owner,
            group,
            held: self
                .held
                .values()
                .map(|entry| HeldFile {
                    wire: hex::encode(entry.event.wire()),
                    arrival: entry.arrival,
                    signature_checked: entry.signature_checked,
                })
                .collect(),
            waiting: self
                .waiting
                .iter()
                .map(|copy| WaitingFile {
                    wire: hex::encode(copy.event.wire()),
                    arrival: copy.arrival,
                    sender: copy.sender,
                    time: copy.time.clone(),
                })
                .collect(),
            rates: self.rates.clone(),
            owed: self
                .owed
                .iter()
                .map(|(peer, ids)| (*peer, ids.iter().map(hex::encode).collect()))
                .collect(),
        }
    }

    /// Remember that `peer` still needs `event`. Past `OWED_EVENTS` the oldest mark goes; the
    /// peer then catches up through a summary like any other member.
    fn owe(&mut self, peer: NodeId, event: EventId) {
        let ids = self.owed.entry(peer).or_default();
        if !ids.contains(&event) {
            ids.push(event);
            if ids.len() > OWED_EVENTS {
                ids.remove(0);
            }
            self.dirty = true;
        }
    }

    /// Write the group file. A write can report an error after its rename (the folder sync
    /// failed): the file then holds exactly what was written, so that is a saved group and the
    /// caller must go on as if it had succeeded, or the node's memory and counts would fall behind
    /// the disk. An error that left the old file in place is returned.
    fn save(&self, path: &Path, owner: NodeId, group: NodeId) -> Result<()> {
        let bytes = serde_json::to_vec(&self.file(owner, group))?;
        let written = storage::discard_private_temporary(path, owner, STATE_BYTES)
            .and_then(|()| storage::write_private_state(path, owner, &bytes, STATE_BYTES));
        match written {
            Err(error) if !storage::private_state_matches(path, &bytes, STATE_BYTES) => Err(error),
            _ => Ok(()),
        }
    }

    fn next_arrival(&self) -> Result<u64> {
        self.held
            .values()
            .map(|entry| entry.arrival)
            .chain(self.waiting.iter().map(|copy| copy.arrival))
            .max()
            .unwrap_or_default()
            .checked_add(1)
            .context("group arrival counter exhausted")
    }

    fn oldest_rejected(&self) -> Option<EventId> {
        self.held
            .iter()
            .filter(|(id, _)| self.resolution.rejected.contains_key(*id))
            .min_by_key(|(_, entry)| entry.arrival)
            .map(|(&id, _)| id)
    }

    fn make_room(&mut self) -> bool {
        if self.held.len() + self.waiting.len() < MAX_STORED {
            return true;
        }
        let Some(id) = self.oldest_rejected() else {
            return false;
        };
        self.held.remove(&id);
        self.dirty = true;
        true
    }

    fn missing_ancestry(&self, event: &Event) -> bool {
        // A recently evicted rejected event can leave a hole below a held parent.
        let mut todo = event.parents().to_vec();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id) || self.resolution.locally_ok.contains(&id) {
                continue;
            }
            let Some(parent) = self.held.get(&id) else {
                return true;
            };
            todo.extend(parent.event.parents());
        }
        false
    }

    fn signature_key(&self, event: &Event) -> Option<pathweft_core::PublicKey> {
        if let EventBody::Create {
            creator_identity, ..
        } = event.body()
        {
            return Some(*creator_identity);
        }
        if !event
            .parents()
            .iter()
            .all(|parent| self.resolution.locally_ok.contains(parent))
        {
            return None;
        }
        let mut todo = event.parents().to_vec();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id) {
                continue;
            }
            let ancestor = &self.held[&id].event;
            match ancestor.body() {
                EventBody::Create {
                    creator_identity, ..
                } if ancestor.author() == event.author() => {
                    return Some(*creator_identity);
                }
                EventBody::Add { identity, .. } if identity.node_id() == event.author() => {
                    return Some(*identity);
                }
                _ => todo.extend(ancestor.parents()),
            }
        }
        None
    }

    fn hold(
        &mut self,
        group: EventId,
        event: &Event,
        arrival: u64,
    ) -> (&'static str, Option<&'static str>) {
        let id = event.id();
        if self
            .held
            .get(&id)
            .is_some_and(|held| held.signature_checked)
        {
            return ("duplicate", Some("same_id"));
        }
        let key = self.signature_key(event);
        if key.is_some_and(|key| !event.verify(&key)) {
            return ("invalid", Some("bad_signature"));
        }
        if let Some(held) = self.held.get_mut(&id) {
            if key.is_none() {
                return self.verdict(id);
            }
            held.event = event.clone();
            held.signature_checked = true;
            self.resolver.seed_checked(event);
            self.dirty = true;
            if self.recompute(group) {
                self.change_authors.insert(event.author());
            }
            return self.verdict(id);
        }
        let count = self.held.len();
        if !self.make_room() {
            return ("refused", Some("store_full"));
        }
        if self.held.len() != count {
            if self.recompute(group) {
                self.change_authors.insert(event.author());
            }
            if self.missing_ancestry(event) {
                return ("buffered", Some("missing_ancestor"));
            }
        }
        self.held.insert(
            id,
            Held {
                event: event.clone(),
                arrival,
                signature_checked: key.is_some(),
            },
        );
        if key.is_some() {
            self.resolver.seed_checked(event);
        }
        self.dirty = true;
        if self.recompute(group) {
            self.change_authors.insert(event.author());
        }
        self.verdict(id)
    }

    fn verdict(&self, id: EventId) -> (&'static str, Option<&'static str>) {
        if self.resolution.accepted.contains(&id) {
            ("accepted", None)
        } else if let Some(why) = self.resolution.rejected.get(&id) {
            (
                if self.resolution.locally_ok.contains(&id) {
                    "rejected"
                } else {
                    "invalid"
                },
                Some(reports::reason(why)),
            )
        } else {
            ("refused", Some("store_full"))
        }
    }

    fn append_local(&mut self, group: EventId, event: &Event) -> Result<()> {
        let (verdict, reason) = self.hold(group, event, self.next_arrival()?);
        ensure!(
            verdict == "accepted",
            "group event refused: {}",
            reason.unwrap_or(verdict)
        );
        Ok(())
    }

    fn replace_member(
        &mut self,
        group: EventId,
        owner: &Identity,
        old: NodeId,
        new: PublicKey,
    ) -> Result<Vec<Event>> {
        ensure!(self.resolution.accepted.contains(&group), "unknown group");
        let members = &self.resolution.members;
        let author = members
            .get(&owner.id())
            .context("you are not a group member")?;
        ensure!(author.role == Role::Admin, "you are not a group admin");
        let old_member = members
            .get(&old)
            .context("old identity is not a group member")?;
        let new_id = new.node_id();
        ensure!(
            !members.contains_key(&new_id),
            "new identity is already a group member"
        );

        let mut bodies = vec![
            EventBody::Remove(old),
            EventBody::Add {
                identity: new,
                replaces: Some(old),
                label: old_member.label.clone(),
            },
        ];
        if old_member.role == Role::Admin {
            bodies.push(EventBody::Promote(new_id));
        }

        // Each child must see the preceding action in its signed history.
        let mut parents = self
            .resolution
            .next_parents(self.held.values().map(|entry| &entry.event));
        let mut events = Vec::with_capacity(bodies.len());
        for body in bodies {
            let event = Event::sign(owner, group, &parents, body)?;
            self.append_local(group, &event)?;
            parents = vec![event.id()];
            events.push(event);
        }
        Ok(events)
    }

    fn buffer(&mut self, copy: Waiting) -> bool {
        if self.waiting.iter().any(|other| other.event == copy.event) {
            return true;
        }
        let mut evict = BTreeSet::new();
        let mut sender_copies = self
            .waiting
            .iter()
            .enumerate()
            .filter(|(_, other)| other.sender == copy.sender);
        if sender_copies.clone().count() == MAX_WAITING_PER_CONTACT {
            evict.insert(sender_copies.next().unwrap().0);
        }
        let mut bytes = self
            .waiting
            .iter()
            .enumerate()
            .filter(|(index, _)| !evict.contains(index))
            .map(|(_, entry)| entry.event.wire().len())
            .sum::<usize>();
        for (index, entry) in self.waiting.iter().enumerate() {
            if self.waiting.len() - evict.len() < MAX_WAITING
                && bytes + copy.event.wire().len() <= MAX_WAITING_BYTES
            {
                break;
            }
            if evict.insert(index) {
                bytes -= entry.event.wire().len();
            }
        }
        if evict.is_empty() && !self.make_room() {
            return false;
        }
        for index in evict.into_iter().rev() {
            self.waiting.remove(index);
        }
        self.dirty = true;
        let position = self
            .waiting
            .partition_point(|entry| entry.arrival < copy.arrival);
        self.waiting.insert(position, copy);
        true
    }

    fn gaps(&self) -> BTreeSet<EventId> {
        let mut missing: BTreeSet<_> = self
            .waiting
            .iter()
            .flat_map(|copy| copy.event.parents().iter().copied())
            .filter(|id| {
                !self.held.contains_key(id)
                    && !self.waiting.iter().any(|copy| copy.event.id() == *id)
            })
            .collect();
        for report in &self.resolution.reports {
            if let pathweft_core::group::Report::LogGap { missing: ids } = report {
                missing.extend(ids.iter().copied());
            }
        }
        missing
    }

    fn expire_waiting(&mut self, now: Now) {
        let old_count = self.waiting.len();
        self.waiting
            .retain_mut(|copy| copy.time.refresh(now) <= MAX_WAIT_MS);
        self.dirty |= old_count != self.waiting.len();
    }

    /// Make room for `sender`'s rate row. Idle rows go first. The saved rate history holds at
    /// most one row per contact (D-26; the file is refused above that), so the owner's own row,
    /// which only holds repair history, gives way to a contact rather than take one of the 256
    /// places (step 5 review). Returns whether `sender` has or may now take a row.
    fn room_for_rate(&mut self, sender: NodeId, owner: NodeId, now: Now) -> bool {
        self.rates.retain(|_, rate| {
            rate.refresh(now);
            !(rate.batches.is_empty() && rate.malformed.is_empty() && rate.ignored_since.is_none())
        });
        if self.rates.contains_key(&sender) || self.rates.len() < crate::node::MAX_CONTACTS {
            return true;
        }
        sender != owner && self.rates.remove(&owner).is_some()
    }

    #[cfg(test)]
    fn intake(&mut self, group: NodeId, sender: NodeId, now: Now, wire: &[u8]) -> Result<Intake> {
        self.intake_for(group, sender, sender, now, wire)
    }

    /// Take one batch of copies from `sender`. `owner` is this node: its own repair row is the one
    /// that gives way when every row is taken.
    fn intake_for(
        &mut self,
        group: NodeId,
        sender: NodeId,
        owner: NodeId,
        now: Now,
        wire: &[u8],
    ) -> Result<Intake> {
        check_rate(self.rates.get(&sender), now)?;
        self.expire_waiting(now);
        // A sender with no row yet cannot take one when every row is still active.
        ensure!(self.room_for_rate(sender, owner, now), ROW_CAP_ERROR);
        let rate = self.rates.entry(sender).or_default();
        rate.refresh(now);
        rate.batches.push_back(now.tick());
        self.dirty = true;
        let mut result = Intake::default();
        let batch = serde_json::from_slice::<GroupEvents>(wire);
        let Ok(batch) = batch else {
            rate.malformed(now);
            result
                .verdicts
                .push(Verdict::new(0, None, "malformed", Some("bad_batch")));
            return Ok(result);
        };
        if batch.group_id != group || !(1..=MAX_BATCH).contains(&batch.events.len()) {
            rate.malformed(now);
            result
                .verdicts
                .push(Verdict::new(0, None, "malformed", Some("bad_batch")));
            return Ok(result);
        }
        for (index, wire) in batch.events.iter().enumerate() {
            if self.rates[&sender].ignored_since.is_some() {
                result.verdicts.push(Verdict::new(
                    index,
                    None,
                    "refused",
                    Some("contact_ignored"),
                ));
                continue;
            }
            let Ok(raw) = URL_SAFE_NO_PAD.decode(wire) else {
                self.rates.get_mut(&sender).unwrap().malformed(now);
                result
                    .verdicts
                    .push(Verdict::new(index, None, "malformed", Some("bad_base64")));
                continue;
            };
            let event = match Event::decode(&raw) {
                Ok(event) => event,
                Err(error) => {
                    self.rates.get_mut(&sender).unwrap().malformed(now);
                    result.verdicts.push(Verdict::new(
                        index,
                        None,
                        "malformed",
                        Some(reports::malformed(error)),
                    ));
                    continue;
                }
            };
            let id = event.id();
            let arrival = self.next_arrival()?;
            let (verdict, reason) = if event.group_id() != *group.as_bytes() {
                ("invalid", Some("wrong_group"))
            } else {
                self.receive_copy(
                    *group.as_bytes(),
                    Waiting {
                        event,
                        arrival,
                        sender,
                        time: WaitingTime {
                            epoch: now.epoch(),
                            received: now.tick(),
                            age_at_receive: 0,
                        },
                    },
                )
            };
            if matches!(reason, Some("bad_signature" | "wrong_group")) {
                self.rates.get_mut(&sender).unwrap().malformed(now);
                result.dropped.push((id, reason.unwrap()));
            }
            result
                .verdicts
                .push(Verdict::new(index, Some(id), verdict, reason));
            self.drain(*group.as_bytes(), owner, now, &mut result);
        }
        Ok(result)
    }

    fn receive_copy(
        &mut self,
        group: EventId,
        copy: Waiting,
    ) -> (&'static str, Option<&'static str>) {
        if self
            .held
            .get(&copy.event.id())
            .is_some_and(|held| held.signature_checked)
        {
            return ("duplicate", Some("same_id"));
        }
        if !self.missing_ancestry(&copy.event) {
            let verdict = self.hold(group, &copy.event, copy.arrival);
            if verdict.0 != "buffered" {
                return verdict;
            }
        }
        let held = self.held.len();
        let author = copy.event.author();
        let buffered = self.buffer(copy);
        if self.held.len() != held && self.recompute(group) {
            self.change_authors.insert(author);
        }
        if buffered {
            ("buffered", Some("missing_ancestor"))
        } else {
            ("refused", Some("store_full"))
        }
    }

    fn drain(&mut self, group: EventId, owner: NodeId, now: Now, result: &mut Intake) {
        while let Some(index) = self
            .waiting
            .iter()
            .position(|copy| !self.missing_ancestry(&copy.event))
        {
            let copy = self.waiting.remove(index);
            self.dirty = true;
            let id = copy.event.id();
            let sender = copy.sender;
            let (_, reason) = self.receive_copy(group, copy);
            if reason == Some("bad_signature") {
                if self.room_for_rate(sender, owner, now) {
                    self.rates.entry(sender).or_default().malformed(now);
                }
                result.dropped.push((id, "bad_signature"));
            } else if reason == Some("store_full") {
                result.dropped.push((id, "store_full"));
            }
        }
    }
}

fn check_rate(rate: Option<&Rate>, now: Now) -> Result<()> {
    let Some(rate) = rate else { return Ok(()) };
    let mut rate = rate.clone();
    rate.refresh(now);
    ensure!(
        rate.ignored_since.is_none(),
        "sender is temporarily ignored for this group"
    );
    ensure!(
        rate.batches.len() < BATCH_LIMIT,
        "group intake rate exceeded"
    );
    Ok(())
}

pub(crate) enum Operation {
    Create {
        name: String,
        channel: pathweft_core::AppChannel,
    },
    AppCreate {
        name: String,
        pass: crate::apps::AppPass,
        apps: Arc<Mutex<crate::apps::Registry>>,
    },
    List {
        start: usize,
    },
    /// The owner's show without the node's routes and invitations (used by tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Show {
        start: usize,
    },
    /// `Show` with the exchange state of every member (route, block and key), which the node
    /// computes before the request so the pages are cut from the final rows.
    ShowNetwork {
        start: usize,
        view: Box<ExchangeView>,
    },
    /// The read-only app status (D-39): the groups of one app channel, from checked membership
    /// and the owner's key decisions only. It never looks at routes, invitations or the block list.
    AppStatus {
        channel: pathweft_core::AppChannel,
        start: usize,
    },
    Export {
        start: usize,
    },
    Ingest {
        sender: NodeId,
        events: Vec<String>,
    },
    /// Owner repair import (E-7 part 2c, step 5): one to three exported copies for a group the
    /// node already keeps, charged to the local owner as the supplier. It needs no contact and
    /// opens no network path; see `docs/groups-node.md`.
    RepairImport {
        events: Vec<String>,
    },
    Write(EventBody),
    InviteStage {
        recipient: PublicKey,
        label: String,
    },
    InvitePublish {
        recipient: PublicKey,
        wire: String,
    },
    InviteConfirmation {
        recipient: PublicKey,
        add: EventId,
    },
    InviteLeave {
        wire: String,
    },
    InviteRevoke {
        recipient: PublicKey,
        add: EventId,
        leave: Option<String>,
    },
    InvitePreview {
        inviter: PublicKey,
        proof: Vec<String>,
        add: EventId,
        message: Vec<u8>,
    },
    InviteJoin {
        inviter: NodeId,
        proof: Vec<String>,
        add: EventId,
        signed_add: Box<Event>,
    },
    Replace {
        old: NodeId,
        new: PublicKey,
    },
    /// The replacement identities the owner may decide about, in one group or in every group
    /// (the request names no group in the second case). Reads the files; changes nothing.
    Keys {
        group: Option<NodeId>,
        start: usize,
    },
    /// The owner approves or rejects one exact introduction. Needs the group.
    KeyDecision {
        old: NodeId,
        new: NodeId,
        event: String,
        approve: bool,
    },
    NetworkEvents {
        sender: NodeId,
        events: Vec<String>,
    },
    NetworkHave {
        sender: NodeId,
        summary: Payload,
        answer: bool,
    },
    Summary {
        peer: NodeId,
    },
    NetworkGroups {
        idle_only: bool,
    },
    /// The groups that have at least one owed mark. The first call reads the group files once.
    OwedGroups,
    /// What this group still owes each peer, parents first. Marks for events that are gone, for
    /// contacts that are no longer pinned, and for a passed-on removal that no longer holds (the
    /// removal is no longer accepted, or the member is one again; E-70) are dropped.
    Owed,
    /// A copy carrying these events (hex IDs) is queued for each of `peers`: they are no longer
    /// owed.
    Settle {
        peers: Vec<NodeId>,
        events: Vec<String>,
    },
}

/// Who the node knew in a group after its last saved change, kept in memory. It lets the network
/// intake drop a sender that cannot be a member before the file is read and the log is resolved.
/// It is only a pre-filter: the exact checks still run on the resolved log. Written under the
/// group's transaction lock, after the change was saved.
#[derive(Clone, Default)]
struct Known {
    members: BTreeSet<NodeId>,
    rejoins: BTreeMap<NodeId, EventId>,
    /// Changes on forget/import, even when exactly the same history returns.
    incarnation: u64,
    admins: BTreeSet<NodeId>,
    /// Nodes named by an accepted create or add event of the log: a signature that checked and an
    /// author who held the authority (the resolver accepted it). A waiting event or a rejected one
    /// names nobody. A node that left or was removed stays here, so a signed event of an earlier
    /// member can still be taken in.
    introduced: BTreeSet<NodeId>,
    /// The full identity each of those nodes was introduced with, from the same accepted create
    /// or add events. The old identity of a replacement is read from here.
    identities: BTreeMap<NodeId, PublicKey>,
    /// Does the log hold its create event? A group without one lists no key rows.
    created: bool,
    /// The checked introduction of every current member: full identity, introducing event and
    /// admin (E-7 part 2c, step 2). Used for the group-only identity lookup and key states.
    peers: BTreeMap<NodeId, Introduction>,
    /// The signed name and app channel of the group, from its accepted create event.
    title: Option<(String, pathweft_core::AppChannel)>,
    /// Copies waiting for parents, and the distinct event IDs those copies (and held events)
    /// still miss, after the last saved change. Status reads these; it reads no file.
    waiting: usize,
    missing: usize,
    /// The accepted event IDs of the resolved log; part of the membership identity for the
    /// revision below.
    resolved: BTreeSet<EventId>,
    /// Nodes that an accepted, signature-checked remove event names and that are no current
    /// members (E-70, D-65): such a node may still ask for the history up to its own removal.
    /// Derived from `resolved` and `members`, so it needs no place in the revision check.
    removed: BTreeSet<NodeId>,
    /// D-81: the last effective exit was a removal, even if a later add restored membership.
    last_exit_removed: BTreeSet<NodeId>,
    /// Monotonic in-memory membership revision, used to key catch-up historical-view caches
    /// (§4.2) and discard a projection built on stale evidence. Bumped only when the resolved
    /// event set or member map actually changes.
    revision: u64,
}

/// Who reads an app group ([`Groups::app_group_reader`]): whether the person is a current member
/// (only then may anything be written or retracted) and an admin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GroupReader {
    pub(crate) member: bool,
    pub(crate) admin: bool,
}

/// How a current member entered a group, from an accepted create or add event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Introduction {
    pub(crate) identity: PublicKey,
    pub(crate) event: EventId,
    pub(crate) introduced_by: NodeId,
    pub(crate) replaces: Option<NodeId>,
}

/// What the node knows about reaching peers, for the owner's status (E-7 part 2c, step 5). It is
/// read-only. The node fills it from its router, its saved group routes and its block list; the
/// group code decides who counts as eligible for direct membership exchange.
#[derive(Default)]
pub(crate) struct ExchangeView {
    /// Peers the owner has blocked.
    pub(crate) blocked: HashSet<NodeId>,
    /// Pinned contacts with a direct contact route.
    pub(crate) direct: HashSet<NodeId>,
    /// `(group, peer)` pairs with an owner route for a group-only member.
    pub(crate) scoped: HashSet<(NodeId, NodeId)>,
    /// Group-only exchange needs Protected Links.
    pub(crate) protected_links: bool,
    /// The invitation phases the node holds for the group (`group show` only).
    pub(crate) invitations: Vec<Value>,
}

impl ExchangeView {
    /// Where a current member stands for direct membership exchange. `inactive` when the owner
    /// is not a current member; `self` is the local device and is never counted.
    fn state(
        &self,
        group: NodeId,
        owner: NodeId,
        peer: NodeId,
        introduction: &Introduction,
        decisions: &[admission::Decision],
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> &'static str {
        if peer == owner {
            "self"
        } else if self.blocked.contains(&peer) {
            "blocked"
        } else if !keys::allows_replacement(group, peer, Some(introduction), decisions, contacts) {
            "key_not_approved"
        } else if contacts.contains_key(&peer) {
            if self.direct.contains(&peer) {
                "routed"
            } else {
                "no_route"
            }
        } else if !self.protected_links {
            "needs_protected_links"
        } else if self.scoped.contains(&(group, peer)) {
            "routed"
        } else {
            "no_route"
        }
    }
}

type KnownGroups = Arc<Mutex<HashMap<NodeId, Known>>>;

/// Fresh revision for every remembered membership state (volatile; a restart starts over).
static KNOWN_REVISION: AtomicU64 = AtomicU64::new(1);

/// In-memory intake limit per group and sender (section 10: `BATCH_LIMIT` per hour), charged for
/// every network payload of its kind before any file is read. The file keeps its own count of
/// event batches. Only groups the node holds get a row, so a contact cannot grow it with made-up
/// group ids. Event batches and summaries each have their own gate, so summaries cannot use up the
/// allowance meant for events.
#[derive(Default)]
struct Gate {
    rows: Mutex<HashMap<(NodeId, NodeId), VecDeque<Instant>>>,
}

impl Gate {
    fn admit(&self, group: NodeId, sender: NodeId) -> bool {
        let now = Instant::now();
        let fresh =
            |time: &Instant| now.saturating_duration_since(*time).as_millis() < u128::from(HOUR_MS);
        let mut rows = self.rows.lock().unwrap();
        if rows.len() > crate::node::MAX_CONTACTS {
            rows.retain(|_, row| row.iter().any(fresh));
        }
        let row = rows.entry((group, sender)).or_default();
        row.retain(fresh);
        if row.len() >= BATCH_LIMIT {
            return false;
        }
        row.push_back(now);
        true
    }
}

pub(crate) struct Groups {
    /// A public relay keeps no personal groups: every request is refused before it does anything.
    public_relay: bool,
    /// Group-file admission and the owner's key decisions (E-7 part 2c, steps 1 and 2).
    pub(crate) admission: Arc<Admission>,
    known: KnownGroups,
    /// The groups with a file in the group folder: read from the folder names when the node
    /// starts (no file is opened) and updated after every save. Network payloads for any other
    /// group are dropped before a lock, a thread or the file system is used.
    held: Arc<Mutex<HashSet<NodeId>>>,
    /// The groups with owed marks; `None` until the first `OwedGroups` call has read the files.
    owed: Arc<Mutex<Option<BTreeSet<NodeId>>>>,
    gate: Gate,
    have_gate: Gate,
    resolves: Arc<AtomicU64>,
    directory: PathBuf,
    /// The private message stores, one file per group ID (E-7 group messages, step 2).
    messages_directory: PathBuf,
    message_limits: messages::Limits,
    pub(crate) message_outboxes: Arc<Mutex<message_outbox::GroupOutboxes>>,
    locks: Mutex<HashMap<NodeId, Weak<tokio::sync::Mutex<()>>>>,
    state_lock: Weak<std::fs::File>,
    operations: Arc<tokio::sync::RwLock<()>>,
    start: Uuid,
    started: Instant,
    /// Tests only: how many requests have reached the point of waiting for a group's lock.
    #[cfg(test)]
    lock_waits: AtomicU64,
    /// Tests only: how many requests have gone on to a blocking thread.
    #[cfg(test)]
    blocking: AtomicU64,
}

impl Groups {
    pub(crate) fn new(control: &Path, owner: NodeId, public_relay: bool) -> Result<Self> {
        let directory = storage::state_path(control, ".groups")?;
        // Keep the membership and message file sets separate until we have
        // checked the outboxes. Older builds could lose either history file
        // during forget and leave a live copy behind.
        let membership: HashSet<_> = messages_api::stored_groups(&directory)?
            .into_iter()
            .collect();
        let messages_directory = messages_api::directory(control)?;
        let stores: HashSet<_> = messages_api::stored_groups(&messages_directory)?
            .into_iter()
            .collect();
        let held = Arc::new(Mutex::new(&membership | &stores));
        let admission = Arc::new(Admission::open(control, owner, Arc::clone(&held))?);
        let mut outboxes = message_outbox::GroupOutboxes::open(control, owner)?;
        for group in outboxes.groups() {
            // Only finish an old forget when the local note covers *all* of
            // this outbox. A previous admission's note cannot erase newer work.
            if !membership.contains(&group)
                && !stores.contains(&group)
                && let Some(floor) = admission.message_note(group)
                && let Some(outbox) = outboxes.get(group)
                && outbox.last_local_number() <= floor
            {
                outboxes.remove_group(group)?;
                continue;
            }
            // Other orphans count until explicitly forgotten (GM-R12), but
            // never become live again when the missing history is restored.
            if !membership.contains(&group) || !stores.contains(&group) {
                outboxes.stop_group(group, message_outbox::Reason::NotEligible)?;
                held.lock().unwrap().insert(group);
            }
            // Settle a crash between saving a retract and scrubbing its live copies.
            // An unreadable store is still forgettable: all live admissions independently
            // require a successful check and retry the cleanup.
            let path = messages_directory.join(messages::file_name(group));
            if let Ok(store) =
                messages::MessageStore::open(&path, owner, group, messages::Limits::default())
            {
                let _ = store.settle_outbox(&mut outboxes);
            }
        }
        Ok(Self {
            public_relay,
            admission,
            known: KnownGroups::default(),
            held,
            owed: Arc::default(),
            gate: Gate::default(),
            have_gate: Gate::default(),
            resolves: Arc::default(),
            directory,
            messages_directory,
            message_limits: messages::Limits::default(),
            message_outboxes: Arc::new(Mutex::new(outboxes)),
            locks: Mutex::default(),
            state_lock: Weak::new(),
            operations: Arc::default(),
            start: Uuid::new_v4(),
            started: Instant::now(),
            #[cfg(test)]
            lock_waits: AtomicU64::default(),
            #[cfg(test)]
            blocking: AtomicU64::default(),
        })
    }

    /// How many times a group log has been resolved by an owner or network operation.
    #[cfg(test)]
    pub(crate) fn resolve_count(&self) -> u64 {
        self.resolves.load(Ordering::Relaxed)
    }

    /// Tests only: how many requests have reached the wait for a group's lock so far.
    #[cfg(test)]
    pub(crate) fn lock_wait_count(&self) -> u64 {
        self.lock_waits.load(Ordering::Relaxed)
    }

    /// Tests only: how many requests have gone on to a blocking thread so far.
    #[cfg(test)]
    pub(crate) fn blocking_count(&self) -> u64 {
        self.blocking.load(Ordering::Relaxed)
    }

    /// Tests only: take a group's transaction lock, so a request for that group waits at it.
    #[cfg(test)]
    pub(crate) async fn hold_lock(&self, group: NodeId) -> tokio::sync::OwnedMutexGuard<()> {
        self.group_lock(group).lock_owned().await
    }

    /// Tests only: use up `sender`'s hourly allowance of event batches for `group` in memory, as a
    /// long catch-up does (`used_up`), or give it back.
    #[cfg(test)]
    pub(crate) fn use_up_event_allowance(&self, group: NodeId, sender: NodeId, used_up: bool) {
        let mut rows = self.gate.rows.lock().unwrap();
        if used_up {
            let now = Instant::now();
            rows.insert(
                (group, sender),
                std::iter::repeat_n(now, BATCH_LIMIT).collect(),
            );
        } else {
            rows.remove(&(group, sender));
        }
    }

    /// May the node announce `group` to `peer`? Only if both are current members. A group the
    /// memory knows nothing about is not announced: `warm` fills the memory first.
    pub(crate) fn may_announce(&self, group: NodeId, owner: NodeId, peer: NodeId) -> bool {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .is_some_and(|known| known.members.contains(&owner) && known.members.contains(&peer))
    }

    /// The group IDs this node keeps (membership, messages or outbox), for the catch-up
    /// worker's bounded group scan.
    pub(crate) fn held_groups(&self) -> Vec<NodeId> {
        self.held.lock().unwrap().iter().copied().collect()
    }

    /// A fingerprint of `group`'s accepted events that survives a restart (unlike `revision`):
    /// the first eight bytes of SHA-256 over the sorted accepted event IDs. 5B-2 pacing uses it
    /// to tell whether the log changed since the last internet summary.
    pub(crate) fn group_fingerprint(&self, group: NodeId) -> Option<u64> {
        self.known.lock().unwrap().get(&group).map(|known| {
            let mut digest = Sha256::new();
            for id in &known.resolved {
                digest.update(id);
            }
            let bytes = digest.finalize();
            u64::from_be_bytes(bytes[..8].try_into().unwrap())
        })
    }

    /// Current in-memory membership revision of `group`, if its log is remembered.
    pub(crate) fn group_revision(&self, group: NodeId) -> Option<u64> {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .map(|known| known.revision)
    }

    /// Current accepted members of `group` from the remembered resolved log.
    pub(crate) fn group_members(&self, group: NodeId) -> Option<BTreeSet<NodeId>> {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .map(|known| known.members.clone())
    }

    /// Is the remembered membership for `group` complete (no waiting events / missing parents)?
    pub(crate) fn group_membership_complete(&self, group: NodeId) -> Option<bool> {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .map(|known| known.waiting == 0 && known.missing == 0)
    }

    /// The exact checked identity of `peer` in `group`, if the owner and the peer are both current
    /// members of the checked log and the owner's key decision allows the peer's current
    /// introduction. This is the one group-only gate (E-7 part 2c, step 3): a group the memory does
    /// not know, a peer who left or was removed, and a pending or rejected replacement all give
    /// `None`. It reads memory only and takes no file or store lock.
    pub(crate) fn scoped_peer(
        &self,
        group: NodeId,
        owner: NodeId,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> Option<PublicKey> {
        let decisions = self.admission.all_decisions();
        let known = self.known.lock().unwrap();
        let known = known.get(&group)?;
        let introduction = known.peers.get(&peer)?;
        (known.members.contains(&owner)
            && known.members.contains(&peer)
            && peer != owner
            && keys::allows_replacement(group, peer, Some(introduction), &decisions, contacts))
        .then_some(introduction.identity)
    }

    /// The full identity of a group-only peer, from any group both are current members of.
    pub(crate) fn group_only_key(
        &self,
        owner: NodeId,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> Option<PublicKey> {
        if contacts.contains_key(&peer) || peer == owner {
            return None;
        }
        let known = self.known.lock().unwrap();
        known.values().find_map(|known| {
            known
                .members
                .contains(&owner)
                .then(|| known.peers.get(&peer))
                .flatten()
                .filter(|_| known.members.contains(&peer))
                .map(|introduction| introduction.identity)
        })
    }

    /// A queued notice is useful only while this exact removal still holds.
    pub(crate) fn removal_holds(&self, group: NodeId, peer: NodeId, id: EventId) -> bool {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .is_some_and(|known| known.removed.contains(&peer) && known.resolved.contains(&id))
    }

    /// Apply the local key decision to the current introduction. A kept log must have been
    /// checked before a saved network copy can be retried after startup.
    pub(crate) fn allows_replacement(
        &self,
        group: NodeId,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> bool {
        let held = self.held.lock().unwrap().contains(&group);
        let known = self.known.lock().unwrap();
        match known.get(&group) {
            Some(known) => keys::allows_replacement(
                group,
                peer,
                known.peers.get(&peer),
                &self.admission.all_decisions(),
                contacts,
            ),
            None => !held,
        }
    }

    /// Version 1 receipt records name the peer and message but carry no group ID. If the node
    /// finds a pending or rejected current introduction in a readable group, it withholds
    /// the reply. Startup checks all kept files before serving traffic.
    pub(crate) fn allows_unscoped_group_receipt(
        &self,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> bool {
        let known = self.known.lock().unwrap();
        let decisions = self.admission.all_decisions();
        known.iter().all(|(group, known)| {
            keys::allows_replacement(*group, peer, known.peers.get(&peer), &decisions, contacts)
        })
    }

    pub(crate) fn knows_group(&self, group: NodeId) -> bool {
        self.held.lock().unwrap().contains(&group)
    }

    /// A group ID commits to the signed create, including the channel. Never distinguish an
    /// unknown group, a different channel and a group the owner no longer belongs to.
    pub(crate) async fn app_group_admin(
        &self,
        group: NodeId,
        owner: NodeId,
        channel: &pathweft_core::AppChannel,
    ) -> Result<bool> {
        if self.knows_group(group) && !self.known.lock().unwrap().contains_key(&group) {
            // A request can reach us before the background startup read.
            self.warm(owner).await?;
        }
        self.checked_app_group(group, owner, channel)
    }

    pub(crate) fn checked_app_group(
        &self,
        group: NodeId,
        owner: NodeId,
        channel: &pathweft_core::AppChannel,
    ) -> Result<bool> {
        ensure!(self.knows_group(group), "group unavailable to this app");
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .filter(|entry| {
                entry.members.contains(&owner)
                    && entry
                        .title
                        .as_ref()
                        .is_some_and(|(_, signed)| signed == channel)
            })
            .map(|entry| entry.admins.contains(&owner))
            .context("group unavailable to this app")
    }

    /// What a read of an app group may show. Another app reads only a group it is a member of,
    /// exactly as [`Self::app_group_admin`]. The person's own chat (`own_chat`, D-56) may also
    /// read a group of its channel that the person left or was removed from, until the group is
    /// forgotten (D-62): its history stays readable on this device, and nothing can be written.
    pub(crate) async fn app_group_reader(
        &self,
        group: NodeId,
        owner: NodeId,
        channel: &pathweft_core::AppChannel,
        own_chat: bool,
    ) -> Result<GroupReader> {
        if !own_chat {
            let admin = self.app_group_admin(group, owner, channel).await?;
            return Ok(GroupReader {
                member: true,
                admin,
            });
        }
        if self.knows_group(group) && !self.known.lock().unwrap().contains_key(&group) {
            self.warm(owner).await?;
        }
        ensure!(self.knows_group(group), "group unavailable to this app");
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .filter(|entry| {
                entry
                    .title
                    .as_ref()
                    .is_some_and(|(_, signed)| signed == channel)
            })
            .map(|entry| GroupReader {
                member: entry.members.contains(&owner),
                admin: entry.members.contains(&owner) && entry.admins.contains(&owner),
            })
            .context("group unavailable to this app")
    }

    /// Every kept group whose signed create names `channel`, also one the owner has left, and how
    /// many kept groups could not be read (their channel is unknown).
    pub(crate) async fn channel_groups(
        &self,
        owner: NodeId,
        channel: &pathweft_core::AppChannel,
    ) -> Result<(Vec<NodeId>, usize)> {
        self.warm(owner).await?;
        let held = self.held_groups();
        let known = self.known.lock().unwrap();
        let unreadable = held.iter().filter(|id| !known.contains_key(id)).count();
        let groups = held
            .into_iter()
            .filter(|id| {
                let title = known.get(id).and_then(|entry| entry.title.as_ref());
                title.is_some_and(|(_, signed)| signed == channel)
            })
            .collect();
        Ok((groups, unreadable))
    }

    /// Run a local change to an existing app group's companion state. Check before
    /// allocating a lock and again under it, so a leave or forget cannot race the save.
    pub(crate) async fn with_app_group<T>(
        &self,
        group: NodeId,
        owner: NodeId,
        channel: &pathweft_core::AppChannel,
        change: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.app_group_admin(group, owner, channel).await?;
        let _operation = self.operations.read().await;
        let _state = self.state_lock.upgrade().context("node is stopping")?;
        let _group = self.group_lock(group).lock_owned().await;
        self.checked_app_group(group, owner, channel)?;
        change()
    }

    /// Tests only: hold a group's transaction lock, as a long intake would.
    #[cfg(test)]
    pub(crate) async fn hold_group_for_test(
        &self,
        group: NodeId,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.group_lock(group).lock_owned().await
    }

    fn group_lock(&self, id: NodeId) -> Arc<tokio::sync::Mutex<()>> {
        // Keep the registry lock only while obtaining a per-group transaction lock.
        let mut locks = self.locks.lock().unwrap();
        locks.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(id, Arc::downgrade(&lock));
            lock
        }
    }

    pub(crate) fn bind_state_lock(&mut self, lock: &Arc<std::fs::File>) {
        self.state_lock = Arc::downgrade(lock);
    }

    /// Clear group reservations an earlier crash left in the store (E-7 part 2c, step 1). Call it
    /// once, after the node holds its state lock. A reservation whose file exists was a finished
    /// write; one without a file was not, and its leftover temporary file is removed.
    pub(crate) fn reconcile(&self) -> Result<admission::Reconciled> {
        let reconciled = self.admission.reconcile(&self.directory)?;
        // A write of a message store that a crash interrupted left only a temporary file; the
        // store itself is whole (it is replaced by a rename), so only the leftover goes.
        messages_api::discard_temporaries(&self.messages_directory, self.admission.owner())?;
        Ok(reconciled)
    }

    /// Group-only identity lookup (step 2): every group where the owner and `peer` are both
    /// current members, with the full identity, the introducing event and admin, and the owner's
    /// key state for a replacement. It reads what the node remembers of the groups it has
    /// resolved; it needs no file. The decisions are one snapshot taken before the memory is
    /// locked, so the memory lock never waits for the store. Step 3 (traffic with group-only
    /// peers) is its caller; today only the tests use it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn lookup(
        &self,
        owner: NodeId,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> Vec<keys::PeerEntry> {
        let decisions = self.admission.all_decisions();
        let known = self.known.lock().unwrap();
        known
            .iter()
            .filter_map(|(group, known)| {
                let introduction = known
                    .peers
                    .get(&peer)
                    .filter(|_| known.members.contains(&owner))?;
                let own: Vec<_> = decisions
                    .iter()
                    .filter(|decision| decision.group == *group)
                    .cloned()
                    .collect();
                Some(keys::peer_entry(*group, peer, introduction, &own, contacts))
            })
            .collect()
    }

    /// Counts for the node's status: group-file admission and key states, from what the node
    /// remembers (no file is read). The node loads every readable group's key state when it
    /// starts, so `groups_checked` is the number of readable groups; a group that was never
    /// readable is not counted. The decisions are one snapshot and no store lock is taken, so a
    /// status request never waits for a file sync.
    pub(crate) fn status(&self, owner: NodeId, contacts: &HashMap<NodeId, PublicKey>) -> Value {
        let decisions = self.admission.all_decisions();
        let mut by_group: HashMap<NodeId, Vec<Decision>> = HashMap::new();
        for decision in decisions.iter() {
            by_group
                .entry(decision.group)
                .or_default()
                .push(decision.clone());
        }
        let (mut pending, mut approved, mut rejected, mut verified) = (0, 0, 0, 0);
        let mut group_only = BTreeSet::new();
        let checked = {
            let known = self.known.lock().unwrap();
            let none = Vec::new();
            for (group, entry) in known
                .iter()
                .filter(|(_, known)| known.members.contains(&owner))
            {
                let own = by_group.get(group).unwrap_or(&none);
                for (peer, introduction) in entry.peers.iter().filter(|(peer, _)| **peer != owner) {
                    if !contacts.contains_key(peer) {
                        group_only.insert(*peer);
                    }
                    let state = introduction
                        .replaces
                        .map(|old| keys::state_of(own, contacts, *group, old, *peer, introduction));
                    match state {
                        Some(KeyState::Pending) => pending += 1,
                        Some(KeyState::Approved) => approved += 1,
                        Some(KeyState::Rejected) => rejected += 1,
                        Some(KeyState::Verified) => verified += 1,
                        None => {}
                    }
                }
            }
            known.len()
        };
        json!({
            "admission": self.admission.summary(),
            "keys": {
                "pending": pending, "approved": approved, "rejected": rejected,
                "verified": verified, "group_only_peers": group_only.len(),
                "groups_checked": checked,
            },
        })
    }

    /// The owner's group counters for the `group_network` section of the node status (E-7 part 2c,
    /// step 5): group places, pending and closed invitations against their limits, replacement
    /// keys that are pending or rejected, current members with no direct route, copies waiting for
    /// parents and distinct missing event IDs. Every counter comes from the memory the node keeps
    /// of its checked logs, so a request reads no file and takes no store lock, and each group ID
    /// is counted once. `groups_checked` says how many readable groups the counters cover; a group
    /// the node could not read is not in them (its place still counts under `capacity`).
    pub(crate) fn network_status(
        &self,
        owner: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
        view: &ExchangeView,
    ) -> Value {
        let decisions = self.admission.all_decisions();
        let mut by_group: HashMap<NodeId, Vec<Decision>> = HashMap::new();
        for decision in decisions.iter() {
            by_group
                .entry(decision.group)
                .or_default()
                .push(decision.clone());
        }
        let none = Vec::new();
        let (mut pending, mut approved, mut rejected, mut verified) = (0_usize, 0, 0, 0);
        let (mut without_route, mut waiting, mut missing) = (0_usize, 0_usize, 0_usize);
        let checked = {
            let known = self.known.lock().unwrap();
            for (group, entry) in known.iter() {
                waiting += entry.waiting;
                missing += entry.missing;
                if !entry.members.contains(&owner) {
                    continue;
                }
                let own = by_group.get(group).unwrap_or(&none);
                for (peer, introduction) in entry.peers.iter().filter(|(peer, _)| **peer != owner) {
                    if let Some(old) = introduction.replaces {
                        match keys::state_of(own, contacts, *group, old, *peer, introduction) {
                            KeyState::Pending => pending += 1,
                            KeyState::Approved => approved += 1,
                            KeyState::Rejected => rejected += 1,
                            KeyState::Verified => verified += 1,
                        }
                    }
                    without_route += usize::from(
                        view.state(*group, owner, *peer, introduction, own, contacts) == "no_route",
                    );
                }
            }
            known.len()
        };
        json!({
            "capacity": self.admission.capacity(),
            "groups_checked": checked,
            "keys": {"pending": pending, "approved": approved, "rejected": rejected,
                "verified": verified},
            "members_without_route": without_route,
            "waiting": waiting,
            "missing": missing,
        })
    }

    /// Load the key state of every readable group into memory (D-28 question 7). The node runs
    /// this once at start-up on a background task. The work runs on a blocking thread, one file at
    /// a time, and takes no group lock: a group the node resolved in the meantime is left as it
    /// is, and a save that lands during the read replaces what was loaded. A file that cannot be
    /// read is skipped. Returns how many groups were loaded by this call.
    pub(crate) async fn warm(&self, owner: NodeId) -> Result<usize> {
        if self.public_relay {
            return Ok(0);
        }
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        let (directory, known) = (self.directory.clone(), self.known.clone());
        let held: Vec<NodeId> = self.held.lock().unwrap().iter().copied().collect();
        tokio::task::spawn_blocking(move || {
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let mut loaded = 0;
            for id in held {
                if matches!(fill_known(&directory, owner, &known, id), Ok(true)) {
                    loaded += 1;
                }
            }
            Ok(loaded)
        })
        .await?
    }

    /// The owner forgets a group (D-28 question 5): the group file, its saved decisions and its
    /// reservation marks are deleted and its place is free. Only the owner socket reaches this; no
    /// network payload can. It works on a public relay too, so a node that used to keep groups can
    /// be turned into a relay (the relay still refuses to start over any group state that is left).
    ///
    /// After a bounded wait for the group's lock, a busy group is refused. The number note
    /// precedes removal of the outbox, then the history files, then the decisions. A second
    /// `forget` can finish an interrupted cleanup. An unreadable group file can be forgotten
    /// like any other. Returns the group and how many files the node still keeps.
    pub(crate) async fn forget<T: Send + 'static>(
        &self,
        owner: NodeId,
        group: NodeId,
        clear_routes: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<(Value, T)> {
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        let guard = {
            let mut attempt = 0;
            loop {
                match self.group_lock(group).try_lock_owned() {
                    Ok(guard) => break guard,
                    Err(_) if attempt < 100 => {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                    }
                    Err(_) => {
                        return Err(anyhow::anyhow!(
                            "an operation on this group is running; ask again when it has finished"
                        ));
                    }
                }
            }
        };
        let (directory, known, held, owed) = (
            self.directory.clone(),
            self.known.clone(),
            self.held.clone(),
            self.owed.clone(),
        );
        let messages_directory = self.messages_directory.clone();
        let admission = Arc::clone(&self.admission);
        let message_limits = self.message_limits;
        let outboxes = Arc::clone(&self.message_outboxes);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            ensure!(
                !admission.holds_invitation(group),
                "Accept or decline the invitation to this group first."
            );
            let path = directory.join(format!("{group}.json"));
            let file = match std::fs::symlink_metadata(&path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            };
            ensure!(
                file || held.lock().unwrap().contains(&group) || admission.has_marks(group),
                "unknown group"
            );
            // D-43: remember the last message number used here, so a re-join numbers above it.
            // A store that cannot be read leaves no note, and the forget still goes ahead (the
            // owner's way out of a damaged store); the answer says the note was skipped.
            let opened = messages::MessageStore::open(
                &messages_directory.join(messages::file_name(group)),
                owner,
                group,
                message_limits,
            );
            let note_skipped = opened.is_err();
            let last_seq = opened.map_or(0, |store| {
                // A missing history opens as empty. A surviving outbox may
                // still prove a higher local number than the old forget note.
                let queued = outboxes
                    .lock()
                    .unwrap()
                    .get(group)
                    .map_or(0, message_outbox::GroupOutbox::last_local_number);
                queued.max(store.next_seq() - 1)
            });
            admission.note_message_number(group, last_seq)?;
            // No live copy may outlast the history authorizing it or the proof
            // of its retraction. A failed removal must leave both files intact.
            outboxes.lock().unwrap().remove_group(group)?;
            if file {
                storage::remove_private_state(&path, owner, STATE_BYTES)?;
            }
            // The message store goes with the group, under the same lock. A store left without
            // its membership file is removed here too.
            if messages_directory.exists() {
                storage::remove_private_state(
                    &messages_directory.join(messages::file_name(group)),
                    owner,
                    messages::MAX_STORE_BYTES,
                )?;
            }
            known.lock().unwrap().remove(&group);
            let cleared = clear_routes()?;
            if let Some(set) = owed.lock().unwrap().as_mut() {
                set.remove(&group);
            }
            let decisions = admission.forget(group)?;
            let files = held.lock().unwrap().len();
            Ok((
                json!({"group":group,"forgotten":true,"decisions_removed":decisions,"files":files,
                    "message_number_note_skipped":note_skipped}),
                cleared,
            ))
        })
        .await?
    }

    #[cfg(test)]
    pub(crate) async fn hold_operations_for_test(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.operations.write().await
    }

    pub(crate) async fn drain_operations(&self) {
        // An aborted async handler cannot abort a blocking transaction already writing a log.
        // Shutdown waits for those transactions before releasing the node's state lock.
        let _drained = self.operations.write().await;
    }

    /// `blocked` says whether the owner has blocked a contact. It is asked again after the group's
    /// lock is taken and before anything is read or written, so a block that lands while a payload
    /// waits for the lock still stops it.
    pub(crate) async fn request(
        &self,
        identity: Arc<Identity>,
        contacts: Arc<RwLock<HashMap<NodeId, PublicKey>>>,
        group: Option<NodeId>,
        operation: Operation,
        blocked: impl Fn(&NodeId) -> bool,
        emit: impl Fn(&str, Value) + Send + 'static,
    ) -> Result<Value> {
        // A public relay keeps no personal groups: nothing below runs, nothing is written.
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        // The signed create determines its own group ID, so the channel must
        // be known before taking the group lock. Authorize again at commit.
        let (operation, app_create) = match operation {
            Operation::AppCreate { name, pass, apps } => {
                let channel = apps.lock().unwrap().groups_grant(&pass)?.channel.clone();
                (
                    Operation::Create {
                        name,
                        channel: channel.clone(),
                    },
                    Some((apps, pass, channel)),
                )
            }
            other => (other, None),
        };
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        let signed_create = if let Operation::Create { name, channel } = &operation {
            let body = EventBody::Create {
                name: name.clone(),
                channel: channel.clone(),
                creator_identity: identity.public_key(),
                nonce: pathweft_core::random_secret()[..16].try_into().unwrap(),
            };
            Some(Event::sign(&identity, [0; 32], &[], body)?)
        } else {
            None
        };
        let group = signed_create
            .as_ref()
            .map(|event| hex::encode(event.id()).parse())
            .transpose()?
            .or(group);
        let directory = self.directory.clone();
        // A network payload for a group this node does not hold costs nothing: no lock, no thread
        // and no file access. The same goes for the internal operations that name a group.
        if let Some(id) = group
            && matches!(
                operation,
                Operation::NetworkEvents { .. }
                    | Operation::NetworkHave { .. }
                    | Operation::Summary { .. }
                    | Operation::Owed
                    | Operation::Settle { .. }
            )
            && !self.held.lock().unwrap().contains(&id)
        {
            return Ok(json!({"drop":"unknown_group"}));
        }
        // A repair import never starts a group: an unknown group ID is an error before any lock,
        // thread or file work.
        if let (Some(id), Operation::RepairImport { .. }) = (group, &operation) {
            ensure!(self.held.lock().unwrap().contains(&id), "unknown group");
        }
        // Network payloads are charged in memory before anything is read. The summary the answer
        // pass re-checks is not charged again. Event batches and summaries are charged to
        // separate allowances.
        if let Some(group) = group {
            let gate = match &operation {
                Operation::NetworkEvents { sender, .. } => Some((&self.gate, *sender)),
                Operation::NetworkHave {
                    sender,
                    answer: false,
                    ..
                } => Some((&self.have_gate, *sender)),
                _ => None,
            };
            if let Some((gate, sender)) = gate
                && !gate.admit(group, sender)
            {
                return Ok(json!({"drop":"rate_limit"}));
            }
        }
        // `group keys GROUP` reads that group's file when its key state is not in memory yet, so a
        // save in progress for the same group finishes first.
        let lock_target = group.or(match &operation {
            Operation::Keys { group, .. } => *group,
            _ => None,
        });
        let lock = lock_target.map(|id| self.group_lock(id));
        #[cfg(test)]
        self.lock_waits.fetch_add(1, Ordering::Relaxed);
        let guard = match lock {
            Some(lock) => Some(lock.lock_owned().await),
            None => None,
        };
        // The owner may have blocked the sender while this request waited for the lock. Nothing is
        // read, resolved or written for a blocked sender.
        match &operation {
            Operation::NetworkEvents { sender, .. } | Operation::NetworkHave { sender, .. }
                if blocked(sender) =>
            {
                return Ok(json!({"drop":"blocked"}));
            }
            Operation::InvitePublish { recipient, .. }
            | Operation::InviteConfirmation { recipient, .. }
            | Operation::InviteRevoke { recipient, .. }
                if blocked(&recipient.node_id()) =>
            {
                bail!("contact is blocked");
            }
            Operation::InviteJoin { inviter, .. } if blocked(inviter) => {
                bail!("contact is blocked");
            }
            Operation::Ingest { sender, .. } if blocked(sender) => {
                bail!("contact is blocked");
            }
            _ => {}
        }
        // Pre-filter on the remembered membership, under the group's lock so that no change is
        // half done. A sender that cannot be known is dropped before the file is read; one that
        // might be goes on to the exact checks.
        // Only current pairs announce. On receipt either side may instead be removed:
        // the member answers with removal ancestry (D-65), the removed node listens for
        // a return (D-81). Both exceptions require a pinned contact in the exact check.
        if let Some(group) = group {
            let owner = identity.id();
            let possible = match (&operation, self.known.lock().unwrap().get(&group)) {
                (Operation::NetworkEvents { sender, .. }, Some(known)) => {
                    known.members.contains(sender) || known.introduced.contains(sender)
                }
                (Operation::NetworkHave { sender: peer, .. }, Some(known)) => {
                    known.members.contains(&owner)
                        && (known.members.contains(peer) || known.removed.contains(peer))
                        || known.last_exit_removed.contains(&owner) && known.members.contains(peer)
                }
                (Operation::Summary { peer }, Some(known)) => {
                    known.members.contains(peer) && known.members.contains(&owner)
                }
                _ => true,
            };
            if !possible {
                return Ok(json!({"drop":"non_member"}));
            }
        }
        #[cfg(test)]
        self.blocking.fetch_add(1, Ordering::Relaxed);
        let start = self.start;
        let started = self.started;
        let (known_groups, held_groups, owed_groups, resolves) = (
            self.known.clone(),
            self.held.clone(),
            self.owed.clone(),
            self.resolves.clone(),
        );
        let admission = Arc::clone(&self.admission);
        // The block list is asked after the blocking thread returns, so these results come back
        // unpaged: the rows are annotated first and the pages are cut from the annotated rows, so
        // no page can outgrow the control frame by the fields added afterwards.
        let paged = match &operation {
            Operation::Keys { .. } => Some("keys"),
            Operation::Show { .. } | Operation::ShowNetwork { .. } => Some("reports"),
            Operation::AppStatus { .. } => Some("groups"),
            _ => None,
        };
        // The app status never asks the block list about anything: its reply cannot depend on it.
        let annotate = (paged.is_some() && !matches!(operation, Operation::AppStatus { .. }))
            || matches!(operation, Operation::KeyDecision { .. });
        let mut result = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            // No reservation, file or event may escape a revoke that won
            // the race. Keep the grant until the log and membership agree.
            let create_grant = if let Some((apps, pass, channel)) = &app_create {
                let registry = apps.lock().unwrap();
                ensure!(
                    registry.groups_grant(pass)?.channel == channel,
                    crate::APP_NO_GROUPS_PERMISSION
                );
                Some(registry)
            } else {
                None
            };
            // Two different groups may create this directory concurrently.
            if let Err(error) = storage::private_directory(&directory) {
                if !directory.exists() {
                    return Err(error);
                }
                storage::private_directory(&directory)?;
            }
            let now = Now {
                wall: crate::outbox::now_ms()
                    .ok()
                    .filter(|wall| *wall >= crate::sessions::CLOCK_SET_MS),
                start,
                elapsed: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
            };
            if let Operation::List { start } = operation {
                return list(
                    &directory,
                    &identity,
                    &contacts,
                    &admission,
                    start,
                    now,
                    &emit,
                );
            }
            if let Operation::Keys { group, start } = operation {
                return key_rows(
                    &directory,
                    &identity,
                    &contacts,
                    &admission,
                    &known_groups,
                    group,
                    start,
                    &emit,
                );
            }
            if let Operation::AppStatus { channel, start } = &operation {
                return app_status_rows(
                    &directory,
                    &identity,
                    &contacts,
                    &admission,
                    &known_groups,
                    channel,
                    *start,
                );
            }
            if let Operation::NetworkGroups { idle_only } = operation {
                let mut ids = Vec::new();
                for entry in std::fs::read_dir(&directory)? {
                    let entry = entry?;
                    let path = entry.path();
                    if group_file_id(&path).is_none() {
                        continue;
                    }
                    if idle_only
                        && !entry
                            .metadata()?
                            .modified()?
                            .elapsed()
                            .is_ok_and(|age| age.as_millis() > u128::from(MAX_WAIT_MS))
                    {
                        continue;
                    }
                    if let Some(id) = group_file_id(&path) {
                        ids.push(id);
                    }
                }
                // Fill the membership memory of every group the node has not looked at yet, so
                // a group is announced only to current members.
                for id in &ids {
                    let _ = fill_known(&directory, identity.id(), &known_groups, *id);
                }
                return Ok(json!(ids));
            }
            if let Operation::OwedGroups = operation {
                let mut owed = owed_groups.lock().unwrap();
                if owed.is_none() {
                    let mut found = BTreeSet::new();
                    for id in held_groups.lock().unwrap().iter() {
                        let path = directory.join(format!("{id}.json"));
                        if let Ok(Some(file)) =
                            storage::read_private_json::<GroupFile>(&path, STATE_BYTES)
                            && !file.owed.is_empty()
                        {
                            found.insert(*id);
                        }
                    }
                    *owed = Some(found);
                }
                return Ok(json!(owed.as_ref().unwrap()));
            }
            let group = group.context("group id required")?;
            let path = directory.join(format!("{group}.json"));
            let file: Option<GroupFile> = storage::read_private_json(&path, STATE_BYTES)?;
            if file.is_none()
                && matches!(
                    operation,
                    Operation::NetworkEvents { .. }
                        | Operation::NetworkHave { .. }
                        | Operation::Summary { .. }
                        | Operation::Owed
                        | Operation::Settle { .. }
                )
            {
                return Ok(json!({"drop":"unknown_group"}));
            }
            if let Operation::Ingest { sender, events } = &operation {
                ensure!(
                    (1..=MAX_BATCH).contains(&events.len()),
                    "provide one to three event copies"
                );
                check_rate(file.as_ref().and_then(|file| file.rates.get(sender)), now)?;
            }
            if let Operation::RepairImport { events } = &operation {
                ensure!(
                    (1..=MAX_BATCH).contains(&events.len()),
                    "provide one to three event copies"
                );
                ensure!(file.is_some(), "unknown group");
                check_rate(
                    file.as_ref().and_then(|file| file.rates.get(&identity.id())),
                    now,
                )?;
            }
            if let Operation::NetworkEvents { sender, .. } = &operation
                && let Err(error) =
                    check_rate(file.as_ref().and_then(|file| file.rates.get(sender)), now)
            {
                return Ok(json!({"drop":rate_reason(&error)}));
            }
            let existed = file.is_some();
            let mut log = Group::load(file, identity.id(), group)?;
            if let Operation::Ingest { events, .. } = &operation
                && !log.held.contains_key(group.as_bytes())
            {
                require_create(group, &events[0])?;
            }
            // A new group ID takes a place under the group-file limit before anything is
            // written, with the check and the reservation as one step. It is given back on every
            // path that does not save the file.
            let mut reservation = None;
            if !existed {
                let kind = match &operation {
                    Operation::Create { .. } => Some(Reserved::Create),
                    Operation::Ingest { .. } => Some(Reserved::Ingest),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let reserved = admission.reserve(group, kind);
                    reservation = Some(if create_grant.is_some() {
                        // Detailed capacity and repair information belongs to the owner.
                        reserved.context("could not reserve a group")?
                    } else {
                        reserved?
                    });
                }
            }
            if let Operation::Export { start } = operation {
                ensure!(log.held.contains_key(group.as_bytes()), "unknown group");
                log.expire_waiting(now);
                if log.dirty {
                    log.save(&path, identity.id(), group)?;
                    // The memory is built from the resolved log, and this arm runs before the
                    // log is resolved: resolve first, so the memory is never filled from nothing.
                    log.recompute(*group.as_bytes());
                    remember_known(&known_groups, group, &log);
                }
                let events = export_order(&log)
                    .into_iter()
                    .map(|event| json!(hex::encode(event.wire())));
                return page(json!({"group":group}), "events", events, start);
            }
            // Owed marks: they need the held events only, not the resolved log.
            if let Operation::Settle { peers, events } = &operation {
                let settled: BTreeSet<String> = events.iter().cloned().collect();
                for peer in peers {
                    if let Some(ids) = log.owed.get_mut(peer) {
                        let before = ids.len();
                        ids.retain(|id| !settled.contains(&hex::encode(id)));
                        if ids.len() != before {
                            log.dirty = true;
                        }
                        if ids.is_empty() {
                            log.owed.remove(peer);
                        }
                    }
                }
                if log.dirty {
                    log.save(&path, identity.id(), group)?;
                }
                note_owed(&owed_groups, group, &log);
                return Ok(json!({}));
            }
            if let Operation::Owed = operation {
                // A removal passed on to the removed member (E-70) goes out only while it still
                // holds: the removal is accepted and the member is not back in the group. If
                // they were added again, or the removal lost a conflict, the lone copy would make
                // them count themselves out of a group they belong to, with no way to ask for
                // what put them back (as `check_removal_retry` for the admin's own notice).
                let removing = |peer: &NodeId, id: &EventId, held: &BTreeMap<EventId, Held>| {
                    held.get(id).is_some_and(|held| {
                        matches!(held.event.body(), EventBody::Remove(target) if target == peer)
                    })
                };
                let stale: BTreeSet<(NodeId, EventId)> = if log
                    .owed
                    .iter()
                    .any(|(peer, ids)| ids.iter().any(|id| removing(peer, id, &log.held)))
                {
                    resolves.fetch_add(1, Ordering::Relaxed);
                    log.recompute(*group.as_bytes());
                    log.owed
                        .iter()
                        .flat_map(|(peer, ids)| ids.iter().map(move |id| (*peer, *id)))
                        .filter(|(peer, id)| {
                            removing(peer, id, &log.held) && !log.removals_of(*peer).contains(id)
                        })
                        .collect()
                } else {
                    BTreeSet::new()
                };
                let held = &log.held;
                let before = log.owed.clone();
                {
                    let pinned = contacts.read().unwrap();
                    log.owed.retain(|peer, ids| {
                        ids.retain(|id| held.contains_key(id) && !stale.contains(&(*peer, *id)));
                        pinned.contains_key(peer) && !ids.is_empty()
                    });
                }
                if log.owed != before {
                    log.dirty = true;
                    log.save(&path, identity.id(), group)?;
                }
                note_owed(&owed_groups, group, &log);
                let order = export_order(&log);
                let peers: BTreeMap<NodeId, Vec<Value>> = log
                    .owed
                    .iter()
                    .map(|(peer, ids)| {
                        (
                            *peer,
                            order
                                .iter()
                                .filter(|event| ids.contains(&event.id()))
                                .map(|event| {
                                    json!({"id":hex::encode(event.id()),
                                        "removal": matches!(event.body(), EventBody::Remove(target) if target == peer),
                                        "wire":URL_SAFE_NO_PAD.encode(event.wire())})
                                })
                                .collect(),
                        )
                    })
                    .collect();
                return Ok(json!({"peers":peers}));
            }
            resolves.fetch_add(1, Ordering::Relaxed);
            log.recompute(*group.as_bytes());
            // The log as saved: the same members and introductions as the file holds.
            if existed {
                remember_known(&known_groups, group, &log);
            }
            // A repair import needs a readable log whose own create event the rules accepted.
            // A pending invitation alone is not a group file, so it never passes.
            if matches!(operation, Operation::RepairImport { .. }) {
                ensure!(
                    existed && log.resolution.accepted.contains(group.as_bytes()),
                    "the group has no accepted create event"
                );
            }
            if let Operation::NetworkEvents { sender, .. }
            | Operation::NetworkHave { sender, .. } = &operation
                && !keys::allows_replacement(
                    group,
                    *sender,
                    log.known_introduction(*sender).as_ref(),
                    &admission.all_decisions(),
                    &contacts.read().unwrap(),
                )
            {
                return Ok(json!({"drop":"replacement_key"}));
            }
            if let Operation::InviteStage { recipient, label } = operation {
                return invitations::stage(group, &log, &identity, recipient, label);
            }
            if let Operation::InviteConfirmation { recipient, add } = operation {
                // A lost confirmation can be answered from the log, without ever publishing
                // an old add again or keeping a second copy of its signature in the stage.
                let current = log.resolution.members.get(&recipient.node_id());
                if !log.resolution.admins.contains(&identity.id())
                    || !current.is_some_and(|member| member.event == add && member.identity == recipient)
                {
                    return Ok(json!({"stale":true}));
                }
                let signed = &log.held[&add].event;
                ensure!(signed.author() == identity.id(), "add belongs to another inviter");
                return Ok(json!({"signed_add":hex::encode(signed.wire())}));
            }
            if let Operation::InvitePreview { inviter, proof, add, message } = operation {
                if !existed { return Ok(json!({})); }
                return Ok(invitations::retained_preview(group, &log, inviter, identity.public_key(), add, &message, &proof)
                    .unwrap_or_else(|_| json!({"reason":"retained_history_conflicts"})));
            }
            if let Operation::Show { .. } | Operation::ShowNetwork { .. } = &operation {
                let (start, network) = match operation {
                    Operation::Show { start } => (start, None),
                    Operation::ShowNetwork { start, view } => (start, Some(view)),
                    _ => unreachable!(),
                };
                ensure!(log.held.contains_key(group.as_bytes()), "unknown group");
                log.expire_waiting(now);
                if log.dirty {
                    log.save(&path, identity.id(), group)?;
                    remember_known(&known_groups, group, &log);
                }
                let rows = reports::diagnostics(&log.resolution, &BTreeSet::new());
                let decisions = admission.decisions(group);
                let pinned = contacts.read().unwrap().clone();
                let view = KeyView {
                    owner: identity.id(),
                    owner_key: identity.public_key(),
                    decisions: &decisions,
                    contacts: &pinned,
                };
                let mut shown = show(group, identity.id(), &log, &rows, &view, network.as_deref(), start)?;
                shown["capacity"] = admission.capacity();
                return Ok(shown);
            }
            if let Operation::KeyDecision {
                old,
                new,
                event,
                approve,
            } = &operation
            {
                let event = keys::parse_event(event)?;
                let introduction =
                    keys::check_introduction(group, identity.id(), &log, *old, *new, &event)?;
                admission.decide(Decision {
                    group,
                    old: *old,
                    new: *new,
                    event: event.clone(),
                    outcome: if *approve {
                        Outcome::Approved
                    } else {
                        Outcome::Rejected
                    },
                })?;
                // The decision is saved: now it may be reported.
                emit(
                    if *approve {
                        "key_change_approved"
                    } else {
                        "key_change_rejected"
                    },
                    json!({"group":group,"old":old,"new":new,"event":event}),
                );
                let decisions = admission.decisions(group);
                let pinned = contacts.read().unwrap().clone();
                let view = KeyView {
                    owner: identity.id(),
                    owner_key: identity.public_key(),
                    decisions: &decisions,
                    contacts: &pinned,
                };
                return Ok(json!({
                    "key": keys::current_row(
                        group,
                        &known_for(&log, None),
                        &view,
                        *new,
                        &introduction,
                        *old,
                    ),
                }));
            }
            match &operation {
                Operation::Summary { peer } => {
                    if !log.current_pair(identity.id(), *peer) {
                        return Ok(json!({"drop":"non_member"}));
                    }
                    return Ok(json!({"have":log.summary(group)}));
                }
                Operation::NetworkHave {
                    sender,
                    summary,
                    answer,
                } => {
                    // E-70 (D-65): a removed peer, still counting itself a member, asks with its
                    // usual summary. A current member answers it only from its own removals and
                    // what they cite, so it can check them and learns nothing written later, and
                    // only when the peer is a pinned contact here (the node's own checks keep
                    // others out today; this one does not rely on them).
                    // D-81: a removed owner answers a pinned member in full, including
                    // its own summary when the member names tips it lacks.
                    let listening = log.resolution.members.contains_key(sender)
                        && !log.resolution.members.contains_key(&identity.id())
                        && log.last_exit_removed().contains(&identity.id())
                        && contacts.read().unwrap().contains_key(sender);
                    let removal = if log.current_pair(identity.id(), *sender) || listening {
                        None
                    } else {
                        let removals = log.removals_of(*sender);
                        if removals.is_empty()
                            || !log.resolution.members.contains_key(&identity.id())
                            || !contacts.read().unwrap().contains_key(sender)
                        {
                            return Ok(json!({"drop":"non_member"}));
                        }
                        Some((log.removal_ancestry(&removals), removals))
                    };
                    let mut rate = log.rates.get(sender).cloned().unwrap_or_default();
                    rate.refresh(now);
                    if rate.ignored_since.is_some() {
                        return Ok(json!({"drop":"contact_ignored"}));
                    }
                    if summary.validate().is_err() {
                        rate.malformed(now);
                        log.rates.retain(|peer, _| {
                            *peer == identity.id() || contacts.read().unwrap().contains_key(peer)
                        });
                        // Idle rows are pruned first; at the cap the owner's repair row gives way,
                        // and only then is a sender with no row left unrecorded (see `intake_for`).
                        if log.room_for_rate(*sender, identity.id(), now) {
                            log.rates.insert(*sender, rate);
                        }
                        log.save(&path, identity.id(), group)?;
                        return Ok(json!({"drop":"bad_summary"}));
                    }
                    if *answer {
                        let only = removal.as_ref().map(|(only, _)| only);
                        let removes = removal
                            .as_ref()
                            .map(|(_, removes)| removes.as_slice())
                            .unwrap_or_default();
                        return Ok(log.answer(group, summary, only, removes));
                    }
                    // A removed peer is never "equal": an equal log would be acknowledged with
                    // this node's own summary, whose tips can name events after the removal.
                    return Ok(json!({"equal":removal.is_none()
                        && same_log(&log.summary(group), summary)}));
                }
                Operation::NetworkEvents { sender, .. } if !log.knows_member(*sender) => {
                    return Ok(json!({"drop":"non_member"}));
                }
                _ => {}
            }
            let before = log.resolution.clone();
            let previous_gaps = log.gaps();
            let mut replacement = None;
            let (value, dropped) = match operation {
                Operation::InviteJoin { proof, add, signed_add, .. } => {
                    ensure!(admission.invitation_groups().contains(&group), "invitation reservation is missing");
                    use invitations::Join;
                    match invitations::join(group, &mut log, proof, add, *signed_add, identity.public_key())? {
                        Join::Stale => return Ok(json!({"stale":true})),
                        Join::Full => return Ok(json!({"reason":"group_store_full"})),
                        Join::AlreadyMember => return Ok(json!({"reason":"already_member"})),
                        Join::Joined => {}
                    }
                    if !existed {
                        // A first join establishes a baseline. Its entire proof is history.
                        log.save(&path, identity.id(), group)?;
                        held_groups.lock().unwrap().insert(group);
                        remember_known(&known_groups, group, &log);
                        note_owed(&owed_groups, group, &log);
                        return Ok(json!({"group":group,"joined":true}));
                    }
                    (json!({"group":group,"joined":true}), Vec::new())
                }
                Operation::NetworkEvents { sender, events } => {
                    let removed_before = log.removed_members();
                    let wire = serde_json::to_vec(&GroupEvents {
                        group_id: group,
                        events,
                    })?;
                    // A sender with no row while every row is active is dropped like a sender
                    // over the rate limit; nothing is saved.
                    let intake = match log.intake_for(group, sender, identity.id(), now, &wire) {
                        Err(error) if error.to_string() == ROW_CAP_ERROR => {
                            return Ok(json!({"drop":"rate_limit"}));
                        }
                        other => other?,
                    };
                    let drops: Vec<_> = intake
                        .verdicts
                        .iter()
                        .filter(|v| {
                            matches!(v.verdict, "malformed" | "refused")
                                || matches!(
                                    v.reason,
                                    Some("wrong_group" | "bad_signature" | "store_full")
                                )
                        })
                        .map(|v| v.reason.unwrap_or(v.verdict))
                        .collect();
                    let progress = intake.verdicts.iter().any(|v| {
                        matches!(v.verdict, "accepted" | "rejected" | "invalid")
                            && !matches!(v.reason, Some("wrong_group" | "bad_signature"))
                    });
                    // A page that held only copies the node already had still asks for the next
                    // page: the answer's page cursor moves on even though the log did not change.
                    let repeat = intake.verdicts.iter().any(|v| v.verdict == "duplicate");
                    let last = intake.verdicts.iter().rev().find_map(|v| v.id.clone());
                    // E-70 (D-65): a removal this batch brought is owed to the removed member if
                    // they are a contact here; the mark is saved with the log below.
                    let pinned = contacts.read().unwrap();
                    let pass_on =
                        log.pass_on_removals(&before, identity.id(), sender, &intake.verdicts, &pinned);
                    // Compare resolved states across the whole batch. A late conflict can
                    // restore membership without an add, and a second removal can undo one.
                    let returned: Vec<_> = removed_before.into_iter()
                        .filter(|peer| log.current_pair(identity.id(), *peer) && pinned.contains_key(peer))
                        .collect();
                    (
                        json!({"drops": drops, "receipt": drops.is_empty(), "last": last,
                            "announce": log.current_pair(identity.id(), sender)
                                && (progress || repeat || !log.gaps().is_empty()),
                            "pass_on": pass_on, "returned": returned}),
                        intake.dropped,
                    )
                }
                Operation::Ingest { sender, events } => {
                    let events = events
                        .iter()
                        .map(|wire| {
                            hex::decode(wire)
                                .map(|raw| URL_SAFE_NO_PAD.encode(raw))
                                .context("invalid event hex")
                        })
                        .collect::<Result<_>>()?;
                    let wire = serde_json::to_vec(&GroupEvents {
                        group_id: group,
                        events,
                    })?;
                    let intake = log.intake_for(group, sender, identity.id(), now, &wire)?;
                    (
                        json!({"group":group,"verdicts":intake.verdicts}),
                        intake.dropped,
                    )
                }
                Operation::RepairImport { events } => {
                    // A copy that is not hexadecimal becomes a malformed copy of its own (it is
                    // charged and reported), and the other copies of the batch are still handled.
                    let events: Vec<String> = events
                        .iter()
                        .map(|wire| {
                            hex::decode(wire)
                                .map(|raw| URL_SAFE_NO_PAD.encode(raw))
                                .unwrap_or_else(|_| "*".to_owned())
                        })
                        .collect();
                    let wire = serde_json::to_vec(&GroupEvents {
                        group_id: group,
                        events,
                    })?;
                    // The local owner is the supplier: batches, malformed copies and waiting
                    // copies are charged to the owner's own row under the usual bounds.
                    let intake = log.intake_for(group, identity.id(), identity.id(), now, &wire)?;
                    (
                        json!({"group":group,"verdicts":intake.verdicts,
                            "waiting":log.waiting.len(),"missing":log.gaps().len()}),
                        intake.dropped,
                    )
                }
                operation => {
                    log.expire_waiting(now);
                    let events = match operation {
                        Operation::Create { .. } => {
                            let event = signed_create.context("missing signed creation")?;
                            log.append_local(*group.as_bytes(), &event)?;
                            vec![event]
                        }
                        Operation::Write(body) => {
                            ensure!(
                                log.resolution.accepted.contains(group.as_bytes()),
                                "unknown group"
                            );
                            let members = &log.resolution.members;
                            let author = members
                                .get(&identity.id())
                                .context("you are not a group member")?;
                            if !matches!(body, EventBody::Leave) {
                                ensure!(
                                    author.role == Role::Admin,
                                    "you are not a group admin"
                                );
                            }
                            let event = Event::sign(
                                &identity,
                                *group.as_bytes(),
                                &log.resolution
                                    .next_parents(log.held.values().map(|entry| &entry.event)),
                                body,
                            )?;
                            log.append_local(*group.as_bytes(), &event)?;
                            vec![event]
                        }
                        Operation::InviteLeave { wire } => {
                            let leave = Event::decode(&hex::decode(wire)?)?;
                            ensure!(leave.group_id() == *group.as_bytes() && leave.author() == identity.id()
                                && matches!(leave.body(), EventBody::Leave) && leave.verify(&identity.public_key()),
                                "invalid local invitation leave");
                            if !log.resolution.members.contains_key(&identity.id()) {
                                return Ok(json!({"group":group,"left":true}));
                            }
                            log.append_local(*group.as_bytes(), &leave)?;
                            ensure!(!log.resolution.members.contains_key(&identity.id()), "another admin must help the invited member leave");
                            vec![leave]
                        }
                        Operation::InviteRevoke { recipient, add, leave } => {
                            match invitations::revoke(group, &mut log, recipient, add, leave)? {
                                invitations::Revocation::Closed => {
                                    return Ok(json!({"group":group,"declined":true}));
                                }
                                invitations::Revocation::NeedsAdmin => {
                                    return Ok(json!({"group":group,"needs_admin":true}));
                                }
                                invitations::Revocation::Leave(event) => vec![*event],
                            }
                        }
                        Operation::InvitePublish { recipient, wire } => {
                            match invitations::publish(group, &mut log, identity.public_key(), recipient, &wire) {
                                Ok(Some(add)) => vec![add],
                                Ok(None) => return Ok(json!({"group":group,"published":true})),
                                Err(_) => return Ok(json!({"group":group,"stale":true})),
                            }
                        }
                        Operation::Replace { old, new } => {
                            let events =
                                log.replace_member(*group.as_bytes(), &identity, old, new)?;
                            replacement = Some(Decision {
                                group,
                                old,
                                new: new.node_id(),
                                event: hex::encode(events[1].id()),
                                outcome: Outcome::Approved,
                            });
                            events
                        }
                        _ => unreachable!(),
                    };
                    let mut intake = Intake::default();
                    log.drain(*group.as_bytes(), identity.id(), now, &mut intake);
                    let ids: Vec<_> = events.iter().map(Event::id).collect();
                    let encoded: Vec<_> = ids.iter().map(hex::encode).collect();
                    let mut value = if let [id] = encoded.as_slice() {
                        json!({"group":group,"event":id})
                    } else {
                        ensure!(
                            ids.iter().all(|id| log.resolution.accepted.contains(id)),
                            "group replacement did not resolve"
                        );
                        json!({"group":group,"events":encoded})
                    };
                    if ids.as_slice() != [*group.as_bytes()] {
                        let recipients: BTreeSet<_> = before
                            .members
                            .keys()
                            .chain(log.resolution.members.keys())
                            .copied()
                            .filter(|peer| *peer != identity.id())
                            .collect();
                        // Every pinned recipient is owed the event until a copy is queued. The
                        // mark is saved with the log, so a crash between the save and the
                        // sending cannot lose the publication.
                        {
                            let pinned = contacts.read().unwrap();
                            for peer in recipients.iter().filter(|peer| pinned.contains_key(peer)) {
                                for id in &ids {
                                    log.owe(*peer, *id);
                                }
                            }
                        }
                        // Members this change removes. A removed group-only member gets one
                        // removal notice over a link they already proved (D-32); a pinned
                        // contact gets theirs through the outbox and the owed mark above.
                        let removed: Vec<NodeId> = before
                            .members
                            .keys()
                            .filter(|peer| {
                                **peer != identity.id()
                                    && !log.resolution.members.contains_key(*peer)
                            })
                            .copied()
                            .collect();
                        value["publish"] = json!({"recipients":recipients,
                            "removed":removed,
                            "events":encoded,
                            "payload":Payload::GroupEvents { group_id:group,
                                events:events.iter().map(|event| URL_SAFE_NO_PAD.encode(event.wire())).collect() }});
                    }
                    (value, intake.dropped)
                }
            };
            {
                let pinned = contacts.read().unwrap();
                // The owner's own row is the supplier row of a repair import.
                log.rates
                    .retain(|sender, _| pinned.contains_key(sender) || *sender == identity.id());
            }
            let gaps = log.gaps();
            let changes = if before == log.resolution && previous_gaps == gaps {
                Vec::new()
            } else {
                let trigger =
                    (log.change_authors.len() == 1).then(|| *log.change_authors.first().unwrap());
                reports::changes(
                    group,
                    &before,
                    &log.resolution,
                    &reports::rows(&before, &previous_gaps),
                    &reports::rows(&log.resolution, &gaps),
                    trigger,
                )
            };
            let saved = log.dirty;
            if let Some(decision) = &replacement {
                keys::check_introduction(
                    group,
                    identity.id(),
                    &log,
                    decision.old,
                    decision.new,
                    &decision.event,
                )?;
                admission.decide_then(decision.clone(), || log.save(&path, identity.id(), group))?;
            } else if saved {
                log.save(&path, identity.id(), group)?;
            }
            // Only a saved log updates what the node remembers about its members. A failed save
            // returned above and leaves the memory as the file last had it. A new group ID
            // becomes a kept file only when its file was saved; otherwise the reservation is
            // given back when it drops.
            if let Some(reservation) = reservation.take()
                && saved
            {
                reservation.commit();
            }
            if existed || saved {
                held_groups.lock().unwrap().insert(group);
                remember_known(&known_groups, group, &log);
                note_owed(&owed_groups, group, &log);
            }
            drop(create_grant);
            // An introduction the owner has already settled (a saved decision, or a pinned contact
            // with exactly that identity) is not asked again. When a late event brings a decided
            // add back as the current one, the saved decision applies again: that is reported
            // once, not silently.
            let decisions = admission.decisions(group);
            let mut restored =
                keys::restored(group, &before.members, &log.resolution.members, &decisions);
            if let Some(decision) = replacement {
                restored.retain(|(_, row)| row["event"] != decision.event);
                emit(
                    "key_change_approved",
                    json!({"group":group,"old":decision.old,"new":decision.new,"event":decision.event}),
                );
            }
            let verified = |new: NodeId, event: &str| {
                log.resolution.members.get(&new).is_some_and(|member| {
                    hex::encode(member.event) == event
                        && contacts.read().unwrap().get(&new) == Some(&member.identity)
                })
            };
            let changes = keys::without_decided(changes, group, &decisions, verified);
            for (name, row) in changes.into_iter().chain(restored) {
                emit(name, row);
            }
            for (id, reason) in dropped {
                emit(
                    if reason == "store_full" {
                        "log_full"
                    } else {
                        "rejected_event"
                    },
                    json!({"group":group,"event":hex::encode(id),"reason":reason}),
                );
            }
            Ok(value)
        })
        .await??;
        // The block list is asked here, outside the blocking thread: a key row also tells the
        // owner whether the old or the new identity is blocked. The node never edits the block
        // list for the owner.
        // Rows before the first one wanted are never sent: drop them before the block list is
        // asked about every row.
        if let Some(field) = paged {
            skip_rows(&mut result, field);
        }
        if annotate {
            annotate_blocks(&mut result, &blocked);
        }
        if let Some(field) = paged {
            result = finish_page(result, field)?;
        }
        Ok(result)
    }
}

/// Add `old_blocked` and `new_blocked` to every key row (an object with an `old` and a `new`
/// node ID). Report only: the block list is the owner's.
fn annotate_blocks(value: &mut Value, blocked: &impl Fn(&NodeId) -> bool) {
    match value {
        Value::Object(fields) => {
            let id = |field: &str| {
                fields
                    .get(field)
                    .and_then(|value| serde_json::from_value::<NodeId>(value.clone()).ok())
            };
            if let (Some(old), Some(new)) = (id("old"), id("new")) {
                fields.insert("old_blocked".into(), json!(blocked(&old)));
                fields.insert("new_blocked".into(), json!(blocked(&new)));
            }
            for child in fields.values_mut() {
                annotate_blocks(child, blocked);
            }
        }
        Value::Array(rows) => rows
            .iter_mut()
            .for_each(|row| annotate_blocks(row, blocked)),
        _ => {}
    }
}

/// Keep the owed-group index in step with a log that was just saved.
fn note_owed(index: &Mutex<Option<BTreeSet<NodeId>>>, group: NodeId, log: &Group) {
    if let Some(set) = index.lock().unwrap().as_mut() {
        if log.owed.is_empty() {
            set.remove(&group);
        } else {
            set.insert(group);
        }
    }
}

/// The members and the introduced nodes of a resolved log. A create or add event introduces a
/// node only if the resolver accepted it: its signature checked and its author held the authority.
fn known_for(log: &Group, previous: Option<&Known>) -> Known {
    known_for_with_missing(log, log.gaps().len(), previous)
}

fn known_for_with_missing(log: &Group, missing: usize, previous: Option<&Known>) -> Known {
    let mut identities = BTreeMap::new();
    for held in log
        .held
        .values()
        .filter(|held| held.signature_checked && log.resolution.accepted.contains(&held.event.id()))
    {
        if let EventBody::Create {
            creator_identity: identity,
            ..
        }
        | EventBody::Add { identity, .. } = held.event.body()
        {
            identities.insert(identity.node_id(), *identity);
        }
    }
    let title = signed_title(log);
    let members: BTreeSet<NodeId> = log.resolution.members.keys().copied().collect();
    let introduced: BTreeSet<NodeId> = identities.keys().copied().collect();
    let created = log
        .held
        .values()
        .any(|held| matches!(held.event.body(), EventBody::Create { .. }));
    let peers: BTreeMap<NodeId, Introduction> = log
        .resolution
        .members
        .iter()
        .map(|(id, member)| {
            (
                *id,
                Introduction {
                    identity: member.identity,
                    event: member.event,
                    introduced_by: member.introduced_by,
                    replaces: member.replaces,
                },
            )
        })
        .collect();
    let resolved = log.resolution.accepted.clone();
    let removed = log.removed_members();
    let admins = log.resolution.admins.clone();
    let unchanged = previous.is_some_and(|old| {
        old.title == title
            && old.members == members
            && old.admins == admins
            && old.introduced == introduced
            && old.identities == identities
            && old.created == created
            && old.peers == peers
            && old.resolved == resolved
    });
    let revision = match previous {
        Some(old) if unchanged => old.revision,
        _ => KNOWN_REVISION.fetch_add(1, Ordering::Relaxed),
    };
    Known {
        revision,
        incarnation: previous.map_or(revision, |known| known.incarnation),
        rejoins: admission::rejoins(&log.resolution),
        title,
        waiting: log.waiting.len(),
        missing,
        members,
        admins,
        introduced,
        identities,
        created,
        peers,
        resolved,
        removed,
        last_exit_removed: log.last_exit_removed(),
    }
}

/// The signed name and app channel from the accepted create event of a resolved log.
fn signed_title(log: &Group) -> Option<(String, pathweft_core::AppChannel)> {
    log.held
        .values()
        .filter(|held| held.signature_checked && log.resolution.accepted.contains(&held.event.id()))
        .find_map(|held| match held.event.body() {
            EventBody::Create { name, channel, .. } => Some((name.clone(), channel.clone())),
            _ => None,
        })
}

fn remember_known(known: &KnownGroups, group: NodeId, log: &Group) {
    let mut known = known.lock().unwrap();
    let next = known_for(log, known.get(&group));
    known.insert(group, next);
}

/// The refusal of a sender who has no rate row while every row is active (see `Group::intake`).
const ROW_CAP_ERROR: &str = "too many senders with recent activity; try again later";

fn rate_reason(error: &anyhow::Error) -> &'static str {
    if error.to_string().contains("ignored") {
        "contact_ignored"
    } else {
        "rate_limit"
    }
}

impl Group {
    fn current_pair(&self, owner: NodeId, peer: NodeId) -> bool {
        self.resolution.members.contains_key(&owner) && self.resolution.members.contains_key(&peer)
    }

    /// May `peer` send group events? Only a current member, or a node named by a create or add
    /// event that the resolver accepted: the signature checked and the author held the authority.
    /// A waiting event (parents missing) or a rejected one names nobody.
    fn knows_member(&self, peer: NodeId) -> bool {
        self.resolution.members.contains_key(&peer)
            || self.held.values().any(|held| {
                held.signature_checked
                    && self.resolution.accepted.contains(&held.event.id())
                    && introduces(&held.event, peer)
            })
    }

    fn summary(&self, group_id: NodeId) -> Payload {
        let mut childless: BTreeSet<_> = self.held.keys().copied().collect();
        let mut digest = Sha256::new();
        for (id, held) in &self.held {
            digest.update(id);
            for parent in held.event.parents() {
                childless.remove(parent);
            }
        }
        Payload::GroupHave {
            group_id,
            tips: childless
                .into_iter()
                .take(pathweft_core::group::MAX_PARENTS)
                .map(|id| hex::encode(id).parse().unwrap())
                .collect(),
            count: self.held.len().try_into().unwrap(),
            digest: digest.finalize().into(),
            version_hint: 1,
            after: [0; 32],
        }
    }

    /// The accepted, signature-checked events that remove `peer` (E-70, D-65), when `peer` is no
    /// current member. A remove names a member other than its author, so a leave is never one.
    /// An accepted event passed RESOLVE: its author was an admin in what it cites and nothing
    /// accepted attacks it.
    fn removals_of(&self, peer: NodeId) -> Vec<EventId> {
        if self.resolution.members.contains_key(&peer) {
            return Vec::new();
        }
        self.held
            .iter()
            .filter(|(id, held)| {
                held.signature_checked
                    && self.resolution.accepted.contains(*id)
                    && matches!(held.event.body(), EventBody::Remove(target) if *target == peer)
            })
            .map(|(id, _)| *id)
            .collect()
    }

    /// Replay actual exits in resolver order. A re-add leaves the old removal accepted,
    /// but a voluntary leave after that re-add ends the right to listen for a return.
    fn last_exit_removed(&self) -> BTreeSet<NodeId> {
        use pathweft_core::group::{RemovalReason, Report};
        let mut removed = BTreeSet::new();
        for (_, effect) in &self.resolution.membership_effects {
            if let Report::MemberRemoved { member, reason, .. } = effect {
                if *reason == RemovalReason::Removed {
                    removed.insert(*member);
                } else {
                    removed.remove(member);
                }
            }
        }
        removed
    }

    /// Every node that `removals_of` gives an event for.
    fn removed_members(&self) -> BTreeSet<NodeId> {
        self.held
            .iter()
            .filter(|(id, held)| held.signature_checked && self.resolution.accepted.contains(*id))
            .filter_map(|(_, held)| match held.event.body() {
                EventBody::Remove(target) if !self.resolution.members.contains_key(target) => {
                    Some(*target)
                }
                _ => None,
            })
            .collect()
    }

    /// The removals and every held event they cite, directly or through other events: what a
    /// removed member needs to check them, all written before them (E-70).
    fn removal_ancestry(&self, removals: &[EventId]) -> BTreeSet<EventId> {
        let mut closure = BTreeSet::new();
        let mut stack = removals.to_vec();
        while let Some(id) = stack.pop() {
            if let Some(held) = self.held.get(&id)
                && closure.insert(id)
            {
                stack.extend(held.event.parents());
            }
        }
        closure
    }

    /// E-70 (D-65): owe each member that this intake removed (a member before it, none after),
    /// and that is a pinned contact here, the signed removal that the intake newly accepted, so
    /// that this node passes it on to them once (the owed mark is saved with the log, and
    /// `retry_owed` queues it and clears it; `Owed` drops it if the removal stops holding first).
    /// Only while this node is a member itself, never for the owner's own removal. The sender
    /// may have supplied only a missing parent, so skip only events in its batch.
    /// Blocked contacts get a mark too. The retry skips them while they are blocked,
    /// as for the owner's own changes. Returns the members who were given a mark.
    fn pass_on_removals(
        &mut self,
        before: &Resolution,
        owner: NodeId,
        sender: NodeId,
        batch: &[Verdict],
        pinned: &HashMap<NodeId, PublicKey>,
    ) -> Vec<NodeId> {
        if !self.resolution.members.contains_key(&owner) {
            return Vec::new();
        }
        let fresh: Vec<(NodeId, EventId)> = self
            .resolution
            .accepted
            .difference(&before.accepted)
            .filter_map(|id| {
                let held = self.held.get(id)?;
                match held.event.body() {
                    EventBody::Remove(target) if held.signature_checked => Some((*target, *id)),
                    _ => None,
                }
            })
            .filter(|(target, id)| {
                *target != owner
                    && (*target != sender || {
                        let id = hex::encode(id);
                        !batch.iter().any(|row| row.id.as_ref() == Some(&id))
                    })
                    && pinned.contains_key(target)
                    && before.members.contains_key(target)
                    && !self.resolution.members.contains_key(target)
            })
            .collect();
        let mut peers = BTreeSet::new();
        for (target, id) in fresh {
            self.owe(target, id);
            peers.insert(target);
        }
        peers.into_iter().collect()
    }

    /// The events `peer` misses, after its summary, in this node's order, one page at a time.
    /// `only` limits the answer to a removed peer's removal ancestry (E-70): then this node's own
    /// summary is never offered back, because its tips can name events after the removal.
    /// `removes` names the events among them that remove the peer, so each can be queued alone as
    /// a notice that is cancelled if the removal stops holding.
    fn answer(
        &self,
        group: NodeId,
        peer: &Payload,
        only: Option<&BTreeSet<EventId>>,
        removes: &[EventId],
    ) -> Value {
        let Payload::GroupHave { tips, after, .. } = peer else {
            return json!({"drop":"bad_summary"});
        };
        let have = self.summary(group);
        if only.is_none() && same_log(&have, peer) {
            return json!({"equal":true});
        }
        let mut known = BTreeSet::new();
        let mut stack: Vec<_> = tips.iter().map(|tip| *tip.as_bytes()).collect();
        let unknown_tip = stack.iter().any(|id| !self.held.contains_key(id));
        while let Some(id) = stack.pop() {
            if let Some(held) = self.held.get(&id)
                && known.insert(id)
            {
                stack.extend(held.event.parents());
            }
        }
        // The summary lists at most eight tips, so with more childless events the node cannot see
        // everything the peer holds and may select events the peer already has. The page cursor
        // `after` is the last event of the previous answer: this answer continues behind it in
        // the node's own order. An unknown or empty cursor means the start. A page that is empty
        // behind the cursor starts again from the front once (the cursor may have come from a
        // single new event at the end of the log); the repeat-summary record stops a full circle.
        let order = export_order(self);
        let start = if *after == [0; 32] {
            0
        } else {
            order
                .iter()
                .position(|event| event.id() == *after)
                .map_or(0, |index| index + 1)
        };
        let page = |range: &[&Event]| -> (Vec<String>, Vec<String>) {
            let mut chosen: Vec<&Event> = Vec::new();
            for event in range.iter().filter(|event| {
                !known.contains(&event.id()) && only.is_none_or(|only| only.contains(&event.id()))
            }) {
                chosen.push(event);
                // Count the copies the node will make, not just events: a removal is one copy
                // alone, other events share a batch of MAX_BATCH. The outbox keeps at most
                // GROUP_LIVE_PER_PEER for one peer, so a page that would need more must stop
                // here; the next summary, carrying this page's last event as its cursor, goes on.
                if group_batches(chosen.clone(), |event| removes.contains(&event.id())).len()
                    > crate::outbox::GROUP_LIVE_PER_PEER
                {
                    chosen.pop();
                    break;
                }
            }
            let events = chosen
                .iter()
                .map(|event| URL_SAFE_NO_PAD.encode(event.wire()))
                .collect();
            let removal = chosen
                .iter()
                .filter(|event| removes.contains(&event.id()))
                .map(|event| URL_SAFE_NO_PAD.encode(event.wire()))
                .collect();
            (events, removal)
        };
        let (mut events, mut removal) = page(&order[start..]);
        if events.is_empty() && start > 0 {
            (events, removal) = page(&order[..start]);
        }
        let offer = unknown_tip && only.is_none();
        json!({"events":events,"removal":removal,"local":have,"have":offer.then_some(have.clone())})
    }
}

/// Split rows into outbox batches, in order: each removal alone (its notice can be cancelled
/// without losing the rest), other events up to `MAX_BATCH` together. The answer page and the
/// node's queueing share it, so the events a page holds and the copies it makes cannot disagree.
pub(crate) fn group_batches<T>(
    rows: impl IntoIterator<Item = T>,
    removal: impl Fn(&T) -> bool,
) -> Vec<Vec<T>> {
    let mut batches: Vec<Vec<T>> = Vec::new();
    for row in rows {
        let joins = !removal(&row)
            && batches.last().is_some_and(|last| {
                last.len() < pathweft_core::MAX_GROUP_EVENTS && !removal(&last[0])
            });
        if joins {
            batches.last_mut().unwrap().push(row);
        } else {
            batches.push(vec![row]);
        }
    }
    batches
}

fn same_log(left: &Payload, right: &Payload) -> bool {
    matches!((left, right), (
        Payload::GroupHave { count: a, digest: b, .. },
        Payload::GroupHave { count: x, digest: y, .. }
    ) if a == x && b == y)
}

fn introduces(event: &Event, peer: NodeId) -> bool {
    match event.body() {
        EventBody::Create {
            creator_identity, ..
        } => creator_identity.node_id() == peer,
        EventBody::Add { identity, .. } => identity.node_id() == peer,
        _ => false,
    }
}

fn require_create(group: NodeId, wire: &str) -> Result<()> {
    let event = Event::decode(&hex::decode(wire)?)
        .context("unknown group requires its create event first")?;
    let EventBody::Create {
        creator_identity, ..
    } = event.body()
    else {
        bail!("unknown group requires its create event first");
    };
    ensure!(
        event.id() == *group.as_bytes() && event.verify(creator_identity),
        "unknown group requires its signed create event first"
    );
    Ok(())
}

fn list(
    directory: &Path,
    identity: &Identity,
    contacts: &RwLock<HashMap<NodeId, PublicKey>>,
    admission: &Admission,
    start: usize,
    now: Now,
    emit: &impl Fn(&str, Value),
) -> Result<Value> {
    let owner = identity.id();
    let pinned = contacts.read().unwrap().clone();
    let mut groups = BTreeMap::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(group) = group_file_id(&path) else {
            continue;
        };
        let read = storage::read_private_json(&path, STATE_BYTES)
            .and_then(|file| Group::load(file, owner, group));
        let mut log = match read {
            Ok(log) => log,
            Err(error) => {
                emit(
                    "group_state_unreadable",
                    json!({"group":group,"reason":error.to_string()}),
                );
                continue;
            }
        };
        if log.held.contains_key(group.as_bytes()) {
            log.expire_waiting(now);
            log.recompute(*group.as_bytes());
            if log.resolution.accepted.contains(group.as_bytes()) {
                let name = signed_title(&log).map(|(name, _)| name);
                // The same sources step 5's `group show` uses for these two counters, with the
                // gaps read once for both the known snapshot and the row.
                let missing = log.gaps().len();
                let known = known_for_with_missing(&log, missing, None);
                let decisions = admission.decisions(group);
                let view = KeyView {
                    owner,
                    owner_key: identity.public_key(),
                    decisions: &decisions,
                    contacts: &pinned,
                };
                let counts = keys::state_counts(group, &known, &view);
                let key_changes_pending = counts["pending"].as_u64().unwrap_or(0);
                groups.insert(
                    group,
                    (
                        log.resolution.members.contains_key(&owner),
                        name,
                        key_changes_pending,
                        missing,
                    ),
                );
            }
        }
    }
    page(
        json!({"admission":admission.summary()}),
        "groups",
        groups.into_iter().map(
            |(group, (owner_is_member, name, key_changes_pending, missing))| {
                json!({
                    "group":group,
                    "name":name,
                    "owner_is_member":owner_is_member,
                    "key_changes_pending":key_changes_pending,
                    "missing":missing,
                })
            },
        ),
        start,
    )
}

/// Load one group's file into the node's memory unless it is there already. `Ok(true)` when this
/// call loaded it. A file that is missing gives `Ok(false)`; one that cannot be read is an error.
/// A save that lands later replaces what was loaded here (a save always sets the memory), and an
/// entry a save set first is never overwritten.
fn fill_known(directory: &Path, owner: NodeId, known: &KnownGroups, group: NodeId) -> Result<bool> {
    if known.lock().unwrap().contains_key(&group) {
        return Ok(false);
    }
    let path = directory.join(format!("{group}.json"));
    // A save replaces the file by a rename. The reader checks that the file it opened is the one
    // it looked at, so a rename that lands between the two steps fails the read with "state
    // changed while opening". That is not damage: read again (a few times) before giving up.
    let mut attempt = 0;
    let file = loop {
        match storage::read_private_json(&path, STATE_BYTES) {
            Ok(file) => break file,
            Err(error) if attempt == READ_ATTEMPTS - 1 => return Err(error),
            Err(_) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    };
    let Some(file) = file else {
        return Ok(false);
    };
    let mut log = Group::load(Some(file), owner, group)?;
    log.recompute(*group.as_bytes());
    let mut known = known.lock().unwrap();
    // `forget` deletes the file before it clears the memory, and clearing needs this lock: a file
    // that is gone by now was forgotten while it was being read, so nothing is remembered.
    if std::fs::symlink_metadata(&path).is_err() {
        return Ok(false);
    }
    Ok(match known.entry(group) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(known_for(&log, None));
            true
        }
        std::collections::hash_map::Entry::Occupied(_) => false,
    })
}

/// How often `fill_known` reads a group file that fails to read before it reports it unreadable.
const READ_ATTEMPTS: usize = 3;

/// `group keys`: the replacement identities the owner may decide about, in one group or in every
/// group the node keeps, from what the node remembers about each group (it loaded them all when it
/// started, so a request resolves nothing and reads no file). A group the node has not loaded yet
/// is read once and remembered. A group that cannot be read: a named group is an error; with no
/// group named it is reported like `group list` does, skipped, and counted in `skipped`. The rows
/// come back unpaged: the caller annotates them, then pages them within the control frame.
#[allow(clippy::too_many_arguments)]
fn key_rows(
    directory: &Path,
    identity: &Identity,
    contacts: &RwLock<HashMap<NodeId, PublicKey>>,
    admission: &Admission,
    known: &KnownGroups,
    only: Option<NodeId>,
    start: usize,
    emit: &impl Fn(&str, Value),
) -> Result<Value> {
    let owner = identity.id();
    let mut groups = BTreeSet::new();
    for entry in std::fs::read_dir(directory)? {
        if let Some(id) = group_file_id(&entry?.path())
            && only.is_none_or(|group| group == id)
        {
            groups.insert(id);
        }
    }
    ensure!(
        only.is_none_or(|group| groups.contains(&group)),
        "unknown group"
    );
    let decisions = admission.all_decisions();
    let pinned = contacts.read().unwrap().clone();
    let mut rows = Vec::new();
    let mut skipped = 0_usize;
    for group in groups {
        if let Err(error) = fill_known(directory, owner, known, group) {
            if only.is_some() {
                return Err(error.context("the group file cannot be read"));
            }
            skipped += 1;
            emit(
                "group_state_unreadable",
                json!({"group":group,"reason":error.to_string()}),
            );
            continue;
        }
        let entry = known.lock().unwrap().get(&group).cloned();
        let Some(entry) = entry.filter(|entry| entry.created) else {
            continue;
        };
        let own: Vec<Decision> = decisions
            .iter()
            .filter(|decision| decision.group == group)
            .cloned()
            .collect();
        let view = KeyView {
            owner,
            owner_key: identity.public_key(),
            decisions: &own,
            contacts: &pinned,
        };
        rows.extend(keys::rows(group, &entry, &view));
    }
    Ok(unpaged(json!({"skipped": skipped}), "keys", rows, start))
}

/// The app status of D-39: one row for each group in the app's own signed channel, with the
/// group ID, the signed name, whether the owner is a current member and whether an exact key
/// change waits for the owner's approval. It reads checked membership and the owner's key
/// decisions and nothing else (not routes, invitations or the block list), so a personal block
/// cannot change it. Groups come from the memory the node keeps, filled from a group file the
/// first time it is needed; an unreadable group is left out. The rows come back unpaged for
/// the caller to page within the frame.
fn app_status_rows(
    directory: &Path,
    identity: &Identity,
    contacts: &RwLock<HashMap<NodeId, PublicKey>>,
    admission: &Admission,
    known: &KnownGroups,
    channel: &pathweft_core::AppChannel,
    start: usize,
) -> Result<Value> {
    let owner = identity.id();
    let mut groups = BTreeSet::new();
    for entry in std::fs::read_dir(directory)? {
        if let Some(id) = group_file_id(&entry?.path()) {
            groups.insert(id);
        }
    }
    let decisions = admission.all_decisions();
    let pinned = contacts.read().unwrap().clone();
    let mut rows = Vec::new();
    for group in groups {
        if fill_known(directory, owner, known, group).is_err() {
            continue;
        }
        let entry = known.lock().unwrap().get(&group).cloned();
        let Some(entry) = entry else { continue };
        let Some((name, own_channel)) = &entry.title else {
            continue;
        };
        if own_channel != channel {
            continue;
        }
        let own: Vec<Decision> = decisions
            .iter()
            .filter(|decision| decision.group == group)
            .cloned()
            .collect();
        let view = KeyView {
            owner,
            owner_key: identity.public_key(),
            decisions: &own,
            contacts: &pinned,
        };
        let approval = keys::rows(group, &entry, &view)
            .iter()
            .any(|row| row["current"] == true && row["state"] == "pending");
        rows.push(json!({
            "group": group,
            "name": name,
            "owner_is_member": entry.members.contains(&owner),
            "key_approval_needed": approval,
        }));
    }
    Ok(unpaged(json!({}), "groups", rows, start))
}

fn export_order(log: &Group) -> Vec<&Event> {
    let mut child_count = BTreeMap::new();
    let mut children = BTreeMap::<_, Vec<_>>::new();
    let mut ready = BTreeSet::new();
    for (&id, held) in &log.held {
        let mut count = 0;
        for parent in held.event.parents() {
            if log.held.contains_key(parent) {
                children.entry(*parent).or_default().push(id);
                count += 1;
            }
        }
        child_count.insert(id, count);
        if count == 0 {
            ready.insert(id);
        }
    }
    let mut events = Vec::new();
    while let Some(id) = ready.pop_first() {
        events.push(&log.held[&id].event);
        for child in children.remove(&id).unwrap_or_default() {
            let count = child_count.get_mut(&child).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.insert(child);
            }
        }
    }
    events
}

fn show(
    group: NodeId,
    owner: NodeId,
    log: &Group,
    rows: &reports::Reports,
    view: &KeyView,
    network: Option<&ExchangeView>,
    start: usize,
) -> Result<Value> {
    let EventBody::Create { name, channel, .. } = log.held[group.as_bytes()].event.body() else {
        bail!("group create event missing");
    };
    let state = &log.resolution;
    // The owner's view of replacement keys. Only a replacement carries a `key` object, so two nodes
    // that agree on the log and have decided nothing print the same rows.
    let known = known_for(log, None);
    let key_rows = keys::rows(group, &known, view);
    // Keep the notice only while the returning add is the latest membership change.
    let owner_added_back = known.last_exit_removed.contains(&owner)
        && state.members.get(&owner).is_some_and(|member| {
            state
                .membership_effects
                .last()
                .is_some_and(|(id, _)| *id == member.event)
        });
    let returned_by = state
        .members
        .get(&owner)
        .filter(|_| {
            state.membership_effects.iter().any(|(_, effect)| {
                matches!(effect,
            pathweft_core::group::Report::MemberRemoved { member, .. } if *member == owner)
            })
        })
        .map(|member| member.introduced_by);
    let owner_is_member = state.members.contains_key(&owner);
    let mut without_route = 0_usize;
    let members: Vec<_> = state
        .members
        .iter()
        .map(|(id, member)| {
            let mut row = json!({
                "member":id,"role":reports::role(member.role),"label":member.label,
                "introduced_by":member.introduced_by,"add_event_id":hex::encode(member.event),
                "identity":member.identity,
            });
            if let Some(network) = network {
                let introduction = Introduction {
                    identity: member.identity,
                    event: member.event,
                    introduced_by: member.introduced_by,
                    replaces: member.replaces,
                };
                let exchange = if owner_is_member {
                    network.state(
                        group,
                        owner,
                        *id,
                        &introduction,
                        view.decisions,
                        view.contacts,
                    )
                } else {
                    "inactive"
                };
                without_route += usize::from(exchange == "no_route");
                row["exchange"] = json!(exchange);
            }
            if let Some(old) = member.replaces {
                let key = key_rows
                    .iter()
                    .find(|key| key["current"] == true && key["new"] == json!(id));
                row["key"] = json!({
                    "old": old,
                    "new": id,
                    "event": hex::encode(member.event),
                    "state": key.map_or(Value::Null, |key| key["state"].clone()),
                });
            }
            row
        })
        .collect();
    let accepted: BTreeSet<String> = state.accepted.iter().map(hex::encode).collect();
    let conflicts = rows
        .get("conflict")
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(index, row)| {
            let events = row["events"].as_array().unwrap();
            let accepted = &accepted;
            // Every row of an author fork says whether the whole fork is accepted adds of new
            // members (E-74, D-67), so a row read without the others of its fork still says it.
            let adds_only = (row["kind"] == "author_fork")
                .then(|| reports::accepted_adds_only(&log.held, &state.accepted, events));
            events.iter().map(move |event| {
                let mut object: serde_json::Map<String, Value> = row
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(name, _)| !matches!(name.as_str(), "events" | "senior"))
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
                object.insert("event".into(), event.clone());
                object.insert(
                    "accepted".into(),
                    json!(event.as_str().is_some_and(|id| accepted.contains(id))),
                );
                object.insert("report".into(), json!("conflict"));
                object.insert("conflict_index".into(), json!(index));
                if let Some(senior) = row.get("senior") {
                    object.insert(
                        "senior".into(),
                        json!(senior.as_array().unwrap().contains(event)),
                    );
                }
                if let Some(adds_only) = adds_only {
                    object.insert("accepted_adds_only".into(), json!(adds_only));
                }
                Value::Object(object)
            })
        });
    let rejected = rows.get("rejected_event").into_iter().flatten().map(|row| {
        let mut row = row.clone();
        row["report"] = json!("rejected_event");
        row
    });
    // One row for each distinct missing event ID, so the existing report pages carry any number
    // of them within the frame.
    let gaps = log
        .gaps()
        .into_iter()
        .map(|id| json!({"report":"log_gap","missing":hex::encode(id)}));
    let missing = log.gaps().len();
    let mut base = json!({
        "group":group,"name":name,"channel":channel,"members":members,
        "owner_is_member":owner_is_member,
        "owner_added_back":owner_added_back,
        "owner_returned_by":returned_by,
        "counts":{"stored":log.held.len(),"accepted":state.accepted.len(),
            "rejected":state.rejected.len(),"waiting":log.waiting.len(),"missing":missing},
        "key_changes": keys::counts(&key_rows),
    });
    if let Some(network) = network {
        base["members_without_route"] = json!(without_route);
        base["invitations"] = json!(network.invitations);
    }
    Ok(unpaged(
        base,
        "reports",
        conflicts.chain(rejected).chain(gaps).collect(),
        start,
    ))
}

/// A result whose rows are not cut into pages yet: `base` with every row under `field` and the
/// first row wanted in `page_start`. `finish_page` cuts the page once the response is complete.
fn unpaged(mut base: Value, field: &str, rows: Vec<Value>, start: usize) -> Value {
    base[field] = Value::Array(rows);
    base["page_start"] = json!(start);
    base
}

/// Drop the rows before `page_start` from an unpaged result and move that count to `page_skipped`.
fn skip_rows(value: &mut Value, field: &str) {
    let start = value["page_start"].as_u64().unwrap_or(0);
    if let Some(rows) = value[field].as_array_mut() {
        let skipped = usize::try_from(start).unwrap_or(usize::MAX).min(rows.len());
        rows.drain(..skipped);
        value["page_start"] = json!(0);
        value["page_skipped"] = json!(skipped);
    }
}

/// Cut the page out of an unpaged result, measuring the response as it will be sent: with every
/// field added after the blocking thread finished.
fn finish_page(mut value: Value, field: &str) -> Result<Value> {
    let fields = value
        .as_object_mut()
        .context("unpaged group result is not an object")?;
    let start = fields
        .remove("page_start")
        .and_then(|start| start.as_u64())
        .and_then(|start| usize::try_from(start).ok())
        .context("unpaged group result lost its start")?;
    let skipped = fields
        .remove("page_skipped")
        .and_then(|skipped| skipped.as_u64())
        .unwrap_or(0);
    let rows = match value[field].take() {
        Value::Array(rows) => rows,
        _ => bail!("unpaged group result lost its rows"),
    };
    let mut page = page(value, field, rows.into_iter(), start)?;
    // `next_start` counts from the first row, not from the first row that was kept.
    if let Some(next) = page["next_start"].as_u64() {
        page["next_start"] = json!(next + skipped);
    }
    Ok(page)
}

fn page(
    mut base: Value,
    field: &str,
    rows: impl Iterator<Item = Value>,
    start: usize,
) -> Result<Value> {
    base[field] = json!([]);
    base["next_start"] = json!(usize::MAX);
    let mut bytes = serde_json::to_vec(&crate::Response::success(base.clone()))?.len();
    ensure!(
        bytes <= crate::wire::MAX_FRAME_BYTES,
        "group result does not fit the control frame"
    );
    let mut next = None;
    let output = base[field].as_array_mut().unwrap();
    for (index, row) in rows.enumerate().skip(start) {
        bytes += serde_json::to_vec(&row)?.len() + usize::from(!output.is_empty());
        if bytes > crate::wire::MAX_FRAME_BYTES {
            ensure!(
                !output.is_empty(),
                "group result row does not fit the control frame"
            );
            next = Some(index);
            break;
        }
        output.push(row);
    }
    base["next_start"] = json!(next);
    Ok(base)
}
