//! Private per-group message store (E-7 group messages, build step 2; docs/group-messages-spec.md
//! §§2, 4-6, 8-9 and mismatches GM-R9, GM-R11, GM-R12, GM-R13; decisions D-17, D-28, D-29, D-32,
//! D-41).
//!
//! One identity-bound file per admitted group ID, `<control>.group-messages/<group>.json`, beside
//! the membership file and never inside it: membership version 1 and `groupstate` stay as they
//! were. The store holds signed items (messages, text-free stubs, retracts and retracts still
//! waiting for their target) plus `next_seq` and one watermark per author. The caller holds the
//! group's transaction lock and the node's state lock (see `messages_api.rs`); suppression takes
//! the shared outbox lock last.
//!
//! Every change is made on a copy and saved with one atomic file replacement; the copy becomes
//! the store only after the save. A caller therefore never sees a send reported as saved before
//! the file holds it, and a restart never reuses a sequence number: the number is written
//! before the item is signed (GM-R13).
//!
//! # What is stored
//!
//! * `message` - signed header, signature and the sealed salt and text (XChaCha20-Poly1305 under
//!   the identity's at-rest key, bound to this group and message ID).
//! * `stub` - the signed header and signature only: a blocked or locally forgotten message
//!   (`hidden`), or one an earlier retract covered when it arrived.
//! * `retract` - a signed retract whose authority is proven (an admin, or the author of a
//!   message this store holds). It is the proof catch-up serves beside a stub.
//! * `pending_retract` - a member's retract of a message not seen yet, kept until its target
//!   shows who wrote it (§5). At most 64, inside the stub budget; the 65th is refused.
//!
//! A retracted target keeps its own `retracted` mark, so pruning the retract record later cannot
//! make the message look live again.
//!
//! # Limits
//!
//! 256 messages and 256 stubs/retracts/pending retracts per group, 1 MiB for the whole file,
//! 30 days (D-17, spec §8). Count and byte limits are always active and evict the oldest record
//! first. Age pruning needs a set clock (`CLOCK_SET_MS`) and does nothing in the first 24 hours
//! of running time after each start (§9, as E-15). Whenever a record leaves the store its
//! author's watermark rises to its sequence number. A delayed copy of anything at or below the
//! watermark that the store no longer holds is refused as unavailable (GM-Q4, D-41): forgetting
//! suppression evidence can never bring retracted or hidden text back.
use super::Group;
use super::message_outbox::DeliveryBudget;
use crate::storage;
use anyhow::{Context, Result, ensure};
use pathweft_core::group::{
    GroupMessage, History, Item, LogTip, MAX_EVENTS, MAX_SEEN, MembershipView, MessageError,
    MessageFingerprint, MessageId, Retract, RetractAuthority, SALT_BYTES, Signed, Stub, TipsError,
    ViewError, check_text, retract_authority,
};
use pathweft_core::{Identity, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

#[path = "chat_order.rs"]
mod chat_order;

const STORE_VERSION: u8 = storage::version::GROUP_MESSAGES;
pub(crate) const MAX_MESSAGES: usize = 256; // §8, D-17
pub(crate) const MAX_STUBS: usize = 256; // §8, D-17
/// A partition of the stub budget (§5, GM-R11), not an extra allowance.
pub(crate) const MAX_PENDING_RETRACTS: usize = 64;
/// One mebibyte for the whole serialized file, including the watermarks and `next_seq`.
pub(crate) const MAX_STORE_BYTES: usize = 1 << 20;
pub(crate) const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// At most two distinct signed items for one `(author, seq)` (§4).
const MAX_FORK: usize = 2;
/// A sealed text is `0x01 || nonce(24) || ciphertext || tag(16)` over `salt || len || text`.
const SEALED_MIN: usize = 1 + 24 + 16 + SALT_BYTES + 2 + 1;
const SEALED_MAX: usize = 1 + 24 + 16 + SALT_BYTES + 2 + pathweft_core::group::MAX_GROUP_TEXT_BYTES;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) messages: usize,
    pub(crate) stubs: usize,
    pub(crate) pending: usize,
    pub(crate) bytes: usize,
    pub(crate) retention_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            messages: MAX_MESSAGES,
            stubs: MAX_STUBS,
            pending: MAX_PENDING_RETRACTS,
            bytes: MAX_STORE_BYTES,
            retention_ms: RETENTION_MS,
        }
    }
}

/// What the caller knows about time. `wall` is the device clock when it is set (on or after
/// `CLOCK_SET_MS`), `grace_over` is false during the first 24 hours of running time.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Clock {
    pub(crate) wall: Option<u64>,
    pub(crate) grace_over: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Message,
    Stub,
    Retract,
    PendingRetract,
}

/// The retract that covers a message, kept with the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retraction {
    #[serde(with = "hex32")]
    pub(crate) id: MessageId,
    pub(crate) by: NodeId,
    pub(crate) by_admin: bool,
}

pub(super) mod hex32 {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut bytes = [0_u8; 32];
        if text.len() != 64 {
            return Err(de::Error::custom("expected 64 hexadecimal digits"));
        }
        hex::decode_to_slice(&text, &mut bytes).map_err(de::Error::custom)?;
        Ok(bytes)
    }
}

mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        STANDARD.decode(text).map_err(de::Error::custom)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordFile {
    kind: Kind,
    #[serde(with = "base64_bytes")]
    signed: Vec<u8>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "storage::optional_base64"
    )]
    sealed: Option<Vec<u8>>,
    arrival: u64,
    received_at_ms: u64,
    #[serde(default, skip_serializing_if = "DeliveryBudget::is_default")]
    delivery: DeliveryBudget,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retracted: Option<Retraction>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreFile {
    version: u8,
    owner: NodeId,
    group: NodeId,
    next_seq: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    floors: BTreeMap<NodeId, u64>,
    records: Vec<RecordFile>,
}

#[derive(Clone)]
struct Record {
    kind: Kind,
    signed: Signed,
    /// The message a retract names.
    target: Option<MessageId>,
    sealed: Option<Vec<u8>>,
    arrival: u64,
    received_at_ms: u64,
    delivery: DeliveryBudget,
    hidden: bool,
    retracted: Option<Retraction>,
}

impl Record {
    /// Keep only the signed header. It still answers receipts, duplicates and references.
    fn erase_text(&mut self) {
        self.kind = Kind::Stub;
        self.hidden = true;
        self.sealed = None;
        self.delivery = DeliveryBudget::default();
    }

    fn visible_in_chat(&self, blocked: &[NodeId]) -> bool {
        matches!(self.kind, Kind::Message | Kind::Stub)
            && !self.hidden
            && !blocked.contains(&self.author())
    }

    fn id(&self) -> MessageId {
        self.signed.id()
    }

    fn author(&self) -> NodeId {
        self.signed.author()
    }

    fn is_message_class(&self) -> bool {
        self.kind == Kind::Message
    }
}

/// Why a verified new item is not stored.
enum Gate {
    Unavailable { author: NodeId, seq: u64 },
    ForkIgnored { author: NodeId, seq: u64 },
}

impl Gate {
    fn outcome(self) -> Intake {
        match self {
            Self::Unavailable { author, seq } => {
                Intake::Refused(Refusal::Unavailable { author, seq })
            }
            Self::ForkIgnored { author, seq } => Intake::ForkIgnored { author, seq },
        }
    }
}

/// How much a commit must prove before the caller may act on it (see [`MessageStore::commit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Durability {
    /// Received data: a write that replaced the file counts even if the folder sync failed.
    Intake,
    /// A sequence number or item the owner is about to release: the folder sync must succeed.
    Released,
}

/// The membership evidence of one group, as the intake and send paths see it.
pub(crate) struct Membership<'a> {
    group: [u8; 32],
    pub(super) resolution: &'a pathweft_core::group::Resolution,
    history: History<'a>,
    checked: Vec<&'a pathweft_core::group::Event>,
    views: BTreeMap<Vec<LogTip>, MembershipView>,
}

impl<'a> Membership<'a> {
    pub(super) fn new(group: NodeId, log: &'a Group) -> Self {
        Self {
            group: *group.as_bytes(),
            resolution: &log.resolution,
            history: History::new(log.held.values().map(|held| &held.event)),
            checked: log
                .held
                .values()
                .filter(|held| held.signature_checked)
                .map(|held| &held.event)
                .collect(),
            views: BTreeMap::new(),
        }
    }

    /// Test hook: see [`History::with_prefix_len`].
    #[cfg(test)]
    pub(crate) fn with_prefix_len(mut self, len: usize) -> Self {
        self.history = self.history.with_prefix_len(len);
        self
    }

    fn view(&mut self, tips: &[LogTip]) -> Result<MembershipView, ViewError> {
        if let Some(view) = self.views.get(tips) {
            return Ok(view.clone());
        }
        let mut resolver = pathweft_core::group::Resolver::default();
        for event in &self.checked {
            resolver.seed_checked(event);
        }
        let view = self.history.view_at(self.group, tips, &mut resolver)?;
        self.views.insert(tips.to_vec(), view.clone());
        Ok(view)
    }

    /// Compare signed membership views, never wall clocks or per-author numbers.
    /// Use effective exits, since concurrent adds can change who introduced a member.
    /// Only completed absences count, even when reading a group after another exit.
    fn return_gaps(
        &self,
        owner: NodeId,
        rows: &[&Record],
        first: usize,
        end: usize,
        latest: bool,
    ) -> Vec<usize> {
        use pathweft_core::group::Report;
        let mut exits = Vec::new();
        let mut away = None;
        for (id, effect) in &self.resolution.membership_effects {
            match effect {
                Report::MemberRemoved { member, .. } if *member == owner => away = Some(*id),
                Report::MemberAdded { member, .. } if *member == owner => exits.extend(away.take()),
                _ => {}
            }
        }
        if exits.is_empty() {
            return Vec::new();
        }
        let mut resolver = pathweft_core::group::Resolver::default();
        for event in &self.checked {
            resolver.seed_checked(event);
        }
        let mut periods = BTreeMap::new();
        let mut placed = 0;
        let mut gaps = Vec::new();
        // Scan the whole visible order up to this page. A boundary belongs to
        // the page with the first post after it, including at offset zero.
        for (index, record) in rows[..end].iter().enumerate() {
            let tips = &record.signed.header().log_tips;
            let period = *periods.entry(tips).or_insert_with(|| {
                let Ok((view, _)) = self.history.resolution_at(self.group, tips, &mut resolver)
                else {
                    return 0;
                };
                let periods = super::messages_api::membership_periods(&view);
                periods.get(&owner).map_or(0, |held| {
                    exits
                        .iter()
                        .rposition(|exit| held.contains(exit))
                        .map_or(0, |i| i + 1)
                })
            });
            if index >= first {
                gaps.extend((placed..period).map(|_| index - first));
            }
            placed = placed.max(period);
            if placed == exits.len() {
                break;
            }
        }
        if latest {
            gaps.extend((placed..exits.len()).map(|_| end - first));
        }
        gaps
    }

    /// The tips a send cites (spec §13, "Step 2 as built"): the accepted open branches, plus the
    /// rejected events that must be named for a receiver to resolve the membership this node
    /// holds. Every trial resolution starts from the signature checks already made.
    pub(crate) fn send_tips(&self) -> Result<Vec<LogTip>, TipsError> {
        let checked = &self.checked;
        self.history.send_tips(self.group, &mut || {
            let mut resolver = pathweft_core::group::Resolver::default();
            for event in checked {
                resolver.seed_checked(event);
            }
            resolver
        })
    }
}

pub(crate) struct Env<'a, 'g> {
    pub(crate) identity: &'a Identity,
    pub(crate) membership: &'a mut Membership<'g>,
    pub(crate) clock: Clock,
    /// Is this author on the owner's personal block list? Asked for every message.
    pub(crate) blocked: &'a dyn Fn(&NodeId) -> bool,
    /// Catch-up Sync intake also checks historical access and D-43 witnesses.
    pub(crate) catchup: bool,
    /// Current members whose key introductions are accepted locally. A personal
    /// block hides text but does not undo authority of a held signed header.
    pub(crate) witness_members: Option<&'a BTreeSet<NodeId>>,
}

/// Why an item was not taken in. None of these gets a receipt (§4: missing or ambiguous
/// evidence claims no message ID).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Malformed(MessageError),
    /// The cited membership evidence is unknown, ambiguous or incomplete. Membership catch-up
    /// may supply it; the item can be offered again.
    NoView(ViewError),
    /// The author was not a member at the view the item cites.
    NotMember,
    BadSignature,
    /// A retract by someone who may not retract that message.
    NotAuthorised,
    /// A retract names another retract, not a message.
    TargetNotMessage,
    /// At or below this author's watermark and not held: its suppression evidence may be gone
    /// (D-41). An unavailable gap, never stored.
    Unavailable {
        author: NodeId,
        seq: u64,
    },
    /// A catch-up stub and the retract sent with it name different messages. Judged after both
    /// signatures are checked, so it is `invalid`, never `malformed` (the malformed limit counts
    /// only items that do not decode).
    TargetMismatch,
    /// A member's retract of a message not seen yet, with 64 such retracts already waiting
    /// (§5, GM-R11). The new one is refused; no waiting retract of anyone is evicted.
    PendingRetractsFull,
    /// The owner was not a member at the cited view.
    NotEligible,
    /// The historically valid component needs a direct citation by a current member.
    MissingWitness {
        component: MessageFingerprint,
        author: NodeId,
    },
    /// Catch-up Sync never restores an item the owner authored.
    OwnAuthored,
}

/// Two different items signed with one `(author, seq)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    pub(crate) author: NodeId,
    pub(crate) seq: u64,
    pub(crate) ids: [MessageId; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoredKind {
    /// A visible message: an app may be told.
    Message,
    /// A blocked author's message kept as a text-free stub. Never shown, never wakes an app.
    Hidden,
    /// A message an earlier retract already covered: no text was written.
    RetractedOnArrival,
    /// A valid retract. `marked` says a held message was newly marked retracted and `visible`
    /// that the message was one an app could see.
    Retract { marked: bool, visible: bool },
    /// A member's retract of a message not seen yet; it is held until the target shows its author.
    PendingRetract,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    pub(crate) id: MessageId,
    pub(crate) kind: StoredKind,
    pub(crate) conflict: Option<Conflict>,
    /// The sender's time of sending when it is showable (a message only).
    pub(crate) sent_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Intake {
    Stored(Stored),
    /// Already held in some form, and this copy's signature checked out: nothing changed, and the
    /// pairwise receipt may still go out.
    Duplicate {
        id: MessageId,
    },
    /// A valid third distinct item for one `(author, seq)`: dropped, not stored, but the
    /// transport receipt still goes out so the sender stops retrying a valid copy (§4).
    ForkIgnored {
        author: NodeId,
        seq: u64,
    },
    Refused(Refusal),
}

impl Intake {
    /// May the caller answer with a delivery receipt? Only for a verified item that is held or
    /// was dropped as a further fork.
    pub(crate) fn receipt_allowed(&self) -> bool {
        !matches!(self, Self::Refused(_))
    }
}

/// Why a send or retract was put off. Nothing was written and no sequence number was used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Deferral {
    /// The node holds no accepted membership event for the group.
    NoHistory,
    /// More than eight accepted open branches (D-41): an admin clears it with any membership
    /// change.
    TooManyBranches(usize),
    /// The accepted open branches resolve to a different membership than everything the node
    /// holds, and no set of at most eight tips (with the trial limit) resolves to the same one.
    /// A rejected event that shields an older one has to be named, and there are too many.
    NoEquivalentTips,
    /// Two held events share the 8-byte prefix of an open branch.
    AmbiguousPrefix(LogTip),
    /// The membership evidence for the open branches is incomplete.
    Evidence(ViewError),
    /// The owner is not a member at the current view.
    NotMember,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Saved {
    pub(crate) id: MessageId,
    pub(crate) fingerprint: MessageFingerprint,
    pub(crate) seq: u64,
    pub(crate) wire: Vec<u8>,
    pub(crate) received_at_ms: u64,
    pub(crate) delivery: DeliveryBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    Saved(Saved),
    Deferred(Deferral),
    Refused(Refusal),
}

/// The result of signing several texts in one job and one write (the parts of one long
/// text): either every text is saved, or none is.
pub(crate) enum Many {
    Saved(Vec<Saved>),
    Deferred(Deferral),
    Refused(Refusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Message,
    Hidden,
    /// A text-free stub of a retracted message.
    RetractedStub,
    Retract,
    PendingRetract,
}

/// A read of one stored record, for the owner and the tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: MessageId,
    pub(crate) kind: EntryKind,
    pub(crate) author: NodeId,
    pub(crate) seq: u64,
    pub(crate) sent_at_ms: u64,
    pub(crate) seen: Vec<MessageFingerprint>,
    /// The held records the `seen` fingerprints name, ascending.
    pub(crate) seen_ids: Vec<MessageId>,
    pub(crate) target: Option<MessageId>,
    pub(crate) received_at_ms: u64,
    pub(crate) text: Option<String>,
    pub(crate) retracted: Option<Retraction>,
}

/// A chat page contains only visible messages and text-free placeholders. It never
/// needs the owner's graph of other records or the identity of a retracting admin.
pub(crate) struct ChatRow {
    pub(crate) id: MessageId,
    pub(crate) author: NodeId,
    pub(crate) seq: u64,
    pub(crate) sent_at_ms: u64,
    pub(crate) received_at_ms: u64,
    pub(crate) text: Option<String>,
    /// Counted in [`ChatPage::earlier`].
    pub(crate) earlier: bool,
}

/// One page of the chat in chat order (E-72, `chat_order.rs`).
pub(crate) struct ChatPage {
    pub(crate) rows: Vec<ChatRow>,
    /// Insert before this zero-based row, or after the newest row at rows.len().
    pub(crate) return_gaps: Vec<usize>,
    /// The `start` of the next, older page.
    pub(crate) next: Option<usize>,
    /// The visible row that arrived last, which a chat passes back as `since`.
    pub(crate) last_arrived: Option<MessageId>,
    /// Only when `since` names a visible row: the IDs of the incoming texts (not the owner's,
    /// not retracted) that arrived after it and stand above a visible row that arrived no later
    /// than it, in ID order (at most every held message). Those on the page are marked `earlier`.
    /// A row that was there already and moved up is not one of them.
    pub(crate) earlier: Option<Vec<MessageId>>,
    /// D-141: for `start == 0`, the visible, non-retracted incoming message IDs of this exact
    /// snapshot so the built-in chat marks only what was here when the page was read.
    pub(crate) incoming: Option<Vec<MessageId>>,
}

/// One of the owner's own signed items, for the group outbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnItem {
    pub(crate) id: MessageId,
    pub(crate) seq: u64,
    pub(crate) retract: bool,
    pub(crate) wire: Vec<u8>,
    pub(crate) received_at_ms: u64,
    pub(crate) delivery: DeliveryBudget,
}

/// What catch-up may hand out for one ID (spec §5: never text of a retracted message).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Served {
    Message { wire: Vec<u8> },
    RetractedStub { stub: Vec<u8>, retract: Vec<u8> },
}

/// What catch-up serves for one requested fingerprint (§4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServedCatchup {
    Message { wire: Vec<u8> },
    Retract { wire: Vec<u8> },
    RetractedStub { stub: Vec<u8>, retract: Vec<u8> },
    Unavailable,
}

/// The kind of a servable record in the catch-up projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatchupKind {
    Message,
    Retract,
    RetractedStub,
}

/// The signed-header inputs of the retract component of a paired proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetractMeta {
    pub(crate) author: NodeId,
    pub(crate) seq: u64,
    pub(crate) tips: Vec<LogTip>,
    pub(crate) fingerprint: MessageFingerprint,
}

/// The bounded projection metadata of one held record (§4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatchupMeta {
    pub(crate) id: MessageId,
    pub(crate) fingerprint: MessageFingerprint,
    pub(crate) author: NodeId,
    pub(crate) seq: u64,
    pub(crate) tips: Vec<LogTip>,
    pub(crate) kind: CatchupKind,
    pub(crate) retract: Option<RetractMeta>,
}

/// One item of a Sync batch to apply in a single store transaction.
#[derive(Clone, Debug)]
pub(crate) enum SyncInput {
    Message(Vec<u8>),
    Retract(Vec<u8>),
    RetractedStub { stub: Vec<u8>, retract: Vec<u8> },
}

impl SyncInput {
    /// The signed authors of every component; the caller asks its block list for each.
    pub(crate) fn authors(&self) -> Vec<NodeId> {
        match self {
            Self::Message(wire) | Self::Retract(wire) => pathweft_core::group::peek_author(wire)
                .into_iter()
                .collect(),
            Self::RetractedStub { stub, retract } => {
                let mut out = Vec::new();
                if let Some(author) = pathweft_core::group::peek_author(stub) {
                    out.push(author);
                }
                if let Some(author) = pathweft_core::group::peek_author(retract) {
                    out.push(author);
                }
                out
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct MessageStore {
    owner: NodeId,
    group: NodeId,
    limits: Limits,
    next_seq: u64,
    floors: BTreeMap<NodeId, u64>,
    records: BTreeMap<MessageId, Record>,
    counter: u64,
    // Transaction-local only. Trials in a Sync batch carry their own changes;
    // a refused trial never cancels anything in the shared outbox.
    outboxes: Option<Arc<Mutex<super::message_outbox::GroupOutboxes>>>,
    new_suppressions: BTreeSet<MessageId>,
}

#[cfg(test)]
pub(crate) mod crash {
    //! Tests only: stop a commit just before or just after its file is written, the way a power
    //! cut does. The row is per thread so tests running side by side never meet.
    use std::cell::Cell;

    thread_local! {
        static ARMED: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    pub(crate) fn arm(point: &'static str) {
        ARMED.with(|armed| armed.set(Some(point)));
    }

    pub(crate) fn disarm() {
        ARMED.with(|armed| armed.set(None));
    }

    pub(super) fn hit(point: &str) -> bool {
        ARMED.with(|armed| armed.get() == Some(point))
    }
}

fn label(group: NodeId, id: MessageId) -> Vec<u8> {
    let mut label = b"group_messages\0".to_vec();
    label.extend_from_slice(group.as_bytes());
    label.extend_from_slice(&id);
    label
}

fn seal(identity: &Identity, group: NodeId, message: &GroupMessage) -> Result<Vec<u8>> {
    let mut plain = Zeroizing::new(Vec::with_capacity(SALT_BYTES + 2 + message.text().len()));
    plain.extend_from_slice(message.salt());
    plain.extend_from_slice(&(message.text().len() as u16).to_be_bytes());
    plain.extend_from_slice(message.text().as_bytes());
    Ok(identity.seal_at_rest(&label(group, message.id()), &plain)?)
}

/// `M || signature || salt || len || text`, rebuilt from the sealed blob.
fn open_wire(
    identity: &Identity,
    group: NodeId,
    record: &Record,
) -> Result<(Vec<u8>, GroupMessage)> {
    let sealed = record.sealed.as_ref().context("record has no text")?;
    let plain = identity
        .open_at_rest(&label(group, record.id()), sealed)
        .map_err(|_| anyhow::anyhow!("saved group message failed authentication"))?;
    let mut wire = record.signed.bytes().to_vec();
    wire.extend_from_slice(&plain);
    let message = GroupMessage::decode(&wire, *group.as_bytes())?;
    ensure!(message.id() == record.id(), "saved group message changed");
    Ok((wire, message))
}

fn fingerprint_of(record: &Record) -> MessageFingerprint {
    record.signed.fingerprint()
}

impl MessageStore {
    pub(crate) fn empty(owner: NodeId, group: NodeId, limits: Limits) -> Self {
        Self {
            owner,
            group,
            limits,
            next_seq: 1,
            floors: BTreeMap::new(),
            records: BTreeMap::new(),
            counter: 1,
            outboxes: None,
            new_suppressions: BTreeSet::new(),
        }
    }

    /// Open the store at `path`, or an empty one when there is no file. A file that is not this
    /// owner's or this group's, an unknown version, a record that does not decode or a store over
    /// its limits is an error; the file is never replaced or cleared.
    pub(crate) fn open(path: &Path, owner: NodeId, group: NodeId, limits: Limits) -> Result<Self> {
        let file: Option<StoreFile> = storage::read_private_json(path, limits.bytes)?;
        match file {
            None => Ok(Self::empty(owner, group, limits)),
            Some(file) => Self::from_file(file, owner, group, limits),
        }
    }

    /// Unlike a new send, a queued copy always has a pre-existing message
    /// store. Treat its disappearance like a read error, not a clean history.
    pub(super) fn check_live(
        path: &Path,
        owner: NodeId,
        group: NodeId,
        limits: Limits,
        boxes: &Mutex<super::message_outbox::GroupOutboxes>,
        enqueue: Option<MessageId>,
    ) -> Result<()> {
        let file = storage::read_private_json(path, limits.bytes)?
            .context("missing group message store")?;
        let store = Self::from_file(file, owner, group, limits)?;
        store.settle_outbox(&mut boxes.lock().unwrap())?;
        if let Some(id) = enqueue {
            ensure!(
                store.visible_target(id, &[]),
                "group message no longer available"
            );
        }
        Ok(())
    }

    fn from_file(file: StoreFile, owner: NodeId, group: NodeId, limits: Limits) -> Result<Self> {
        ensure!(
            file.version == STORE_VERSION,
            "unsupported group message store version"
        );
        ensure!(
            file.owner == owner && file.group == group,
            "group message store belongs to a different owner or group"
        );
        ensure!(file.next_seq >= 1, "invalid group message store sequence");
        ensure!(
            file.floors.len() <= MAX_EVENTS && file.floors.values().all(|floor| *floor >= 1),
            "invalid group message store watermarks"
        );
        let mut store = Self {
            owner,
            group,
            limits,
            next_seq: file.next_seq,
            floors: file.floors,
            records: BTreeMap::new(),
            counter: 1,
            outboxes: None,
            new_suppressions: BTreeSet::new(),
        };
        let mut arrivals = BTreeSet::new();
        for row in file.records {
            let record = store.decode_record(row)?;
            ensure!(
                arrivals.insert(record.arrival),
                "duplicate arrival in group message store"
            );
            store.counter = store.counter.max(
                record
                    .arrival
                    .checked_add(1)
                    .context("group message store arrival counter would overflow")?,
            );
            ensure!(
                record.author() != owner || record.signed.seq() < store.next_seq,
                "group message store reuses a sequence number"
            );
            ensure!(
                store.records.insert(record.id(), record).is_none(),
                "duplicate record in group message store"
            );
        }
        let (messages, others) = store.counts();
        ensure!(
            messages <= limits.messages && others <= limits.stubs,
            "group message store is over its limits"
        );
        ensure!(
            store.count_of(Kind::PendingRetract) <= limits.pending,
            "group message store holds too many pending retracts"
        );
        let mut forks = BTreeMap::<(NodeId, u64), usize>::new();
        for record in store.records.values() {
            *forks
                .entry((record.author(), record.signed.seq()))
                .or_default() += 1;
        }
        ensure!(
            forks.values().all(|count| *count <= MAX_FORK),
            "group message store holds too many forks"
        );
        Ok(store)
    }

    fn decode_record(&self, row: RecordFile) -> Result<Record> {
        let group = *self.group.as_bytes();
        let (signed, target) = match row.kind {
            Kind::Message | Kind::Stub => {
                let stub = Stub::decode(&row.signed, group)?;
                (stub.signed().clone(), None)
            }
            Kind::Retract | Kind::PendingRetract => {
                let retract = Retract::decode(&row.signed, group)?;
                (retract.signed().clone(), Some(retract.target()))
            }
        };
        match row.kind {
            Kind::Message => {
                let sealed = row.sealed.as_ref().context("message without text")?;
                ensure!(
                    (SEALED_MIN..=SEALED_MAX).contains(&sealed.len()),
                    "invalid saved group message size"
                );
                ensure!(!row.hidden, "a message cannot be hidden");
            }
            Kind::Stub => ensure!(row.sealed.is_none(), "a stub keeps no text"),
            Kind::Retract | Kind::PendingRetract => ensure!(
                row.sealed.is_none() && !row.hidden && row.retracted.is_none(),
                "invalid retract record"
            ),
        }
        row.delivery.validate()?;
        ensure!(
            row.delivery.is_default() || signed.author() == self.owner,
            "delivery settings on another member's item"
        );
        Ok(Record {
            kind: row.kind,
            signed,
            target,
            sealed: row.sealed,
            arrival: row.arrival,
            received_at_ms: row.received_at_ms,
            delivery: row.delivery,
            hidden: row.hidden,
            retracted: row.retracted,
        })
    }

    fn file(&self) -> StoreFile {
        StoreFile {
            version: STORE_VERSION,
            owner: self.owner,
            group: self.group,
            next_seq: self.next_seq,
            floors: self.floors.clone(),
            records: self
                .records
                .values()
                .map(|record| RecordFile {
                    kind: record.kind,
                    signed: record.signed.bytes().to_vec(),
                    sealed: record.sealed.clone(),
                    arrival: record.arrival,
                    received_at_ms: record.received_at_ms,
                    delivery: record.delivery,
                    hidden: record.hidden,
                    retracted: record.retracted,
                })
                .collect(),
        }
    }

    fn serialized(&self) -> Vec<u8> {
        serde_json::to_vec(&self.file()).expect("store serializes")
    }

    /// A local forget, a surviving mark or an accepted proof stops retries.
    /// A pending non-admin retract, on its own, cannot stop a live delivery.
    fn suppressed_targets(&self) -> BTreeSet<MessageId> {
        self.records
            .values()
            .filter_map(|record| {
                if record.kind == Kind::Retract {
                    record.target
                } else if record.hidden && record.author() == self.owner {
                    Some(record.id())
                } else {
                    record.retracted.map(|_| record.id())
                }
            })
            .collect()
    }

    pub(super) fn settle_outbox(
        &self,
        boxes: &mut super::message_outbox::GroupOutboxes,
    ) -> Result<()> {
        if boxes.get(self.group).is_some() {
            boxes.suppress(self.group, &self.suppressed_targets())?;
        }
        Ok(())
    }

    pub(super) fn bind_outboxes(
        &mut self,
        boxes: Arc<Mutex<super::message_outbox::GroupOutboxes>>,
    ) -> Result<()> {
        // A failed scrub or an interrupted previous commit must be repaired
        // before a subsequent transaction is allowed to prune its evidence.
        self.settle_outbox(&mut boxes.lock().unwrap())?;
        self.outboxes = Some(boxes);
        Ok(())
    }

    /// Write `next` as the store file, then make it the store.
    ///
    /// A write can report an error after its rename: the file was replaced but the folder sync
    /// failed, so a power cut could still bring the old file back. What that means depends on
    /// `durability`:
    ///
    /// * [`Durability::Intake`]: counts as saved when the file holds exactly `next`, as for the
    ///   membership file. A copy that is lost again is fetched again.
    /// * [`Durability::Released`]: counts as NOT saved. The caller is about to hand a sequence
    ///   number (or a signed item) to the network, and the old file would let it be used a
    ///   second time after a power cut. The error is returned and `self` is unchanged; a file
    ///   that already holds `next` only loses a number, never reuses one.
    fn commit(
        &mut self,
        mut next: Self,
        path: &Path,
        point: &'static str,
        durability: Durability,
    ) -> Result<()> {
        #[cfg(test)]
        ensure!(
            !crash::hit(&format!("{point}:before")),
            "injected crash before {point}"
        );
        let bytes = next.serialized();
        ensure!(
            bytes.len() <= self.limits.bytes,
            "group message store exceeds its size limit"
        );
        let targets = std::mem::take(&mut next.new_suppressions);
        if !targets.is_empty()
            && let Some(boxes) = &self.outboxes
        {
            // A bounded save can create and evict a retract proof in the same step.
            // Only those targets must be scrubbed first: after the rename a
            // restart would otherwise have no evidence left to repair them.
            let lost = targets
                .difference(&next.suppressed_targets())
                .copied()
                .collect();
            boxes.lock().unwrap().suppress(self.group, &lost)?;
        }
        let written = storage::discard_private_temporary(path, self.owner, self.limits.bytes)
            .and_then(|()| {
                storage::write_private_state(path, self.owner, &bytes, self.limits.bytes)
            });
        if let Err(error) = written {
            let counts_as_saved = durability == Durability::Intake
                && storage::private_state_matches(path, &bytes, self.limits.bytes);
            if !counts_as_saved {
                return Err(error);
            }
        }
        *self = next;
        #[cfg(test)]
        ensure!(
            !crash::hit(&format!("{point}:after")),
            "injected crash after {point}"
        );
        if !targets.is_empty()
            && let Some(boxes) = &self.outboxes
        {
            boxes.lock().unwrap().suppress(self.group, &targets)?;
        }
        let _ = point;
        Ok(())
    }

    // ---- reads ----

    pub(crate) fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Number above `last_seq` from now on (D-43, a re-joined group). Never lowers the counter.
    /// Held in memory until the next write persists it, which happens before anything is signed.
    pub(crate) fn raise_seq_above(&mut self, last_seq: u64) {
        self.next_seq = self.next_seq.max(last_seq.saturating_add(1));
    }

    /// The highest sequence number of `author` whose evidence may have left the store.
    pub(crate) fn watermark(&self, author: NodeId) -> Option<u64> {
        self.floors.get(&author).copied()
    }

    pub(crate) fn len(&self) -> usize {
        self.records.len()
    }

    pub(crate) fn contains(&self, id: &MessageId) -> bool {
        self.records.contains_key(id)
    }

    /// `(messages, stubs + retracts + pending retracts)`.
    pub(crate) fn counts(&self) -> (usize, usize) {
        let messages = self.count_of(Kind::Message);
        (messages, self.records.len() - messages)
    }

    fn count_of(&self, kind: Kind) -> usize {
        self.records
            .values()
            .filter(|record| record.kind == kind)
            .count()
    }

    pub(crate) fn serialized_len(&self) -> usize {
        self.serialized().len()
    }

    fn chat_row(&self, identity: &Identity, record: &Record) -> Result<ChatRow> {
        let text = if record.kind == Kind::Message && record.retracted.is_none() {
            Some(open_wire(identity, self.group, record)?.1.text().to_owned())
        } else {
            None
        };
        Ok(ChatRow {
            id: record.id(),
            author: record.author(),
            seq: record.signed.seq(),
            sent_at_ms: record.signed.header().sent_at_ms,
            received_at_ms: record.received_at_ms,
            text,
            earlier: false,
        })
    }

    /// Every held record in chat order (E-72): never above an item it had seen, one author's
    /// items by number, and the rest as they arrived, a late one just above the first item that
    /// had seen it (`chat_order.rs`). Records the chat does not show still link the others.
    fn in_chat_order(&self) -> Vec<&Record> {
        let records: Vec<&Record> = self.records.values().collect();
        let items: Vec<chat_order::Item> = records
            .iter()
            .map(|record| chat_order::Item {
                author: record.author(),
                seq: record.signed.seq(),
                fingerprint: fingerprint_of(record),
                seen: &record.signed.header().seen,
                arrival: record.arrival,
            })
            .collect();
        chat_order::order(&items)
            .into_iter()
            .map(|index| records[index])
            .collect()
    }

    /// An ID from a different group, a control row and a hidden message all look absent.
    pub(super) fn chat_message(
        &self,
        identity: &Identity,
        blocked: &[NodeId],
        id: MessageId,
    ) -> Result<ChatRow> {
        let record = self
            .records
            .get(&id)
            .filter(|record| record.visible_in_chat(blocked))
            .context("message unavailable")?;
        self.chat_row(identity, record)
    }

    /// Count only chat rows when paging. Neither hidden stubs nor control records can create
    /// a hole in an app page. Read just this page's text, with the latest page at offset zero.
    /// Every page is a slice of one order of the whole store (E-72), so for one state of the
    /// store no row is on two pages or on none.
    pub(super) fn chat_page(
        &self,
        identity: &Identity,
        blocked: &[NodeId],
        start: usize,
        limit: usize,
        since: Option<MessageId>,
        membership: Option<&Membership>,
    ) -> Result<ChatPage> {
        let rows: Vec<&Record> = self
            .in_chat_order()
            .into_iter()
            .filter(|record| record.visible_in_chat(blocked))
            .collect();
        let last_arrived = rows
            .iter()
            .max_by_key(|record| record.arrival)
            .map(|record| record.id());
        let earlier: Option<BTreeSet<MessageId>> = since
            .and_then(|since| rows.iter().find(|record| record.id() == since))
            .map(|anchor| {
                let mark = anchor.arrival;
                // The lowest row that was there already; the anchor itself is one.
                let bottom = rows
                    .iter()
                    .rposition(|record| record.arrival <= mark)
                    .unwrap_or(0);
                rows[..bottom]
                    .iter()
                    .filter(|record| {
                        record.arrival > mark
                            && record.kind == Kind::Message
                            && record.retracted.is_none()
                            && record.author() != identity.id()
                    })
                    .map(|record| record.id())
                    .collect()
            });
        let end = rows.len().saturating_sub(start);
        let first = end.saturating_sub(limit);
        let next = (first > 0).then(|| start + limit);
        let page = rows[first..end]
            .iter()
            .map(|record| {
                let mut row = self.chat_row(identity, record)?;
                row.earlier = earlier
                    .as_ref()
                    .is_some_and(|earlier| earlier.contains(&row.id));
                Ok(row)
            })
            .collect::<Result<_>>()?;
        let return_gaps = membership.map_or_else(Vec::new, |membership| {
            membership.return_gaps(identity.id(), &rows, first, end, start == 0)
        });
        let incoming = (start == 0).then(|| {
            rows.iter()
                .filter(|record| {
                    record.kind == Kind::Message
                        && record.retracted.is_none()
                        && record.author() != identity.id()
                })
                .map(|record| record.id())
                .collect()
        });
        Ok(ChatPage {
            return_gaps,
            rows: page,
            next,
            last_arrived,
            earlier: earlier.map(|earlier| earlier.into_iter().collect()),
            incoming,
        })
    }

    /// Read markers are local to the app. Include the whole retained set (at most 256
    /// messages), so a page boundary, clock change or retraction cannot skew its count. The
    /// preview is the last row in chat order, the one the chat shows at its bottom. The time is
    /// when the visible row that arrived last came, which may stand above the bottom row (E-77):
    /// the list of chats sorts by it.
    pub(super) fn chat_activity(
        &self,
        identity: &Identity,
        blocked: &[NodeId],
    ) -> Result<(Option<ChatRow>, Vec<MessageId>, Option<u64>)> {
        let mut latest = self.chat_page(identity, blocked, 0, 1, None, None)?.rows;
        let newest_ms = self
            .records
            .values()
            .filter(|record| record.visible_in_chat(blocked))
            .max_by_key(|record| record.arrival)
            .map(|record| record.received_at_ms);
        let incoming = self
            .records
            .values()
            .filter(|record| {
                record.kind == Kind::Message
                    && record.retracted.is_none()
                    && record.author() != identity.id()
                    && record.visible_in_chat(blocked)
            })
            .map(Record::id)
            .collect();
        Ok((latest.pop(), incoming, newest_ms))
    }

    /// Every record in arrival order. Text is opened only for visible messages.
    pub(crate) fn entries(&self, identity: &Identity) -> Result<Vec<Entry>> {
        let by_fp: BTreeMap<MessageFingerprint, MessageId> = self
            .records
            .values()
            .map(|record| (fingerprint_of(record), record.id()))
            .collect();
        let mut ordered: Vec<&Record> = self.records.values().collect();
        ordered.sort_by_key(|record| record.arrival);
        ordered
            .into_iter()
            .map(|record| {
                let header = record.signed.header();
                let text = if record.kind == Kind::Message {
                    Some(open_wire(identity, self.group, record)?.1.text().to_owned())
                } else {
                    None
                };
                let mut seen_ids: Vec<_> = header
                    .seen
                    .iter()
                    .filter_map(|fp| by_fp.get(fp).copied())
                    .collect();
                seen_ids.sort_unstable();
                Ok(Entry {
                    id: record.id(),
                    kind: match record.kind {
                        Kind::Message => EntryKind::Message,
                        Kind::Stub if record.hidden => EntryKind::Hidden,
                        Kind::Stub => EntryKind::RetractedStub,
                        Kind::Retract => EntryKind::Retract,
                        Kind::PendingRetract => EntryKind::PendingRetract,
                    },
                    author: record.author(),
                    seq: record.signed.seq(),
                    sent_at_ms: header.sent_at_ms,
                    seen: header.seen.clone(),
                    seen_ids,
                    target: record.target,
                    received_at_ms: record.received_at_ms,
                    text,
                    retracted: record.retracted,
                })
            })
            .collect()
    }

    /// The sequence numbers `author` is known to have used in this group: held items, plus (for
    /// the owner) the numbers below `next_seq` that no held item uses, which are reserved but
    /// unused after a crash or an eviction (GM-R11).
    pub(crate) fn reserved_unused(&self) -> Vec<u64> {
        let used: BTreeSet<u64> = self
            .records
            .values()
            .filter(|record| record.author() == self.owner)
            .map(|record| record.signed.seq())
            .collect();
        let floor = self.floors.get(&self.owner).copied().unwrap_or(0);
        (floor + 1..self.next_seq)
            .filter(|seq| !used.contains(seq))
            .collect()
    }

    /// Does the store hold any item whose delivery ID for `recipient` is `delivery`? A receipt
    /// query is answered from this, so the held message is the only delivery evidence and no
    /// receipt file is needed (step 3a).
    pub(crate) fn holds_delivery(&self, recipient: NodeId, delivery: uuid::Uuid) -> bool {
        self.records
            .keys()
            .any(|id| super::message_outbox::delivery_id(id, recipient) == delivery)
    }

    /// The owner's own items with a sequence number above `after` that can still be sent: a
    /// message whose text is held (not retracted) and any retract. A restart queues these when
    /// the group outbox file does not yet hold them (the send commit is two files).
    pub(crate) fn own_items_after(&self, identity: &Identity, after: u64) -> Result<Vec<OwnItem>> {
        let mut items = Vec::new();
        // An old or missing watermark must not even reopen a scrubbed item's
        // body for a restart repair.
        let scrubbed: BTreeSet<_> = self
            .outboxes
            .as_ref()
            .map(|boxes| {
                let boxes = boxes.lock().unwrap();
                boxes
                    .get(self.group)
                    .into_iter()
                    .flat_map(|outbox| outbox.records())
                    .filter(|record| record.scrubbed())
                    .map(|record| record.message)
                    .collect()
            })
            .unwrap_or_default();
        for record in self.records.values() {
            if record.author() != self.owner
                || record.signed.seq() <= after
                || scrubbed.contains(&record.id())
            {
                continue;
            }
            let (wire, retract) = match (record.kind, record.retracted) {
                (Kind::Message, None) => (open_wire(identity, self.group, record)?.0, false),
                (Kind::Retract | Kind::PendingRetract, _) => (record.signed.bytes().to_vec(), true),
                _ => continue,
            };
            items.push(OwnItem {
                id: record.id(),
                seq: record.signed.seq(),
                retract,
                wire,
                received_at_ms: record.received_at_ms,
                delivery: record.delivery,
            });
        }
        items.sort_by_key(|item| item.seq);
        Ok(items)
    }

    /// What a catch-up reply may carry for `id`. A retracted message is never served as text,
    /// whether the store still holds its text or not; with no retract proof left it is not served
    /// at all. A message hidden for a personal block is never served: its text was never kept.
    pub(crate) fn served(&self, identity: &Identity, id: &MessageId) -> Result<Option<Served>> {
        let Some(record) = self.records.get(id) else {
            return Ok(None);
        };
        match (record.kind, record.retracted) {
            (Kind::Retract | Kind::PendingRetract, _) => Ok(None),
            (_, Some(retraction)) => Ok(self.records.get(&retraction.id).and_then(|proof| {
                (proof.kind == Kind::Retract).then(|| Served::RetractedStub {
                    stub: record.signed.bytes().to_vec(),
                    retract: proof.signed.bytes().to_vec(),
                })
            })),
            (Kind::Message, None) => Ok(Some(Served::Message {
                wire: open_wire(identity, self.group, record)?.0,
            })),
            (Kind::Stub, None) => Ok(None),
        }
    }

    /// Every servable record with the signed-header inputs the node needs to check the
    /// requester's current and historical eligibility (§4.2). Retracted pairs include both
    /// components; pending retracts and hidden stubs without a retract proof are not servable.
    pub(crate) fn catchup_catalog(&self) -> Vec<CatchupMeta> {
        let retract_meta = |record: &Record| RetractMeta {
            author: record.author(),
            seq: record.signed.seq(),
            tips: record.signed.header().log_tips.clone(),
            fingerprint: record.signed.fingerprint(),
        };
        let mut out = Vec::new();
        for record in self.records.values() {
            let proof = record
                .retracted
                .as_ref()
                .and_then(|mark| self.records.get(&mark.id))
                .filter(|proof| proof.kind == Kind::Retract);
            match record.kind {
                Kind::Message if record.retracted.is_none() => out.push(CatchupMeta {
                    id: record.id(),
                    fingerprint: record.signed.fingerprint(),
                    author: record.author(),
                    seq: record.signed.seq(),
                    tips: record.signed.header().log_tips.clone(),
                    kind: CatchupKind::Message,
                    retract: None,
                }),
                Kind::Message | Kind::Stub if record.retracted.is_some() => {
                    if let Some(proof) = proof {
                        out.push(CatchupMeta {
                            id: record.id(),
                            fingerprint: record.signed.fingerprint(),
                            author: record.author(),
                            seq: record.signed.seq(),
                            tips: record.signed.header().log_tips.clone(),
                            kind: CatchupKind::RetractedStub,
                            retract: Some(retract_meta(proof)),
                        });
                    }
                }
                Kind::Retract => out.push(CatchupMeta {
                    id: record.id(),
                    fingerprint: record.signed.fingerprint(),
                    author: record.author(),
                    seq: record.signed.seq(),
                    tips: record.signed.header().log_tips.clone(),
                    kind: CatchupKind::Retract,
                    retract: None,
                }),
                _ => {}
            }
        }
        out
    }

    /// The highest retained author-signed item of `author`, for a number report: `(retract,
    /// wire)` where a message or stub returns the signed header stub and a retract its wire.
    pub(crate) fn catchup_highest_author(&self, author: NodeId) -> Option<(bool, Vec<u8>)> {
        // A pending retract's authority over its target is unresolved, but
        // its verified signature already proves the author used the number.
        let record = self
            .records
            .values()
            .filter(|record| record.author() == author)
            .max_by_key(|record| (record.signed.seq(), record.id()))?;
        Some((
            matches!(record.kind, Kind::Retract | Kind::PendingRetract),
            record.signed.bytes().to_vec(),
        ))
    }

    /// Every fingerprint this store already holds, for the requester's missing set.
    pub(crate) fn catchup_held(&self) -> BTreeSet<MessageFingerprint> {
        self.records
            .values()
            .map(|record| record.signed.fingerprint())
            .collect()
    }

    /// Count signed citations of missing items only. A second citation of an
    /// unresolved item is new evidence; a reply to a held message is not a gap.
    pub(crate) fn catchup_missing_references(
        &self,
        held: &BTreeSet<MessageFingerprint>,
    ) -> BTreeMap<MessageFingerprint, usize> {
        let mut out = BTreeMap::new();
        for record in self.records.values() {
            if record.kind == Kind::PendingRetract {
                continue;
            }
            for fingerprint in &record.signed.header().seen {
                if !held.contains(fingerprint) {
                    *out.entry(*fingerprint).or_insert(0) += 1;
                }
            }
        }
        out
    }

    /// What catch-up serves for one exact fingerprint, or unavailable when missing, pruned,
    /// unservable, or more than one held record matches (§4.1).
    pub(crate) fn catchup_serve(
        &self,
        identity: &Identity,
        fingerprint: &MessageFingerprint,
    ) -> Result<ServedCatchup> {
        let mut matches = self
            .records
            .values()
            .filter(|record| record.signed.fingerprint() == *fingerprint);
        let Some(record) = matches.next() else {
            return Ok(ServedCatchup::Unavailable);
        };
        if matches.next().is_some() {
            return Ok(ServedCatchup::Unavailable);
        }
        match (record.kind, &record.retracted) {
            (Kind::Retract, _) => Ok(ServedCatchup::Retract {
                wire: record.signed.bytes().to_vec(),
            }),
            (Kind::PendingRetract, _) => Ok(ServedCatchup::Unavailable),
            (Kind::Message, None) => Ok(ServedCatchup::Message {
                wire: open_wire(identity, self.group, record)?.0,
            }),
            (Kind::Message | Kind::Stub, Some(mark)) => {
                let proof = self
                    .records
                    .get(&mark.id)
                    .filter(|proof| proof.kind == Kind::Retract);
                Ok(match proof {
                    Some(proof) => ServedCatchup::RetractedStub {
                        stub: record.signed.bytes().to_vec(),
                        retract: proof.signed.bytes().to_vec(),
                    },
                    None => ServedCatchup::Unavailable,
                })
            }
            (Kind::Stub, None) => Ok(ServedCatchup::Unavailable),
        }
    }

    // ---- intake ----

    /// Take in one signed item received from another member.
    pub(crate) fn intake(&mut self, path: &Path, env: &mut Env, wire: &[u8]) -> Result<Intake> {
        let mut next = self.clone();
        let outcome = next.apply(env, wire, self)?;
        if matches!(outcome, Intake::Stored(_)) {
            next.prune(env.clock);
            self.commit(next, path, "intake", Durability::Intake)?;
        }
        Ok(outcome)
    }

    /// Apply a Sync batch in one save, retracts ordered before targets by the caller. Each item is
    /// tried on a copy so a refused item changes nothing; every stored item is committed together.
    pub(crate) fn intake_sync_batch(
        &mut self,
        path: &Path,
        env: &mut Env,
        inputs: &[SyncInput],
    ) -> Result<Vec<Intake>> {
        let mut outcomes = Vec::with_capacity(inputs.len());
        let mut next = self.clone();
        let mut stored_any = false;
        for input in inputs {
            let mut trial = next.clone();
            let outcome = match input {
                SyncInput::Message(wire) | SyncInput::Retract(wire) => {
                    trial.apply(env, wire, self)?
                }
                SyncInput::RetractedStub { stub, retract } => {
                    trial.apply_retracted_stub(env, stub, retract, self)?
                }
            };
            if matches!(outcome, Intake::Stored(_)) {
                trial.prune(env.clock);
                next = trial;
                stored_any = true;
            }
            outcomes.push(outcome);
        }
        if stored_any {
            self.commit(next, path, "intake", Durability::Intake)?;
        }
        Ok(outcomes)
    }

    /// Take in a retracted stub and the retract that covers it, as catch-up carries them.
    pub(crate) fn intake_retracted_stub(
        &mut self,
        path: &Path,
        env: &mut Env,
        stub: &[u8],
        retract: &[u8],
    ) -> Result<Intake> {
        let mut next = self.clone();
        let outcome = next.apply_retracted_stub(env, stub, retract, self)?;
        if matches!(outcome, Intake::Stored(_)) {
            next.prune(env.clock);
            self.commit(next, path, "intake", Durability::Intake)?;
        }
        Ok(outcome)
    }

    fn apply(&mut self, env: &mut Env, wire: &[u8], committed: &Self) -> Result<Intake> {
        match Item::decode(wire, *self.group.as_bytes()) {
            Err(error) => Ok(Intake::Refused(Refusal::Malformed(error))),
            Ok(Item::Message(message)) => self.apply_message(env, &message, committed),
            Ok(Item::Retract(retract)) => self.apply_retract(env, &retract, committed),
        }
    }

    /// The checks that prove an item is genuine, in the spec's order: the cited membership view,
    /// the author at that view and the signature against the author's exact key. Nothing about
    /// what the store holds is looked at, so a copy of a held item earns a receipt only when it
    /// passes the same checks as a new one.
    fn verify(env: &mut Env, signed: &Signed) -> Result<MembershipView, Refusal> {
        let header = signed.header();
        let view = env
            .membership
            .view(&header.log_tips)
            .map_err(Refusal::NoView)?;
        let key = view.key_of(signed.author()).ok_or(Refusal::NotMember)?;
        if !signed.verify(&key) {
            return Err(Refusal::BadSignature);
        }
        if env.catchup && !view.members.contains_key(&env.identity.id()) {
            return Err(Refusal::NotEligible);
        }
        Ok(view)
    }

    /// Only the committed pre-batch store can witness. In particular a sibling in
    /// the trial store or a still-pending retract cannot vouch for another item.
    fn check_witness(&self, env: &Env, signed: &Signed) -> Result<(), Refusal> {
        let author = signed.author();
        if !env.catchup || env.membership.resolution.members.contains_key(&author) {
            return Ok(());
        }
        let component = signed.fingerprint();
        let witnessed = env
            .witness_members
            .is_some_and(|eligible| self.has_witness(env.membership, eligible, component));
        witnessed
            .then_some(())
            .ok_or(Refusal::MissingWitness { component, author })
    }

    /// The scheduling check and the final intake must agree. A proof can be
    /// held already, so its citations need not appear among missing references.
    pub(super) fn has_witness(
        &self,
        membership: &Membership,
        eligible: &BTreeSet<NodeId>,
        component: MessageFingerprint,
    ) -> bool {
        self.records.values().any(|record| {
            record.kind != Kind::PendingRetract
                && record.signed.header().seen.contains(&component)
                && eligible.contains(&record.author())
                && membership
                    .resolution
                    .members
                    .get(&record.author())
                    .is_some_and(|member| record.signed.verify(&member.identity))
        })
    }

    /// Is this a held copy of the verified item? The ID covers the signed header, so equal IDs
    /// with different signed bytes (a second valid-looking signature) would be refused.
    fn held_copy(&self, signed: &Signed) -> Option<Result<(), Refusal>> {
        self.records.get(&signed.id()).map(|held| {
            if held.signed.bytes() == signed.bytes() {
                Ok(())
            } else {
                Err(Refusal::BadSignature)
            }
        })
    }

    /// The checks a new item needs after it is verified: the watermark and the fork limit.
    /// Returns the other item of the same `(author, seq)`, if any.
    fn gate(&self, signed: &Signed) -> Result<Option<MessageId>, Gate> {
        let (author, seq) = (signed.author(), signed.seq());
        if self.floors.get(&author).is_some_and(|floor| seq <= *floor) {
            return Err(Gate::Unavailable { author, seq });
        }
        let others: Vec<MessageId> = self
            .records
            .values()
            .filter(|record| {
                record.author() == author
                    && record.signed.seq() == seq
                    && record.id() != signed.id()
            })
            .map(Record::id)
            .collect();
        if others.len() >= MAX_FORK {
            return Err(Gate::ForkIgnored { author, seq });
        }
        Ok(others.first().copied())
    }

    fn conflict(signed: &Signed, other: Option<MessageId>) -> Option<Conflict> {
        other.map(|other| {
            let mut ids = [signed.id(), other];
            ids.sort_unstable();
            Conflict {
                author: signed.author(),
                seq: signed.seq(),
                ids,
            }
        })
    }

    fn apply_message(
        &mut self,
        env: &mut Env,
        message: &GroupMessage,
        committed: &Self,
    ) -> Result<Intake> {
        let id = message.id();
        let signed = message.signed();
        if let Err(refusal) = Self::verify(env, signed) {
            return Ok(Intake::Refused(refusal));
        }
        if env.catchup && message.author() == self.owner {
            return Ok(Intake::Refused(Refusal::OwnAuthored));
        }
        if let Err(refusal) = committed.check_witness(env, signed) {
            return Ok(Intake::Refused(refusal));
        }
        match self.held_copy(signed) {
            Some(Ok(())) => return Ok(Intake::Duplicate { id }),
            Some(Err(refusal)) => return Ok(Intake::Refused(refusal)),
            None => {}
        }
        let other = match self.gate(signed) {
            Ok(other) => other,
            Err(gate) => return Ok(gate.outcome()),
        };
        let author = message.author();
        let proof = self.take_retract_proof(id, author);
        let hidden = (env.blocked)(&author);
        // A personal block wins over a retract that covered the message: the record is hidden
        // either way, and still carries the retract's mark.
        let (kind, stored) = if hidden {
            (Kind::Stub, StoredKind::Hidden)
        } else if proof.is_some() {
            (Kind::Stub, StoredKind::RetractedOnArrival)
        } else {
            (Kind::Message, StoredKind::Message)
        };
        let sealed = (kind == Kind::Message)
            .then(|| seal(env.identity, self.group, message))
            .transpose()?;
        let sent_at_ms = crate::storage::visible_sent_at_ms(
            message.signed().header().sent_at_ms,
            env.clock.wall.unwrap_or(0),
        );
        self.insert(signed.clone(), kind, sealed, hidden, proof, env.clock)?;
        Ok(Intake::Stored(Stored {
            id,
            kind: stored,
            conflict: Self::conflict(signed, other),
            sent_at_ms,
        }))
    }

    /// Settle every retract held for a message that has just arrived (§5). An admin's retract,
    /// already stored as proof, covers it. A member's retract waiting for its target covers it
    /// when the member wrote the target and is dropped when they did not. Returns the mark the
    /// message carries.
    fn take_retract_proof(
        &mut self,
        target: MessageId,
        target_author: NodeId,
    ) -> Option<Retraction> {
        let candidates: Vec<(MessageId, Kind, NodeId)> = self
            .records
            .values()
            .filter(|record| {
                record.target == Some(target)
                    && matches!(record.kind, Kind::Retract | Kind::PendingRetract)
            })
            .map(|record| (record.id(), record.kind, record.author()))
            .collect();
        let mut proof = None;
        for (id, kind, by) in candidates {
            match kind {
                Kind::Retract => {
                    proof.get_or_insert(Retraction {
                        id,
                        by,
                        by_admin: by != target_author,
                    });
                }
                Kind::PendingRetract if by == target_author => {
                    if let Some(record) = self.records.get_mut(&id) {
                        record.kind = Kind::Retract;
                    }
                    proof.get_or_insert(Retraction {
                        id,
                        by,
                        by_admin: false,
                    });
                }
                Kind::PendingRetract => {
                    // Not the target's author and not an admin: it never had authority.
                    self.records.remove(&id);
                }
                _ => {}
            }
        }
        proof
    }

    fn apply_retract(
        &mut self,
        env: &mut Env,
        retract: &Retract,
        committed: &Self,
    ) -> Result<Intake> {
        let view = match Self::verify(env, retract.signed()) {
            Ok(view) => view,
            Err(refusal) => return Ok(Intake::Refused(refusal)),
        };
        if env.catchup && retract.author() == self.owner {
            return Ok(Intake::Refused(Refusal::OwnAuthored));
        }
        if let Err(refusal) = committed.check_witness(env, retract.signed()) {
            return Ok(Intake::Refused(refusal));
        }
        self.apply_verified_retract(env, retract, &view)
    }

    /// A retract whose view, author and signature are already checked.
    fn apply_verified_retract(
        &mut self,
        env: &mut Env,
        retract: &Retract,
        view: &MembershipView,
    ) -> Result<Intake> {
        let id = retract.id();
        let signed = retract.signed();
        match self.held_copy(signed) {
            Some(Ok(())) => return Ok(Intake::Duplicate { id }),
            Some(Err(refusal)) => return Ok(Intake::Refused(refusal)),
            None => {}
        }
        // The spec's order for a retract: what it names and who may retract it, then the
        // watermark and the fork limit, then the pending cap. A retract nobody may make earns no
        // receipt, whether or not it would have been a further fork.
        let target = self.records.get(&retract.target());
        if target.is_some_and(|record| !record.is_message_class() && record.kind != Kind::Stub) {
            return Ok(Intake::Refused(Refusal::TargetNotMessage));
        }
        let by = retract.author();
        let authority = retract_authority(view, by, target.map(Record::author));
        if authority == RetractAuthority::Denied {
            return Ok(Intake::Refused(Refusal::NotAuthorised));
        }
        let other = match self.gate(signed) {
            Ok(other) => other,
            Err(gate) => return Ok(gate.outcome()),
        };
        let by_admin = match authority {
            RetractAuthority::NeedsTarget => {
                if self.count_of(Kind::PendingRetract) >= self.limits.pending {
                    return Ok(Intake::Refused(Refusal::PendingRetractsFull));
                }
                self.insert(
                    signed.clone(),
                    Kind::PendingRetract,
                    None,
                    false,
                    None,
                    env.clock,
                )?;
                return Ok(Intake::Stored(Stored {
                    id,
                    kind: StoredKind::PendingRetract,
                    conflict: Self::conflict(signed, other),
                    sent_at_ms: None,
                }));
            }
            RetractAuthority::Admin { by_admin } => by_admin,
            RetractAuthority::Author | RetractAuthority::Denied => false,
        };
        self.insert(signed.clone(), Kind::Retract, None, false, None, env.clock)?;
        let (marked, visible) =
            self.mark_retracted(retract.target(), Retraction { id, by, by_admin });
        Ok(Intake::Stored(Stored {
            id,
            kind: StoredKind::Retract { marked, visible },
            conflict: Self::conflict(signed, other),
            sent_at_ms: None,
        }))
    }

    /// Mark a held message or stub retracted. Returns `(newly marked, an app could see it)`.
    /// A target that already carries a mark keeps the first one.
    fn mark_retracted(&mut self, target: MessageId, mark: Retraction) -> (bool, bool) {
        self.new_suppressions.insert(target);
        match self.records.get_mut(&target) {
            Some(record) if record.retracted.is_none() => {
                record.retracted = Some(mark);
                (true, record.kind == Kind::Message && !record.hidden)
            }
            _ => (false, false),
        }
    }

    fn apply_retracted_stub(
        &mut self,
        env: &mut Env,
        stub: &[u8],
        retract: &[u8],
        committed: &Self,
    ) -> Result<Intake> {
        let group = *self.group.as_bytes();
        let stub = match Stub::decode(stub, group) {
            Ok(stub) => stub,
            Err(error) => return Ok(Intake::Refused(Refusal::Malformed(error))),
        };
        let retract = match Retract::decode(retract, group) {
            Ok(retract) => retract,
            Err(error) => return Ok(Intake::Refused(Refusal::Malformed(error))),
        };
        // Both signatures are checked before anything else: a copy of a held stub earns no
        // receipt, and a mismatch is `invalid`, only for items that are genuine.
        if let Err(refusal) = Self::verify(env, stub.signed()) {
            return Ok(Intake::Refused(refusal));
        }
        let view = match Self::verify(env, retract.signed()) {
            Ok(view) => view,
            Err(refusal) => return Ok(Intake::Refused(refusal)),
        };
        if retract.target() != stub.id() {
            return Ok(Intake::Refused(Refusal::TargetMismatch));
        }
        // The stub proves who wrote the message: only that author or an admin may retract it.
        if retract_authority(&view, retract.author(), Some(stub.author()))
            == RetractAuthority::Denied
        {
            return Ok(Intake::Refused(Refusal::NotAuthorised));
        }
        if env.catchup && retract.author() == self.owner {
            return Ok(Intake::Refused(Refusal::OwnAuthored));
        }
        for component in [stub.signed(), retract.signed()] {
            if let Err(refusal) = committed.check_witness(env, component) {
                return Ok(Intake::Refused(refusal));
            }
        }
        if let Some(Err(refusal)) = self.held_copy(stub.signed()) {
            return Ok(Intake::Refused(refusal));
        }
        let retract_outcome = self.apply_verified_retract(env, &retract, &view)?;
        if !matches!(
            retract_outcome,
            Intake::Stored(_) | Intake::Duplicate { .. }
        ) {
            // Refused, or a retract dropped as a further fork: nothing more to take in.
            return Ok(retract_outcome);
        }
        if self.records.contains_key(&stub.id()) {
            // The target is held: the retract has been applied to it above.
            return Ok(retract_outcome);
        }
        if env.catchup && stub.author() == self.owner {
            // An own-authored stub cannot be restored as a new local record; a separately
            // requested and authorized third-party retract still applies to an own target.
            return Ok(retract_outcome);
        }
        let other = match self.gate(stub.signed()) {
            Ok(other) => other,
            Err(gate) => return Ok(gate.outcome()),
        };
        let Some(proof) = self.take_retract_proof(stub.id(), stub.author()) else {
            // The retract is a member's, and that member did not write the message.
            return Ok(Intake::Refused(Refusal::NotAuthorised));
        };
        // The same rule as for a message that arrives on its own: a personal block hides the
        // stub, and it still carries the retract's mark.
        let hidden = (env.blocked)(&stub.author());
        self.insert(
            stub.signed().clone(),
            Kind::Stub,
            None,
            hidden,
            Some(proof),
            env.clock,
        )?;
        Ok(Intake::Stored(Stored {
            id: stub.id(),
            kind: if hidden {
                StoredKind::Hidden
            } else {
                StoredKind::RetractedOnArrival
            },
            conflict: Self::conflict(stub.signed(), other),
            sent_at_ms: None,
        }))
    }

    fn insert(
        &mut self,
        signed: Signed,
        kind: Kind,
        sealed: Option<Vec<u8>>,
        hidden: bool,
        retracted: Option<Retraction>,
        clock: Clock,
    ) -> Result<&mut Record> {
        let target = matches!(kind, Kind::Retract | Kind::PendingRetract)
            .then(|| match signed.header().body {
                pathweft_core::group::HeaderBody::Retract { target } => Some(target),
                pathweft_core::group::HeaderBody::Message { .. } => None,
            })
            .flatten();
        // A copy of the owner's own item that a peer returns (after a lost store) must never
        // let the next local send reuse its number.
        if signed.author() == self.owner && signed.seq() >= self.next_seq {
            self.next_seq = signed.seq().saturating_add(1);
        }
        let arrival = self.counter;
        self.counter = arrival
            .checked_add(1)
            .context("group message store arrival counter exhausted")?;
        Ok(self
            .records
            .entry(signed.id())
            .insert_entry(Record {
                kind,
                signed,
                target,
                sealed,
                arrival,
                received_at_ms: clock.wall.unwrap_or(0),
                delivery: DeliveryBudget::default(),
                hidden,
                retracted,
            })
            .into_mut())
    }

    /// Remove only the local body. A signed header still satisfies receipts,
    /// duplicate detection and causal references, including after a restart.
    /// Preserve a real retraction mark, but never manufacture one for a forget.
    pub(crate) fn forget_text(
        &mut self,
        path: &Path,
        clock: Clock,
        id: MessageId,
        blocked: &[NodeId],
    ) -> Result<()> {
        let mut next = self.clone();
        let record = next
            .records
            .get_mut(&id)
            .filter(|record| record.visible_in_chat(blocked))
            .context("message unavailable")?;
        record.erase_text();
        if record.author() == self.owner
            && let Some(boxes) = &self.outboxes
        {
            // Older v1 readers understand a scrubbed outbox but do not know
            // that a hidden owner stub stops retries. Cancel durably first.
            // If the history save fails, the visible row can be forgotten again.
            boxes
                .lock()
                .unwrap()
                .suppress(self.group, &BTreeSet::from([id]))?;
        }
        // Converting a message may exceed the separate stub budget. The
        // normal eviction floor still prevents replay of an evicted stub.
        next.prune(clock);
        self.commit(next, path, "forget_text", Durability::Released)
    }

    /// The app that owned this group is gone: erase every body in one save, in the same order as
    /// [`Self::forget_text`]. The outbox also holds bodies that history has already pruned.
    pub(crate) fn forget_all_text(&mut self, path: &Path, clock: Clock) -> Result<usize> {
        if let Some(boxes) = &self.outboxes {
            boxes.lock().unwrap().suppress_all(self.group)?;
        }
        let mut next = self.clone();
        let mut erased = 0;
        for record in next.records.values_mut() {
            if record.kind == Kind::Message {
                record.erase_text();
                erased += 1;
            }
        }
        if erased > 0 {
            next.prune(clock);
            self.commit(next, path, "forget_text", Durability::Released)?;
        }
        Ok(erased)
    }

    // ---- pruning ----

    /// Remove one record and raise its author's watermark to its sequence number.
    fn evict(&mut self, id: MessageId) {
        if let Some(record) = self.records.remove(&id) {
            let author = record.author();
            let seq = record.signed.seq();
            if self.floors.len() >= MAX_EVENTS && !self.floors.contains_key(&author) {
                // One entry per author who ever had an item held. A node keeps up to 4096
                // membership events (`MAX_STORED`) in branches of at most `MAX_EVENTS` each, so
                // more than `MAX_EVENTS` distinct members are possible; the file refuses more
                // entries than that. Make room by dropping the lowest watermark. The author who
                // loses it can have an old item below it taken in again as new, which is the
                // limit of a bounded store.
                if let Some(lowest) = self
                    .floors
                    .iter()
                    .min_by_key(|(_, floor)| **floor)
                    .map(|(author, _)| *author)
                {
                    self.floors.remove(&lowest);
                }
            }
            let floor = self.floors.entry(author).or_insert(0);
            *floor = (*floor).max(seq);
        }
    }

    fn oldest(&self, keep: impl Fn(&Record) -> bool) -> Option<MessageId> {
        self.records
            .values()
            .filter(|record| keep(record))
            .min_by_key(|record| record.arrival)
            .map(Record::id)
    }

    /// Apply the clock rule and the count and byte limits. Returns whether anything changed.
    ///
    /// With a set clock, a record stamped before the clock was set gets the current time (its age
    /// was unknown); a record older than the retention goes only once the node has run for 24
    /// hours since its start. The count and byte limits always apply.
    pub(crate) fn prune(&mut self, clock: Clock) -> bool {
        let before = (self.records.len(), self.floors.clone());
        let mut changed = false;
        if let Some(now) = clock.wall {
            let mut due = Vec::new();
            for record in self.records.values_mut() {
                if record.received_at_ms < crate::sessions::CLOCK_SET_MS {
                    record.received_at_ms = now;
                    changed = true;
                } else if clock.grace_over
                    && now.saturating_sub(record.received_at_ms) >= self.limits.retention_ms
                {
                    due.push(record.id());
                }
            }
            for id in due {
                self.evict(id);
            }
        }
        // Intake refuses the 65th pending retract and a file over the limit is refused when it
        // opens, so this only bounds a store whose limits were lowered after the fact.
        while self.count_of(Kind::PendingRetract) > self.limits.pending {
            let oldest = self.oldest(|record| record.kind == Kind::PendingRetract);
            match oldest {
                Some(id) => self.evict(id),
                None => break,
            }
        }
        while self.counts().0 > self.limits.messages {
            match self.oldest(Record::is_message_class) {
                Some(id) => self.evict(id),
                None => break,
            }
        }
        while self.counts().1 > self.limits.stubs {
            match self.oldest(|record| !record.is_message_class()) {
                Some(id) => self.evict(id),
                None => break,
            }
        }
        while self.serialized_len() > self.limits.bytes {
            match self.oldest(|_| true) {
                Some(id) => self.evict(id),
                None => break,
            }
        }
        changed || before != (self.records.len(), self.floors.clone())
    }

    /// Run the age rule and the limits on their own and save if anything changed. Returns how
    /// many records were removed.
    pub(crate) fn expire(&mut self, path: &Path, clock: Clock) -> Result<usize> {
        let mut next = self.clone();
        let before = next.records.len();
        if !next.prune(clock) {
            return Ok(0);
        }
        let removed = before - next.records.len();
        self.commit(next, path, "prune", Durability::Intake)?;
        Ok(removed)
    }

    // ---- local send ----

    /// The tips this send cites and the owner's view of the group at them, or why it must wait.
    fn send_view(&self, env: &mut Env) -> Result<(Vec<LogTip>, MembershipView), Deferral> {
        let tips = env.membership.send_tips().map_err(|error| match error {
            TipsError::Empty => Deferral::NoHistory,
            TipsError::TooManyBranches(count) => Deferral::TooManyBranches(count),
            TipsError::NoEquivalentTips => Deferral::NoEquivalentTips,
            TipsError::AmbiguousPrefix(prefix) => Deferral::AmbiguousPrefix(prefix),
        })?;
        let view = env.membership.view(&tips).map_err(Deferral::Evidence)?;
        if !view.members.contains_key(&self.owner) {
            return Err(Deferral::NotMember);
        }
        Ok((tips, view))
    }

    /// The fingerprints of the current tips of the local message graph (§2). More than
    /// `MAX_SEEN` keeps the owner's latest tip, then the bytewise smallest others.
    fn seen_for_send(&self) -> Vec<MessageFingerprint> {
        let cited: BTreeSet<MessageFingerprint> = self
            .records
            .values()
            .flat_map(|record| record.signed.header().seen.iter().copied())
            .collect();
        let tips: Vec<&Record> = self
            .records
            .values()
            .filter(|record| !cited.contains(&fingerprint_of(record)))
            .collect();
        let mut chosen: Vec<MessageFingerprint> = Vec::new();
        if tips.len() <= MAX_SEEN {
            chosen.extend(tips.iter().map(|record| fingerprint_of(record)));
        } else {
            let own = tips
                .iter()
                .filter(|record| record.author() == self.owner)
                .max_by_key(|record| record.signed.seq())
                .map(|record| fingerprint_of(record));
            chosen.extend(own);
            let mut others: Vec<MessageFingerprint> = tips
                .iter()
                .map(|record| fingerprint_of(record))
                .filter(|fp| Some(*fp) != own)
                .collect();
            others.sort_unstable();
            chosen.extend(others.into_iter().take(MAX_SEEN - chosen.len()));
        }
        chosen.sort_unstable();
        chosen
    }

    /// Persist `next_seq + 1` before anything is signed: a crash can lose a number, never reuse one.
    fn reserve_seq(&mut self, path: &Path) -> Result<u64> {
        let seq = self.next_seq;
        let mut next = self.clone();
        next.next_seq = seq
            .checked_add(1)
            .context("group message sequence numbers are used up")?;
        self.commit(next, path, "seq", Durability::Released)?;
        Ok(seq)
    }

    pub(crate) fn send_text(
        &mut self,
        path: &Path,
        env: &mut Env,
        text: &str,
        delivery: DeliveryBudget,
    ) -> Result<Sent> {
        let mut salt = [0_u8; SALT_BYTES];
        salt.copy_from_slice(&pathweft_core::random_secret()[..SALT_BYTES]);
        self.send_with_salt(path, env, salt, text, delivery)
    }

    /// Sign and save every text in one write (second review N3): a crash before the write
    /// saves none and sends none, so no sequence number is spent on the wire for a part that
    /// was never saved; a crash after it saves them all, and the repair queues any the caller
    /// did not reach. Each part after the first cites the ones before it, as separate sends
    /// in order would.
    pub(crate) fn send_texts(
        &mut self,
        path: &Path,
        env: &mut Env,
        texts: &[String],
        delivery: DeliveryBudget,
        sent_at_ms: u64,
    ) -> Result<Many> {
        for text in texts {
            if let Err(error) = check_text(text) {
                return Ok(Many::Refused(Refusal::Malformed(error)));
            }
        }
        let mut work = self.clone();
        let mut saveds = Vec::with_capacity(texts.len());
        // After the newest of our own records, so a text written a few milliseconds after
        // the previous one can never be stamped before it (third review, item 1). The
        // 60-second trust cap is the outbox's (`created_base` there): a stamp further
        // ahead of the wall clock is ignored, so times and expiry never run away.
        let newest_own = work
            .records
            .values()
            .filter(|record| record.author() == work.owner)
            .map(|record| record.received_at_ms)
            .max();
        let base = env.clock.wall.map(|now| match newest_own {
            Some(prev) if prev <= now.saturating_add(60_000) => now.max(prev.saturating_add(1)),
            _ => now,
        });
        for (index, text) in texts.iter().enumerate() {
            let (tips, _view) = match work.send_view(env) {
                Ok(view) => view,
                Err(deferral) => return Ok(Many::Deferred(deferral)),
            };
            let seen = work.seen_for_send();
            let seq = work.next_seq;
            work.next_seq = seq
                .checked_add(1)
                .context("group message sequence numbers are used up")?;
            let mut salt = [0_u8; SALT_BYTES];
            salt.copy_from_slice(&pathweft_core::random_secret()[..SALT_BYTES]);
            let message = GroupMessage::sign_at(
                env.identity,
                *work.group.as_bytes(),
                seq,
                &seen,
                &tips,
                salt,
                text,
                sent_at_ms,
            )?;
            let sealed = seal(env.identity, work.group, &message)?;
            // One millisecond apart per part from that base, as saved: separate jobs used
            // to differ by the wall clock alone, and a listing orders by that time.
            let mut clock = env.clock;
            clock.wall = base.map(|base| base.saturating_add(index as u64));
            work.insert(
                message.signed().clone(),
                Kind::Message,
                Some(sealed),
                false,
                None,
                clock,
            )?
            .delivery = delivery;
            saveds.push(Saved {
                id: message.id(),
                fingerprint: message.signed().fingerprint(),
                seq,
                wire: message.wire().to_vec(),
                received_at_ms: clock.wall.unwrap_or(0),
                delivery,
            });
        }
        work.prune(env.clock);
        self.commit(work, path, "item", Durability::Released)?;
        Ok(Many::Saved(saveds))
    }

    #[cfg(test)]
    pub(crate) fn send_message(
        &mut self,
        path: &Path,
        env: &mut Env,
        salt: [u8; SALT_BYTES],
        text: &str,
    ) -> Result<Sent> {
        self.send_with_salt(path, env, salt, text, DeliveryBudget::default())
    }

    /// Sign and save a message for the group. Delivery settings stay local.
    fn send_with_salt(
        &mut self,
        path: &Path,
        env: &mut Env,
        salt: [u8; SALT_BYTES],
        text: &str,
        delivery: DeliveryBudget,
    ) -> Result<Sent> {
        if let Err(error) = check_text(text) {
            return Ok(Sent::Refused(Refusal::Malformed(error)));
        }
        let (tips, _view) = match self.send_view(env) {
            Ok(view) => view,
            Err(deferral) => return Ok(Sent::Deferred(deferral)),
        };
        let seen = self.seen_for_send();
        let seq = self.reserve_seq(path)?;
        let message = GroupMessage::sign_at(
            env.identity,
            *self.group.as_bytes(),
            seq,
            &seen,
            &tips,
            salt,
            text,
            env.clock.wall.unwrap_or(0),
        )?;
        let mut next = self.clone();
        let sealed = seal(env.identity, self.group, &message)?;
        next.insert(
            message.signed().clone(),
            Kind::Message,
            Some(sealed),
            false,
            None,
            env.clock,
        )?
        .delivery = delivery;
        next.prune(env.clock);
        self.commit(next, path, "item", Durability::Released)?;
        Ok(Sent::Saved(Saved {
            id: message.id(),
            fingerprint: message.signed().fingerprint(),
            seq,
            wire: message.wire().to_vec(),
            received_at_ms: env.clock.wall.unwrap_or(0),
            delivery,
        }))
    }

    pub(super) fn visible_target(&self, target: MessageId, blocked: &[NodeId]) -> bool {
        self.visible_target_author(target, blocked).is_some()
    }

    pub(crate) fn visible_target_author(
        &self,
        target: MessageId,
        blocked: &[NodeId],
    ) -> Option<NodeId> {
        self.records
            .get(&target)
            .filter(|record| {
                record.kind == Kind::Message
                    && record.retracted.is_none()
                    && record.visible_in_chat(blocked)
            })
            .map(Record::author)
    }

    #[cfg(test)]
    pub(crate) fn send_retract(
        &mut self,
        path: &Path,
        env: &mut Env,
        target: MessageId,
    ) -> Result<Sent> {
        self.retract_with_budget(path, env, target, DeliveryBudget::default())
    }

    /// Sign and save a retract of `target`. The owner may retract their own message, or any
    /// message when they are an admin at the cited view.
    pub(crate) fn retract_with_budget(
        &mut self,
        path: &Path,
        env: &mut Env,
        target: MessageId,
        delivery: DeliveryBudget,
    ) -> Result<Sent> {
        if target == [0; 32] {
            return Ok(Sent::Refused(Refusal::Malformed(MessageError::ZeroTarget)));
        }
        let (tips, view) = match self.send_view(env) {
            Ok(view) => view,
            Err(deferral) => return Ok(Sent::Deferred(deferral)),
        };
        let held = self.records.get(&target);
        if held.is_some_and(|record| !record.is_message_class() && record.kind != Kind::Stub) {
            return Ok(Sent::Refused(Refusal::TargetNotMessage));
        }
        let by_admin = match retract_authority(&view, self.owner, held.map(Record::author)) {
            RetractAuthority::Admin { by_admin } => by_admin,
            RetractAuthority::Author => false,
            // The owner knows no target, or it is someone else's and they are no admin.
            RetractAuthority::Denied | RetractAuthority::NeedsTarget => {
                return Ok(Sent::Refused(Refusal::NotAuthorised));
            }
        };
        let seen = self.seen_for_send();
        let seq = self.reserve_seq(path)?;
        let retract = Retract::sign_at(
            env.identity,
            *self.group.as_bytes(),
            seq,
            &seen,
            &tips,
            target,
            env.clock.wall.unwrap_or(0),
        )?;
        let mut next = self.clone();
        next.insert(
            retract.signed().clone(),
            Kind::Retract,
            None,
            false,
            None,
            env.clock,
        )?
        .delivery = delivery;
        next.mark_retracted(
            target,
            Retraction {
                id: retract.id(),
                by: self.owner,
                by_admin,
            },
        );
        next.prune(env.clock);
        self.commit(next, path, "item", Durability::Released)?;
        Ok(Sent::Saved(Saved {
            id: retract.id(),
            fingerprint: retract.signed().fingerprint(),
            seq,
            wire: retract.wire().to_vec(),
            received_at_ms: env.clock.wall.unwrap_or(0),
            delivery,
        }))
    }
}

/// A store file name for `group`.
pub(crate) fn file_name(group: NodeId) -> String {
    format!("{group}.json")
}

#[cfg(test)]
#[path = "tests_messages.rs"]
mod tests;

#[cfg(test)]
#[path = "tests_crosscheck.rs"]
mod crosscheck;
