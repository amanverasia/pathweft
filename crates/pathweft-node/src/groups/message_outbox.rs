//! The group message outbox (E-7 group messages, build step 3a; docs/group-messages-spec.md §3,
//! GM-R2, GM-R4, GM-R14, D-11 K7, D-17).
//!
//! One durable record per send or retract, with a snapshot of the other eligible members taken
//! when it was queued (no newcomer is ever added later) and one delivery row per member. The
//! signed wire is stored once, sealed at rest. A delivery row has a stable delivery ID (derived
//! from the message ID and the recipient, so the receiver can answer a receipt query from the
//! message it holds) and a cached sealed packet only while it is sealed, in flight or
//! unconfirmed; a terminal transition clears the packet, so a finished record is compact.
//!
//! At most [`WINDOW`] deliveries per group hold a sealed packet at once, and the worker picks the
//! next piece of work round-robin across records and peers, so a peer that is offline cannot
//! starve one that is online.
//!
//! Limits (D-17): 16 records per group, 64 per node, 1 MiB per group file. The module has no
//! locks and does no network work: the node keeps the manager behind one mutex and never holds
//! it across an await (see `node/groupmsg.rs`).
use crate::outbox::Left;
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{Envelope, Identity, NodeId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub(crate) const MAX_RECORDS_PER_GROUP: usize = 16;
pub(crate) const MAX_RECORDS: usize = 64;
pub(crate) const MAX_FILE_BYTES: usize = 1 << 20;
/// Deliveries per group that may hold a sealed packet at once (§8).
pub(crate) const WINDOW: usize = 8;
/// Every other member of a group of at most 25.
pub(crate) const MAX_ROWS: usize = 24;
pub(crate) const RECEIPT_WAIT_MS: u64 = 10_000;
pub(crate) const MIN_LIFETIME_MS: u64 = 1000;
pub(crate) const MAX_LIFETIME_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub(crate) const DEFAULT_LIFETIME_MS: u64 = 24 * 60 * 60 * 1000;

/// The local delivery policy must survive a crash between the message and outbox saves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliveryBudget {
    pub(crate) lifetime_ms: u64,
    pub(crate) hops: u8,
}

impl Default for DeliveryBudget {
    fn default() -> Self {
        Self {
            lifetime_ms: DEFAULT_LIFETIME_MS,
            hops: pathweft_core::DEFAULT_HOPS,
        }
    }
}

impl DeliveryBudget {
    pub(crate) fn new(lifetime_ms: Option<u64>, hops: Option<u8>) -> Result<Self> {
        let budget = Self {
            lifetime_ms: lifetime_ms.unwrap_or(DEFAULT_LIFETIME_MS),
            hops: hops.unwrap_or(pathweft_core::DEFAULT_HOPS),
        };
        budget.validate()?;
        Ok(budget)
    }

    pub(crate) fn validate(self) -> Result<()> {
        ensure!(
            (MIN_LIFETIME_MS..=MAX_LIFETIME_MS).contains(&self.lifetime_ms),
            "lifetime must be between 1 second and 7 days"
        );
        ensure!(
            (1..=pathweft_core::DEFAULT_HOPS).contains(&self.hops),
            "hops must be between 1 and 8"
        );
        Ok(())
    }

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

const VERSION: u8 = storage::version::GROUP_OUTBOX;
/// The first step of the recovery backoff (as the personal outbox: 1, 2, 4, 8, 16, 30 s).
const RECOVERY_STEP_MS: u64 = 1000;
const RECOVERY_CAP_MS: u64 = 30_000;
/// After a receipt query and this many redeliveries the cached packet is released; the next try
/// seals a fresh ratchet step under the same delivery ID (GM-R14).
pub(crate) const REDELIVERIES_BEFORE_RELEASE: u32 = 2;
/// The pause before each reseal of a row that gave up its packet (a released unconfirmed copy or
/// a copy proven unwritten): quick at first for a short outage, then ever slower.
///
/// **The ratchet allowance.** Every reseal spends one ratchet step the peer may never see, and the
/// peer must later skip every step it missed. The personal session refuses a send at
/// `MAX_SENDS_SINCE_RECEIVE` (950) sends since the peer last wrote back, which is below the
/// ratchet's `MAX_SKIP` (1000), so a silent peer is never pushed past what it can skip. Group
/// copies share those 950 steps with personal messages, so a group must not use them all. One
/// delivery row costs at most `1` first seal, `1` ratcheted receipt query (the first round only;
/// later queries go plain) and [`MAX_RESEALS`] reseals: 12 steps. A peer has at most one row per
/// record and a node at most 64 records, so the worst case is 64 x 12 = 768 steps, under 950
/// even if every record of the node were addressed to one silent peer (it is far less in
/// practice: 16 records per group). The pauses add up to about 21 hours, so the default
/// 24-hour lifetime is covered and a longer one is chased for the first 21 hours (known limit:
/// afterwards only catch-up and the mailbox, steps 4 and 5, can still deliver it).
pub(crate) const RESEAL_PAUSES_MS: [u64; 10] = [
    5_000, 15_000, 45_000, 120_000, 300_000, 900_000, 2_700_000, 7_200_000, 21_600_000, 43_200_000,
];
/// How often a row may give up its packet and be sealed again.
pub(crate) const MAX_RESEALS: u32 = RESEAL_PAUSES_MS.len() as u32;
/// What one more record can add to a group file, and one sealed packet at its widest. Used to
/// check the room before anything is signed.
const RECORD_RESERVE: usize = 16 * 1024;
/// A sealed packet at its widest: the group-only message of step 3b measures 12,310 bytes of
/// envelope JSON with every ciphertext byte at 255 (`size_bounds`), above the 10 KiB the contact
/// path needed. The 1 MiB file limit itself is unchanged.
pub(crate) const PACKET_RESERVE: usize = 13 * 1024;

/// The delivery ID of `message` for `recipient`. Derived, so a receiver that holds the message
/// can answer a receipt query for it after a restart without any receipt file of its own.
pub(crate) fn delivery_id(message: &[u8; 32], recipient: NodeId) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"pathweft/group-delivery/v1\0");
    hash.update(message);
    hash.update(recipient.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Mark it as a version 8 (custom) UUID so it is never nil and reads as non-random.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Queued,
    InFlight,
    Unconfirmed,
    Delivered,
    Expired,
    Cancelled,
    CancelledRemoved,
}

impl State {
    pub(crate) fn terminal(self) -> bool {
        matches!(
            self,
            Self::Delivered | Self::Expired | Self::Cancelled | Self::CancelledRemoved
        )
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::InFlight => "in_flight",
            Self::Unconfirmed => "unconfirmed",
            Self::Delivered => "delivered",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::CancelledRemoved => "cancelled_removed",
        }
    }
}

/// Why a delivery is waiting or ended without a receipt. Owner-visible only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    /// The contact has not shown that it understands group messages (GM-R7).
    CapabilityUnknown,
    NoRoute,
    ConnectFailed,
    WriteFailed,
    ReceiptTimeout,
    /// No longer a member, or no longer a pinned contact with an approved key.
    NotEligible,
    KeyNotApproved,
    SessionFull,
    Refused,
    // ---- group-only members (step 3b) ----
    /// A group-only copy needs forward secrecy on this node.
    ScopedUnavailable,
    /// The member has not proven the group on a link to this node.
    NoProof,
    /// No scoped Hello of the member yet, so no ratchet can start.
    NoHello,
    /// The session store is full, or the scoped session was evicted (D-34).
    SessionStoreFull,
    /// The member asked to restart the scoped session and the owner has not decided.
    RestartPending,
    /// The member is blocked: group-only traffic has no exception (D-24).
    Blocked,
}

impl Reason {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::CapabilityUnknown => "capability_unknown",
            Self::NoRoute => "no_route",
            Self::ConnectFailed => "connect_failed",
            Self::WriteFailed => "write_failed",
            Self::ReceiptTimeout => "receipt_timeout",
            Self::NotEligible => "not_eligible",
            Self::KeyNotApproved => "key_not_approved",
            Self::SessionFull => "session_full",
            Self::Refused => "refused",
            Self::ScopedUnavailable => "scoped_unavailable",
            Self::NoProof => "no_proof",
            Self::NoHello => "no_hello",
            Self::SessionStoreFull => "session_store_full",
            Self::RestartPending => "restart_pending",
            Self::Blocked => "blocked",
        }
    }

    /// What the owner reads next to the reason (the CLI listing prints it as `detail`).
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::CapabilityUnknown => "the member has not shown that it handles group messages",
            Self::NoRoute => "no route to the member",
            Self::ConnectFailed => "could not connect to the member",
            Self::WriteFailed => "the copy may not have been written completely",
            Self::ReceiptTimeout => "no receipt yet",
            Self::NotEligible => "no longer eligible (removed or key refused)",
            Self::KeyNotApproved => "the member's key change is not approved",
            Self::SessionFull => "the ratchet session is full until the member writes back",
            Self::Refused => "the copy could not be sealed or kept",
            Self::ScopedUnavailable => "group-only delivery needs forward secrecy",
            Self::NoProof => "the member has not proven the group on a link to this node",
            Self::NoHello => "waiting for the member's scoped Hello",
            Self::SessionStoreFull => "the session store is full or the scoped session was evicted",
            Self::RestartPending => "a session restart from the member awaits your decision",
            Self::Blocked => "the member is blocked",
        }
    }
}

/// How a copy reaches a member: the pinned contact's personal session and the ordinary endpoint
/// path, or the group-only member's scoped ratchet over a direct proven link (step 3b). Chosen
/// when the copy is sealed, from what the member is then, and kept on the row so that a receipt
/// confirms only a copy that went the same way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Via {
    #[default]
    Contact,
    Scoped,
}

impl Via {
    pub(crate) fn is_contact(&self) -> bool {
        *self == Self::Contact
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Scoped => "group_only",
        }
    }
}

/// A member the snapshot did not give a delivery row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Skip {
    /// Written by step 3a for every group-only member. Kept so that a 3a file still reads; step
    /// 3b writes the two reasons below instead.
    NeedsScopedSession,
    /// The member's key change is pending or rejected.
    KeyNotApproved,
    /// A group-only member, and this node runs with forward secrecy off: the copy would have to
    /// go in a scoped ratchet.
    NeedsForwardSecrecy,
}

impl Skip {
    pub(crate) fn text(self) -> &'static str {
        match self {
            Self::NeedsScopedSession => {
                "needed a scoped session (queued before group-only delivery existed)"
            }
            Self::KeyNotApproved => "the member's key change is not approved",
            Self::NeedsForwardSecrecy => "needs forward secrecy (scoped ratchet)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Skipped {
    pub(crate) recipient: NodeId,
    pub(crate) reason: Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Message,
    Retract,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Delivery {
    pub(crate) recipient: NodeId,
    pub(crate) delivery_id: Uuid,
    pub(crate) state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<Reason>,
    /// Has any byte of a copy possibly left this node? `cancel` touches only rows where not.
    #[serde(default)]
    pub(crate) written: bool,
    /// `hello` or `fallback` when this copy started a forward-secrecy session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) first_flight: Option<String>,
    /// The path the last sealed copy took. Absent in a file written before step 3b, which means
    /// the contact path; the field is left out of a contact row, so a contact-only file is
    /// byte-for-byte what step 3a wrote.
    #[serde(default, skip_serializing_if = "Via::is_contact")]
    pub(crate) path: Via,
    /// The sealed copy, kept only while it is queued (sealed), in flight or unconfirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) packet: Option<Envelope>,
    #[serde(default)]
    pub(crate) attempts: u32,
    #[serde(default)]
    pub(crate) receipt_queries: u32,
    #[serde(default)]
    pub(crate) redeliveries: u32,
    /// How often the cached packet was released for a fresh seal.
    #[serde(default)]
    pub(crate) reseals: u32,
    #[serde(default)]
    pub(crate) next_attempt_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_attempt_ms: Option<u64>,
    /// D-56, copies of a message only: when and over what this copy first left this device.
    /// Written only once it did, so the file version stays the same (D-50). Never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) left: Option<Left>,
    /// D-56, copies of a message only: when the member's receipt came. Written only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) confirmed_ms: Option<u64>,
    /// A write of this copy is running right now (set when it starts, cleared when it ends). Kept
    /// in memory only, so the file does not change; after a restart no write is running. An
    /// in-flight row where this is false was written and waits out the receipt wait.
    #[serde(skip)]
    writing: bool,
    /// `begin_write` conservatively persists `written` before dialing. Until
    /// final admission we still know in memory if no copy could have escaped.
    #[serde(skip)]
    preparing_first_write: bool,
    #[serde(skip)]
    internet_hold_since: Option<u64>,
    /// This packet waited for the internet lane (`hold_for_internet`). Saved, so after a restart a
    /// copy left without internet support can still give its place back (5B-1 re-check L4).
    /// Written only when set, so other files stay the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    held_for_internet: bool,
}

impl Delivery {
    fn new(message: &[u8; 32], recipient: NodeId) -> Self {
        Self {
            recipient,
            delivery_id: delivery_id(message, recipient),
            state: State::Queued,
            reason: None,
            written: false,
            first_flight: None,
            path: Via::Contact,
            packet: None,
            attempts: 0,
            receipt_queries: 0,
            redeliveries: 0,
            reseals: 0,
            next_attempt_ms: 0,
            last_attempt_ms: None,
            left: None,
            confirmed_ms: None,
            writing: false,
            preparing_first_write: false,
            internet_hold_since: None,
            held_for_internet: false,
        }
    }

    /// Holds a sealed packet and so a place in the window.
    pub(crate) fn holds_packet(&self) -> bool {
        self.packet.is_some() && !self.state.terminal()
    }

    fn finish(&mut self, state: State, reason: Option<Reason>) {
        self.state = state;
        self.reason = reason;
        self.packet = None;
        self.writing = false;
    }

    fn schedule_recovery(&mut self, now: u64) {
        let attempts = self.receipt_queries.saturating_add(self.redeliveries);
        self.last_attempt_ms = Some(now);
        self.next_attempt_ms = now.saturating_add(
            (RECOVERY_STEP_MS << attempts.min(6).saturating_sub(1)).min(RECOVERY_CAP_MS),
        );
    }

    /// The ordinary backoff of a row that could not be sealed or written. It never brings an
    /// earlier retry than the deadline the row already has: a row just given back waits out its
    /// pause of the reseal schedule, and a pass that goes on to say why it waits must not shorten
    /// that pause to a few seconds.
    fn backoff(&mut self, now: u64) {
        let step =
            (RECOVERY_STEP_MS << self.attempts.min(6).saturating_sub(1)).min(RECOVERY_CAP_MS);
        self.next_attempt_ms = self.next_attempt_ms.max(now.saturating_add(step));
    }

    /// Is this a live row holding a packet sealed on `path` that nothing is writing right now? A
    /// copy that was written and waits out its receipt wait (in flight, but no write running)
    /// counts: it goes back as unconfirmed, with its delivery ID and its written state kept.
    fn gives_back_on(&self, path: Via) -> bool {
        !self.state.terminal()
            && !(self.state == State::InFlight && self.writing)
            && self.packet.is_some()
            && self.path == path
    }

    /// Drop the packet at once: the place in the window is free now. The row is sealed again at
    /// once (`paced` of `None`: a path change or a lost session) or after the pause of the
    /// reseal schedule (`Some(now)`: a route, proof or support that went away, which can come
    /// and go quickly). The step the old packet spent is gone, so this counts as a reseal.
    fn give_back_packet(&mut self, paced: Option<u64>) {
        self.writing = false;
        self.packet = None;
        self.receipt_queries = 0;
        self.redeliveries = 0;
        self.reseals = self.reseals.saturating_add(1);
        self.next_attempt_ms = 0;
        if let Some(now) = paced {
            self.last_attempt_ms = Some(now);
            self.next_attempt_ms = now.saturating_add(self.reseal_pause());
        }
        self.state = if self.written {
            State::Unconfirmed
        } else {
            State::Queued
        };
    }

    /// The pause the reseal schedule gives the row after its latest reseal.
    fn reseal_pause(&self) -> u64 {
        let step = (self.reseals as usize)
            .saturating_sub(1)
            .min(RESEAL_PAUSES_MS.len() - 1);
        RESEAL_PAUSES_MS[step]
    }

    /// Is a given-back row still inside the pause of the reseal schedule? A wake-up (a route, a
    /// proof) does not cut that pause short, or a few quick clear-and-restore cycles would use
    /// up all the reseals.
    fn paused_after_give_back(&self, now: u64) -> bool {
        self.packet.is_none()
            && self.reseals > 0
            && self
                .last_attempt_ms
                .is_some_and(|at| now < at.saturating_add(self.reseal_pause()))
    }

    /// When a row that could not reach the member may try again now that a route was found, if
    /// that is sooner than planned. A row that gave up packets still waits out a quarter of its
    /// pause: a link that comes and goes would otherwise use up all the reseals within a minute,
    /// and the copy would never be sent. So the whole schedule is at most four times as fast.
    fn after_route_found(&self, now: u64) -> Option<u64> {
        if self.state.terminal()
            || self.packet.is_some()
            || self.exhausted()
            || !matches!(self.reason, Some(Reason::NoRoute | Reason::ConnectFailed))
        {
            return None;
        }
        let at = match self.last_attempt_ms {
            Some(last) if self.reseals > 0 && last <= now => last + self.reseal_pause() / 4,
            _ => 0,
        };
        let at = if at <= now { 0 } else { at };
        (at < self.next_attempt_ms).then_some(at)
    }

    /// Give up the cached packet and with it the place in the window. The next seal uses a fresh
    /// ratchet step and the same delivery ID, after a pause that grows with every give-up. After
    /// [`MAX_RESEALS`] reseals the row is exhausted: it is no longer chased (see
    /// `RESEAL_PAUSES_MS` for why).
    fn give_up_packet(&mut self, now: u64) {
        self.packet = None;
        self.internet_hold_since = None;
        self.held_for_internet = false;
        self.receipt_queries = 0;
        self.redeliveries = 0;
        self.reseals = self.reseals.saturating_add(1);
        let step = (self.reseals as usize - 1).min(RESEAL_PAUSES_MS.len() - 1);
        self.next_attempt_ms = now.saturating_add(RESEAL_PAUSES_MS[step]);
    }

    /// No more reseals: the row keeps its state and its history but no packet and no work.
    pub(crate) fn exhausted(&self) -> bool {
        self.reseals > MAX_RESEALS
    }

    /// Does this row need a worker pass, and which? The one rule shared by `next_work` and
    /// `next_due`. A row that needs a new packet waits, and is not due, while the group's window
    /// is full or the row is exhausted.
    fn phase(&self, window_open: bool) -> Option<Phase> {
        match self.state {
            State::Queued if self.packet.is_some() => Some(Phase::Write),
            State::Queued | State::Unconfirmed if self.packet.is_none() => {
                (window_open && !self.exhausted()).then_some(Phase::Seal)
            }
            State::Unconfirmed => Some(Phase::Recover),
            _ => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    #[serde(with = "hex32")]
    pub(crate) message: [u8; 32],
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
    pub(crate) created_at_ms: u64,
    pub(crate) expires_at_ms: u64,
    pub(crate) hops: u8,
    #[serde(with = "base64_bytes")]
    sealed: Vec<u8>,
    pub(crate) deliveries: Vec<Delivery>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) skipped: Vec<Skipped>,
}

fn label(group: NodeId, message: &[u8; 32]) -> Vec<u8> {
    let mut label = b"group_outbox\0".to_vec();
    label.extend_from_slice(group.as_bytes());
    label.extend_from_slice(message);
    label
}

impl Record {
    pub(crate) fn finished(&self) -> bool {
        self.deliveries.iter().all(|row| row.state.terminal())
    }

    pub(super) fn scrubbed(&self) -> bool {
        self.sealed.is_empty()
    }

    /// Every member row is delivered (a record with no recipients counts): the only kind of
    /// record the node removes by itself to make room (D-44).
    pub(crate) fn fully_delivered(&self) -> bool {
        self.deliveries
            .iter()
            .all(|row| row.state == State::Delivered)
    }

    /// The signed wire, opened from its at-rest seal.
    pub(crate) fn wire(&self, identity: &Identity, group: NodeId) -> Result<Vec<u8>> {
        ensure!(!self.scrubbed(), "group message was retracted");
        let plain = identity
            .open_at_rest(&label(group, &self.message), &self.sealed)
            .map_err(|_| anyhow::anyhow!("saved group outbox record failed authentication"))?;
        Ok(plain.to_vec())
    }

    pub(crate) fn row(&self, recipient: NodeId) -> Option<&Delivery> {
        self.deliveries
            .iter()
            .find(|row| row.recipient == recipient)
    }

    fn row_mut(&mut self, recipient: NodeId) -> Option<&mut Delivery> {
        self.deliveries
            .iter_mut()
            .find(|row| row.recipient == recipient)
    }
}

mod hex32 {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = hex::decode(&text).map_err(de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| de::Error::custom("message id must be 32 bytes"))
    }
}

mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        URL_SAFE_NO_PAD.decode(text).map_err(de::Error::custom)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDoc {
    version: u8,
    owner: NodeId,
    group: NodeId,
    /// The highest own sequence number ever queued here. The send commit is two files (the
    /// message store, then this one); a restart queues what the store holds above this mark.
    #[serde(default)]
    enqueued_through: u64,
    records: Vec<Record>,
}

/// What the worker should do next with one delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// No sealed packet (a first copy, a released one, or one proven unwritten): seal one after
    /// reserving a place in the window (the ratchet advances and is saved first).
    Seal,
    /// A sealed packet that has not been written yet (or whose write was proven not to happen).
    Write,
    /// Unconfirmed with its packet: ask, redeliver, or release it.
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Work {
    pub(crate) group: NodeId,
    pub(crate) message: [u8; 32],
    pub(crate) recipient: NodeId,
    pub(crate) phase: Phase,
}

/// What was just queued, for the owner and the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Queued {
    pub(crate) fanout: usize,
    pub(crate) skipped: Vec<Skipped>,
}

#[derive(Clone)]
pub(crate) struct GroupOutbox {
    owner: NodeId,
    group: NodeId,
    enqueued_through: u64,
    records: Vec<Record>,
}

impl GroupOutbox {
    fn empty(owner: NodeId, group: NodeId) -> Self {
        Self {
            owner,
            group,
            enqueued_through: 0,
            records: Vec::new(),
        }
    }

    fn file(&self) -> FileDoc {
        FileDoc {
            version: VERSION,
            owner: self.owner,
            group: self.group,
            enqueued_through: self.enqueued_through,
            records: self.records.clone(),
        }
    }

    fn from_file(file: FileDoc, owner: NodeId, group: NodeId) -> Result<Self> {
        ensure!(file.version == VERSION, "unsupported group outbox version");
        ensure!(
            file.owner == owner && file.group == group,
            "group outbox belongs to a different owner or group"
        );
        ensure!(
            file.records.len() <= MAX_RECORDS_PER_GROUP,
            "group outbox holds too many records"
        );
        let mut seen = std::collections::BTreeSet::new();
        for record in &file.records {
            ensure!(
                seen.insert(record.message),
                "duplicate record in group outbox"
            );
            ensure!(
                !record.scrubbed() || (record.kind == Kind::Message && record.finished()),
                "only a finished group message can have a scrubbed wire"
            );
            ensure!(
                record.deliveries.len() + record.skipped.len() <= MAX_ROWS,
                "group outbox record has too many rows"
            );
            ensure!(
                (1..=pathweft_core::DEFAULT_HOPS).contains(&record.hops),
                "group outbox record has invalid hops"
            );
            let mut peers = std::collections::BTreeSet::new();
            for row in &record.deliveries {
                ensure!(peers.insert(row.recipient), "duplicate delivery row");
                ensure!(
                    row.delivery_id == delivery_id(&record.message, row.recipient),
                    "delivery id does not match its message"
                );
                ensure!(
                    row.packet.is_none() || !row.state.terminal(),
                    "a finished delivery keeps no packet"
                );
                ensure!(
                    record.kind == Kind::Message
                        || (row.left.is_none() && row.confirmed_ms.is_none()),
                    "only the copy of a message keeps when it left and was confirmed"
                );
                ensure!(
                    row.confirmed_ms.is_none() || row.state == State::Delivered,
                    "a copy that was not delivered has a confirmation time"
                );
                if let Some(left) = &row.left {
                    left.validate()?;
                }
            }
        }
        Ok(Self {
            owner,
            group,
            enqueued_through: file.enqueued_through,
            records: file.records,
        })
    }

    pub(crate) fn records(&self) -> &[Record] {
        &self.records
    }

    pub(crate) fn record(&self, message: &[u8; 32]) -> Option<&Record> {
        self.records
            .iter()
            .find(|record| &record.message == message)
    }

    pub(crate) fn enqueued_through(&self) -> u64 {
        self.enqueued_through
    }

    /// Even a file predating the watermark can prove a local number was used.
    pub(super) fn last_local_number(&self) -> u64 {
        self.records
            .iter()
            .map(|record| record.seq)
            .fold(self.enqueued_through, u64::max)
    }

    fn record_mut(&mut self, message: &[u8; 32]) -> Option<&mut Record> {
        self.records
            .iter_mut()
            .find(|record| &record.message == message)
    }

    fn window_used(&self) -> usize {
        self.records
            .iter()
            .flat_map(|record| &record.deliveries)
            .filter(|row| row.holds_packet())
            .count()
    }

    fn serialized(&self) -> Vec<u8> {
        serde_json::to_vec(&self.file()).expect("group outbox serializes")
    }
}

/// Everything the node keeps of the group outboxes. Plain data: the caller serialises access.
pub(crate) struct GroupOutboxes {
    directory: PathBuf,
    owner: NodeId,
    groups: BTreeMap<NodeId, GroupOutbox>,
    /// The next pick in the round robin, as an index into the flat list of live deliveries.
    cursor: usize,
    /// Places in the window promised to a seal that is under way (memory only): a place is
    /// reserved before the ratchet advances, so no step is spent for a packet that cannot be
    /// kept.
    reserved: BTreeMap<NodeId, std::collections::BTreeSet<([u8; 32], NodeId)>>,
    /// testing telemetry (D-118): lock-free aggregate counters.
    telemetry: Option<std::sync::Arc<crate::node::check::TelemetryCounters>>,
    #[cfg(test)]
    pub(crate) limit_records: Option<usize>,
}

fn file_name(group: NodeId) -> String {
    format!("{group}.json")
}

impl GroupOutboxes {
    /// testing telemetry (D-118)
    pub(crate) fn set_telemetry(
        &mut self,
        telemetry: std::sync::Arc<crate::node::check::TelemetryCounters>,
    ) {
        self.telemetry = Some(telemetry);
    }
    pub(crate) fn directory(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".group-outbox")
    }

    /// Open every outbox file in the folder. A file that does not belong to this owner, has an
    /// unknown version or is over a limit is an error: nothing is replaced or cleared.
    pub(crate) fn open(control: &Path, owner: NodeId) -> Result<Self> {
        let directory = Self::directory(control)?;
        let mut groups = BTreeMap::new();
        match std::fs::read_dir(&directory) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    let temporary = format!(".json.tmp-{owner}");
                    if let Some(stem) = name.strip_suffix(temporary.as_str()) {
                        if let Ok(group) = stem.parse::<NodeId>() {
                            storage::discard_private_temporary(
                                &directory.join(file_name(group)),
                                owner,
                                MAX_FILE_BYTES,
                            )?;
                        }
                        continue;
                    }
                    let Some(group) = super::group_file_id(&path) else {
                        continue;
                    };
                    let file: Option<FileDoc> = storage::read_private_json(&path, MAX_FILE_BYTES)?;
                    if let Some(file) = file {
                        groups.insert(group, GroupOutbox::from_file(file, owner, group)?);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let total: usize = groups.values().map(|outbox| outbox.records.len()).sum();
        ensure!(total <= MAX_RECORDS, "group outboxes hold too many records");
        Ok(Self {
            directory,
            owner,
            groups,
            cursor: 0,
            reserved: BTreeMap::new(),
            telemetry: None, // testing telemetry (D-118)
            #[cfg(test)]
            limit_records: None,
        })
    }

    pub(crate) fn path(&self, group: NodeId) -> PathBuf {
        self.directory.join(file_name(group))
    }

    pub(crate) fn groups(&self) -> Vec<NodeId> {
        self.groups.keys().copied().collect()
    }

    pub(crate) fn get(&self, group: NodeId) -> Option<&GroupOutbox> {
        self.groups.get(&group)
    }

    /// Use the local forget watermark even after losing the outbox. Keep all
    /// existing deliveries; the next ordinary save persists the raised mark.
    pub(crate) fn seed_enqueued_through(&mut self, group: NodeId, forgotten: Option<u64>) -> u64 {
        if let Some(floor) = forgotten {
            let outbox = self
                .groups
                .entry(group)
                .or_insert_with(|| GroupOutbox::empty(self.owner, group));
            outbox.enqueued_through = outbox.enqueued_through.max(floor);
        }
        self.get(group).map_or(0, GroupOutbox::enqueued_through)
    }

    pub(crate) fn total_records(&self) -> usize {
        self.groups
            .values()
            .map(|outbox| outbox.records.len())
            .sum()
    }

    /// A proven retract or local forget ends even a previously written copy. Keep its history (in
    /// particular `written` and any terminal result), but never its packet or wire.
    /// Called under the group's transaction lock, before any proof can be pruned.
    pub(super) fn suppress(&mut self, group: NodeId, targets: &BTreeSet<[u8; 32]>) -> Result<()> {
        let matches = |record: &Record| {
            record.kind == Kind::Message && !record.scrubbed() && targets.contains(&record.message)
        };
        if !self
            .get(group)
            .is_some_and(|outbox| outbox.records.iter().any(matches))
        {
            return Ok(());
        }
        self.mutate(group, |outbox| {
            for record in &mut outbox.records {
                if matches(record) {
                    for row in &mut record.deliveries {
                        if !row.state.terminal() {
                            if row.preparing_first_write {
                                row.written = false;
                            }
                            row.finish(State::Cancelled, None);
                        }
                    }
                    record.sealed.clear();
                }
            }
            Ok(())
        })?;
        if let Some(slots) = self.reserved.get_mut(&group) {
            slots.retain(|(message, _)| !targets.contains(message));
        }
        Ok(())
    }

    /// Every message of `group`, for an app that is gone. Its retractions are still delivered.
    pub(super) fn suppress_all(&mut self, group: NodeId) -> Result<()> {
        let targets = self.get(group).map_or_else(BTreeSet::new, |outbox| {
            let messages = outbox.records.iter().filter(|r| r.kind == Kind::Message);
            messages.map(|record| record.message).collect()
        });
        self.suppress(group, &targets)
    }

    /// Which limit stops `records` more records in `group`, and whether only a record of that
    /// group (`false`) or any record on the node (`true`) can make room.
    fn blocking(&self, group: NodeId) -> Option<(bool, &'static str)> {
        self.blocking_for(group, 1)
    }

    fn blocking_for(&self, group: NodeId, records: usize) -> Option<(bool, &'static str)> {
        let limit = {
            #[cfg(test)]
            {
                self.limit_records.unwrap_or(MAX_RECORDS_PER_GROUP)
            }
            #[cfg(not(test))]
            {
                MAX_RECORDS_PER_GROUP
            }
        };
        let (current, bytes) = self.groups.get(&group).map_or((0, 0), |outbox| {
            (outbox.records.len(), outbox.serialized().len())
        });
        if current + records > limit {
            return Some((
                false,
                "the group outbox is full (16 records); remove a finished one with `pathweft group outbox-forget`",
            ));
        }
        if self.total_records() + records > MAX_RECORDS {
            return Some((
                true,
                "the node's group outboxes are full (64 records); remove a finished one with `pathweft group outbox-forget`",
            ));
        }
        if bytes + records * RECORD_RESERVE + WINDOW * PACKET_RESERVE > MAX_FILE_BYTES {
            return Some((
                false,
                "the group outbox file is full (1 MiB); remove a finished record with `pathweft group outbox-forget`",
            ));
        }
        None
    }

    /// Is there room for one more record in `group`? Checked before a message is signed, so a
    /// full outbox spends no sequence number (D-17).
    pub(crate) fn room(&self, group: NodeId) -> Result<()> {
        match self.blocking(group) {
            Some((_, reason)) => bail!(reason),
            None => Ok(()),
        }
    }

    /// Is there room for `records` more records in `group` (the parts of one split text)?
    /// Checked before the first part is signed, so a refusal saves no part at all.
    pub(crate) fn room_for(&self, group: NodeId, records: usize) -> Result<()> {
        let limit = {
            #[cfg(test)]
            {
                self.limit_records.unwrap_or(MAX_RECORDS_PER_GROUP)
            }
            #[cfg(not(test))]
            {
                MAX_RECORDS_PER_GROUP
            }
        };
        let (current, bytes) = self.groups.get(&group).map_or((0, 0), |outbox| {
            (outbox.records.len(), outbox.serialized().len())
        });
        ensure!(
            current + records <= limit,
            "the group outbox is full ({limit} records); this message goes as {records} parts \
             and only {} places are free in the group; remove a finished one with \
             `pathweft group outbox-forget`",
            limit - current
        );
        ensure!(
            self.total_records() + records <= MAX_RECORDS,
            "the node's group outboxes are full ({MAX_RECORDS} records); this message goes as \
             {records} parts; remove a finished one with `pathweft group outbox-forget`"
        );
        ensure!(
            bytes + records * RECORD_RESERVE + WINDOW * PACKET_RESERVE <= MAX_FILE_BYTES,
            "the group outbox file is full (1 MiB); this message goes as {records} parts; \
             remove a finished record with `pathweft group outbox-forget`"
        );
        Ok(())
    }

    /// Make room for `records` more records in `group` (D-44): while a limit stops them, remove the OLDEST
    /// record whose member rows are all delivered (a record with no recipients counts), within the
    /// group for the group and file limits, anywhere on the node for the node limit. A record with
    /// any row that is expired, cancelled, cancelled-removed, unconfirmed or still live is never
    /// removed here; only an explicit `forget` removes it. Returns the records removed. When
    /// nothing can be removed the error names `outbox-forget`; what was removed before the failure is
    /// returned either way. Called under the node's
    /// send lock, before the message is signed.
    pub(crate) fn make_room(
        &mut self,
        group: NodeId,
        records: usize,
    ) -> (Vec<(NodeId, [u8; 32])>, Result<()>) {
        let mut pruned = Vec::new();
        while let Some((node_wide, reason)) = self.blocking_for(group, records) {
            let oldest = self
                .groups
                .iter()
                .filter(|(id, _)| node_wide || **id == group)
                .flat_map(|(id, outbox)| {
                    outbox
                        .records
                        .iter()
                        .filter(|record| record.fully_delivered())
                        .map(move |record| (record.created_at_ms, record.seq, *id, record.message))
                })
                .min();
            let Some((_, _, from, message)) = oldest else {
                return (pruned, Err(anyhow::anyhow!(reason)));
            };
            if let Err(error) = self.mutate(from, |outbox| {
                outbox.records.retain(|record| record.message != message);
                Ok(())
            }) {
                return (pruned, Err(error));
            }
            pruned.push((from, message));
        }
        (pruned, Ok(()))
    }

    /// Apply `change` to a copy of the group's outbox, save the copy, then keep it.
    fn mutate<T>(
        &mut self,
        group: NodeId,
        change: impl FnOnce(&mut GroupOutbox) -> Result<T>,
    ) -> Result<T> {
        let mut next = self
            .groups
            .get(&group)
            .cloned()
            .unwrap_or_else(|| GroupOutbox::empty(self.owner, group));
        let value = change(&mut next)?;
        // The internet hold means nothing once a row is final or has no packet: keep the saved
        // file as older builds read it (5B-2 review 7).
        for record in &mut next.records {
            for row in &mut record.deliveries {
                if row.state.terminal() || row.packet.is_none() {
                    row.held_for_internet = false;
                }
            }
        }
        let bytes = next.serialized();
        ensure!(
            bytes.len() <= MAX_FILE_BYTES,
            "group outbox exceeds its size limit"
        );
        let path = self.path(group);
        storage::private_directory(&self.directory)?;
        storage::write_private_state(&path, self.owner, &bytes, MAX_FILE_BYTES)?;
        self.groups.insert(group, next);
        Ok(value)
    }

    /// Queue one record with a delivery row for each of `recipients` (the send-time snapshot).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue(
        &mut self,
        identity: &Identity,
        group: NodeId,
        message: [u8; 32],
        seq: u64,
        kind: Kind,
        wire: &[u8],
        recipients: &[NodeId],
        skipped: Vec<Skipped>,
        hops: u8,
        lifetime_ms: u64,
        now: u64,
    ) -> Result<Queued> {
        DeliveryBudget { lifetime_ms, hops }.validate()?;
        ensure!(
            recipients.len() + skipped.len() <= MAX_ROWS,
            "a group has at most 24 other members"
        );
        let rows: Vec<Delivery> = recipients
            .iter()
            .map(|recipient| Delivery::new(&message, *recipient))
            .collect();
        let queued = Queued {
            fanout: rows.len(),
            skipped: skipped.clone(),
        };
        let existing = self
            .groups
            .get(&group)
            .and_then(|outbox| outbox.record(&message));
        match existing {
            // The same record again (a repeated call) changes nothing, but it must be the same
            // record: another hop budget or lifetime would be silently lost, so it is refused.
            Some(record) => {
                ensure!(!record.scrubbed(), "group message was retracted");
                ensure!(
                    record.hops == hops
                        && record.expires_at_ms.saturating_sub(record.created_at_ms) == lifetime_ms,
                    "a record for this message is already queued with a different hop budget or lifetime"
                );
            }
            None => self.room(group)?,
        }
        let sealed = identity.seal_at_rest(&label(group, &message), wire)?;
        let added = self.mutate(group, move |outbox| {
            outbox.enqueued_through = outbox.enqueued_through.max(seq);
            if outbox.record(&message).is_some() {
                return Ok(false);
            }
            outbox.records.push(Record {
                message,
                seq,
                kind,
                created_at_ms: now,
                expires_at_ms: now.saturating_add(lifetime_ms),
                hops,
                sealed,
                deliveries: rows,
                skipped,
            });
            Ok(true)
        })?;
        if added
            && kind == Kind::Message
            && let Some(telemetry) = &self.telemetry
        {
            telemetry.record_grp_sent(queued.fanout); // testing telemetry (D-118)
        }
        Ok(queued)
    }

    // ---- the worker's view ----

    /// Packets held (and promised) in the group's window.
    pub(crate) fn window_used(&self, group: NodeId) -> usize {
        self.groups.get(&group).map_or(0, GroupOutbox::window_used)
            + self.reserved.get(&group).map_or(0, |held| held.len())
    }

    /// Reserve a place in the group's window and room in its file for one more sealed packet,
    /// BEFORE the ratchet advances. `Ok(false)`: the window is full (nothing is wrong; the row
    /// waits for a place to free). An error: the file has no room for another packet. The
    /// reservation ends with [`Self::sealed`] or [`Self::release_reservation`].
    pub(crate) fn reserve_seal(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
    ) -> Result<bool> {
        let Some(outbox) = self.groups.get(&group) else {
            return Ok(false);
        };
        let Some(row) = outbox
            .record(message)
            .and_then(|record| record.row(recipient))
        else {
            return Ok(false);
        };
        if row.phase(true) != Some(Phase::Seal) {
            return Ok(false);
        }
        let key = (*message, recipient);
        if self
            .reserved
            .get(&group)
            .is_some_and(|held| held.contains(&key))
        {
            return Ok(true);
        }
        if self.window_used(group) >= WINDOW {
            return Ok(false);
        }
        let promised = self.reserved.get(&group).map_or(0, |held| held.len());
        ensure!(
            outbox.serialized().len() + (promised + 1) * PACKET_RESERVE <= MAX_FILE_BYTES,
            "the group outbox file has no room for another sealed copy (1 MiB)"
        );
        self.reserved.entry(group).or_default().insert(key);
        Ok(true)
    }

    /// Give back a reservation that was not used (idempotent).
    pub(crate) fn release_reservation(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
    ) {
        if let Some(held) = self.reserved.get_mut(&group) {
            held.remove(&(*message, recipient));
            if held.is_empty() {
                self.reserved.remove(&group);
            }
        }
    }

    /// The next piece of work due at `now`, round-robin over every live delivery of every group.
    pub(crate) fn next_work(&mut self, now: u64) -> Option<Work> {
        let mut flat = Vec::new();
        for (group, outbox) in &self.groups {
            let window_open = self.window_used(*group) < WINDOW;
            for record in &outbox.records {
                for row in &record.deliveries {
                    if row.next_attempt_ms > now {
                        continue;
                    }
                    let Some(phase) = row.phase(window_open) else {
                        continue;
                    };
                    flat.push(Work {
                        group: *group,
                        message: record.message,
                        recipient: row.recipient,
                        phase,
                    });
                }
            }
        }
        if flat.is_empty() {
            return None;
        }
        let index = self.cursor % flat.len();
        self.cursor = index + 1;
        Some(flat[index])
    }

    /// When is the next row due? For the worker's sleep. A row that waits for a place in a full
    /// window, an exhausted row and a finished one are not due: the worker is woken when a place
    /// frees. The one other event is expiry.
    pub(crate) fn next_due(&self, now: u64) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        let mut note = |at: u64| earliest = Some(earliest.map_or(at, |best| best.min(at)));
        for (group, outbox) in &self.groups {
            let window_open = self.window_used(*group) < WINDOW;
            for record in &outbox.records {
                for row in &record.deliveries {
                    if row.state.terminal() {
                        continue;
                    }
                    note(record.expires_at_ms.max(now));
                    if row.state == State::InFlight {
                        if let Some(at) = row.last_attempt_ms {
                            note(at.saturating_add(RECEIPT_WAIT_MS).max(now));
                        }
                    } else if row.phase(window_open).is_some() {
                        note(row.next_attempt_ms.max(now));
                    }
                }
            }
        }
        earliest
    }

    fn with_row<T>(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        change: impl FnOnce(&mut Delivery, &Record) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let Some(outbox) = self.groups.get(&group) else {
            return Ok(None);
        };
        if outbox
            .record(message)
            .and_then(|record| record.row(recipient))
            .is_none()
        {
            return Ok(None);
        }
        let mut found = None;
        self.mutate(group, |outbox| {
            let record = outbox.record_mut(message).context("unknown record")?;
            let snapshot = record.clone();
            let row = record.row_mut(recipient).context("unknown row")?;
            found = change(row, &snapshot)?;
            Ok(())
        })?;
        Ok(found)
    }

    /// Record a freshly sealed packet (the session was saved first). The row stays queued.
    pub(crate) fn sealed(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        packet: Envelope,
        first_flight: Option<String>,
        path: Via,
    ) -> Result<bool> {
        // The place was reserved before the ratchet advanced; it is now either kept as a packet
        // or given back.
        self.release_reservation(group, message, recipient);
        let held_by_others = self.groups.get(&group).map_or(0, GroupOutbox::window_used)
            + self.reserved.get(&group).map_or(0, |held| held.len());
        Ok(self
            .with_row(group, message, recipient, |row, _| {
                if row.state != State::Queued && row.state != State::Unconfirmed {
                    return Ok(None);
                }
                // At most eight held packets per group on every path.
                ensure!(
                    row.packet.is_some() || held_by_others < WINDOW,
                    "the group's window of sealed copies is full"
                );
                row.internet_hold_since = None;
                row.held_for_internet = false;
                row.packet = Some(packet);
                row.path = path;
                if first_flight.is_some() {
                    row.first_flight = first_flight;
                }
                // A resealed unconfirmed copy goes out as a new first write.
                row.state = State::Queued;
                row.reason = None;
                row.next_attempt_ms = 0;
                Ok(Some(()))
            })?
            .is_some())
    }

    /// The write is about to start: persisted first, so a crash leaves the row in flight and the
    /// recovery path asks instead of writing blindly. Returns the previous `written` flag.
    pub(crate) fn begin_write(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<Option<bool>> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::Queued || row.packet.is_none() {
                return Ok(None);
            }
            let before = row.written;
            row.state = State::InFlight;
            row.writing = true;
            row.preparing_first_write = !before;
            row.written = true;
            row.attempts = row.attempts.saturating_add(1);
            row.last_attempt_ms = Some(now);
            Ok(Some(before))
        })
    }

    /// Last check after dialing. The caller holds the group's transaction
    /// guard, so this grant and a retract commit have an unambiguous order.
    pub(crate) fn admit_write(&mut self, work: Work, packet: Uuid) -> bool {
        let Some(row) = self
            .groups
            .get_mut(&work.group)
            .and_then(|outbox| outbox.record_mut(&work.message))
            .and_then(|record| record.row_mut(work.recipient))
        else {
            return false;
        };
        if row.state.terminal() || row.packet.as_ref().map(|held| held.id) != Some(packet) {
            return false;
        }
        row.preparing_first_write = false;
        true
    }

    /// Local retries must not spend ratchet steps while only the relay lane
    /// is usable. Yield a slot under pressure, keeping the delivery ID and
    /// internet schedule across the normal bounded reseal.
    pub(crate) fn wait_for_local_route(&mut self, work: Work, now: u64) -> Result<()> {
        let Some(outbox) = self.groups.get_mut(&work.group) else {
            return Ok(());
        };
        let pressure = outbox.window_used() >= WINDOW
            && outbox.records.iter().any(|r| {
                r.deliveries
                    .iter()
                    .any(|d| d.next_attempt_ms <= now && d.phase(true) == Some(Phase::Seal))
            });
        let Some(row) = outbox
            .record_mut(&work.message)
            .and_then(|r| r.row_mut(work.recipient))
        else {
            return Ok(());
        };
        if row.state != State::Unconfirmed {
            return Ok(());
        }
        if pressure
            && row
                .last_attempt_ms
                .is_some_and(|t| now.saturating_sub(t) >= RECOVERY_CAP_MS)
        {
            return self.release(work.group, &work.message, work.recipient, now);
        }
        row.next_attempt_ms = now.saturating_add(RECOVERY_CAP_MS);
        Ok(())
    }

    /// Keep the same packet available for both lanes after local failure.
    /// The group's window is full and another row is due to be sealed.
    fn seal_pressure(&self, group: NodeId, now: u64) -> bool {
        self.get(group).is_some_and(|outbox| {
            outbox.window_used() >= WINDOW
                && outbox.records.iter().any(|r| {
                    r.deliveries
                        .iter()
                        .any(|d| d.next_attempt_ms <= now && d.phase(true) == Some(Phase::Seal))
                })
        })
    }

    /// A copy held for the internet lane (`hold_for_internet` started its clock; after a restart
    /// the saved `held_for_internet` starts it again),
    /// now without support (internet off, binding gone, bit 1 dropped) and never confirmed
    /// nearby. As in `hold_for_internet`, it gives its packet back after `RECOVERY_CAP_MS`, but
    /// only while the window is full and another row is due to seal, so a reseal is spent only
    /// under pressure (5A re-check B N1). A copy that never waited for the internet just backs off,
    /// as before 5A (5B-1 review B M2).
    #[cfg(test)]
    pub(crate) fn wait_without_support(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        reason: Reason,
        now: u64,
    ) -> Result<()> {
        let pressure = self.seal_pressure(group, now);
        self.with_row(group, message, recipient, |row, _| {
            if row.state.terminal() {
                return Ok(None);
            }
            row.reason = Some(reason);
            row.attempts = row.attempts.saturating_add(1);
            // After a restart the clock is gone: a saved hold starts it again from now.
            if row.held_for_internet {
                row.internet_hold_since.get_or_insert(now);
            }
            if row.packet.is_some()
                && row
                    .internet_hold_since
                    .is_some_and(|since| now.saturating_sub(since) >= RECOVERY_CAP_MS)
                && pressure
            {
                row.give_up_packet(now);
            } else {
                row.backoff(now);
            }
            Ok(Some(()))
        })?;
        Ok(())
    }

    pub(crate) fn hold_for_internet(
        &mut self,
        work: Work,
        before: bool,
        reason: Reason,
        now: u64,
    ) -> Result<()> {
        // Local attempts update last_attempt_ms, so measure from the first
        // failed attempt for this packet even when no relay can be dialled.
        let pressure = self.seal_pressure(work.group, now);
        self.with_row(work.group, &work.message, work.recipient, |row, _| {
            if row.state != State::InFlight {
                return Ok(None);
            }
            row.writing = false;
            row.preparing_first_write = false;
            row.written = before;
            row.state = if before {
                State::Unconfirmed
            } else {
                State::Queued
            };
            row.reason = Some(reason);
            row.held_for_internet = true;
            if now.saturating_sub(*row.internet_hold_since.get_or_insert(now)) >= RECOVERY_CAP_MS
                && pressure
            {
                row.give_up_packet(now);
            } else {
                row.backoff(now);
            }
            Ok(Some(()))
        })?;
        Ok(())
    }

    pub(crate) fn internet_started(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        peer: NodeId,
        packet: Uuid,
        at_ms: u64,
    ) -> Result<bool> {
        Ok(self
            .with_row(group, message, peer, |row, record| {
                if row.state.terminal()
                    || row.writing
                    || row.packet.as_ref().map(|p| p.id) != Some(packet)
                {
                    return Ok(None);
                }
                row.written = true;
                row.state = State::Unconfirmed;
                // testing telemetry (E-131): a group copy written over the internet keeps
                // that first way so its receipt counts the delivery as internet (D-56).
                if record.kind == Kind::Message {
                    row.left.get_or_insert(Left::internet(at_ms));
                }
                Ok(Some(()))
            })?
            .is_some())
    }

    /// The write was proven not to have started: back to queued with a backoff.
    pub(crate) fn unwritten(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        written_before: bool,
        reason: Reason,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::InFlight {
                return Ok(None);
            }
            row.writing = false;
            // A copy that was written before (a reseal of an unconfirmed one) goes back to
            // unconfirmed, so the owner can still forget it; a first copy back to queued, so
            // the owner can still cancel it.
            row.state = if written_before {
                State::Unconfirmed
            } else {
                State::Queued
            };
            row.written = written_before;
            row.preparing_first_write = false;
            row.reason = Some(reason);
            // The packet and its place in the window are given up (a fresh ratchet step, the
            // same delivery ID, later); otherwise unreachable peers would hold all eight places.
            row.give_up_packet(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// A seal or route failure before any write: stay queued, say why, try later.
    pub(crate) fn wait(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        reason: Reason,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state.terminal() {
                return Ok(None);
            }
            row.reason = Some(reason);
            row.attempts = row.attempts.saturating_add(1);
            row.backoff(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// A seal failed AFTER the ratchet step was spent (the packet could not be saved): the step
    /// is gone like one of a released copy, so it counts against the row's reseal cap and the row
    /// pauses on the same slow schedule. The state is kept in memory even when the file cannot be
    /// saved, so a broken disk cannot make the worker spend a step every pass; the save error is
    /// returned.
    pub(crate) fn seal_failed(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<()> {
        let Some(mut next) = self.groups.get(&group).cloned() else {
            return Ok(());
        };
        let Some(row) = next
            .record_mut(message)
            .and_then(|record| record.row_mut(recipient))
        else {
            return Ok(());
        };
        if row.state.terminal() || row.packet.is_some() {
            return Ok(());
        }
        row.reason = Some(Reason::Refused);
        row.attempts = row.attempts.saturating_add(1);
        row.give_up_packet(now);
        let bytes = next.serialized();
        self.groups.insert(group, next);
        storage::private_directory(&self.directory)?;
        storage::write_private_state(&self.path(group), self.owner, &bytes, MAX_FILE_BYTES)
    }

    /// The write went through: the row waits for its receipt (still in flight until the receipt
    /// wait ends), and its copy may be given back if its proof goes meanwhile. Kept in memory.
    pub(crate) fn write_done(&mut self, group: NodeId, message: &[u8; 32], recipient: NodeId) {
        if let Some(row) = self
            .groups
            .get_mut(&group)
            .and_then(|outbox| outbox.record_mut(message))
            .and_then(|record| record.row_mut(recipient))
        {
            row.writing = false;
        }
    }

    /// A write failed after it may have started: wait for a receipt through the recovery path.
    pub(crate) fn failed_write(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::InFlight {
                return Ok(None);
            }
            row.writing = false;
            row.state = State::Unconfirmed;
            row.reason = Some(Reason::WriteFailed);
            row.schedule_recovery(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// Delivery confirmed by a receipt from exactly `recipient` for exactly this delivery ID, that
    /// arrived on the path the row's copy was sealed on (a receipt from the other path never
    /// confirms: a member who changed from contact to group-only, or back, answers the new path).
    pub(crate) fn confirm(
        &mut self,
        group: NodeId,
        recipient: NodeId,
        delivery: Uuid,
        path: Via,
    ) -> Result<bool> {
        let Some(message) = self.groups.get(&group).and_then(|outbox| {
            outbox
                .records
                .iter()
                .find(|record| {
                    record
                        .row(recipient)
                        .is_some_and(|row| row.delivery_id == delivery)
                })
                .map(|record| record.message)
        }) else {
            return Ok(false);
        };
        Ok(self
            .with_row(group, &message, recipient, |row, record| {
                if !matches!(
                    row.state,
                    State::InFlight | State::Unconfirmed | State::Queued
                ) || !row.written
                    || row.path != path
                {
                    return Ok(None);
                }
                row.finish(State::Delivered, None);
                // D-56: the one place where a copy of the person's message is known to have
                // arrived.
                let delivered_tel = if record.kind == Kind::Message {
                    let now = crate::outbox::now_ms().ok();
                    row.confirmed_ms = now;
                    let latency = now.and_then(|n| {
                        (record.created_at_ms > 0).then(|| n.saturating_sub(record.created_at_ms))
                    });
                    Some((row.left, latency))
                } else {
                    None
                };
                Ok(Some(delivered_tel))
            })?
            .inspect(|delivered_tel| {
                if let (Some(telemetry), Some((left, latency))) = (&self.telemetry, delivered_tel) {
                    telemetry.record_grp_delivered(*left, *latency); // testing telemetry (D-118)
                }
            })
            .is_some())
    }

    /// D-56: a copy of a message may have left this device, over the way `left` says. Kept only
    /// the first time, and saved with the next save of the row.
    pub(crate) fn note_left(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        left: Left,
    ) -> Result<()> {
        // In memory only, as `write_done`: the next save of the row (its receipt, a failed write
        // or the recovery) keeps it. A save for each copy would cost every group message one more
        // rewrite of the file per member; a crash in between loses only this hint.
        if let Some(row) = self
            .groups
            .get_mut(&group)
            .and_then(|outbox| outbox.record_mut(message))
            .filter(|record| record.kind == Kind::Message)
            .and_then(|record| record.row_mut(recipient))
        {
            row.left.get_or_insert(left);
        }
        Ok(())
    }

    /// Tests only: put an unconfirmed row back to "no recovery round yet", due at `due_ms`, so a
    /// test can arm a failure before the first round runs.
    #[cfg(test)]
    pub(crate) fn defer_recovery_for_test(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        due_ms: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            row.receipt_queries = 0;
            row.redeliveries = 0;
            row.next_attempt_ms = due_ms;
            Ok(Some(()))
        })?;
        Ok(())
    }

    pub(crate) fn query_attempt(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::Unconfirmed {
                return Ok(None);
            }
            row.receipt_queries = row.receipt_queries.saturating_add(1);
            row.schedule_recovery(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    pub(crate) fn redelivery_attempt(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::Unconfirmed {
                return Ok(None);
            }
            row.redeliveries = row.redeliveries.saturating_add(1);
            row.schedule_recovery(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// Drop the cached packet of an unconfirmed row after its bounded round, so it stops
    /// holding a place in the window. The row stays unconfirmed; the next try reseals, but only
    /// when it gets a place in the window, after a pause that grows with each reseal and at most
    /// [`MAX_RESEALS`] times, so a peer that stays silent costs few ratchet steps.
    pub(crate) fn release(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        now: u64,
    ) -> Result<()> {
        self.with_row(group, message, recipient, |row, _| {
            if row.state != State::Unconfirmed || row.packet.is_none() {
                return Ok(None);
            }
            row.give_up_packet(now);
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// A removal or key refusal: stop all future writes of `recipient` in this group, including
    /// retries of copies already transmitted. Returns how many rows ended.
    pub(crate) fn stop_recipient(
        &mut self,
        group: NodeId,
        recipient: NodeId,
        reason: Reason,
    ) -> Result<usize> {
        let live = self.groups.get(&group).is_some_and(|outbox| {
            outbox.records.iter().any(|record| {
                record
                    .row(recipient)
                    .is_some_and(|row| !row.state.terminal())
            })
        });
        if !live {
            return Ok(0);
        }
        self.mutate(group, |outbox| {
            let mut count = 0;
            for record in &mut outbox.records {
                if let Some(row) = record.row_mut(recipient)
                    && !row.state.terminal()
                {
                    row.finish(State::CancelledRemoved, Some(reason));
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    /// End every live row in a single save, retaining the watermark and any
    /// already finished rows for the owner.
    pub(crate) fn stop_group(&mut self, group: NodeId, reason: Reason) -> Result<usize> {
        if self
            .get(group)
            .is_none_or(|outbox| outbox.records.iter().all(Record::finished))
        {
            return Ok(0);
        }
        self.mutate(group, |outbox| {
            let mut count = 0;
            for record in &mut outbox.records {
                for row in &mut record.deliveries {
                    if !row.state.terminal() {
                        row.finish(State::CancelledRemoved, Some(reason));
                        count += 1;
                    }
                }
            }
            Ok(count)
        })
    }

    /// Time passes: an in-flight row with no receipt after the wait becomes unconfirmed, and a
    /// row past its lifetime expires and drops its packet. Returns how many rows changed.
    pub(crate) fn tick(&mut self, now: u64) -> Result<usize> {
        let mut changed = 0;
        let groups: Vec<NodeId> = self.groups.keys().copied().collect();
        for group in groups {
            let due = self.groups[&group].records.iter().any(|record| {
                record.deliveries.iter().any(|row| {
                    !row.state.terminal()
                        && (now >= record.expires_at_ms
                            || (row.state == State::InFlight
                                && row
                                    .last_attempt_ms
                                    .is_some_and(|at| now.saturating_sub(at) >= RECEIPT_WAIT_MS)))
                })
            });
            if !due {
                continue;
            }
            let mut expired_tel: Vec<Option<Reason>> = Vec::new(); // testing telemetry (D-118)
            changed += self.mutate(group, |outbox| {
                let mut count = 0;
                for record in &mut outbox.records {
                    let expired = now >= record.expires_at_ms;
                    for row in &mut record.deliveries {
                        if row.state.terminal() {
                            continue;
                        }
                        if expired {
                            row.finish(State::Expired, row.reason);
                            if record.kind == Kind::Message {
                                expired_tel.push(row.reason);
                            }
                            count += 1;
                        } else if row.state == State::InFlight
                            && row
                                .last_attempt_ms
                                .is_some_and(|at| now.saturating_sub(at) >= RECEIPT_WAIT_MS)
                        {
                            row.state = State::Unconfirmed;
                            row.reason = Some(Reason::ReceiptTimeout);
                            row.next_attempt_ms = now;
                            count += 1;
                        }
                    }
                }
                Ok(count)
            })?;
            if let Some(telemetry) = &self.telemetry {
                for reason in expired_tel {
                    telemetry.record_grp_expired(reason.map(Reason::name)); // testing telemetry (D-118)
                }
            }
        }
        Ok(changed)
    }

    /// Owner `cancel`: only rows that never wrote a copy. Returns how many ended.
    pub(crate) fn cancel(&mut self, group: NodeId, message: &[u8; 32]) -> Result<usize> {
        let exists = self
            .groups
            .get(&group)
            .and_then(|outbox| outbox.record(message))
            .is_some();
        ensure!(exists, "unknown group outbox record");
        self.mutate(group, |outbox| {
            let record = outbox.record_mut(message).context("unknown record")?;
            let mut count = 0;
            for row in &mut record.deliveries {
                if row.state == State::Queued && !row.written {
                    row.finish(State::Cancelled, None);
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    /// Owner `forget`: remove a record. Stops all future recovery of it; allowed at any time
    /// (an unconfirmed copy is simply no longer chased).
    pub(crate) fn forget(&mut self, group: NodeId, message: &[u8; 32]) -> Result<()> {
        let record = self
            .groups
            .get(&group)
            .and_then(|outbox| outbox.record(message))
            .context("unknown group outbox record")?;
        if !record.finished() {
            ensure!(
                record
                    .deliveries
                    .iter()
                    .all(|row| row.state.terminal() || row.state == State::Unconfirmed),
                "the record still has copies queued or in flight; cancel it first"
            );
        }
        self.mutate(group, |outbox| {
            outbox.records.retain(|record| &record.message != message);
            Ok(())
        })
    }

    /// A forget is retryable: discard the in-memory copy only after the
    /// directory sync. A seeded watermark may have no directory yet.
    pub(crate) fn remove_group(&mut self, group: NodeId) -> Result<()> {
        if self.directory.try_exists()? {
            storage::remove_private_state(&self.path(group), self.owner, MAX_FILE_BYTES)?;
        }
        self.groups.remove(&group);
        self.reserved.remove(&group);
        Ok(())
    }

    /// A sealed copy that cannot be delivered as it is (its session is gone after a reset or an
    /// eviction, or the member is now reached the other way): give the packet and its place back
    /// and seal again at once under the current session, with the same delivery ID. The step the
    /// old packet spent is gone, so the give-up counts as a reseal: the cap of ten bounds the
    /// ratchet steps one row can spend however often the session is lost. A copy that never
    /// left goes back to queued, one that may have left stays unconfirmed (the owner can still
    /// forget it). Returns whether anything changed.
    pub(crate) fn reseal_now(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
    ) -> Result<bool> {
        Ok(self
            .with_row(group, message, recipient, |row, _| {
                if row.state.terminal() || row.packet.is_none() {
                    return Ok(None);
                }
                row.give_back_packet(None);
                Ok(Some(()))
            })?
            .is_some())
    }

    /// Give back every sealed packet of `recipient` in `group` that was sealed on `path` and is
    /// not being written this very moment, at once and in one save: the places in the window go
    /// to rows that can use them. Nothing is spent (no ratchet step); each give-back counts as a
    /// reseal as [`Self::reseal_now`] does, but the replacement seal waits for the pause of the
    /// reseal schedule (a wake-up does not cut it short), and the delivery ID, the prior-write state
    /// (written rows return to unconfirmed, unwritten ones to queued) and the caps are kept.
    /// Returns how many rows changed.
    pub(crate) fn give_back(
        &mut self,
        group: NodeId,
        recipient: NodeId,
        path: Via,
        now: u64,
    ) -> Result<usize> {
        let any = self.groups.get(&group).is_some_and(|outbox| {
            outbox.records.iter().any(|record| {
                record
                    .row(recipient)
                    .is_some_and(|row| row.gives_back_on(path))
            })
        });
        if !any {
            return Ok(0);
        }
        self.mutate(group, |outbox| {
            let mut count = 0;
            for record in &mut outbox.records {
                if let Some(row) = record.row_mut(recipient)
                    && row.gives_back_on(path)
                {
                    row.give_back_packet(Some(now));
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    /// Something a waiting row needs has happened (a route, a proof, a Hello, a decision): let
    /// every unsealed row of `recipient` in `group` try again at once instead of after its
    /// backoff. Only the clock of a row that is waiting changes; nothing is spent.
    pub(crate) fn poke(&mut self, group: NodeId, recipient: NodeId) -> Result<usize> {
        let now = crate::outbox::now_ms().unwrap_or(0);
        let waiting = self.groups.get(&group).is_some_and(|outbox| {
            outbox.records.iter().any(|record| {
                record.row(recipient).is_some_and(|row| {
                    !row.state.terminal()
                        && row.packet.is_none()
                        && row.next_attempt_ms > 0
                        && !row.paused_after_give_back(now)
                })
            })
        });
        if !waiting {
            return Ok(0);
        }
        self.mutate(group, |outbox| {
            let mut count = 0;
            for record in &mut outbox.records {
                if let Some(row) = record.row_mut(recipient)
                    && !row.state.terminal()
                    && row.packet.is_none()
                    && row.next_attempt_ms > 0
                    && !row.exhausted()
                    && !row.paused_after_give_back(now)
                {
                    row.next_attempt_ms = 0;
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    /// A new route to `recipient` was found: a row whose last try could not reach the member
    /// tries again sooner. It still waits out a quarter of its pause (see
    /// [`Row::after_route_found`]). Only the clock of such a waiting row changes.
    pub(crate) fn poke_route(&mut self, group: NodeId, recipient: NodeId) -> Result<usize> {
        let now = crate::outbox::now_ms().unwrap_or(0);
        let waiting = self.groups.get(&group).is_some_and(|outbox| {
            outbox.records.iter().any(|record| {
                record
                    .row(recipient)
                    .is_some_and(|row| row.after_route_found(now).is_some())
            })
        });
        if !waiting {
            return Ok(0);
        }
        self.mutate(group, |outbox| {
            let mut count = 0;
            for record in &mut outbox.records {
                if let Some(row) = record.row_mut(recipient)
                    && let Some(at) = row.after_route_found(now)
                {
                    row.next_attempt_ms = at;
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    /// Members that have a live row in any group, for the sweep that ends a scope's rows.
    pub(crate) fn live_recipients(&self) -> Vec<(NodeId, NodeId)> {
        let mut found = std::collections::BTreeSet::new();
        for (group, outbox) in &self.groups {
            for record in &outbox.records {
                for row in &record.deliveries {
                    if !row.state.terminal() {
                        found.insert((*group, row.recipient));
                    }
                }
            }
        }
        found.into_iter().collect()
    }

    /// Live rows of one peer across groups, for re-encryption after a session reset.
    pub(crate) fn sealed_for(&self, recipient: NodeId) -> Vec<(NodeId, [u8; 32])> {
        let mut found = Vec::new();
        for (group, outbox) in &self.groups {
            for record in &outbox.records {
                if record
                    .row(recipient)
                    .is_some_and(|row| row.holds_packet() && row.state != State::Delivered)
                {
                    found.push((*group, record.message));
                }
            }
        }
        found
    }

    /// Replace the packet of a live row with a re-encrypted one (a fresh envelope ID, the same
    /// delivery ID). The row's state is kept: an in-flight copy is simply resent as the new one.
    pub(crate) fn replace_packet(
        &mut self,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        packet: Envelope,
    ) -> Result<bool> {
        Ok(self
            .with_row(group, message, recipient, |row, _| {
                if row.state.terminal() || row.packet.is_none() {
                    return Ok(None);
                }
                row.packet = Some(packet);
                if row.state == State::InFlight {
                    row.state = State::Unconfirmed;
                    row.next_attempt_ms = 0;
                }
                Ok(Some(()))
            })?
            .is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity::generate().unwrap()
    }

    fn peers(count: usize) -> Vec<NodeId> {
        (0..count)
            .map(|_| Identity::generate().unwrap().id())
            .collect()
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pw-test-gob-{name}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn control(&self) -> PathBuf {
            self.0.join("node.sock")
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn queue(
        outboxes: &mut GroupOutboxes,
        me: &Identity,
        group: NodeId,
        seed: u8,
        recipients: &[NodeId],
    ) -> [u8; 32] {
        let message = [seed; 32];
        outboxes
            .enqueue(
                me,
                group,
                message,
                u64::from(seed),
                Kind::Message,
                &[1, 1, 2, 3],
                recipients,
                Vec::new(),
                8,
                DEFAULT_LIFETIME_MS,
                1_000,
            )
            .unwrap();
        message
    }

    fn envelope(me: &Identity, to: &Identity) -> Envelope {
        me.seal(
            to.public_key(),
            pathweft_core::Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
        )
        .unwrap()
    }

    #[test]
    fn delivery_ids_are_stable_distinct_and_never_nil() {
        let people = peers(2);
        let message = [7; 32];
        assert_eq!(
            delivery_id(&message, people[0]),
            delivery_id(&message, people[0])
        );
        assert_ne!(
            delivery_id(&message, people[0]),
            delivery_id(&message, people[1])
        );
        assert_ne!(
            delivery_id(&[8; 32], people[0]),
            delivery_id(&message, people[0])
        );
        assert!(!delivery_id(&message, people[0]).is_nil());
    }

    #[test]
    fn a_record_holds_one_row_per_snapshot_member_and_survives_a_restart() {
        let dir = Dir::new("restart");
        let me = identity();
        let group = me.id();
        let people = peers(24);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        assert_eq!(
            boxes
                .get(group)
                .unwrap()
                .record(&message)
                .unwrap()
                .deliveries
                .len(),
            24
        );
        let again = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let record = again.get(group).unwrap().record(&message).unwrap();
        assert_eq!(record.deliveries.len(), 24);
        assert_eq!(record.wire(&me, group).unwrap(), vec![1, 1, 2, 3]);
        assert_eq!(again.get(group).unwrap().enqueued_through(), 1);
        // Another identity cannot open the file.
        assert!(GroupOutboxes::open(&dir.control(), Identity::generate().unwrap().id()).is_err());
    }

    #[test]
    fn at_most_eight_sealed_copies_per_group_and_the_rest_wait() {
        let dir = Dir::new("window");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(24);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        while let Some(work) = boxes.next_work(5_000) {
            if work.phase != Phase::Seal {
                break;
            }
            boxes
                .sealed(
                    group,
                    &message,
                    work.recipient,
                    envelope(&me, &to),
                    None,
                    Via::Contact,
                )
                .unwrap();
        }
        let used = boxes.get(group).unwrap().window_used();
        assert_eq!(used, WINDOW);
        // No further seal work is offered while the window is full.
        for _ in 0..40 {
            if let Some(work) = boxes.next_work(5_000) {
                assert_eq!(work.phase, Phase::Write);
            }
        }
    }

    /// A sealed copy of about the size of a three-event group packet (the helper above seals a
    /// tiny receipt, which would make a size assertion empty).
    fn big_envelope(me: &Identity, to: &Identity) -> Envelope {
        me.seal(
            to.public_key(),
            pathweft_core::Payload::GroupEvents {
                group_id: me.id(),
                events: vec!["A".repeat(500); 3],
            },
        )
        .unwrap()
    }

    fn row_of(boxes: &GroupOutboxes, group: NodeId, message: &[u8; 32], peer: NodeId) -> Delivery {
        boxes
            .get(group)
            .unwrap()
            .record(message)
            .unwrap()
            .row(peer)
            .unwrap()
            .clone()
    }

    /// Reserve, seal and start writing one row, as the worker does.
    fn seal_and_begin(
        boxes: &mut GroupOutboxes,
        me: &Identity,
        to: &Identity,
        work: Work,
        now: u64,
    ) -> bool {
        assert_eq!(work.phase, Phase::Seal);
        if !boxes
            .reserve_seal(work.group, &work.message, work.recipient)
            .unwrap()
        {
            return false;
        }
        assert!(
            boxes
                .sealed(
                    work.group,
                    &work.message,
                    work.recipient,
                    big_envelope(me, to),
                    None,
                    Via::Contact,
                )
                .unwrap()
        );
        boxes
            .begin_write(work.group, &work.message, work.recipient, now)
            .unwrap()
            .is_some()
    }

    #[test]
    fn group_internet_queued_copies_yield_under_window_pressure() {
        let dir = Dir::new("internet-pressure");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), group).unwrap();
        let people = peers(2);
        let mut held = vec![];
        for seed in 1..=8 {
            let message = queue(&mut boxes, &me, group, seed, &people[..1]);
            let work = Work {
                group,
                message,
                recipient: people[0],
                phase: Phase::Seal,
            };
            assert!(seal_and_begin(&mut boxes, &me, &to, work, 5000));
            boxes
                .hold_for_internet(work, false, Reason::NoRoute, 5000)
                .unwrap();
            held.push(work);
        }
        let next = queue(&mut boxes, &me, group, 9, &people[1..]);
        assert_eq!(boxes.window_used(group), WINDOW);
        for work in held {
            let now = 5000 + RECOVERY_CAP_MS;
            boxes
                .begin_write(group, &work.message, work.recipient, now)
                .unwrap()
                .unwrap();
            boxes
                .hold_for_internet(work, false, Reason::NoRoute, now)
                .unwrap();
        }
        assert!(boxes.reserve_seal(group, &next, people[1]).unwrap());
    }

    /// 5A re-check B N1: copies sealed for the internet, then left without support, give their
    /// window places back after `RECOVERY_CAP_MS`, but only while another row waits to be sealed.
    #[test]
    fn copies_left_without_internet_support_yield_their_places_only_under_pressure() {
        for pressure in [false, true] {
            let dir = Dir::new("internet-support-gone");
            let me = identity();
            let to = identity();
            let group = me.id();
            let mut boxes = GroupOutboxes::open(&dir.control(), group).unwrap();
            let people = peers(2);
            let mut held = vec![];
            for seed in 1..=8 {
                let message = queue(&mut boxes, &me, group, seed, &people[..1]);
                let work = Work {
                    group,
                    message,
                    recipient: people[0],
                    phase: Phase::Seal,
                };
                assert!(seal_and_begin(&mut boxes, &me, &to, work, 5000));
                // Written over the internet, never confirmed.
                boxes
                    .hold_for_internet(work, true, Reason::NoRoute, 5000)
                    .unwrap();
                held.push(work);
            }
            let next = pressure.then(|| queue(&mut boxes, &me, group, 9, &people[1..]));
            assert_eq!(boxes.window_used(group), WINDOW);
            // Support is gone: before the cap nothing is given back.
            for work in &held {
                boxes
                    .wait_without_support(
                        group,
                        &work.message,
                        work.recipient,
                        Reason::CapabilityUnknown,
                        5000 + RECOVERY_CAP_MS - 1,
                    )
                    .unwrap();
            }
            assert_eq!(boxes.window_used(group), WINDOW);
            for work in &held {
                boxes
                    .wait_without_support(
                        group,
                        &work.message,
                        work.recipient,
                        Reason::CapabilityUnknown,
                        5000 + RECOVERY_CAP_MS,
                    )
                    .unwrap();
            }
            match next {
                Some(next) => assert!(boxes.reserve_seal(group, &next, people[1]).unwrap()),
                None => assert_eq!(boxes.window_used(group), WINDOW),
            }
        }
    }

    #[test]
    fn a_copy_held_for_the_internet_still_yields_its_place_after_a_restart() {
        let dir = Dir::new("internet-hold-restart");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(2);
        let mut held = vec![];
        {
            let mut boxes = GroupOutboxes::open(&dir.control(), group).unwrap();
            for seed in 1..=8 {
                let message = queue(&mut boxes, &me, group, seed, &people[..1]);
                let work = Work {
                    group,
                    message,
                    recipient: people[0],
                    phase: Phase::Seal,
                };
                assert!(seal_and_begin(&mut boxes, &me, &to, work, 5000));
                boxes
                    .hold_for_internet(work, true, Reason::NoRoute, 5000)
                    .unwrap();
                held.push(work);
            }
        }
        // The process restarts: the hold clock was in memory only.
        let mut boxes = GroupOutboxes::open(&dir.control(), group).unwrap();
        let next = queue(&mut boxes, &me, group, 9, &people[1..]);
        assert_eq!(boxes.window_used(group), WINDOW);
        let later = 900_000;
        for at in [later, later + RECOVERY_CAP_MS] {
            for work in &held {
                boxes
                    .wait_without_support(
                        group,
                        &work.message,
                        work.recipient,
                        Reason::CapabilityUnknown,
                        at,
                    )
                    .unwrap();
            }
            if at == later {
                // The clock starts again at the first pass after the restart.
                assert_eq!(boxes.window_used(group), WINDOW);
            }
        }
        assert!(boxes.reserve_seal(group, &next, people[1]).unwrap());
    }

    #[test]
    fn copies_that_never_waited_for_the_internet_keep_their_places() {
        let dir = Dir::new("never-internet");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), group).unwrap();
        let people = peers(2);
        let mut held = vec![];
        for seed in 1..=8 {
            let message = queue(&mut boxes, &me, group, seed, &people[..1]);
            let work = Work {
                group,
                message,
                recipient: people[0],
                phase: Phase::Seal,
            };
            // Sealed and waiting for a local route; the internet lane never held it.
            assert!(boxes.reserve_seal(group, &message, work.recipient).unwrap());
            assert!(
                boxes
                    .sealed(
                        group,
                        &message,
                        work.recipient,
                        big_envelope(&me, &to),
                        None,
                        Via::Contact,
                    )
                    .unwrap()
            );
            held.push(work);
        }
        let _next = queue(&mut boxes, &me, group, 9, &people[1..]);
        assert_eq!(boxes.window_used(group), WINDOW);
        // Under pressure and long past the cap, a copy without support still keeps its packet.
        for at in [5000, 5000 + RECOVERY_CAP_MS * 4] {
            for work in &held {
                boxes
                    .wait_without_support(
                        group,
                        &work.message,
                        work.recipient,
                        Reason::CapabilityUnknown,
                        at,
                    )
                    .unwrap();
            }
        }
        assert_eq!(boxes.window_used(group), WINDOW);
    }

    #[test]
    fn unreachable_peers_give_up_their_places_so_a_reachable_peer_is_sealed() {
        let dir = Dir::new("starve");
        let me = identity();
        let to = identity();
        let group = me.id();
        // Eight unreachable peers come first in the round robin, the reachable one last.
        let people = peers(9);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        let mut sealed = Vec::new();
        for _ in 0..8 {
            let work = boxes.next_work(5_000).unwrap();
            assert!(seal_and_begin(&mut boxes, &me, &to, work, 5_000));
            // The write is proven not to have started (connection refused).
            boxes
                .unwritten(
                    group,
                    &message,
                    work.recipient,
                    false,
                    Reason::ConnectFailed,
                    5_000,
                )
                .unwrap();
            sealed.push(work.recipient);
        }
        let last = *people.iter().find(|peer| !sealed.contains(peer)).unwrap();
        // Every unreachable row gave up its packet and its place.
        assert_eq!(boxes.get(group).unwrap().window_used(), 0);
        let queued: Vec<Delivery> = people
            .iter()
            .map(|peer| row_of(&boxes, group, &message, *peer))
            .collect();
        assert_eq!(queued.iter().filter(|row| row.packet.is_none()).count(), 9);
        let gave_up: Vec<_> = queued.iter().filter(|row| row.reseals == 1).collect();
        assert_eq!(gave_up.len(), 8);
        for row in gave_up {
            assert_eq!(row.state, State::Queued);
            assert!(!row.written || row.attempts > 0);
            assert!(
                row.next_attempt_ms >= 5_000 + 5_000,
                "paused before a reseal"
            );
        }
        // The ninth peer is still due, and its seal is offered at once.
        let work = boxes.next_work(5_000).unwrap();
        assert_eq!(work.phase, Phase::Seal);
        assert_eq!(work.recipient, last);
    }

    #[test]
    fn a_released_row_reseals_only_when_it_gets_a_place_and_never_past_eight_packets() {
        let dir = Dir::new("reseal-window");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(9);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        // Eight rows hold packets as unconfirmed copies.
        let mut held = Vec::new();
        for _ in 0..8 {
            let work = boxes.next_work(5_000).unwrap();
            assert!(seal_and_begin(&mut boxes, &me, &to, work, 5_000));
            boxes
                .failed_write(group, &message, work.recipient, 5_000)
                .unwrap();
            held.push(work.recipient);
        }
        let ninth = *people.iter().find(|peer| !held.contains(peer)).unwrap();
        assert_eq!(boxes.get(group).unwrap().window_used(), WINDOW);
        // The ninth is blocked, and no reservation is granted.
        assert!(!boxes.reserve_seal(group, &message, ninth).unwrap());
        // Release the first row after its round.
        let released = held[0];
        boxes.release(group, &message, released, 6_000).unwrap();
        // A release needs an unconfirmed row with a packet: it has one.
        let row = row_of(&boxes, group, &message, released);
        assert!(row.packet.is_none());
        assert_eq!(row.state, State::Unconfirmed);
        assert_eq!(row.reseals, 1);
        // The freed place goes to the ninth peer (the released row is paused), then the window is
        // full again: the released row cannot reseal until another place frees.
        assert!(boxes.reserve_seal(group, &message, ninth).unwrap());
        assert!(!boxes.reserve_seal(group, &message, released).unwrap());
        boxes.release_reservation(group, &message, ninth);
        // Far in the future the released row is due but still only when a place is free.
        let later = 6_000 + 60_000;
        let mut offered = Vec::new();
        for _ in 0..40 {
            if let Some(work) = boxes.next_work(later) {
                offered.push(work);
            }
        }
        assert!(
            offered
                .iter()
                .filter(|work| work.phase == Phase::Seal)
                .all(|work| work.recipient == ninth || work.recipient == released)
        );
        // Take the place for the released row: it seals again with the same delivery ID.
        let work = Work {
            group,
            message,
            recipient: released,
            phase: Phase::Seal,
        };
        assert!(seal_and_begin(&mut boxes, &me, &to, work, later));
        assert_eq!(
            row_of(&boxes, group, &message, released).delivery_id,
            delivery_id(&message, released)
        );
        assert_eq!(boxes.get(group).unwrap().window_used(), WINDOW);
        assert!(!boxes.reserve_seal(group, &message, ninth).unwrap());
    }

    #[test]
    fn more_than_eight_unconfirmed_rows_never_hold_more_than_eight_packets_and_the_file_stays_small()
     {
        let dir = Dir::new("bound");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        // A full group file: 16 records with a big signed wire each, and enough rows to need
        // far more than eight packets.
        let people = peers(2);
        for seed in 1..=16 {
            boxes
                .enqueue(
                    &me,
                    group,
                    [seed; 32],
                    u64::from(seed),
                    Kind::Message,
                    &vec![seed; 6 * 1024],
                    &people,
                    Vec::new(),
                    8,
                    MAX_LIFETIME_MS,
                    1_000,
                )
                .unwrap();
        }
        let mut now = 5_000;
        let mut most = 0;
        let mut resealed = 0;
        for _ in 0..40 {
            now += 3 * 3_600_000;
            boxes.tick(now).unwrap();
            while let Some(work) = boxes.next_work(now) {
                match work.phase {
                    Phase::Seal => {
                        if seal_and_begin(&mut boxes, &me, &to, work, now) {
                            boxes
                                .failed_write(group, &work.message, work.recipient, now)
                                .unwrap();
                            if row_of(&boxes, group, &work.message, work.recipient).reseals > 0 {
                                resealed += 1;
                            }
                        }
                    }
                    Phase::Recover => {
                        let row = row_of(&boxes, group, &work.message, work.recipient);
                        if row.receipt_queries == 0 {
                            boxes
                                .query_attempt(group, &work.message, work.recipient, now)
                                .unwrap();
                        } else if row.redeliveries < REDELIVERIES_BEFORE_RELEASE {
                            boxes
                                .redelivery_attempt(group, &work.message, work.recipient, now)
                                .unwrap();
                        } else {
                            boxes
                                .release(group, &work.message, work.recipient, now)
                                .unwrap();
                        }
                    }
                    Phase::Write => unreachable!("a sealed copy is written at once"),
                }
                let held = boxes.get(group).unwrap().window_used();
                most = most.max(held);
                assert!(held <= WINDOW, "{held} packets held");
                let bytes = std::fs::metadata(boxes.path(group)).unwrap().len() as usize;
                assert!(bytes < MAX_FILE_BYTES, "{bytes} bytes");
            }
            // The next due time never asks for an immediate spin while nothing can be done.
            if let Some(at) = boxes.next_due(now) {
                assert!(
                    at > now,
                    "a row is due at once but next_work offered nothing"
                );
            }
        }
        assert_eq!(most, WINDOW);
        assert!(resealed > 0, "released rows resealed when they got a place");
        // No row ever sealed more than its cap.
        for record in boxes.get(group).unwrap().records() {
            for row in &record.deliveries {
                assert!(row.reseals <= MAX_RESEALS + 1);
            }
        }
    }

    #[test]
    fn next_due_is_not_now_for_rows_that_wait_for_a_place() {
        let dir = Dir::new("due");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(9);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        // Before anything is sealed the first row is due at once.
        assert_eq!(boxes.next_due(5_000), Some(5_000));
        let mut held = Vec::new();
        for _ in 0..8 {
            let work = boxes.next_work(5_000).unwrap();
            assert!(seal_and_begin(&mut boxes, &me, &to, work, 5_000));
            held.push(work.recipient);
        }
        // Eight in flight, the ninth blocked: the only deadlines are the receipt wait and the
        // lifetime, never "now".
        assert!(boxes.next_work(5_001).is_none());
        assert_eq!(boxes.next_due(5_001), Some(5_000 + RECEIPT_WAIT_MS));
        // A receipt frees a place: the blocked row is due at once.
        let id = delivery_id(&message, held[0]);
        assert!(boxes.confirm(group, held[0], id, Via::Contact).unwrap());
        assert_eq!(boxes.next_due(6_000), Some(6_000));
        // A cancelled record has nothing due at all.
        boxes.cancel(group, &message).unwrap();
        for peer in &held {
            let id = delivery_id(&message, *peer);
            let _ = boxes.confirm(group, *peer, id, Via::Contact);
        }
        assert_eq!(boxes.next_due(7_000), None);
    }

    #[test]
    fn a_seal_that_fails_after_the_step_is_spent_counts_against_the_reseal_cap() {
        let dir = Dir::new("seal-failed");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        let mut now = 5_000;
        let mut steps = 0;
        for _ in 0..40 {
            now += 13 * 3_600_000;
            boxes
                .tick(now.min(1_000 + DEFAULT_LIFETIME_MS - 1))
                .unwrap();
            let Some(work) = boxes.next_work(now) else {
                continue;
            };
            assert_eq!(work.phase, Phase::Seal);
            assert!(boxes.reserve_seal(group, &message, to.id()).unwrap());
            // The ratchet step is spent here; the save then fails.
            steps += 1;
            boxes.release_reservation(group, &message, to.id());
            boxes.seal_failed(group, &message, to.id(), now).unwrap();
        }
        assert_eq!(steps, 1 + MAX_RESEALS as usize, "12 steps per row, no more");
        let row = row_of(&boxes, group, &message, to.id());
        assert!(row.exhausted());
        assert!(boxes.next_work(u64::MAX / 2).is_none());
    }

    #[test]
    fn a_seal_failure_is_remembered_even_when_the_file_cannot_be_saved() {
        let dir = Dir::new("seal-failed-disk");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        crate::storage::fail_after_rename::arm(&boxes.path(group));
        let result = boxes.seal_failed(group, &message, to.id(), 5_000);
        crate::storage::fail_after_rename::disarm(&boxes.path(group));
        assert!(result.is_err(), "the save error is reported");
        let row = row_of(&boxes, group, &message, to.id());
        assert_eq!(row.reseals, 1);
        assert!(row.next_attempt_ms >= 10_000, "paused, not due at once");
        assert!(boxes.next_work(5_001).is_none());
    }

    #[test]
    fn an_exhausted_row_is_not_chased_and_costs_no_more_ratchet_steps() {
        let dir = Dir::new("exhausted");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        let mut now = 5_000;
        let mut seals = 0;
        for _ in 0..40 {
            now += 13 * 3_600_000;
            boxes
                .tick(now.min(1_000 + DEFAULT_LIFETIME_MS - 1))
                .unwrap();
            let Some(work) = boxes.next_work(now) else {
                continue;
            };
            assert_eq!(work.phase, Phase::Seal);
            if seal_and_begin(&mut boxes, &me, &to, work, now) {
                seals += 1;
                boxes
                    .unwritten(group, &message, to.id(), false, Reason::ConnectFailed, now)
                    .unwrap();
            }
        }
        // One first seal and MAX_RESEALS reseals, then nothing more.
        assert_eq!(seals, 1 + MAX_RESEALS as usize);
        let row = row_of(&boxes, group, &message, to.id());
        assert!(row.exhausted());
        assert_eq!(row.state, State::Queued, "never written: still cancellable");
        assert!(boxes.next_work(u64::MAX / 2).is_none());
        assert_eq!(boxes.cancel(group, &message).unwrap(), 1);
    }

    #[test]
    fn a_resealed_copy_that_fails_unwritten_goes_back_to_unconfirmed_not_queued() {
        let dir = Dir::new("written-before");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        let work = boxes.next_work(5_000).unwrap();
        assert!(seal_and_begin(&mut boxes, &me, &to, work, 5_000));
        boxes.failed_write(group, &message, to.id(), 5_000).unwrap();
        boxes.release(group, &message, to.id(), 6_000).unwrap();
        let later = 6_000 + 60_000;
        let work = boxes.next_work(later).unwrap();
        assert_eq!(work.phase, Phase::Seal);
        assert!(seal_and_begin(&mut boxes, &me, &to, work, later));
        boxes
            .unwritten(group, &message, to.id(), true, Reason::ConnectFailed, later)
            .unwrap();
        let row = row_of(&boxes, group, &message, to.id());
        assert_eq!(row.state, State::Unconfirmed);
        assert!(row.written && row.packet.is_none());
        // It can be forgotten (unconfirmed), not left in a state nothing can end.
        boxes.forget(group, &message).unwrap();
    }

    #[test]
    fn queueing_a_message_again_with_other_hops_or_lifetime_is_refused_not_ignored() {
        let dir = Dir::new("again");
        let me = identity();
        let group = me.id();
        let people = peers(2);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        let again = |boxes: &mut GroupOutboxes, hops: u8, lifetime: u64| {
            boxes.enqueue(
                &me,
                group,
                message,
                1,
                Kind::Message,
                &[1, 1, 2, 3],
                &people,
                Vec::new(),
                hops,
                lifetime,
                9_000,
            )
        };
        // The very same call again changes nothing.
        assert!(again(&mut boxes, 8, DEFAULT_LIFETIME_MS).is_ok());
        assert_eq!(boxes.get(group).unwrap().records().len(), 1);
        // A different hop budget or lifetime is an error, and the record keeps its own.
        assert!(again(&mut boxes, 3, DEFAULT_LIFETIME_MS).is_err());
        assert!(again(&mut boxes, 8, 5_000).is_err());
        let record = boxes.get(group).unwrap().record(&message).unwrap();
        assert_eq!(
            (record.hops, record.expires_at_ms),
            (8, 1_000 + DEFAULT_LIFETIME_MS)
        );
    }

    #[test]
    fn work_goes_round_robin_so_one_peer_cannot_starve_the_others() {
        let dir = Dir::new("robin");
        let me = identity();
        let group = me.id();
        let people = peers(3);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        queue(&mut boxes, &me, group, 1, &people);
        queue(&mut boxes, &me, group, 2, &people);
        let mut order = Vec::new();
        for _ in 0..6 {
            order.push(boxes.next_work(5_000).unwrap());
        }
        let distinct: std::collections::BTreeSet<_> = order
            .iter()
            .map(|work| (work.message, work.recipient))
            .collect();
        assert_eq!(distinct.len(), 6);
    }

    #[test]
    fn a_receipt_confirms_only_the_exact_peer_and_delivery_and_clears_the_packet() {
        let dir = Dir::new("confirm");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        let id = delivery_id(&message, to.id());
        // Not written yet: a receipt for a copy never sent confirms nothing.
        assert!(!boxes.confirm(group, to.id(), id, Via::Contact).unwrap());
        assert_eq!(
            boxes.begin_write(group, &message, to.id(), 2_000).unwrap(),
            Some(false)
        );
        let stranger = Identity::generate().unwrap().id();
        assert!(!boxes.confirm(group, stranger, id, Via::Contact).unwrap());
        assert!(
            !boxes
                .confirm(group, to.id(), Uuid::new_v4(), Via::Contact)
                .unwrap()
        );
        assert!(boxes.confirm(group, to.id(), id, Via::Contact).unwrap());
        let row = boxes
            .get(group)
            .unwrap()
            .record(&message)
            .unwrap()
            .row(to.id())
            .unwrap()
            .clone();
        assert_eq!(row.state, State::Delivered);
        assert!(row.packet.is_none());
        // The finished file keeps no packet.
        let again = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        assert!(
            again
                .get(group)
                .unwrap()
                .record(&message)
                .unwrap()
                .finished()
        );
    }

    /// D-56: a copy of a message keeps when and over what it first left and when its receipt
    /// came, with no new file version; the copies of a retraction keep neither.
    #[test]
    fn a_copy_of_a_message_keeps_when_it_left_and_when_it_was_confirmed() {
        let dir = Dir::new("journey");
        let (me, to) = (identity(), identity());
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        let retract = [9; 32];
        let kind = Kind::Retract;
        let lifetime = DEFAULT_LIFETIME_MS;
        let recipients = [to.id()];
        boxes
            .enqueue(
                &me,
                group,
                retract,
                9,
                kind,
                &[1],
                &recipients,
                Vec::new(),
                8,
                lifetime,
                1_000,
            )
            .unwrap();
        let first = Left::fixed(2_000);
        let before = crate::outbox::now_ms().unwrap();
        for record in [message, retract] {
            let packet = envelope(&me, &to);
            boxes
                .sealed(group, &record, to.id(), packet, None, Via::Contact)
                .unwrap();
            boxes.begin_write(group, &record, to.id(), 2_000).unwrap();
            boxes.note_left(group, &record, to.id(), first).unwrap();
            // Only the first way out counts.
            let later = Left::fixed(3_000);
            boxes.note_left(group, &record, to.id(), later).unwrap();
            let id = delivery_id(&record, to.id());
            assert!(boxes.confirm(group, to.id(), id, Via::Contact).unwrap());
        }
        let row = |boxes: &GroupOutboxes, record: &[u8; 32]| {
            let outbox = boxes.get(group).unwrap();
            outbox.record(record).unwrap().row(to.id()).unwrap().clone()
        };
        let again = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        for boxes in [&boxes, &again] {
            let copy = row(boxes, &message);
            assert_eq!(copy.left, Some(first));
            assert!(copy.confirmed_ms.is_some_and(|at| at >= before));
            let copy = row(boxes, &retract);
            assert_eq!(
                (copy.state, copy.left, copy.confirmed_ms),
                (State::Delivered, None, None)
            );
        }
        let file = std::fs::read_to_string(boxes.path(group)).unwrap();
        assert!(file.contains(&format!("\"version\":{}", storage::version::GROUP_OUTBOX)));
        assert!(file.contains("\"left\":{\"at_ms\":2000,\"over\":\"fixed\"}"));
        assert_eq!(file.matches("\"confirmed_ms\"").count(), 1);
    }

    #[test]
    fn in_flight_times_out_to_unconfirmed_then_recovers_and_releases_its_packet() {
        let dir = Dir::new("recover");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        boxes.begin_write(group, &message, to.id(), 2_000).unwrap();
        assert_eq!(boxes.tick(5_000).unwrap(), 0);
        assert_eq!(boxes.tick(12_001).unwrap(), 1);
        let row = |boxes: &GroupOutboxes| {
            boxes
                .get(group)
                .unwrap()
                .record(&message)
                .unwrap()
                .row(to.id())
                .unwrap()
                .clone()
        };
        assert_eq!(row(&boxes).state, State::Unconfirmed);
        let work = boxes.next_work(12_001).unwrap();
        assert_eq!(work.phase, Phase::Recover);
        boxes
            .query_attempt(group, &message, to.id(), 12_001)
            .unwrap();
        assert!(boxes.next_work(12_001).is_none(), "backoff");
        boxes
            .redelivery_attempt(group, &message, to.id(), 14_000)
            .unwrap();
        boxes
            .redelivery_attempt(group, &message, to.id(), 20_000)
            .unwrap();
        assert_eq!(row(&boxes).redeliveries, REDELIVERIES_BEFORE_RELEASE);
        boxes.release(group, &message, to.id(), 21_000).unwrap();
        let released = row(&boxes);
        assert!(released.packet.is_none());
        assert_eq!(released.state, State::Unconfirmed);
        assert_eq!(released.delivery_id, delivery_id(&message, to.id()));
        // Resealing puts it back as a queued write with the same delivery ID.
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        let resealed = row(&boxes);
        assert_eq!(resealed.state, State::Queued);
        assert_eq!(resealed.delivery_id, released.delivery_id);
    }

    #[test]
    fn expiry_ends_every_row_and_clears_packets() {
        let dir = Dir::new("expiry");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        assert_eq!(boxes.tick(1_000 + DEFAULT_LIFETIME_MS).unwrap(), 1);
        let row = boxes
            .get(group)
            .unwrap()
            .record(&message)
            .unwrap()
            .row(to.id())
            .unwrap()
            .clone();
        assert_eq!(row.state, State::Expired);
        assert!(row.packet.is_none());
    }

    #[test]
    fn removal_stops_all_future_writes_even_for_transmitted_copies() {
        let dir = Dir::new("removal");
        let me = identity();
        let to = identity();
        let other = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id(), other.id()]);
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        boxes.begin_write(group, &message, to.id(), 2_000).unwrap();
        assert_eq!(
            boxes
                .stop_recipient(group, to.id(), Reason::NotEligible)
                .unwrap(),
            1
        );
        let record = boxes.get(group).unwrap().record(&message).unwrap();
        let row = record.row(to.id()).unwrap();
        assert_eq!(row.state, State::CancelledRemoved);
        assert!(row.packet.is_none());
        assert_eq!(record.row(other.id()).unwrap().state, State::Queued);
        // A late receipt for the stopped row changes nothing.
        assert!(
            !boxes
                .confirm(group, to.id(), delivery_id(&message, to.id()), Via::Contact)
                .unwrap()
        );
    }

    #[test]
    fn cancel_touches_only_never_written_rows_and_forget_needs_no_queued_rows() {
        let dir = Dir::new("cancel");
        let me = identity();
        let to = identity();
        let other = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id(), other.id()]);
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(&me, &to),
                None,
                Via::Contact,
            )
            .unwrap();
        boxes.begin_write(group, &message, to.id(), 2_000).unwrap();
        assert_eq!(boxes.cancel(group, &message).unwrap(), 1);
        let record = boxes.get(group).unwrap().record(&message).unwrap();
        assert_eq!(record.row(to.id()).unwrap().state, State::InFlight);
        assert_eq!(record.row(other.id()).unwrap().state, State::Cancelled);
        // An in-flight row cannot be forgotten away; an unconfirmed one can.
        assert!(boxes.forget(group, &message).is_err());
        boxes.tick(20_000).unwrap();
        boxes.forget(group, &message).unwrap();
        assert!(boxes.get(group).unwrap().record(&message).is_none());
    }

    /// Mark the row of `to` in `message` delivered, the way the worker and a receipt do.
    fn deliver(
        boxes: &mut GroupOutboxes,
        me: &Identity,
        to: &Identity,
        group: NodeId,
        message: [u8; 32],
    ) {
        boxes
            .sealed(
                group,
                &message,
                to.id(),
                envelope(me, to),
                None,
                Via::Contact,
            )
            .unwrap();
        boxes.begin_write(group, &message, to.id(), 2_000).unwrap();
        assert!(
            boxes
                .confirm(group, to.id(), delivery_id(&message, to.id()), Via::Contact)
                .unwrap()
        );
    }

    #[test]
    fn making_room_removes_the_oldest_fully_delivered_records_and_only_those() {
        let dir = Dir::new("prune");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        for seed in 1..=16 {
            queue(&mut boxes, &me, group, seed, &[to.id()]);
        }
        // Record 1 and 3 are delivered; record 2 failed (cancelled); the rest are still queued.
        deliver(&mut boxes, &me, &to, group, [1; 32]);
        deliver(&mut boxes, &me, &to, group, [3; 32]);
        boxes.cancel(group, &[2; 32]).unwrap();
        assert!(boxes.room(group).is_err());
        let (pruned, outcome) = boxes.make_room(group, 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(group, [1; 32])], "the oldest delivered one");
        assert!(boxes.get(group).unwrap().record(&[1; 32]).is_none());
        assert!(boxes.get(group).unwrap().record(&[2; 32]).is_some());
        // Room is room: nothing more is removed while it lasts.
        let (more, outcome) = boxes.make_room(group, 1);
        outcome.unwrap();
        assert!(more.is_empty());
        queue(&mut boxes, &me, group, 17, &[to.id()]);
        // The next send removes record 3, never the cancelled record 2.
        let (pruned, outcome) = boxes.make_room(group, 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(group, [3; 32])]);
        queue(&mut boxes, &me, group, 18, &[to.id()]);
        // Nothing left that is fully delivered: refused, and the error names the escape hatch.
        let (pruned, outcome) = boxes.make_room(group, 1);
        assert!(pruned.is_empty());
        let error = outcome.unwrap_err().to_string();
        assert!(error.contains("pathweft group outbox-forget"), "{error}");
        assert_eq!(boxes.get(group).unwrap().records.len(), 16);
        // The watermark never moves back: a removed record is not re-queued by a repair.
        assert_eq!(boxes.get(group).unwrap().enqueued_through(), 18);
    }

    #[test]
    fn a_record_that_expired_or_has_an_unconfirmed_row_is_never_removed_for_room() {
        let dir = Dir::new("prune-keep");
        let me = identity();
        let (one, two) = (identity(), identity());
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        for seed in 1..=16 {
            queue(&mut boxes, &me, group, seed, &[one.id(), two.id()]);
        }
        // Record 1: one row delivered, the other written but unconfirmed. Record 2: one delivered,
        // one cancelled. Record 3: both delivered.
        deliver(&mut boxes, &me, &one, group, [1; 32]);
        boxes
            .sealed(
                group,
                &[1; 32],
                two.id(),
                envelope(&me, &two),
                None,
                Via::Contact,
            )
            .unwrap();
        boxes.begin_write(group, &[1; 32], two.id(), 2_000).unwrap();
        boxes.tick(20_000).unwrap();
        assert_eq!(
            row_of(&boxes, group, &[1; 32], two.id()).state,
            State::Unconfirmed
        );
        deliver(&mut boxes, &me, &one, group, [2; 32]);
        boxes.cancel(group, &[2; 32]).unwrap();
        deliver(&mut boxes, &me, &one, group, [3; 32]);
        deliver(&mut boxes, &me, &two, group, [3; 32]);
        let (pruned, outcome) = boxes.make_room(group, 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(group, [3; 32])]);
        // An expired record stays too.
        boxes.tick(DEFAULT_LIFETIME_MS + 10_000).unwrap();
        assert!(
            boxes
                .get(group)
                .unwrap()
                .record(&[4; 32])
                .unwrap()
                .finished()
        );
        queue(&mut boxes, &me, group, 17, &[one.id()]);
        let (pruned, outcome) = boxes.make_room(group, 1);
        assert!(pruned.is_empty());
        assert!(outcome.is_err());
    }

    #[test]
    fn a_record_with_no_recipients_counts_as_delivered() {
        let dir = Dir::new("prune-empty");
        let me = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        for seed in 1..=16 {
            queue(&mut boxes, &me, group, seed, &[]);
        }
        let (pruned, outcome) = boxes.make_room(group, 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(group, [1; 32])]);
    }

    #[test]
    fn the_node_wide_limit_removes_the_oldest_delivered_record_of_any_group_but_the_group_limit_only_its_own()
     {
        let dir = Dir::new("prune-node");
        let me = identity();
        let to = identity();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let groups = peers(5);
        // Four full groups of 16 = 64 records. Group 2 holds the only delivered record, which is
        // not its oldest; group 0 holds none.
        for (index, group) in groups.iter().take(4).enumerate() {
            for seed in 1..=16 {
                queue(&mut boxes, &me, *group, seed + 20 * index as u8, &[to.id()]);
            }
        }
        assert_eq!(boxes.total_records(), 64);
        deliver(&mut boxes, &me, &to, groups[2], [2 + 40; 32]);
        // A new group hits the node limit: the record in group 2 goes.
        let (pruned, outcome) = boxes.make_room(groups[4], 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(groups[2], [42; 32])]);
        assert_eq!(boxes.total_records(), 63);
        queue(&mut boxes, &me, groups[4], 1, &[to.id()]);
        assert_eq!(boxes.total_records(), 64);
        // Another delivered record in group 2, then group 0 (full by its own limit) asks: only its
        // own records may go, and it has none that are delivered.
        deliver(&mut boxes, &me, &to, groups[2], [3 + 40; 32]);
        let (pruned, outcome) = boxes.make_room(groups[0], 1);
        assert!(pruned.is_empty());
        let error = outcome.unwrap_err().to_string();
        assert!(error.contains("16 records"), "{error}");
        assert!(boxes.get(groups[2]).unwrap().record(&[43; 32]).is_some());
        // A fifth group has no room by the node limit alone, and group 2's record goes.
        let (pruned, outcome) = boxes.make_room(groups[4], 1);
        outcome.unwrap();
        assert_eq!(pruned, vec![(groups[2], [43; 32])]);
    }

    #[test]
    fn limits_are_16_per_group_and_64_per_node() {
        let dir = Dir::new("limits");
        let me = identity();
        let to = identity();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let group = me.id();
        for seed in 1..=16 {
            queue(&mut boxes, &me, group, seed, &[to.id()]);
        }
        assert!(boxes.room(group).is_err());
        let enqueue = |boxes: &mut GroupOutboxes, group: NodeId, seed: u8| {
            boxes.enqueue(
                &me,
                group,
                [seed; 32],
                u64::from(seed),
                Kind::Message,
                &[1, 1],
                &[to.id()],
                Vec::new(),
                8,
                DEFAULT_LIFETIME_MS,
                1_000,
            )
        };
        assert!(enqueue(&mut boxes, group, 99).is_err());
        let others: Vec<NodeId> = peers(3);
        for (index, other) in others.iter().enumerate() {
            for seed in 1..=16 {
                enqueue(&mut boxes, *other, seed + 20 * index as u8).unwrap();
            }
        }
        assert_eq!(boxes.total_records(), 64);
        let last = peers(1)[0];
        assert!(enqueue(&mut boxes, last, 1).is_err());
        // Nothing past the limits was written.
        assert!(boxes.get(last).is_none());
    }

    #[test]
    fn a_tampered_or_foreign_file_is_refused_and_left_alone() {
        let dir = Dir::new("foreign");
        let me = identity();
        let to = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &[to.id()]);
        let path = boxes.path(group);
        let text = std::fs::read_to_string(&path).unwrap();
        // The delivery id must match its message.
        let id = delivery_id(&message, to.id()).to_string();
        std::fs::write(&path, text.replace(&id, &Uuid::new_v4().to_string())).unwrap();
        assert!(GroupOutboxes::open(&dir.control(), me.id()).is_err());
        assert!(path.exists());
    }

    #[test]
    fn the_wire_is_sealed_at_rest_and_bound_to_its_message() {
        let dir = Dir::new("sealed");
        let me = identity();
        let group = me.id();
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = [3; 32];
        boxes
            .enqueue(
                &me,
                group,
                message,
                1,
                Kind::Message,
                b"\x01\x01plaintext marker text",
                &peers(1),
                Vec::new(),
                8,
                DEFAULT_LIFETIME_MS,
                1_000,
            )
            .unwrap();
        let text = std::fs::read_to_string(boxes.path(group)).unwrap();
        assert!(!text.contains("plaintext marker"));
        let record = boxes.get(group).unwrap().record(&message).unwrap();
        assert!(record.wire(&identity(), group).is_err());
        assert!(
            record
                .wire(&me, Identity::generate().unwrap().id())
                .is_err()
        );
    }

    /// Seal, begin and finish a write of one row on `path`, as the worker does for a delivered
    /// packet, leaving it unconfirmed.
    fn written_on(
        boxes: &mut GroupOutboxes,
        me: &Identity,
        to: &Identity,
        group: NodeId,
        message: &[u8; 32],
        recipient: NodeId,
        path: Via,
    ) {
        assert!(boxes.reserve_seal(group, message, recipient).unwrap());
        boxes
            .sealed(group, message, recipient, envelope(me, to), None, path)
            .unwrap();
        boxes.begin_write(group, message, recipient, 5_000).unwrap();
    }

    #[test]
    fn a_receipt_confirms_only_on_the_path_the_copy_was_sealed_on() {
        let dir = Dir::new("path-exact");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(1);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        written_on(
            &mut boxes,
            &me,
            &to,
            group,
            &message,
            people[0],
            Via::Scoped,
        );
        let delivery = delivery_id(&message, people[0]);
        // The other path's receipt confirms nothing.
        assert!(
            !boxes
                .confirm(group, people[0], delivery, Via::Contact)
                .unwrap()
        );
        assert_ne!(
            row_of(&boxes, group, &message, people[0]).state,
            State::Delivered
        );
        assert!(
            boxes
                .confirm(group, people[0], delivery, Via::Scoped)
                .unwrap()
        );
        assert_eq!(
            row_of(&boxes, group, &message, people[0]).state,
            State::Delivered
        );
    }

    #[test]
    fn reseal_now_keeps_the_delivery_id_and_gives_up_the_packet_and_the_place() {
        let dir = Dir::new("reseal-now");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(2);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        written_on(
            &mut boxes,
            &me,
            &to,
            group,
            &message,
            people[0],
            Via::Scoped,
        );
        let before = row_of(&boxes, group, &message, people[0]);
        assert!(before.packet.is_some());
        assert_eq!(boxes.get(group).unwrap().window_used(), 1);
        assert!(boxes.reseal_now(group, &message, people[0]).unwrap());
        let after = row_of(&boxes, group, &message, people[0]);
        assert_eq!(after.delivery_id, before.delivery_id);
        assert!(after.packet.is_none());
        assert_eq!(after.reseals, before.reseals + 1);
        assert_eq!(after.state, State::Unconfirmed);
        assert_eq!(after.next_attempt_ms, 0);
        assert_eq!(boxes.get(group).unwrap().window_used(), 0);
        // A row with no packet, and a row that ended, are left alone.
        assert!(!boxes.reseal_now(group, &message, people[0]).unwrap());
        assert!(!boxes.reseal_now(group, &message, people[1]).unwrap());
        // It survives a restart as written.
        let again = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let row = again
            .get(group)
            .unwrap()
            .record(&message)
            .unwrap()
            .row(people[0])
            .unwrap();
        assert_eq!(row.reseals, 1);
        assert!(row.packet.is_none());
    }

    #[test]
    fn give_back_paces_the_replacement_seal_and_a_poke_does_not_cut_the_pause() {
        let dir = Dir::new("give-back-pace");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(1);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        written_on(
            &mut boxes,
            &me,
            &to,
            group,
            &message,
            people[0],
            Via::Scoped,
        );
        // The receipt wait ends: the written row is unconfirmed (not being written any more).
        let now = crate::outbox::now_ms().unwrap();
        boxes.tick(5_000 + RECEIPT_WAIT_MS + 1).unwrap();
        // The place is free at once; the replacement waits for the first pause of the schedule.
        assert_eq!(
            boxes.give_back(group, people[0], Via::Scoped, now).unwrap(),
            1
        );
        let row = row_of(&boxes, group, &message, people[0]);
        assert!(row.packet.is_none());
        assert_eq!(boxes.get(group).unwrap().window_used(), 0);
        assert_eq!(row.reseals, 1);
        assert_eq!(row.next_attempt_ms, now + RESEAL_PAUSES_MS[0]);
        // A wake-up (a route, a proof) does not cut the pause short.
        assert_eq!(boxes.poke(group, people[0]).unwrap(), 0);
        assert_eq!(
            row_of(&boxes, group, &message, people[0]).next_attempt_ms,
            now + RESEAL_PAUSES_MS[0]
        );
    }

    #[test]
    fn a_found_route_shortens_the_pause_to_a_quarter_and_never_skips_it() {
        let dir = Dir::new("route-found-pace");
        let me = identity();
        let group = me.id();
        let people = peers(1);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        let now = crate::outbox::now_ms().unwrap();
        let set = |boxes: &mut GroupOutboxes, reseals: u32, last: u64, reason: Reason| {
            boxes
                .mutate(group, |outbox| {
                    let row = outbox.records[0].row_mut(people[0]).unwrap();
                    row.reseals = reseals;
                    row.last_attempt_ms = Some(last);
                    row.next_attempt_ms = last + RESEAL_PAUSES_MS[reseals as usize - 1];
                    row.reason = Some(reason);
                    Ok(())
                })
                .unwrap();
        };
        let next =
            |boxes: &GroupOutboxes| row_of(boxes, group, &message, people[0]).next_attempt_ms;
        // Just failed in the 120 s pause: 30 s are left, however often the route comes back.
        set(&mut boxes, 4, now, Reason::NoRoute);
        assert_eq!(boxes.poke_route(group, people[0]).unwrap(), 1);
        assert_eq!(next(&boxes), now + 30_000);
        assert_eq!(boxes.poke_route(group, people[0]).unwrap(), 0);
        assert_eq!(next(&boxes), now + 30_000);
        // More than a quarter of the pause is over: now.
        set(&mut boxes, 4, now - 31_000, Reason::ConnectFailed);
        assert_eq!(boxes.poke_route(group, people[0]).unwrap(), 1);
        assert_eq!(next(&boxes), 0);
        // A copy that waits for something else than a path keeps its pause.
        set(&mut boxes, 4, now - 31_000, Reason::ReceiptTimeout);
        assert_eq!(boxes.poke_route(group, people[0]).unwrap(), 0);
        // All reseals used: nothing starts it again.
        set(&mut boxes, MAX_RESEALS, now, Reason::NoRoute);
        boxes
            .mutate(group, |outbox| {
                outbox.records[0].row_mut(people[0]).unwrap().reseals = MAX_RESEALS + 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(boxes.poke_route(group, people[0]).unwrap(), 0);
    }

    #[test]
    fn a_written_copy_in_its_receipt_wait_is_given_back_but_a_running_write_is_not() {
        let dir = Dir::new("give-back-in-flight");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(1);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        written_on(
            &mut boxes,
            &me,
            &to,
            group,
            &message,
            people[0],
            Via::Scoped,
        );
        let before = row_of(&boxes, group, &message, people[0]);
        assert_eq!(before.state, State::InFlight);
        let now = crate::outbox::now_ms().unwrap();
        // The write is still running: nothing is taken from under it.
        assert_eq!(
            boxes.give_back(group, people[0], Via::Scoped, now).unwrap(),
            0
        );
        assert!(row_of(&boxes, group, &message, people[0]).packet.is_some());
        // The write went through; the row waits out the receipt wait, still in flight. Its proof
        // goes now: the copy and its place go back, as unconfirmed, with the same delivery ID.
        boxes.write_done(group, &message, people[0]);
        assert_eq!(
            row_of(&boxes, group, &message, people[0]).state,
            State::InFlight
        );
        assert_eq!(
            boxes.give_back(group, people[0], Via::Scoped, now).unwrap(),
            1
        );
        let row = row_of(&boxes, group, &message, people[0]);
        assert_eq!(row.state, State::Unconfirmed);
        assert!(row.written, "it was written");
        assert!(row.packet.is_none());
        assert_eq!(row.delivery_id, before.delivery_id);
        assert_eq!(row.reseals, 1);
        assert_eq!(boxes.get(group).unwrap().window_used(), 0);
        // The file is the old format: the flag is not saved, and a reopened row is not "writing".
        let reopened = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        assert_eq!(
            row_of(&reopened, group, &message, people[0]).state,
            State::Unconfirmed
        );
    }

    #[test]
    fn eight_written_copies_in_their_receipt_wait_give_the_window_to_another_member() {
        let dir = Dir::new("give-back-window");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(9);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        for member in &people[..8] {
            written_on(&mut boxes, &me, &to, group, &message, *member, Via::Scoped);
            boxes.write_done(group, &message, *member);
        }
        // Eight written copies, all still in their receipt wait, hold the window.
        assert_eq!(boxes.get(group).unwrap().window_used(), 8);
        assert!(!boxes.reserve_seal(group, &message, people[8]).unwrap());
        let now = crate::outbox::now_ms().unwrap();
        for member in &people[..8] {
            assert_eq!(
                boxes.give_back(group, *member, Via::Scoped, now).unwrap(),
                1
            );
        }
        // Their places are free at once; the ninth member (a reachable contact) can be sealed.
        assert_eq!(boxes.get(group).unwrap().window_used(), 0);
        assert!(boxes.reserve_seal(group, &message, people[8]).unwrap());
        for member in &people[..8] {
            assert_eq!(
                row_of(&boxes, group, &message, *member).state,
                State::Unconfirmed
            );
        }
    }

    #[test]
    fn an_ordinary_backoff_never_shortens_the_pause_of_a_given_back_row() {
        let dir = Dir::new("backoff-keeps-pause");
        let me = identity();
        let to = identity();
        let group = me.id();
        let people = peers(1);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        written_on(
            &mut boxes,
            &me,
            &to,
            group,
            &message,
            people[0],
            Via::Scoped,
        );
        boxes.tick(5_000 + RECEIPT_WAIT_MS + 1).unwrap();
        let now = crate::outbox::now_ms().unwrap();
        assert_eq!(
            boxes.give_back(group, people[0], Via::Scoped, now).unwrap(),
            1
        );
        let pause = now + RESEAL_PAUSES_MS[0];
        // The same worker pass goes on to say why the row waits: its ordinary backoff is shorter
        // than the pause and must not replace it.
        assert!(RECOVERY_STEP_MS < RESEAL_PAUSES_MS[0]);
        boxes
            .wait(group, &message, people[0], Reason::NoProof, now)
            .unwrap();
        let row = row_of(&boxes, group, &message, people[0]);
        assert_eq!(row.next_attempt_ms, pause);
        assert_eq!(row.reason, Some(Reason::NoProof));
        // A row that was not given back still backs off as before.
        let other = queue(&mut boxes, &me, group, 2, &people);
        boxes
            .wait(group, &other, people[0], Reason::NoRoute, now)
            .unwrap();
        assert_eq!(
            row_of(&boxes, group, &other, people[0]).next_attempt_ms,
            now + RECOVERY_STEP_MS
        );
    }

    #[test]
    fn poke_clears_only_the_backoff_of_a_waiting_unsealed_row_of_that_member() {
        let dir = Dir::new("poke");
        let me = identity();
        let group = me.id();
        let people = peers(2);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = queue(&mut boxes, &me, group, 1, &people);
        boxes
            .wait(group, &message, people[0], Reason::NoRoute, 5_000)
            .unwrap();
        boxes
            .wait(group, &message, people[1], Reason::NoRoute, 5_000)
            .unwrap();
        assert!(row_of(&boxes, group, &message, people[0]).next_attempt_ms > 0);
        assert_eq!(boxes.poke(group, people[0]).unwrap(), 1);
        assert_eq!(
            row_of(&boxes, group, &message, people[0]).next_attempt_ms,
            0
        );
        assert!(row_of(&boxes, group, &message, people[1]).next_attempt_ms > 0);
        // Nothing waiting: nothing changes and nothing is saved.
        assert_eq!(boxes.poke(group, people[0]).unwrap(), 0);
        // The attempt count is not spent by a poke.
        assert_eq!(row_of(&boxes, group, &message, people[0]).attempts, 1);
    }

    #[test]
    fn a_file_from_before_step_3b_still_reads_and_a_contact_row_writes_no_path() {
        let dir = Dir::new("old-file");
        let me = identity();
        let group = me.id();
        let people = peers(2);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let message = [5; 32];
        boxes
            .enqueue(
                &me,
                group,
                message,
                1,
                Kind::Message,
                &[1, 1, 2, 3],
                &people[..1],
                vec![Skipped {
                    recipient: people[1],
                    reason: Skip::NeedsScopedSession,
                }],
                8,
                DEFAULT_LIFETIME_MS,
                1_000,
            )
            .unwrap();
        // The row of a contact is exactly what step 3a wrote: no `path` key at all.
        let row = row_of(&boxes, group, &message, people[0]);
        let json = serde_json::to_value(&row).unwrap();
        assert!(json.get("path").is_none(), "{json}");
        let mut with_path = row.clone();
        with_path.path = Via::Scoped;
        assert_eq!(serde_json::to_value(&with_path).unwrap()["path"], "scoped");
        // A 3a row (no `path`) reads as the contact path; the 3a skip reason still reads.
        let read: Delivery = serde_json::from_value(json).unwrap();
        assert_eq!(read.path, Via::Contact);
        let skip: Skip = serde_json::from_str("\"needs_scoped_session\"").unwrap();
        assert_eq!(skip, Skip::NeedsScopedSession);
        assert!(skip.text().contains("group-only delivery existed"));
        // The whole file reads again after a restart, version unchanged.
        let again = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        let record = again.get(group).unwrap().record(&message).unwrap();
        assert_eq!(record.skipped.len(), 1);
        assert_eq!(record.skipped[0].reason, Skip::NeedsScopedSession);
    }

    #[test]
    fn live_recipients_lists_each_member_with_a_live_row_once() {
        let dir = Dir::new("live");
        let me = identity();
        let group = me.id();
        let people = peers(2);
        let mut boxes = GroupOutboxes::open(&dir.control(), me.id()).unwrap();
        queue(&mut boxes, &me, group, 1, &people);
        queue(&mut boxes, &me, group, 2, &people[..1]);
        let live = boxes.live_recipients();
        assert_eq!(live.len(), 2);
        assert!(live.iter().all(|(g, _)| *g == group));
        boxes.stop_group(group, Reason::NotEligible).unwrap();
        assert!(boxes.live_recipients().is_empty());
    }
}
