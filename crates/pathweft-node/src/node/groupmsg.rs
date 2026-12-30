//! Group messages and retracts (E-7 steps 3–4, docs/group-messages-spec.md).
//!
//! Sending: the owner's message is signed and saved by the message store (step 2), then one
//! record with a snapshot of the eligible members goes into the group outbox. A worker seals a
//! copy per pinned contact over its personal session (or plain), writes it over the ordinary
//! endpoint path, and recovers a missing receipt with a receipt query, a redelivery, and a fresh
//! seal under the same delivery ID.
//!
//! Receiving: a live copy is accepted only from its own author, a current member,
//! after the per-sender frame limit and before any membership resolution. Verified content or a
//! text-free stub is committed first; only then is the ratchet committed and a receipt sent.
//! The held message is the delivery evidence: a receipt query is answered from the store, so no
//! receipt file exists (the delivery ID is derived from the message ID and the recipient).
//!
//! Blocking (D-42, GM-Q2): a blocked pinned contact still gets the blocker's copies, and a valid
//! copy from one gets a transport receipt with only a text-free stub stored. The exception is
//! typed: copies, receipts, receipt queries, capabilities and empty catch-up replies for a
//! currently shared group. Ordinary text, membership work, personal receipts and session acks
//! stay blocked. Live sealing takes the session guard before the group transaction, then the
//! outbox lock. Final write admission takes the group transaction after dialing.
use super::*;
use crate::groups::message_outbox::{
    self as gob, GroupOutboxes, Kind as OutKind, Phase, Reason, Skipped, Work,
};
use crate::groups::messages::{
    Deferral, Entry, EntryKind, Intake, Many, Refusal, Saved, Sent, StoredKind,
};
use crate::outbox::Left;
use pathweft_core::group::{Item, MessageId};
use pathweft_core::{GroupMessageCapability, GroupMessageCopy, GroupMessageReceipt};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

mod catchup;
mod scoped_path;
#[cfg(test)]
pub(crate) use catchup::Lane;
pub(super) use catchup::{CatchupLane, DeferredCatchupReply};
use gob::Via;
use scoped_path::Eligible;
pub(super) use scoped_path::ScopedGroupInnerOutcome;

/// The group a catch-up frame belongs to, or None for the live group-message kinds.
pub(super) fn catchup_payload_group(payload: &Payload) -> Option<NodeId> {
    match payload {
        Payload::GroupMsgHave(have) => Some(have.group_id()),
        Payload::GroupMsgWant(want) => Some(want.group_id),
        Payload::GroupMsgSync(sync) => Some(sync.group_id),
        _ => None,
    }
}

/// D-52: a catch-up frame is direct only when it arrived over a Protected Link whose
/// authenticated peer key for this group is the envelope's source key.
pub(super) fn catchup_lane(
    link: Option<&crate::protected::LinkContext>,
    key: &PublicKey,
    group: NodeId,
) -> CatchupLane {
    if link.is_some_and(|link| link.authenticated_peer(group) == Some(*key)) {
        CatchupLane::Direct
    } else {
        CatchupLane::NonDirect
    }
}

/// Frames of the message family accepted per sender and group per hour (§4, OQ-8).
const FRAMES_PER_HOUR: usize = 128;
/// Malformed frames in an hour after which a sender is ignored for an hour (§4).
const MALFORMED_PER_HOUR: usize = 20;
const HOUR: Duration = Duration::from_secs(60 * 60);
/// How long an unanswered capability probe is remembered.
const PROBE_LIFETIME: Duration = Duration::from_secs(60);
/// At most one answer to a capability probe per peer in this time (spec: once every ten seconds).
const PROBE_ANSWER_INTERVAL: Duration = Duration::from_secs(10);
/// The least time between probes to one peer. It is longer than the answer interval on purpose: a
/// probe sent exactly one answer interval after the last would land just inside the receiver's
/// window and be ignored, and the sender would wait a whole round for nothing.
const PROBE_INTERVAL: Duration = Duration::from_secs(12);
/// Work items one pass of the worker handles before it yields to its sleep.
const PASS_LIMIT: usize = 64;
/// The folder of message stores is scanned for groups to reconcile this often at most. A send
/// made in this process queues its own record; the scan is the restart repair.
const SCAN_INTERVAL: Duration = Duration::from_secs(10);
/// Records in one page of the owner's outbox listing.
const OUTBOX_PAGE: usize = 4;
/// Entries in one page of the owner's listing or of an Android app's history.
pub(super) const MESSAGE_PAGE: usize = 32;
/// The most rows the owner's own search may take of a group in one read (0.3.23).
pub(super) const TEXTS_PAGE: usize = 512;
/// Four 512-byte texts (up to six JSON bytes per byte) with 24 delivery states
/// each fit the 32 KiB desktop app socket. Android apps use the host bridge.
pub(super) const APP_MESSAGE_PAGE: usize = 4;

pub(super) enum ChatRead {
    /// `since` (the person's own chat only, E-72): a message ID from an earlier page's
    /// `last_arrived`, to count the messages that arrived after it above older ones.
    Page {
        start: usize,
        limit: usize,
        since: Option<String>,
    },
    Message(String),
    Outbox(usize),
}

pub(super) enum ChatPost {
    Text(String),
    Retract(String),
}

pub(super) enum OutboxEdit {
    Cancel,
    Forget,
}

/// What the node has learned about a contact's support for group messages (GM-R7, step 4 §4.1):
/// the negotiated minimum supported version (0 none, 1 live only, 2 catch-up), remembered in
/// memory only. A restart asks again.
#[derive(Default)]
struct Support {
    version: u8,
    outstanding: Option<(Uuid, Instant)>,
    last_probe: Option<Instant>,
}

impl Support {
    /// An authenticated answer matching the live challenge: single use. The negotiated minimum
    /// version is stored per pinned peer or per scoped pair.
    fn accept(&mut self, capability: &GroupMessageCapability, announced: u8) -> bool {
        let Some((challenge, at)) = self.outstanding else {
            return false;
        };
        if capability.version == 0
            || challenge != capability.challenge
            || at.elapsed() > PROBE_LIFETIME
        {
            return false;
        }
        self.outstanding = None;
        // The negotiated version is the lower of the two, exactly as answered. The live
        // row is overwritten with it, as before the saved store existed (third review,
        // item 2): a peer that now answers lower is believed lower this run. Only the
        // saved store never goes down (`raise_*` there keeps the higher of saved and live).
        self.version = announced.min(capability.version);
        true
    }

    /// A new challenge, unless a v2 peer is already known or one went out recently. A known v1
    /// peer is re-probed for v2 on an eligible readiness trigger (§4.1): the old Boolean
    /// short-circuit would suppress that probe. STEP4A-QUESTION: the owner-requested recheck
    /// named there has no owner command or request shape in the design yet.
    fn probe(&mut self, announced: u8) -> Option<Uuid> {
        if self.version >= announced
            || self
                .last_probe
                .is_some_and(|at| at.elapsed() < PROBE_INTERVAL)
        {
            return None;
        }
        let challenge = Uuid::new_v4();
        self.outstanding = Some((challenge, Instant::now()));
        self.last_probe = Some(Instant::now());
        Some(challenge)
    }

    /// A fresh challenge even when this version is already known: step R2 re-asks a peer whose
    /// proof of version 3 has gone stale, so a peer that went back to an older app is found out
    /// before a reply or reaction goes to it in the new form. The spacing rule is the same as
    /// `probe`.
    fn reprobe(&mut self, announced: u8) -> Option<Uuid> {
        if self
            .last_probe
            .is_some_and(|at| at.elapsed() < PROBE_INTERVAL)
        {
            return None;
        }
        let _ = announced;
        let challenge = Uuid::new_v4();
        self.outstanding = Some((challenge, Instant::now()));
        self.last_probe = Some(Instant::now());
        Some(challenge)
    }

    /// A probe is outstanding or was asked within the spacing interval: its answer is still
    /// coming, so step R2's tick must not spend a session step on a `Features` message that
    /// the answer would make unnecessary (and that would shift exact ratchet counts in
    /// session tests). Internet-only contacts never probe, so they are not held back.
    fn probe_recent(&self) -> bool {
        self.outstanding
            .is_some_and(|(_, at)| at.elapsed() <= PROBE_LIFETIME)
            || self
                .last_probe
                .is_some_and(|at| at.elapsed() < PROBE_INTERVAL)
    }

    fn live_supported(&self) -> bool {
        self.version >= 1
    }

    fn catchup_supported(&self) -> bool {
        self.version >= 2
    }
}

/// Pairs in the scoped support and proof-retry tables: the size of the frame table
/// (`MAX_CONTACTS * 4`). A new memory-only table, not a raised limit.
const SCOPED_SUPPORT_CAP: usize = MAX_CONTACTS * 4;
/// The least time between two requests to dial again for a group-only row that waits for a proof.
const PROOF_RETRY_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Frames {
    seen: VecDeque<Instant>,
    malformed: VecDeque<Instant>,
    /// End of the fixed one-hour pause set by the 20th malformed frame in a rolling hour.
    pause_until: Option<Instant>,
}

impl Frames {
    /// Drop expired timestamps. Once the pause deadline has passed, clear it together with the
    /// malformed history so the count starts fresh.
    fn refresh(&mut self, now: Instant) {
        trim(&mut self.seen, now);
        if self.pause_until.is_some_and(|until| now >= until) {
            self.pause_until = None;
            self.malformed.clear();
        } else {
            trim(&mut self.malformed, now);
        }
    }

    fn paused(&self, now: Instant) -> bool {
        self.pause_until.is_some_and(|until| now < until)
    }
}

/// Envelopes of the plain message family seen in the last hour, for the replay guard. A repeat
/// of the same envelope ID is answered a few times (the sender's original-packet retry after a
/// lost receipt, when a redelivery wrapper cannot fit: D-23) and never charges the frame budget.
#[derive(Default)]
struct EnvelopeLog {
    seen: HashMap<EnvelopeKey, Seen>,
    /// Insertion order with the serial of each insertion: an entry that was refreshed has a newer
    /// serial, so its old slot is recognised as stale and never evicts the refreshed entry early.
    order: VecDeque<(EnvelopeKey, u64)>,
    serial: u64,
}

/// The kind of plain frame an envelope ID was admitted for. A free repeat must be the same kind
/// of frame from the same sender in the same group.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum FrameKind {
    Copy,
    Query,
}

/// What the log remembers an admitted frame by: the envelope ID together with the sender, the
/// group and the kind of frame. Keyed this way, a frame under an envelope ID that belongs to
/// another sender (a captured ID used first by someone else) cannot occupy the real sender's
/// place: each sender's own sighting of the ID is recorded on its own.
type EnvelopeKey = (Uuid, NodeId, NodeId, FrameKind);

/// One remembered envelope: a frame the gate let through and charged. Only admitted frames are
/// ever recorded.
struct Seen {
    first: Instant,
    repeats: u8,
    internet: bool,
    serial: u64,
}

/// Capability probes already answered, per peer. A probe is sent once, in one envelope; a replay
/// of an answered one must not take the answer slot of the real next one. Kept apart from the
/// copy and query log so probes can never push those entries out. Entries come only from probes
/// that passed the answer slot (one per peer per `PROBE_ANSWER_INTERVAL`), so a peer holds at
/// most `PROBE_GUARD_PER_PEER` of them, the answers one hour allows.
const PROBE_GUARD_PER_PEER: usize = (HOUR.as_secs() / PROBE_ANSWER_INTERVAL.as_secs()) as usize;

/// Envelope IDs remembered. A sender is held to 128 frames per group per hour, so this holds
/// the recent frames of many senders.
const ENVELOPE_LOG: usize = 4096;
/// How often one envelope is answered again after the first time (D-45 b: an envelope is
/// handled at most 3 times in total). These are the sender's D-23 same-envelope retries, so the
/// number is the sender's `REDELIVERIES_BEFORE_RELEASE`: the original plus that many repeats.
const REPEATS_ANSWERED: u8 = gob::REDELIVERIES_BEFORE_RELEASE as u8;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admit {
    Yes,
    Limited,
    Paused,
}

/// The outcome of the replay guard and the frame gate together.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Yes,
    Limited,
    Paused,
    /// The envelope was seen too often: dropped, nothing charged.
    Replayed,
}

#[derive(Default)]
pub(super) struct Counters {
    pub(super) sealed: AtomicU64,
    pub(super) written: AtomicU64,
    pub(super) received: AtomicU64,
    pub(super) receipts_sent: AtomicU64,
    pub(super) receipts_confirmed: AtomicU64,
    pub(super) queries_answered: AtomicU64,
    pub(super) reencrypted: AtomicU64,
    /// Fully delivered records removed to make room for a new send (D-44).
    pub(super) pruned: AtomicU64,
    // The group-only path (step 3b), counted apart from the contact path.
    pub(super) scoped_sealed: AtomicU64,
    pub(super) scoped_written: AtomicU64,
    pub(super) scoped_received: AtomicU64,
    pub(super) scoped_receipts_sent: AtomicU64,
    pub(super) scoped_receipts_confirmed: AtomicU64,
    pub(super) scoped_queries_answered: AtomicU64,
    pub(super) scoped_resealed: AtomicU64,
    /// Tests only: ratchet steps spent by group copy seals.
    #[cfg(test)]
    pub(super) steps_spent: AtomicU64,
}

#[cfg(test)]
type AdmissionPause = (NodeId, Arc<Notify>, Arc<Notify>);

pub(super) struct Runtime {
    pub(super) outboxes: Arc<Mutex<GroupOutboxes>>,
    pub(super) wake: Arc<Notify>,
    /// Separate wake for the catch-up task, so live delivery never waits behind a catch-up scan,
    /// projection or send (§4.2).
    pub(super) catchup_wake: Arc<Notify>,
    /// (group, peer) pairs that had a proof on a link that has since closed. The worker gives
    /// back the sealed group-only copies of those that have no live proof left.
    pub(super) proof_lost: Arc<Mutex<HashSet<(NodeId, NodeId)>>>,
    /// Serialises the send commit of the whole node: the room check, the signature and save in
    /// the message store, and the outbox record. Two sends cannot both pass the room check for
    /// the last place, so no signed item is left without a record. The restart repair takes it
    /// as well, as does group forget until its outbox and history are gone.
    pub(super) send_commit: Arc<tokio::sync::Mutex<()>>,
    // Matching this process's last commit checks for rollback since that
    // commit. It cannot rule out number reuse before this process started.
    committed_numbers: Mutex<VecDeque<(NodeId, u64)>>,
    support: Mutex<HashMap<NodeId, Support>>,
    /// What peers can do, remembered on disk (`peer_features.rs`, step T3); seeded at startup so
    /// a restart does not ask again. `None` until the node attaches it.
    peer_features: Mutex<Option<Arc<crate::peer_features::PeerFeatures>>>,
    /// The capability version this node announces in probes and answers. Production keeps
    /// `GroupMessageCapability::VERSION`; tests change it with `set_announced_version_test`.
    announced_version: AtomicU8,
    /// What the node has learned about a group-only member's support, per (group, peer) and apart
    /// from the contact path's per-peer state: a challenge sent in one group is answered in that
    /// group only, and support learned as a pinned contact never carries over. At most
    /// `MAX_CONTACTS * 4` pairs (the size of the frame table; no limit was raised), and an entry
    /// goes with its scope (see `retain_scoped_support`).
    scoped_support: Mutex<HashMap<(NodeId, NodeId), Support>>,
    /// When a group-only row last asked the group network to dial again for a missing proof.
    proof_retry: Mutex<HashMap<(NodeId, NodeId), Instant>>,
    frames: Mutex<HashMap<(NodeId, NodeId), Frames>>,
    answered: Mutex<HashMap<NodeId, Instant>>,
    envelopes: Mutex<EnvelopeLog>,
    probes_answered: Mutex<HashMap<NodeId, VecDeque<(Uuid, Instant)>>>,
    reconciled: Mutex<HashSet<NodeId>>,
    /// When the folder of message stores was last scanned for groups to reconcile.
    last_scan: Mutex<Option<Instant>>,
    /// Catch-up volatile state: staged IDs, refusals, history cache, walks, pacing,
    /// cooldowns and pending replies (§4.2, §4.6). Restart clears it; session send credit survives.
    pub(super) catchup: Mutex<catchup::CatchUpRuntime>,
    /// Tests only: do not requeue own store items into the outbox (seeded store items stay out of
    /// live delivery so a test exercises catch-up only).
    #[cfg(test)]
    pub(super) no_store_repair: AtomicBool,
    /// Tests only: a live-only support hook was used; keep the catch-up worker quiet so an old
    /// test's deliberate live-only setup is not disturbed by automatic v2 probes/walks.
    #[cfg(test)]
    pub(super) quiet_catchup: AtomicBool,
    /// Tests only: the catch-up worker does nothing, so that the test takes each step itself.
    #[cfg(test)]
    pub(super) stepped_catchup: AtomicBool,
    refused: Mutex<BTreeMap<&'static str, u64>>,
    /// Refusals on the group-only path, by reason.
    refused_scoped: Mutex<BTreeMap<&'static str, u64>>,
    pub(super) counters: Counters,
    /// Tests only: act like a build that never learned group messages (no probe answers).
    #[cfg(test)]
    pub(super) mute: AtomicBool,
    /// Tests only: act like a build from before step 3b on the group-only path: it cannot parse
    /// the support signal's packet kind and its inner allowlist refuses the message family.
    #[cfg(test)]
    pub(super) legacy_scoped: AtomicBool,
    /// Tests only: how many outbox enqueues to fail after the item was saved.
    #[cfg(test)]
    pub(super) fail_enqueue: std::sync::atomic::AtomicU32,
    /// Tests only: let that many enqueues pass before `fail_enqueue` bites (fail a later part).
    #[cfg(test)]
    pub(super) fail_enqueue_skip: std::sync::atomic::AtomicU32,
    /// Tests only: how many repairs to fail before they read the store.
    #[cfg(test)]
    pub(super) fail_repair: std::sync::atomic::AtomicU32,
    /// Tests only: how many receipts to lose on the way out.
    #[cfg(test)]
    pub(super) drop_receipts: std::sync::atomic::AtomicU32,
    /// Tests only: how many scoped intakes to fail with an error before anything is saved (a
    /// storage failure before the ratchet commits).
    #[cfg(test)]
    pub(super) fail_scoped_intake: std::sync::atomic::AtomicU32,
    #[cfg(test)]
    pub(super) before_admission: Mutex<Option<AdmissionPause>>,
}

fn trim(row: &mut VecDeque<Instant>, now: Instant) {
    while row
        .front()
        .is_some_and(|time| now.saturating_duration_since(*time) >= HOUR)
    {
        row.pop_front();
    }
}

impl Runtime {
    #[cfg(test)]
    pub(super) fn open(control: &Path, owner: NodeId) -> Result<Self> {
        Ok(Self::new(Arc::new(Mutex::new(GroupOutboxes::open(
            control, owner,
        )?))))
    }

    pub(super) fn new(outboxes: Arc<Mutex<GroupOutboxes>>) -> Self {
        Self {
            outboxes,
            wake: Arc::new(Notify::new()),
            catchup_wake: Arc::new(Notify::new()),
            proof_lost: Arc::default(),
            send_commit: Arc::new(tokio::sync::Mutex::new(())),
            committed_numbers: Mutex::default(),
            support: Mutex::new(HashMap::new()),
            peer_features: Mutex::new(None),
            // Step P4 raises the announced probe version to 4 (the photo
            // feature, design section 3); peers answer min(theirs, asked), so
            // older apps still read as their own version. `VERSION` in core
            // stays the group-message floor every build answers for.
            announced_version: AtomicU8::new(GroupMessageCapability::VERSION),
            scoped_support: Mutex::new(HashMap::new()),
            proof_retry: Mutex::new(HashMap::new()),
            frames: Mutex::new(HashMap::new()),
            answered: Mutex::new(HashMap::new()),
            envelopes: Mutex::new(EnvelopeLog::default()),
            probes_answered: Mutex::new(HashMap::new()),
            reconciled: Mutex::new(HashSet::new()),
            last_scan: Mutex::new(None),
            catchup: Mutex::new(catchup::CatchUpRuntime::new()),
            #[cfg(test)]
            no_store_repair: AtomicBool::new(false),
            #[cfg(test)]
            quiet_catchup: AtomicBool::new(false),
            #[cfg(test)]
            stepped_catchup: AtomicBool::new(false),
            refused: Mutex::new(BTreeMap::new()),
            refused_scoped: Mutex::new(BTreeMap::new()),
            counters: Counters::default(),
            #[cfg(test)]
            mute: AtomicBool::new(false),
            #[cfg(test)]
            legacy_scoped: AtomicBool::new(false),
            #[cfg(test)]
            drop_receipts: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            fail_enqueue: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            fail_enqueue_skip: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            fail_repair: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            fail_scoped_intake: std::sync::atomic::AtomicU32::new(0),
            #[cfg(test)]
            before_admission: Mutex::default(),
        }
    }

    /// The replay guard and the frame gate of one frame of the plain or ratcheted family, in
    /// this order and after the caller has checked the group and the contact. `envelope` is
    /// `None` for a ratcheted frame (guarded by its message label).
    ///
    /// The log is only read until the gate has decided: a repeat of an admitted envelope of the
    /// same sender, group and kind (the log is keyed by all four, so another sender's use of the
    /// same envelope ID cannot take the place of the real sender's) is answered up to
    /// `REPEATS_ANSWERED` times without charge and then dropped; everything else is a fresh
    /// sighting, charged. The entry is recorded only when the gate says yes, so a refused frame
    /// (over the limit, paused) takes no place in the log and cannot push a real entry out. The
    /// log lock is held across the gate, so the peek and the record cannot interleave with
    /// another frame. Lock order: the log, then the frame gate's own lock (`admit`); nothing
    /// takes them the other way round.
    pub(super) fn frame_gate(
        &self,
        envelope: Option<Uuid>,
        peer: NodeId,
        group: NodeId,
        kind: FrameKind,
    ) -> Gate {
        let Some(envelope) = envelope else {
            return Self::gate_of(self.admit(peer, group, true));
        };
        let key = (envelope, peer, group, kind);
        let now = Instant::now();
        let mut log = self.envelopes.lock().unwrap();
        let live = log
            .seen
            .get(&key)
            .is_some_and(|seen| now.saturating_duration_since(seen.first) < HOUR);
        if live {
            let repeats = log.seen[&key].repeats;
            if internet_origin() || log.seen[&key].internet || repeats >= REPEATS_ANSWERED {
                return Gate::Replayed;
            }
            // A repeat charges nothing; only a pause still applies.
            let gate = Self::gate_of(self.admit(peer, group, false));
            if gate == Gate::Yes {
                log.seen.get_mut(&key).expect("checked above").repeats += 1;
            }
            return gate;
        }
        // Never seen, or expired: a fresh sighting, charged.
        let gate = Self::gate_of(self.admit(peer, group, true));
        if gate == Gate::Yes {
            log.serial += 1;
            let serial = log.serial;
            log.seen.insert(
                key,
                Seen {
                    first: now,
                    repeats: 0,
                    internet: internet_origin(),
                    serial,
                },
            );
            log.order.push_back((key, serial));
            while log.order.len() > ENVELOPE_LOG {
                if let Some((oldest, stamp)) = log.order.pop_front()
                    && log
                        .seen
                        .get(&oldest)
                        .is_some_and(|seen| seen.serial == stamp)
                {
                    log.seen.remove(&oldest);
                }
            }
        }
        gate
    }

    fn gate_of(admit: Admit) -> Gate {
        match admit {
            Admit::Yes => Gate::Yes,
            Admit::Limited => Gate::Limited,
            Admit::Paused => Gate::Paused,
        }
    }

    /// Was this probe envelope from `peer` already answered? Read-only.
    pub(super) fn probe_replayed(&self, peer: NodeId, envelope: Uuid) -> bool {
        let now = Instant::now();
        self.probes_answered
            .lock()
            .unwrap()
            .get(&peer)
            .is_some_and(|row| {
                row.iter()
                    .any(|(id, at)| *id == envelope && now.saturating_duration_since(*at) < HOUR)
            })
    }

    /// Remember an answered probe envelope. Called only after the answer slot was taken.
    pub(super) fn probe_answered(&self, peer: NodeId, envelope: Uuid) {
        let now = Instant::now();
        let mut map = self.probes_answered.lock().unwrap();
        if map.len() > MAX_CONTACTS {
            map.retain(|_, row| {
                row.retain(|(_, at)| now.saturating_duration_since(*at) < HOUR);
                !row.is_empty()
            });
        }
        let row = map.entry(peer).or_default();
        row.push_back((envelope, now));
        while row.len() > PROBE_GUARD_PER_PEER {
            row.pop_front();
        }
    }

    /// Tests only: probe envelopes remembered for `peer`.
    #[cfg(test)]
    pub(super) fn probes_remembered(&self, peer: NodeId) -> usize {
        self.probes_answered
            .lock()
            .unwrap()
            .get(&peer)
            .map_or(0, |row| row.len())
    }

    /// Tests only: slots of the envelope log's order queue, stale ones included.
    #[cfg(test)]
    pub(super) fn envelope_order_len(&self) -> usize {
        self.envelopes.lock().unwrap().order.len()
    }

    /// Tests only: make an envelope's entry older than an hour.
    #[cfg(test)]
    pub(super) fn age_envelope(
        &self,
        envelope: Uuid,
        peer: NodeId,
        group: NodeId,
        kind: FrameKind,
    ) {
        if let Some(seen) = self
            .envelopes
            .lock()
            .unwrap()
            .seen
            .get_mut(&(envelope, peer, group, kind))
        {
            seen.first = seen
                .first
                .checked_sub(HOUR + Duration::from_secs(1))
                .expect("the clock has run for an hour");
        }
    }

    /// Tests only: envelopes the replay guard remembers.
    #[cfg(test)]
    pub(super) fn envelopes_remembered(&self) -> usize {
        self.envelopes.lock().unwrap().seen.len()
    }

    /// The per-sender frame gate: asked before any membership resolution (§4, GM-R10). A
    /// repeat of an envelope already counted (`charge` false) is only checked for a pause.
    pub(super) fn admit(&self, peer: NodeId, group: NodeId, charge: bool) -> Admit {
        self.admit_now(peer, group, charge, Instant::now())
    }

    fn admit_now(&self, peer: NodeId, group: NodeId, charge: bool, now: Instant) -> Admit {
        let mut frames = self.frames.lock().unwrap();
        if frames.len() > MAX_CONTACTS * 4 {
            frames.retain(|_, row| {
                row.refresh(now);
                !row.seen.is_empty() || !row.malformed.is_empty() || row.paused(now)
            });
        }
        let row = frames.entry((peer, group)).or_default();
        row.refresh(now);
        if row.paused(now) {
            return Admit::Paused;
        }
        if !charge {
            return Admit::Yes;
        }
        if row.seen.len() >= FRAMES_PER_HOUR {
            return Admit::Limited;
        }
        row.seen.push_back(now);
        Admit::Yes
    }

    /// Tests only: the frame gate as if the clock read `now`.
    #[cfg(test)]
    pub(super) fn admit_at(
        &self,
        peer: NodeId,
        group: NodeId,
        charge: bool,
        now: Instant,
    ) -> Admit {
        self.admit_now(peer, group, charge, now)
    }

    /// Tests only: frame-gate rows kept.
    #[cfg(test)]
    pub(super) fn frames_remembered(&self) -> usize {
        self.frames.lock().unwrap().len()
    }

    fn malformed(&self, peer: NodeId, group: NodeId) {
        self.malformed_now(peer, group, Instant::now());
    }

    fn malformed_now(&self, peer: NodeId, group: NodeId, now: Instant) {
        let mut frames = self.frames.lock().unwrap();
        let row = frames.entry((peer, group)).or_default();
        row.refresh(now);
        // A malformed frame during an active pause does not extend its deadline.
        if row.paused(now) {
            return;
        }
        row.malformed.push_back(now);
        if row.malformed.len() >= MALFORMED_PER_HOUR {
            row.pause_until = Some(now + HOUR);
        }
    }

    /// Tests only: record a malformed frame as if the clock read `now`.
    #[cfg(test)]
    pub(super) fn malformed_at(&self, peer: NodeId, group: NodeId, now: Instant) {
        self.malformed_now(peer, group, now);
    }

    fn refuse(&self, reason: &'static str) {
        *self.refused.lock().unwrap().entry(reason).or_default() += 1;
    }

    /// Count a refusal on the path the frame came by.
    fn refuse_on(&self, via: Via, reason: &'static str) {
        match via {
            Via::Contact => self.refuse(reason),
            Via::Scoped => {
                *self
                    .refused_scoped
                    .lock()
                    .unwrap()
                    .entry(reason)
                    .or_default() += 1;
            }
        }
    }

    pub(super) fn refused(&self) -> BTreeMap<&'static str, u64> {
        self.refused.lock().unwrap().clone()
    }

    pub(super) fn refused_scoped(&self) -> BTreeMap<&'static str, u64> {
        self.refused_scoped.lock().unwrap().clone()
    }

    /// Tests only: believe the group-only member `peer` handles group messages in `group`
    /// without asking (a stale answer).
    #[cfg(test)]
    pub(super) fn trust_scoped_peer(&self, group: NodeId, peer: NodeId) {
        // Tests only: live support as a pre-catch-up build would have it (version 1).
        #[cfg(test)]
        self.quiet_catchup.store(true, Ordering::Relaxed);
        self.scoped_support
            .lock()
            .unwrap()
            .entry((group, peer))
            .or_default()
            .version = 1;
    }

    /// Tests only: frames charged to the gate for `peer` and `group` in the last hour.
    #[cfg(test)]
    pub(super) fn frames_charged(&self, peer: NodeId, group: NodeId) -> usize {
        self.frames
            .lock()
            .unwrap()
            .get(&(peer, group))
            .map_or(0, |row| row.seen.len())
    }

    /// Tests only: pairs the scoped support table holds.
    #[cfg(test)]
    pub(super) fn scoped_support_len(&self) -> usize {
        self.scoped_support.lock().unwrap().len()
    }

    /// Tests only: stop automatic catch-up probes, walks and replies on this node (an old build's
    /// live-only behaviour for tests that count ratchet steps or simulate capability absence).
    #[cfg(test)]
    pub(super) fn quiet_for_test(&self) {
        self.quiet_catchup.store(true, Ordering::Relaxed);
        self.catchup.lock().unwrap().quiet_for_test();
        self.catchup_wake.notify_one();
    }

    pub(super) fn supports(&self, peer: NodeId) -> bool {
        self.support
            .lock()
            .unwrap()
            .get(&peer)
            .is_some_and(Support::live_supported)
    }

    /// Read both facts under the same lock: a response consumes the challenge
    /// and sets the version together. The last probe can still be answered.
    fn catchup_support(&self, peer: NodeId, scope: Option<NodeId>) -> (bool, Option<Instant>) {
        let snapshot = |row: &Support| {
            (
                row.catchup_supported(),
                row.outstanding.map(|(_, sent)| sent + PROBE_LIFETIME),
            )
        };
        match scope {
            Some(group) => self
                .scoped_support
                .lock()
                .unwrap()
                .get(&(group, peer))
                .map(snapshot),
            None => self.support.lock().unwrap().get(&peer).map(snapshot),
        }
        .unwrap_or_default()
    }

    /// The live probe answer only (`0` = nobody answered since this start). Item
    /// sends gate on this plus a saved version of 4+: the saved floor every
    /// contact is seeded with (version 2) is not a probe answer, so it must not
    /// read as "known too old" (step P4 review of the first group test).
    pub(super) fn live_contact_version(&self, peer: NodeId) -> u8 {
        self.support
            .lock()
            .unwrap()
            .get(&peer)
            .map_or(0, |row| row.version)
    }

    pub(super) fn live_scoped_version(&self, group: NodeId, peer: NodeId) -> u8 {
        self.scoped_support
            .lock()
            .unwrap()
            .get(&(group, peer))
            .map_or(0, |row| row.version)
    }

    /// Tests only: pretend a live probe answered `version` for this contact.
    #[cfg(test)]
    pub(super) fn set_live_contact_version_for_test(&self, peer: NodeId, version: u8) {
        let mut support = self.support.lock().unwrap();
        let row = support.entry(peer).or_default();
        row.version = version;
    }

    /// Confirmed v2 support with a pinned contact (needed to initiate catch-up, §4.1).
    pub(super) fn supports_catchup(&self, peer: NodeId) -> bool {
        self.support
            .lock()
            .unwrap()
            .get(&peer)
            .is_some_and(Support::catchup_supported)
    }

    /// Mark support from an authenticated answer matching a live challenge from this very peer.
    /// Returns the learned version when the answer counted.
    fn accept_response(&self, peer: NodeId, capability: &GroupMessageCapability) -> Option<u8> {
        let mut support = self.support.lock().unwrap();
        let row = support.get_mut(&peer)?;
        row.accept(capability, self.announced())
            .then_some(row.version)
    }

    /// The saved capability version for a pinned contact: the in-memory probe state (seeded
    /// from disk at startup) and the on-disk store agree, and either alone is enough where the
    /// store was never attached (tests). `0` when nothing was ever learned about the peer.
    pub(super) fn contact_version(&self, peer: NodeId) -> u8 {
        let known = self
            .support
            .lock()
            .unwrap()
            .get(&peer)
            .map(|row| row.version)
            .unwrap_or(0);
        match self.peer_features() {
            Some(features) => known.max(features.contact_version(peer)),
            None => known,
        }
    }

    /// Raise a contact's known version (a `Features` message, a reply or a reaction proves it):
    /// the saved store only ever rises here. Review nit: the proof stays OUTSIDE the live
    /// support rows — nothing except a live probe answer fills those rows, so the first group
    /// copy after a restart still probes exactly as on main, also for a member whose version
    /// went down. Readers that ask "what can this phone do" use `contact_version` (the higher
    /// of saved and live).
    pub(super) fn raise_contact_version(&self, peer: NodeId, version: u8) {
        if version == 0 {
            return;
        }
        if let Some(features) = self.peer_features() {
            features.raise_contact(peer, version);
        }
    }

    /// Set a contact's known version to exactly `version`, for the one downgrade path: a fresh
    /// challenge-bound probe answer negotiated lower than what was saved.
    pub(super) fn set_contact_version(&self, peer: NodeId, version: u8) {
        {
            let mut support = self.support.lock().unwrap();
            support.entry(peer).or_default().version = version;
        }
        if let Some(features) = self.peer_features() {
            features.set_contact(peer, version);
        }
    }

    /// A fresh probe challenge for `peer` even when its version is already known (see
    /// `Support::reprobe`).
    /// Whether a probe for `peer` is outstanding or was asked within the spacing interval.
    pub(super) fn probe_recent(&self, peer: NodeId) -> bool {
        self.support
            .lock()
            .unwrap()
            .get(&peer)
            .is_some_and(|row| row.probe_recent())
    }

    pub(super) fn reprobe(&self, peer: NodeId) -> Option<Uuid> {
        let mut support = self.support.lock().unwrap();
        if support.len() > MAX_CONTACTS {
            support.retain(|_, row| row.version >= 1 || row.outstanding.is_some());
        }
        support.entry(peer).or_default().reprobe(self.announced())
    }

    /// The capability version this node announces (`GroupMessageCapability::VERSION`).
    pub(super) fn announced(&self) -> u8 {
        self.announced_version.load(Ordering::Relaxed)
    }

    /// Tests only: announce a higher capability version, to exercise the saved-version store
    /// and future features against a peer that really answers that version.
    #[cfg(test)]
    pub(super) fn set_announced_version_test(&self, version: u8) {
        self.announced_version
            .store(version.max(1), Ordering::Relaxed);
    }

    /// Attach the on-disk peer-features store. The saved versions deliberately do NOT fill
    /// the live support rows: those rows are learned since this start only, exactly as
    /// before the store existed, so the first group copy after a restart still sends its
    /// probe and the answer's wake drives recovery if the peer lost its session while this
    /// phone was away (filling the rows suppressed that probe and hung the re-encryption
    /// test in about a third of runs). Readers that ask "what can this phone do" use
    /// `contact_version`, the higher of saved and live.
    pub(super) fn seed_peer_features(&self, features: Arc<crate::peer_features::PeerFeatures>) {
        *self.peer_features.lock().unwrap() = Some(features);
    }

    /// A contact was forgotten or blocked: its in-memory support row goes too, so nothing
    /// here remembers it until it is pinned and answers again (second review, small item).
    pub(super) fn forget_contact_support(&self, peer: NodeId) {
        self.support.lock().unwrap().remove(&peer);
    }

    pub(super) fn peer_features(&self) -> Option<Arc<crate::peer_features::PeerFeatures>> {
        self.peer_features.lock().unwrap().clone()
    }

    /// The same for a group-only member: the answer counts only against the challenge sent for
    /// this very (group, peer) on the group-only path. Single use, and it expires.
    pub(super) fn accept_scoped_response(
        &self,
        group: NodeId,
        peer: NodeId,
        capability: &GroupMessageCapability,
    ) -> Option<u8> {
        let mut support = self.scoped_support.lock().unwrap();
        let row = support.get_mut(&(group, peer))?;
        row.accept(capability, self.announced())
            .then_some(row.version)
    }

    pub(super) fn supports_scoped(&self, group: NodeId, peer: NodeId) -> bool {
        self.scoped_support
            .lock()
            .unwrap()
            .get(&(group, peer))
            .is_some_and(Support::live_supported)
    }

    pub(super) fn supports_scoped_catchup(&self, group: NodeId, peer: NodeId) -> bool {
        self.scoped_support
            .lock()
            .unwrap()
            .get(&(group, peer))
            .is_some_and(Support::catchup_supported)
    }

    /// A fresh probe challenge for the group-only member, or `None` when one went out recently
    /// (or the table is full of live pairs).
    pub(super) fn probe_scoped(&self, group: NodeId, peer: NodeId) -> Option<Uuid> {
        let mut support = self.scoped_support.lock().unwrap();
        if support.len() >= SCOPED_SUPPORT_CAP && !support.contains_key(&(group, peer)) {
            support.retain(|_, row| row.version >= 1 || row.outstanding.is_some());
            if support.len() >= SCOPED_SUPPORT_CAP {
                return None;
            }
        }
        support
            .entry((group, peer))
            .or_default()
            .probe(self.announced())
    }

    /// Forget what was learned about one group-only member (its scope ended).
    pub(super) fn forget_scoped_support(&self, group: NodeId, peer: NodeId) {
        self.scoped_support.lock().unwrap().remove(&(group, peer));
        self.proof_retry.lock().unwrap().remove(&(group, peer));
        if let Some(features) = self.peer_features() {
            features.forget_scoped(group, peer);
        }
    }

    /// Keep the scoped support of the pairs `keep` says are still group-only scopes.
    pub(super) fn retain_scoped_support(&self, keep: impl Fn(NodeId, NodeId) -> bool) {
        self.scoped_support
            .lock()
            .unwrap()
            .retain(|(group, peer), _| keep(*group, *peer));
        self.proof_retry
            .lock()
            .unwrap()
            .retain(|(group, peer), _| keep(*group, *peer));
        if let Some(features) = self.peer_features() {
            features.retain_scoped(&keep);
        }
    }

    /// May a group-only row ask the group network to dial again for a missing proof? At most
    /// once per `PROOF_RETRY_INTERVAL` per pair (the announcement itself is paced by the
    /// exchange interval as well).
    pub(super) fn proof_retry_due(&self, group: NodeId, peer: NodeId) -> bool {
        let mut retry = self.proof_retry.lock().unwrap();
        if retry.len() >= SCOPED_SUPPORT_CAP {
            retry.retain(|_, at| at.elapsed() < PROOF_RETRY_INTERVAL);
        }
        if retry
            .get(&(group, peer))
            .is_some_and(|at| at.elapsed() < PROOF_RETRY_INTERVAL)
        {
            return false;
        }
        if retry.len() >= SCOPED_SUPPORT_CAP {
            return false;
        }
        retry.insert((group, peer), Instant::now());
        true
    }

    /// A fresh probe challenge for `peer`, or `None` when one went out recently.
    pub(super) fn probe(&self, peer: NodeId) -> Option<Uuid> {
        let mut support = self.support.lock().unwrap();
        if support.len() > MAX_CONTACTS {
            support.retain(|_, row| row.version >= 1 || row.outstanding.is_some());
        }
        support.entry(peer).or_default().probe(self.announced())
    }

    /// Tests only: act as if `peer` had answered a capability probe.
    #[cfg(test)]
    pub(super) fn assume_supported(&self, peer: NodeId) {
        // Tests only: live support as a pre-catch-up build would have it (version 1).
        #[cfg(test)]
        self.quiet_catchup.store(true, Ordering::Relaxed);
        self.support
            .lock()
            .unwrap()
            .entry(peer)
            .or_default()
            .version = 1;
    }

    /// Tests only: pretend a peer answered with an exact negotiated version (0 none, 1 live,
    /// 2 catch-up). A zero version frees the probe path again.
    #[cfg(test)]
    pub(super) fn set_support_version(&self, peer: NodeId, version: u8) {
        let mut support = self.support.lock().unwrap();
        let row = support.entry(peer).or_default();
        row.version = version.min(GroupMessageCapability::VERSION);
        if version == 0 {
            row.outstanding = None;
            row.last_probe = None;
        }
    }

    #[cfg(test)]
    pub(super) fn outstanding_probe_test(&self, peer: NodeId) -> Option<Uuid> {
        let support = self.support.lock().unwrap();
        support
            .get(&peer)?
            .outstanding
            .map(|(challenge, _)| challenge)
    }

    /// Tests only: negotiate v1 with a group-only peer (an old build) without waiting for probes.
    #[cfg(test)]
    pub(super) fn trust_scoped_peer_v1(&self, group: NodeId, peer: NodeId) {
        let mut support = self.scoped_support.lock().unwrap();
        let row = support.entry((group, peer)).or_default();
        row.version = 1;
    }

    /// Tests only: is `group` marked as reconciled?
    #[cfg(test)]
    pub(super) fn is_reconciled(&self, group: NodeId) -> bool {
        self.reconciled.lock().unwrap().contains(&group)
    }

    /// A forgotten group needs a fresh reconciliation if imported again.
    pub(super) fn reconciled_remove(&self, group: NodeId) {
        self.reconciled.lock().unwrap().remove(&group);
    }

    /// Tests only: does a probe answer to `peer` hold the answer slot now?
    #[cfg(test)]
    pub(super) fn answer_slot_taken(&self, peer: NodeId) -> bool {
        self.answered.lock().unwrap().contains_key(&peer)
    }

    /// Tests only: free the answer slot of `peer`.
    #[cfg(test)]
    pub(super) fn free_answer_slot(&self, peer: NodeId) {
        self.answered.lock().unwrap().remove(&peer);
    }

    fn answer_due(&self, peer: NodeId) -> bool {
        let mut answered = self.answered.lock().unwrap();
        if answered.len() > MAX_CONTACTS {
            answered.retain(|_, at| at.elapsed() < PROBE_ANSWER_INTERVAL);
        }
        if answered
            .get(&peer)
            .is_some_and(|at| at.elapsed() < PROBE_ANSWER_INTERVAL)
        {
            return false;
        }
        answered.insert(peer, Instant::now());
        true
    }
}

fn deferral_name(deferral: &Deferral) -> &'static str {
    match deferral {
        Deferral::NoHistory => "no_history",
        Deferral::TooManyBranches(_) => "too_many_open_branches",
        Deferral::NoEquivalentTips => "no_equivalent_tips",
        Deferral::AmbiguousPrefix(_) => "ambiguous_prefix",
        Deferral::Evidence(_) => "incomplete_evidence",
        Deferral::NotMember => "not_a_member",
    }
}

fn refusal_name(refusal: &Refusal) -> &'static str {
    match refusal {
        Refusal::Malformed(_) => "malformed",
        Refusal::NoView(_) => "no_view",
        Refusal::NotMember => "not_member",
        Refusal::BadSignature => "bad_signature",
        Refusal::NotAuthorised => "not_authorised",
        Refusal::TargetNotMessage => "target_not_message",
        Refusal::Unavailable { .. } => "unavailable",
        Refusal::TargetMismatch => "target_mismatch",
        Refusal::PendingRetractsFull => "pending_retracts_full",
        Refusal::NotEligible => "not_eligible",
        Refusal::MissingWitness { .. } => "missing_witness",
        Refusal::OwnAuthored => "own_authored",
    }
}

fn parse_message_id(text: &str) -> Result<[u8; 32]> {
    let bytes = hex::decode(text).context("a message id is 64 hex characters")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("a message id is 64 hex characters"))
}

/// A place in a group's window of sealed copies, reserved before the ratchet advances. Dropping
/// it gives the place back, on every way out of a seal (`sealed` takes it as well).
struct SealSlot<'a> {
    node: &'a State,
    group: NodeId,
    message: [u8; 32],
    recipient: NodeId,
}

impl Drop for SealSlot<'_> {
    fn drop(&mut self) {
        if let Ok(mut boxes) = self.node.groupmsg.outboxes.lock() {
            boxes.release_reservation(self.group, &self.message, self.recipient);
        }
    }
}

/// How a repair of unqueued own items ended.
enum Repair {
    Done,
    Full,
    Failed,
}

/// Marks a seal failure that came after the ratchet step was spent: the step cannot be taken
/// back, so the caller counts it against the row's reseal cap.
#[derive(Debug)]
struct StepSpent;

impl std::fmt::Display for StepSpent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the ratchet step was spent but the copy could not be kept")
    }
}

/// A sealed copy and how its session started, ready to be saved in the group outbox.
struct SealedCopy {
    packet: Envelope,
    first_flight: Option<String>,
}

impl State {
    /// Run a change of the group outboxes. A change saves a whole file (up to 1 MiB, with an
    /// fsync), so on a multi-threaded runtime it runs where blocking is allowed; a
    /// single-threaded one (some tests) runs it in place.
    pub(super) fn with_boxes<T>(&self, change: impl FnOnce(&mut GroupOutboxes) -> T) -> T {
        let run = || change(&mut self.groupmsg.outboxes.lock().unwrap());
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(run)
            }
            _ => run(),
        }
    }

    // ---- eligibility ----

    /// May a copy for `group` be sealed, written, asked about or redelivered to `peer` now? The
    /// peer is a pinned contact, both are current members, and a changed key is approved. The
    /// block list is not asked: the blocker's own copies still go to a blocked contact (D-42).
    pub(super) fn group_copy_allowed(&self, group: NodeId, peer: NodeId) -> Result<PublicKey> {
        ensure!(!self.public_relay, "this node keeps no personal groups");
        let contacts = self.contacts.read().unwrap();
        let key = contacts.get(&peer).copied().context("unknown contact")?;
        ensure!(
            self.groups
                .may_copy(group, self.identity.id(), peer, &contacts),
            "the member is not eligible for a group copy"
        );
        Ok(key)
    }

    // ---- sending: owner operations ----

    /// Room for `records` more records, before anything is signed (D-44): a full outbox first loses its
    /// oldest fully delivered records, one event and one count for each; one with nothing
    /// removable is refused with the error that names `pathweft group outbox-forget`. The caller
    /// holds the send lock, so nothing takes the place before the new record is queued.
    fn make_group_room(&self, group: NodeId, records: usize) -> Result<()> {
        // A removal saved before a later failure still happened: report it either way.
        let (pruned, outcome) = self.with_boxes(|boxes| boxes.make_room(group, records));
        for (from, message) in pruned {
            self.groupmsg
                .counters
                .pruned
                .fetch_add(1, Ordering::Relaxed);
            self.emit(
                "group_outbox_pruned",
                json!({"group": from, "message_id": hex::encode(message), "for_group": group}),
            );
        }
        outcome
    }

    /// What a send does under the send lock before anything is signed: the cheap checks (the
    /// group is known and the owner is a current member; otherwise the store refuses the send
    /// and nothing may be pruned for it), the repair of any item an earlier send saved but could
    /// not queue (a later record would move the file's mark past it and it would be left behind
    /// for good). The repair runs BEFORE anything is pruned:
    /// a repair that fails for any reason but a full outbox leaves every delivered record in
    /// place. A repair stopped by a full outbox prunes delivered records for the item it is
    /// queuing, as a send would. False means the group is unknown or the owner is no member:
    /// nothing ran and nothing may be marked.
    async fn repair_before_send(&self, group: NodeId) -> Result<bool> {
        let owner = self.identity.id();
        if !self.groups.knows_group(group) || !self.groups.is_current_member(group, owner, owner) {
            return Ok(false);
        }
        if self.groups.unchecked_rejoin(group, owner).is_some() {
            self.request_number_check(group);
            bail!(crate::groups::admission::NUMBER_WAIT);
        }
        // Each round queues something or removes a record, so the loop ends; the bound is only
        // a guard.
        for _ in 0..=gob::MAX_RECORDS {
            match self.reconcile_group_locked(group).await {
                Repair::Done => return Ok(true),
                // Names `pathweft group outbox-forget` when nothing can be removed.
                Repair::Full => self.make_group_room(group, 1)?,
                Repair::Failed => bail!(
                    "an earlier message of this group was saved but is not queued for delivery \
                     yet; try again in a moment"
                ),
            }
        }
        bail!("an earlier message of this group is saved but could not be queued for delivery")
    }

    /// Only after authorization: this may prune a delivered record. Keep the group
    /// marked for repair if a send stops between saving the item and queueing it.
    fn reserve_group_slot(&self, group: NodeId) -> Result<()> {
        self.make_group_room(group, 1)?;
        // A failed or cancelled reservation must not leave an older witness.
        self.groupmsg
            .committed_numbers
            .lock()
            .unwrap()
            .retain(|(id, _)| *id != group);
        self.groupmsg.reconciled.lock().unwrap().remove(&group);
        Ok(())
    }

    async fn begin_group_send(&self, group: NodeId) -> Result<bool> {
        let repaired = self.repair_before_send(group).await?;
        if repaired {
            self.reserve_group_slot(group)?;
        }
        Ok(repaired)
    }

    /// `own_chat`: the person's own chat, which also reads a group the person left (D-62).
    pub(super) async fn app_group_activity(
        &self,
        channel: &AppChannel,
        group: NodeId,
        own_chat: bool,
    ) -> Result<Value> {
        let owner = self.identity.id();
        let reader = || {
            self.groups
                .app_group_reader(group, owner, channel, own_chat)
        };
        reader().await?;
        let blocked = self.blocks.lock().unwrap().list();
        let (last, incoming, newest_ms) = self
            .groups
            .chat_activity(Arc::clone(&self.identity), group, blocked.clone())
            .await?;
        reader().await?;
        ensure!(
            self.blocks.lock().unwrap().list() == blocked,
            "contacts changed; refresh the inbox"
        );
        let last = last.map(|entry| {
            let mut row = json!({
                "author":entry.author, "received_at_ms":entry.received_at_ms,
                "kind":if entry.text.is_some() {"message"} else {"retracted"},
            });
            if let Some(text) = entry.text {
                row["text"] = json!(text);
            }
            row
        });
        let mut activity = json!({
            "last": last,
            "incoming": incoming.iter().map(hex::encode).collect::<Vec<_>>(),
        });
        // Only the person's own chat needs it, for the order of Chats (E-77). Other apps can
        // guess it from the rows' times, but like E-72's arrival marks it is not handed out.
        if own_chat {
            activity["newest_ms"] = json!(newest_ms);
        }
        Ok(activity)
    }

    /// `own_chat`: the caller is the person's own chat on the host (D-56), see `app_deliveries`.
    /// It may also read a group that the person left or was removed from (D-62); nothing there
    /// can be retracted.
    pub(super) async fn app_chat_read(
        &self,
        channel: &AppChannel,
        group: NodeId,
        query: ChatRead,
        own_chat: bool,
    ) -> Result<Value> {
        let owner = self.identity.id();
        let reader = || {
            self.groups
                .app_group_reader(group, owner, channel, own_chat)
        };
        reader().await?;
        let blocked = self.blocks.lock().unwrap().list();
        let identity = Arc::clone(&self.identity);
        let single = matches!(query, ChatRead::Message(_));
        // Only the person's own chat learns which row arrived last and what arrived above older
        // rows (E-72); another app gets the rows in the same order without them.
        let mut arrivals = None;
        let (entries, next) = match query {
            ChatRead::Page {
                start,
                limit,
                since,
            } => {
                ensure!(
                    since.is_none() || own_chat,
                    "since is only for the built-in chat"
                );
                let since = since.as_deref().map(parse_message_id).transpose()?;
                let page = self
                    .groups
                    .chat_page(
                        identity,
                        group,
                        blocked.clone(),
                        start,
                        limit,
                        since,
                        own_chat,
                    )
                    .await
                    .context("group history unavailable")?;
                if own_chat {
                    arrivals = Some((
                        page.last_arrived,
                        page.earlier,
                        page.return_gaps,
                        page.incoming,
                    ));
                }
                (page.rows, page.next)
            }
            ChatRead::Message(id) => {
                let entry = self
                    .groups
                    .chat_message(identity, group, blocked.clone(), parse_message_id(&id)?)
                    .await
                    .context("message unavailable")?;
                (vec![entry], None)
            }
            ChatRead::Outbox(start) => {
                let page = self.app_chat_outbox(group, start);
                reader().await?;
                return Ok(page);
            }
        };
        // Snapshot only the sender's retained copies for this page. Do not nest outbox
        // and block-list locks, or expose routes, contact policy or recovery diagnostics.
        let mut delivery = HashMap::new();
        {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            if let Some(outbox) = boxes.get(group) {
                for entry in &entries {
                    if entry.author == owner
                        && entry.text.is_some()
                        && let Some(record) = outbox.record(&entry.id)
                        && record.kind == OutKind::Message
                    {
                        delivery.insert(entry.id, app_deliveries(record, own_chat));
                    }
                }
            }
        }
        let reader = reader().await?;
        let blocks = self.blocks.lock().unwrap();
        // A page and its offset must count the same visible rows. Filtering
        // only the returned page could make the next request skip older text.
        ensure!(
            single || blocks.list() == blocked,
            "group history changed; refresh from the latest page"
        );
        let mut rows = Vec::new();
        for entry in entries {
            if blocks.contains(&entry.author) {
                continue;
            }
            let mut row = json!({
                "message_id": hex::encode(entry.id), "author": entry.author,
                "seq": entry.seq, "received_at_ms": entry.received_at_ms,
            });
            // No control rows, hidden stubs, private labels, or identity of a retracting admin.
            if let Some(text) = entry.text {
                row["kind"] = json!("message");
                row["text"] = json!(text);
                row["can_retract"] =
                    json!(reader.member && (reader.admin || entry.author == owner));
                // Absent means history was pruned or is not available, never "all delivered".
                if let Some(members) = delivery.remove(&entry.id) {
                    row["deliveries"] = members;
                }
            } else {
                row["kind"] = json!("retracted");
            }
            if own_chat && entry.earlier {
                row["earlier"] = json!(true);
            }
            rows.push(row);
        }
        if single {
            return rows.pop().context("message unavailable");
        }
        let mut reply = json!({"messages": rows, "next_start": next});
        if let Some((last_arrived, earlier, gaps, incoming)) = arrivals {
            if !gaps.is_empty() {
                reply["return_gaps"] = json!(gaps);
            }
            if let Some(id) = last_arrived {
                reply["last_arrived"] = json!(hex::encode(id));
            }
            if let Some(ids) = earlier {
                reply["earlier"] = json!(ids.len());
                // So that the chat can tell which of them it showed are still counted.
                let ids: Vec<String> = ids.iter().map(hex::encode).collect();
                reply["earlier_ids"] = json!(ids);
            }
            if let Some(ids) = incoming {
                // D-141: built-in chat only, start == 0 only, from the same snapshot as `messages`.
                let ids: Vec<String> = ids.iter().map(hex::encode).collect();
                reply["incoming"] = json!(ids);
            }
        }
        Ok(reply)
    }

    /// Keep the same page direction as chat history. The owner projection includes
    /// private delivery diagnostics, so only construct the app's fields here.
    fn app_chat_outbox(&self, group: NodeId, start: usize) -> Value {
        let boxes = self.groupmsg.outboxes.lock().unwrap();
        let records = boxes.get(group).map_or(&[][..], |outbox| outbox.records());
        let end = records.len().saturating_sub(start);
        let first = end.saturating_sub(OUTBOX_PAGE);
        let next = (first > 0).then(|| start + OUTBOX_PAGE);
        let page: Vec<_> = records[first..end]
            .iter()
            .map(|record| {
                let first_flight: Vec<_> = record
                    .deliveries
                    .iter()
                    .filter_map(|copy| {
                        // Only report a recorded first flight. Absence is not a security guarantee.
                        let flight = copy.first_flight.as_deref()?;
                        matches!(flight, "hello" | "fallback")
                            .then(|| json!({"member": copy.recipient, "first_flight": flight}))
                    })
                    .collect();
                json!({
                    "message_id":hex::encode(record.message), "kind":record.kind,
                    "seq":record.seq, "created_at_ms":record.created_at_ms,
                    "expires_at_ms":record.expires_at_ms, "fanout_copies":record.deliveries.len(),
                    "deliveries":app_deliveries(record, false), "first_flight_members":first_flight,
                })
            })
            .collect();
        json!({"records":page, "next_start":next})
    }

    /// An app can lose its grant at any wait. Keep the send lock through the
    /// blocking job even if the caller disconnects. The job already holds the
    /// group transaction, so no leave, incoming retract or other membership
    /// change can land between the final checks, the signature and the enqueue.
    pub(super) async fn app_group_post(
        self: &Arc<Self>,
        caller: GroupCaller,
        group: NodeId,
        post: ChatPost,
        lifetime_ms: Option<u64>,
        hops: Option<u8>,
    ) -> Result<Value> {
        let channel = self.authenticate_groups(&caller)?;
        let owner = self.identity.id();
        self.groups.app_group_admin(group, owner, &channel).await?;
        let budget = gob::DeliveryBudget::new(lifetime_ms, hops)?;
        match &caller {
            // Android serializes JNI calls behind one bridge, so a host call
            // never waits here: it would hold link events, reads and Stop for
            // the whole collection. The built-in chat gets a deferral and polls
            // `group_reach`; another app gets NUMBER_WAIT from the signing gate
            // at once, as before, and the check still starts.
            GroupCaller::Host { own_chat, .. } => {
                if self.groups.unchecked_rejoin(group, owner).is_some() {
                    self.request_number_check(group);
                    if *own_chat && self.checking_numbers(group) {
                        return Ok(json!({"queued":false,"deferred":"checking_numbers"}));
                    }
                }
            }
            GroupCaller::Pass(_) => self.wait_for_numbers(group).await?,
        }
        let commit = Arc::clone(&self.groupmsg.send_commit).lock_owned().await;
        self.authenticate_groups(&caller)?;
        ensure!(
            self.repair_before_send(group).await?,
            "group unavailable to this app"
        );
        let state = Arc::clone(self);
        // The built-in chat splits a long text (0.3.23); another app keeps the 512-byte limit.
        let own_chat = matches!(caller, GroupCaller::Host { own_chat: true, .. });
        self.groups
            .signing_job(
                Arc::clone(&self.identity),
                group,
                move |store, env, path| {
                    let _commit = commit;
                    state.with_groups_grant(&caller, |grant| {
                        ensure!(grant.channel == &channel, APP_NO_GROUPS_PERMISSION);
                        let admin = state.groups.checked_app_group(group, owner, &channel)?;
                        let finish = |saved: &Saved, kind: OutKind| -> Result<Value> {
                            let result = state.enqueue_locked(group, saved, kind);
                            let queued = state.complete_group_send(group, saved, result, true)?;
                            let skipped_keys: Vec<_> = queued
                                .skipped
                                .iter()
                                .filter(|skip| skip.reason == gob::Skip::KeyNotApproved)
                                .map(|skip| skip.recipient)
                                .collect();
                            // First flights are recorded only when the worker seals a copy.
                            Ok(json!({
                                "queued":true, "msg_id":hex::encode(saved.id), "seq":saved.seq,
                                "fanout_copies":queued.fanout, "skipped_count":queued.skipped.len(),
                                "skipped_pending_keys":skipped_keys, "first_flight_members":[],
                            }))
                        };
                        match post {
                            ChatPost::Text(text) => {
                                let ranges =
                                    if own_chat && text.len() > pathweft_core::MAX_TEXT_BYTES {
                                        crate::text_split::split_ranges(&text)?
                                    } else {
                                        vec![(0, text.len())]
                                    };
                                let parts: Vec<String> = ranges
                                    .iter()
                                    .map(|(start, end)| text[*start..*end].to_owned())
                                    .collect();
                                let count = parts.len();
                                if count > 1 {
                                    // Room for every part before the first part is signed:
                                    // delivered records are removed first.
                                    state.make_group_room(group, count)?;
                                    state.with_boxes(|boxes| boxes.room_for(group, count))?;
                                }
                                let mut last: Option<Value> = None;
                                let mut ids: Vec<Value> = Vec::new();
                                for part in &parts {
                                    pathweft_core::group::check_text(part)?;
                                }
                                state.reserve_group_slot(group)?;
                                // All parts are signed and saved in one write (second review
                                // N3): a signing failure saves none and is a plain error, so
                                // retrying doubles nothing. Once saved, every part counts as
                                // sent (the repair queues any `finish` did not reach), so a
                                // queue failure answers ok with `partial` = the whole count
                                // and no `rest`.
                                let saveds = match store.send_texts(path, env, &parts, budget)? {
                                    Many::Saved(saveds) => saveds,
                                    Many::Deferred(deferred) => {
                                        return Ok(
                                            match state.saved_group_item(
                                                group,
                                                Sent::Deferred(deferred),
                                                true,
                                            ) {
                                                Err(reply) => reply,
                                                Ok(_) => Value::Null,
                                            },
                                        );
                                    }
                                    Many::Refused(refused) => {
                                        return Ok(
                                            match state.saved_group_item(
                                                group,
                                                Sent::Refused(refused),
                                                true,
                                            ) {
                                                Err(reply) => reply,
                                                Ok(_) => Value::Null,
                                            },
                                        );
                                    }
                                };
                                let all_ids: Vec<Value> = saveds
                                    .iter()
                                    .map(|saved| json!(hex::encode(saved.id)))
                                    .collect();
                                for saved in &saveds {
                                    let reply = match finish(saved, OutKind::Message) {
                                        Ok(reply) => reply,
                                        Err(error) if count == 1 => return Err(error),
                                        Err(error) => {
                                            return Ok(Self::partial_group_reply(
                                                last.as_ref(),
                                                count,
                                                count,
                                                "",
                                                all_ids,
                                                Some(error.to_string()),
                                            ));
                                        }
                                    };
                                    ids.push(json!(hex::encode(saved.id)));
                                    last = Some(reply);
                                }
                                let mut returned = last.unwrap_or(Value::Null);
                                if count > 1 {
                                    returned["parts"] = json!(count);
                                    returned["message_ids"] = json!(ids);
                                }
                                Ok(returned)
                            }
                            ChatPost::Retract(id) => {
                                let target = parse_message_id(&id)?;
                                let blocks = state.blocks.lock().unwrap();
                                let author = store
                                    .visible_target_author(target, &blocks.list())
                                    .context("message unavailable")?;
                                ensure!(
                                    author == owner || admin,
                                    "not authorized to retract this message"
                                );
                                state.reserve_group_slot(group)?;
                                let sent = store.retract_with_budget(path, env, target, budget)?;
                                let saved = match state.saved_group_item(group, sent, true) {
                                    Ok(saved) => saved,
                                    Err(reply) => return Ok(reply),
                                };
                                finish(&saved, OutKind::Retract)
                            }
                        }
                    })
                },
            )
            .await
    }

    /// The one shape of a partly sent long group text: a part stands saved (the repair
    /// queues it), so the answer stays ok with how many stand, the whole count, the exact
    /// unsent suffix as the draft, and the saved ids. Sending again can then never double
    /// a saved part (second review: written three times, now once).
    fn partial_group_reply(
        base: Option<&Value>,
        done: usize,
        count: usize,
        rest: &str,
        ids: Vec<Value>,
        error: Option<String>,
    ) -> Value {
        let mut partial = match base {
            Some(value) if value.is_object() => value.clone(),
            _ => json!({}),
        };
        partial["partial"] = json!(done);
        partial["parts"] = json!(count);
        partial["rest"] = json!(rest);
        if let Some(error) = error {
            partial["error"] = json!(error);
        }
        partial["message_ids"] = json!(ids);
        partial
    }

    pub(super) async fn group_message_send(
        &self,
        group: NodeId,
        text: String,
        lifetime_ms: Option<u64>,
        hops: Option<u8>,
    ) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let budget = gob::DeliveryBudget::new(lifetime_ms, hops)?;
        self.wait_for_numbers(group).await?;
        // The owner's text over one ordinary message goes as several ordinary messages, signed
        // and queued in order under this one send lock (0.3.23).
        let ranges = if text.len() > pathweft_core::MAX_TEXT_BYTES {
            crate::text_split::split_ranges(&text)?
        } else {
            vec![(0, text.len())]
        };
        let parts: Vec<String> = ranges
            .iter()
            .map(|(start, end)| text[*start..*end].to_owned())
            .collect();
        let count = parts.len();
        // One send commit at a time. Room first: a full outbox spends no sequence number and
        // writes nothing, and nothing else can take the place between this check and the
        // record below.
        let _commit = self.groupmsg.send_commit.lock().await;
        let repaired = self.begin_group_send(group).await?;
        if count > 1 {
            // Room for every part before the first part is signed: delivered records are
            // removed first, so a refusal saves none.
            self.make_group_room(group, count)?;
            self.with_boxes(|boxes| boxes.room_for(group, count))?;
        }
        // All parts are signed and saved in one job and one write (second review N3): a
        // signing failure saves none and is a plain error, so retrying doubles nothing. Once
        // saved, every part counts as sent (the repair queues any the loop below did not
        // reach), so a queue failure answers ok with `partial` = the whole count and no
        // `rest`: sending again must never double a saved part.
        let many = self
            .groups
            .signing_job(
                Arc::clone(&self.identity),
                group,
                move |store, env, path| store.send_texts(path, env, &parts, budget),
            )
            .await?;
        let saveds = match many {
            Many::Saved(saveds) => saveds,
            Many::Deferred(deferred) => {
                return self
                    .finish_group_send(group, Sent::Deferred(deferred), OutKind::Message, repaired)
                    .await;
            }
            Many::Refused(refused) => {
                return self
                    .finish_group_send(group, Sent::Refused(refused), OutKind::Message, repaired)
                    .await;
            }
        };
        let all_ids: Vec<Value> = saveds
            .iter()
            .map(|saved| json!(hex::encode(saved.id)))
            .collect();
        let mut replies: Vec<Value> = Vec::with_capacity(count);
        for saved in saveds {
            match self
                .finish_group_send(group, Sent::Saved(saved), OutKind::Message, repaired)
                .await
            {
                Ok(reply) => replies.push(reply),
                Err(error) if count == 1 => return Err(error),
                Err(error) => {
                    // Every part stands saved; the repair queues the rest. Nothing is left
                    // to send again, so there is no draft text.
                    return Ok(Self::partial_group_reply(
                        replies.last(),
                        count,
                        count,
                        "",
                        all_ids,
                        Some(error.to_string()),
                    ));
                }
            }
        }
        let mut returned = replies.pop().unwrap_or(Value::Null);
        if count > 1 {
            let mut ids: Vec<Value> = replies
                .iter()
                .map(|reply| reply["message_id"].clone())
                .collect();
            ids.push(returned["message_id"].clone());
            returned["parts"] = json!(count);
            returned["message_ids"] = json!(ids);
        }
        Ok(returned)
    }

    pub(super) async fn group_message_retract(
        &self,
        group: NodeId,
        target: &str,
        lifetime_ms: Option<u64>,
        hops: Option<u8>,
        from_app: bool,
    ) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let target: MessageId = parse_message_id(target)?;
        let budget = gob::DeliveryBudget::new(lifetime_ms, hops)?;
        self.wait_for_numbers(group).await?;
        let _commit = self.groupmsg.send_commit.lock().await;
        let repaired = self.begin_group_send(group).await?;
        let blocked = from_app.then(|| self.blocks.lock().unwrap().list());
        let sent = self
            .groups
            .signing_job(
                Arc::clone(&self.identity),
                group,
                move |store, env, path| {
                    if let Some(blocked) = blocked {
                        ensure!(
                            store.visible_target_author(target, &blocked).is_some(),
                            "message unavailable"
                        );
                    }
                    store.retract_with_budget(path, env, target, budget)
                },
            )
            .await?;
        self.finish_group_send(group, sent, OutKind::Retract, repaired)
            .await
    }

    async fn finish_group_send(
        &self,
        group: NodeId,
        sent: Sent,
        kind: OutKind,
        repaired: bool,
    ) -> Result<Value> {
        let saved = match self.saved_group_item(group, sent, repaired) {
            Ok(saved) => saved,
            Err(reply) => return Ok(reply),
        };
        let result = self.queue_group_item(group, &saved, kind).await;
        let queued = self.complete_group_send(group, &saved, result, repaired)?;
        Ok(json!({
            "queued": true,
            "message_id": hex::encode(saved.id),
            "seq": saved.seq,
            "fanout_copies": queued.fanout,
            "skipped": queued.skipped.iter().map(skip_row).collect::<Vec<_>>(),
        }))
    }

    fn saved_group_item(&self, group: NodeId, sent: Sent, repaired: bool) -> Result<Saved, Value> {
        let reply = match sent {
            Sent::Saved(saved) => return Ok(saved),
            Sent::Deferred(why) => json!({"queued": false, "deferred": deferral_name(&why)}),
            Sent::Refused(why) => json!({"queued": false, "refused": refusal_name(&why)}),
        };
        // Nothing was saved: the repair that ran before the send still holds.
        if repaired {
            self.mark_reconciled(group);
        }
        Err(reply)
    }

    fn complete_group_send(
        &self,
        group: NodeId,
        saved: &Saved,
        result: Result<gob::Queued>,
        repaired: bool,
    ) -> Result<gob::Queued> {
        let queued = match result {
            Ok(queued) => queued,
            Err(error) => {
                // The item is signed and saved but has no record. Ask the restart repair to run
                // again (it queues what the store holds above the outbox's mark) and tell the
                // owner what happened.
                self.groupmsg.reconciled.lock().unwrap().remove(&group);
                *self.groupmsg.last_scan.lock().unwrap() = None;
                self.groupmsg.wake.notify_one();
                bail!(
                    "the message {} was saved but could not be queued for delivery ({error}); \
                     it is queued again as soon as the outbox has room, or after a restart",
                    hex::encode(saved.id)
                );
            }
        };
        if repaired {
            self.mark_reconciled(group);
        }
        {
            let mut commits = self.groupmsg.committed_numbers.lock().unwrap();
            commits.retain(|(id, _)| *id != group);
            commits.push_back((group, saved.seq));
            if commits.len() > crate::groups::admission::MAX_MESSAGE_NOTES {
                commits.pop_front();
            }
        }
        self.catchup_evidence_changed(group);
        self.groupmsg.wake.notify_one();
        Ok(queued)
    }

    /// Everything the store holds for `group` is queued (called under the send lock).
    fn mark_reconciled(&self, group: NodeId) {
        self.groupmsg.reconciled.lock().unwrap().insert(group);
    }

    /// Snapshot the eligible members at this moment and queue the record. A group the owner is
    /// no longer a member of queues nothing and says so.
    async fn queue_group_item(
        &self,
        group: NodeId,
        saved: &Saved,
        kind: OutKind,
    ) -> Result<gob::Queued> {
        // An admin could have retracted the message since the save or restart scan.
        let _guard = self
            .groups
            .live_message_guard(
                self.identity.id(),
                group,
                (kind == OutKind::Message).then_some(saved.id),
            )
            .await?;
        self.enqueue_locked(group, saved, kind)
    }

    /// Called under the send and group transaction locks, with a freshly
    /// committed item or one just checked by live_message_guard.
    fn enqueue_locked(&self, group: NodeId, saved: &Saved, kind: OutKind) -> Result<gob::Queued> {
        let snapshot = {
            let contacts = self.contacts.read().unwrap();
            let group_only = if !self.protected_links {
                Err(gob::Skip::NeedsProtectedLinks)
            } else if self.sessions.is_none() {
                Err(gob::Skip::NeedsForwardSecrecy)
            } else {
                Ok(())
            };
            self.groups
                .send_snapshot(group, self.identity.id(), &contacts, group_only)
        };
        let (recipients, skipped) = snapshot.unwrap_or_default();
        #[cfg(test)]
        if self
            .groupmsg
            .fail_enqueue_skip
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            // Let this enqueue pass; a later one fails for the test.
        } else if self
            .groupmsg
            .fail_enqueue
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            bail!("injected enqueue failure");
        }
        // Repairs use the original start, even if the lifetime has already
        // elapsed. The worker expires the row before selecting any live work.
        let started = if saved.received_at_ms == 0 {
            outbox::now_ms()?
        } else {
            saved.received_at_ms
        };
        self.with_boxes(|boxes| {
            boxes.enqueue(
                &self.identity,
                group,
                saved.id,
                saved.seq,
                kind,
                &saved.wire,
                &recipients,
                skipped,
                saved.delivery.hops,
                saved.delivery.lifetime_ms,
                started,
            )
        })
    }

    /// The restart repair of the send commit: own items the message store holds above the outbox
    /// file's mark are queued now, with a fresh snapshot (a restart cannot know the old one).
    /// Takes the send commit lock, so it never sees an item whose own send has not queued it yet.
    /// A group that could not be repaired completely is looked at again later.
    async fn reconcile_group_outbox(&self, group: NodeId) {
        if !self.groups.knows_group(group) {
            return;
        }
        let _commit = self.groupmsg.send_commit.lock().await;
        self.reconcile_group_locked(group).await;
    }

    /// The repair itself; the caller holds the send commit lock. `Done` when every own item the
    /// store holds is queued; `Full` when the next item has no place in the outbox yet (asked
    /// before the item is queued, so the cause is exact); `Failed` for any other stop. Either
    /// stop leaves the group marked for another try.
    async fn reconcile_group_locked(&self, group: NodeId) -> Repair {
        #[cfg(test)]
        if self.groupmsg.no_store_repair.load(Ordering::Relaxed) {
            return Repair::Done;
        }
        #[cfg(test)]
        if self
            .groupmsg
            .fail_repair
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Repair::Failed;
        }
        let forgotten = self.groups.admission.message_note(group);
        let after = self
            .groupmsg
            .outboxes
            .lock()
            .unwrap()
            .seed_enqueued_through(group, forgotten);
        let Ok(items) = self
            .groups
            .message_own_items_after(Arc::clone(&self.identity), group, after)
            .await
        else {
            self.groupmsg.reconciled.lock().unwrap().remove(&group);
            return Repair::Failed;
        };
        for item in items {
            let queued = self
                .groupmsg
                .outboxes
                .lock()
                .unwrap()
                .get(group)
                .is_some_and(|outbox| outbox.record(&item.id).is_some());
            if queued {
                // Already queued (with the owner's own hops and lifetime): nothing to repair.
                continue;
            }
            if self.with_boxes(|boxes| boxes.room(group)).is_err() {
                self.groupmsg.reconciled.lock().unwrap().remove(&group);
                return Repair::Full;
            }
            let saved = Saved {
                id: item.id,
                fingerprint: [0; 16],
                seq: item.seq,
                wire: item.wire,
                received_at_ms: item.received_at_ms,
                delivery: item.delivery,
            };
            let kind = if item.retract {
                OutKind::Retract
            } else {
                OutKind::Message
            };
            if self.queue_group_item(group, &saved, kind).await.is_ok() {
                self.emit(
                    "group_message_requeued",
                    json!({"group": group, "message_id": hex::encode(item.id)}),
                );
            } else {
                // Stop at the first item that cannot be queued: the file's mark only moves up,
                // so a later item must not pass an earlier one. Try again later.
                self.groupmsg.reconciled.lock().unwrap().remove(&group);
                return Repair::Failed;
            }
        }
        Repair::Done
    }

    pub(super) async fn group_message_list(&self, group: NodeId, start: usize) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let entries = self
            .groups
            .message_entries(Arc::clone(&self.identity), group)
            .await?;
        let total = entries.len();
        let rows: Vec<Value> = entries
            .iter()
            .skip(start)
            .take(MESSAGE_PAGE)
            .map(entry_row)
            .collect();
        let next = (start + MESSAGE_PAGE < total).then_some(start + MESSAGE_PAGE);
        Ok(json!({"group": group, "total": total, "messages": rows, "next_start": next}))
    }

    pub(super) fn group_message_outbox(
        &self,
        group: Option<NodeId>,
        start: usize,
    ) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        // The pinned contacts are read before the outbox lock is taken, never while holding it.
        let pinned: HashSet<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
        let boxes = self.groupmsg.outboxes.lock().unwrap();
        let mut rows = Vec::new();
        let groups = match group {
            Some(group) => vec![group],
            None => boxes.groups(),
        };
        for group in groups {
            let Some(outbox) = boxes.get(group) else {
                continue;
            };
            for record in outbox.records() {
                rows.push(record_row(group, record, &pinned));
            }
        }
        let total = rows.len();
        let page: Vec<Value> = rows.into_iter().skip(start).take(OUTBOX_PAGE).collect();
        let next = (start + OUTBOX_PAGE < total).then_some(start + OUTBOX_PAGE);
        Ok(json!({"total": total, "records": page, "next_start": next}))
    }

    /// Local text removal uses the same group transaction as intake, catch-up
    /// and final live-write admission. It needs no new sequence number or
    /// signing permission, including while a rejoin number check is pending.
    pub(super) async fn group_forget_text(
        self: &Arc<Self>,
        caller: Option<GroupCaller>,
        group: NodeId,
        message: &str,
    ) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let owner = self.identity.id();
        if let Some(caller) = &caller {
            let channel = self.authenticate_groups(caller)?;
            self.groups.app_group_admin(group, owner, &channel).await?;
        }
        let id = parse_message_id(message)?;
        let state = Arc::clone(self);
        self.groups
            .message_job(
                Arc::clone(&self.identity),
                group,
                || false,
                move |store, env, path| {
                    if let Some(caller) = caller {
                        state.with_groups_grant(&caller, |grant| {
                            state
                                .groups
                                .checked_app_group(group, owner, grant.channel)?;
                            let blocks = state.blocks.lock().unwrap();
                            store.forget_text(path, env.clock, id, &blocks.list())
                        })?;
                    } else {
                        store.forget_text(path, env.clock, id, &[])?;
                    }
                    state.catchup_evidence_changed(group);
                    state.groupmsg.wake.notify_one();
                    Ok(json!({"forgotten": true}))
                },
            )
            .await
    }

    /// Android reported this app uninstalled (D-17). Erase the stored text of its groups and stop
    /// its waiting copies. Signed headers, retractions, membership and the person's place stay,
    /// so every group still works and can be left in Pathweft.
    ///
    /// Every group is tried. A save that failed is an error, and the host asks again. A file that
    /// cannot be read is only counted: asking again would not help, and the host would repeat the
    /// erasure until it hits the text of a later installation of the same app.
    pub(super) async fn group_forget_app(self: &Arc<Self>, channel: &AppChannel) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let owner = self.identity.id();
        let (groups, mut unreadable) = self.groups.channel_groups(owner, channel).await?;
        let (mut erased, mut failed) = (0, None);
        for &group in &groups {
            let result = self
                .groups
                .message_job(
                    Arc::clone(&self.identity),
                    group,
                    || false,
                    |store, env, path| store.forget_all_text(path, env.clock),
                )
                .await;
            match result {
                Ok(count) => erased += count,
                Err(_) if self.groups.message_history_unreadable(owner, group).await => {
                    // The waiting copies have their own file, with the same text.
                    match self.groups.suppress_waiting_text(group).await {
                        Ok(()) => unreadable += 1,
                        Err(error) => failed = Some(error),
                    }
                }
                Err(error) => failed = Some(error),
            }
            self.catchup_evidence_changed(group);
        }
        self.groupmsg.wake.notify_one();
        if let Some(error) = failed {
            return Err(error.context("could not erase the text of every group of this app"));
        }
        Ok(
            json!({"channel":channel,"groups":groups.len(),"erased":erased,
            "unreadable":unreadable}),
        )
    }

    pub(super) async fn app_group_outbox_edit(
        &self,
        caller: GroupCaller,
        group: NodeId,
        message: &str,
        edit: OutboxEdit,
    ) -> Result<Value> {
        let channel = self.authenticate_groups(&caller)?;
        self.groups
            .with_app_group(group, self.identity.id(), &channel, || {
                // Group transaction, then registry, then outbox. No registry
                // guard is held while we wait for membership work to finish.
                self.with_groups_grant(&caller, |grant| {
                    ensure!(grant.channel == &channel, APP_NO_GROUPS_PERMISSION);
                    match edit {
                        OutboxEdit::Cancel => self.group_message_cancel(group, message),
                        OutboxEdit::Forget => self.group_outbox_forget(group, message),
                    }
                })
            })
            .await
    }

    pub(super) fn group_message_cancel(&self, group: NodeId, message: &str) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let message = parse_message_id(message)?;
        let count = self.with_boxes(|boxes| boxes.cancel(group, &message))?;
        // A cancelled copy that held a sealed packet frees its place in the window.
        self.groupmsg.wake.notify_one();
        Ok(json!({"cancelled": count}))
    }

    pub(super) fn group_outbox_forget(&self, group: NodeId, message: &str) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let message = parse_message_id(message)?;
        self.with_boxes(|boxes| boxes.forget(group, &message))?;
        self.groupmsg.wake.notify_one();
        Ok(json!({"forgotten": true}))
    }

    // ---- sending: the worker ----

    pub(super) async fn group_message_worker(self: Arc<Self>) {
        if self.public_relay {
            return std::future::pending().await;
        }
        loop {
            let wake = self.groupmsg.wake.notified();
            self.group_message_pass().await;
            let now = outbox::now_ms().unwrap_or(0);
            let due = self.groupmsg.outboxes.lock().unwrap().next_due(now);
            let outbox_wait =
                due.map(|at| Duration::from_millis(at.saturating_sub(now).clamp(50, 5_000)));
            match outbox_wait {
                Some(wait) => {
                    tokio::select! { _ = sleep(wait) => {}, _ = wake => {} }
                }
                // Nothing is due: every row waits for a place in a full window or for its
                // lifetime to end. A freed place, a new record or a receipt wakes the worker.
                None => {
                    tokio::select! { _ = sleep(Duration::from_secs(60)) => {}, _ = wake => {} }
                }
            }
        }
    }

    /// One pass: repair, time, then the next pieces of work, round-robin. The clock is read for
    /// every work item, so a long item cannot make the next one act on a stale time.
    pub(super) async fn group_message_pass(&self) {
        self.release_lost_proofs();
        if self.scan_due() {
            for group in self.groups_with_messages().await {
                let first = self.groupmsg.reconciled.lock().unwrap().insert(group);
                if first {
                    self.reconcile_group_outbox(group).await;
                }
            }
        }
        for _ in 0..PASS_LIMIT {
            let Ok(now) = outbox::now_ms() else {
                return;
            };
            let work = self.with_boxes(|boxes| {
                // Repair can have just queued an item whose original deadline
                // is past. Never select an expired copy if its save failed.
                boxes.tick(now).ok()?;
                boxes.next_work(now)
            });
            let Some(work) = work else {
                break;
            };
            if let Err(error) = self.group_message_work(work, now).await {
                self.emit(
                    "group_message_error",
                    json!({"group": work.group, "error": error.to_string()}),
                );
            }
        }
    }

    /// Is it time to look at the folder of message stores again?
    fn scan_due(&self) -> bool {
        let mut last = self.groupmsg.last_scan.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < SCAN_INTERVAL) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    /// The groups the node holds a message store for (a send needs one). The folder is read on a
    /// blocking thread, not on the executor.
    async fn groups_with_messages(&self) -> Vec<NodeId> {
        let Ok(directory) = crate::groups::messages_api::directory(&self.control_socket) else {
            return Vec::new();
        };
        tokio::task::spawn_blocking(move || {
            crate::groups::messages_api::stored_groups(&directory).unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    pub(super) async fn group_message_work(&self, work: Work, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            phase,
        } = work;
        // Which path serves this member now, asked every time: a member can change between a
        // pinned contact and a group-only member while a row is live (the path is chosen again at
        // each seal; a packet sealed for the other path is given back and sealed again).
        let key = match self.eligibility(group, recipient) {
            Eligible::Contact(key) => key,
            Eligible::Scoped(key) => return self.scoped_message_work(work, key, now).await,
            // A removal, a block or a key refusal stops all future writes, retries of transmitted
            // copies included (GM-R14). A blocked pinned contact never ends here (D-42): the
            // contact path does not ask the block list.
            Eligible::End(reason) => {
                self.end_member_rows(group, recipient, reason);
                return Ok(());
            }
            Eligible::Wait(reason) => {
                // A sealed group-only copy must not hold a place in the window while it cannot
                // be sent: give it back (no ratchet step is spent).
                self.release_scoped_packets(group, recipient);
                self.with_boxes(|boxes| boxes.wait(group, &message, recipient, reason, now))?;
                return Ok(());
            }
        };
        // A packet sealed for the group-only path has no use on the contact path.
        let sealed_via = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient))
                .and_then(|row| row.packet.is_some().then_some(row.path))
        };
        if sealed_via == Some(Via::Scoped) {
            self.with_boxes(|boxes| boxes.reseal_now(group, &message, recipient))?;
            self.groupmsg.wake.notify_one();
            return Ok(());
        }
        // Unknown support leaves the copy queued and unsealed (GM-R7).
        let internet = self.internet_group(group, recipient);
        if !internet && !self.groupmsg.supports(recipient) {
            self.send_capability_probe(key, recipient).await;
            self.with_boxes(|boxes| {
                boxes.wait_without_support(
                    group,
                    &message,
                    recipient,
                    Reason::CapabilityUnknown,
                    now,
                )
            })?;
            return Ok(());
        }
        if internet && matches!(phase, Phase::Recover) && !self.local_group_route(recipient) {
            return self.with_boxes(|boxes| boxes.wait_for_local_route(work, now));
        }
        match phase {
            Phase::Seal => self.group_copy_seal_and_write(work, key, now).await,
            Phase::Write => self.group_copy_write(work, key, now).await,
            Phase::Recover => self.group_copy_recover(work, key, now).await,
        }
    }

    /// Step R2: ask again even when the peer's version is already known, because its proof may
    /// be stale (the peer may have gone back to an older app since). Same nearby-only rule as
    /// `send_capability_probe`.
    /// Returns whether a probe was handed to a link.
    pub(super) async fn send_capability_reprobe(&self, key: PublicKey, peer: NodeId) -> bool {
        if let Some(rt) = &self.discovery {
            let configured = self.router.lock().unwrap().next_hop(&peer).is_some();
            if !configured
                && self.links.group_adapter(peer).is_none()
                && !rt.engine.lock().unwrap().has_route(peer)
            {
                self.discover(Input::Want { destination: peer }).await;
                return false;
            }
        }
        let Some(challenge) = self.groupmsg.reprobe(peer) else {
            return false;
        };
        let Ok(mut packet) = self.identity.seal(
            key,
            Payload::GroupMsgCapability(GroupMessageCapability {
                version: self.groupmsg.announced(),
                challenge,
                response: false,
            }),
        ) else {
            return false;
        };
        packet.remaining_hops = pathweft_core::DEFAULT_HOPS;
        let written = AtomicBool::new(false);
        self.group_copy_transmit(&packet, &written).await.is_ok()
    }

    pub(super) async fn send_capability_probe(&self, key: PublicKey, peer: NodeId) {
        // Two invitees may never have spoken to each other. If the first attempt
        // can only start discovery, don't spend the peer's 12-second probe slot
        // on a challenge that never leaves this device.
        if let Some(rt) = &self.discovery {
            let configured = self.router.lock().unwrap().next_hop(&peer).is_some();
            if !configured
                && self.links.group_adapter(peer).is_none()
                && !rt.engine.lock().unwrap().has_route(peer)
            {
                self.discover(Input::Want { destination: peer }).await;
                return;
            }
        }
        let Some(challenge) = self.groupmsg.probe(peer) else {
            return;
        };
        let Ok(mut packet) = self.identity.seal(
            key,
            Payload::GroupMsgCapability(GroupMessageCapability {
                version: self.groupmsg.announced(),
                challenge,
                response: false,
            }),
        ) else {
            return;
        };
        packet.remaining_hops = pathweft_core::DEFAULT_HOPS;
        let written = AtomicBool::new(false);
        let _ = self.group_copy_transmit(&packet, &written).await;
    }

    /// Both paths hold the transaction guard from this read through the seal,
    /// so a retract cannot be missed while awaiting a session or saving its step.
    fn live_copy_wire(&self, work: Work) -> Result<Option<(Vec<u8>, u8, Uuid)>> {
        let boxes = self.groupmsg.outboxes.lock().unwrap();
        let Some(record) = boxes
            .get(work.group)
            .and_then(|outbox| outbox.record(&work.message))
        else {
            return Ok(None);
        };
        let Some(row) = record
            .row(work.recipient)
            .filter(|row| !row.state.terminal())
        else {
            return Ok(None);
        };
        Ok(Some((
            record.wire(&self.identity, work.group)?,
            record.hops,
            row.delivery_id,
        )))
    }

    async fn group_copy_seal_and_write(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        // Reserve the place in the window and the room in the file BEFORE the ratchet advances:
        // a step is never spent for a packet that cannot be kept. This is the one entry for a
        // first seal, a seal after a release and a seal after a proven-unwritten failure.
        match self.with_boxes(|boxes| boxes.reserve_seal(group, &message, recipient)) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(error) => {
                self.with_boxes(|boxes| {
                    boxes.wait(group, &message, recipient, Reason::Refused, now)
                })?;
                return Err(error);
            }
        }
        let _slot = SealSlot {
            node: self,
            group,
            message,
            recipient,
        };
        match self.seal_group_copy(work, key).await {
            Ok(true) => {
                #[cfg(test)]
                self.pause_after_group_seal().await;
                self.group_copy_write(work, key, now).await
            }
            Ok(false) => Ok(()),
            Err(error) => {
                let reason = if error
                    .downcast_ref::<SessionError>()
                    .is_some_and(|error| matches!(error, SessionError::SessionFull))
                {
                    Reason::SessionFull
                } else {
                    Reason::Refused
                };
                if error.downcast_ref::<StepSpent>().is_some() {
                    // The ratchet step is gone: count it against the row's reseal cap and
                    // pause it on the slow schedule, so the 12-step bound per row holds.
                    self.with_boxes(|boxes| boxes.seal_failed(group, &message, recipient, now))?;
                } else {
                    self.with_boxes(|boxes| boxes.wait(group, &message, recipient, reason, now))?;
                }
                Ok(())
            }
        }
    }

    /// Seal one copy and save it in the group outbox while the contact's lock is held, so a
    /// session reset cannot miss the row when it re-encrypts. Returns whether a packet was saved.
    async fn seal_group_copy(&self, work: Work, key: PublicKey) -> Result<bool> {
        let Work {
            group, recipient, ..
        } = work;
        let session = match &self.sessions {
            Some(store) => Some((store, store.lock(recipient).await?)),
            None => None,
        };
        let _transaction = self
            .groups
            .live_message_guard(self.identity.id(), group, None)
            .await?;
        let Some((wire, hops, delivery)) = self.live_copy_wire(work)? else {
            return Ok(false);
        };
        if !self.groupmsg.supports(recipient) && !self.internet_group(group, recipient) {
            self.with_boxes(|boxes| {
                boxes.wait(
                    group,
                    &work.message,
                    recipient,
                    Reason::CapabilityUnknown,
                    outbox::now_ms()?,
                )
            })?;
            return Ok(false);
        }
        let copy = GroupMessageCopy::new(delivery, group, &wire)?;
        let payload = Payload::GroupMsg(copy);
        let mut sealed = None;
        let mut held_guard = None;
        if let Some((sessions, guard)) = session {
            self.group_copy_allowed(group, recipient)?;
            if sessions.peer_speaks_locked(&guard)? {
                let inner = Inner::from_payload(delivery, &payload)
                    .context("a group copy has a secure form")?;
                let plaintext = inner.to_bytes()?;
                let now_ms = self.session_now_ms()?;
                let started =
                    self.ensure_session_locked(sessions, &guard, recipient, key, now_ms)?;
                let secure = match sessions.encrypt_locked(&guard, &plaintext) {
                    Ok(secure) => secure,
                    Err(error) => {
                        if matches!(
                            error.downcast_ref::<SessionError>(),
                            Some(SessionError::SessionFull)
                        ) {
                            self.counters.session_full.fetch_add(1, Ordering::Relaxed);
                            self.emit("session_full", json!({"contact": recipient}));
                        }
                        return Err(error);
                    }
                };
                self.note_active_send(recipient, &secure);
                #[cfg(test)]
                self.groupmsg
                    .counters
                    .steps_spent
                    .fetch_add(1, Ordering::Relaxed);
                let mut packet = self
                    .identity
                    .seal(key, Payload::secure(&secure.header, &secure.ciphertext))
                    .map_err(|error| anyhow::Error::new(error).context(StepSpent))?;
                packet.remaining_hops = hops;
                self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
                sealed = Some(SealedCopy {
                    packet,
                    first_flight: started.map(|flight| {
                        serde_json::to_value(flight)
                            .ok()
                            .and_then(|value| value.as_str().map(str::to_owned))
                            .unwrap_or_default()
                    }),
                });
                held_guard = Some(guard);
            }
        }
        let sealed = match sealed {
            Some(sealed) => sealed,
            None => {
                self.group_copy_allowed(group, recipient)?;
                let mut packet = self.identity.seal(key, payload)?;
                packet.remaining_hops = hops;
                SealedCopy {
                    packet,
                    first_flight: None,
                }
            }
        };
        let saved = self.with_boxes(|boxes| {
            boxes.sealed(
                group,
                &work.message,
                recipient,
                sealed.packet,
                sealed.first_flight,
                Via::Contact,
            )
        });
        // A failure to keep a packet whose ratchet step is spent is marked (see `StepSpent`).
        let saved = if held_guard.is_some() {
            saved.map_err(|error| error.context(StepSpent))?
        } else {
            saved?
        };
        drop(held_guard);
        if saved {
            self.groupmsg
                .counters
                .sealed
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(saved)
    }

    async fn group_copy_write(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        let packet = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient))
                .and_then(|row| row.packet.clone())
        };
        let Some(packet) = packet else {
            return Ok(());
        };
        // Re-check just before the write: a removal or a key refusal that landed since the seal
        // stops this copy. A member whose path changed to group-only is not ineligible: the
        // contact-path packet is given back so the next pass seals it on the scoped path.
        if self.group_copy_allowed(group, recipient).ok() != Some(key) {
            if let Eligible::End(reason) = self.eligibility(group, recipient) {
                self.end_member_rows(group, recipient, reason);
            } else {
                self.with_boxes(|boxes| boxes.reseal_now(group, &message, recipient))?;
                self.groupmsg.wake.notify_one();
            }
            return Ok(());
        }
        let Some(before) =
            self.with_boxes(|boxes| boxes.begin_write(group, &message, recipient, now))?
        else {
            return Ok(());
        };
        let _ = key;
        let written = AtomicBool::new(false);
        let way = OnceLock::new();
        let result = self
            .transmit_group_packet_over(&packet, &written, Some((work, packet.id)), Some(&way))
            .await;
        // The clock again: the write may have taken a while (a connect timeout).
        let after = outbox::now_ms().unwrap_or(now);
        self.copy_left(work, &written, way.get().copied());
        match result {
            Ok(()) => {
                self.with_boxes(|boxes| boxes.write_done(group, &message, recipient));
                self.groupmsg
                    .counters
                    .written
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(reason)
                if !written.load(Ordering::SeqCst) && self.internet_group(group, recipient) =>
            {
                self.with_boxes(|boxes| boxes.hold_for_internet(work, before, reason, after))?;
                self.group_publication.notify_one();
                Ok(())
            }
            Err(reason) if !written.load(Ordering::SeqCst) => self.with_boxes(|boxes| {
                boxes.unwritten(group, &message, recipient, before, reason, after)
            }),
            Err(_) => {
                self.with_boxes(|boxes| boxes.failed_write(group, &message, recipient, after))
            }
        }
    }

    /// D-56: once a write of a copy may have sent a byte, remember how it left, the first time.
    /// Only a hint for the person: a save that fails here changes nothing else.
    pub(super) fn copy_left(&self, work: Work, written: &AtomicBool, left: Option<Left>) {
        if let Some(left) = left.filter(|_| written.load(Ordering::SeqCst)) {
            let (group, message, recipient) = (work.group, work.message, work.recipient);
            let _ = self.with_boxes(|boxes| boxes.note_left(group, &message, recipient, left));
        }
    }

    async fn group_copy_recover(&self, work: Work, key: PublicKey, now: u64) -> Result<()> {
        let Work {
            group,
            message,
            recipient,
            ..
        } = work;
        let row = {
            let boxes = self.groupmsg.outboxes.lock().unwrap();
            boxes
                .get(group)
                .and_then(|outbox| outbox.record(&message))
                .and_then(|record| record.row(recipient).map(|row| (row.clone(), record.hops)))
        };
        let Some((row, hops)) = row else {
            return Ok(());
        };
        // A row without a packet is a seal (with its own window check), never a recovery.
        let Some(packet) = row.packet.clone() else {
            return Ok(());
        };
        if row.receipt_queries == 0 {
            // The one query of the round is recorded and saved BEFORE it is minted: a failed save
            // or a crash after the ratchet step cannot let the next pass mint another. An
            // interrupted round falls through to the original-packet redelivery and the reseal.
            self.with_boxes(|boxes| boxes.query_attempt(group, &message, recipient, now))?;
            let query = self
                .group_receipt_query_packet(group, recipient, key, &row, hops)
                .await?;
            let written = AtomicBool::new(false);
            let sent = match query {
                Some(query) => self
                    .transmit_group_packet(&query, &written, Some((work, packet.id)))
                    .await
                    .is_ok(),
                None => false,
            };
            if sent {
                self.emit(
                    "receipt_request_sent",
                    json!({"message_id": row.delivery_id, "recipient": recipient, "group": group}),
                );
            }
            return Ok(());
        }
        if row.redeliveries < gob::REDELIVERIES_BEFORE_RELEASE {
            let held = packet.id;
            let Some(mut retry) = redelivery_packet(&self.identity, key, packet, true) else {
                self.with_boxes(|boxes| boxes.redelivery_attempt(group, &message, recipient, now))?;
                return Ok(());
            };
            retry.remaining_hops = hops;
            let written = AtomicBool::new(false);
            let sent = self
                .transmit_group_packet(&retry, &written, Some((work, held)))
                .await
                .is_ok();
            self.with_boxes(|boxes| boxes.redelivery_attempt(group, &message, recipient, now))?;
            if sent {
                self.emit(
                    "redelivery_sent",
                    json!({"message_id": row.delivery_id, "recipient": recipient, "group": group}),
                );
            }
            return Ok(());
        }
        // The bounded round is over: give the packet and its place back. The row reseals under a
        // fresh ratchet step and the same delivery ID when it gets a place (GM-R14); a freed
        // place may let another row seal at once.
        self.with_boxes(|boxes| boxes.release(group, &message, recipient, now))?;
        self.groupmsg.wake.notify_one();
        Ok(())
    }

    /// The query for a copy: ratcheted on the very first ask of a row when a session is active,
    /// plain after that (the receiver answers a ratcheted query only once; a plain one every
    /// time). A row that has been resealed asks plain, so every reseal round costs one ratchet
    /// step and not two (see `RESEAL_PAUSES_MS`).
    async fn group_receipt_query_packet(
        &self,
        group: NodeId,
        recipient: NodeId,
        key: PublicKey,
        row: &gob::Delivery,
        hops: u8,
    ) -> Result<Option<Envelope>> {
        let receipt = GroupMessageReceipt {
            message_id: row.delivery_id,
            group_id: group,
        };
        let first = row.receipt_queries == 0 && row.reseals == 0;
        let mut payload = Payload::GroupMsgReceiptRequest(receipt);
        if first && let Some(sessions) = &self.sessions {
            let guard = sessions.lock(recipient).await?;
            self.group_copy_allowed(group, recipient)?;
            let plaintext = Inner::GroupMsgReceiptRequest(receipt).to_bytes()?;
            if let Some(sealed) = self.mint_locked(sessions, &guard, recipient, &plaintext)? {
                #[cfg(test)]
                self.groupmsg
                    .counters
                    .steps_spent
                    .fetch_add(1, Ordering::Relaxed);
                self.counters
                    .secure_requests_sent
                    .fetch_add(1, Ordering::Relaxed);
                payload = Payload::secure(&sealed.header, &sealed.ciphertext);
            }
        }
        let mut packet = self.identity.seal(key, payload)?;
        packet.remaining_hops = hops;
        Ok(Some(packet))
    }

    /// Write a locally created envelope over the ordinary endpoint path: the router (with the
    /// envelope's own hop budget), then a confirmed nearby contact or discovery when no route
    /// is configured. `written` is set
    /// just before the first byte can leave. Never refuses a blocked contact: the blocker's group
    /// copies still go to them (D-42).
    pub(super) async fn group_copy_transmit(
        &self,
        packet: &Envelope,
        written: &AtomicBool,
    ) -> std::result::Result<(), Reason> {
        self.transmit_group_packet(packet, written, None).await
    }

    /// Grant exactly one write after connection setup. No transaction guard
    /// crosses network I/O. A retry/query checks the original held packet ID.
    async fn admit_group_write(&self, work: Work, held: Uuid) -> Result<()> {
        #[cfg(test)]
        {
            let pause = self
                .groupmsg
                .before_admission
                .lock()
                .unwrap()
                .take_if(|(peer, _, _)| *peer == work.recipient);
            if let Some((_, ready, release)) = pause {
                ready.notify_one();
                release.notified().await;
            }
        }
        let _guard = self
            .groups
            .live_message_guard(self.identity.id(), work.group, None)
            .await?;
        ensure!(
            self.groupmsg
                .outboxes
                .lock()
                .unwrap()
                .admit_write(work, held),
            "group copy is no longer live"
        );
        Ok(())
    }

    async fn transmit_group_packet(
        &self,
        packet: &Envelope,
        written: &AtomicBool,
        delivery: Option<(Work, Uuid)>,
    ) -> std::result::Result<(), Reason> {
        self.transmit_group_packet_over(packet, written, delivery, None)
            .await
    }

    /// [`State::transmit_group_packet`], and `way` says how the packet left (D-56): set just
    /// before `written`, when the first link of the way is known.
    async fn transmit_group_packet_over(
        &self,
        packet: &Envelope,
        written: &AtomicBool,
        delivery: Option<(Work, Uuid)>,
        way: Option<&OnceLock<Left>>,
    ) -> std::result::Result<(), Reason> {
        let at_ms = outbox::now_ms().unwrap_or_default();
        let note = |left: Option<Left>| {
            if let (Some(way), Some(left)) = (way, left) {
                let _ = way.set(left);
            }
        };
        let admit = async || {
            if let Some((work, held)) = delivery {
                self.admit_group_write(work, held)
                    .await
                    .map_err(|_| Reason::Refused)?;
            }
            written.store(true, Ordering::SeqCst);
            Ok::<(), Reason>(())
        };
        let mut routed = packet.clone();
        let action = self
            .router
            .lock()
            .unwrap()
            .resume_local(&mut routed)
            .map_err(|_| Reason::NoRoute)?;
        // A greeting can confirm the exact contact before discovery has a route. In
        // particular, don't spend the first capability challenge on starting discovery
        // or send it through a relay when the peer is already here.
        if self.protected_links
            && matches!(action, Action::Drop(DropReason::NoRoute))
            && let Some((via, handle)) = self.links.group_adapter(routed.destination)
        {
            routed.remaining_hops = 0;
            note(Some(self.left_on_neighbour(&handle, at_ms)));
            admit().await?;
            return self
                .transmit_protected_handle_as(&routed, via, false, handle, true)
                .await
                .map_err(|_| Reason::WriteFailed);
        }
        if self.discovery_applies(&action, &routed.destination) {
            return match self.open_discovered(&routed).await {
                Ok(Opened::Ready(prepared)) => {
                    note(self.left_on_path(routed.destination, prepared.link, at_ms));
                    admit().await?;
                    self.finish_discovered_as(&routed, prepared, true)
                        .await
                        .map_err(|_| Reason::WriteFailed)
                }
                Ok(Opened::NoRoute) => {
                    self.discover(Input::Want {
                        destination: routed.destination,
                    })
                    .await;
                    Err(Reason::NoRoute)
                }
                _ => Err(Reason::ConnectFailed),
            };
        }
        let Action::Forward(hop) = action else {
            return Err(Reason::NoRoute);
        };
        note(Some(Left::fixed(at_ms)));
        if self.protected_links {
            let handle = match timeout(
                IO_TIMEOUT,
                self.links.ensure_hop(hop.via, hop.expected_peer),
            )
            .await
            {
                Ok(Ok(handle)) => handle,
                _ => return Err(Reason::ConnectFailed),
            };
            admit().await?;
            self.transmit_protected_handle_as(&routed, hop.via, false, handle, true)
                .await
                .map_err(|_| Reason::WriteFailed)
        } else {
            let stream = match timeout(IO_TIMEOUT, TcpStream::connect(hop.via)).await {
                Ok(Ok(stream)) => stream,
                _ => return Err(Reason::ConnectFailed),
            };
            admit().await?;
            self.transmit_connected_as(&routed, hop.via, false, stream, true)
                .await
                .map_err(|_| Reason::WriteFailed)
        }
    }

    /// Test hook: stop a freshly sealed group copy before its write, so a test can lose the
    /// receiver's session while the packet still sits on the old one.
    #[cfg(test)]
    async fn pause_after_group_seal(&self) {
        let pause = self.group_seal_pause.lock().unwrap().take();
        if let Some((arrived, release)) = pause {
            arrived.notify_one();
            release.notified().await;
        }
    }

    // ---- re-encryption after a session reset ----

    /// Move the sealed copies of `contact` that sit on a lost session onto the current one, with
    /// a fresh envelope ID and the unchanged delivery ID (GM-R4). Runs under the contact's lock,
    /// from the personal re-encryption pass. Touches only live rows of that peer.
    pub(super) fn group_copy_reencrypt_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        contact: NodeId,
        key: PublicKey,
    ) -> Result<usize> {
        let rows = self.groupmsg.outboxes.lock().unwrap().sealed_for(contact);
        if rows.is_empty() {
            return Ok(0);
        }
        let live = sessions.live_sending_keys_locked(guard)?;
        let mut done = 0;
        for (group, message) in rows {
            let packet = {
                let boxes = self.groupmsg.outboxes.lock().unwrap();
                let Some(record) = boxes.get(group).and_then(|outbox| outbox.record(&message))
                else {
                    continue;
                };
                let Some(row) = record.row(contact) else {
                    continue;
                };
                let Some(packet) = row.packet.clone() else {
                    continue;
                };
                packet
            };
            let Ok(opened) = self.identity.open_sent(key, &packet) else {
                continue;
            };
            let Ok((header, _)) = opened.decode_secure() else {
                continue;
            };
            if live.contains(&header.ratchet_pub) {
                continue;
            }
            if (!self.groupmsg.supports(contact) && !self.internet_group(group, contact))
                || self.group_copy_allowed(group, contact).is_err()
            {
                continue;
            }
            let Some(_transaction) = self
                .groups
                .try_live_message_guard(self.identity.id(), group)?
            else {
                continue;
            };
            let (wire, delivery, hops) = {
                let boxes = self.groupmsg.outboxes.lock().unwrap();
                let Some(record) = boxes.get(group).and_then(|outbox| outbox.record(&message))
                else {
                    continue;
                };
                let Some(row) = record
                    .row(contact)
                    .filter(|row| row.packet.as_ref().is_some_and(|held| held.id == packet.id))
                else {
                    continue;
                };
                (
                    record.wire(&self.identity, group)?,
                    row.delivery_id,
                    record.hops,
                )
            };
            let copy = GroupMessageCopy::new(delivery, group, &wire)?;
            let inner = Inner::from_payload(delivery, &Payload::GroupMsg(copy))
                .context("a group copy has a secure form")?;
            let plaintext = inner.to_bytes()?;
            let session_now = self.session_now_ms()?;
            if self
                .ensure_session_locked(sessions, guard, contact, key, session_now)?
                .is_some()
            {
                self.record_reencrypt_start(contact);
            }
            let sealed = sessions.encrypt_locked(guard, &plaintext)?;
            self.note_active_send(contact, &sealed);
            let mut fresh = self.identity.seal_with_id(
                key,
                Payload::secure(&sealed.header, &sealed.ciphertext),
                Uuid::new_v4(),
            )?;
            fresh.remaining_hops = hops;
            if self.with_boxes(|boxes| boxes.replace_packet(group, &message, contact, fresh))? {
                done += 1;
                self.groupmsg
                    .counters
                    .reencrypted
                    .fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "group_copy_reencrypted",
                    json!({"contact": contact, "group": group, "message_id": delivery}),
                );
            }
        }
        if done > 0 {
            self.groupmsg.wake.notify_one();
        }
        Ok(done)
    }

    // ---- receiving ----

    /// A group-message payload from a pinned contact. `original` is the envelope of the payload
    /// itself (for a redelivery, the inner one). The caller has opened the box, so `key` belongs
    /// to `original.source`. Called for blocked and unblocked senders alike: the typed exception
    /// (D-42) is the caller's decision, made on the payload kind alone.
    pub(super) async fn receive_group_family(
        &self,
        key: PublicKey,
        original: &Envelope,
        payload: Payload,
        lane: CatchupLane,
    ) -> Result<()> {
        let peer = original.source;
        match payload {
            Payload::GroupMsg(copy) => {
                // A plain copy from a peer that has shown it speaks the ratchet is refused, as a
                // plain contact-mailbox update is (downgrade).
                if self.plain_after_secure(peer).await? {
                    self.groupmsg.refuse("plain_after_secure");
                    return Ok(());
                }
                if let Some((group, id)) = self
                    .receive_group_copy(peer, copy, Some(original.id), Via::Contact)
                    .await?
                {
                    self.group_message_receipt(key, group, id, None).await?;
                }
            }
            Payload::GroupMsgReceipt(receipt) => {
                self.accept_group_receipt(peer, receipt.group_id, receipt.message_id, Via::Contact)
            }
            Payload::GroupMsgReceiptRequest(request) => {
                if let Some((group, id)) = self
                    .answer_group_query(
                        peer,
                        request.group_id,
                        request.message_id,
                        Some(original.id),
                        Via::Contact,
                    )
                    .await?
                {
                    self.group_message_receipt(key, group, id, None).await?;
                }
            }
            Payload::GroupMsgCapability(capability) => {
                self.receive_capability(key, peer, original.id, capability)
                    .await?;
            }
            catchup @ (Payload::GroupMsgHave(_)
            | Payload::GroupMsgWant(_)
            | Payload::GroupMsgSync(_)) => {
                if self.plain_after_secure(peer).await? {
                    self.groupmsg.refuse("plain_after_secure");
                    return Ok(());
                }
                if let Some(reply) = self
                    .receive_catchup_payload(peer, Via::Contact, None, lane, catchup)
                    .await?
                {
                    self.deliver_catchup_reply(peer, Via::Contact, reply).await;
                }
            }
            _ => bail!("not a group message payload"),
        }
        Ok(())
    }

    /// The blocked-contact exception for a plain payload (D-42): only the group-message family
    /// is acted on, in the plain form and inside a redelivery wrapper. Returns true when the
    /// packet was one of those and has been handled.
    pub(super) async fn blocked_group_family(
        &self,
        key: PublicKey,
        packet: &Envelope,
        opened: &Payload,
        link: Option<&crate::protected::LinkContext>,
    ) -> Result<bool> {
        if is_group_family(opened) {
            // D-52: direct only over a Protected Link authenticated to this source; the hop
            // count is not signed and never decides the lane.
            let lane = catchup_payload_group(opened)
                .map(|group| catchup_lane(link, &key, group))
                .unwrap_or(CatchupLane::NonDirect);
            self.receive_group_family(key, packet, opened.clone(), lane)
                .await?;
            return Ok(true);
        }
        if let Payload::Redelivery { packet: original } = opened
            && original.source == packet.source
            && original.destination == packet.destination
            && original.id != packet.id
            && let Ok(inner) = self.identity.open_authenticated(key, original)
            && is_group_family(&inner)
        {
            self.receive_group_family(key, original, inner, CatchupLane::Redelivery)
                .await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// The blocked-contact exception for any packet from a blocked pinned contact (D-42): the
    /// plain family, a redelivery of one, and a ratcheted packet (whose own typed filter in
    /// `secure_step` lets only the family commit). Returns true when the packet was passed on;
    /// false means the caller drops it as it always did.
    pub(super) async fn blocked_exception(
        &self,
        key: PublicKey,
        packet: &Envelope,
        opened: &Payload,
        link: Option<&crate::protected::LinkContext>,
    ) -> Result<bool> {
        // For D-52 on configured routes the pinned peer signs a proof on this
        // link immediately before its request. No scoped body crosses the block.
        if let Payload::ScopedGroup(scoped) = opened
            && scoped.kind() == pathweft_core::ScopedGroupKind::Capability
            && link.is_some()
            && self.group_copy_allowed(scoped.group(), packet.source).ok() == Some(key)
        {
            self.receive_contact_group_proof(key, packet, scoped, link)
                .await?;
            return Ok(true);
        }
        if self.blocked_group_family(key, packet, opened, link).await? {
            return Ok(true);
        }
        if self.sessions.is_none() {
            return Ok(false);
        }
        match opened {
            Payload::Secure { .. } => {
                self.accept_secure_link(key, packet, opened, None, link)
                    .await?;
                Ok(true)
            }
            Payload::Redelivery { packet: original }
                if original.source == packet.source
                    && original.destination == packet.destination
                    && original.id != packet.id =>
            {
                let Ok(inner @ Payload::Secure { .. }) =
                    self.identity.open_authenticated(key, original)
                else {
                    return Ok(false);
                };
                let mut original = original.clone();
                original.remaining_hops = packet.remaining_hops;
                self.accept_secure(key, &original, &inner, Some(packet.id))
                    .await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The shared intake of a live copy (plain or ratcheted): who may send it, the limits, the
    /// store. Returns the receipt due, if any. Content is committed before this returns, so the
    /// caller may commit the ratchet and send the receipt (GM-R13).
    pub(super) async fn receive_group_copy(
        &self,
        peer: NodeId,
        copy: GroupMessageCopy,
        envelope: Option<Uuid>,
        via: Via,
    ) -> Result<Option<(NodeId, Uuid)>> {
        self.receive_group_copy_checked(peer, copy, envelope, via, None)
            .await
    }

    /// `still_valid` is the group-only path's own authority check (authorization, route, proven
    /// link, not blocked). It is asked inside the storage transaction, after the group's lock is
    /// held, so a revocation during the intake leaves the store untouched.
    pub(super) async fn receive_group_copy_checked(
        &self,
        peer: NodeId,
        copy: GroupMessageCopy,
        envelope: Option<Uuid>,
        via: Via,
        still_valid: Option<&(dyn Fn() -> bool + Send + Sync)>,
    ) -> Result<Option<(NodeId, Uuid)>> {
        let runtime = &self.groupmsg;
        let group = copy.group_id;
        runtime.counters.received.fetch_add(1, Ordering::Relaxed);
        if via == Via::Scoped {
            runtime
                .counters
                .scoped_received
                .fetch_add(1, Ordering::Relaxed);
        }
        if self.public_relay || !self.groups.knows_group(group) || !self.serves(group, peer, via) {
            runtime.refuse_on(via, "unknown_group");
            return Ok(None);
        }
        // The replay guard and the frame limit come first: before any membership is resolved,
        // but after the group and the contact are known. A repeat of an envelope already
        // counted charges nothing; a repeat of one the limit refused is limited again.
        match runtime.frame_gate(envelope, peer, group, FrameKind::Copy) {
            Gate::Yes => {}
            Gate::Limited => {
                runtime.refuse_on(via, "rate_limited");
                return Ok(None);
            }
            Gate::Paused => {
                runtime.refuse_on(via, "paused");
                return Ok(None);
            }
            Gate::Replayed => {
                runtime.refuse_on(via, "replayed");
                return Ok(None);
            }
        }
        let Ok(wire) = copy.decode() else {
            runtime.malformed(peer, group);
            runtime.refuse_on(via, "malformed");
            return Ok(None);
        };
        let Ok(item) = Item::decode(&wire, *group.as_bytes()) else {
            runtime.malformed(peer, group);
            runtime.refuse_on(via, "malformed");
            return Ok(None);
        };
        // A live copy must authenticate its author as the direct sender. The author is the one
        // the signed header names (the item was decoded above); there is no fallback to the
        // sender, so a relayed item can never pass as the relay's own.
        let author = item.signed().header().author;
        if author != peer {
            runtime.refuse_on(via, "not_the_author");
            return Ok(None);
        }
        let owner = self.identity.id();
        if copy.id != gob::delivery_id(&item.id(), owner) {
            runtime.malformed(peer, group);
            runtime.refuse_on(via, "delivery_id");
            return Ok(None);
        }
        // The author must be a current member at the node's view and the key approved. A removed
        // member's item can only arrive with a witness through catch-up, never as a live copy.
        let (member, approved) = {
            let contacts = self.contacts.read().unwrap();
            (
                self.groups.is_current_member(group, owner, peer),
                self.groups.allows_replacement(group, peer, &contacts),
            )
        };
        if !member {
            runtime.refuse_on(via, "needs_witness");
            self.emit(
                "group_message_refused",
                json!({"group": group, "from": peer, "reason": "needs_witness"}),
            );
            return Ok(None);
        }
        if !approved {
            runtime.refuse_on(via, "key_not_approved");
            return Ok(None);
        }
        let intake = match still_valid {
            Some(valid) => {
                #[cfg(test)]
                if via == Via::Scoped
                    && runtime
                        .fail_scoped_intake
                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                            left.checked_sub(1)
                        })
                        .is_ok()
                {
                    bail!("injected scoped intake failure");
                }
                match self
                    .groups
                    .message_intake_scoped(Arc::clone(&self.identity), group, wire, valid)
                    .await?
                {
                    Some(intake) => intake,
                    None => {
                        // Revoked while the intake waited: nothing was saved.
                        runtime.refuse_on(via, "revoked");
                        return Ok(None);
                    }
                }
            }
            None => {
                let blocked = |id: &NodeId| self.is_blocked(id);
                self.groups
                    .message_intake(Arc::clone(&self.identity), group, wire, blocked)
                    .await?
            }
        };
        let message_id = item.id();
        match &intake {
            Intake::Refused(refusal) => {
                runtime.refuse_on(via, refusal_name(refusal));
                if matches!(refusal, Refusal::Malformed(_) | Refusal::BadSignature) {
                    runtime.malformed(peer, group);
                }
                return Ok(None);
            }
            Intake::Stored(stored) => {
                // The block list is asked again right before the app-visible event.
                if matches!(
                    stored.kind,
                    StoredKind::Message | StoredKind::Retract { visible: true, .. }
                ) && !self.is_blocked(&author)
                {
                    self.emit(
                        "group_message_received",
                        json!({"group": group, "message_id": hex::encode(message_id),
                            "author": author, "retract": matches!(stored.kind, StoredKind::Retract { .. })}),
                    );
                }
                if let Some(conflict) = &stored.conflict
                    && !self.is_blocked(&conflict.author)
                {
                    self.emit(
                        "group_message_conflict",
                        json!({"group": group, "author": conflict.author, "seq": conflict.seq,
                            "kind": "author_fork"}),
                    );
                }
            }
            Intake::Duplicate { .. } | Intake::ForkIgnored { .. } => {}
        }
        self.catchup_evidence_changed(group);
        Ok(Some((group, copy.id)))
    }

    /// Answer a receipt query from the held store: the held message is the delivery evidence.
    /// The asker must be a pinned contact and a current member (a blocked one included, D-42).
    pub(super) async fn answer_group_query(
        &self,
        peer: NodeId,
        group: NodeId,
        delivery: Uuid,
        envelope: Option<Uuid>,
        via: Via,
    ) -> Result<Option<(NodeId, Uuid)>> {
        let runtime = &self.groupmsg;
        if self.public_relay || !self.groups.knows_group(group) || !self.serves(group, peer, via) {
            return Ok(None);
        }
        match runtime.frame_gate(envelope, peer, group, FrameKind::Query) {
            Gate::Yes => {}
            Gate::Replayed => {
                runtime.refuse_on(via, "replayed");
                return Ok(None);
            }
            _ => return Ok(None),
        }
        let owner = self.identity.id();
        let (member, approved) = {
            let contacts = self.contacts.read().unwrap();
            (
                self.groups.is_current_member(group, owner, peer),
                self.groups.allows_replacement(group, peer, &contacts),
            )
        };
        if !member || !approved {
            return Ok(None);
        }
        let known = self
            .groups
            .message_holds_delivery(Arc::clone(&self.identity), group, delivery)
            .await
            .unwrap_or(false);
        self.emit(
            "receipt_requested",
            json!({"message_id": delivery, "requester": peer, "known": known, "group": group}),
        );
        if known {
            runtime
                .counters
                .queries_answered
                .fetch_add(1, Ordering::Relaxed);
            if via == Via::Scoped {
                runtime
                    .counters
                    .scoped_queries_answered
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(known.then_some((group, delivery)))
    }

    /// A receipt from `peer` for a copy of `group`: exact peer, group, delivery ID and the path
    /// the copy was sealed on (a receipt of the other path confirms nothing).
    pub(super) fn accept_group_receipt(
        &self,
        peer: NodeId,
        group: NodeId,
        delivery: Uuid,
        via: Via,
    ) {
        if self.public_relay || !self.serves(group, peer, via) {
            return;
        }
        let confirmed = self
            .with_boxes(|boxes| boxes.confirm(group, peer, delivery, via))
            .unwrap_or(false);
        if confirmed {
            // The receipt frees the copy's place in the window: let a waiting row take it.
            self.groupmsg.wake.notify_one();
            self.groupmsg
                .counters
                .receipts_confirmed
                .fetch_add(1, Ordering::Relaxed);
            if via == Via::Scoped {
                self.groupmsg
                    .counters
                    .scoped_receipts_confirmed
                    .fetch_add(1, Ordering::Relaxed);
            }
            self.emit(
                "group_message_delivered",
                json!({"group": group, "member": peer, "delivery_id": delivery,
                    "path": via.name()}),
            );
        }
    }

    /// Does `peer` take part in `group` on this path right now? A pinned contact for the contact
    /// path (a blocked one included, D-42), and for the group-only path a current, unblocked,
    /// key-approved member who is not a pinned contact: the exact `scoped_authorized` gate, so a
    /// blocked group-only member never passes.
    fn serves(&self, group: NodeId, peer: NodeId, via: Via) -> bool {
        match via {
            Via::Contact => self.contact(&peer).is_some(),
            Via::Scoped => self.scoped_authorized(group, peer).is_ok(),
        }
    }

    async fn receive_capability(
        &self,
        key: PublicKey,
        peer: NodeId,
        envelope: Uuid,
        capability: GroupMessageCapability,
    ) -> Result<()> {
        if capability.response {
            if let Some(version) = self.groupmsg.accept_response(peer, &capability) {
                // Remember what this phone can do, on disk, exactly as it answered.
                if let Some(features) = self.groupmsg.peer_features() {
                    features.raise_contact(peer, version);
                }
                if version >= crate::node::items::ITEM_FEATURE_VERSION {
                    self.item_route_found();
                }
                // Step R2 downgrade path: this answer matched a live challenge from this very
                // peer, so the negotiated version is current truth. A contact saved as 3 that
                // now negotiates lower went back to an older app: keeping 3 would send it
                // reply and reaction forms it drops whole, losing the text. `Features`
                // messages never lower (design section 4); only this path can. Below 3 the
                // saved store never goes down, as on main: nothing depends on lowering it.
                // Compare against the SAVED value: the live row never goes down on accept, and
                // since the proof-outside-support nit it may legitimately lag the store.
                let saved = self
                    .groupmsg
                    .peer_features()
                    .map_or(0, |features| features.contact_version(peer));
                let negotiated = self.groupmsg.announced().min(capability.version);
                if saved >= features::FEATURES_VERSION && negotiated < saved {
                    self.groupmsg.set_contact_version(peer, negotiated);
                }
                self.features_note_proof(peer);
                self.groupmsg.wake.notify_one();
                self.groupmsg.catchup_wake.notify_one();
            }
            return Ok(());
        }
        #[cfg(test)]
        if self.groupmsg.mute.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.public_relay {
            return Ok(());
        }
        // A blocked contact still gets the answer while a group joins the two of us (D-42); with
        // no shared group it would be a liveness oracle for someone the owner shut out.
        if self.is_blocked(&peer) && !self.groups.shares_group(self.identity.id(), peer) {
            self.groupmsg.refuse("probe_blocked_no_group");
            return Ok(());
        }
        // A probe is sent once, in one envelope. A replay of an answered probe must not take the
        // answer slot of the real one (finding G). Probes have their own guard: they are never
        // put in the copy and query log, so they give no free repeat to a later frame and cannot
        // push its entries out. An envelope is recorded only after the answer slot passed.
        if self.groupmsg.probe_replayed(peer, envelope) {
            self.groupmsg.refuse("replayed");
            return Ok(());
        }
        if !self.groupmsg.answer_due(peer) {
            return Ok(());
        }
        self.groupmsg.probe_answered(peer, envelope);
        self.features_probed_by(peer, capability.version);
        let mut packet = self.identity.seal(
            key,
            Payload::GroupMsgCapability(GroupMessageCapability {
                version: self.groupmsg.announced().min(capability.version),
                challenge: capability.challenge,
                response: true,
            }),
        )?;
        packet.remaining_hops = pathweft_core::DEFAULT_HOPS;
        let written = AtomicBool::new(false);
        let _ = self.group_copy_transmit(&packet, &written).await;
        Ok(())
    }

    /// Send the transport receipt for a copy held: ratcheted when `via` names a session record
    /// (or an active session can carry it), plain otherwise. A blocked pinned contact still gets
    /// it (D-42). A receipt that cannot be sent is asked for again by the sender.
    pub(super) async fn group_message_receipt(
        &self,
        key: PublicKey,
        group: NodeId,
        delivery: Uuid,
        via: Option<u32>,
    ) -> Result<()> {
        let peer = key.node_id();
        if self.group_copy_allowed(group, peer).is_err() {
            return Ok(());
        }
        #[cfg(test)]
        if self
            .groupmsg
            .drop_receipts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Ok(());
        }
        let receipt = GroupMessageReceipt {
            message_id: delivery,
            group_id: group,
        };
        let mut unsent = None;
        let mut payload = Payload::GroupMsgReceipt(receipt);
        if let Some(sessions) = &self.sessions {
            let guard = sessions.lock(peer).await?;
            if self.group_copy_allowed(group, peer).is_err() {
                return Ok(());
            }
            let plaintext = Inner::GroupMsgReceipt(receipt).to_bytes()?;
            let sealed = match via {
                Some(record) => self.mint_on_locked(sessions, &guard, peer, record, &plaintext)?,
                None => self.mint_locked(sessions, &guard, peer, &plaintext)?,
            };
            if let Some(sealed) = sealed {
                unsent = Some(sealed.unsent);
                payload = Payload::secure(&sealed.header, &sealed.ciphertext);
            }
        }
        let mut packet = self.identity.seal(key, payload)?;
        packet.remaining_hops = pathweft_core::DEFAULT_HOPS;
        let written = AtomicBool::new(false);
        let result = if internet_origin() {
            super::internet::group_reply(packet, delivery, group);
            Ok(())
        } else {
            self.group_copy_transmit(&packet, &written).await
        };
        if result.is_err() && !written.load(Ordering::SeqCst) {
            self.rollback_unsent_counted(peer, unsent, false).await;
        } else if result.is_ok() {
            self.groupmsg
                .counters
                .receipts_sent
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// The ratcheted form of a copy, receipt, query or catch-up frame, inside `secure_step` with
    /// the contact's lock held. Returns what the caller must do after the session commit.
    pub(super) async fn receive_group_inner(
        &self,
        packet: &Envelope,
        record_id: u32,
        lane: CatchupLane,
        inner: Inner,
    ) -> Result<GroupInnerOutcome> {
        let peer = packet.source;
        match inner {
            // A ratcheted copy is guarded by its message label: it is never seen twice.
            Inner::GroupMsg(copy) => Ok(GroupInnerOutcome::Receipt(
                self.receive_group_copy(peer, copy, None, Via::Contact)
                    .await?,
            )),
            Inner::GroupMsgReceipt(receipt) => {
                self.accept_group_receipt(peer, receipt.group_id, receipt.message_id, Via::Contact);
                Ok(GroupInnerOutcome::Receipt(None))
            }
            Inner::GroupMsgReceiptRequest(request) => Ok(GroupInnerOutcome::Receipt(
                self.answer_group_query(
                    peer,
                    request.group_id,
                    request.message_id,
                    None,
                    Via::Contact,
                )
                .await?,
            )),
            catchup
            @ (Inner::GroupMsgHave(_) | Inner::GroupMsgWant(_) | Inner::GroupMsgSync(_)) => {
                let reply = self
                    .receive_catchup_inner(peer, Some(record_id), lane, catchup)
                    .await?;
                Ok(GroupInnerOutcome::CatchUp(reply))
            }
            _ => bail!("not a group message inner"),
        }
    }

    /// Status for the owner: counters, refusals by reason and the outbox rows by state.
    pub(super) fn group_message_status(&self) -> Value {
        let pinned: HashSet<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
        let boxes = self.groupmsg.outboxes.lock().unwrap();
        let mut states: BTreeMap<&'static str, u64> = BTreeMap::new();
        for group in boxes.groups() {
            if let Some(outbox) = boxes.get(group) {
                for record in outbox.records() {
                    for row in &record.deliveries {
                        *states.entry(row.state.name()).or_default() += 1;
                    }
                }
            }
        }
        let counters = &self.groupmsg.counters;
        let mut by_path: BTreeMap<&'static str, u64> = BTreeMap::new();
        for group in boxes.groups() {
            if let Some(outbox) = boxes.get(group) {
                for record in outbox.records() {
                    for row in record.deliveries.iter().filter(|row| !row.state.terminal()) {
                        *by_path.entry(shown_path(row, &pinned).name()).or_default() += 1;
                    }
                }
            }
        }
        json!({
            "records": boxes.total_records(),
            "live_rows_by_path": by_path,
            "group_only": {
                "sealed": counters.scoped_sealed.load(Ordering::Relaxed),
                "written": counters.scoped_written.load(Ordering::Relaxed),
                "received": counters.scoped_received.load(Ordering::Relaxed),
                "receipts_sent": counters.scoped_receipts_sent.load(Ordering::Relaxed),
                "receipts_confirmed": counters.scoped_receipts_confirmed.load(Ordering::Relaxed),
                "queries_answered": counters.scoped_queries_answered.load(Ordering::Relaxed),
                "resealed": counters.scoped_resealed.load(Ordering::Relaxed),
                "refused": self.groupmsg.refused_scoped(),
            },
            "rows": states,
            "sealed": counters.sealed.load(Ordering::Relaxed),
            "written": counters.written.load(Ordering::Relaxed),
            "received": counters.received.load(Ordering::Relaxed),
            "receipts_sent": counters.receipts_sent.load(Ordering::Relaxed),
            "receipts_confirmed": counters.receipts_confirmed.load(Ordering::Relaxed),
            "queries_answered": counters.queries_answered.load(Ordering::Relaxed),
            "reencrypted": counters.reencrypted.load(Ordering::Relaxed),
            "pruned": counters.pruned.load(Ordering::Relaxed),
            "refused": self.groupmsg.refused(),
        })
    }
}

/// What a ratcheted group-message inner returns to `secure_step` after its intake.
pub(super) enum GroupInnerOutcome {
    /// A delivery receipt is due after the commit (the live family).
    Receipt(Option<(NodeId, Uuid)>),
    /// A catch-up reply is due after the commit, or None for a reply that was only processed.
    CatchUp(Option<catchup::DeferredCatchupReply>),
}

/// Is this payload one of the typed group-message payloads that cross a personal block?
pub(super) fn is_group_family(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::GroupMsg(_)
            | Payload::GroupMsgReceipt(_)
            | Payload::GroupMsgReceiptRequest(_)
            | Payload::GroupMsgCapability(_)
            | Payload::GroupMsgHave(_)
            | Payload::GroupMsgWant(_)
            | Payload::GroupMsgSync(_)
    )
}

/// The same for the ratcheted inner messages.
pub(super) fn is_group_family_inner(inner: &Inner) -> bool {
    matches!(
        inner,
        Inner::GroupMsg(_)
            | Inner::GroupMsgReceipt(_)
            | Inner::GroupMsgReceiptRequest(_)
            | Inner::GroupMsgHave(_)
            | Inner::GroupMsgWant(_)
            | Inner::GroupMsgSync(_)
    )
}

/// The member copies of one record as an app sees them: member and state. The person's own chat
/// also gets when and over what each copy first left and when it was confirmed (D-56). Another
/// app never does: that is about the person's network, not about the app's messages.
fn app_deliveries(record: &gob::Record, own_chat: bool) -> Value {
    Value::Array(
        record
            .deliveries
            .iter()
            .map(|copy| {
                let mut row = json!({"member":copy.recipient,"state":copy.state.name()});
                if let Some(left) = copy.left.filter(|_| own_chat) {
                    row["left"] = json!(left);
                }
                if let Some(at) = copy.confirmed_ms.filter(|_| own_chat) {
                    row["confirmed_ms"] = json!(at);
                }
                row
            })
            .chain(
                record
                    .skipped
                    .iter()
                    .map(|skip| json!({"member":skip.recipient,"state":"skipped"})),
            )
            .collect(),
    )
}

fn skip_row(skipped: &Skipped) -> Value {
    json!({"member": skipped.recipient, "reason": skipped.reason.text()})
}

fn entry_row(entry: &Entry) -> Value {
    let kind = match (entry.kind, entry.retracted) {
        (EntryKind::Message, Some(_)) => "retracted",
        (EntryKind::Message, None) => "message",
        (EntryKind::Hidden, _) => "hidden",
        (EntryKind::RetractedStub, _) => "retracted",
        (EntryKind::Retract, _) => "retract",
        (EntryKind::PendingRetract, _) => "pending_retract",
    };
    let mut row = json!({
        "message_id": hex::encode(entry.id),
        "kind": kind,
        "author": entry.author,
        "seq": entry.seq,
        "received_at_ms": entry.received_at_ms,
    });
    // Retracted and hidden text is never shown.
    if kind == "message"
        && let Some(text) = &entry.text
    {
        row["text"] = json!(text);
    }
    if let Some(target) = entry.target {
        row["target"] = json!(hex::encode(target));
    }
    if let Some(retraction) = &entry.retracted {
        row["retracted_by"] = json!(retraction.by);
        row["by_admin"] = json!(retraction.by_admin);
    }
    row
}

/// The path a row travels, as the owner sees it: the path its sealed copy took (a copy that holds a
/// packet or was written), or, for a row that never had a copy out, the path it takes now or would
/// have taken (a pinned contact is the
/// contact path, anyone else is group-only).
fn shown_path(row: &gob::Delivery, pinned: &HashSet<NodeId>) -> Via {
    if row.packet.is_some() || row.written {
        row.path
    } else if pinned.contains(&row.recipient) {
        Via::Contact
    } else {
        Via::Scoped
    }
}

fn record_row(group: NodeId, record: &gob::Record, pinned: &HashSet<NodeId>) -> Value {
    let rows: Vec<Value> = record
        .deliveries
        .iter()
        .map(|row| {
            let mut value = json!({
                "member": row.recipient,
                // How this copy travels now: "contact" (pinned contact, personal session) or
                // "group_only" (scoped ratchet session). It is the path the copy was last sealed
                // on, or the one it was queued for.
                "path": shown_path(row, pinned).name(),
                "reseals": row.reseals,
                "state": row.state.name(),
                "attempts": row.attempts,
                "receipt_queries": row.receipt_queries,
                "redeliveries": row.redeliveries,
            });
            if let Some(reason) = row.reason {
                value["reason"] = json!(reason.name());
                // The same reason in words: what a waiting row is waiting for, or why it ended.
                value["detail"] = json!(reason.text());
            }
            if let Some(flight) = &row.first_flight {
                value["first_flight"] = json!(flight);
            }
            value
        })
        .collect();
    json!({
        "group": group,
        "message_id": hex::encode(record.message),
        "seq": record.seq,
        "kind": match record.kind { OutKind::Message => "message", OutKind::Retract => "retract" },
        "created_at_ms": record.created_at_ms,
        "expires_at_ms": record.expires_at_ms,
        "hops": record.hops,
        "deliveries": rows,
        "skipped": record.skipped.iter().map(skip_row).collect::<Vec<_>>(),
    })
}
