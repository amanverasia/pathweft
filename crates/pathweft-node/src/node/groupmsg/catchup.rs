//! Group message catch-up (E-7 step 4, docs/group-messages-spec.md §4.1–§4.6):
//! stateless Have paging, Want/Sync pulls, signed references and rejoin checks.
//!
//! Send credits and completed number checks persist in sessions and group-state. A restart clears
//! staged IDs, refusals, history caches, cooldowns, walks and queued replies (§4.6). All limits
//! are named constants quoting the design; tests shorten the timing constants through
//! `Runtime::speed_up_catchup` and never wait real ten-second or hour-long intervals.
use super::*;
use crate::groups::messages::{ServedCatchup, SyncInput};
use crate::groups::messages_api::{CatchupSnapshot, MembershipPeriods, membership_periods};
use crate::sessions::SessionError;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::group::{EventId, History, LogTip, MessageFingerprint, Resolver};
use pathweft_core::{
    CatalogDigest, CatchupFingerprint, DecodedSyncItem, GroupMsgHave, GroupMsgSync, GroupMsgWant,
    Inner, MAX_CATCHUP_PAYLOAD_BYTES, MAX_HAVE_PAGE_ITEMS, MAX_SYNC_ITEM_BYTES, MAX_SYNC_ITEMS,
    MAX_WANT_IDS, PageState, Payload, Required, ScopedGroupKind, SyncItem, catalog_digest,
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::Instant;

mod numbers;

// ---- limits and timing (D-50(3), §4.1-§4.2) ----

/// Wait 45 seconds for an answer (§4.2, D-50(3)).
const ANSWER_WAIT: Duration = Duration::from_secs(45);
/// The longest a desktop app send waits for a number check that has not been dispatched yet
/// (§4.4); a dispatched one is followed to its own deadline, never past this.
const NUMBER_WAIT_CAP: Duration = Duration::from_secs(60);
/// Try each request up to three times total (§4.2, D-50(3)).
const REQUEST_ATTEMPTS: u8 = 3;
/// Use at most three eligible suppliers per trigger (§4.2, D-50(3)).
const MAX_SUPPLIERS: usize = 3;
/// Cap each trigger at three supplier passes (§4.2, D-50(3)).
const PASSES_PER_TRIGGER: u8 = 3;
/// Stop each pass after eight hours (§4.2, D-50(3)).
const PASS_MAX_AGE: Duration = Duration::from_secs(8 * 60 * 60);
/// Stop each pass after 64 pages (§4.2, D-50(3)).
const PASS_MAX_PAGES: u32 = 64;
/// Stop each pass after 512 productive Sync replies (§4.2, D-50(3)).
const PASS_MAX_PRODUCTIVE: u32 = 512;
/// Ten minutes after a completed walk before a reconnect alone starts another (§4.2, D-50(3)).
/// Volatile cooldowns clear on restart per §4.6.
const COMPLETED_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// One hour after failed attempts to the same member (§4.2, D-50(3)).
const FAILED_COOLDOWN: Duration = Duration::from_secs(60 * 60);
/// 200 Have frames per direction per pair and group per rolling hour (§4.2, D-50(3)).
const HAVE_PER_HOUR: usize = 200;
/// Keep the final eight Have slots for retries and number reports (§4.2, D-50(3)).
const HAVE_RESERVED: usize = 8;
/// Normal Have frames (page asks/replies and a full replacement walk) use at most 192 (§4.2).
const HAVE_NORMAL: usize = HAVE_PER_HOUR - HAVE_RESERVED;
/// 120 Want slots per direction per pair and group per rolling hour, retries included (§4.2).
const WANT_PER_HOUR: usize = 120;
/// One frame per ten seconds per lane: Have asks, Have replies and Wants (§4.2, D-50(3)).
const LANE_INTERVAL: Duration = Duration::from_secs(10);
/// Ten seconds between Sync replies (§4.1, D-50(3)).
const SYNC_REPLY_INTERVAL: Duration = Duration::from_secs(10);
/// Pulls pause at 96 of the existing 128 hourly receive slots (§4.2, D-50(3)).
const RECEIVE_RESERVE: usize = 96;
/// Bounded sets of 512 IDs, refused IDs and cached membership checks per group (§4.2, D-50(3)).
const BOUNDED_SET: usize = 512;
/// Bounded refused-reference table cap (§4.6).
const REFUSED_SET_CAP: usize = BOUNDED_SET;
/// Bounded historical membership cache entries per group (§4.2).
const HISTORY_CACHE_CAP: usize = BOUNDED_SET;
/// Perform historical resolution in work slices of up to 16 distinct tip sets (§4.2).
const HISTORY_SLICE: usize = 16;
/// At most three v2 probes per readiness trigger (§4.1, D-50(3)). `// STEP4A-QUESTION:` §4.1
/// also names an owner-requested recheck under the same budgets but no owner command/request
/// shape is specified; readiness re-probes are built and the owner hook is left to name.
const PROBES_PER_TRIGGER: u8 = 3;
/// Frame replay log entries remembered (same order as the live envelope log).
const CATCHUP_REPLAY_LOG: usize = 4096;
/// The design's existing per-group and per-member bounds: up to 16 groups and 24 remote members
/// each (§4.6).
const MAX_CATCHUP_GROUPS: usize = crate::groups::MAX_GROUP_FILES;
const MAX_REMOTE_MEMBERS: usize = pathweft_core::group::MAX_MEMBERS - 1;
/// Pending replies per (group, peer): the two reply lanes (Have page and Sync).
const MAX_PENDING_REPLIES_PER_PAIR: usize = 2;

/// Live timing parameters; tests replace them with short waits and intervals so no test sleeps
/// for a real ten-second, forty-five-second or cooldown interval.
#[derive(Clone, Copy, Debug)]
struct Timing {
    answer_wait: Duration,
    #[cfg(test)]
    number_wait_cap: Duration,
    lane_interval: Duration,
    sync_reply_interval: Duration,
    completed_cooldown: Duration,
    failed_cooldown: Duration,
    worker_tick: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            answer_wait: ANSWER_WAIT,
            #[cfg(test)]
            number_wait_cap: NUMBER_WAIT_CAP,
            lane_interval: LANE_INTERVAL,
            sync_reply_interval: SYNC_REPLY_INTERVAL,
            completed_cooldown: COMPLETED_COOLDOWN,
            failed_cooldown: FAILED_COOLDOWN,
            worker_tick: Duration::from_secs(1),
        }
    }
}

impl Timing {
    #[cfg(test)]
    fn fast() -> Self {
        Self {
            answer_wait: Duration::from_millis(1000),
            number_wait_cap: NUMBER_WAIT_CAP,
            lane_interval: Duration::from_millis(4),
            sync_reply_interval: Duration::from_millis(4),
            completed_cooldown: Duration::from_millis(60),
            failed_cooldown: Duration::from_millis(120),
            worker_tick: Duration::from_millis(4),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    HaveAsk,
    HaveReply,
    Want,
    SyncReply,
}

#[derive(Clone, Debug)]
enum CatchupRequest {
    Have(GroupMsgHave),
    Want(GroupMsgWant),
}

/// Why an inbound catch-up frame is allowed: only a direct endpoint delivery may use catch-up.
/// Relay-forwarded frames and anything wrapped in `Redelivery` are refused before projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatchupLane {
    Direct,
    NonDirect,
    Redelivery,
}

impl CatchupRequest {
    fn reply_lane(&self) -> Lane {
        match self {
            Self::Have(_) => Lane::HaveReply,
            Self::Want(_) => Lane::SyncReply,
        }
    }

    /// The same response as an empty store. Only the request, the group and the
    /// recipient contribute to this projection, never the local message store.
    fn empty_reply(&self, group: NodeId, requester: NodeId) -> Option<Payload> {
        let payload = match self {
            Self::Have(GroupMsgHave::Ask {
                id, after, known, ..
            }) => {
                let digest = catalog_digest(group, requester, &[]);
                let same = after.0.is_none() && known.0 == Some(digest);
                Payload::GroupMsgHave(GroupMsgHave::Page {
                    id: *id,
                    group_id: group,
                    after: Required(after.0),
                    next: Required::none(),
                    state: if same {
                        PageState::Same
                    } else {
                        PageState::Page
                    },
                    items: Vec::new(),
                    digest: Required::some(digest),
                })
            }
            Self::Have(GroupMsgHave::Number { id, .. }) => {
                Payload::GroupMsgHave(GroupMsgHave::NumberReply {
                    id: *id,
                    group_id: group,
                    proof: Required::none(),
                })
            }
            Self::Want(want) => Payload::GroupMsgSync(GroupMsgSync {
                id: want.id,
                group_id: group,
                items: Vec::new(),
                unavailable: want.ids.clone(),
                deferred: Vec::new(),
            }),
            Self::Have(_) => return None,
        };
        payload.validate().ok()?;
        Some(payload)
    }
}

/// A catch-up reply is queued as the request descriptor, not a built payload: the worker rebuilds
/// it from current history/authorization/block/retract state right before sealing (§4.1, §4.2).
#[derive(Clone, Debug)]
pub(crate) struct CatchupReplyJob {
    group: NodeId,
    requester: NodeId,
    via: Via,
    request: CatchupRequest,
    /// A request admitted during a block stays content-free even if unblocked in the queue.
    empty_only: bool,
    reply_record: Option<u32>,
    due: Instant,
    expires: Instant,
}

struct BuiltReply {
    payload: Payload,
    revision: u64,
}

#[derive(Clone, Copy)]
struct CatchupReplyWrite {
    expires: Instant,
    revision: u64,
    /// Set only for the typed projection built by `CatchupRequest::empty_reply`.
    empty_only: bool,
}

#[derive(Default)]
struct HistoryCache {
    entries: VecDeque<(u64, Vec<LogTip>, Option<MembershipPeriods>)>,
}

impl HistoryCache {
    fn get(&self, revision: u64, tips: &[LogTip]) -> Option<Option<MembershipPeriods>> {
        self.entries
            .iter()
            .find(|(rev, key, _)| *rev == revision && key.as_slice() == tips)
            .map(|(_, _, value)| value.clone())
    }

    fn insert(&mut self, revision: u64, tips: Vec<LogTip>, value: Option<MembershipPeriods>) {
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|(rev, key, _)| *rev == revision && *key == tips)
        {
            slot.2 = value;
            return;
        }
        while self.entries.len() >= HISTORY_CACHE_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back((revision, tips, value));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    /// Forget cached unresolved tip views without dropping valid views: a newly held event can
    /// complete a missing ancestor while the membership revision is unchanged.
    fn drop_missing(&mut self) {
        self.entries.retain(|(_, _, value)| value.is_some());
    }
}

#[derive(Clone, Default)]
struct PeerCatchUp {
    digest: Option<CatalogDigest>,
    number_cooldown: Option<Instant>,
    cooldown_until: Option<Instant>,
    have_in: VecDeque<Instant>,
    have_out: VecDeque<Instant>,
    want_in: VecDeque<Instant>,
    want_out: VecDeque<Instant>,
    last_have_ask: Option<Instant>,
    last_have_reply: Option<Instant>,
    last_want: Option<Instant>,
    last_sync_reply: Option<Instant>,
    last_have_ask_in: Option<Instant>,
    last_have_reply_in: Option<Instant>,
    last_want_in: Option<Instant>,
    last_sync_in: Option<Instant>,
    probes_used: u8,
    probe_trigger: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefusalKind {
    Final,
    AwaitingView,
    /// A pair can be waiting for a citation of the proof, not the requested stub.
    AwaitingWitness(MessageFingerprint),
    SupplierExcluded,
}

#[derive(Clone, Debug)]
struct RefusedFingerprint {
    fingerprint: CatchupFingerprint,
    /// Positions in `refusing_suppliers`, stable for this membership revision.
    excluded: u32,
    kind: RefusalKind,
    /// Only a verified post-join component can establish a reportable gap.
    /// Taken once at quiescence. No wire, signed header, salt or text is retained.
    gap: Option<(NodeId, Option<u64>)>,
}

impl RefusedFingerprint {
    fn excludes(&self, supplier: u32) -> bool {
        self.kind != RefusalKind::SupplierExcluded || self.excluded & supplier != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestBinding {
    ContactPlain,
    ContactRatchet(u32),
    Scoped(u32),
}

#[derive(Clone, Debug)]
struct Awaiting {
    id: Uuid,
    binding: RequestBinding,
    sent_at: Instant,
    after: Option<CatchupFingerprint>,
    known: Option<CatalogDigest>,
    requested: Vec<CatchupFingerprint>,
}

#[derive(Clone, Debug)]
enum WalkPhase {
    NeedAsk {
        after: Option<CatchupFingerprint>,
        known: Option<CatalogDigest>,
    },
    AwaitingPage,
    NeedWant,
    AwaitingSync,
}

#[derive(Clone, Debug)]
struct Walk {
    id: u64,
    supplier: NodeId,
    path: Via,
    started: Instant,
    pages: u32,
    productive: u32,
    attempts: u8,
    /// Whether this visit has asked the supplier anything. A request held back for credit has not.
    asked: bool,
    phase: WalkPhase,
    awaiting: Option<Awaiting>,
    collected: BTreeSet<CatchupFingerprint>,
    terminal_digest: Option<CatalogDigest>,
    local_held: BTreeSet<MessageFingerprint>,
    pending_want: BTreeSet<CatchupFingerprint>,
    final_dispositions: BTreeMap<CatchupFingerprint, RefusalKind>,
    revision: u64,
    tried_suppliers: Vec<NodeId>,
    used_suppliers: usize,
    unresolved: BTreeSet<CatchupFingerprint>,
    retry_at: Option<Instant>,
    waiting_receive: bool,
    /// Since when the next request has waited for this supplier's membership.
    membership_since: Option<Instant>,
}

#[derive(Default)]
struct GroupCatchUp {
    revision: Option<u64>,
    numbers: Option<numbers::Collection>,
    trigger: bool,
    /// Waiting for a cooldown or the last capability answer, without polling.
    resume_at: Option<Instant>,
    /// Members not yet asked for this readiness or missing-reference trigger.
    /// One supplier's complete catalog says nothing about the others.
    pending_ready: BTreeSet<NodeId>,
    trigger_generation: u64,
    passes_used: u8,
    walk: Option<Walk>,
    stage: BTreeSet<CatchupFingerprint>,
    refused: VecDeque<RefusedFingerprint>,
    refusing_suppliers: Vec<NodeId>,
    history: HistoryCache,
    peers: HashMap<NodeId, PeerCatchUp>,
    last_ready: BTreeSet<NodeId>,
    last_held: Option<BTreeSet<MessageFingerprint>>,
    last_missing: BTreeMap<MessageFingerprint, usize>,
    evidence_dirty: bool,
    #[cfg(test)]
    refreshing_evidence: bool,
    pending_replies: HashMap<(NodeId, u8), CatchupReplyJob>,
    #[cfg(test)]
    preferred_supplier: Option<NodeId>,
}

struct PendingSeenFrame {
    at: Instant,
    peer: NodeId,
    group: NodeId,
    id: Uuid,
    kind: u8,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CatchUpStats {
    pub(crate) have_asks_sent: u64,
    pub(crate) have_pages_sent: u64,
    pub(crate) have_asks_received: u64,
    pub(crate) have_pages_received: u64,
    pub(crate) wants_received: u64,
    pub(crate) builds_failed: u64,
    pub(crate) wants_sent: u64,
    pub(crate) syncs_sent: u64,
    pub(crate) syncs_received: u64,
    pub(crate) items_stored: u64,
    pub(crate) own_refused: u64,
    pub(crate) witness_waits: u64,
    pub(crate) reserve_pauses: u64,
    pub(crate) malformed: u64,
    pub(crate) membership_waits: u64,
}

pub(crate) struct CatchUpRuntime {
    groups: HashMap<NodeId, GroupCatchUp>,
    record_requests: HashMap<(NodeId, Option<NodeId>, u32), (NodeId, Uuid)>,
    seen_frames: VecDeque<PendingSeenFrame>,
    projection_locks: HashMap<NodeId, Arc<tokio::sync::Mutex<()>>>,
    timing: Timing,
    walk_serial: u64,
    pub(super) stats: CatchUpStats,
    #[cfg(test)]
    pub(super) hold_replies: bool,
    #[cfg(test)]
    pub(super) hold_sync_replies: bool,
    #[cfg(test)]
    pub(super) drop_next_continuation_reply: bool,
    /// Tests only: complete membership exchange normally but do not start a catch-up walk.
    #[cfg(test)]
    pub(super) block_walks: bool,
    /// Tests only: pause a built catch-up reply before write admission.
    #[cfg(test)]
    pub(super) hold_after_build: bool,
    #[cfg(test)]
    pub(super) after_build_waiting: bool,
    #[cfg(test)]
    pub(super) force_wait_receive: Option<NodeId>,
    #[cfg(test)]
    pub(super) force_number_priority: Option<NodeId>,
    #[cfg(test)]
    pub(super) sent_catchup: Vec<Payload>,
}

impl CatchUpRuntime {
    pub(super) fn new() -> Self {
        Self {
            groups: HashMap::new(),
            record_requests: HashMap::new(),
            seen_frames: VecDeque::new(),
            projection_locks: HashMap::new(),
            timing: Timing::default(),
            walk_serial: 0,
            stats: CatchUpStats::default(),
            #[cfg(test)]
            hold_replies: false,
            #[cfg(test)]
            hold_sync_replies: false,
            #[cfg(test)]
            drop_next_continuation_reply: false,
            #[cfg(test)]
            block_walks: false,
            #[cfg(test)]
            hold_after_build: false,
            #[cfg(test)]
            after_build_waiting: false,
            #[cfg(test)]
            force_wait_receive: None,
            #[cfg(test)]
            force_number_priority: None,
            #[cfg(test)]
            sent_catchup: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn quiet_for_test(&mut self) {
        for state in self.groups.values_mut() {
            state.walk = None;
            state.trigger = false;
            state.pending_ready.clear();
            state.pending_replies.clear();
        }
    }

    fn group_mut(&mut self, group: NodeId) -> &mut GroupCatchUp {
        if self.groups.len() >= MAX_CATCHUP_GROUPS && !self.groups.contains_key(&group) {
            // Bound the volatile table by the existing group-file limit.
            self.groups
                .retain(|_, state| state.walk.is_some() || state.numbers.is_some());
        }
        self.groups.entry(group).or_default()
    }

    fn peer_mut(&mut self, group: NodeId, peer: NodeId) -> &mut PeerCatchUp {
        let state = self.group_mut(group);
        if state.peers.len() >= MAX_REMOTE_MEMBERS && !state.peers.contains_key(&peer) {
            state.peers.retain(|_, p| p.cooldown_until.is_some());
        }
        state.peers.entry(peer).or_default()
    }

    fn projection_lock(&mut self, group: NodeId) -> Arc<tokio::sync::Mutex<()>> {
        if self.projection_locks.len() >= MAX_CATCHUP_GROUPS
            && !self.projection_locks.contains_key(&group)
        {
            self.projection_locks.clear();
        }
        Arc::clone(
            self.projection_locks
                .entry(group)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn seen_frame(
        &mut self,
        peer: NodeId,
        group: NodeId,
        id: Uuid,
        kind: u8,
        now: Instant,
    ) -> bool {
        while self
            .seen_frames
            .front()
            .is_some_and(|row| now.saturating_duration_since(row.at) >= HOUR)
        {
            self.seen_frames.pop_front();
        }
        if self
            .seen_frames
            .iter()
            .any(|row| row.peer == peer && row.group == group && row.id == id && row.kind == kind)
        {
            return true;
        }
        self.seen_frames.push_back(PendingSeenFrame {
            at: now,
            peer,
            group,
            id,
            kind,
        });
        while self.seen_frames.len() > CATCHUP_REPLAY_LOG {
            self.seen_frames.pop_front();
        }
        false
    }

    /// Clear the record reservation only when the reply names the exact exchange it reserved.
    fn clear_record_request_for_reply(
        &mut self,
        peer: NodeId,
        scope: Option<NodeId>,
        record_id: u32,
        id: Uuid,
    ) {
        let key = (peer, scope, record_id);
        if self
            .record_requests
            .get(&key)
            .is_some_and(|(_, expected)| *expected == id)
        {
            self.record_requests.remove(&key);
        }
    }

    fn record_request(
        &mut self,
        peer: NodeId,
        scope: Option<NodeId>,
        record_id: u32,
        group: NodeId,
        id: Uuid,
    ) {
        self.record_requests
            .insert((peer, scope, record_id), (group, id));
    }
}

/// A catch-up request descriptor to queue after the ratchet commit, or a staged walk effect to
/// publish only after that commit (§4.2, step 4a review).
#[derive(Clone, Debug)]
pub(crate) enum DeferredCatchupReply {
    Request(Box<CatchupReplyJob>),
    Effect(Box<CatchupEffect>),
}

#[derive(Clone, Debug)]
pub(crate) struct CatchupEffect {
    inner: EffectKind,
}

#[derive(Clone, Debug)]
enum EffectKind {
    Page(Box<StagedPage>),
    Number(numbers::Report),
    Sync(Box<StagedSync>),
    Quota(Box<StagedSyncRequeue>),
}

#[derive(Clone, Debug)]
struct StagedSyncRequeue {
    group: NodeId,
    peer: NodeId,
    via: Via,
    record_id: Option<u32>,
    id: Uuid,
}

#[derive(Clone, Debug)]
struct StagedPage {
    group: NodeId,
    peer: NodeId,
    via: Via,
    record_id: Option<u32>,
    id: Uuid,
    walk_id: u64,
    walk: Walk,
    finish: Option<PassFinish>,
}

#[derive(Clone, Debug)]
struct StagedSync {
    group: NodeId,
    peer: NodeId,
    via: Via,
    record_id: Option<u32>,
    id: Uuid,
    walk_id: u64,
    decoded: Vec<DecodedSyncItem>,
    per_fp: Vec<(CatchupFingerprint, Intake)>,
    unavailable: Vec<CatchupFingerprint>,
    deferred: Vec<CatchupFingerprint>,
}

#[derive(Clone, Debug)]
struct PassFinish {
    rotate: bool,
    digest: Option<CatalogDigest>,
    /// The supplier gave no usable answer: the failed cooldown applies, not the completed one.
    failed: bool,
}

#[derive(Debug)]
enum SendOutcome {
    Sent,
    Wait(Instant),
    /// Wait for a committed receive on this contact/record (catch-up credit exhausted, session
    /// full, or the record already has an outstanding catch-up request).
    WaitReceive,
    Failed,
}

#[derive(Clone)]
enum RequestSeed {
    Number(crate::groups::admission::Rejoin),
    Walk {
        walk_id: u64,
        phase: WalkPhase,
        after: Option<CatchupFingerprint>,
        known: Option<CatalogDigest>,
        requested: Vec<CatchupFingerprint>,
    },
}

#[derive(Clone)]
enum FrameRole {
    Request(RequestSeed),
    Reply { record: Option<u32> },
}

impl FrameRole {
    fn is_request(&self) -> bool {
        matches!(self, Self::Request(_))
    }
}

struct OutboundReservation {
    lane: Lane,
    at: Instant,
    previous_last: Option<Instant>,
}

fn trim_hour(row: &mut VecDeque<Instant>, now: Instant) {
    while row
        .front()
        .is_some_and(|at| now.saturating_duration_since(*at) >= HOUR)
    {
        row.pop_front();
    }
}

fn fingerprint_bytes(fingerprint: &CatchupFingerprint) -> MessageFingerprint {
    fingerprint.fingerprint()
}

fn payload_group(payload: &Payload) -> Option<NodeId> {
    match payload {
        Payload::GroupMsgHave(have) => Some(have.group_id()),
        Payload::GroupMsgWant(want) => Some(want.group_id),
        Payload::GroupMsgSync(sync) => Some(sync.group_id),
        _ => None,
    }
}

fn payload_id(payload: &Payload) -> Option<Uuid> {
    match payload {
        Payload::GroupMsgHave(have) => Some(have.id()),
        Payload::GroupMsgWant(want) => Some(want.id),
        Payload::GroupMsgSync(sync) => Some(sync.id),
        _ => None,
    }
}

fn is_request_frame(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::GroupMsgWant(_)
            | Payload::GroupMsgHave(GroupMsgHave::Ask { .. })
            | Payload::GroupMsgHave(GroupMsgHave::Number { .. })
    )
}

fn frame_kind_code(payload: &Payload) -> u8 {
    match payload {
        Payload::GroupMsgHave(GroupMsgHave::Ask { .. }) => 1,
        Payload::GroupMsgHave(GroupMsgHave::Page { .. }) => 2,
        Payload::GroupMsgHave(GroupMsgHave::Number { .. }) => 3,
        Payload::GroupMsgHave(GroupMsgHave::NumberReply { .. }) => 4,
        Payload::GroupMsgWant(_) => 5,
        Payload::GroupMsgSync(_) => 6,
        _ => 0,
    }
}

fn canonical_tips(tips: &[LogTip]) -> Vec<LogTip> {
    let mut out = tips.to_vec();
    out.sort_unstable();
    out.dedup();
    out
}

impl GroupCatchUp {
    /// Live traffic can reveal a gap over a relay. Keep that evidence pending
    /// without polling the store until a direct supplier is available.
    fn evidence_due(&self) -> bool {
        self.evidence_dirty && self.walk.is_none() && !self.last_ready.is_empty()
    }

    /// Keep unasked arrivals across successful walks and failed rotations, charging
    /// all of them to the same bounded batch. Never repeat a pass just to fill it.
    fn finish_walk(&mut self) {
        self.walk = None;
        if self.passes_used >= PASSES_PER_TRIGGER {
            self.pending_ready.clear();
        }
        self.trigger = !self.pending_ready.is_empty();
        if !self.trigger {
            self.passes_used = 0;
        }
    }

    fn supplier_bit(&self, supplier: NodeId) -> u32 {
        self.refusing_suppliers
            .iter()
            .position(|peer| *peer == supplier)
            .map_or(0, |index| 1 << index)
    }

    fn push_refused(
        &mut self,
        fingerprint: CatchupFingerprint,
        supplier: NodeId,
        kind: RefusalKind,
        gap: Option<(NodeId, Option<u64>)>,
    ) {
        const { assert!(MAX_REMOTE_MEMBERS <= u32::BITS as usize) };
        if self.supplier_bit(supplier) == 0 && self.refusing_suppliers.len() < MAX_REMOTE_MEMBERS {
            self.refusing_suppliers.push(supplier);
        }
        let excluded = self.supplier_bit(supplier);
        if let Some(row) = self
            .refused
            .iter_mut()
            .find(|row| row.fingerprint == fingerprint)
        {
            row.excluded |= excluded;
            // A signed disposition supersedes an earlier supplier's missing copy.
            // Repeats never re-arm an already reported gap or move the FIFO entry.
            if row.kind == RefusalKind::SupplierExcluded && kind != row.kind {
                row.kind = kind;
                row.gap = gap;
            }
            return;
        }
        while self.refused.len() >= REFUSED_SET_CAP {
            self.refused.pop_front();
        }
        self.refused.push_back(RefusedFingerprint {
            fingerprint,
            excluded,
            kind,
            gap,
        });
    }
}

#[cfg(feature = "test-support")]
impl Node {
    /// Content-free progress for the Android host's software-adapter test.
    /// No control socket or application request exposes this diagnostic.
    pub fn catchup_progress_for_test(&self, group: NodeId, peer: NodeId) -> Value {
        let direct = self.state.group_route_exists(peer);
        let supported = self.state.supplier_ready_v2(group, peer);
        let membership = self.state.catchup_gate_open(group, peer);
        let runtime = self.state.groupmsg.catchup.lock().unwrap();
        let Some(state) = runtime.groups.get(&group) else {
            return json!({"direct":direct,"supported":supported,"membership":membership});
        };
        let row = state.peers.get(&peer);
        let now = Instant::now();
        let remaining = |until: Instant| until.saturating_duration_since(now).as_millis();
        let walk = state.walk.as_ref().map(|walk| {
            let phase = match walk.phase {
                WalkPhase::NeedAsk { .. } => "ask",
                WalkPhase::AwaitingPage => "waiting_page",
                WalkPhase::NeedWant => "want",
                WalkPhase::AwaitingSync => "waiting_sync",
            };
            json!({"phase":phase,"supplier":walk.supplier == peer,"attempt":walk.attempts,
                "retry_ms":walk.retry_at.map(remaining),"waiting_receive":walk.waiting_receive,
                "awaiting_ms":walk.awaiting.as_ref().map(|a| a.sent_at.elapsed().as_millis()),
                "membership_wait_ms":walk.membership_since.map(|at| at.elapsed().as_millis()),
                "wanted":walk.pending_want.len()})
        });
        json!({"direct":direct,"supported":supported,"membership":membership,
            "trigger":state.trigger,"pending":state.pending_ready.contains(&peer),
            "probes":row.map(|r| r.probes_used),
            "cooldown_ms":row.and_then(|r| r.cooldown_until).map(remaining),
            "replies":state.pending_replies.len(),"walk":walk,"stats":format!("{:?}",runtime.stats)})
    }
}

impl State {
    // ---- test hooks ----

    /// Tests only: act like a live-only build and keep automatic catch-up readiness membership
    /// announcements out of tests about another path.
    #[cfg(test)]
    pub(crate) fn quiet_catchup_for_test(&self) {
        self.groupmsg.quiet_for_test();
        self.group_network.suppress_catchup_announce_test(true);
    }

    /// Tests only: let automatic catch-up run again after `quiet_catchup_for_test`, for a test
    /// that needs a deterministic start before exercising catch-up itself.
    #[cfg(test)]
    pub(crate) fn resume_catchup_for_test(&self) {
        self.groupmsg.quiet_catchup.store(false, Ordering::Relaxed);
        self.group_network.suppress_catchup_announce_test(false);
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn speed_up_catchup(&self) {
        {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            runtime.timing = Timing::fast();
            // A walk parked under the real 45 s answer window before the test speed-up should
            // retry now rather than inherit the production deadline. One that already finished
            // must not leave a supplier in the real ten-minute cooldown either.
            let cooled = Instant::now() + runtime.timing.completed_cooldown;
            for state in runtime.groups.values_mut() {
                if let Some(walk) = state.walk.as_mut() {
                    walk.retry_at = None;
                }
                for row in state.peers.values_mut() {
                    row.cooldown_until = row.cooldown_until.map(|until| until.min(cooled));
                }
            }
        }
        self.groupmsg.no_store_repair.store(true, Ordering::Relaxed);
        self.groupmsg.answered.lock().unwrap().clear();
        for row in self.groupmsg.support.lock().unwrap().values_mut() {
            row.last_probe = None;
            row.outstanding = None;
        }
        for row in self.groupmsg.scoped_support.lock().unwrap().values_mut() {
            row.last_probe = None;
            row.outstanding = None;
        }
        self.group_network.set_interval_ms(5);
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_stats(&self) -> CatchUpStats {
        self.groupmsg.catchup.lock().unwrap().stats
    }

    #[cfg(test)]
    pub(crate) fn catchup_reset_test(&self, group: NodeId) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        runtime.stats = CatchUpStats::default();
        runtime.groups.remove(&group);
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_trigger_test(&self, group: NodeId) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let state = runtime.groups.entry(group).or_default();
        state.walk = None;
        state.trigger = true;
        state.evidence_dirty = true;
        state.trigger_generation += 1;
        state.passes_used = 0;
        for row in state.peers.values_mut() {
            row.cooldown_until = None;
        }
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) async fn catchup_select_supplier_test(&self, group: NodeId) -> bool {
        self.choose_and_start_walk(group, Instant::now()).await
    }

    #[cfg(test)]
    pub(crate) fn catchup_block_walks_for_test(&self, block: bool) {
        self.groupmsg.catchup.lock().unwrap().block_walks = block;
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_hold_after_build_test(&self, hold: bool) {
        self.groupmsg.catchup.lock().unwrap().hold_after_build = hold;
    }

    #[cfg(test)]
    pub(crate) fn catchup_after_build_waiting_test(&self) -> bool {
        self.groupmsg.catchup.lock().unwrap().after_build_waiting
    }

    #[cfg(test)]
    pub(crate) fn catchup_membership_ready_test(&self, peer: NodeId, group: NodeId) -> bool {
        self.group_network.membership_ready_test(
            peer,
            group,
            self.groups
                .group_membership_complete(group)
                .unwrap_or(false),
        )
    }

    #[cfg(test)]
    pub(crate) fn catchup_clear_frames(&self, peer: NodeId, group: NodeId) {
        let mut frames = self.groupmsg.frames.lock().unwrap();
        if let Some(row) = frames.get_mut(&(peer, group)) {
            row.seen.clear();
        }
        drop(frames);
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        if let Some(walk) = runtime
            .groups
            .get_mut(&group)
            .and_then(|state| state.walk.as_mut())
            && walk.supplier == peer
        {
            walk.retry_at = None;
        }
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_stage_len(&self, group: NodeId) -> usize {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .map_or(0, |state| state.stage.len())
    }

    #[cfg(test)]
    pub(crate) fn catchup_walk_pages(&self, group: NodeId) -> Option<u32> {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .and_then(|state| state.walk.as_ref())
            .map(|walk| walk.pages)
    }

    #[cfg(test)]
    pub(crate) fn catchup_settled_test(&self, group: NodeId) -> bool {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .is_some_and(|state| {
                state.revision.is_some()
                    && !state.trigger
                    && !state.evidence_due()
                    && !state.refreshing_evidence
                    && state.walk.is_none()
                    && state.pending_replies.is_empty()
            })
    }

    #[cfg(test)]
    pub(crate) fn catchup_has_walk(&self, group: NodeId) -> bool {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .is_some_and(|state| state.walk.is_some())
    }

    #[cfg(test)]
    pub(crate) fn catchup_waiting_for_membership_test(&self, group: NodeId) -> bool {
        let runtime = self.groupmsg.catchup.lock().unwrap();
        let walk = runtime
            .groups
            .get(&group)
            .and_then(|state| state.walk.as_ref());
        walk.is_some_and(|walk| walk.membership_since.is_some())
    }

    #[cfg(test)]
    pub(crate) fn catchup_walk_supplier_test(&self, group: NodeId) -> Option<NodeId> {
        let runtime = self.groupmsg.catchup.lock().unwrap();
        Some(runtime.groups.get(&group)?.walk.as_ref()?.supplier)
    }

    #[cfg(test)]
    pub(crate) fn catchup_cached_digest(
        &self,
        group: NodeId,
        peer: NodeId,
    ) -> Option<CatalogDigest> {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .and_then(|state| state.peers.get(&peer))
            .and_then(|row| row.digest)
    }

    #[cfg(test)]
    pub(crate) fn catchup_cooldown_active(&self, group: NodeId, peer: NodeId) -> bool {
        let runtime = self.groupmsg.catchup.lock().unwrap();
        runtime
            .groups
            .get(&group)
            .and_then(|state| state.peers.get(&peer))
            .and_then(|row| row.cooldown_until)
            .is_some_and(|until| Instant::now() < until)
    }

    #[cfg(test)]
    pub(crate) fn catchup_awaiting_id_test(&self, group: NodeId) -> Option<Uuid> {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .and_then(|state| state.walk.as_ref())
            .and_then(|walk| walk.awaiting.as_ref())
            .map(|awaiting| awaiting.id)
    }

    #[cfg(test)]
    pub(crate) fn catchup_pending_replies_len(&self, group: NodeId) -> usize {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .map_or(0, |state| state.pending_replies.len())
    }

    #[cfg(test)]
    pub(crate) fn catchup_hold_replies_test(&self, hold: bool) {
        self.groupmsg.catchup.lock().unwrap().hold_replies = hold;
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_hold_sync_replies_test(&self, hold: bool) {
        self.groupmsg.catchup.lock().unwrap().hold_sync_replies = hold;
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_drop_next_continuation_reply_test(&self) {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .drop_next_continuation_reply = true;
    }

    #[cfg(test)]
    pub(crate) fn catchup_prefer_supplier_test(&self, group: NodeId, peer: NodeId) {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .group_mut(group)
            .preferred_supplier = Some(peer);
    }

    #[cfg(test)]
    pub(crate) fn catchup_default_timing_test(&self) -> (Duration, Duration, Duration, Duration) {
        let timing = Timing::default();
        (
            timing.answer_wait,
            timing.lane_interval,
            timing.sync_reply_interval,
            timing.failed_cooldown,
        )
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_completed_cooldown_test(&self, completed: Duration) {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .timing
            .completed_cooldown = completed;
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_failed_cooldown_test(&self, failed: Duration) {
        self.groupmsg.catchup.lock().unwrap().timing.failed_cooldown = failed;
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_worker_tick_test(&self, tick: Duration) {
        self.groupmsg.catchup.lock().unwrap().timing.worker_tick = tick;
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_number_wait_cap_test(&self, cap: Duration) {
        self.groupmsg.catchup.lock().unwrap().timing.number_wait_cap = cap;
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_answer_wait_test(&self, wait: Duration) {
        self.groupmsg.catchup.lock().unwrap().timing.answer_wait = wait;
    }

    #[cfg(test)]
    pub(crate) fn catchup_walk_waiting_receive_test(&self, group: NodeId) -> bool {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .and_then(|state| state.walk.as_ref())
            .is_some_and(|walk| walk.waiting_receive)
    }

    #[cfg(test)]
    pub(crate) fn catchup_force_wait_receive_test(&self, peer: Option<NodeId>) {
        self.groupmsg.catchup.lock().unwrap().force_wait_receive = peer;
        self.groupmsg.catchup_wake.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn catchup_force_number_priority_test(&self, peer: Option<NodeId>) {
        self.groupmsg.catchup.lock().unwrap().force_number_priority = peer;
    }

    #[cfg(test)]
    pub(crate) fn catchup_stop_worker_test(&self, stop: bool) {
        self.groupmsg.stepped_catchup.store(stop, Ordering::Relaxed);
        self.groupmsg.catchup_wake.notify_one();
    }

    /// One worker step of the walk at a chosen time, after `catchup_stop_worker_test`.
    #[cfg(test)]
    pub(crate) async fn catchup_drive_walk_test(&self, group: NodeId, now: Instant) {
        self.drive_walk(group, now).await;
    }

    #[cfg(test)]
    pub(crate) fn catchup_walk_attempts_test(&self, group: NodeId) -> Option<u8> {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .and_then(|state| state.walk.as_ref())
            .map(|walk| walk.attempts)
    }

    #[cfg(test)]
    pub(crate) fn catchup_sent_payloads(&self) -> Vec<Payload> {
        self.groupmsg.catchup.lock().unwrap().sent_catchup.clone()
    }

    #[cfg(test)]
    pub(crate) fn catchup_clear_sent_payloads(&self) {
        self.groupmsg.catchup.lock().unwrap().sent_catchup.clear();
    }

    #[cfg(test)]
    pub(crate) fn catchup_set_lane_timing_test(&self, lane: Duration, sync: Duration) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        runtime.timing.lane_interval = lane;
        runtime.timing.sync_reply_interval = sync;
    }

    #[cfg(test)]
    pub(crate) fn catchup_inbound_allow_test(
        &self,
        peer: NodeId,
        group: NodeId,
        payload: &Payload,
    ) -> bool {
        self.inbound_allow(peer, group, payload)
    }

    #[cfg(test)]
    pub(crate) fn catchup_reserve_outbound_test(
        &self,
        peer: NodeId,
        group: NodeId,
        lane: Lane,
        retry_or_number: bool,
    ) -> Result<(), Duration> {
        self.outbound_reserve(peer, group, lane, retry_or_number)
            .map(|_reservation| ())
            .map_err(|until| until.saturating_duration_since(Instant::now()))
    }

    #[cfg(test)]
    pub(crate) fn catchup_history_cache_len(&self, group: NodeId) -> usize {
        self.groupmsg
            .catchup
            .lock()
            .unwrap()
            .groups
            .get(&group)
            .map_or(0, |state| state.history.entries.len())
    }

    // ---- history resolution and projection (§4.2) ----

    async fn resolve_tip_sets(
        &self,
        group: NodeId,
        revision: u64,
        snapshot: &CatchupSnapshot,
        needed: &BTreeSet<Vec<LogTip>>,
    ) -> BTreeMap<Vec<LogTip>, Option<MembershipPeriods>> {
        let mut out = BTreeMap::new();
        let mut missing = Vec::new();
        {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.group_mut(group);
            for tips in needed {
                if let Some(value) = state.history.get(revision, tips) {
                    out.insert(tips.clone(), value);
                } else {
                    missing.push(tips.clone());
                }
            }
        }
        if missing.is_empty() {
            return out;
        }
        let checked: std::collections::HashSet<EventId> =
            snapshot.checked.iter().copied().collect();
        for chunk in missing.chunks(HISTORY_SLICE) {
            let mut resolved = Vec::with_capacity(chunk.len());
            for tips in chunk {
                let history = History::new(snapshot.events.iter());
                let mut resolver = Resolver::default();
                for event in &snapshot.events {
                    if checked.contains(&event.id()) {
                        resolver.seed_checked(event);
                    }
                }
                let value = history
                    .resolution_at(*group.as_bytes(), tips, &mut resolver)
                    .ok()
                    .map(|(resolution, _)| membership_periods(&resolution));
                resolved.push((tips.clone(), value));
            }
            tokio::task::yield_now().await;
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.group_mut(group);
            for (tips, value) in resolved {
                state.history.insert(revision, tips.clone(), value.clone());
                out.insert(tips, value);
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) async fn catchup_catalog_size_for_test(
        &self,
        group: NodeId,
        requester: NodeId,
    ) -> usize {
        let snapshot = self.snapshot_for(group).await.unwrap();
        self.project_catalog(group, &snapshot, requester, snapshot.revision)
            .await
            .unwrap()
            .len()
    }

    async fn project_catalog(
        &self,
        group: NodeId,
        snapshot: &CatchupSnapshot,
        requester: NodeId,
        expected_revision: u64,
    ) -> Option<BTreeSet<MessageFingerprint>> {
        if snapshot.revision != expected_revision {
            return None;
        }
        let Some(period) = snapshot.current_periods.get(&requester) else {
            return Some(BTreeSet::new());
        };
        let mut needed = BTreeSet::new();
        for meta in &snapshot.catalog {
            needed.insert(canonical_tips(&meta.tips));
            if let Some(retract) = &meta.retract {
                needed.insert(canonical_tips(&retract.tips));
            }
        }
        let views = self
            .resolve_tip_sets(group, expected_revision, snapshot, &needed)
            .await;
        let mut eligible = BTreeSet::new();
        for meta in &snapshot.catalog {
            let main_tips = canonical_tips(&meta.tips);
            let main_ok = views
                .get(&main_tips)
                .and_then(|view| view.as_ref())
                .is_some_and(|members| {
                    members.get(&requester) == Some(period) && members.contains_key(&meta.author)
                });
            if !main_ok {
                continue;
            }
            let proof_ok = match &meta.retract {
                Some(retract) => {
                    let tips = canonical_tips(&retract.tips);
                    views
                        .get(&tips)
                        .and_then(|view| view.as_ref())
                        .is_some_and(|members| {
                            members.get(&requester) == Some(period)
                                && members.contains_key(&retract.author)
                        })
                }
                None => true,
            };
            if proof_ok {
                eligible.insert(meta.fingerprint);
            }
        }
        if self
            .groups
            .group_revision(group)
            .unwrap_or(expected_revision)
            != expected_revision
        {
            return None;
        }
        Some(eligible)
    }

    async fn snapshot_for(&self, group: NodeId) -> Result<CatchupSnapshot> {
        self.groups
            .message_catchup_snapshot(Arc::clone(&self.identity), group)
            .await
    }

    async fn build_have_reply(
        &self,
        group: NodeId,
        requester: NodeId,
        request: &GroupMsgHave,
    ) -> Option<BuiltReply> {
        let lock = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            runtime.projection_lock(group)
        };
        let _guard = lock.lock().await;
        let revision;
        let payload = match request {
            GroupMsgHave::Ask {
                id, after, known, ..
            } => {
                let snapshot = self.snapshot_for(group).await.ok()?;
                revision = snapshot.revision;
                let eligible = self
                    .project_catalog(group, &snapshot, requester, revision)
                    .await?;
                let list: Vec<MessageFingerprint> = eligible.iter().copied().collect();
                let digest = catalog_digest(group, requester, &list);
                let after_fp = after.0.map(CatchupFingerprint::fingerprint);
                if after_fp.is_none() && known.0 == Some(digest) {
                    Payload::GroupMsgHave(GroupMsgHave::Page {
                        id: *id,
                        group_id: group,
                        after: Required::none(),
                        next: Required::none(),
                        state: PageState::Same,
                        items: Vec::new(),
                        digest: Required::some(digest),
                    })
                } else {
                    let mut items: Vec<MessageFingerprint> = eligible
                        .iter()
                        .copied()
                        .filter(|fp| after_fp.is_none_or(|after| *fp > after))
                        .collect();
                    let more = items.len() > MAX_HAVE_PAGE_ITEMS;
                    items.truncate(MAX_HAVE_PAGE_ITEMS);
                    let next = if more {
                        items
                            .last()
                            .copied()
                            .map(CatchupFingerprint::from_fingerprint)
                    } else {
                        None
                    };
                    let terminal_digest = if next.is_none() { Some(digest) } else { None };
                    Payload::GroupMsgHave(GroupMsgHave::Page {
                        id: *id,
                        group_id: group,
                        after: Required(after.0),
                        next: Required(next),
                        state: PageState::Page,
                        items: items
                            .into_iter()
                            .map(CatchupFingerprint::from_fingerprint)
                            .collect(),
                        digest: Required(terminal_digest),
                    })
                }
            }
            GroupMsgHave::Number { id, .. } => {
                revision = self.groups.group_revision(group)?;
                let proof = self
                    .groups
                    .message_catchup_number(Arc::clone(&self.identity), group, requester)
                    .await
                    .ok()?
                    .map(|(retract, wire)| {
                        let wire = URL_SAFE_NO_PAD.encode(wire);
                        if retract {
                            pathweft_core::NumberProof::Retract { wire }
                        } else {
                            pathweft_core::NumberProof::Stub { wire }
                        }
                    });
                Payload::GroupMsgHave(GroupMsgHave::NumberReply {
                    id: *id,
                    group_id: group,
                    proof: Required(proof),
                })
            }
            _ => return None,
        };
        if payload.validate().is_err() {
            return None;
        }
        Some(BuiltReply { payload, revision })
    }

    async fn build_want_reply(
        &self,
        group: NodeId,
        requester: NodeId,
        want: &GroupMsgWant,
    ) -> Option<BuiltReply> {
        let lock = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            runtime.projection_lock(group)
        };
        let _guard = lock.lock().await;
        let snapshot = self.snapshot_for(group).await.ok()?;
        let revision = snapshot.revision;
        let allowed = self
            .project_catalog(group, &snapshot, requester, revision)
            .await?;
        let requested: Vec<MessageFingerprint> =
            want.ids.iter().map(|fp| fp.fingerprint()).collect();
        let offers = self
            .groups
            .message_catchup_serve(
                Arc::clone(&self.identity),
                group,
                requested,
                allowed,
                revision,
            )
            .await
            .ok()??;
        let mut items = Vec::new();
        let mut unavailable = Vec::new();
        let mut deferred = Vec::new();
        let mut raw_bytes = 0usize;
        for (fingerprint, offer) in want.ids.iter().zip(offers) {
            let item = match offer {
                ServedCatchup::Unavailable => {
                    unavailable.push(*fingerprint);
                    continue;
                }
                ServedCatchup::Message { wire } => {
                    if wire.len() > pathweft_core::group::MAX_MESSAGE_WIRE {
                        unavailable.push(*fingerprint);
                        continue;
                    }
                    SyncItem::Message {
                        wire: URL_SAFE_NO_PAD.encode(&wire),
                    }
                }
                ServedCatchup::Retract { wire } => {
                    if wire.len() > pathweft_core::group::MAX_SIGNED_BYTES {
                        unavailable.push(*fingerprint);
                        continue;
                    }
                    SyncItem::Retract {
                        wire: URL_SAFE_NO_PAD.encode(&wire),
                    }
                }
                ServedCatchup::RetractedStub { stub, retract } => {
                    if stub.len() > pathweft_core::group::MAX_SIGNED_BYTES
                        || retract.len() > pathweft_core::group::MAX_SIGNED_BYTES
                    {
                        unavailable.push(*fingerprint);
                        continue;
                    }
                    SyncItem::RetractedStub {
                        stub: URL_SAFE_NO_PAD.encode(&stub),
                        retract_wire: URL_SAFE_NO_PAD.encode(&retract),
                    }
                }
            };
            let Ok(decoded) = item.decode(group) else {
                unavailable.push(*fingerprint);
                continue;
            };
            if decoded.fingerprint() != *fingerprint {
                unavailable.push(*fingerprint);
                continue;
            }
            let bytes = decoded.raw_bytes();
            if items.len() >= MAX_SYNC_ITEMS
                || raw_bytes.saturating_add(bytes) > MAX_SYNC_ITEM_BYTES
            {
                if items.is_empty() {
                    unavailable.push(*fingerprint);
                } else {
                    deferred.push(*fingerprint);
                }
                continue;
            }
            raw_bytes += bytes;
            items.push(item);
        }
        let payload = Payload::GroupMsgSync(GroupMsgSync {
            id: want.id,
            group_id: group,
            items,
            unavailable,
            deferred,
        });
        if payload.validate().is_err() {
            return None;
        }
        Some(BuiltReply { payload, revision })
    }

    // ---- outbound gates ----

    fn receive_reserve_wait(&self, peer: NodeId, group: NodeId) -> Option<Instant> {
        let now = Instant::now();
        let frames = self.groupmsg.frames.lock().unwrap();
        let row = frames.get(&(peer, group))?;
        let count = row
            .seen
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < HOUR)
            .count();
        if count >= RECEIVE_RESERVE {
            row.seen
                .iter()
                .copied()
                .find(|at| now.saturating_duration_since(*at) < HOUR)
                .map(|at| at + HOUR)
        } else {
            None
        }
    }

    /// Reserve the outbound lane slot, hourly allowance and pacing atomically BEFORE sealing, so
    /// two concurrent senders cannot both pass the same gate. The caller cancels the reservation
    /// if the frame is not transmitted.
    fn outbound_reserve(
        &self,
        peer: NodeId,
        group: NodeId,
        lane: Lane,
        retry_or_number: bool,
    ) -> Result<OutboundReservation, Instant> {
        let now = Instant::now();
        let reserve_wait = if lane == Lane::Want {
            self.receive_reserve_wait(peer, group)
        } else {
            None
        };
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        let row = runtime.peer_mut(group, peer);
        trim_hour(&mut row.have_out, now);
        trim_hour(&mut row.want_out, now);
        let mut wait: Option<Instant> = None;
        let direction = match lane {
            Lane::HaveAsk => {
                let count = row.have_out.len();
                let limit = if retry_or_number {
                    HAVE_PER_HOUR
                } else {
                    HAVE_NORMAL
                };
                if count >= limit {
                    wait = row.have_out.front().map(|at| *at + HOUR);
                }
                row.last_have_ask
            }
            Lane::HaveReply => {
                let count = row.have_out.len();
                let limit = if retry_or_number {
                    HAVE_PER_HOUR
                } else {
                    HAVE_NORMAL
                };
                if count >= limit {
                    wait = row.have_out.front().map(|at| *at + HOUR);
                }
                row.last_have_reply
            }
            Lane::Want => {
                if row.want_out.len() >= WANT_PER_HOUR {
                    wait = row.want_out.front().map(|at| *at + HOUR);
                }
                row.last_want
            }
            Lane::SyncReply => {
                if row.last_sync_reply.is_some_and(|at| {
                    now.saturating_duration_since(at) < timing.sync_reply_interval
                }) {
                    wait = row
                        .last_sync_reply
                        .map(|at| at + timing.sync_reply_interval);
                }
                row.last_sync_reply
            }
        };
        let interval = match lane {
            Lane::SyncReply => timing.sync_reply_interval,
            Lane::HaveAsk | Lane::HaveReply | Lane::Want => timing.lane_interval,
        };
        if let Some(last) = direction
            && now.saturating_duration_since(last) < interval
        {
            let due = last + interval;
            wait = Some(wait.map_or(due, |old| old.min(due)));
        }
        if let Some(due) = reserve_wait {
            wait = Some(wait.map_or(due, |old| old.min(due)));
        }
        if let Some(at) = wait {
            return Err(at);
        }
        let previous_last = match lane {
            Lane::HaveAsk => {
                let previous = row.last_have_ask;
                row.have_out.push_back(now);
                row.last_have_ask = Some(now);
                previous
            }
            Lane::HaveReply => {
                let previous = row.last_have_reply;
                row.have_out.push_back(now);
                row.last_have_reply = Some(now);
                previous
            }
            Lane::Want => {
                let previous = row.last_want;
                row.want_out.push_back(now);
                row.last_want = Some(now);
                previous
            }
            Lane::SyncReply => {
                let previous = row.last_sync_reply;
                row.last_sync_reply = Some(now);
                previous
            }
        };
        Ok(OutboundReservation {
            lane,
            at: now,
            previous_last,
        })
    }

    fn outbound_cancel(&self, peer: NodeId, group: NodeId, reservation: &OutboundReservation) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let row = runtime.peer_mut(group, peer);
        match reservation.lane {
            Lane::HaveAsk => {
                if let Some(pos) = row.have_out.iter().rposition(|at| *at == reservation.at) {
                    row.have_out.remove(pos);
                }
                row.last_have_ask = reservation.previous_last;
            }
            Lane::HaveReply => {
                if let Some(pos) = row.have_out.iter().rposition(|at| *at == reservation.at) {
                    row.have_out.remove(pos);
                }
                row.last_have_reply = reservation.previous_last;
            }
            Lane::Want => {
                if let Some(pos) = row.want_out.iter().rposition(|at| *at == reservation.at) {
                    row.want_out.remove(pos);
                }
                row.last_want = reservation.previous_last;
            }
            Lane::SyncReply => {
                row.last_sync_reply = reservation.previous_last;
            }
        }
    }

    /// Inbound lane pacing and hourly allowance, charged before any projection (§4.2).
    fn inbound_allow(&self, peer: NodeId, group: NodeId, payload: &Payload) -> bool {
        let now = Instant::now();
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        let row = runtime.peer_mut(group, peer);
        trim_hour(&mut row.have_in, now);
        trim_hour(&mut row.want_in, now);
        match payload {
            Payload::GroupMsgHave(have) => {
                // Requests and replies cross during simultaneous walks. Pace them in
                // separate lanes, just as on send, but share the hourly Have allowance.
                let last = match have {
                    GroupMsgHave::Ask { .. } | GroupMsgHave::Number { .. } => {
                        &mut row.last_have_ask_in
                    }
                    GroupMsgHave::Page { .. } | GroupMsgHave::NumberReply { .. } => {
                        &mut row.last_have_reply_in
                    }
                };
                if row.have_in.len() >= HAVE_PER_HOUR
                    || last.is_some_and(|last| {
                        now.saturating_duration_since(last) < timing.lane_interval
                    })
                {
                    return false;
                }
                row.have_in.push_back(now);
                *last = Some(now);
            }
            Payload::GroupMsgWant(_) => {
                if row.want_in.len() >= WANT_PER_HOUR
                    || row.last_want_in.is_some_and(|last| {
                        now.saturating_duration_since(last) < timing.lane_interval
                    })
                {
                    return false;
                }
                row.want_in.push_back(now);
                row.last_want_in = Some(now);
            }
            Payload::GroupMsgSync(_) => {
                if row.last_sync_in.is_some_and(|last| {
                    now.saturating_duration_since(last) < timing.sync_reply_interval
                }) {
                    return false;
                }
                row.last_sync_in = Some(now);
            }
            _ => {}
        }
        true
    }

    fn register_awaiting(
        &self,
        group: NodeId,
        supplier: NodeId,
        id: Uuid,
        seed: &RequestSeed,
        binding: RequestBinding,
    ) -> bool {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let wait = runtime.timing.answer_wait;
        let Some(state) = runtime.groups.get_mut(&group) else {
            return false;
        };
        let RequestSeed::Walk {
            walk_id,
            phase,
            after,
            known,
            requested,
        } = seed
        else {
            return state
                .numbers
                .as_mut()
                .is_some_and(|numbers| numbers.register(seed, supplier, id, binding, wait));
        };
        let Some(walk) = state.walk.as_mut() else {
            return false;
        };
        if walk.id != *walk_id || walk.supplier != supplier || walk.awaiting.is_some() {
            return false;
        }
        walk.awaiting = Some(Awaiting {
            id,
            binding,
            sent_at: Instant::now(),
            after: *after,
            known: *known,
            requested: requested.clone(),
        });
        walk.asked = true;
        walk.phase = phase.clone();
        true
    }

    fn unregister_awaiting(&self, group: NodeId, supplier: NodeId, id: Uuid) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        if let Some(numbers) = runtime
            .groups
            .get_mut(&group)
            .and_then(|state| state.numbers.as_mut())
        {
            numbers.unregister(supplier, id);
        }
        if let Some(state) = runtime.groups.get_mut(&group)
            && let Some(walk) = state.walk.as_mut()
            && walk.supplier == supplier
            && walk
                .awaiting
                .as_ref()
                .is_some_and(|awaiting| awaiting.id == id)
        {
            walk.awaiting = None;
        }
    }

    // ---- sending frames ----

    #[allow(clippy::too_many_arguments)]
    async fn send_contact_frame(
        &self,
        group: NodeId,
        peer: NodeId,
        key: PublicKey,
        payload: &Payload,
        lane: Lane,
        retry_or_number: bool,
        role: FrameRole,
        write_check: Option<CatchupReplyWrite>,
    ) -> SendOutcome {
        if self.is_blocked(&peer) && !write_check.is_some_and(|check| check.empty_only) {
            return SendOutcome::Failed;
        }
        // D-52: a catch-up frame is direct only over a Protected Link with an authenticated peer
        // key. Never ask over a legacy plain link.
        if !self.protected_links {
            return SendOutcome::Failed;
        }
        // Check the direct route BEFORE reserving capacity or spending a credit (§4.1).
        if self.group_direct_hop(peer).is_none() {
            return SendOutcome::Failed;
        }
        let reservation = match self.outbound_reserve(peer, group, lane, retry_or_number) {
            Ok(reservation) => reservation,
            Err(until) => return SendOutcome::Wait(until),
        };
        let Some(request_id) = payload_id(payload) else {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        };
        #[cfg(test)]
        if self.groupmsg.catchup.lock().unwrap().force_wait_receive == Some(peer) {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::WaitReceive;
        }
        let mut outer_payload = payload.clone();
        let mut binding = RequestBinding::ContactPlain;
        let is_request = role.is_request();
        let is_plain_reply = matches!(role, FrameRole::Reply { record: None });
        let seed = match &role {
            FrameRole::Request(seed) => Some(seed.clone()),
            FrameRole::Reply { .. } => None,
        };
        if let FrameRole::Reply {
            record: Some(record_id),
        } = role
        {
            let Some(sessions) = &self.sessions else {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            let Ok(guard) = sessions.lock(peer).await else {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            #[cfg(test)]
            if self.groupmsg.quiet_catchup.load(Ordering::Relaxed) {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
            if let Some(check) = write_check
                && !self
                    .catchup_reply_write_admissible(group, peer, Via::Contact, payload, check)
                    .await
            {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
            if self.group_copy_allowed(group, peer).ok() != Some(key) {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
            let Some(inner) = Inner::from_payload(request_id, payload) else {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            let plaintext = match inner.to_bytes() {
                Ok(bytes) => bytes,
                Err(_) => {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            let sealed = match sessions.encrypt_catchup_on_locked(&guard, record_id, &plaintext) {
                Ok(sealed) => sealed,
                Err(_) => {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            #[cfg(test)]
            self.groupmsg
                .counters
                .steps_spent
                .fetch_add(1, Ordering::Relaxed);
            outer_payload = Payload::secure(&sealed.header, &sealed.ciphertext);
            binding = RequestBinding::ContactRatchet(sealed.record_id);
            drop(guard);
        } else if is_plain_reply {
            // A plain contact request gets a plain reply, rechecked before the seal too.
            if let Some(check) = write_check
                && !self
                    .catchup_reply_write_admissible(group, peer, Via::Contact, payload, check)
                    .await
            {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
        } else if let Some(sessions) = &self.sessions {
            let Ok(guard) = sessions.lock(peer).await else {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            #[cfg(test)]
            if self.groupmsg.quiet_catchup.load(Ordering::Relaxed) {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
            let speaks = sessions.peer_speaks_locked(&guard).unwrap_or(false)
                || sessions.peer_secure_seen_locked(&guard).unwrap_or(false);
            let active = sessions.active_summary_locked(&guard).ok().flatten();
            if active.is_some() || speaks {
                if active.is_none() {
                    let now = match self.session_now_ms() {
                        Ok(now) => now,
                        Err(_) => {
                            self.outbound_cancel(peer, group, &reservation);
                            return SendOutcome::Failed;
                        }
                    };
                    if self
                        .ensure_session_locked(sessions, &guard, peer, key, now)
                        .is_err()
                    {
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::WaitReceive;
                    }
                }
                let summary = sessions.active_summary_locked(&guard).ok().flatten();
                let Some(summary) = summary else {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::WaitReceive;
                };
                if is_request {
                    let runtime = self.groupmsg.catchup.lock().unwrap();
                    if runtime
                        .record_requests
                        .contains_key(&(peer, None, summary.id))
                    {
                        drop(runtime);
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::WaitReceive;
                    }
                }
                let Some(inner) = Inner::from_payload(request_id, payload) else {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                };
                let plaintext = match inner.to_bytes() {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::Failed;
                    }
                };
                let sealed = match sessions.encrypt_catchup_locked(&guard, &plaintext) {
                    Ok(sealed) => sealed,
                    Err(error) => {
                        if matches!(
                            error.downcast_ref::<SessionError>(),
                            Some(SessionError::CatchUpExhausted) | Some(SessionError::SessionFull)
                        ) {
                            drop(guard);
                            self.outbound_cancel(peer, group, &reservation);
                            return SendOutcome::WaitReceive;
                        }
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::Failed;
                    }
                };
                #[cfg(test)]
                self.groupmsg
                    .counters
                    .steps_spent
                    .fetch_add(1, Ordering::Relaxed);
                if is_request {
                    let mut runtime = self.groupmsg.catchup.lock().unwrap();
                    runtime.record_request(peer, None, sealed.record_id, group, request_id);
                }
                outer_payload = Payload::secure(&sealed.header, &sealed.ciphertext);
                binding = RequestBinding::ContactRatchet(sealed.record_id);
            }
            drop(guard);
        }
        let payload_bytes = match serde_json::to_vec(payload) {
            Ok(bytes) => bytes,
            Err(_) => {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
        };
        if payload_bytes.len() > MAX_CATCHUP_PAYLOAD_BYTES {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        let mut packet = match self.identity.seal(key, outer_payload) {
            Ok(packet) => packet,
            Err(_) => {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
        };
        packet.remaining_hops = 1;
        if let Some(seed) = seed
            && !self.register_awaiting(group, peer, request_id, &seed, binding)
        {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        let hop = match self.group_hop(&mut packet) {
            Ok(Some(hop)) => hop,
            _ => {
                self.outbound_cancel(peer, group, &reservation);
                self.unregister_awaiting(group, peer, request_id);
                return SendOutcome::Failed;
            }
        };
        let written = AtomicBool::new(false);
        let admit = async {
            let Some(check) = write_check else {
                self.refuse_blocked(&peer)?;
                return Ok(false);
            };
            ensure!(
                self.catchup_reply_write_admissible(group, peer, Via::Contact, payload, check)
                    .await,
                "catch-up reply no longer eligible"
            );
            Ok(check.empty_only)
        };
        match self
            .transmit_catchup_group(&packet, hop, &written, group, key, admit)
            .await
        {
            Ok(()) => SendOutcome::Sent,
            Err(_) => {
                if !written.load(Ordering::SeqCst) {
                    self.outbound_cancel(peer, group, &reservation);
                    self.unregister_awaiting(group, peer, request_id);
                }
                SendOutcome::Failed
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_scoped_frame(
        &self,
        group: NodeId,
        peer: NodeId,
        payload: &Payload,
        lane: Lane,
        retry_or_number: bool,
        role: FrameRole,
        write_check: Option<CatchupReplyWrite>,
    ) -> SendOutcome {
        let Ok(key) = self.scoped_authorized(group, peer) else {
            return SendOutcome::Failed;
        };
        if !self.has_scoped_route(group, peer) || !self.scoped_proven(group, peer) {
            return SendOutcome::Failed;
        }
        let is_request = role.is_request();
        if is_request && !self.groupmsg.supports_scoped_catchup(group, peer) {
            return SendOutcome::Failed;
        }
        let reservation = match self.outbound_reserve(peer, group, lane, retry_or_number) {
            Ok(reservation) => reservation,
            Err(until) => return SendOutcome::Wait(until),
        };
        let Some(request_id) = payload_id(payload) else {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        };
        let Some(store) = &self.sessions else {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        };
        let Ok(guard) = store.lock_group(peer, group).await else {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        };
        #[cfg(test)]
        if self.groupmsg.quiet_catchup.load(Ordering::Relaxed) {
            drop(guard);
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        if self.scoped_authorized(group, peer).ok() != Some(key)
            || !self.has_scoped_route(group, peer)
            || !self.scoped_proven(group, peer)
        {
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        if let Some(check) = write_check
            && !self
                .catchup_reply_write_admissible(group, peer, Via::Scoped, payload, check)
                .await
        {
            drop(guard);
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        let seed = match &role {
            FrameRole::Request(seed) => Some(seed.clone()),
            FrameRole::Reply { .. } => None,
        };
        let reply_record = match role {
            FrameRole::Reply { record } => Some(record),
            FrameRole::Request(_) => None,
        };
        let (sealed, binding) = if let FrameRole::Reply {
            record: Some(record_id),
        } = role
        {
            let Some(inner) = Inner::from_payload(request_id, payload) else {
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            let plaintext = match inner.to_bytes() {
                Ok(bytes) => bytes,
                Err(_) => {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            let sealed = match store.encrypt_catchup_on_locked(&guard, record_id, &plaintext) {
                Ok(sealed) => sealed,
                Err(_) => {
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            (sealed, RequestBinding::Scoped(record_id))
        } else {
            let _ = reply_record;
            let active = store.active_summary_locked(&guard).ok().flatten();
            // Simultaneous scoped Hello initiations can retire one of the
            // records. An answer must use the request's exact record, so let
            // membership establish the survivor before starting the window.
            if matches!(seed, Some(RequestSeed::Number(_)))
                && !active.as_ref().is_some_and(|record| record.established)
            {
                self.outbound_cancel(peer, group, &reservation);
                self.group_network.announce(peer, group);
                return SendOutcome::WaitReceive;
            }
            if active.is_none() {
                if is_request {
                    let Some(hello) = store.peer_hello_locked(&guard).ok().flatten() else {
                        drop(guard);
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::WaitReceive;
                    };
                    let Ok(session) = ratchet::start_group_session(
                        &self.identity,
                        key,
                        group,
                        Some(hello),
                        *random_secret(),
                        *random_secret(),
                    ) else {
                        drop(guard);
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::Failed;
                    };
                    let Some(init) = session.init() else {
                        drop(guard);
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::Failed;
                    };
                    let now = match self.session_now_ms() {
                        Ok(now) => now,
                        Err(_) => {
                            drop(guard);
                            self.outbound_cancel(peer, group, &reservation);
                            return SendOutcome::Failed;
                        }
                    };
                    if store
                        .begin_session_initiator_locked(
                            &guard,
                            &session,
                            FirstFlight::Hello,
                            init.ek_pub,
                            now,
                        )
                        .is_err()
                    {
                        drop(guard);
                        self.outbound_cancel(peer, group, &reservation);
                        return SendOutcome::Failed;
                    }
                } else {
                    drop(guard);
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            }
            let summary = match store.active_summary_locked(&guard).ok().flatten() {
                Some(summary) => summary,
                None => {
                    drop(guard);
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            if is_request {
                let runtime = self.groupmsg.catchup.lock().unwrap();
                if runtime
                    .record_requests
                    .contains_key(&(peer, Some(group), summary.id))
                {
                    drop(runtime);
                    drop(guard);
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::WaitReceive;
                }
            }
            if !is_request {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            }
            let Some(inner) = Inner::from_payload(request_id, payload) else {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                return SendOutcome::Failed;
            };
            let plaintext = match inner.to_bytes() {
                Ok(bytes) => bytes,
                Err(_) => {
                    drop(guard);
                    self.outbound_cancel(peer, group, &reservation);
                    return SendOutcome::Failed;
                }
            };
            let sealed = match store.encrypt_catchup_locked(&guard, &plaintext) {
                Ok(sealed) => sealed,
                Err(error) => {
                    let exhausted = matches!(
                        error.downcast_ref::<SessionError>(),
                        Some(SessionError::CatchUpExhausted) | Some(SessionError::SessionFull)
                    );
                    drop(guard);
                    self.outbound_cancel(peer, group, &reservation);
                    return if exhausted {
                        SendOutcome::WaitReceive
                    } else {
                        SendOutcome::Failed
                    };
                }
            };
            (sealed, RequestBinding::Scoped(summary.id))
        };
        #[cfg(test)]
        self.groupmsg
            .counters
            .steps_spent
            .fetch_add(1, Ordering::Relaxed);
        if is_request {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            runtime.record_request(peer, Some(group), sealed.record_id, group, request_id);
        }
        let packet = match self.scoped_secure_packet(group, key, sealed) {
            Ok(packet) => packet,
            Err(_) => {
                drop(guard);
                self.outbound_cancel(peer, group, &reservation);
                self.unregister_awaiting(group, peer, request_id);
                return SendOutcome::Failed;
            }
        };
        if let Some(seed) = seed
            && !self.register_awaiting(group, peer, request_id, &seed, binding)
        {
            drop(guard);
            self.outbound_cancel(peer, group, &reservation);
            return SendOutcome::Failed;
        }
        drop(guard);
        let written = AtomicBool::new(false);
        let result = async {
            let link = self.scoped_link(group, peer).await?;
            if let Some(check) = write_check {
                ensure!(
                    self.catchup_reply_write_admissible(group, peer, Via::Scoped, payload, check)
                        .await,
                    "scoped catch-up reply changed while connecting"
                );
            }
            self.scoped_write(&link, group, peer, &packet, Some(&written))
                .await
        }
        .await;
        match result {
            Ok(()) => SendOutcome::Sent,
            Err(_) => {
                if !written.load(Ordering::SeqCst) {
                    self.outbound_cancel(peer, group, &reservation);
                    self.unregister_awaiting(group, peer, request_id);
                }
                SendOutcome::Failed
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_frame(
        &self,
        group: NodeId,
        peer: NodeId,
        via: Via,
        payload: &Payload,
        lane: Lane,
        retry_or_number: bool,
        role: FrameRole,
        write_check: Option<CatchupReplyWrite>,
    ) -> SendOutcome {
        #[cfg(test)]
        if self.groupmsg.quiet_catchup.load(Ordering::Relaxed) {
            return SendOutcome::Failed;
        }
        let outcome = match via {
            Via::Contact => {
                let Ok(key) = self.group_copy_allowed(group, peer) else {
                    return SendOutcome::Failed;
                };
                self.send_contact_frame(
                    group,
                    peer,
                    key,
                    payload,
                    lane,
                    retry_or_number,
                    role,
                    write_check,
                )
                .await
            }
            Via::Scoped => {
                self.send_scoped_frame(
                    group,
                    peer,
                    payload,
                    lane,
                    retry_or_number,
                    role,
                    write_check,
                )
                .await
            }
        };
        if matches!(outcome, SendOutcome::Sent) {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            #[cfg(test)]
            {
                if runtime.sent_catchup.len() >= 512 {
                    runtime.sent_catchup.remove(0);
                }
                runtime.sent_catchup.push(payload.clone());
            }
            match payload {
                Payload::GroupMsgHave(GroupMsgHave::Ask { .. }) => {
                    runtime.stats.have_asks_sent += 1
                }
                Payload::GroupMsgHave(GroupMsgHave::Page { .. })
                | Payload::GroupMsgHave(GroupMsgHave::NumberReply { .. }) => {
                    runtime.stats.have_pages_sent += 1
                }
                Payload::GroupMsgWant(_) => runtime.stats.wants_sent += 1,
                Payload::GroupMsgSync(_) => runtime.stats.syncs_sent += 1,
                _ => {}
            }
        }
        outcome
    }

    /// Queue a request descriptor (or later send a built reply); the worker rebuilds replies at
    /// write time, so prepared data cannot outlive a removal, block or retract.
    pub(crate) async fn deliver_catchup_reply(
        &self,
        _peer: NodeId,
        _via: Via,
        reply: DeferredCatchupReply,
    ) {
        match reply {
            DeferredCatchupReply::Request(job) => {
                let now = Instant::now();
                if now >= job.expires {
                    return;
                }
                let runtime = &self.groupmsg;
                let mut catchup = runtime.catchup.lock().unwrap();
                let state = catchup.group_mut(job.group);
                let lane = job.request.reply_lane();
                if state.pending_replies.len() < MAX_REMOTE_MEMBERS * MAX_PENDING_REPLIES_PER_PAIR {
                    state
                        .pending_replies
                        .insert((job.requester, lane as u8), *job);
                }
                drop(catchup);
                runtime.catchup_wake.notify_one();
            }
            DeferredCatchupReply::Effect(effect) => {
                self.apply_catchup_effect(*effect);
                self.groupmsg.catchup_wake.notify_one();
            }
        }
    }

    /// Recheck at write admission, after the session lock wait and before the seal: the job has
    /// not expired, the requester is still authorized (the revision is unchanged or the check
    /// passes again), and every carried Sync item is still exactly what the store serves.
    async fn catchup_reply_write_admissible(
        &self,
        group: NodeId,
        peer: NodeId,
        via: Via,
        payload: &Payload,
        check: CatchupReplyWrite,
    ) -> bool {
        if Instant::now() >= check.expires {
            return false;
        }
        // A membership change since projection makes the reply stale even if the requester
        // still belongs: history eligibility may have changed.
        if self.groups.group_revision(group) != Some(check.revision) {
            return false;
        }
        if !self.catchup_reply_authorized(group, peer, via) {
            return false;
        }
        if check.empty_only {
            return via == Via::Contact;
        }
        if self.is_blocked(&peer) {
            return false;
        }
        let Payload::GroupMsgSync(sync) = payload else {
            return true;
        };
        let Ok(decoded) = sync.decode_items() else {
            return false;
        };
        let mut expected = Vec::with_capacity(decoded.len());
        for item in decoded {
            let fingerprint = item.fingerprint().fingerprint();
            let offer = match item {
                DecodedSyncItem::Message { wire, .. } => ServedCatchup::Message { wire },
                DecodedSyncItem::Retract { wire, .. } => ServedCatchup::Retract { wire },
                DecodedSyncItem::RetractedStub {
                    stub_wire,
                    retract_wire,
                    ..
                } => ServedCatchup::RetractedStub {
                    stub: stub_wire,
                    retract: retract_wire,
                },
            };
            expected.push((fingerprint, offer));
        }
        let valid = self
            .groups
            .message_catchup_reply_valid(Arc::clone(&self.identity), group, expected)
            .await
            .unwrap_or(false);
        valid
            && !self.is_blocked(&peer)
            && Instant::now() < check.expires
            && self.groups.group_revision(group) == Some(check.revision)
    }

    fn catchup_reply_authorized(&self, group: NodeId, peer: NodeId, via: Via) -> bool {
        match via {
            Via::Contact => self.group_copy_allowed(group, peer).is_ok(),
            Via::Scoped => self.catchup_authorized(group, peer, via),
        }
    }

    fn catchup_authorized(&self, group: NodeId, peer: NodeId, via: Via) -> bool {
        match via {
            Via::Contact => {
                if self.is_blocked(&peer) {
                    return false;
                }
                let contacts = self.contacts.read().unwrap();
                self.groups
                    .is_current_member(group, self.identity.id(), peer)
                    && self.groups.allows_replacement(group, peer, &contacts)
            }
            Via::Scoped => {
                self.scoped_authorized(group, peer).is_ok()
                    && self.has_scoped_route(group, peer)
                    && self.scoped_proven(group, peer)
            }
        }
    }

    // ---- incoming frames ----

    /// Filter before the personal session commits. A shared group elsewhere
    /// must not admit an unrelated request or a reply from a blocked supplier.
    pub(in crate::node) fn blocked_catchup_request(
        &self,
        inner: &Inner,
        key: PublicKey,
        link: Option<&crate::protected::LinkContext>,
        wrapped: bool,
    ) -> bool {
        let group = match inner {
            Inner::GroupMsgHave(
                GroupMsgHave::Ask { group_id, .. } | GroupMsgHave::Number { group_id, .. },
            ) => *group_id,
            Inner::GroupMsgWant(want) => want.group_id,
            _ => return false,
        };
        !wrapped
            && super::catchup_lane(link, &key, group) == CatchupLane::Direct
            && self.group_copy_allowed(group, key.node_id()).ok() == Some(key)
    }

    pub(super) async fn receive_catchup_payload(
        &self,
        peer: NodeId,
        via: Via,
        record_id: Option<u32>,
        lane: CatchupLane,
        payload: Payload,
    ) -> Result<Option<DeferredCatchupReply>> {
        let runtime = &self.groupmsg;
        let Some(group) = payload_group(&payload) else {
            return Ok(None);
        };
        if self.public_relay || !self.groups.knows_group(group) {
            runtime.refuse_on(via, "unknown_group");
            return Ok(None);
        }
        match lane {
            CatchupLane::Direct => {}
            CatchupLane::NonDirect => {
                self.group_network.drop("non_direct");
                runtime.refuse_on(via, "non_direct");
                return Ok(None);
            }
            CatchupLane::Redelivery => {
                self.group_network.drop("redelivery");
                runtime.refuse_on(via, "redelivery");
                return Ok(None);
            }
        }
        #[cfg(test)]
        if runtime.quiet_catchup.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let owner = self.identity.id();
        let contact_member = {
            let contacts = self.contacts.read().unwrap();
            self.groups.is_current_member(group, owner, peer)
                && self.groups.allows_replacement(group, peer, &contacts)
        };
        let scoped_member = via == Via::Scoped
            && self.scoped_authorized(group, peer).is_ok()
            && self.has_scoped_route(group, peer)
            && self.scoped_proven(group, peer);
        let is_reply = !is_request_frame(&payload);
        let empty_only = via == Via::Contact && self.is_blocked(&peer);
        if empty_only && is_reply {
            runtime.refuse_on(via, "blocked");
            return Ok(None);
        }
        if via == Via::Contact {
            if !contact_member || self.contact(&peer).is_none() {
                runtime.refuse_on(via, "not_a_member");
                return Ok(None);
            }
            if is_reply && record_id.is_some() && !runtime.supports_catchup(peer) {
                runtime.refuse_on(via, "version");
                return Ok(None);
            }
        } else if !scoped_member {
            runtime.refuse_on(via, "not_a_member");
            return Ok(None);
        }
        if via == Via::Scoped && is_reply && !runtime.supports_scoped_catchup(group, peer) {
            runtime.refuse_on(via, "version");
            return Ok(None);
        }
        if !matches!(runtime.admit(peer, group, false), Admit::Yes) {
            runtime.refuse_on(via, "paused");
            return Ok(None);
        }
        // Validate a Sync against the exact outstanding Want in stage_sync_reply.
        // Even an undecodable item must retire this supplier's attempt after commit.
        if !matches!(payload, Payload::GroupMsgSync(_)) && payload.validate().is_err() {
            runtime.malformed(peer, group);
            runtime.catchup.lock().unwrap().stats.malformed += 1;
            runtime.refuse_on(via, "malformed");
            return Ok(None);
        }
        let id = payload_id(&payload).unwrap_or_else(Uuid::nil);
        let kind_code = frame_kind_code(&payload);
        if is_reply && !self.verify_reply_binding(peer, group, via, record_id, &payload) {
            runtime.refuse_on(via, "unexpected_reply");
            return Ok(None);
        }
        {
            let mut state = runtime.catchup.lock().unwrap();
            if state.seen_frame(peer, group, id, kind_code, Instant::now()) {
                runtime.refuse_on(via, "replayed");
                return Ok(None);
            }
        }
        if matches!(payload, Payload::GroupMsgSync(_)) && !self.charge_sync_slot(peer, group) {
            runtime.refuse_on(via, "receive_reserve");
            runtime.catchup.lock().unwrap().stats.reserve_pauses += 1;
            // The walk state changes only after the ratchet commit, like every other effect.
            return Ok(Some(DeferredCatchupReply::Effect(Box::new(
                CatchupEffect {
                    inner: EffectKind::Quota(Box::new(StagedSyncRequeue {
                        group,
                        peer,
                        via,
                        record_id,
                        id,
                    })),
                },
            ))));
        }
        if !self.inbound_allow(peer, group, &payload) {
            runtime.refuse_on(via, "rate_limited");
            return Ok(None);
        }
        {
            let mut state = runtime.catchup.lock().unwrap();
            match &payload {
                Payload::GroupMsgHave(GroupMsgHave::Page { .. }) => {
                    state.stats.have_pages_received += 1
                }
                Payload::GroupMsgHave(GroupMsgHave::Ask { .. }) => {
                    state.stats.have_asks_received += 1
                }
                Payload::GroupMsgWant(_) => state.stats.wants_received += 1,
                Payload::GroupMsgSync(_) => state.stats.syncs_received += 1,
                _ => {}
            }
        }
        if is_reply {
            let effect = self
                .process_catchup_reply(peer, group, via, record_id, &payload)
                .await?;
            return Ok(effect.map(|effect| DeferredCatchupReply::Effect(Box::new(effect))));
        }
        let request = match &payload {
            Payload::GroupMsgHave(have) => CatchupRequest::Have(have.clone()),
            Payload::GroupMsgWant(want) => CatchupRequest::Want(want.clone()),
            _ => return Ok(None),
        };
        let registered_at = Instant::now();
        let answer_wait = runtime.catchup.lock().unwrap().timing.answer_wait;
        Ok(Some(DeferredCatchupReply::Request(Box::new(
            CatchupReplyJob {
                group,
                requester: peer,
                empty_only,
                via,
                request,
                reply_record: record_id,
                due: registered_at,
                expires: registered_at + answer_wait,
            },
        ))))
    }

    fn verify_reply_binding(
        &self,
        peer: NodeId,
        group: NodeId,
        via: Via,
        record_id: Option<u32>,
        payload: &Payload,
    ) -> bool {
        let Some(id) = payload_id(payload) else {
            return false;
        };
        let number = matches!(
            payload,
            Payload::GroupMsgHave(GroupMsgHave::NumberReply { .. })
        );
        let current = number.then(|| self.groups.unchecked_rejoin(group, self.identity.id()));
        let state = self.groupmsg.catchup.lock().unwrap();
        let Some(group_state) = state.groups.get(&group) else {
            return false;
        };
        if let Some(current) = current {
            return group_state.numbers.as_ref().is_some_and(|numbers| {
                numbers.belongs_to(current) && numbers.matches(peer, id, via, record_id)
            });
        }
        let Some(walk) = &group_state.walk else {
            return false;
        };
        if walk.supplier != peer {
            return false;
        }
        let Some(awaiting) = &walk.awaiting else {
            return false;
        };
        if awaiting.id != id {
            return false;
        }
        let expected = matches!(
            (&walk.phase, payload),
            (
                WalkPhase::AwaitingPage,
                Payload::GroupMsgHave(GroupMsgHave::Page { .. })
            ) | (WalkPhase::AwaitingSync, Payload::GroupMsgSync(_))
        );
        if !expected {
            return false;
        }
        match (via, record_id, awaiting.binding) {
            (Via::Contact, _, RequestBinding::ContactPlain) => true,
            (Via::Contact, Some(rid), RequestBinding::ContactRatchet(my)) => rid == my,
            (Via::Scoped, Some(rid), RequestBinding::Scoped(my)) => rid == my,
            _ => false,
        }
    }

    fn charge_sync_slot(&self, peer: NodeId, group: NodeId) -> bool {
        let runtime = &self.groupmsg;
        if !matches!(runtime.admit(peer, group, false), Admit::Yes) {
            return false;
        }
        let now = Instant::now();
        let mut frames = runtime.frames.lock().unwrap();
        let row = frames.entry((peer, group)).or_default();
        trim(&mut row.seen, now);
        trim(&mut row.malformed, now);
        if row.malformed.len() >= MALFORMED_PER_HOUR {
            return false;
        }
        if row.seen.len() >= RECEIVE_RESERVE {
            return false;
        }
        row.seen.push_back(now);
        true
    }

    async fn process_catchup_reply(
        &self,
        peer: NodeId,
        group: NodeId,
        via: Via,
        record_id: Option<u32>,
        payload: &Payload,
    ) -> Result<Option<CatchupEffect>> {
        let Some(id) = payload_id(payload) else {
            return Ok(None);
        };
        match payload {
            Payload::GroupMsgHave(GroupMsgHave::NumberReply { proof, .. }) => {
                Ok(self.stage_number_reply(group, peer, id, via, record_id, proof.0.as_ref()))
            }
            Payload::GroupMsgHave(have @ GroupMsgHave::Page { .. }) => Ok(self
                .stage_page_reply(peer, group, via, record_id, id, have)
                .map(|staged| CatchupEffect {
                    inner: EffectKind::Page(Box::new(staged)),
                })),
            Payload::GroupMsgSync(sync) => {
                let staged = self
                    .stage_sync_reply(peer, group, via, record_id, id, sync)
                    .await?;
                Ok(staged.map(|staged| CatchupEffect {
                    inner: EffectKind::Sync(Box::new(staged)),
                }))
            }
            _ => Ok(None),
        }
    }

    fn stage_page_reply(
        &self,
        peer: NodeId,
        group: NodeId,
        via: Via,
        record_id: Option<u32>,
        id: Uuid,
        have: &GroupMsgHave,
    ) -> Option<StagedPage> {
        let GroupMsgHave::Page {
            after,
            next,
            state: page_state,
            items,
            digest,
            ..
        } = have
        else {
            return None;
        };
        let lock = self.groupmsg.catchup.lock().unwrap();
        let (mut walk, refused, supplier_bit) = {
            let state = lock.groups.get(&group)?;
            let walk = state.walk.clone()?;
            if walk.supplier != peer
                || walk
                    .awaiting
                    .as_ref()
                    .is_none_or(|awaiting| awaiting.id != id)
            {
                return None;
            }
            (walk, &state.refused, state.supplier_bit(peer))
        };
        let awaiting = walk.awaiting.take().unwrap();
        let now = Instant::now();
        let mut failed = false;
        let mut finish: Option<PassFinish> = None;
        if now.saturating_duration_since(walk.started) > PASS_MAX_AGE
            || walk.pages > PASS_MAX_PAGES
            || walk.productive > PASS_MAX_PRODUCTIVE
        {
            failed = true;
        } else {
            match page_state {
                PageState::Same => {
                    if after.0.is_some() || next.0.is_some() || !items.is_empty() {
                        failed = true;
                    } else if let Some(d) = digest.0 {
                        if awaiting.known == Some(d) && awaiting.after.is_none() {
                            finish = Some(PassFinish {
                                // This supplier's catalog is unchanged. An earlier
                                // supplier's missing copies still need another source.
                                rotate: !walk.unresolved.is_empty(),
                                digest: Some(d),
                                failed: false,
                            });
                            walk.attempts = 1;
                        } else {
                            failed = true;
                        }
                    } else {
                        failed = true;
                    }
                }
                PageState::Page => {
                    // M: the page must echo the ask's `after` cursor exactly.
                    if after.0 != awaiting.after {
                        failed = true;
                    }
                    let prev_after = awaiting.after.map(|fp| fp.fingerprint());
                    if let Some(first) = items.first()
                        && prev_after.is_some_and(|prev| first.fingerprint() <= prev)
                    {
                        failed = true;
                    }
                    if next.0.is_some() && items.last() != next.0.as_ref() {
                        failed = true;
                    }
                    if items.is_empty() && next.0.is_some() {
                        failed = true;
                    }
                    if next.0.is_some() && digest.0.is_some() {
                        failed = true;
                    }
                    if next.0.is_none() && digest.0.is_none() {
                        failed = true;
                    }
                    if !failed {
                        walk.pages += 1;
                        if walk.pages > PASS_MAX_PAGES {
                            failed = true;
                        }
                    }
                    if !failed {
                        for fp in items {
                            if walk.collected.contains(fp) {
                                failed = true;
                                break;
                            }
                            walk.collected.insert(*fp);
                            if walk.collected.len() > BOUNDED_SET {
                                failed = true;
                                break;
                            }
                        }
                    }
                    if !failed {
                        walk.attempts = 1;
                        if next.0.is_some() {
                            walk.phase = WalkPhase::NeedAsk {
                                after: next.0,
                                known: None,
                            };
                        } else {
                            walk.terminal_digest = digest.0;
                            let held = walk.local_held.clone();
                            let globally_final = |fp: &CatchupFingerprint| {
                                walk.final_dispositions.contains_key(fp)
                                    || refused.iter().any(|row| {
                                        row.fingerprint == *fp && row.kind == RefusalKind::Final
                                    })
                            };
                            let supplier_refused = |fp: &CatchupFingerprint| {
                                refused
                                    .iter()
                                    .any(|row| row.fingerprint == *fp && row.excludes(supplier_bit))
                            };
                            walk.pending_want = walk
                                .collected
                                .iter()
                                .filter(|fp| {
                                    let raw = fingerprint_bytes(fp);
                                    !held.contains(&raw)
                                        && !globally_final(fp)
                                        && !supplier_refused(fp)
                                })
                                .copied()
                                .collect();
                            let carried: BTreeSet<CatchupFingerprint> = walk.unresolved.clone();
                            let mut unresolved: BTreeSet<CatchupFingerprint> = walk
                                .collected
                                .iter()
                                .filter(|fp| {
                                    let raw = fingerprint_bytes(fp);
                                    !held.contains(&raw)
                                        && !globally_final(fp)
                                        && supplier_refused(fp)
                                })
                                .copied()
                                .collect();
                            for fp in carried {
                                let raw = fingerprint_bytes(&fp);
                                if !held.contains(&raw)
                                    && !globally_final(&fp)
                                    && !walk.pending_want.contains(&fp)
                                {
                                    unresolved.insert(fp);
                                }
                            }
                            walk.unresolved = unresolved;
                            if walk.pending_want.is_empty() && walk.unresolved.is_empty() {
                                let assembled: Vec<MessageFingerprint> =
                                    walk.collected.iter().map(|fp| fp.fingerprint()).collect();
                                let terminal = digest.0;
                                let digest_ok = terminal.is_some_and(|digest| {
                                    catalog_digest(group, self.identity.id(), &assembled) == digest
                                });
                                finish = Some(PassFinish {
                                    rotate: false,
                                    digest: digest_ok.then_some(terminal).flatten(),
                                    failed: false,
                                });
                            } else if !walk.pending_want.is_empty() {
                                walk.phase = WalkPhase::NeedWant;
                            } else {
                                finish = Some(PassFinish {
                                    rotate: true,
                                    digest: None,
                                    failed: true,
                                });
                            }
                        }
                    }
                }
            }
        }
        if failed {
            finish = Some(PassFinish {
                rotate: true,
                digest: None,
                failed: true,
            });
        }
        Some(StagedPage {
            group,
            peer,
            via,
            record_id,
            id,
            walk_id: walk.id,
            walk,
            finish,
        })
    }

    async fn stage_sync_reply(
        &self,
        peer: NodeId,
        group: NodeId,
        via: Via,
        record_id: Option<u32>,
        id: Uuid,
        sync: &GroupMsgSync,
    ) -> Result<Option<StagedSync>> {
        let (walk_id, requested, revision) = {
            let runtime = self.groupmsg.catchup.lock().unwrap();
            let Some(walk) = runtime
                .groups
                .get(&group)
                .and_then(|state| state.walk.as_ref())
            else {
                return Ok(None);
            };
            let Some(awaiting) = walk
                .awaiting
                .as_ref()
                .filter(|a| a.id == id && walk.supplier == peer)
            else {
                return Ok(None);
            };
            (walk.id, awaiting.requested.clone(), walk.revision)
        };
        // The reply cannot be trusted to identify which items failed. Exclude
        // only this supplier, only for our requested IDs, as for `unavailable`.
        // The normal Sync publication checks the attempt again after commit.
        let rejected = |reason| {
            self.groupmsg.refuse_on(via, reason);
            self.groupmsg.malformed(peer, group);
            self.groupmsg.catchup.lock().unwrap().stats.malformed += 1;
            Some(StagedSync {
                group,
                peer,
                via,
                record_id,
                id,
                walk_id,
                decoded: Vec::new(),
                per_fp: Vec::new(),
                unavailable: requested.clone(),
                deferred: Vec::new(),
            })
        };
        let decoded = match sync.validate().and_then(|()| sync.decode_items()) {
            Ok(items) => items,
            Err(_) => return Ok(rejected("malformed")),
        };
        // Wants are strictly ordered and bounded to MAX_WANT_IDS.
        let mut accounted: Vec<_> = decoded
            .iter()
            .map(DecodedSyncItem::fingerprint)
            .chain(sync.unavailable.iter().chain(&sync.deferred).copied())
            .collect();
        accounted.sort_unstable();
        if accounted != requested {
            return Ok(rejected("wrong_fingerprint"));
        }
        let mut ordered: Vec<&DecodedSyncItem> = Vec::new();
        for item in &decoded {
            if matches!(item, DecodedSyncItem::Retract { .. }) {
                ordered.push(item);
            }
        }
        for item in &decoded {
            if matches!(item, DecodedSyncItem::RetractedStub { .. }) {
                ordered.push(item);
            }
        }
        for item in &decoded {
            if matches!(item, DecodedSyncItem::Message { .. }) {
                ordered.push(item);
            }
        }
        let mut inputs = Vec::new();
        let mut index_to_fp: Vec<MessageFingerprint> = Vec::new();
        for item in ordered {
            index_to_fp.push(item.fingerprint().fingerprint());
            match item {
                DecodedSyncItem::Message { wire, .. } => {
                    inputs.push(SyncInput::Message(wire.clone()))
                }
                DecodedSyncItem::Retract { wire, .. } => {
                    inputs.push(SyncInput::Retract(wire.clone()))
                }
                DecodedSyncItem::RetractedStub {
                    stub_wire,
                    retract_wire,
                    ..
                } => inputs.push(SyncInput::RetractedStub {
                    stub: stub_wire.clone(),
                    retract: retract_wire.clone(),
                }),
            }
        }
        let authors: Vec<NodeId> = inputs.iter().flat_map(SyncInput::authors).collect();
        let blocked = |author: &NodeId| self.is_blocked(author);
        let still_valid: Option<Box<dyn FnOnce() -> bool + Send + '_>> = match via {
            Via::Scoped => {
                let key = self.scoped_authorized(group, peer).ok();
                Some(Box::new(move || {
                    key.is_some_and(|key| {
                        self.scoped_authorized(group, peer).ok() == Some(key)
                            && self.has_scoped_route(group, peer)
                            && self.scoped_proven(group, peer)
                    })
                }))
            }
            Via::Contact => Some(Box::new(move || {
                !self.is_blocked(&peer) && self.group_copy_allowed(group, peer).is_ok()
            })),
        };
        let outcomes = self
            .groups
            .message_sync_intake(
                Arc::clone(&self.identity),
                group,
                authors,
                blocked,
                |author| {
                    self.groups
                        .allows_replacement(group, *author, &self.contacts.read().unwrap())
                },
                inputs,
                revision,
                still_valid,
            )
            .await?;
        let Some(outcomes) = outcomes else {
            return Ok(None);
        };
        let per_fp: Vec<(CatchupFingerprint, Intake)> = index_to_fp
            .into_iter()
            .zip(outcomes)
            .map(|(fp, outcome)| (CatchupFingerprint::from_fingerprint(fp), outcome))
            .collect();
        let stored_now = per_fp
            .iter()
            .filter(|(_, outcome)| matches!(outcome, Intake::Stored(_)))
            .count();
        if stored_now > 0 {
            self.groupmsg.catchup.lock().unwrap().stats.items_stored += stored_now as u64;
        }
        Ok(Some(StagedSync {
            group,
            peer,
            via,
            record_id,
            id,
            walk_id,
            decoded,
            per_fp,
            unavailable: sync.unavailable.clone(),
            deferred: sync.deferred.clone(),
        }))
    }

    fn rotation_candidates(&self, group: NodeId) -> Vec<(NodeId, Via)> {
        let owner = self.identity.id();
        let mut out = Vec::new();
        for peer in self.eligible_suppliers(group, owner) {
            if !self.supplier_ready_v2(group, peer) {
                continue;
            }
            let membership_complete = self
                .groups
                .group_membership_complete(group)
                .unwrap_or(false);
            if !self
                .group_network
                .exchange_quiescent(peer, group, membership_complete)
            {
                self.groupmsg.catchup.lock().unwrap().stats.membership_waits += 1;
                self.group_network.announce_membership(peer, group);
                continue;
            }
            let via = if self.contact(&peer).is_some() {
                Via::Contact
            } else {
                Via::Scoped
            };
            out.push((peer, via));
        }
        out
    }

    fn rotate_supplier(
        &self,
        state: &mut GroupCatchUp,
        walk: &mut Walk,
        candidates: &[(NodeId, Via)],
        now: Instant,
        timing: Timing,
    ) -> bool {
        if state.passes_used >= PASSES_PER_TRIGGER
            || walk.tried_suppliers.len() >= MAX_SUPPLIERS
            || walk.used_suppliers >= MAX_SUPPLIERS
        {
            return false;
        }
        let next = candidates.iter().copied().find(|(peer, _)| {
            !walk.tried_suppliers.contains(peer)
                && !state
                    .peers
                    .get(peer)
                    .and_then(|row| row.cooldown_until)
                    .is_some_and(|until| now < until)
        });
        let Some((next, via)) = next else {
            return false;
        };
        state.passes_used = state.passes_used.saturating_add(1);
        state.pending_ready.remove(&next);
        walk.tried_suppliers.push(next);
        walk.used_suppliers += 1;
        walk.supplier = next;
        walk.path = via;
        walk.started = now;
        walk.pages = 0;
        walk.productive = 0;
        walk.attempts = 1;
        walk.asked = false;
        walk.collected.clear();
        walk.pending_want.clear();
        walk.terminal_digest = None;
        walk.awaiting = None;
        walk.retry_at = None;
        walk.waiting_receive = false;
        walk.membership_since = None;
        walk.phase = WalkPhase::NeedAsk {
            after: None,
            known: state.peers.get(&next).and_then(|row| row.digest),
        };
        let _ = timing;
        state.stage.clear();
        state.trigger = true;
        // A credit timeout can rotate inside the worker with no incoming
        // traffic and no deadline left. Run the new supplier's first Ask.
        self.groupmsg.catchup_wake.notify_one();
        true
    }

    fn apply_catchup_effect(&self, effect: CatchupEffect) {
        let now = Instant::now();
        match effect.inner {
            EffectKind::Number(report) => self.apply_number_reply(report),
            EffectKind::Page(staged) => {
                let staged = *staged;
                let candidates = self.rotation_candidates(staged.group);
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                let timing = runtime.timing;
                let record_clear = staged.record_id.map(|rid| {
                    let scope = if staged.via == Via::Scoped {
                        Some(staged.group)
                    } else {
                        None
                    };
                    (staged.peer, scope, rid, staged.id)
                });
                if let Some((peer, scope, rid, id)) = record_clear {
                    runtime.clear_record_request_for_reply(peer, scope, rid, id);
                }
                let Some(state) = runtime.groups.get_mut(&staged.group) else {
                    return;
                };
                // The same walk and supplier can already be on a newer attempt
                // by the time the receive commits. Only publish the matching page.
                if !state.walk.as_ref().is_some_and(|walk| {
                    walk.id == staged.walk_id
                        && walk.supplier == staged.peer
                        && walk
                            .awaiting
                            .as_ref()
                            .is_some_and(|request| request.id == staged.id)
                }) {
                    return;
                }
                let mut walk = staged.walk;
                state.stage = walk.collected.clone();
                if let Some(pass) = staged.finish {
                    let row = state.peers.entry(walk.supplier).or_default();
                    let cooldown = if pass.failed {
                        timing.failed_cooldown
                    } else {
                        timing.completed_cooldown
                    };
                    row.cooldown_until = Some(now + cooldown);
                    row.digest = pass.digest;
                    if pass.rotate
                        && self.rotate_supplier(state, &mut walk, &candidates, now, timing)
                    {
                        state.walk = Some(walk);
                    } else {
                        state.finish_walk();
                    }
                } else {
                    state.walk = Some(walk);
                }
            }
            EffectKind::Sync(staged) => self.apply_sync_effect(*staged, now),
            EffectKind::Quota(staged) => self.apply_sync_requeue(*staged, now),
        }
    }

    /// A quota-refused Sync commits receipt of the frame, then releases its request reservation and
    /// counts the requeue as an attempt; after three attempts the supplier rotates or the walk
    /// ends. Nothing here runs before the ratchet save succeeds.
    fn apply_sync_requeue(&self, staged: StagedSyncRequeue, now: Instant) {
        let candidates = self.rotation_candidates(staged.group);
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        if let Some(rid) = staged.record_id {
            let scope = if staged.via == Via::Scoped {
                Some(staged.group)
            } else {
                None
            };
            runtime.clear_record_request_for_reply(staged.peer, scope, rid, staged.id);
        }
        let Some(state) = runtime.groups.get_mut(&staged.group) else {
            return;
        };
        let Some(mut walk) = state.walk.take() else {
            return;
        };
        if walk.supplier != staged.peer || walk.awaiting.as_ref().is_none_or(|a| a.id != staged.id)
        {
            state.walk = Some(walk);
            return;
        }
        let awaiting = walk.awaiting.take().unwrap();
        for fp in awaiting.requested {
            walk.pending_want.insert(fp);
        }
        walk.phase = WalkPhase::NeedWant;
        walk.attempts = walk.attempts.saturating_add(1);
        if walk.attempts > REQUEST_ATTEMPTS {
            let supplier = walk.supplier;
            let row = state.peers.entry(supplier).or_default();
            row.cooldown_until = Some(now + timing.failed_cooldown);
            row.digest = None;
            if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                state.walk = Some(walk);
            } else {
                state.finish_walk();
            }
        } else {
            state.walk = Some(walk);
        }
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    fn apply_sync_effect(&self, staged: StagedSync, now: Instant) {
        let candidates = self.rotation_candidates(staged.group);
        let scope = if staged.via == Via::Scoped {
            Some(staged.group)
        } else {
            None
        };
        if let Some(rid) = staged.record_id {
            self.groupmsg
                .catchup
                .lock()
                .unwrap()
                .clear_record_request_for_reply(staged.peer, scope, rid, staged.id);
        }
        let runtime = &self.groupmsg;
        let owner = self.identity.id();
        for (fp, outcome) in &staged.per_fp {
            match outcome {
                Intake::Stored(stored) => {
                    let (author, is_retract) = staged
                        .decoded
                        .iter()
                        .find(|item| item.fingerprint() == *fp)
                        .map(|item| match item {
                            DecodedSyncItem::Message { message, .. } => (message.author(), false),
                            DecodedSyncItem::Retract { retract, .. } => (retract.author(), true),
                            DecodedSyncItem::RetractedStub { stub, retract, .. } => {
                                if matches!(stored.kind, StoredKind::Retract { .. }) {
                                    (retract.author(), true)
                                } else {
                                    (stub.author(), false)
                                }
                            }
                        })
                        .unwrap_or((owner, false));
                    if matches!(
                        stored.kind,
                        StoredKind::Message | StoredKind::Retract { visible: true, .. }
                    ) && !self.is_blocked(&author)
                    {
                        self.emit(
                            "group_message_received",
                            json!({"group": staged.group, "message_id": hex::encode(stored.id),
                                "author": author,
                                "retract": is_retract,
                                "catchup": true}),
                        );
                    }
                    if let Some(conflict) = &stored.conflict
                        && !self.is_blocked(&conflict.author)
                    {
                        self.emit(
                            "group_message_conflict",
                            json!({"group": staged.group, "author": conflict.author, "seq": conflict.seq,
                                "kind": "author_fork"}),
                        );
                    }
                }
                Intake::Refused(refusal) => {
                    runtime.refuse_on(staged.via, refusal_name(refusal));
                    if matches!(refusal, Refusal::OwnAuthored | Refusal::NotEligible) {
                        runtime.catchup.lock().unwrap().stats.own_refused += 1;
                    }
                    if matches!(refusal, Refusal::MissingWitness { .. }) {
                        runtime.catchup.lock().unwrap().stats.witness_waits += 1;
                    }
                    if matches!(refusal, Refusal::Malformed(_) | Refusal::BadSignature) {
                        runtime.malformed(staged.peer, staged.group);
                    }
                }
                Intake::Duplicate { .. } | Intake::ForkIgnored { .. } => {}
            }
        }
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        let Some(state) = runtime.groups.get_mut(&staged.group) else {
            return;
        };
        let Some(mut walk) = state.walk.clone() else {
            return;
        };
        if walk.id != staged.walk_id || walk.supplier != staged.peer {
            return;
        }
        if walk.awaiting.as_ref().is_none_or(|a| a.id != staged.id) {
            return;
        }
        walk.awaiting = None;
        for (cfp, outcome) in &staged.per_fp {
            match outcome {
                Intake::Stored(_) | Intake::Duplicate { .. } | Intake::ForkIgnored { .. } => {
                    state.refused.retain(|row| row.fingerprint != *cfp);
                    walk.local_held.insert(cfp.fingerprint());
                    walk.pending_want.remove(cfp);
                    walk.unresolved.remove(cfp);
                }
                Intake::Refused(refusal) => match refusal {
                    Refusal::OwnAuthored | Refusal::NotEligible | Refusal::Unavailable { .. } => {
                        let gap = match refusal {
                            Refusal::Unavailable { author, seq } => Some((*author, Some(*seq))),
                            _ => None,
                        };
                        state.push_refused(*cfp, staged.peer, RefusalKind::Final, gap);
                        walk.final_dispositions.insert(*cfp, RefusalKind::Final);
                        walk.pending_want.remove(cfp);
                        walk.unresolved.remove(cfp);
                    }
                    _ => {
                        let (kind, gap) = match refusal {
                            Refusal::MissingWitness { component, author } => (
                                RefusalKind::AwaitingWitness(*component),
                                Some((*author, None)),
                            ),
                            Refusal::NoView(_) => (RefusalKind::AwaitingView, None),
                            _ => (RefusalKind::SupplierExcluded, None),
                        };
                        state.push_refused(*cfp, staged.peer, kind, gap);
                        walk.unresolved.insert(*cfp);
                        walk.pending_want.remove(cfp);
                    }
                },
            }
        }
        for cfp in &staged.unavailable {
            state.push_refused(*cfp, staged.peer, RefusalKind::SupplierExcluded, None);
            walk.unresolved.insert(*cfp);
            walk.pending_want.remove(cfp);
        }
        for cfp in &staged.deferred {
            walk.unresolved.remove(cfp);
            if !walk.final_dispositions.contains_key(cfp) && !walk.pending_want.contains(cfp) {
                walk.pending_want.insert(*cfp);
            }
        }
        if staged
            .per_fp
            .iter()
            .any(|(_, outcome)| matches!(outcome, Intake::Stored(_)))
        {
            walk.productive += 1;
        }
        let failed_progress = (staged.decoded.is_empty() && !staged.deferred.is_empty())
            || walk.productive > PASS_MAX_PRODUCTIVE
            || walk.pages > PASS_MAX_PAGES
            || now.saturating_duration_since(walk.started) > PASS_MAX_AGE;
        if !failed_progress {
            walk.attempts = 1;
        }
        state.stage = walk.collected.clone();
        state.evidence_dirty = true;
        if failed_progress {
            let row = state.peers.entry(walk.supplier).or_default();
            row.cooldown_until = Some(now + timing.failed_cooldown);
            row.digest = None;
            if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                state.walk = Some(walk);
            } else {
                state.finish_walk();
            }
            return;
        }
        if !walk.pending_want.is_empty() {
            walk.phase = WalkPhase::NeedWant;
            state.walk = Some(walk);
            return;
        }
        if !walk.unresolved.is_empty() {
            let row = state.peers.entry(walk.supplier).or_default();
            row.cooldown_until = Some(now + timing.failed_cooldown);
            row.digest = None;
            if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                state.walk = Some(walk);
            } else {
                state.finish_walk();
            }
            return;
        }
        let terminal = walk.terminal_digest;
        let assembled: Vec<MessageFingerprint> =
            walk.collected.iter().map(|fp| fp.fingerprint()).collect();
        let row = state.peers.entry(walk.supplier).or_default();
        row.digest =
            terminal.filter(|digest| catalog_digest(staged.group, owner, &assembled) == *digest);
        row.cooldown_until = Some(now + timing.completed_cooldown);
        state.last_held = Some(walk.local_held.clone());
        state.stage = walk.collected;
        state.finish_walk();
    }

    // ---- driver ----

    fn eligible_suppliers(&self, group: NodeId, owner: NodeId) -> Vec<NodeId> {
        let Some(members) = self.groups.group_members(group) else {
            return Vec::new();
        };
        let contacts: HashSet<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
        let mut out = Vec::new();
        for peer in members {
            if peer == owner || self.is_blocked(&peer) {
                continue;
            }
            if contacts.contains(&peer) {
                if self.group_copy_allowed(group, peer).is_err() {
                    continue;
                }
                if !self.group_route_exists(peer) {
                    continue;
                }
                out.push(peer);
            } else if self.scoped_authorized(group, peer).is_ok()
                && self.has_scoped_route(group, peer)
                && self.scoped_proven(group, peer)
                && self.sessions.is_some()
            {
                out.push(peer);
            }
        }
        out.sort_unstable();
        out
    }

    fn supplier_ready_v2(&self, group: NodeId, peer: NodeId) -> bool {
        if self.contact(&peer).is_some() {
            self.groupmsg.supports_catchup(peer)
        } else {
            self.groupmsg.supports_scoped_catchup(group, peer)
        }
    }

    async fn refresh_evidence(&self, group: NodeId) {
        let revision = self.groups.group_revision(group);
        let revision_changed = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.group_mut(group);
            let revision_changed = state.revision != revision;
            if revision_changed {
                state.revision = revision;
                state.history.clear();
                for peer in state.peers.values_mut() {
                    peer.digest = None;
                    peer.cooldown_until = None;
                    peer.probes_used = 0;
                    peer.probe_trigger += 1;
                }
                state.refused.clear();
                state.refusing_suppliers.clear();
                state.trigger_generation += 1;
                state.walk = None;
                // Every old projection was invalidated, including those from
                // members who stayed connected. Selection filters out departed
                // peers and adds new arrivals under the same three-pass cap.
                state.pending_ready.clone_from(&state.last_ready);
                state.stage.clear();
                state.passes_used = 0;
                state.pending_replies.clear();
                state.trigger = true;
                state.evidence_dirty = true;
            }
            // Membership changes above invalidate a walk immediately. For message
            // arrivals, compare the store only after the walk finishes: its old
            // catalog cannot consume a new trigger, and partial Sync batches can
            // fill their own gaps without starting extra passes.
            if state.walk.is_some() || (state.last_held.is_some() && !state.evidence_dirty) {
                return;
            }
            revision_changed
        };
        if revision_changed {
            self.group_network.membership_changed(group);
        }
        let suppliers = self.eligible_suppliers(group, self.identity.id());
        let waiting: BTreeSet<_> = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.group_mut(group);
            if suppliers.is_empty() && !state.refused.iter().any(|row| row.gap.is_some()) {
                return;
            }
            // Clear before reading so a concurrent store change schedules another look.
            state.evidence_dirty = false;
            // Tests must not observe an idle group between consuming the dirty
            // flag and publishing a new walk triggered by the signed evidence.
            #[cfg(test)]
            {
                state.refreshing_evidence = true;
            }
            state
                .refused
                .iter()
                .filter_map(|row| match row.kind {
                    RefusalKind::AwaitingWitness(component) => Some(component),
                    _ => None,
                })
                .collect()
        };
        let eligible = if waiting.is_empty() {
            BTreeSet::new()
        } else {
            let contacts = self.contacts.read().unwrap();
            self.groups
                .group_members(group)
                .into_iter()
                .flatten()
                .filter(|peer| self.groups.allows_replacement(group, *peer, &contacts))
                .collect()
        };
        let Ok(snapshot) = self
            .groups
            .message_catchup_evidence(Arc::clone(&self.identity), group, waiting, eligible)
            .await
        else {
            #[cfg(test)]
            if let Some(state) = self.groupmsg.catchup.lock().unwrap().groups.get_mut(&group) {
                state.refreshing_evidence = false;
            }
            return;
        };
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let state = runtime.group_mut(group);
        #[cfg(test)]
        {
            state.refreshing_evidence = false;
        }
        state
            .refused
            .retain(|row| !snapshot.held.contains(&row.fingerprint.fingerprint()));
        if let Some(held) = &state.last_held {
            let new_missing: BTreeSet<_> = snapshot
                .missing_references
                .iter()
                .filter(|(fp, count)| state.last_missing.get(*fp).is_none_or(|old| *count > old))
                .map(|(fp, _)| CatchupFingerprint::from_fingerprint(*fp))
                .collect();
            let new_evidence = !new_missing.is_empty() || !snapshot.witnessed.is_empty();
            if *held != snapshot.held {
                state.history.drop_missing();
            }
            if *held != snapshot.held || new_evidence {
                for peer in state.peers.values_mut() {
                    peer.digest = None;
                    // This includes earlier suppliers who are out of reach now.
                    if new_evidence {
                        peer.cooldown_until = None;
                    }
                }
            }
            if new_evidence {
                state.refused.retain(|row| match row.kind {
                    RefusalKind::Final => true,
                    RefusalKind::AwaitingWitness(component) => {
                        !snapshot.witnessed.contains(&component)
                    }
                    RefusalKind::AwaitingView | RefusalKind::SupplierExcluded => {
                        !new_missing.contains(&row.fingerprint)
                    }
                });
                // A signed gap can outlive the first supplier's catalog. Reuse
                // the readiness queue and its three-pass cap, without re-probing
                // legacy peers or requesting unadvertised fingerprints.
                state.pending_ready.extend(
                    suppliers
                        .into_iter()
                        .filter(|peer| self.supplier_ready_v2(group, *peer)),
                );
                state.trigger |= !state.pending_ready.is_empty();
                state.passes_used = 0;
            }
        }
        state.last_held = Some(snapshot.held);
        state.last_missing = snapshot.missing_references;
    }

    /// Let a newly stored sibling supply the missing evidence before declaring a
    /// gap. An unverified catalog entry alone says nothing about pre-join access.
    fn report_catchup_gaps(&self, group: NodeId) {
        let gaps: Vec<_> = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let Some(state) = runtime.groups.get_mut(&group) else {
                return;
            };
            if state.walk.is_some() || state.trigger || state.evidence_dirty {
                return;
            }
            state
                .refused
                .iter_mut()
                .filter_map(|row| {
                    let (author, seq) = row.gap.take()?;
                    Some((row.fingerprint.fingerprint(), author, seq))
                })
                .collect()
        };
        for (fp, author, seq) in gaps {
            if self.is_blocked(&author) {
                continue;
            }
            let missing_seqs: Vec<_> = seq
                .into_iter()
                .map(|seq| json!({"author":author,"seq":seq}))
                .collect();
            self.emit("group_msg_gap", json!({
                "group_id": group, "missing_fps": [hex::encode(fp)], "missing_seqs": missing_seqs,
                "why": if seq.is_some() { "below_watermark" } else { "missing_witness" }
            }));
        }
    }

    async fn choose_and_start_walk(&self, group: NodeId, now: Instant) -> bool {
        let owner = self.identity.id();
        let Some(members) = self.groups.group_members(group) else {
            return false;
        };
        if !members.contains(&owner) {
            return false;
        }
        let mut suppliers = self.eligible_suppliers(group, owner);
        #[cfg(test)]
        {
            let preferred = self
                .groupmsg
                .catchup
                .lock()
                .unwrap()
                .groups
                .get(&group)
                .and_then(|state| state.preferred_supplier);
            if let Some(preferred) = preferred
                && let Some(pos) = suppliers.iter().position(|peer| *peer == preferred)
            {
                let peer = suppliers.remove(pos);
                suppliers.insert(0, peer);
            }
        }
        let new_ready: BTreeSet<_> = suppliers.iter().copied().collect();
        let mut probe_list: Vec<(NodeId, bool)> = Vec::new();
        let newly_ready: Vec<NodeId>;
        let mut earliest_retry: Option<Instant> = None;
        let mut available_v2 = false;
        {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let state = runtime.groups.entry(group).or_default();
            state.resume_at = None;
            newly_ready = new_ready.difference(&state.last_ready).copied().collect();
            state.pending_ready.retain(|peer| new_ready.contains(peer));
            if !newly_ready.is_empty() {
                state.trigger = true;
                state.trigger_generation += 1;
                state.passes_used = 0;
                for &peer in &newly_ready {
                    if state
                        .walk
                        .as_ref()
                        .is_none_or(|walk| !walk.tried_suppliers.contains(&peer))
                    {
                        state.pending_ready.insert(peer);
                    }
                    let row = state.peers.entry(peer).or_default();
                    row.probes_used = 0;
                    row.probe_trigger = state.trigger_generation;
                }
            }
            state.last_ready = new_ready;
            let choose_walk = state.walk.is_none() && state.trigger;
            // A page may still be outstanding when another member arrives.
            // Share the same capability budget, but don't wait for that page
            // to learn who else can answer before the number deadline.
            let probing = state
                .numbers
                .as_ref()
                .is_some_and(numbers::Collection::probing);
            if !choose_walk && !probing {
                for peer in newly_ready {
                    self.group_network.readiness_reset(peer, group);
                }
                return false;
            }
            // Wait for the new members' own capability, membership and cooldown
            // gates. Checking an already visited member cannot satisfy this work.
            let generation = state.trigger_generation;
            for &peer in &suppliers {
                let candidate = choose_walk
                    && (state.pending_ready.is_empty() || state.pending_ready.contains(&peer));
                if !candidate && !probing {
                    continue;
                }
                let is_contact = self.contact(&peer).is_some();
                let (supported, probe_until) = self
                    .groupmsg
                    .catchup_support(peer, (!is_contact).then_some(group));
                let row = state.peers.entry(peer).or_default();
                let deadline = if supported {
                    if !candidate {
                        continue;
                    }
                    let cooldown = row.cooldown_until.filter(|until| now < *until);
                    available_v2 |= cooldown.is_none();
                    cooldown
                } else {
                    if row.probe_trigger != generation {
                        row.probe_trigger = generation;
                        row.probes_used = 0;
                    }
                    if row.probes_used < PROBES_PER_TRIGGER {
                        probe_list.push((peer, is_contact));
                    }
                    probe_until.filter(|until| now < *until)
                };
                if let Some(until) = deadline {
                    earliest_retry = Some(earliest_retry.map_or(until, |old| old.min(until)));
                }
            }
            if let Some(check) = &mut state.numbers {
                check.schedule_probe(now, probing && !probe_list.is_empty());
            }
            if !state.pending_ready.is_empty() {
                suppliers.retain(|peer| state.pending_ready.contains(peer));
            }
            if choose_walk && !available_v2 && probe_list.is_empty() {
                // A short absence may end inside the previous walk's cooldown.
                // Keep the trigger until the deadline; an answer can wake us earlier.
                state.resume_at = earliest_retry;
                state.trigger = state.resume_at.is_some();
                if !state.trigger {
                    state.pending_ready.clear();
                    state.passes_used = 0;
                }
            }
        }
        for peer in newly_ready {
            self.group_network.readiness_reset(peer, group);
        }
        for (peer, is_contact) in probe_list {
            if is_contact {
                let Some(challenge) = self.groupmsg.probe(peer) else {
                    continue;
                };
                let charged = {
                    let mut runtime = self.groupmsg.catchup.lock().unwrap();
                    let state = runtime.groups.entry(group).or_default();
                    let row = state.peers.entry(peer).or_default();
                    if row.probes_used < PROBES_PER_TRIGGER {
                        row.probes_used += 1;
                        true
                    } else {
                        false
                    }
                };
                if !charged {
                    continue;
                }
                let Ok(key) = self.group_copy_allowed(group, peer) else {
                    continue;
                };
                let payload = Payload::GroupMsgCapability(GroupMessageCapability {
                    version: GroupMessageCapability::VERSION,
                    challenge,
                    response: false,
                });
                let Ok(mut packet) = self.identity.seal(key, payload) else {
                    continue;
                };
                packet.remaining_hops = 1;
                let written = AtomicBool::new(false);
                let _ = self.group_copy_transmit(&packet, &written).await;
            } else {
                let Some(challenge) = self.groupmsg.probe_scoped(group, peer) else {
                    continue;
                };
                let charged = {
                    let mut runtime = self.groupmsg.catchup.lock().unwrap();
                    let state = runtime.groups.entry(group).or_default();
                    let row = state.peers.entry(peer).or_default();
                    if row.probes_used < PROBES_PER_TRIGGER {
                        row.probes_used += 1;
                        true
                    } else {
                        false
                    }
                };
                if !charged {
                    continue;
                }
                let Ok(key) = self.scoped_authorized(group, peer) else {
                    continue;
                };
                let payload = Payload::GroupMsgCapability(GroupMessageCapability {
                    version: GroupMessageCapability::VERSION,
                    challenge,
                    response: false,
                });
                if let Ok(packet) =
                    self.scoped_packet_to(group, key, ScopedGroupKind::MessageCapability, &payload)
                {
                    let _ = self.scoped_transmit(group, peer, &packet, None).await;
                }
            }
        }
        if !available_v2 {
            return false;
        }
        let mut chosen = None;
        for &peer in &suppliers {
            if !self.supplier_ready_v2(group, peer) {
                continue;
            }
            let membership_complete = self
                .groups
                .group_membership_complete(group)
                .unwrap_or(false);
            if !self
                .group_network
                .exchange_quiescent(peer, group, membership_complete)
            {
                self.groupmsg.catchup.lock().unwrap().stats.membership_waits += 1;
                self.group_network.announce_membership(peer, group);
                continue;
            }
            let cooling = {
                let runtime = self.groupmsg.catchup.lock().unwrap();
                runtime
                    .groups
                    .get(&group)
                    .and_then(|state| state.peers.get(&peer))
                    .and_then(|row| row.cooldown_until)
                    .is_some_and(|until| now < until)
            };
            if cooling {
                continue;
            }
            chosen = Some(peer);
            break;
        }
        let Some(supplier) = chosen else {
            return false;
        };
        #[cfg(test)]
        if self.groupmsg.catchup.lock().unwrap().block_walks {
            return false;
        }
        let snapshot = match self.snapshot_for(group).await {
            Ok(snapshot) => snapshot,
            Err(_) => return false,
        };
        let path = if self.contact(&supplier).is_some() {
            Via::Contact
        } else {
            Via::Scoped
        };
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        runtime.walk_serial += 1;
        let id = runtime.walk_serial;
        let state = runtime.groups.entry(group).or_default();
        if state.walk.is_some() || !state.trigger {
            return false;
        }
        if state.passes_used >= PASSES_PER_TRIGGER {
            state.finish_walk();
            return false;
        }
        state.passes_used += 1;
        state.pending_ready.remove(&supplier);
        let known = state.peers.get(&supplier).and_then(|row| row.digest);
        let walk = Walk {
            id,
            supplier,
            path,
            started: now,
            pages: 0,
            productive: 0,
            attempts: 1,
            asked: false,
            phase: WalkPhase::NeedAsk { after: None, known },
            awaiting: None,
            collected: BTreeSet::new(),
            terminal_digest: None,
            local_held: snapshot.held.clone(),
            pending_want: BTreeSet::new(),
            final_dispositions: BTreeMap::new(),
            revision: snapshot.revision,
            tried_suppliers: vec![supplier],
            used_suppliers: 1,
            unresolved: BTreeSet::new(),
            retry_at: None,
            waiting_receive: false,
            membership_since: None,
        };
        state.last_held = Some(snapshot.held);
        state.walk = Some(walk);
        true
    }

    /// Local evidence changed (a message saved, retracted or received, or Sync stored items):
    /// refresh the snapshot on the next catch-up pass instead of polling every second.
    pub(crate) fn catchup_evidence_changed(&self, group: NodeId) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let state = runtime.group_mut(group);
        state.evidence_dirty = true;
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    /// A pinned contact's configured route changed or its nearby adapter link opened or closed.
    /// This worker sleeps while nothing is due: it may never have seen the member leave. So it is
    /// taken out of the remembered ready set here, and the next pass sees its return as a new
    /// readiness (§4.2). Cooldowns, credits and allowances are untouched.
    pub(crate) fn catchup_link_changed(&self, peer: NodeId) {
        let lost_direct_route = !self.group_route_exists(peer);
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        for state in runtime.groups.values_mut() {
            state.last_ready.remove(&peer);
            if let Some(numbers) = &mut state.numbers {
                numbers.contact_changed(peer, lost_direct_route);
            }
            if lost_direct_route {
                state
                    .pending_replies
                    .retain(|(requester, _), job| *requester != peer || job.via != Via::Contact);
                // An answer on the closed link can no longer arrive. Leave the pass
                // counted, but let another eligible member take over immediately.
                if state
                    .walk
                    .take_if(|walk| walk.supplier == peer && walk.path == Via::Contact)
                    .is_some()
                {
                    state.stage.clear();
                    state.trigger = true;
                }
            }
        }
        if lost_direct_route {
            runtime
                .record_requests
                .retain(|(supplier, scope, _), _| *supplier != peer || scope.is_some());
        }
        drop(runtime);
        self.groupmsg.catchup_wake.notify_one();
    }

    /// A committed ratchet receive on this contact (or scoped pair) resets the catch-up credit and
    /// unblocks any pass waiting for a receive-commit notification.
    pub(crate) fn catchup_receive_committed(&self, peer: NodeId, scope: Option<NodeId>) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let mut any = false;
        for (group, state) in runtime.groups.iter_mut() {
            if scope.is_some_and(|scope| scope != *group) {
                continue;
            }
            if let Some(numbers) = &mut state.numbers {
                any |= numbers.received(peer);
            }
            if let Some(walk) = state.walk.as_mut()
                && walk.supplier == peer
                && walk.waiting_receive
            {
                walk.waiting_receive = false;
                walk.retry_at = None;
                any = true;
            }
        }
        drop(runtime);
        if any || scope.is_some() {
            self.groupmsg.catchup_wake.notify_one();
        }
    }

    /// Catch-up runs in its own bounded task, separate from live delivery.
    pub(crate) async fn catchup_worker(self: Arc<Self>) {
        if self.public_relay {
            return std::future::pending().await;
        }
        loop {
            let wake = self.groupmsg.catchup_wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            self.catchup_drive().await;
            match self.catchup_next_wait() {
                Some(wait) => {
                    tokio::select! { _ = sleep(wait) => {}, _ = wake => {} }
                }
                None => wake.await,
            }
        }
    }

    pub(super) async fn catchup_drive(self: &Arc<Self>) {
        if self.public_relay {
            return;
        }
        #[cfg(test)]
        if self.groupmsg.quiet_catchup.load(Ordering::Relaxed)
            || self.groupmsg.stepped_catchup.load(Ordering::Relaxed)
            || self.groupmsg.mute.load(Ordering::Relaxed)
        {
            return;
        }
        let now = Instant::now();
        let groups = self.groups.held_groups();
        {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            runtime.groups.retain(|group, _| groups.contains(group));
            runtime
                .projection_locks
                .retain(|group, _| groups.contains(group));
        }
        for &group in &groups {
            let owner = self.identity.id();
            if let Some(members) = self.groups.group_members(group)
                && !members.contains(&owner)
            {
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                runtime.groups.remove(&group);
                runtime.projection_locks.remove(&group);
                continue;
            }
            self.refresh_evidence(group).await;
            self.drive_numbers(group).await;
            self.drive_pending_replies(group).await;
            let _ = self.choose_and_start_walk(group, now).await;
            self.report_catchup_gaps(group);
        }
        // An earlier group's walk must not take the personal record ahead of
        // a first-send check in another group sharing the same peer.
        self.clean_expired_record_requests();
        for group in groups {
            self.drive_walk(group, Instant::now()).await;
        }
        self.clean_expired_record_requests();
    }

    fn clean_expired_record_requests(&self) {
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        let active: HashMap<(NodeId, Option<NodeId>, u32), (NodeId, Uuid)> = runtime
            .record_requests
            .iter()
            .filter(|(_, (group, id))| {
                runtime.groups.get(group).is_some_and(|state| {
                    state
                        .numbers
                        .as_ref()
                        .is_some_and(|numbers| numbers.awaiting(*id))
                        || state.walk.as_ref().is_some_and(|walk| {
                            walk.awaiting
                                .as_ref()
                                .is_some_and(|awaiting| awaiting.id == *id)
                        })
                })
            })
            .map(|(key, value)| (*key, *value))
            .collect();
        if active.len() < runtime.record_requests.len() {
            self.groupmsg.catchup_wake.notify_one();
        }
        runtime.record_requests = active;
    }

    async fn drive_pending_replies(&self, group: NodeId) {
        let now = Instant::now();
        let ready: Vec<CatchupReplyJob> = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            #[cfg(test)]
            let hold_all = runtime.hold_replies;
            #[cfg(not(test))]
            let hold_all = false;
            #[cfg(test)]
            let hold_sync = runtime.hold_sync_replies;
            #[cfg(not(test))]
            let hold_sync = false;
            let Some(state) = runtime.groups.get_mut(&group) else {
                return;
            };
            state.pending_replies.retain(|_, reply| reply.expires > now);
            let keys: Vec<(NodeId, u8)> = state
                .pending_replies
                .iter()
                .filter(|(_, reply)| {
                    reply.due <= now
                        && !hold_all
                        && !(hold_sync && matches!(reply.request, CatchupRequest::Want(_)))
                })
                .map(|(key, _)| *key)
                .collect();
            let mut out = Vec::new();
            for key in keys {
                if let Some(reply) = state.pending_replies.remove(&key) {
                    out.push(reply);
                }
            }
            out
        };
        for mut job in ready {
            #[cfg(test)]
            if matches!(
                &job.request,
                CatchupRequest::Have(GroupMsgHave::Ask {
                    after: Required(Some(_)),
                    ..
                })
            ) && self
                .groupmsg
                .catchup
                .lock()
                .unwrap()
                .drop_next_continuation_reply
            {
                self.groupmsg
                    .catchup
                    .lock()
                    .unwrap()
                    .drop_next_continuation_reply = false;
                continue;
            }
            if Instant::now() >= job.expires
                || !self.catchup_reply_authorized(job.group, job.requester, job.via)
            {
                continue;
            }
            if job.via == Via::Contact && self.group_direct_hop(job.requester).is_none() {
                continue;
            }
            job.empty_only |= job.via == Via::Contact && self.is_blocked(&job.requester);
            let built = if job.empty_only {
                self.groups.group_revision(job.group).and_then(|revision| {
                    let payload = job.request.empty_reply(job.group, job.requester)?;
                    Some(BuiltReply { payload, revision })
                })
            } else {
                match &job.request {
                    CatchupRequest::Have(have) => {
                        self.build_have_reply(job.group, job.requester, have).await
                    }
                    CatchupRequest::Want(want) => {
                        self.build_want_reply(job.group, job.requester, want).await
                    }
                }
            };
            let Some(built) = built else {
                self.groupmsg.catchup.lock().unwrap().stats.builds_failed += 1;
                continue;
            };
            #[cfg(test)]
            if self.groupmsg.catchup.lock().unwrap().hold_after_build {
                self.groupmsg.catchup.lock().unwrap().after_build_waiting = true;
                loop {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if !self.groupmsg.catchup.lock().unwrap().hold_after_build {
                        break;
                    }
                }
                self.groupmsg.catchup.lock().unwrap().after_build_waiting = false;
            }
            // Projection may have waited on disk: recheck every write-time condition.
            if Instant::now() >= job.expires
                || !self.catchup_reply_authorized(job.group, job.requester, job.via)
            {
                continue;
            }
            let payload =
                if !job.empty_only && job.via == Via::Contact && self.is_blocked(&job.requester) {
                    job.empty_only = true;
                    let Some(empty) = job.request.empty_reply(job.group, job.requester) else {
                        continue;
                    };
                    empty
                } else {
                    built.payload
                };
            let lane = job.request.reply_lane();
            let retry_or_number = matches!(
                payload,
                Payload::GroupMsgHave(GroupMsgHave::NumberReply { .. })
            );
            let outcome = self
                .send_frame(
                    job.group,
                    job.requester,
                    job.via,
                    &payload,
                    lane,
                    retry_or_number,
                    FrameRole::Reply {
                        record: job.reply_record,
                    },
                    Some(CatchupReplyWrite {
                        expires: job.expires,
                        revision: built.revision,
                        empty_only: job.empty_only,
                    }),
                )
                .await;
            match outcome {
                SendOutcome::Sent => {}
                SendOutcome::Wait(until) => {
                    if until >= job.expires {
                        continue;
                    }
                    let mut runtime = self.groupmsg.catchup.lock().unwrap();
                    let state = runtime.group_mut(job.group);
                    if state.pending_replies.len()
                        < MAX_REMOTE_MEMBERS * MAX_PENDING_REPLIES_PER_PAIR
                    {
                        state.pending_replies.insert(
                            (job.requester, lane as u8),
                            CatchupReplyJob { due: until, ..job },
                        );
                    }
                }
                SendOutcome::WaitReceive | SendOutcome::Failed => {}
            }
        }
    }

    fn catchup_gate_open(&self, group: NodeId, supplier: NodeId) -> bool {
        let membership_complete = self
            .groups
            .group_membership_complete(group)
            .unwrap_or(false);
        self.group_network
            .exchange_quiescent(supplier, group, membership_complete)
    }

    /// The next request waits until the supplier's membership is ready again (§4.2). Nothing is
    /// outstanding, so the answer wait does not apply: membership progress wakes the worker, and
    /// its tick covers a missed wake-up and keeps the paced summaries going. Another ready member
    /// takes over, at once if this one was never asked and otherwise after one answer wait. This
    /// member stays due for a later pass.
    fn wait_for_membership(
        &self,
        group: NodeId,
        supplier: NodeId,
        candidates: &[(NodeId, Via)],
        since: Instant,
        now: Instant,
    ) {
        self.group_network.announce_membership(supplier, group);
        let others: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|(peer, _)| *peer != supplier)
            .collect();
        let mut runtime = self.groupmsg.catchup.lock().unwrap();
        runtime.stats.membership_waits += 1;
        let timing = runtime.timing;
        let Some(state) = runtime.groups.get_mut(&group) else {
            return;
        };
        let Some(walk) = state.walk.as_mut().filter(|walk| walk.supplier == supplier) else {
            return;
        };
        walk.membership_since = Some(since);
        if walk.asked && now.saturating_duration_since(since) < timing.answer_wait {
            return;
        }
        let mut next = walk.clone();
        let passes_used = state.passes_used;
        if !walk.asked {
            // A visit in which nothing was asked uses up neither a supplier nor a pass.
            next.tried_suppliers.retain(|peer| *peer != supplier);
            next.used_suppliers -= 1;
            state.passes_used = passes_used.saturating_sub(1);
        }
        if self.rotate_supplier(state, &mut next, &others, now, timing) {
            state.pending_ready.insert(supplier);
            state.walk = Some(next);
        } else {
            state.passes_used = passes_used;
        }
    }

    async fn drive_walk(&self, group: NodeId, now: Instant) {
        #[derive(Clone)]
        enum Action {
            SendAsk {
                id: Uuid,
                after: Option<CatchupFingerprint>,
                known: Option<CatalogDigest>,
                supplier: NodeId,
                path: Via,
                attempt: u8,
                walk_id: u64,
            },
            SendWant {
                id: Uuid,
                ids: Vec<CatchupFingerprint>,
                supplier: NodeId,
                path: Via,
                attempt: u8,
                walk_id: u64,
            },
        }
        let candidates = self.rotation_candidates(group);
        let _owner = self.identity.id();
        let (action, membership_since) = {
            let mut runtime = self.groupmsg.catchup.lock().unwrap();
            let timing = runtime.timing;
            let Some(mut walk) = ({
                let Some(state) = runtime.groups.get_mut(&group) else {
                    return;
                };
                state.walk.take()
            }) else {
                return;
            };
            if walk.waiting_receive {
                let deadline = walk.retry_at.unwrap_or_else(|| now + timing.answer_wait);
                if now < deadline {
                    walk.retry_at = Some(deadline);
                    runtime.groups.entry(group).or_default().walk = Some(walk);
                    return;
                }
                walk.waiting_receive = false;
                walk.retry_at = None;
                walk.attempts = walk.attempts.saturating_add(1);
                if walk.attempts > REQUEST_ATTEMPTS {
                    let supplier = walk.supplier;
                    let state = runtime.groups.entry(group).or_default();
                    let row = state.peers.entry(supplier).or_default();
                    row.cooldown_until = Some(now + timing.failed_cooldown);
                    row.digest = None;
                    if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                        state.walk = Some(walk);
                    } else {
                        state.finish_walk();
                    }
                    return;
                }
            }
            if let Some(retry_at) = walk.retry_at {
                if now < retry_at {
                    runtime.groups.entry(group).or_default().walk = Some(walk);
                    return;
                }
                walk.retry_at = None;
            }
            if now.saturating_duration_since(walk.started) > PASS_MAX_AGE
                || walk.productive > PASS_MAX_PRODUCTIVE
                || (self.contact(&walk.supplier).is_some() && self.is_blocked(&walk.supplier))
            {
                let supplier = walk.supplier;
                let state = runtime.groups.entry(group).or_default();
                let row = state.peers.entry(supplier).or_default();
                row.cooldown_until = Some(now + timing.failed_cooldown);
                row.digest = None;
                if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                    state.walk = Some(walk);
                } else {
                    state.finish_walk();
                }
                return;
            }
            let timed_out = walk.awaiting.is_some();
            if let Some(awaiting) = walk.awaiting.clone() {
                if now.saturating_duration_since(awaiting.sent_at) < timing.answer_wait {
                    runtime.groups.entry(group).or_default().walk = Some(walk);
                    return;
                }
                walk.awaiting = None;
                match awaiting.binding {
                    RequestBinding::ContactRatchet(rid) => {
                        runtime.clear_record_request_for_reply(
                            walk.supplier,
                            None,
                            rid,
                            awaiting.id,
                        );
                    }
                    RequestBinding::Scoped(rid) => {
                        runtime.clear_record_request_for_reply(
                            walk.supplier,
                            Some(group),
                            rid,
                            awaiting.id,
                        );
                    }
                    RequestBinding::ContactPlain => {}
                }
                walk.attempts = walk.attempts.saturating_add(1);
                if walk.attempts > REQUEST_ATTEMPTS {
                    let supplier = walk.supplier;
                    let state = runtime.groups.entry(group).or_default();
                    let row = state.peers.entry(supplier).or_default();
                    row.cooldown_until = Some(now + timing.failed_cooldown);
                    row.digest = None;
                    if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                        // Continue immediately with the new supplier's first Ask below.
                    } else {
                        state.finish_walk();
                        return;
                    }
                } else {
                    if awaiting.requested.is_empty() {
                        walk.phase = WalkPhase::NeedAsk {
                            after: awaiting.after,
                            known: awaiting.known,
                        };
                    } else {
                        for fp in awaiting.requested {
                            walk.pending_want.insert(fp);
                        }
                        walk.phase = WalkPhase::NeedWant;
                    }
                }
            }
            if runtime.number_priority(group, walk.supplier, walk.path) {
                // Preserve the cursor and attempts, including after an answer timeout, and the
                // time already spent waiting for this supplier's membership.
                runtime.groups.entry(group).or_default().walk = Some(walk);
                if timed_out {
                    self.groupmsg.catchup_wake.notify_one();
                }
                return;
            }
            // Set again below if this supplier's membership is still not ready.
            let membership_since = walk.membership_since.take();
            let action = match &walk.phase {
                WalkPhase::NeedAsk { after, known } => Action::SendAsk {
                    id: Uuid::new_v4(),
                    after: *after,
                    known: *known,
                    supplier: walk.supplier,
                    path: walk.path,
                    attempt: walk.attempts,
                    walk_id: walk.id,
                },
                WalkPhase::NeedWant => {
                    let state = runtime.groups.get(&group).unwrap();
                    let bit = state.supplier_bit(walk.supplier);
                    let ids: Vec<CatchupFingerprint> = walk
                        .pending_want
                        .iter()
                        .filter(|fp| !walk.final_dispositions.contains_key(fp))
                        .filter(|fp| {
                            !state
                                .refused
                                .iter()
                                .any(|row| row.fingerprint == **fp && row.excludes(bit))
                        })
                        .take(MAX_WANT_IDS)
                        .copied()
                        .collect();
                    if ids.is_empty() {
                        let state = runtime.groups.entry(group).or_default();
                        state.finish_walk();
                        return;
                    }
                    Action::SendWant {
                        id: Uuid::new_v4(),
                        ids,
                        supplier: walk.supplier,
                        path: walk.path,
                        attempt: walk.attempts,
                        walk_id: walk.id,
                    }
                }
                WalkPhase::AwaitingPage | WalkPhase::AwaitingSync => {
                    runtime.groups.entry(group).or_default().walk = Some(walk);
                    return;
                }
            };
            runtime.groups.entry(group).or_default().walk = Some(walk);
            (action, membership_since)
        };
        let supplier = match &action {
            Action::SendAsk { supplier, .. } | Action::SendWant { supplier, .. } => *supplier,
        };
        if !self.catchup_gate_open(group, supplier) {
            let since = membership_since.unwrap_or(now);
            self.wait_for_membership(group, supplier, &candidates, since, now);
            return;
        }
        match action {
            Action::SendAsk {
                id,
                after,
                known,
                supplier,
                path,
                attempt,
                walk_id,
            } => {
                let payload = Payload::GroupMsgHave(GroupMsgHave::Ask {
                    id,
                    group_id: group,
                    after: Required(after),
                    known: Required(known),
                });
                let seed = RequestSeed::Walk {
                    walk_id,
                    phase: WalkPhase::AwaitingPage,
                    after,
                    known,
                    requested: Vec::new(),
                };
                let outcome = self
                    .send_frame(
                        group,
                        supplier,
                        path,
                        &payload,
                        Lane::HaveAsk,
                        attempt > 1,
                        FrameRole::Request(seed),
                        None,
                    )
                    .await;
                self.finish_request_send(group, id, supplier, path, outcome)
                    .await;
            }
            Action::SendWant {
                id,
                ids,
                supplier,
                path,
                attempt,
                walk_id,
            } => {
                let requested = ids.clone();
                let payload = Payload::GroupMsgWant(GroupMsgWant {
                    id,
                    group_id: group,
                    ids,
                });
                let seed = RequestSeed::Walk {
                    walk_id,
                    phase: WalkPhase::AwaitingSync,
                    after: None,
                    known: None,
                    requested,
                };
                let outcome = self
                    .send_frame(
                        group,
                        supplier,
                        path,
                        &payload,
                        Lane::Want,
                        attempt > 1,
                        FrameRole::Request(seed),
                        None,
                    )
                    .await;
                self.finish_request_send(group, id, supplier, path, outcome)
                    .await;
            }
        }
    }

    async fn finish_request_send(
        &self,
        group: NodeId,
        id: Uuid,
        supplier: NodeId,
        _path: Via,
        outcome: SendOutcome,
    ) {
        match outcome {
            SendOutcome::Sent => {
                // awaiting was registered before the transmit.
                self.groupmsg.catchup_wake.notify_one();
            }
            SendOutcome::Wait(until) => {
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                if let Some(state) = runtime.groups.get_mut(&group)
                    && let Some(walk) = state.walk.as_mut()
                    && walk.supplier == supplier
                    && walk.awaiting.is_none()
                {
                    walk.retry_at = Some(until);
                }
            }
            SendOutcome::WaitReceive => {
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                let timing = runtime.timing;
                if let Some(state) = runtime.groups.get_mut(&group)
                    && let Some(walk) = state.walk.as_mut()
                    && walk.supplier == supplier
                    && walk.awaiting.is_none()
                {
                    walk.waiting_receive = true;
                    walk.retry_at = Some(Instant::now() + timing.answer_wait);
                }
            }
            SendOutcome::Failed => {
                self.unregister_awaiting(group, supplier, id);
                let candidates = self.rotation_candidates(group);
                let mut runtime = self.groupmsg.catchup.lock().unwrap();
                let timing = runtime.timing;
                let now = Instant::now();
                let Some(state) = runtime.groups.get_mut(&group) else {
                    return;
                };
                let Some(mut walk) = state.walk.take() else {
                    return;
                };
                let supplier = walk.supplier;
                let row = state.peers.entry(supplier).or_default();
                row.cooldown_until = Some(now + timing.failed_cooldown);
                row.digest = None;
                if self.rotate_supplier(state, &mut walk, &candidates, now, timing) {
                    state.walk = Some(walk);
                } else {
                    state.finish_walk();
                }
                drop(runtime);
                self.groupmsg.catchup_wake.notify_one();
            }
        }
    }

    pub(in crate::node) fn catchup_next_wait(&self) -> Option<Duration> {
        let now = Instant::now();
        let runtime = self.groupmsg.catchup.lock().unwrap();
        let timing = runtime.timing;
        let mut next: Option<Instant> = None;
        for state in runtime.groups.values() {
            if let Some(at) = state
                .numbers
                .as_ref()
                .and_then(numbers::Collection::next_wait)
            {
                next = Some(next.map_or(at, |old| old.min(at)));
            }
            for reply in state.pending_replies.values() {
                for at in [reply.due, reply.expires] {
                    next = Some(next.map_or(at, |old| old.min(at)));
                }
            }
            if let Some(walk) = &state.walk {
                if walk.membership_since.is_some() {
                    let due = now + timing.worker_tick;
                    next = Some(next.map_or(due, |old| old.min(due)));
                }
                if let Some(retry_at) = walk.retry_at {
                    next = Some(next.map_or(retry_at, |old| old.min(retry_at)));
                }
                if let Some(awaiting) = &walk.awaiting {
                    let due = awaiting.sent_at + timing.answer_wait;
                    next = Some(next.map_or(due, |old| old.min(due)));
                }
            } else if state.evidence_due() {
                // A timeout can finish a walk without a receive notification.
                return Some(Duration::from_millis(1));
            } else if state.trigger {
                let due = state.resume_at.unwrap_or(now + timing.worker_tick);
                next = Some(next.map_or(due, |old| old.min(due)));
            }
        }
        next.map(|at| {
            at.saturating_duration_since(now)
                .max(Duration::from_millis(1))
        })
    }

    pub(super) fn catchup_inner_payload(inner: &Inner) -> Option<Payload> {
        match inner {
            Inner::GroupMsgHave(have) => Some(Payload::GroupMsgHave(have.clone())),
            Inner::GroupMsgWant(want) => Some(Payload::GroupMsgWant(want.clone())),
            Inner::GroupMsgSync(sync) => Some(Payload::GroupMsgSync(sync.clone())),
            _ => None,
        }
    }

    pub(crate) async fn receive_catchup_inner(
        &self,
        peer: NodeId,
        record_id: Option<u32>,
        lane: CatchupLane,
        inner: Inner,
    ) -> Result<Option<DeferredCatchupReply>> {
        let Some(payload) = Self::catchup_inner_payload(&inner) else {
            return Ok(None);
        };
        self.receive_catchup_payload(peer, Via::Contact, record_id, lane, payload)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_ids_share_one_fifo_slot_across_suppliers_and_wait_for_evidence() {
        let mut state = GroupCatchUp::default();
        let peers = [1, 2, 3].map(|n| Identity::from_seed([n; 32]).unwrap().id());
        let fp = CatchupFingerprint::new([0xff; 16]);
        for peer in &peers[..2] {
            state.push_refused(fp, *peer, RefusalKind::SupplierExcluded, None);
        }
        assert_eq!(state.refused.len(), 1);
        for (n, peer) in peers.into_iter().enumerate() {
            assert_eq!(state.refused[0].excludes(state.supplier_bit(peer)), n < 2);
        }
        let kind = RefusalKind::AwaitingWitness(fp.fingerprint());
        state.push_refused(fp, peers[2], kind, Some((peers[0], None)));
        assert_eq!(state.refused.len(), 1);
        assert!(state.refused[0].excludes(0));
        assert!(state.refused[0].gap.take().is_some());
        state.push_refused(fp, peers[2], kind, Some((peers[0], None)));
        assert!(state.refused[0].gap.is_none());
        for n in 0..REFUSED_SET_CAP as u128 {
            state.push_refused(
                CatchupFingerprint::new(n.to_be_bytes()),
                peers[0],
                RefusalKind::Final,
                None,
            );
        }
        assert_eq!(state.refused.len(), REFUSED_SET_CAP);
        assert!(state.refused.iter().all(|row| row.fingerprint != fp));
    }

    #[test]
    fn history_cache_drops_only_missing_tip_results() {
        let mut cache = HistoryCache::default();
        let missing = vec![[0x11_u8; 8]];
        let resolved = vec![[0x22_u8; 8]];
        let members =
            MembershipPeriods::from([(Identity::generate().unwrap().id(), BTreeSet::new())]);
        cache.insert(7, missing.clone(), None);
        cache.insert(7, resolved.clone(), Some(members.clone()));
        cache.drop_missing();
        assert_eq!(
            cache.get(7, &missing),
            None,
            "missing tip view was kept cached"
        );
        assert_eq!(
            cache.get(7, &resolved),
            Some(Some(members)),
            "resolved tip view was dropped"
        );
        assert_eq!(cache.entries.len(), 1);
    }

    #[test]
    fn number_reply_cannot_release_a_page_request_reservation() {
        let mut runtime = CatchUpRuntime::new();
        let peer = Identity::generate().unwrap().id();
        let group = Identity::generate().unwrap().id();
        let page_id = Uuid::new_v4();
        let number_id = Uuid::new_v4();
        runtime.record_request(peer, None, 1, group, page_id);
        runtime.clear_record_request_for_reply(peer, None, 1, number_id);
        assert!(
            runtime.record_requests.contains_key(&(peer, None, 1)),
            "a NumberReply with another id freed the page reservation"
        );
        runtime.clear_record_request_for_reply(peer, None, 1, page_id);
        assert!(!runtime.record_requests.contains_key(&(peer, None, 1)));
    }
}
