//! Group-file admission and the private store for local key decisions (E-7 part 2c, steps 1
//! and 2; decisions D-17 and D-24).
//!
//! Every kept group file counts toward one limit of `MAX_GROUP_FILES` distinct group IDs: active,
//! pending, left, removed and unreadable files alike. Nothing is deleted automatically. A new
//! group ID is admitted only while the files plus the reservations in flight stay under the limit.
//! The check and the reservation happen under one mutex, so concurrent creates and imports cannot
//! both take the last place. The owner's own explicit steps (create, import) are the only paths
//! that admit a new ID today; network payloads for an unknown group are dropped before they reach
//! this code.
//!
//! The store is a separate private file next to the group folder (`<control>.groupstate.json`),
//! not a row in the version 1 group files. Older nodes never open it. A group file keeps exactly
//! the version 1 layout, so an older node still reads every group this node saved. A store with a
//! newer version than this node knows, or one that cannot be read, stops the node from starting:
//! it is never treated as empty and never overwritten.

use super::{STATE_BYTES, group_file_id, storage};
use anyhow::{Context, Result, ensure};
use pathweft_core::NodeId;
use pathweft_core::group::{EventId, Report, Resolution};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Decision D-17 (16 active and pending groups) as applied to group files by D-24 question 3.
pub(crate) const MAX_GROUP_FILES: usize = 16;
/// Key decisions the store may hold. Derived from existing numbers: a group's history is capped
/// at 1024 events, so it can hold at most that many introductions to decide about.
const MAX_DECISIONS: usize = MAX_GROUP_FILES * pathweft_core::group::MAX_EVENTS;
/// One decision as JSON: four 64-digit identifiers, the outcome and the field names.
const DECISION_BYTES: usize = 384;
/// Reservations never exceed the limit; each is a 64-digit ID and a short kind.
const RESERVATION_BYTES: usize = 160;
/// Saved message numbers of forgotten groups (D-43): the most that are kept, oldest dropped.
pub(crate) const MAX_MESSAGE_NOTES: usize = 256;
/// Two 64-digit IDs, two u64s and the field names, including the optional check.
const NOTE_BYTES: usize = 256;
const STORE_BYTES: usize = MAX_DECISIONS * DECISION_BYTES
    + MAX_GROUP_FILES * RESERVATION_BYTES
    + MAX_INVITATIONS * OFFER_BYTES
    + MAX_CLOSED_INVITATIONS * CLOSED_BYTES
    + MAX_MESSAGE_NOTES * NOTE_BYTES
    + 4096;
const STORE_VERSION: u8 = storage::version::ADMISSION;
pub(crate) const MAX_INVITATIONS: usize = 8;
/// Closed invitations are kept until their own expiry (E-143): an unexpired closed record
/// prevents a replay or a second answer. The cap is a defensive bound only; in ordinary use
/// closed records expire long before it is reached.
pub(crate) const MAX_CLOSED_INVITATIONS: usize = 1024;
/// At most this many closed records from one contact inside the global cap; that contact's
/// own oldest non-pending record leaves first.
pub(crate) const MAX_CLOSED_INVITATIONS_PER_CONTACT: usize = 128;
/// Closed records stay one day past expiry so the owner screens can still show a just-expired
/// invitation; they no longer protect anything after expiry because `require_live` refuses it.
pub(crate) const CLOSED_RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
/// E-74: open invitations one node may have sent for one group at a time, each to another person.
/// Every invitation that is accepted becomes an add citing the membership tips of the moment it
/// was made, so the adds of offers open together become that many open branches until the next
/// membership change joins them. A group send cites at most eight open branches (`MAX_PARENTS`,
/// GM-Q3, D-41) and defers above that. Four per node leaves the other four for a second admin
/// inviting at the same time, or for other changes made concurrently.
pub(crate) const MAX_GROUP_INVITATIONS: usize = 4;
/// One further open offer as JSON: a 64-digit group ID, a UUID and the field names.
const OFFER_BYTES: usize = 160;
/// One closed-invitation record as JSON, with room to spare.
const CLOSED_BYTES: usize = 320;

/// Why a group ID was reserved. A further open invitation of a group is not a kind: see `OpenOffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reserved {
    Create,
    Ingest,
    PendingInvitation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Approved,
    Rejected,
}

/// The owner's decision about one exact introduction: this group, this old ID, this new ID and
/// this add event. A decision names nothing else, so it can never apply to another group, another
/// add event or the contact book.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    pub(crate) group: NodeId,
    pub(crate) old: NodeId,
    pub(crate) new: NodeId,
    /// The add event ID as 64 hex digits.
    pub(crate) event: String,
    pub(crate) outcome: Outcome,
}

impl Decision {
    pub(crate) fn names(&self, group: NodeId, old: NodeId, new: NodeId, event: &str) -> bool {
        self.group == group && self.old == old && self.new == new && self.event == event
    }
}

/// The last message number this node used in a group it has forgotten (D-43). A re-join starts
/// numbering above it, so an old number never names a new message.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageNote {
    group: NodeId,
    last_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    number_check: Option<NumberCheck>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NumberCheck {
    #[serde(with = "super::messages::hex32")]
    admission: EventId,
    report_floor: u64,
}

pub(crate) const NUMBER_WAIT: &str =
    "Waiting to check your old message numbers. Connect to another member to send.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rejoin {
    admission: EventId,
    incarnation: u64,
}

impl super::Groups {
    pub(crate) fn unchecked_rejoin(&self, group: NodeId, owner: NodeId) -> Option<Rejoin> {
        let known = self.known.lock().unwrap();
        let known = known.get(&group)?;
        let admission = *known.rejoins.get(&owner)?;
        self.admission
            .signing_floor(group, Some(admission))
            .is_err()
            .then_some(Rejoin {
                admission,
                incarnation: known.incarnation,
            })
    }

    /// Commit once, under the same transaction lock as membership and forget.
    pub(crate) async fn complete_number_check(
        &self,
        group: NodeId,
        owner: NodeId,
        rejoin: Rejoin,
        report_floor: u64,
    ) -> Result<()> {
        let operation = self.operations.clone().read_owned().await;
        let state = self.state_lock.upgrade().context("node is stopping")?;
        let guard = self.group_lock(group).lock_owned().await;
        ensure!(
            self.unchecked_rejoin(group, owner) == Some(rejoin),
            "group admission changed"
        );
        let admission = Arc::clone(&self.admission);
        tokio::task::spawn_blocking(move || {
            let _locks = (operation, state, guard);
            admission.update_note(
                group,
                0,
                Some(NumberCheck {
                    admission: rejoin.admission,
                    report_floor,
                }),
            )
        })
        .await?
    }
}

/// RESOLVE emits effects in canonical order, including the creator's addition.
/// A removal effect is possible only for a previously admitted member; if that
/// identity is current again its exact active introduction must come later.
/// Rejected events, no-op removals, demotions and failed adds have no such effect.
pub(super) fn rejoins(resolution: &Resolution) -> BTreeMap<NodeId, EventId> {
    resolution
        .membership_effects
        .iter()
        .filter_map(|(_, effect)| {
            let Report::MemberRemoved { member, .. } = effect else {
                return None;
            };
            Some((*member, resolution.members.get(member)?.event))
        })
        .collect()
}

/// E-74: an outbound invitation that is open while another one for the same group holds the
/// group's `reservations` entry. The first open invitation of a group keeps the layout of older
/// nodes (that entry and the file `.group-invite-<group>.json`); each further one is one of these
/// and has the file `.group-offer-<group>-<offer>.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenOffer {
    pub(crate) group: NodeId,
    pub(crate) offer: Uuid,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClosedInvitation {
    pub(crate) group: NodeId,
    pub(crate) offer: Uuid,
    pub(crate) expires_ms: u64,
    /// Contact whose invitation this was; absent on stores written before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) peer: Option<NodeId>,
    /// Its signed decline still waits to be sent or answered.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) decline_unsent: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile {
    version: u8,
    owner: NodeId,
    /// Group IDs whose first file write may be in flight. Reconciled when the node starts.
    reservations: BTreeMap<NodeId, Reserved>,
    decisions: Vec<Decision>,
    #[serde(default, skip_serializing_if = "is_zero")]
    invitation_clock_floor: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    closed_invitations: Vec<ClosedInvitation>,
    /// Old D-38 cutoff. Read so an existing store still opens, ignored, never written again.
    #[serde(default, rename = "closed_cutoff_ms", skip_serializing)]
    _old_closed_cutoff_ms: u64,
    /// Oldest first; at most `MAX_MESSAGE_NOTES`. Older files have none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    message_notes: Vec<MessageNote>,
    /// E-74: outbound invitations open beside the one in `reservations` for their group. Written
    /// only while there are some, so a node that never has two open in one group writes the same
    /// file as before; an older node refuses a file that holds them (D-44, D-50).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more_invitations: Vec<OpenOffer>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl StoreFile {
    fn empty(owner: NodeId) -> Self {
        Self {
            version: STORE_VERSION,
            owner,
            reservations: BTreeMap::new(),
            decisions: Vec::new(),
            invitation_clock_floor: 0,
            closed_invitations: Vec::new(),
            _old_closed_cutoff_ms: 0,
            message_notes: Vec::new(),
            more_invitations: Vec::new(),
        }
    }

    /// Open invitations: the `reservations` entries of pending invitations and the further ones.
    fn pending(&self) -> usize {
        self.reservations
            .values()
            .filter(|kind| **kind == Reserved::PendingInvitation)
            .count()
            + self.more_invitations.len()
    }

    /// Open invitations this node holds for `group`.
    fn pending_in(&self, group: NodeId) -> usize {
        usize::from(self.reservations.get(&group) == Some(&Reserved::PendingInvitation))
            + self
                .more_invitations
                .iter()
                .filter(|open| open.group == group)
                .count()
    }

    fn check(&self, owner: NodeId) -> Result<()> {
        ensure!(
            self.version == STORE_VERSION,
            "unsupported group store version"
        );
        ensure!(
            self.owner == owner,
            "group store belongs to a different owner"
        );
        ensure!(
            self.reservations.len() <= MAX_GROUP_FILES
                && self.decisions.len() <= MAX_DECISIONS
                && self.closed_invitations.len() <= MAX_CLOSED_INVITATIONS
                && self.message_notes.len() <= MAX_MESSAGE_NOTES
                && self.more_invitations.len() <= MAX_INVITATIONS
                && self.pending() <= MAX_INVITATIONS,
            "group store exceeds its limit"
        );
        let mut closed_per_contact = HashMap::new();
        for row in &self.closed_invitations {
            if let Some(peer) = row.peer {
                let count = closed_per_contact.entry(peer).or_insert(0_usize);
                *count += 1;
                ensure!(
                    *count <= MAX_CLOSED_INVITATIONS_PER_CONTACT,
                    "group store exceeds its per-contact closed invitation limit"
                );
            }
        }
        // Each further offer is listed once, and no group has more than its share open.
        let mut offers = HashSet::new();
        for open in &self.more_invitations {
            ensure!(
                !open.offer.is_nil()
                    && self.pending_in(open.group) <= MAX_GROUP_INVITATIONS
                    && offers.insert(*open),
                "invalid open invitation in group store"
            );
        }
        let mut noted = HashSet::new();
        for note in &self.message_notes {
            ensure!(
                (note.last_seq != 0 || note.number_check.is_some())
                    && note.number_check.is_none_or(|check| {
                        check.admission != [0; 32] && check.report_floor < u64::MAX
                    })
                    && noted.insert(note.group),
                "invalid message note in group store"
            );
        }
        let mut seen = HashSet::new();
        for decision in &self.decisions {
            let mut bytes = [0_u8; 32];
            // Lowercase only: the node writes event IDs in lowercase, and a decision names its
            // introduction by exact text, so an uppercase copy would never match.
            ensure!(
                decision.event.len() == 64
                    && decision
                        .event
                        .bytes()
                        .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
                    && hex::decode_to_slice(&decision.event, &mut bytes).is_ok(),
                "invalid event in group store"
            );
            ensure!(
                seen.insert((
                    decision.group,
                    decision.old,
                    decision.new,
                    decision.event.clone()
                )),
                "duplicate decision in group store"
            );
        }
        Ok(())
    }
}

struct Guarded {
    path: PathBuf,
    owner: NodeId,
    /// The committed store: what the file holds. Changed only after a successful write.
    file: StoreFile,
    /// Reservations alive in this process. Only these count toward the limit; an entry of the
    /// file that is not in this set is stale (a crash or a failed release) and counts for nothing.
    inflight: HashSet<NodeId>,
}

/// The shared view of which group IDs the node keeps and which owner decisions it holds. The
/// mutex over the store is also the one that serialises every check and reservation.
pub(crate) struct Admission {
    guarded: Mutex<Guarded>,
    /// The group IDs with a file in the group folder: the same set `Groups` keeps for its
    /// pre-filter. Lock order: the store's mutex first, this one second.
    held: Arc<Mutex<HashSet<NodeId>>>,
    /// The committed decisions as a snapshot that readers take without the store's mutex. A
    /// blocking thread holds that mutex across file syncs, and the node's status must not wait
    /// for it. Replaced (never edited) after every committed change.
    snapshot: Mutex<Arc<Vec<Decision>>>,
    /// Like `snapshot`, lets the catch-up worker read without waiting on disk.
    notes: Mutex<Vec<MessageNote>>,
    /// How many reservations are in flight, for the same reason.
    reserved: AtomicUsize,
    /// A copy of what status needs about places, refreshed after every change under the store's
    /// mutex, so status takes no store lock.
    places: Mutex<Places>,
}

/// The group IDs that hold a place without a group file (a pending invitation or a reservation in
/// flight), and the invitation counts. Status adds the kept files, so each ID counts once.
#[derive(Clone, Default)]
struct Places {
    reserved: BTreeSet<NodeId>,
    pending: usize,
    closed: usize,
}

/// What start-up found in the store: reservations whose file exists (the write finished) and
/// those without a file (the write never finished, nothing was kept).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Reconciled {
    pub(crate) completed: usize,
    pub(crate) abandoned: usize,
}

/// A place for one new group ID. Dropping it without `commit` gives the place back.
pub(crate) struct Reservation {
    admission: Arc<Admission>,
    group: NodeId,
    finished: bool,
}

impl Reservation {
    /// The group file was saved: the ID now counts as a file.
    pub(crate) fn commit(mut self) {
        self.finished = true;
        self.admission.finish(self.group, true);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.finished {
            self.admission.finish(self.group, false);
        }
    }
}

/// What a node holds as group state, for the public-relay start-up check. Counts only.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SavedGroupState {
    pub(crate) files: usize,
    pub(crate) decisions: usize,
    pub(crate) reservations: usize,
    /// Saved group receipts (the recent-receipts cache of group traffic). Counted by the node,
    /// which owns that file.
    pub(crate) receipts: usize,
    /// Saved group message store files. Counted by the node from the message folder.
    pub(crate) messages: usize,
}

impl SavedGroupState {
    pub(crate) fn is_empty(&self) -> bool {
        self.files == 0
            && self.decisions == 0
            && self.reservations == 0
            && self.receipts == 0
            && self.messages == 0
    }
}

pub(crate) fn store_path(control: &Path) -> Result<PathBuf> {
    storage::state_path(control, ".groupstate.json")
}

fn read_store(path: &Path, owner: Option<NodeId>) -> Result<Option<StoreFile>> {
    // A node that has decided nothing has no store. Looking must create nothing and must not
    // need the folder to exist.
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    // Read as plain JSON first: a store from a newer node can carry fields this one does not
    // know, and the answer must be "newer version", not "unknown field".
    let Some(value) = storage::read_private_json::<Value>(path, STORE_BYTES)
        .context("group store is unreadable; it is kept for recovery")?
    else {
        return Ok(None);
    };
    let version = value.get("version").and_then(Value::as_u64);
    ensure!(
        version == Some(u64::from(STORE_VERSION)),
        "group store has version {}, but this node understands version {STORE_VERSION}; the file \
         is kept and was not read",
        version.map_or_else(|| "none".to_owned(), |version| version.to_string())
    );
    let file: StoreFile = storage::from_state_value(value)?;
    if let Some(owner) = owner {
        file.check(owner)?;
    }
    Ok(Some(file))
}

/// Count the group state a node holds without opening a group file: the files named like a group
/// ID, plus the decisions and reservations in the store. Read only; creates nothing. A store that
/// cannot be read is an error, so a public relay does not start over state it cannot see.
pub(crate) fn saved_state(control: &Path, groups: &Path) -> Result<SavedGroupState> {
    let mut state = SavedGroupState::default();
    match std::fs::read_dir(groups) {
        Ok(entries) => {
            for entry in entries {
                if group_file_id(&entry?.path()).is_some() {
                    state.files += 1;
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(file) = read_store(&store_path(control)?, None)? {
        state.decisions = file.decisions.len();
        state.reservations = file.reservations.len() + file.more_invitations.len();
    }
    Ok(state)
}

impl Admission {
    pub(crate) fn open(
        control: &Path,
        owner: NodeId,
        held: Arc<Mutex<HashSet<NodeId>>>,
    ) -> Result<Self> {
        let path = store_path(control)?;
        // A missing store is a node that has decided nothing yet: look nowhere else and create
        // nothing. Anything else that is wrong with it stops the node.
        let file = read_store(&path, Some(owner))?.unwrap_or_else(|| StoreFile::empty(owner));
        let admission = Self {
            snapshot: Mutex::new(Arc::new(file.decisions.clone())),
            notes: Mutex::new(file.message_notes.clone()),
            guarded: Mutex::new(Guarded {
                path,
                owner,
                file,
                inflight: HashSet::new(),
            }),
            held,
            reserved: AtomicUsize::new(0),
            places: Mutex::default(),
        };
        admission.refresh_places(&admission.guarded.lock().unwrap());
        Ok(admission)
    }

    /// Copy what status needs into the lock-free view. Call it with the store's mutex held,
    /// after anything that changes a reservation, an invitation or the in-flight set.
    fn refresh_places(&self, guarded: &Guarded) {
        let mut places = Places {
            reserved: guarded
                .file
                .reservations
                .iter()
                .filter(|(id, kind)| {
                    **kind == Reserved::PendingInvitation || guarded.inflight.contains(id)
                })
                .map(|(id, _)| *id)
                .collect(),
            pending: guarded.file.pending(),
            closed: guarded.file.closed_invitations.len(),
        };
        // A reservation in flight whose mark is not in the file yet still holds its place.
        places.reserved.extend(guarded.inflight.iter().copied());
        *self.places.lock().unwrap() = places;
    }

    /// Group places used out of the limit, pending invitations out of the limit and closed
    /// invitations out of the limit (E-7 part 2c, step 5). Each group ID counts once: a kept file
    /// (readable or not), a pending invitation and a reservation in flight for one ID are one
    /// place. Closed invitations hold neither a place nor a pending slot. It shows the real use
    /// when old files exceed the limit. It takes no store lock.
    pub(crate) fn capacity(&self) -> Value {
        let places = self.places.lock().unwrap().clone();
        let held = self.held.lock().unwrap();
        let used = held.len()
            + places
                .reserved
                .iter()
                .filter(|id| !held.contains(id))
                .count();
        json!({
            "group_places": {"used": used, "limit": MAX_GROUP_FILES},
            "pending_invitations": {"used": places.pending, "limit": MAX_INVITATIONS},
            "closed_invitations": {"used": places.closed, "limit": MAX_CLOSED_INVITATIONS},
        })
    }

    /// Make `file` the committed store and refresh the snapshot readers use.
    fn install(&self, guarded: &mut Guarded, file: StoreFile) {
        if guarded.file.message_notes != file.message_notes {
            self.notes.lock().unwrap().clone_from(&file.message_notes);
        }
        if guarded.file.decisions != file.decisions {
            *self.snapshot.lock().unwrap() = Arc::new(file.decisions.clone());
        }
        guarded.file = file;
        self.refresh_places(guarded);
    }

    /// Write `next` and make it the committed store if the write took effect. A write can report
    /// an error after its rename (the folder sync failed): the file then already holds `next`, so
    /// the memory follows the file instead of falling behind it, and a later commit cannot drop
    /// this change. After a write that failed without taking effect the store is read back, so the
    /// memory is what the disk holds.
    fn commit(&self, guarded: &mut Guarded, mut next: StoreFile) -> Result<()> {
        if next == guarded.file {
            return Ok(());
        }
        next.version = STORE_VERSION;
        let bytes = serde_json::to_vec(&next)?;
        let written = storage::discard_private_temporary(&guarded.path, guarded.owner, STORE_BYTES)
            .and_then(|()| {
                storage::write_private_state(&guarded.path, guarded.owner, &bytes, STORE_BYTES)
            });
        let Err(error) = written else {
            self.install(guarded, next);
            return Ok(());
        };
        if storage::private_state_matches(&guarded.path, &bytes, STORE_BYTES) {
            self.install(guarded, next);
            return Ok(());
        }
        if let Ok(Some(disk)) = read_store(&guarded.path, Some(guarded.owner)) {
            self.install(guarded, disk);
        }
        Err(error)
    }

    /// Group IDs that count: kept files plus reservations in flight that have no file yet.
    fn occupied(&self, guarded: &Guarded) -> usize {
        let held = self.held.lock().unwrap();
        held.len()
            + guarded
                .file
                .reservations
                .iter()
                .filter(|(id, kind)| {
                    !held.contains(id)
                        && (**kind == Reserved::PendingInvitation || guarded.inflight.contains(id))
                })
                .count()
    }

    /// Reserve a place for a new group ID, before its first write. The check, the in-memory
    /// reservation and the durable mark are one step under the store's mutex.
    pub(crate) fn reserve(self: &Arc<Self>, group: NodeId, kind: Reserved) -> Result<Reservation> {
        let mut guarded = self.guarded.lock().unwrap();
        ensure!(
            !self.held.lock().unwrap().contains(&group)
                && !guarded.inflight.contains(&group)
                && guarded.file.reservations.get(&group) != Some(&Reserved::PendingInvitation),
            "group is already admitted"
        );
        let occupied = self.occupied(&guarded);
        ensure!(
            occupied < MAX_GROUP_FILES,
            "group limit reached: this node keeps {occupied} group files and the limit is \
             {MAX_GROUP_FILES}; left, removed and unreadable groups count too, and nothing is \
             deleted automatically"
        );
        let mut next = guarded.file.clone();
        {
            let held = self.held.lock().unwrap();
            // Entries from a crash or a failed release are stale: drop them now.
            next.reservations.retain(|id, kind| {
                *kind == Reserved::PendingInvitation
                    || (guarded.inflight.contains(id) && !held.contains(id))
            });
        }
        next.reservations.insert(group, kind);
        self.commit(&mut guarded, next)?;
        guarded.inflight.insert(group);
        self.reserved
            .store(guarded.inflight.len(), Ordering::Relaxed);
        self.refresh_places(&guarded);
        Ok(Reservation {
            admission: Arc::clone(self),
            group,
            finished: false,
        })
    }

    pub(crate) fn invitation_clock_floor(&self) -> u64 {
        self.guarded.lock().unwrap().file.invitation_clock_floor
    }

    pub(crate) fn save_invitation_clock_floor(&self, now: u64) -> Result<()> {
        let mut guarded = self.guarded.lock().unwrap();
        if now > guarded.file.invitation_clock_floor {
            let mut next = guarded.file.clone();
            next.invitation_clock_floor = now;
            self.commit(&mut guarded, next)?;
        }
        Ok(())
    }

    /// Reserve a pending place for the invitation `offer` of `group` (E-74). The group's first
    /// open invitation takes its `reservations` entry, as on older nodes; a further outbound one,
    /// for a group this node keeps, is listed in `more_invitations`, up to
    /// `MAX_GROUP_INVITATIONS` in one group. An inbound invitation is still the only one of its
    /// group. Every open invitation counts toward `MAX_INVITATIONS`.
    pub(crate) fn reserve_invitation(
        &self,
        group: NodeId,
        offer: Uuid,
        outbound: bool,
        now: u64,
    ) -> Result<()> {
        let mut guarded = self.guarded.lock().unwrap();
        ensure!(
            !guarded.inflight.contains(&group),
            "group already has an outstanding invitation or operation"
        );
        let held = self.held.lock().unwrap().contains(&group);
        ensure!(!outbound || held, "invitation group admission changed");
        let open = guarded.file.pending_in(group);
        ensure!(
            open == 0 || outbound,
            "group already has an outstanding invitation or operation"
        );
        ensure!(
            open < MAX_GROUP_INVITATIONS,
            "group already has {MAX_GROUP_INVITATIONS} open invitations; invite the next person \
             once one of them is accepted, declined or expired"
        );
        ensure!(
            held || self.occupied(&guarded) < MAX_GROUP_FILES,
            "group limit reached"
        );
        ensure!(
            guarded.file.pending() < MAX_INVITATIONS,
            "pending invitation limit reached"
        );
        let mut next = guarded.file.clone();
        next.reservations.retain(|id, kind| {
            *kind == Reserved::PendingInvitation || guarded.inflight.contains(id)
        });
        if next.reservations.get(&group) == Some(&Reserved::PendingInvitation) {
            next.more_invitations.push(OpenOffer { group, offer });
            next.more_invitations.sort();
        } else {
            next.reservations.insert(group, Reserved::PendingInvitation);
        }
        next.invitation_clock_floor = next.invitation_clock_floor.max(now);
        self.commit(&mut guarded, next)
    }

    /// Is `offer` of `group` one of the further open invitations, with its own stage file?
    pub(crate) fn is_further_invitation(&self, group: NodeId, offer: Uuid) -> bool {
        self.guarded
            .lock()
            .unwrap()
            .file
            .more_invitations
            .contains(&OpenOffer { group, offer })
    }

    /// The further open invitations (E-74), each with its own stage file.
    pub(crate) fn further_invitations(&self) -> Vec<OpenOffer> {
        self.guarded.lock().unwrap().file.more_invitations.clone()
    }

    /// Does any open invitation hold `group`, its first or a further one?
    pub(crate) fn holds_invitation(&self, group: NodeId) -> bool {
        self.guarded.lock().unwrap().file.pending_in(group) > 0
    }

    /// Drop the pending place of `offer` in `group` from `next`: its further entry if it has one,
    /// otherwise the group's `reservations` entry.
    fn drop_pending(next: &mut StoreFile, group: NodeId, offer: Uuid) {
        let further = OpenOffer { group, offer };
        if next.more_invitations.contains(&further) {
            next.more_invitations.retain(|open| *open != further);
        } else if next.reservations.get(&group) == Some(&Reserved::PendingInvitation) {
            next.reservations.remove(&group);
        }
    }

    pub(crate) fn closed_invitations(&self) -> Vec<ClosedInvitation> {
        self.guarded.lock().unwrap().file.closed_invitations.clone()
    }

    /// Close and release the reservation in a single store update. A closed record stays until
    /// its own expiry; only if the global cap of 1,024 or the per-contact cap of 128 is exceeded
    /// does a closed record leave (never an open invitation). The contact's own oldest record
    /// leaves first; a record whose decline is still unsent leaves last. Returns the record that
    /// left, if any.
    pub(crate) fn close_invitation(
        &self,
        marker: ClosedInvitation,
        now: u64,
    ) -> Result<Option<ClosedInvitation>> {
        let mut guarded = self.guarded.lock().unwrap();
        let mut next = guarded.file.clone();
        Self::drop_pending(&mut next, marker.group, marker.offer);
        next.invitation_clock_floor = next.invitation_clock_floor.max(now);
        if let Some(row) = next
            .closed_invitations
            .iter_mut()
            .find(|row| row.offer == marker.offer && row.group == marker.group)
        {
            *row = marker;
        } else {
            next.closed_invitations.push(marker);
        }
        next.closed_invitations
            .sort_by_key(|row| (row.expires_ms, row.group, row.offer));
        let pick = |rows: &[ClosedInvitation], within: Option<NodeId>| {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| within.is_none_or(|peer| row.peer == Some(peer)))
                .min_by_key(|(_, row)| (row.decline_unsent, row.expires_ms, row.group, row.offer))
                .map(|(index, _)| index)
        };
        let over_contact = marker.peer.filter(|peer| {
            next.closed_invitations
                .iter()
                .filter(|row| row.peer == Some(*peer))
                .count()
                > MAX_CLOSED_INVITATIONS_PER_CONTACT
        });
        let evicted = if let Some(peer) = over_contact {
            pick(&next.closed_invitations, Some(peer))
                .map(|index| next.closed_invitations.remove(index))
        } else if next.closed_invitations.len() > MAX_CLOSED_INVITATIONS {
            pick(&next.closed_invitations, None).map(|index| next.closed_invitations.remove(index))
        } else {
            None
        };
        self.commit(&mut guarded, next)?;
        Ok(evicted)
    }

    /// Drop closed records whose invitation expired more than [CLOSED_RETENTION_MS] ago. While
    /// live, a closed record is the replay and second-answer protection; after expiry,
    /// `require_live` refuses the invitation anyway, and the short grace keeps the row visible
    /// on the owner screens for a day. The clock floor rises to `now` in the same commit so a
    /// clock that jumped forward to prune and back cannot make the offer new again.
    pub(crate) fn prune_closed_invitations(&self, now: u64) -> Result<Vec<ClosedInvitation>> {
        let mut guarded = self.guarded.lock().unwrap();
        let stale =
            |row: &ClosedInvitation| row.expires_ms.saturating_add(CLOSED_RETENTION_MS) <= now;
        if !guarded.file.closed_invitations.iter().any(stale) {
            return Ok(Vec::new());
        }
        let mut next = guarded.file.clone();
        let (expired, live) = next
            .closed_invitations
            .drain(..)
            .partition::<Vec<_>, _>(stale);
        next.closed_invitations = live;
        next.invitation_clock_floor = next.invitation_clock_floor.max(now);
        self.commit(&mut guarded, next)?;
        Ok(expired)
    }

    pub(crate) fn invitation_groups(&self) -> Vec<NodeId> {
        self.guarded
            .lock()
            .unwrap()
            .file
            .reservations
            .iter()
            .filter_map(|(group, kind)| (*kind == Reserved::PendingInvitation).then_some(*group))
            .collect()
    }

    /// Release the pending place of `offer` in `group` (its stage was never saved, or is gone).
    pub(crate) fn release_invitation(&self, group: NodeId, offer: Uuid) -> Result<()> {
        let mut guarded = self.guarded.lock().unwrap();
        let mut next = guarded.file.clone();
        Self::drop_pending(&mut next, group, offer);
        self.commit(&mut guarded, next)
    }

    /// Release the `reservations` entry of a group's first open invitation, whose stage file is
    /// missing at start-up; the group's further ones keep theirs.
    pub(crate) fn release_first_invitation(&self, group: NodeId) -> Result<()> {
        let mut guarded = self.guarded.lock().unwrap();
        if guarded.file.reservations.get(&group) == Some(&Reserved::PendingInvitation) {
            let mut next = guarded.file.clone();
            next.reservations.remove(&group);
            self.commit(&mut guarded, next)?;
        }
        Ok(())
    }

    /// End a reservation. `saved` means the group file now exists. A failure to rewrite the store
    /// changes nothing the node relies on: the stale mark is cleaned at the next start or
    /// reservation.
    fn finish(&self, group: NodeId, saved: bool) {
        let mut guarded = self.guarded.lock().unwrap();
        if saved {
            self.held.lock().unwrap().insert(group);
        }
        guarded.inflight.remove(&group);
        self.reserved
            .store(guarded.inflight.len(), Ordering::Relaxed);
        let mut next = guarded.file.clone();
        next.reservations.remove(&group);
        let _ = self.commit(&mut guarded, next);
        self.refresh_places(&guarded);
    }

    /// Clear reservations a crash left behind. A reservation whose group file exists means the
    /// write finished; one without a file means it did not, so a temporary file left by that
    /// write is removed and the ID is free again. Run once, after the node holds its state lock.
    pub(crate) fn reconcile(&self, groups: &Path) -> Result<Reconciled> {
        let mut guarded = self.guarded.lock().unwrap();
        let mut result = Reconciled::default();
        if guarded.file.reservations.is_empty() {
            return Ok(result);
        }
        let held = self.held.lock().unwrap().clone();
        for (group, kind) in &guarded.file.reservations {
            if *kind == Reserved::PendingInvitation {
                continue;
            }
            if held.contains(group) {
                result.completed += 1;
            } else {
                result.abandoned += 1;
                storage::discard_private_temporary(
                    &groups.join(format!("{group}.json")),
                    guarded.owner,
                    STATE_BYTES,
                )?;
            }
        }
        let mut next = guarded.file.clone();
        next.reservations
            .retain(|_, kind| *kind == Reserved::PendingInvitation);
        self.commit(&mut guarded, next)?;
        Ok(result)
    }

    /// Counts for status and `group list`. Takes no store lock, so it never waits for a file sync.
    pub(crate) fn summary(&self) -> Value {
        let files = self.held.lock().unwrap().len();
        json!({
            "limit": MAX_GROUP_FILES,
            "files": files,
            "reserved": self.reserved.load(Ordering::Relaxed),
            "over_limit": files > MAX_GROUP_FILES,
        })
    }

    pub(crate) fn decisions(&self, group: NodeId) -> Vec<Decision> {
        self.all_decisions()
            .iter()
            .filter(|decision| decision.group == group)
            .cloned()
            .collect()
    }

    /// The node's identity, which every group file and store is bound to.
    pub(crate) fn owner(&self) -> NodeId {
        self.guarded.lock().unwrap().owner
    }

    /// Every committed decision, as one snapshot. Takes no store lock.
    pub(crate) fn all_decisions(&self) -> Arc<Vec<Decision>> {
        Arc::clone(&self.snapshot.lock().unwrap())
    }

    /// Tests only: hold the store's mutex, as a blocking thread does across a file sync.
    #[cfg(test)]
    pub(crate) fn hold_store(&self) -> impl Sized + '_ {
        self.guarded.lock().unwrap()
    }

    /// Does the store hold a decision or a reservation mark for `group`?
    pub(crate) fn has_marks(&self, group: NodeId) -> bool {
        let guarded = self.guarded.lock().unwrap();
        guarded.file.reservations.contains_key(&group)
            || guarded.file.pending_in(group) > 0
            || guarded
                .file
                .decisions
                .iter()
                .any(|decision| decision.group == group)
    }

    /// Forget `group` (D-28 question 5): its saved decisions and reservation marks go, and its
    /// place is free. The caller holds the group's lock and has already removed the group file, so
    /// no reservation for it is in flight. Returns how many decisions were removed. If the store
    /// cannot be written the file is gone but the decisions stay: harmless, and a second `forget`
    /// removes them.
    pub(crate) fn forget(&self, group: NodeId) -> Result<usize> {
        let mut guarded = self.guarded.lock().unwrap();
        ensure!(
            !guarded.inflight.contains(&group) && guarded.file.pending_in(group) == 0,
            "an operation on this group is running"
        );
        self.held.lock().unwrap().remove(&group);
        let mut next = guarded.file.clone();
        let before = next.decisions.len();
        next.decisions.retain(|decision| decision.group != group);
        next.reservations.remove(&group);
        let removed = before - next.decisions.len();
        self.commit(&mut guarded, next)?;
        Ok(removed)
    }

    /// Keep the last message number this node used in `group` (D-43), so a re-join numbers above
    /// it. Saved before a forget removes the message file, so a failed forget that is asked again
    /// still finds the note. A larger number replaces a smaller one for the same group and a
    /// smaller number never lowers it; past `MAX_MESSAGE_NOTES` the oldest note is dropped.
    pub(crate) fn note_message_number(&self, group: NodeId, last_seq: u64) -> Result<()> {
        // Forget clears a check even when no local number was reserved.
        self.update_note(group, last_seq, None)
    }

    fn update_note(
        &self,
        group: NodeId,
        last_seq: u64,
        mut number_check: Option<NumberCheck>,
    ) -> Result<()> {
        let mut guarded = self.guarded.lock().unwrap();
        let mut next = guarded.file.clone();
        let prior = next.message_notes.iter().find(|note| note.group == group);
        if let (Some(check), Some(old)) =
            (&mut number_check, prior.and_then(|note| note.number_check))
        {
            check.report_floor = check.report_floor.max(old.report_floor);
        }
        let last_seq = prior.map_or(last_seq, |note| note.last_seq.max(last_seq));
        next.message_notes.retain(|note| note.group != group);
        if last_seq != 0 || number_check.is_some() {
            next.message_notes.push(MessageNote {
                group,
                last_seq,
                number_check,
            });
        }
        if next.message_notes.len() > MAX_MESSAGE_NOTES {
            next.message_notes.remove(0);
        }
        self.commit(&mut guarded, next)
    }

    /// The saved last message number of a forgotten `group`, if a note is kept (D-43).
    pub(crate) fn message_note(&self, group: NodeId) -> Option<u64> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .find(|note| note.group == group)
            .map(|note| note.last_seq)
            .filter(|seq| *seq != 0)
    }

    /// Read both floors and the gate from one snapshot. A prior report still
    /// proves a number was used, but only the exact admission opens the gate.
    pub(crate) fn signing_floor(&self, group: NodeId, rejoin: Option<EventId>) -> Result<u64> {
        let notes = self.notes.lock().unwrap();
        let note = notes.iter().find(|note| note.group == group);
        let check = note.and_then(|note| note.number_check);
        ensure!(
            rejoin.is_none() || check.map(|row| row.admission) == rejoin,
            NUMBER_WAIT
        );
        Ok(note
            .map_or(0, |row| row.last_seq)
            .max(check.map_or(0, |row| row.report_floor)))
    }

    /// Keep `decision`, replacing an earlier decision about the same exact introduction. The
    /// in-memory store changes only after the file was written.
    pub(crate) fn decide(&self, decision: Decision) -> Result<()> {
        self.decide_then(decision, || Ok(()))
    }

    #[cfg(test)]
    pub(super) fn write_lock_available(&self) -> bool {
        self.guarded.try_lock().is_ok()
    }

    /// Save approval before publishing a local replacement. The caller holds the group lock
    /// across both writes, so another operation on this group cannot change this decision.
    /// If the process stops between writes, the decision only applies once the exact add is current.
    pub(super) fn decide_then(
        &self,
        decision: Decision,
        save: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let position = |file: &StoreFile| {
            file.decisions.iter().position(|held| {
                held.names(decision.group, decision.old, decision.new, &decision.event)
            })
        };
        let previous = {
            let mut guarded = self.guarded.lock().unwrap();
            let mut next = guarded.file.clone();
            let previous = if let Some(index) = position(&next) {
                Some(std::mem::replace(
                    &mut next.decisions[index],
                    decision.clone(),
                ))
            } else {
                ensure!(
                    next.decisions.len() < MAX_DECISIONS,
                    "the node already keeps {MAX_DECISIONS} key decisions"
                );
                next.decisions.push(decision.clone());
                None
            };
            self.commit(&mut guarded, next)?;
            previous
        };

        if let Err(error) = save() {
            // Roll back only this decision. Other groups may have changed the store during
            // the group-file write. The group save checks the file after a post-rename error.
            let mut guarded = self.guarded.lock().unwrap();
            let mut next = guarded.file.clone();
            if let Some(index) = position(&next) {
                if let Some(previous) = previous {
                    next.decisions[index] = previous;
                } else {
                    next.decisions.remove(index);
                }
            }
            return match self.commit(&mut guarded, next) {
                Ok(()) => Err(error),
                Err(rollback) => {
                    Err(error.context(format!("key decision rollback failed: {rollback}")))
                }
            };
        }
        Ok(())
    }
}
