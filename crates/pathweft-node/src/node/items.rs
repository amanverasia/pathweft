//! Sending and receiving large items (photos now, voice later; steps P4 of
//! docs/large-items-design.md, against docs/items-node-contract.md).
//!
//! Rules this module keeps (from the security reviews of the store and of P2):
//! - the store is called only through its async calls or from blocking threads
//!   (`spawn_blocking`), never with a node lock held across the call;
//! - on every offer, want and piece the authenticated sender must fit the row
//!   the message names (and still be a member of its group); a blocked sender
//!   gets no answer at all;
//! - transfer ids and piece keys are drawn fresh from the secure random source;
//! - times are this node's own, and an offer's expiry is limited against them;
//! - new offers per sender are rate-limited, so nobody can force endless index
//!   rewrites; a repeated offer writes nothing;
//! - only the transfer tick changes the state of a row that exists, so a late
//!   write can never overwrite a newer state;
//! - piece writes are saved every eight, at completion and when the route is
//!   lost, never per want (a sync per piece holds up the link reader, and texts
//!   behind it); after a crash the unsaved ones are asked for again;
//!   `done` goes out only after `complete_incoming` returned, and the expiry
//!   sweep runs with the raw clock;
//! - an offer goes only to a pinned contact or a current group member (everybody
//!   on the current format takes items), and a ratchet message is sealed only
//!   while a link to the peer is up;
//! - the receiver pulls: at most `WINDOWED_PIECES` pieces are on their way from
//!   one sender at any time (one from a direct neighbour), so a text is never
//!   stuck behind more than those.
//!
//! The piece keys for offers live in `ItemKeys`, sealed at rest, because the
//! store keeps its own sealed copies for its storage thread and offers need
//! the plaintext key. Rows copied from the store snapshot never contain it.
use super::*;
use crate::items::{
    DeleteOutcome, IncomingFailReason, IncomingRow, IncomingState, ItemResult, ItemStoreError,
    OutgoingFailReason, OutgoingRow, OutgoingState, Row, StoreSnapshot, StoredMeta,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use pathweft_core::link::LinkBinding;
use pathweft_core::{
    ITEM_PIECE_BYTES, ItemKind, ItemRefuseReason, ItemWantStatus, Payload, PieceRange,
    encode_item_piece, validate_item_offer_expiry, validate_item_ranges,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

/// Kinds this build sends and receives. Voice joins when its sender lands;
/// the format and store already carry both kinds.
pub(crate) const ITEM_KINDS: [&str; 2] = ["photo", "page"];
/// Offer resend while no want arrives (design section 4.3 step 2).
const OFFER_RESEND_MS: u64 = 30_000;
/// Offers for one transfer before the sender stops; the count starts again
/// after a quiet `OFFER_ARRIVALS_WINDOW`, or as soon as a want arrives.
const MAX_OFFERS: u8 = 10;
/// Asked pieces that have not arrived are asked for again after this long with
/// no piece from that item (design section 4.3 step 6).
const WANT_STALL: Duration = Duration::from_secs(10);
const MAX_WANTS: u32 = 200;
/// New incoming offers taken per sender in a rolling ten minutes, whatever
/// their fate: refusing one can still rewrite the index with a failed row, so
/// offers beyond this are dropped with no answer and no write. Above the 20
/// items a sender can have waiting.
const OFFER_ARRIVALS_MAX: usize = 24;
const OFFER_ARRIVALS_WINDOW: Duration = Duration::from_secs(600);
/// `items_changed` events: at most two a second in total (contract).
const EMIT_MIN_GAP: Duration = Duration::from_millis(500);
/// A contact that was silent this long and speaks again is "back".
const HEARD_GAP: Duration = Duration::from_secs(30);
/// Open transfers with one contact are put in step at most this often, so a
/// flapping or hostile link cannot use it to cause traffic.
const RESYNC_MIN: Duration = Duration::from_secs(3);
/// A `done` or `refused` is not repeated sooner than this.
const ANSWER_REPEAT: Duration = Duration::from_secs(2);
/// A transfer whose last piece is younger than this is moving: no new want.
const PIECE_FLOWING: Duration = Duration::from_secs(1);
/// Periodic expiry sweep cadence.
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Nearby routes carry items over at most this many hops (design section 4.3).
const MAX_ITEM_HOPS: usize = 4;
/// Pieces asked for from one sender, over all their items together, that may
/// be on the way at once (P2 review points 1 and 2). Every route is limited: a
/// configured route does not tell whether an adapter socket or a relay queue
/// sits on it.
const WINDOWED_PIECES: usize = 2;
/// The same from a direct neighbour (an adapter link or a one-hop path), where
/// a round trip costs little and the link may be a slow radio: a text waits
/// for at most one piece.
const NEIGHBOUR_PIECES: usize = 1;
/// Pieces served for one transfer, as a multiple of its piece count, before
/// the sender gives up on a recipient that keeps asking.
const MAX_SERVES_PER_PIECE: u32 = 4;
/// Pieces served to one recipient in one pass of the tick.
const SERVE_PER_TICK: usize = 2;
/// Wants waiting for the tick, over all peers and per peer.
const WANT_INBOX_MAX: usize = 64;
const WANT_INBOX_PER_PEER: usize = 8;
/// `done` and `refused` answers waiting to go out, and tries for each.
const ANSWERS_MAX: usize = 64;
/// Waiting answers kept per person, and how long one may wait before it is dropped
/// (the sender's next offer asks again).
const ANSWERS_PER_PEER_MAX: usize = 8;
const ANSWER_WAIT_MAX: Duration = Duration::from_secs(5 * 60);
const ANSWER_TRIES: u8 = 5;
const ANSWER_RETRY: Duration = Duration::from_secs(2);
/// Looking for a route, or dialling one, at most this often per destination.
const SEEK_EVERY: Duration = Duration::from_secs(5);
/// Tick periods: work under way, only rows that wait, and nothing at all.
const TICK_BUSY: Duration = Duration::from_millis(250);
const TICK_WAITING: Duration = Duration::from_secs(2);
/// The fallback while nobody is there, for expiry: a little over a minute, so
/// that with the retries below an hour still holds under 60 ticks.
const TICK_IDLE: Duration = Duration::from_secs(65);
/// After a link is lost (or a row starts with none) the peer may be back at
/// once with nothing to say: look again this long after, then only when woken.
const AWAY_RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(6),
    Duration::from_secs(16),
];
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChatRef {
    Contact(NodeId),
    Group(NodeId),
}

impl ChatRef {
    pub(crate) fn json_fields(self) -> Value {
        match self {
            ChatRef::Contact(contact) => json!({"contact": contact}),
            ChatRef::Group(group) => json!({"group": group}),
        }
    }
}

/// The receiver's last want for one item.
#[derive(Default)]
pub(super) struct WantRt {
    count: u32,
    /// The last want, or the last piece that arrived since.
    active: Option<Instant>,
    /// Pieces the last want asked for.
    asked: Vec<PieceRange>,
}

impl WantRt {
    /// Ask at the next tick, unless pieces are arriving right now.
    fn ask_again(&mut self) {
        if self
            .active
            .is_some_and(|at| at.elapsed() < PIECE_FLOWING && !self.asked.is_empty())
        {
            return;
        }
        self.active = None;
        self.asked.clear();
    }
}

/// What the sender knows about one transfer (memory only).
#[derive(Default)]
pub(super) struct Serving {
    queue: VecDeque<u32>,
    queued: HashSet<u32>,
    sent: HashSet<u32>,
    served: u32,
    offers: u8,
    last_offer: Option<Instant>,
    last_want: Option<Instant>,
}

/// A `done` or `refused` still to be sent to the sender of an item.
struct Answer {
    peer: NodeId,
    group: Option<NodeId>,
    status: ItemWantStatus,
    reason: Option<ItemRefuseReason>,
    tries: u8,
    last: Option<Instant>,
    since: Instant,
    /// A stored-copy answer may go over the internet when no nearby link is up.
    internet_ok: bool,
}

/// Transfer pacing and serving state (memory only; the store rows are the truth).
#[derive(Default)]
pub(crate) struct ItemRuntime {
    incoming_wants: HashMap<Uuid, WantRt>,
    offer_arrivals: HashMap<NodeId, VecDeque<Instant>>,
    /// Contacts to put transfers in step with, and when that was last done.
    back: HashSet<NodeId>,
    resynced: HashMap<NodeId, Instant>,
    /// Something is open or to be answered, as of the last tick: only then is a
    /// returning link a reason to wake.
    waiting: bool,
    /// Open peers with no link, and since when.
    away: HashMap<NodeId, Instant>,
    heard: HashMap<NodeId, Instant>,
    /// The link each peer with an open transfer was last seen up on.
    link_marks: HashMap<NodeId, Option<LinkBinding>>,
    /// When each transfer was last answered `done` or `refused`.
    answered: HashMap<Uuid, Instant>,
    /// Tests only: ticks run, and the sleep the last one asked for (`None`:
    /// until something wakes it).
    #[cfg(test)]
    pub(super) ticks: u32,
    #[cfg(test)]
    pub(super) asked_wait: Option<Duration>,
    /// Tests only: how often transfers were put in step.
    #[cfg(test)]
    pub(super) resyncs: u32,
    /// Tests only: this node's `done` answers are lost on the way.
    #[cfg(test)]
    pub(super) lose_done: bool,
    /// Wants as they arrived, for the tick to apply: the sender's row, the
    /// group it arrived in over a group-only session, and the want.
    inbox: VecDeque<(NodeId, Option<NodeId>, ItemWantMsg, bool)>,
    /// By transfer id.
    serving: HashMap<Uuid, Serving>,
    answers: HashMap<Uuid, Answer>,
    sought: HashMap<NodeId, Instant>,
    dialled: HashMap<SocketAddr, Instant>,
    flushed_without_route: HashSet<Uuid>,
    pending_chats: VecDeque<ChatRef>,
    pending_set: HashSet<ChatRef>,
    last_emit: Option<Instant>,
    last_sweep: Option<Instant>,
    rr_tick: usize,
    /// Row key -> (signature, chat), for `items_changed` chat diffing.
    signatures: HashMap<String, (u64, ChatRef)>,
}

impl ItemRuntime {
    fn note_changed(&mut self, chat: ChatRef) {
        if self.pending_set.insert(chat) {
            self.pending_chats.push_back(chat);
        }
    }

    fn prune(&mut self, live_wires: &HashSet<Uuid>, live_incoming: &HashSet<Uuid>) {
        self.serving.retain(|id, _| live_wires.contains(id));
        self.incoming_wants
            .retain(|id, _| live_incoming.contains(id));
        self.flushed_without_route
            .retain(|id| live_incoming.contains(id));
    }

    /// Queue a `done` or `refused`; a newer one for the same item replaces it.
    fn answer(
        &mut self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        status: ItemWantStatus,
        reason: Option<ItemRefuseReason>,
    ) {
        self.answer_routed(item_id, peer, group, status, reason, false);
    }

    pub(super) fn answer_routed(
        &mut self,
        item_id: Uuid,
        peer: NodeId,
        group: Option<NodeId>,
        status: ItemWantStatus,
        reason: Option<ItemRefuseReason>,
        internet_ok: bool,
    ) {
        let now = Instant::now();
        self.answers
            .retain(|_, answer| now.duration_since(answer.since) < ANSWER_WAIT_MAX);
        if !self.answers.contains_key(&item_id)
            && (self.answers.len() >= ANSWERS_MAX
                || self
                    .answers
                    .values()
                    .filter(|answer| answer.peer == peer)
                    .count()
                    >= ANSWERS_PER_PEER_MAX)
        {
            return;
        }
        if self
            .answered
            .get(&item_id)
            .is_some_and(|at| at.elapsed() < ANSWER_REPEAT)
        {
            return;
        }
        self.answers.insert(
            item_id,
            Answer {
                peer,
                group,
                status,
                reason,
                tries: 0,
                last: None,
                since: now,
                internet_ok,
            },
        );
    }
}

// ----- sender piece-key vault -----

const ITEM_KEYS_LABEL: &[u8] = b"pathweft/item-sender-key/v1";
const ITEM_KEYS_MAX_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredKeys {
    version: u8,
    owner: NodeId,
    /// Wire item id (hex) -> hex of the at-rest sealed key.
    keys: BTreeMap<String, String>,
}

/// Where outgoing offers get their plaintext piece keys. Sealed at rest with
/// the identity key, one file beside the control socket, saved on blocking
/// threads like every other slow save here.
pub(crate) struct ItemKeys {
    path: PathBuf,
    owner: NodeId,
    identity: Arc<Identity>,
    keys: Mutex<HashMap<Uuid, [u8; 32]>>,
    /// Transfers seen live in the store: only these may be pruned, so a key put
    /// for a row that is still being saved is never dropped.
    seen: Mutex<HashSet<Uuid>>,
    /// One save at a time, so an older copy never lands after a newer one.
    saving: Mutex<()>,
}

impl ItemKeys {
    pub(crate) fn open(
        control: &std::path::Path,
        identity: Arc<Identity>,
        owner: NodeId,
    ) -> Arc<Self> {
        let path = storage::state_path(control, ".item-keys.json")
            .unwrap_or_else(|_| control.with_extension("item-keys.json"));
        let mut keys = HashMap::new();
        let raw: Option<serde_json::Value> = storage::read_private_json(&path, ITEM_KEYS_MAX_BYTES)
            .ok()
            .flatten();
        let stored: Option<StoredKeys> = match raw {
            Some(raw)
                if raw
                    .get("version")
                    .and_then(serde_json::Value::as_u64)
                    .is_some()
                    && !storage::is_present_version(
                        &raw,
                        u64::from(storage::version::ITEM_KEYS),
                    ) =>
            {
                storage::set_aside_old_state(&path);
                None
            }
            Some(raw) => storage::from_state_value(raw).ok(),
            None => None,
        };
        if let Some(stored) = stored
            && stored.version == storage::version::ITEM_KEYS
            && stored.owner == owner
        {
            for (id_hex, sealed_hex) in stored.keys {
                let (Ok(id), Ok(sealed)) = (Uuid::parse_str(&id_hex), hex::decode(&sealed_hex))
                else {
                    continue;
                };
                let label = item_key_label(&id);
                if let Ok(opened) = identity.open_at_rest(&label, &sealed)
                    && opened.len() == 32
                {
                    let mut key = [0_u8; 32];
                    key.copy_from_slice(&opened);
                    keys.insert(id, key);
                }
            }
        }
        let seen = keys.keys().copied().collect();
        Arc::new(Self {
            path,
            owner,
            identity,
            keys: Mutex::new(keys),
            seen: Mutex::new(seen),
            saving: Mutex::new(()),
        })
    }

    pub(crate) fn get(&self, wire: &Uuid) -> Option<[u8; 32]> {
        self.keys.lock().unwrap().get(wire).copied()
    }

    pub(crate) fn put(&self, wire: Uuid, key: [u8; 32]) {
        self.keys.lock().unwrap().insert(wire, key);
    }

    /// Drop every key whose transfer was live once and is not any more.
    /// Returns whether any went.
    pub(crate) fn retain_wires(&self, live: &HashSet<Uuid>) -> bool {
        let mut seen = self.seen.lock().unwrap();
        let mut keys = self.keys.lock().unwrap();
        let before = keys.len();
        keys.retain(|wire, key| {
            let keep = live.contains(wire) || !seen.contains(wire);
            if !keep {
                seen_zero(key);
            }
            keep
        });
        seen.extend(live.iter().copied());
        seen.retain(|wire| keys.contains_key(wire));
        keys.len() != before
    }

    pub(crate) fn remove(&self, wire: &Uuid) -> bool {
        let mut keys = self.keys.lock().unwrap();
        let Some(mut key) = keys.remove(wire) else {
            return false;
        };
        seen_zero(&mut key);
        true
    }

    /// Save now, on the caller's thread. Callers run this on blocking threads.
    pub(crate) fn save_now(&self) -> Result<()> {
        let _one = self.saving.lock().unwrap();
        let stored = {
            let keys = self.keys.lock().unwrap();
            let mut sealed_map = BTreeMap::new();
            for (id, key) in keys.iter() {
                let label = item_key_label(id);
                let sealed = self
                    .identity
                    .seal_at_rest(&label, key)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                sealed_map.insert(id.to_string(), hex::encode(sealed));
            }
            StoredKeys {
                version: storage::version::ITEM_KEYS,
                owner: self.owner,
                keys: sealed_map,
            }
        };
        let bytes = serde_json::to_vec(&stored)?;
        ensure!(
            bytes.len() <= ITEM_KEYS_MAX_BYTES,
            "item keys exceed the size limit"
        );
        storage::write_private_state(&self.path, self.owner, &bytes, ITEM_KEYS_MAX_BYTES)
    }

    /// Save on a blocking thread and wait for it.
    pub(crate) async fn save(self: &Arc<Self>) -> Result<()> {
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || this.save_now())
            .await
            .map_err(|_| anyhow::anyhow!("node is stopped"))?
    }

    /// Schedule a save on a blocking thread; the reply is not waited for.
    pub(crate) fn save_soon(self: &Arc<Self>) {
        let this = Arc::clone(self);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _ = this.save_now();
            });
        }
    }
}

fn item_key_label(id: &Uuid) -> Vec<u8> {
    let mut label = Vec::with_capacity(ITEM_KEYS_LABEL.len() + 16);
    label.extend_from_slice(ITEM_KEYS_LABEL);
    label.extend_from_slice(id.as_bytes());
    label
}

fn seen_zero(key: &mut [u8; 32]) {
    key.fill(0);
}

fn fresh_key() -> [u8; 32] {
    *pathweft_core::random_secret()
}

fn fresh_id() -> Uuid {
    // A transfer id is a capability-shaped random value; draw it from the
    // secure source like the keys, not from a seeded generator.
    Uuid::from_slice(&fresh_key()[..16]).expect("sixteen bytes")
}

pub(super) fn item_now_ms() -> u64 {
    outbox::now_ms().unwrap_or(0)
}

/// Map a block the store thread is already running on errors to the exact
/// contract error prefixes (docs/items-node-contract.md, "Errors").
fn item_store_error(error: ItemStoreError) -> anyhow::Error {
    match error {
        ItemStoreError::SpaceFull => anyhow::anyhow!("item_space_full: photo space is full"),
        ItemStoreError::QueueFull => {
            anyhow::anyhow!("item_queue_full: too many photos are waiting to send")
        }
        ItemStoreError::TooLarge => anyhow::anyhow!("item_too_large: this photo is too large"),
        ItemStoreError::NotFound => anyhow::anyhow!("item_not_found: no such item"),
        ItemStoreError::NotReady => anyhow::anyhow!("item_not_ready: not received yet"),
        ItemStoreError::NotRetryable => {
            anyhow::anyhow!("item_not_retryable: this item cannot be sent again")
        }
        ItemStoreError::Closed => anyhow::anyhow!("node is stopped"),
        ItemStoreError::JobQueueFull => {
            anyhow::anyhow!("item_queue_full: too many photos are waiting to send")
        }
        // The text of a disk fault can name paths: it stays here.
        ItemStoreError::Io(_) => {
            anyhow::anyhow!("item_storage: the photo could not be saved or read")
        }
        other => anyhow::anyhow!("item_bad_request: {other}"),
    }
}

fn parse_kind(name: &str) -> Result<ItemKind> {
    match name {
        "photo" => Ok(ItemKind::Photo),
        "voice" => Ok(ItemKind::Voice),
        "page" => Ok(ItemKind::Page),
        _ => bail!("item_unknown_kind: only photo, voice and page items are known"),
    }
}

pub(super) fn kind_name(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Photo => "photo",
        ItemKind::Voice => "voice",
        ItemKind::Page => "page",
    }
}

fn received_count(ranges: &[PieceRange]) -> u32 {
    ranges.iter().map(|range| range.end - range.start).sum()
}

/// How many pieces of `asked` are not covered by `received` yet.
fn asked_not_received(asked: &[PieceRange], received: &[PieceRange]) -> usize {
    let mut missing = 0;
    for range in asked {
        for index in range.start..range.end {
            if !received
                .iter()
                .any(|have| have.start <= index && index < have.end)
            {
                missing += 1;
            }
        }
    }
    missing
}

/// Whether a piece write error means "maybe sent": the write clock timed out
/// (it runs through the bulk pause and any wait behind normal frames), so the
/// piece may be on the wire. The receiver's have/want decides what is missing.
pub(super) fn item_write_maybe_sent(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.to_string().contains("write timed out"))
}

/// Whether an error says only that a queue of a link was full, or the write
/// timed out: the link itself has not failed.
fn item_link_busy(error: &anyhow::Error) -> bool {
    item_write_maybe_sent(error) || format!("{error:#}").contains("queue is full")
}

fn ranges_cover(asked: &[PieceRange], received: &[PieceRange]) -> bool {
    asked_not_received(asked, received) == 0
}

/// The first `allowance` pieces of `ranges`, as ranges again.
fn clip_ranges(ranges: &[PieceRange], allowance: usize) -> Vec<PieceRange> {
    let mut out: Vec<PieceRange> = Vec::new();
    let mut left = allowance;
    for range in ranges {
        if left == 0 {
            break;
        }
        let take = usize::try_from(range.end - range.start)
            .unwrap_or(usize::MAX)
            .min(left);
        if take == 0 {
            continue;
        }
        out.push(PieceRange {
            start: range.start,
            end: range.start + u32::try_from(take).unwrap_or(u32::MAX),
        });
        left -= take;
    }
    out
}

fn progress_of(done: u32, total: u32) -> u64 {
    if total == 0 {
        return 0;
    }
    u64::from(done) * 100 / u64::from(total)
}

fn outgoing_state(row: &OutgoingRow) -> (&'static str, Option<&'static str>) {
    match row.state {
        OutgoingState::Waiting => ("waiting", None),
        OutgoingState::Sending => ("sending", None),
        OutgoingState::Sent => ("sent", None),
        OutgoingState::Failed(OutgoingFailReason::NoRoom) => ("failed", Some("no_room")),
        OutgoingState::Failed(OutgoingFailReason::Expired) => ("failed", Some("expired")),
        OutgoingState::Failed(OutgoingFailReason::Refused) => ("failed", Some("refused")),
    }
}

fn incoming_state(row: &IncomingRow) -> (&'static str, Option<&'static str>) {
    match row.state {
        IncomingState::Receiving => ("receiving", None),
        IncomingState::Paused => ("paused", None),
        IncomingState::Received => ("received", None),
        IncomingState::Failed(IncomingFailReason::Broken) => ("failed", Some("broken")),
        IncomingState::Failed(IncomingFailReason::GaveUp) => ("failed", Some("gave_up")),
        IncomingState::Failed(IncomingFailReason::Stalled) => ("failed", Some("gave_up")),
        IncomingState::Failed(IncomingFailReason::Expired) => ("failed", Some("expired")),
        IncomingState::Failed(IncomingFailReason::SpaceFull) => ("failed", Some("space_full")),
        IncomingState::Failed(IncomingFailReason::PageFuture) => ("failed", Some("page_future")),
    }
}

fn meta_fields(meta: &StoredMeta, out: &mut serde_json::Map<String, Value>) {
    match meta {
        StoredMeta::Photo {
            thumbnail_len,
            width,
            height,
            caption,
        } => {
            out.insert("thumbnail_size".into(), json!(thumbnail_len));
            out.insert("width".into(), json!(width));
            out.insert("height".into(), json!(height));
            if let Some(caption) = caption {
                out.insert("caption".into(), json!(caption));
            }
        }
        StoredMeta::Voice {
            waveform_len,
            duration_ms,
        } => {
            out.insert("thumbnail_size".into(), json!(waveform_len));
            out.insert("duration_ms".into(), json!(duration_ms));
        }
        StoredMeta::Page {
            page_key,
            label,
            version,
            gone,
            ..
        } => {
            out.insert("page_key".into(), json!(page_key.to_string()));
            out.insert("label".into(), json!(label.as_str()));
            out.insert("version".into(), json!(version));
            out.insert("gone".into(), json!(gone));
        }
    }
}

fn thumbnail_ready(row: &IncomingRow) -> bool {
    let thumb = row.meta.thumbnail_len();
    let needed = thumb.div_ceil(ITEM_PIECE_BYTES as u32);
    received_count(&row.received) >= needed
        && row
            .received
            .iter()
            .any(|range| range.start == 0 && range.end >= needed)
}

impl State {
    /// Run one store call on a blocking thread; never on an async worker and
    /// never with a node lock held by the caller across it.
    pub(super) async fn items_call<T: Send + 'static>(
        &self,
        call: impl FnOnce(Arc<crate::items::ItemStore>) -> ItemResult<T> + Send + 'static,
    ) -> Result<T> {
        let store = Arc::clone(&self.items);
        tokio::task::spawn_blocking(move || call(store))
            .await
            .map_err(|_| anyhow::anyhow!("node is stopped"))?
            .map_err(item_store_error)
    }

    pub(super) async fn items_snapshot(&self) -> Result<StoreSnapshot> {
        self.items.snapshot_async().await.map_err(item_store_error)
    }

    fn item_chat(&self, contact: Option<NodeId>, group: Option<NodeId>) -> Result<ChatRef> {
        match (contact, group) {
            (Some(contact), None) => Ok(ChatRef::Contact(contact)),
            (None, Some(group)) => Ok(ChatRef::Group(group)),
            _ => bail!("item_bad_chat: name exactly one chat"),
        }
    }

    fn item_contact_pin(&self, contact: NodeId) -> Result<PublicKey> {
        match self.contact(&contact) {
            Some(pin) if !self.is_blocked(&contact) => Ok(pin),
            _ => bail!("item_no_contact: not a pinned, unblocked contact"),
        }
    }

    pub(super) fn item_group_members(&self, group: NodeId) -> Result<Vec<NodeId>> {
        let members = self
            .groups
            .group_members(group)
            .ok_or_else(|| anyhow::anyhow!("item_not_member: this group is not known here"))?;
        if !members.contains(&self.identity.id()) {
            bail!("item_not_member: you are not a member of this group");
        }
        let mut list: Vec<NodeId> = members
            .into_iter()
            .filter(|member| *member != self.identity.id() && !self.is_blocked(member))
            .collect();
        list.sort();
        Ok(list)
    }

    pub(crate) fn item_wake(&self) {
        self.items_wake.notify_one();
    }

    /// Nearby first (E-134): a nearby route is live and nearby pieces are coming
    /// (or the offer was just accepted nearby). A stored fetch waits meanwhile.
    pub(super) fn item_store_in_nearby_coming(&self, row: &IncomingRow, now_ms: u64) -> bool {
        if !self.item_live(row.sender, row.group_id) {
            return false;
        }
        let rt = self.items_rt.lock().unwrap();
        let want_active = rt
            .incoming_wants
            .get(&row.item_id)
            .is_some_and(|want| want.active.is_some_and(|at| at.elapsed() < WANT_STALL));
        let recent = row.piece_ms != 0
            && now_ms.saturating_sub(row.piece_ms) < WANT_STALL.as_millis() as u64;
        want_active || recent
    }

    pub(super) async fn item_can_send(
        &self,
        contact: Option<NodeId>,
        group: Option<NodeId>,
        kind: &str,
    ) -> Result<Value> {
        let chat = self.item_chat(contact, group)?;
        let _kind = parse_kind(kind)?;
        let snapshot = self.items_snapshot().await?;
        let space = &snapshot.space;
        let (node_ok, node_reason) = if space.waiting_to_send >= space.waiting_limit {
            (false, Some("queue_full"))
        } else if space.used >= space.limit {
            (false, Some("space_full"))
        } else {
            (true, None)
        };
        let kinds: Vec<Value> = ITEM_KINDS.iter().map(|k| json!(k)).collect();
        let mut out = json!({
            "kinds": kinds,
            "node_ok": node_ok,
        });
        if let Some(reason) = node_reason {
            out["node_reason"] = json!(reason);
        }
        match chat {
            ChatRef::Contact(peer) => {
                self.item_contact_pin(peer)?;
                out["nearby"] = json!(self.item_nearby(peer, None));
            }
            ChatRef::Group(group) => {
                let nearby = self
                    .item_group_members(group)?
                    .into_iter()
                    .filter(|member| self.item_nearby(*member, Some(group)))
                    .count();
                out["members_nearby"] = json!(nearby);
            }
        }
        Ok(out)
    }

    pub(super) async fn item_space(&self) -> Result<Value> {
        let snapshot = self.items_snapshot().await?;
        let mut kinds = json!({
            "photo": {"used": 0, "count": 0},
            "voice": {"used": 0, "count": 0},
        });
        for (kind, used, count) in &snapshot.per_kind {
            kinds[kind_name(*kind)] = json!({"used": used, "count": count});
        }
        Ok(json!({
            "used": snapshot.space.used,
            "limit": snapshot.space.limit,
            "per_chat_limit": snapshot.space.per_chat_limit,
            "count": snapshot.space.count,
            "kinds": kinds,
            "waiting_to_send": snapshot.space.waiting_to_send,
            "waiting_limit": snapshot.space.waiting_limit,
        }))
    }

    pub(super) async fn item_revision(&self) -> Result<Value> {
        let snapshot = self.items_snapshot().await?;
        Ok(json!({"revision": snapshot.revision}))
    }

    fn outgoing_row_json(&self, row: &OutgoingRow) -> Value {
        let (state, reason) = outgoing_state(row);
        let mut out = json!({
            "id": row.logical_id,
            "kind": kind_name(row.kind),
            "own": true,
            "author": self.identity.id(),
            "created_ms": row.created_ms,
            "size": row.total_len,
            "state": state,
            "thumbnail_ready": true,
        });
        meta_fields(&row.meta, out.as_object_mut().unwrap());
        if let Some(reason) = reason {
            out["reason"] = json!(reason);
        }
        if state == "sending" {
            out["progress"] = json!(progress_of(row.pieces_sent, u32::from(row.piece_count)));
        }
        if let Some(store) = self.outgoing_store_state(row) {
            out["store"] = json!(store);
        }
        if let Some(sent) = storage::visible_sent_at_ms(row.created_ms, row.created_ms) {
            out["sent_at_ms"] = json!(sent);
        }
        out["retry"] = json!(state == "failed" && self.item_retryable(row));
        if state != "sent" {
            out["expires_ms"] = json!(row.expiry_ms);
        }
        out
    }

    fn item_retryable(&self, row: &OutgoingRow) -> bool {
        if self.is_blocked(&row.recipient) || row.dropped {
            return false;
        }
        matches!(row.state, OutgoingState::Failed(_))
    }

    fn incoming_row_json(&self, row: &IncomingRow) -> Value {
        let (state, reason) = incoming_state(row);
        // A stored copy is shown only after the whole item passed its checks.
        let show_thumb =
            thumbnail_ready(row) && !(row.store_places > 0 && row.state.is_incomplete());
        let mut out = json!({
            "id": row.item_id,
            "kind": kind_name(row.kind),
            "own": false,
            "author": row.sender,
            "created_ms": row.created_ms,
            "size": row.total_len,
            "state": state,
            "thumbnail_ready": show_thumb,
        });
        if let Some(store) = items_store_in::incoming_store_state(row) {
            out["store"] = json!(store);
        }
        if row.state == IncomingState::Received && row.store_received {
            out["over"] = json!("internet");
        }
        meta_fields(&row.meta, out.as_object_mut().unwrap());
        if let Some(sent) = storage::visible_sent_at_ms(row.sent_at_ms, row.created_ms) {
            out["sent_at_ms"] = json!(sent);
        }
        if let Some(reason) = reason {
            out["reason"] = json!(reason);
        }
        if state == "receiving" || state == "paused" {
            out["progress"] = json!(progress_of(
                received_count(&row.received),
                u32::from(row.piece_count)
            ));
        }
        out["retry"] = json!(false);
        if state != "received" {
            out["expires_ms"] = json!(row.expiry_ms);
        }
        out
    }

    fn group_outgoing_json(&self, rows: &[OutgoingRow]) -> Value {
        let first = &rows[0];
        let sent = rows
            .iter()
            .filter(|row| row.state == OutgoingState::Sent)
            .count();
        let failed_rows: Vec<&OutgoingRow> = rows
            .iter()
            .filter(|row| matches!(row.state, OutgoingState::Failed(_)))
            .collect();
        let sending = rows.iter().any(|row| row.state == OutgoingState::Sending);
        let waiting = rows.iter().any(|row| row.state == OutgoingState::Waiting);
        let (state, reason) = if sending {
            ("sending", None)
        } else if waiting {
            ("waiting", None)
        } else if sent > 0 {
            ("sent", None)
        } else if !failed_rows.is_empty() {
            // The most common failure reason wins; ties break by first row order.
            let mut counts: Vec<(&'static str, usize)> = Vec::new();
            for row in &failed_rows {
                let (_, reason) = outgoing_state(row);
                let reason = reason.unwrap_or("refused");
                match counts.iter_mut().find(|(name, _)| *name == reason) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((reason, 1)),
                }
            }
            counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            ("failed", counts.first().map(|(reason, _)| *reason))
        } else {
            ("waiting", None)
        };
        let mut out = json!({
            "id": first.logical_id,
            "kind": kind_name(first.kind),
            "own": true,
            "author": self.identity.id(),
            "created_ms": first.created_ms,
            "size": first.total_len,
            "state": state,
            "thumbnail_ready": true,
            "recipients_total": rows.len(),
            "recipients_sent": sent,
            "recipients_failed": failed_rows.len(),
        });
        meta_fields(&first.meta, out.as_object_mut().unwrap());
        if let Some(sent) = storage::visible_sent_at_ms(first.created_ms, first.created_ms) {
            out["sent_at_ms"] = json!(sent);
        }
        if let Some(reason) = reason {
            out["reason"] = json!(reason);
        }
        if state == "sending" || state == "waiting" && sending {
            let done: u32 = rows.iter().map(|row| row.pieces_sent).sum();
            let total = u32::from(first.piece_count) * rows.len() as u32;
            out["progress"] = json!(progress_of(done, total));
        }
        out["retry"] = json!(failed_rows.iter().any(|row| self.item_retryable(row)));
        if state != "sent" {
            out["expires_ms"] = json!(first.expiry_ms);
        }
        out
    }

    pub(super) async fn item_list(
        &self,
        contact: Option<NodeId>,
        group: Option<NodeId>,
        start: usize,
        limit: Option<usize>,
    ) -> Result<Value> {
        let chat = self.item_chat(contact, group)?;
        // The chat must be one we hold: a pinned unblocked contact, or a group
        // we are a member of. Listing another chat would leak its row shapes.
        match chat {
            ChatRef::Contact(peer) => {
                self.item_contact_pin(peer)?;
            }
            ChatRef::Group(group) => {
                self.item_group_members(group)?;
            }
        }
        let snapshot = self.items_snapshot().await?;
        let mut entries: Vec<(u64, String, Value)> = Vec::new();
        let mut outgoing_groups: HashMap<Uuid, Vec<OutgoingRow>> = HashMap::new();
        for row in &snapshot.rows {
            if crate::items::row_is_visit(row) {
                continue;
            }
            match row {
                Row::Outgoing(row) => {
                    let belongs = match chat {
                        ChatRef::Contact(peer) => row.group_id.is_none() && row.recipient == peer,
                        ChatRef::Group(group) => row.group_id == Some(group),
                    };
                    if belongs {
                        outgoing_groups
                            .entry(row.logical_id)
                            .or_default()
                            .push(row.clone());
                    }
                }
                Row::Incoming(row) => {
                    let belongs = match chat {
                        ChatRef::Contact(peer) => row.group_id.is_none() && row.sender == peer,
                        ChatRef::Group(group) => row.group_id == Some(group),
                    };
                    if belongs {
                        entries.push((
                            row.created_ms,
                            row.item_id.to_string(),
                            self.incoming_row_json(row),
                        ));
                    }
                }
            }
        }
        for (logical, rows) in &outgoing_groups {
            let value = if rows.len() == 1 && rows[0].group_id.is_none() {
                self.outgoing_row_json(&rows[0])
            } else {
                self.group_outgoing_json(rows)
            };
            entries.push((rows[0].created_ms, logical.to_string(), value));
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let total = entries.len();
        let limit = limit.unwrap_or(50).clamp(1, 100);
        let items: Vec<Value> = entries
            .into_iter()
            .skip(start)
            .take(limit)
            .map(|(_, _, value)| value)
            .collect();
        Ok(json!({
            "items": items,
            "total": total,
            "revision": snapshot.revision,
        }))
    }

    pub(super) async fn item_recipients(&self, id: Uuid) -> Result<Value> {
        let snapshot = self.items_snapshot().await?;
        let mut recipients = Vec::new();
        for row in &snapshot.rows {
            if let Row::Outgoing(row) = row
                && row.logical_id == id
            {
                let (state, reason) = outgoing_state(row);
                let mut entry = json!({
                    "member": row.recipient,
                    "state": state,
                    "progress": progress_of(row.pieces_sent, u32::from(row.piece_count)),
                });
                if let Some(reason) = reason {
                    entry["reason"] = json!(reason);
                }
                recipients.push(entry);
            }
        }
        if recipients.is_empty() {
            bail!("item_not_found: no such item");
        }
        recipients.sort_by_key(|entry| entry["member"].as_str().unwrap_or("").to_owned());
        Ok(json!({"recipients": recipients}))
    }

    pub(super) async fn item_read(
        &self,
        id: Uuid,
        part: &str,
        offset: usize,
        max: Option<usize>,
    ) -> Result<Value> {
        if part != "thumbnail" && part != "data" {
            bail!("item_bad_request: part must be thumbnail or data");
        }
        let snapshot = self.items_snapshot().await?;
        let max = max.unwrap_or(262_144).clamp(1, 262_144);
        // Own item (by logical id) or incoming (by item id): the store reads
        // on its thread and returns the bytes to slice here.
        let mut own_meta: Option<StoredMeta> = None;
        let mut incoming_grand: Option<StoredMeta> = None;
        let mut incoming_state_name: Option<&'static str> = None;
        let mut incoming_store_places = 0_u8;
        for row in &snapshot.rows {
            match row {
                Row::Outgoing(row) if row.logical_id == id => own_meta = Some(row.meta.clone()),
                Row::Incoming(row) if row.item_id == id => {
                    incoming_grand = Some(row.meta.clone());
                    incoming_state_name = Some(incoming_state(row).0);
                    incoming_store_places = row.store_places;
                }
                _ => {}
            }
        }
        let (bytes, total) = if let Some(meta) = own_meta {
            let item = self.items_call(move |store| store.read_own(id)).await?;
            let thumb_len = meta.thumbnail_len() as usize;
            let part_bytes: Vec<u8> = if part == "thumbnail" {
                item[..thumb_len.min(item.len())].to_vec()
            } else {
                item[thumb_len.min(item.len())..].to_vec()
            };
            let total = part_bytes.len() as u64;
            (part_bytes, total)
        } else if let Some(meta) = incoming_grand {
            if part == "thumbnail" {
                if incoming_store_places > 0 && incoming_state_name != Some("received") {
                    bail!("item_not_ready: the whole photo has not arrived yet");
                }
                let bytes = self
                    .items_call(move |store| store.read_incoming_thumbnail(id))
                    .await?;
                // Checked before it reaches a decoder: the sender chose these bytes.
                if matches!(meta, StoredMeta::Photo { .. }) && !jpeg_markers_ok(&bytes) {
                    bail!("item_not_found: no preview for this item");
                }
                let total = bytes.len() as u64;
                (bytes, total)
            } else {
                if incoming_state_name != Some("received") {
                    bail!("item_not_ready: the full item has not arrived yet");
                }
                // The store returns the whole item here; the data part starts
                // after the thumbnail (or voice waveform).
                let item = self
                    .items_call(move |store| store.read_incoming_data(id))
                    .await?;
                let thumb_len = meta.thumbnail_len() as usize;
                let bytes: Vec<u8> = item[thumb_len.min(item.len())..].to_vec();
                let total = bytes.len() as u64;
                (bytes, total)
            }
        } else {
            bail!("item_not_found: no such item");
        };
        let start = offset.min(bytes.len());
        let end = (start + max).min(bytes.len());
        let slice = &bytes[start..end];
        Ok(json!({
            "bytes": BASE64_STANDARD.encode(slice),
            "offset": start,
            "total": total,
            "more": end < bytes.len(),
        }))
    }

    pub(super) async fn item_retry(&self, id: Uuid) -> Result<Value> {
        let snapshot = self.items_snapshot().await?;
        let mut retries: Vec<(NodeId, Uuid, [u8; 32])> = Vec::new();
        let mut group_id: Option<NodeId> = None;
        let mut found = false;
        for row in &snapshot.rows {
            if let Row::Outgoing(row) = row
                && row.logical_id == id
            {
                found = true;
                group_id = row.group_id;
                if self.item_retryable(row) {
                    let wire = fresh_id();
                    let key = fresh_key();
                    self.item_keys.put(wire, key);
                    retries.push((row.recipient, wire, key));
                }
            }
        }
        if !found {
            bail!("item_not_found: no such item");
        }
        if retries.is_empty() {
            bail!("item_not_retryable: nothing failed in a way that can be sent again");
        }
        let now = item_now_ms();
        let expiry = now
            + if group_id.is_some() {
                30 * DAY_MS
            } else {
                7 * DAY_MS
            };
        self.item_keys.save().await?;
        let wires: Vec<Uuid> = retries.iter().map(|retry| retry.1).collect();
        let revision = match self
            .items_call(move |store| store.retry_outgoing(id, retries, expiry))
            .await
        {
            Ok(revision) => revision,
            Err(error) => {
                for wire in &wires {
                    self.item_keys.remove(wire);
                }
                return Err(error);
            }
        };
        self.item_wake();
        Ok(json!({"revision": revision}))
    }

    pub(super) async fn item_delete(&self, id: Uuid) -> Result<Value> {
        let snapshot = self.items_snapshot().await?;
        let mut wires: Vec<Uuid> = Vec::new();
        for row in &snapshot.rows {
            match row {
                Row::Outgoing(row) if row.logical_id == id => wires.push(row.wire_item_id),
                Row::Incoming(row) if row.item_id == id => wires.push(row.item_id),
                _ => {}
            }
        }
        if wires.is_empty() {
            bail!("item_not_found: no such item");
        }
        self.item_store_in_cancel_item(id);
        let outcome: DeleteOutcome = self.items_call(move |store| store.delete_item(id)).await?;
        if !outcome.found {
            bail!("item_not_found: no such item");
        }
        let mut changed = false;
        for wire in &wires {
            changed |= self.item_keys.remove(wire);
        }
        if changed {
            self.item_keys.save_soon();
        }
        self.item_wake();
        Ok(json!({"freed": outcome.freed, "revision": outcome.revision}))
    }

    pub(super) async fn item_delete_all(&self, kind: Option<&str>) -> Result<Value> {
        let kind = match kind {
            Some(name) => Some(parse_kind(name)?),
            None => None,
        };
        let snapshot = self.items_snapshot().await?;
        let mut wires: Vec<Uuid> = Vec::new();
        for row in &snapshot.rows {
            let (row_kind, wire) = match row {
                Row::Outgoing(row) => (row.kind, row.wire_item_id),
                Row::Incoming(row) => (row.kind, row.item_id),
            };
            if kind.is_none_or(|want| want == row_kind) {
                wires.push(wire);
            }
        }
        self.item_store_in_cancel_all();
        let outcome: DeleteOutcome = self.items_call(move |store| store.delete_all(kind)).await?;
        let mut changed = false;
        for wire in &wires {
            changed |= self.item_keys.remove(wire);
        }
        if changed {
            self.item_keys.save_soon();
        }
        self.item_wake();
        Ok(json!({
            "deleted": outcome.count,
            "freed": outcome.freed,
            "revision": outcome.revision,
        }))
    }

    // ----- nearby-only transmit -----

    /// Whether `peer` is reached over the group-only path of `group`.
    pub(super) fn item_scoped(&self, peer: NodeId, group: Option<NodeId>) -> Option<NodeId> {
        group.filter(|_| self.contact(&peer).is_none())
    }

    /// Both this phone and `peer` are members of `group` right now.
    pub(super) fn item_in_group(&self, group: NodeId, peer: NodeId) -> bool {
        self.groups
            .group_members(group)
            .is_some_and(|members| members.contains(&peer) && members.contains(&self.identity.id()))
    }

    fn item_path_hops(&self, peer: NodeId) -> Option<usize> {
        let rt = self.discovery.as_ref()?;
        let path = rt.engine.lock().unwrap().path(peer)?;
        Some(usize::from(path.hops.0))
    }

    /// How many pieces may be asked of `sender` at once.
    fn item_window(&self, sender: NodeId) -> usize {
        if self.links.group_adapter(sender).is_some() || self.item_path_hops(sender) == Some(1) {
            NEIGHBOUR_PIECES
        } else {
            WINDOWED_PIECES
        }
    }

    /// Whether a nearby route to `peer` exists within the hop cap, for the
    /// screens. The internet endpoint and mailboxes never count.
    pub(super) fn item_nearby(&self, peer: NodeId, group: Option<NodeId>) -> bool {
        if let Some(group) = self.item_scoped(peer, group) {
            return self.has_scoped_route(group, peer);
        }
        self.links.group_adapter(peer).is_some()
            || self
                .item_path_hops(peer)
                .is_some_and(|hops| hops <= MAX_ITEM_HOPS)
            || self.router.lock().unwrap().next_hop(&peer).is_some()
    }

    /// Whether a link toward `peer` is up right now. Transfers run and ratchet
    /// messages are sealed only while this holds.
    pub(super) fn item_live(&self, peer: NodeId, group: Option<NodeId>) -> bool {
        if let Some(group) = self.item_scoped(peer, group) {
            return self.has_scoped_route(group, peer) && self.scoped_proven(group, peer);
        }
        if self.links.group_adapter(peer).is_some()
            || self
                .item_path_hops(peer)
                .is_some_and(|hops| hops <= MAX_ITEM_HOPS)
        {
            return true;
        }
        let hop = self.router.lock().unwrap().next_hop(&peer);
        match hop {
            Some(hop) => {
                self.links.live_tcp(hop.via, hop.expected_peer).is_some()
                    || self.links.live_hop(hop.via).is_some()
            }
            None => false,
        }
    }

    /// A row waits for `peer` and no link is up: dial the configured route, or
    /// ask discovery for a path, at most every `SEEK_EVERY`.
    async fn item_seek(&self, peer: NodeId, group: Option<NodeId>) {
        if self.item_scoped(peer, group).is_some() {
            return; // The group network dials and proves these links itself.
        }
        let hop = self.router.lock().unwrap().next_hop(&peer);
        if let Some(hop) = hop {
            let due = {
                let mut rt = self.items_rt.lock().unwrap();
                let due = rt
                    .dialled
                    .get(&hop.via)
                    .is_none_or(|at| at.elapsed() >= SEEK_EVERY);
                if due {
                    rt.dialled.insert(hop.via, Instant::now());
                }
                due
            };
            if due {
                let links = Arc::clone(&self.links);
                let wake = Arc::clone(&self.items_wake);
                tokio::spawn(async move {
                    let dialled =
                        timeout(IO_TIMEOUT, links.ensure_hop(hop.via, hop.expected_peer)).await;
                    // A link nothing is sent on is closed again within seconds:
                    // use it now, not at the next tick.
                    if matches!(dialled, Ok(Ok(_))) {
                        wake.notify_one();
                    }
                });
            }
            return;
        }
        if self.discovery.is_some() {
            let due = {
                let mut rt = self.items_rt.lock().unwrap();
                let due = rt
                    .sought
                    .get(&peer)
                    .is_none_or(|at| at.elapsed() >= SEEK_EVERY);
                if due {
                    rt.sought.insert(peer, Instant::now());
                }
                due
            };
            if due {
                self.discover(Input::Want { destination: peer }).await;
            }
        }
    }

    async fn item_queue_on(handle: &OutboundHandle, bytes: Vec<u8>, bulk: bool) -> Result<()> {
        if bulk {
            handle.queue_bulk_frame(bytes).await
        } else {
            handle.queue_frame(bytes).await
        }
    }

    /// Send one item envelope (offer or want packet, or a piece) over a nearby
    /// route only, at most `MAX_ITEM_HOPS` hops: the group-only member's own
    /// link, a direct adapter link, a discovery path, or a configured route.
    /// Pieces take the bulk lane.
    pub(super) async fn item_transmit(
        &self,
        packet: &Envelope,
        dest: NodeId,
        group: Option<NodeId>,
        bulk: bool,
    ) -> Result<()> {
        ensure!(!self.is_blocked(&dest), "item peer is blocked");
        if let Some(group) = self.item_scoped(dest, group) {
            let (_, handle) = self.scoped_link(group, dest).await?;
            let mut packet = packet.clone();
            packet.remaining_hops = 0;
            return Self::item_queue_on(&handle, serde_json::to_vec(&packet)?, bulk).await;
        }
        if let Some((_, handle)) = self.links.group_adapter(dest) {
            let bytes = serde_json::to_vec(packet)?;
            return Self::item_queue_on(&handle, bytes, bulk).await;
        }
        if self
            .item_path_hops(dest)
            .is_some_and(|hops| hops <= MAX_ITEM_HOPS)
        {
            match self.open_discovered(packet).await? {
                Opened::Ready(prepared) => {
                    let Prepared {
                        link,
                        frame,
                        stream,
                        ..
                    } = *prepared;
                    let bytes = frame.to_bytes().context("discovery frame")?;
                    let PreparedStream::Protected(handle) = stream;
                    let written = Self::item_queue_on(&handle, bytes, bulk).await;
                    if written.as_ref().is_err_and(|error| !item_link_busy(error)) {
                        self.discover(Input::ForwardFailed { link, frame }).await;
                    }
                    return written;
                }
                Opened::NoRoute | Opened::ConnectFailed => {}
            }
        }
        let routed = self.router.lock().unwrap().next_hop(&dest).is_some();
        if routed {
            let mut routed = packet.clone();
            routed.remaining_hops = routed.remaining_hops.min(MAX_ITEM_HOPS as u8);
            let action = self.router.lock().unwrap().resume_local(&mut routed)?;
            if let Action::Forward(hop) = action {
                let handle = timeout(
                    IO_TIMEOUT,
                    self.links.ensure_hop(hop.via, hop.expected_peer),
                )
                .await
                .map_err(|_| anyhow::anyhow!("item route connect timed out"))??;
                let bytes = serde_json::to_vec(&routed)?;
                return Self::item_queue_on(&handle, bytes, bulk).await;
            }
        }
        bail!("no nearby route to the item peer")
    }

    /// Seal one ratchet item message (offer or want) to a pinned contact's
    /// session, or over the scoped session of a group-only member, and send
    /// it nearby. Nothing is queued anywhere: a failure here is retried by the
    /// transfer tick.
    pub(super) async fn item_secure_send(
        &self,
        peer: NodeId,
        group: Option<NodeId>,
        inner: Inner,
    ) -> Result<()> {
        self.item_secure_send_inner(peer, group, inner).await
    }

    async fn item_secure_send_inner(
        &self,
        peer: NodeId,
        group: Option<NodeId>,
        inner: Inner,
    ) -> Result<()> {
        ensure!(!self.is_blocked(&peer), "item peer is blocked");
        let plaintext = inner.to_bytes()?;
        let Some(sessions) = &self.sessions else {
            bail!("no session to the item peer");
        };
        if let Some(group) = self.item_scoped(peer, group) {
            let key = self.scoped_authorized(group, peer)?;
            // The link first: no ratchet step for a member that cannot be reached.
            let link = self.scoped_link(group, peer).await?;
            let packet = {
                let guard = sessions.lock_group(peer, group).await?;
                ensure!(!self.is_blocked(&peer), "item peer is blocked");
                let sealed = sessions.encrypt_locked(&guard, &plaintext)?;
                self.scoped_secure_packet(group, key, sealed)?
            };
            return self.scoped_write(&link, group, peer, &packet, None).await;
        }
        let pin = self
            .contact(&peer)
            .ok_or_else(|| anyhow::anyhow!("item peer is not a pinned contact"))?;
        let sealed = {
            let guard = sessions.lock(peer).await?;
            ensure!(!self.is_blocked(&peer), "item peer is blocked");
            // Start the session as initiator when none is active (the same
            // step every secure send takes; offers often go first).
            let now_ms = self.session_now_ms()?;
            self.ensure_session_locked(sessions, &guard, peer, pin, now_ms)?;
            sessions.encrypt_locked(&guard, &plaintext)?
        };
        self.note_active_send(peer, &sealed);
        let packet = self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))?;
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        self.item_transmit(&packet, peer, group, false).await
    }

    /// `item_send` (bridge operation, contract): validate everything before
    /// writing anything, save the sealed own copy and one row per recipient
    /// on the store thread, and answer only after that save finished.
    #[allow(clippy::too_many_arguments)] // the contract's fields, one for one, plus the optional caption
    pub(super) async fn item_send(
        &self,
        contact: Option<NodeId>,
        group: Option<NodeId>,
        kind_label: &str,
        thumbnail_b64: &str,
        data_b64: &str,
        width: Option<u32>,
        height: Option<u32>,
        duration_ms: Option<u32>,
        caption: Option<String>,
    ) -> Result<Value> {
        let chat = self.item_chat(contact, group)?;
        let kind = parse_kind(kind_label)?;
        let caption = match caption {
            None => None,
            Some(raw) => {
                ensure!(
                    raw.chars().count() <= pathweft_core::MAX_CAPTION_CHARS,
                    "item_bad_request: the caption is over {} characters",
                    pathweft_core::MAX_CAPTION_CHARS
                );
                pathweft_core::clean_caption(&raw)
            }
        };
        if !ITEM_KINDS.contains(&kind_name(kind)) {
            bail!("item_unknown_kind: this build does not send that kind");
        }
        if duration_ms.is_some() {
            bail!("item_bad_request: a photo carries no duration");
        }
        let thumbnail = BASE64_STANDARD
            .decode(thumbnail_b64)
            .map_err(|_| anyhow::anyhow!("item_bad_request: thumbnail is not base64"))?;
        let data = BASE64_STANDARD
            .decode(data_b64)
            .map_err(|_| anyhow::anyhow!("item_bad_request: data is not base64"))?;
        ensure!(
            !data.is_empty() && data.len() <= 200 * 1024,
            "item_too_large: the photo itself is over 200 KiB"
        );
        ensure!(
            !thumbnail.is_empty() && thumbnail.len() <= 6 * 1024,
            "item_too_large: the thumbnail is over 6 KiB"
        );
        let (width, height) = match (width, height) {
            (Some(width), Some(height)) => (width, height),
            _ => bail!("item_bad_request: a photo needs width and height"),
        };
        ensure!(
            (1..=2048).contains(&width)
                && (1..=2048).contains(&height)
                && u64::from(width) * u64::from(height) <= 4_194_304,
            "item_bad_file: photo dimensions are out of range"
        );
        ensure!(
            jpeg_markers_ok(&thumbnail) && jpeg_markers_ok(&data),
            "item_bad_file: only a plain re-encoded JPEG is accepted"
        );
        let (recipients, group_id) = match chat {
            ChatRef::Contact(peer) => {
                self.item_contact_pin(peer)?;
                (vec![peer], None)
            }
            ChatRef::Group(group) => (self.item_group_members(group)?, Some(group)),
        };
        let now = item_now_ms();
        let expiry = now
            + if group_id.is_some() {
                30 * DAY_MS
            } else {
                7 * DAY_MS
            };
        let logical_id = fresh_id();
        let mut item = Vec::with_capacity(thumbnail.len() + data.len());
        item.extend_from_slice(&thumbnail);
        item.extend_from_slice(&data);
        let mut outgoing_recipients = Vec::new();
        let mut wires = Vec::new();
        for recipient in &recipients {
            let wire = fresh_id();
            wires.push(wire);
            let key = fresh_key();
            self.item_keys.put(wire, key);
            outgoing_recipients.push(crate::items::OutgoingRecipient {
                recipient: *recipient,
                wire_item_id: wire,
                key,
            });
        }
        let add = crate::items::AddOutgoing {
            logical_id,
            kind,
            meta: StoredMeta::Photo {
                thumbnail_len: thumbnail.len() as u32,
                width,
                height,
                caption,
            },
            group_id,
            recipients: outgoing_recipients,
            item,
            created_ms: now,
            expiry_ms: expiry,
            ahead: false,
        };
        self.item_keys.save().await?;
        let revision = match self.items_call(move |store| store.add_outgoing(add)).await {
            Ok(revision) => revision,
            Err(error) => {
                for wire in &wires {
                    self.item_keys.remove(wire);
                }
                self.item_keys.save_soon();
                return Err(error);
            }
        };
        self.item_wake();
        Ok(json!({"id": logical_id, "revision": revision}))
    }
}

pub(super) use crate::items::jpeg_markers_ok;

impl Node {
    /// Send one item (bridge `item_send`, docs/items-node-contract.md). The
    /// reply means "saved and shown", never "sent".
    #[allow(clippy::too_many_arguments)]
    pub async fn item_send(
        &self,
        contact: Option<NodeId>,
        group: Option<NodeId>,
        kind: &str,
        thumbnail: &str,
        data: &str,
        width: Option<u32>,
        height: Option<u32>,
        duration_ms: Option<u32>,
        caption: Option<String>,
    ) -> Response {
        match self
            .state
            .item_send(
                contact,
                group,
                kind,
                thumbnail,
                data,
                width,
                height,
                duration_ms,
                caption,
            )
            .await
        {
            Ok(value) => Response::success(value),
            Err(error) => Response::failure(error),
        }
    }
}

/// One offer as it arrived over a session, carried out of the secure receive
/// after the ratchet step committed (the store is touched only afterwards).
pub(super) struct ItemOfferMsg {
    pub(super) item_id: Uuid,
    pub(super) kind: ItemKind,
    pub(super) group_id: Option<NodeId>,
    pub(super) total_len: u32,
    pub(super) piece_size: u32,
    pub(super) piece_count: u16,
    pub(super) hash: [u8; 32],
    pub(super) expiry_ms: u64,
    pub(super) sent_at_ms: u64,
    pub(super) key: [u8; 32],
    pub(super) photo: Option<pathweft_core::PhotoMeta>,
    pub(super) voice: Option<pathweft_core::VoiceMeta>,
    pub(super) page: Option<pathweft_core::PageMeta>,
    pub(super) duration_ms: Option<u32>,
    #[allow(dead_code)] // read by the voice step
    pub(super) codec: Option<pathweft_core::ItemCodec>,
    /// Stored-copy place when this offer came over the internet path.
    #[allow(dead_code)] // read by the store receiving step
    pub(super) store: Option<pathweft_core::StorePlace>,
}

/// One want as it arrived over a session.
pub(super) struct ItemWantMsg {
    pub(super) item_id: Uuid,
    pub(super) status: ItemWantStatus,
    pub(super) ranges: Vec<PieceRange>,
    pub(super) reason: Option<ItemRefuseReason>,
}

fn row_signature(row: &Row, store: Option<&str>) -> String {
    match row {
        Row::Outgoing(row) => {
            let (state, reason) = outgoing_state(row);
            format!(
                "o:{}:{:?}:{}:{}",
                state,
                reason,
                progress_of(row.pieces_sent, u32::from(row.piece_count)) / 5,
                store.unwrap_or("")
            )
        }
        Row::Incoming(row) => {
            let (state, reason) = incoming_state(row);
            format!(
                "i:{}:{:?}:{}:{}:{}",
                state,
                reason,
                thumbnail_ready(row),
                progress_of(received_count(&row.received), u32::from(row.piece_count)) / 5,
                store.unwrap_or("")
            )
        }
    }
}

fn signature_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

impl State {
    /// One transfer pass: expiry sweep on its cadence, the wants that arrived,
    /// change events, then incoming wants and completions, the answers still
    /// owed, and outgoing offers and pieces. Returns when to look again. Every
    /// store call here is async or on a blocking thread, and no runtime lock is
    /// held across either.
    /// One pass, and how long to sleep after it: `None` until something wakes
    /// it (no photo rows and nothing to answer).
    pub(super) async fn items_tick(self: &Arc<Self>) -> Option<Duration> {
        let wait = self.items_tick_pass().await;
        #[cfg(test)]
        {
            let mut rt = self.items_rt.lock().unwrap();
            rt.ticks += 1;
            rt.asked_wait = wait;
        }
        wait
    }

    async fn items_tick_pass(self: &Arc<Self>) -> Option<Duration> {
        let raw_now = item_now_ms();
        let sweep = {
            let mut rt = self.items_rt.lock().unwrap();
            rt.rr_tick = rt.rr_tick.wrapping_add(1);
            let due = rt.last_sweep.is_none_or(|at| at.elapsed() >= SWEEP_EVERY);
            if due {
                rt.last_sweep = Some(Instant::now());
            }
            due
        };
        if sweep {
            let pages = Arc::clone(&self.pages);
            let _ = self
                .items_call(move |store| store.sweep_with_pages(raw_now, pages))
                .await;
        }
        self.items_resync().await;
        self.items_apply_wants().await;
        let snapshot = match self.items_snapshot().await {
            Ok(snapshot) => snapshot,
            Err(_) => return Some(TICK_IDLE),
        };
        self.items_note_changes(&snapshot);
        self.items_incoming_pass(&snapshot).await;
        self.items_answer_pass().await;
        self.items_outgoing_pass(&snapshot).await;
        self.items_store_in_pass(&snapshot).await;
        self.items_store_out_pass(&snapshot).await;
        self.items_next_wait(&snapshot)
    }

    /// Only a link that is up is worth a short sleep. Waiting for a peer who is
    /// away takes a wake (their frame, a dial that succeeds, a new path or
    /// route); the minute that remains is for expiry.
    fn items_next_wait(&self, snapshot: &StoreSnapshot) -> Option<Duration> {
        let answers: Vec<(NodeId, Option<NodeId>)> = self
            .items_rt
            .lock()
            .unwrap()
            .answers
            .values()
            .map(|answer| (answer.peer, answer.group))
            .collect();
        let answering = answers
            .iter()
            .any(|(peer, group)| self.item_live(*peer, *group));
        let has_other_rows = snapshot.rows.iter().any(|row| {
            !matches!(
                row,
                Row::Incoming(row)
                    if row.state.is_incomplete()
                        && row.store.is_some()
                        && !self.item_live(row.sender, row.group_id)
            )
        });
        let base = {
            let mut rt = self.items_rt.lock().unwrap();
            let rt = &mut *rt;
            rt.waiting = !answers.is_empty();
            let (mut open, mut live, mut serving) = (false, false, false);
            let mut retry = None;
            let mut away = HashSet::new();
            for row in &snapshot.rows {
                let (peer, wire) = match row {
                    Row::Outgoing(row) if row.state.is_waiting() && !row.dropped => {
                        (row.recipient, Some(row.wire_item_id))
                    }
                    // A store-only incoming row with no nearby route waits for the
                    // store receiver wake, not a periodic tick.
                    Row::Incoming(row)
                        if row.state.is_incomplete()
                            && (row.store.is_none()
                                || self.item_live(row.sender, row.group_id)) =>
                    {
                        (row.sender, None)
                    }
                    _ => continue,
                };
                open = true;
                if !rt.link_marks.contains_key(&peer) {
                    away.insert(peer);
                    let gone = rt
                        .away
                        .entry(peer)
                        .or_insert_with(|| {
                            // Just lost: a dial from before the loss holds nothing back.
                            rt.sought.remove(&peer);
                            rt.dialled.clear();
                            Instant::now()
                        })
                        .elapsed();
                    if let Some(mark) = AWAY_RETRIES.iter().find(|mark| **mark > gone) {
                        let left = *mark - gone;
                        retry = Some(retry.map_or(left, |sooner: Duration| sooner.min(left)));
                    }
                } else {
                    live = true;
                    serving |= wire.is_some_and(|wire| {
                        rt.serving
                            .get(&wire)
                            .is_some_and(|serving| !serving.queue.is_empty())
                    });
                }
            }
            rt.waiting |= open;
            rt.away.retain(|peer, _| away.contains(peer));
            if answering
                || serving
                || !rt.pending_chats.is_empty()
                || !rt.inbox.is_empty()
                || !rt.incoming_wants.is_empty()
            {
                Some(TICK_BUSY)
            } else if live || (open && !rt.back.is_empty()) {
                Some(TICK_WAITING)
            } else if rt.waiting || has_other_rows {
                Some(retry.unwrap_or(TICK_IDLE))
            } else {
                None
            }
        };
        let wait = match (base, self.items_store_in_wait(snapshot)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        match (wait, self.items_store_out_wait(snapshot)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Change diffing for `items_changed` (at most one per gate window), and
    /// pruning of the key vault and the runtime.
    fn items_note_changes(&self, snapshot: &StoreSnapshot) {
        let mut live_wires: HashSet<Uuid> = HashSet::new();
        let mut live_incoming: HashSet<Uuid> = HashSet::new();
        let mut emit = None;
        {
            let mut rt = self.items_rt.lock().unwrap();
            let mut seen_keys: HashSet<String> = HashSet::new();
            for row in &snapshot.rows {
                match row {
                    Row::Outgoing(row) => {
                        if row.state.is_waiting() {
                            live_wires.insert(row.wire_item_id);
                        }
                    }
                    Row::Incoming(row) => {
                        if row.state.is_incomplete() {
                            live_incoming.insert(row.item_id);
                        }
                    }
                }
                if crate::items::row_is_visit(row) {
                    continue;
                }
                let (key, chat) = match row {
                    Row::Outgoing(row) => (
                        format!("o{}:{}", row.logical_id, row.recipient),
                        match row.group_id {
                            Some(group) => ChatRef::Group(group),
                            None => ChatRef::Contact(row.recipient),
                        },
                    ),
                    Row::Incoming(row) => (
                        format!("i{}", row.item_id),
                        match row.group_id {
                            Some(group) => ChatRef::Group(group),
                            None => ChatRef::Contact(row.sender),
                        },
                    ),
                };
                seen_keys.insert(key.clone());
                let store = match row {
                    Row::Outgoing(row) => self.outgoing_store_state(row),
                    Row::Incoming(row) => items_store_in::incoming_store_state(row),
                };
                let sig = signature_hash(&row_signature(row, store));
                if rt.signatures.get(&key).is_none_or(|(old, _)| *old != sig) {
                    rt.signatures.insert(key, (sig, chat));
                    rt.note_changed(chat);
                }
            }
            let vanished: Vec<String> = rt
                .signatures
                .keys()
                .filter(|key| !seen_keys.contains(*key))
                .cloned()
                .collect();
            for key in vanished {
                if let Some((_, chat)) = rt.signatures.remove(&key) {
                    rt.note_changed(chat);
                }
            }
            rt.prune(&live_wires, &live_incoming);
            if rt.last_emit.is_none_or(|at| at.elapsed() >= EMIT_MIN_GAP)
                && let Some(chat) = rt.pending_chats.pop_front()
            {
                rt.pending_set.remove(&chat);
                rt.last_emit = Some(Instant::now());
                emit = Some(chat);
            }
        }
        if let Some(chat) = emit {
            let mut details = chat.json_fields();
            details["revision"] = json!(snapshot.revision);
            self.emit("items_changed", details);
        }
        if self.item_keys.retain_wires(&live_wires) {
            self.item_keys.save_soon();
        }
    }

    async fn items_incoming_pass(self: &Arc<Self>, snapshot: &StoreSnapshot) {
        // Pieces on their way from each sender, over all their items.
        let mut outstanding: HashMap<NodeId, usize> = HashMap::new();
        {
            let rt = self.items_rt.lock().unwrap();
            for row in &snapshot.rows {
                if let Row::Incoming(row) = row
                    && row.state.is_incomplete()
                    && let Some(want) = rt.incoming_wants.get(&row.item_id)
                {
                    *outstanding.entry(row.sender).or_default() +=
                        asked_not_received(&want.asked, &row.received);
                }
            }
        }
        for row in &snapshot.rows {
            let Row::Incoming(row) = row else { continue };
            if !row.state.is_incomplete() || self.is_blocked(&row.sender) {
                continue;
            }
            let (item_id, sender, group) = (row.item_id, row.sender, row.group_id);
            // A sender removed from the group (or this phone removed) gets no more wants.
            if let Some(group) = group
                && !self.item_in_group(group, sender)
            {
                self.item_fail_incoming(item_id, IncomingFailReason::GaveUp)
                    .await;
                continue;
            }
            if received_count(&row.received) >= u32::from(row.piece_count) {
                self.item_complete(row).await;
                continue;
            }
            if !self.item_live(sender, group) {
                // Ask for a link too: the sender may have none to wait on.
                self.item_seek(sender, group).await;
                if row.state != IncomingState::Paused {
                    let _ = self
                        .items_call(move |store| store.set_incoming_paused(item_id, true))
                        .await;
                }
                let first = {
                    let mut rt = self.items_rt.lock().unwrap();
                    rt.incoming_wants.remove(&item_id);
                    rt.flushed_without_route.insert(item_id)
                };
                if first {
                    // Route gone: sync part files and batched index saves now.
                    let _ = self.items_call(move |store| store.flush()).await;
                }
                self.item_seek(sender, group).await;
                continue;
            }
            self.items_rt
                .lock()
                .unwrap()
                .flushed_without_route
                .remove(&item_id);
            if row.state == IncomingState::Paused {
                let _ = self
                    .items_call(move |store| store.set_incoming_paused(item_id, false))
                    .await;
            }
            let (count, active, asked) = {
                let rt = self.items_rt.lock().unwrap();
                rt.incoming_wants
                    .get(&item_id)
                    .map_or((0, None, Vec::new()), |want| {
                        (want.count, want.active, want.asked.clone())
                    })
            };
            if !ranges_cover(&asked, &row.received)
                && active.is_some_and(|at| at.elapsed() < WANT_STALL)
            {
                continue;
            }
            let mine = asked_not_received(&asked, &row.received);
            let others = outstanding
                .get(&sender)
                .copied()
                .unwrap_or(0)
                .saturating_sub(mine);
            let ranges = clip_ranges(
                &pathweft_core::missing_item_ranges(row.piece_count, &row.received),
                self.item_window(sender).saturating_sub(others),
            );
            if ranges.is_empty() {
                continue;
            }
            if count >= MAX_WANTS {
                self.item_fail_incoming(item_id, IncomingFailReason::GaveUp)
                    .await;
                continue;
            }
            // Counted and timed whether or not it leaves, so a failing link
            // cannot use up ratchet steps.
            outstanding.insert(sender, others + asked_not_received(&ranges, &[]));
            {
                let mut rt = self.items_rt.lock().unwrap();
                let entry = rt.incoming_wants.entry(item_id).or_default();
                entry.count += 1;
                entry.active = Some(Instant::now());
                entry.asked.clone_from(&ranges);
            }
            let want = Inner::ItemWant {
                item_id,
                status: ItemWantStatus::Missing,
                ranges,
                reason: None,
            };
            let _ = self.item_secure_send(sender, group, want).await;
        }
    }

    async fn item_fail_incoming(&self, item_id: Uuid, reason: IncomingFailReason) {
        let _ = self
            .items_call(move |store| store.mark_failed_incoming(item_id, reason, item_now_ms()))
            .await;
    }

    /// Every piece is in: completion first, `done` and the event only after it.
    async fn item_complete(self: &Arc<Self>, row: &IncomingRow) {
        if row.store.is_some() {
            self.item_store_in_complete(row).await;
            return;
        }
        if row.kind == ItemKind::Page {
            self.item_complete_page(row).await;
            return;
        }
        let item_id = row.item_id;
        match self
            .items
            .complete_incoming_async(item_id, item_now_ms())
            .await
        {
            Ok(_) => {
                self.items_rt.lock().unwrap().answer(
                    item_id,
                    row.sender,
                    row.group_id,
                    ItemWantStatus::Done,
                    None,
                );
                let mut details = match row.group_id {
                    Some(group) => ChatRef::Group(group),
                    None => ChatRef::Contact(row.sender),
                }
                .json_fields();
                details["id"] = json!(item_id);
                details["kind"] = json!(kind_name(row.kind));
                details["author"] = json!(row.sender);
                if let Some(caption) = row.meta.caption() {
                    details["caption"] = json!(caption);
                }
                self.emit("item_received", details);
                self.item_wake();
            }
            Err(ItemStoreError::HashMismatch) => {
                self.items_rt.lock().unwrap().answer(
                    item_id,
                    row.sender,
                    row.group_id,
                    ItemWantStatus::Refused,
                    Some(ItemRefuseReason::Bad),
                );
                self.item_wake();
            }
            Err(_) => {}
        }
    }

    /// Send the `done` and `refused` answers that are due.
    async fn items_answer_pass(&self) {
        let due: Vec<Uuid> = {
            let mut rt = self.items_rt.lock().unwrap();
            let now = Instant::now();
            rt.answers
                .retain(|_, answer| now.duration_since(answer.since) < ANSWER_WAIT_MAX);
            rt.answers
                .iter()
                .filter(|(_, answer)| answer.last.is_none_or(|at| at.elapsed() >= ANSWER_RETRY))
                .map(|(id, _)| *id)
                .collect()
        };
        for item_id in due {
            let Some((peer, group, status, reason, internet_ok)) = self
                .items_rt
                .lock()
                .unwrap()
                .answers
                .get(&item_id)
                .map(|a| (a.peer, a.group, a.status, a.reason, a.internet_ok))
            else {
                continue;
            };
            if self.is_blocked(&peer) {
                self.items_rt.lock().unwrap().answers.remove(&item_id);
                continue;
            }
            if !self.item_live(peer, group)
                && !(internet_ok && self.item_store_in_ready_internet(peer, group))
            {
                self.item_seek(peer, group).await;
                continue;
            }
            #[cfg(test)]
            if status == ItemWantStatus::Done && self.items_rt.lock().unwrap().lose_done {
                self.items_rt.lock().unwrap().answers.remove(&item_id);
                continue;
            }
            let sent = self
                .item_store_in_send_answer(item_id, peer, group, status, reason, internet_ok)
                .await;
            let mut rt = self.items_rt.lock().unwrap();
            if let Some(answer) = rt.answers.get_mut(&item_id) {
                answer.tries += 1;
                answer.last = Some(Instant::now());
                // A lost answer is asked for again by the sender's next offer.
                if sent || answer.tries >= ANSWER_TRIES {
                    rt.answers.remove(&item_id);
                }
                if sent {
                    rt.answered.retain(|_, at| at.elapsed() < ANSWER_REPEAT);
                    rt.answered.insert(item_id, Instant::now());
                }
            }
        }
    }

    /// Apply the wants that arrived. Only the tick changes outgoing rows.
    async fn items_apply_wants(&self) {
        loop {
            let Some((source, scope, want, internet)) =
                self.items_rt.lock().unwrap().inbox.pop_front()
            else {
                return;
            };
            if self.is_blocked(&source) {
                continue;
            }
            let Ok(snapshot) = self.items_snapshot().await else {
                return;
            };
            let Some(row) = snapshot.rows.iter().find_map(|row| match row {
                Row::Outgoing(row) if row.wire_item_id == want.item_id => Some(row),
                _ => None,
            }) else {
                continue;
            };
            // Only the row's own recipient, still in its group, on a path of
            // that chat; an ended row is never changed again.
            if row.recipient != source
                || !row.state.is_waiting()
                || row.dropped
                || scope.is_some_and(|scope| row.group_id != Some(scope))
                || row
                    .group_id
                    .is_some_and(|group| !self.item_in_group(group, source))
            {
                continue;
            }
            let (logical, recipient, wire) = (row.logical_id, row.recipient, row.wire_item_id);
            // Answers from the internet accept only an uploaded stored copy and only a
            // final done or refused; a piece request over the internet is ignored. A
            // `gone` is taken only for a copy that was actually offered (attempts > 0),
            // so a late answer for an older copy cannot use up a fresh one.
            if internet {
                let Some(store) = row.store else {
                    continue;
                };
                if !store.uploaded || store.stopped {
                    continue;
                }
                if !matches!(want.status, ItemWantStatus::Done | ItemWantStatus::Refused) {
                    continue;
                }
                if want.status == ItemWantStatus::Refused
                    && want.reason == Some(ItemRefuseReason::Gone)
                    && store.attempts == 0
                {
                    continue;
                }
            }
            match want.status {
                ItemWantStatus::Done => {
                    self.item_end_outgoing(logical, recipient, wire, OutgoingState::Sent)
                        .await;
                }
                ItemWantStatus::Refused => {
                    if internet && want.reason == Some(ItemRefuseReason::Gone) {
                        self.item_store_gone(logical, recipient, wire, row.store)
                            .await;
                    } else {
                        let reason = match want.reason {
                            Some(ItemRefuseReason::Full) => OutgoingFailReason::NoRoom,
                            _ => OutgoingFailReason::Refused,
                        };
                        let state = OutgoingState::Failed(reason);
                        self.item_end_outgoing(logical, recipient, wire, state)
                            .await;
                    }
                }
                ItemWantStatus::Missing => {
                    if want.ranges.is_empty()
                        || validate_item_ranges(&want.ranges, row.piece_count).is_err()
                    {
                        continue;
                    }
                    let mut rt = self.items_rt.lock().unwrap();
                    let serving = rt.serving.entry(wire).or_default();
                    serving.last_want = Some(Instant::now());
                    serving.offers = 0;
                    for range in want.ranges {
                        for index in range.start..range.end {
                            if serving.queued.insert(index) {
                                serving.queue.push_back(index);
                            }
                        }
                    }
                }
            }
        }
    }

    async fn item_end_outgoing(
        &self,
        logical: Uuid,
        recipient: NodeId,
        wire: Uuid,
        state: OutgoingState,
    ) {
        let done = self
            .items_call(move |store| store.mark_outgoing(logical, recipient, state, None))
            .await;
        if done.is_ok() {
            self.items_rt.lock().unwrap().serving.remove(&wire);
            if self.item_keys.remove(&wire) {
                self.item_keys.save_soon();
            }
            self.item_wake();
        }
    }

    async fn items_outgoing_pass(&self, snapshot: &StoreSnapshot) {
        let mut by_recipient: BTreeMap<NodeId, Vec<&OutgoingRow>> = BTreeMap::new();
        for row in &snapshot.rows {
            if let Row::Outgoing(row) = row
                && row.state.is_waiting()
                && !row.dropped
            {
                by_recipient.entry(row.recipient).or_default().push(row);
            }
        }
        if by_recipient.is_empty() {
            return;
        }
        let mut recipients: Vec<NodeId> = by_recipient.keys().copied().collect();
        // Recipients round-robin: who goes first moves on every pass.
        let first = self.items_rt.lock().unwrap().rr_tick % recipients.len();
        recipients.rotate_left(first);
        for recipient in recipients {
            if self.is_blocked(&recipient) {
                continue;
            }
            let mut rows = Vec::new();
            for row in by_recipient.remove(&recipient).unwrap_or_default() {
                // A member removed mid-transfer gets nothing more (design 4.4).
                if row
                    .group_id
                    .is_some_and(|group| !self.item_in_group(group, recipient))
                {
                    self.item_end_outgoing(
                        row.logical_id,
                        recipient,
                        row.wire_item_id,
                        OutgoingState::Failed(OutgoingFailReason::Refused),
                    )
                    .await;
                } else {
                    rows.push(row);
                }
            }
            // One item at a time per recipient: the one they are asking for,
            // else the oldest.
            rows.sort_by_key(|row| (row.created_ms, row.wire_item_id));
            let asked = {
                let rt = self.items_rt.lock().unwrap();
                rows.iter()
                    .find(|row| {
                        rt.serving
                            .get(&row.wire_item_id)
                            .is_some_and(|serving| !serving.queue.is_empty())
                    })
                    .copied()
            };
            let Some(row) = asked.or_else(|| rows.first().copied()) else {
                continue;
            };
            self.items_serve_row(row).await;
        }
    }

    async fn items_serve_row(&self, row: &OutgoingRow) {
        let (logical, recipient, wire, group) = (
            row.logical_id,
            row.recipient,
            row.wire_item_id,
            row.group_id,
        );
        if !self.item_live(recipient, group) {
            if row.state == OutgoingState::Sending {
                let _ = self
                    .items_call(move |store| {
                        store.mark_outgoing(logical, recipient, OutgoingState::Waiting, None)
                    })
                    .await;
            }
            self.item_seek(recipient, group).await;
            return;
        }
        if row.state == OutgoingState::Waiting {
            let _ = self
                .items_call(move |store| {
                    store.mark_outgoing(logical, recipient, OutgoingState::Sending, None)
                })
                .await;
        }
        let Some(key) = self.item_keys.get(&wire) else {
            // The key vault was lost: only a retry, with a new key, can help.
            let state = OutgoingState::Failed(OutgoingFailReason::Refused);
            self.item_end_outgoing(logical, recipient, wire, state)
                .await;
            return;
        };
        // Offer until a want arrives, and again if the wants stop, so a lost
        // `done` or a receiver that restarted is found again.
        let quiet = Duration::from_millis(OFFER_RESEND_MS);
        let offer_due = {
            let mut rt = self.items_rt.lock().unwrap();
            let serving = rt.serving.entry(wire).or_default();
            if serving
                .last_offer
                .is_some_and(|at| at.elapsed() >= OFFER_ARRIVALS_WINDOW)
            {
                serving.offers = 0;
            }
            let due = serving.queue.is_empty()
                && serving.offers < MAX_OFFERS
                && serving.last_offer.is_none_or(|at| at.elapsed() >= quiet)
                && serving.last_want.is_none_or(|at| at.elapsed() >= quiet);
            if due {
                // Counted as tried whether or not it leaves.
                serving.offers += 1;
                serving.last_offer = Some(Instant::now());
            }
            due
        };
        if offer_due {
            let (photo, voice, duration_ms, codec, page) = match &row.meta {
                StoredMeta::Photo {
                    thumbnail_len,
                    width,
                    height,
                    caption,
                } => (
                    Some(pathweft_core::PhotoMeta {
                        thumbnail_len: *thumbnail_len,
                        width: *width,
                        height: *height,
                        caption: caption.clone(),
                    }),
                    None,
                    None,
                    None,
                    None,
                ),
                StoredMeta::Voice {
                    waveform_len,
                    duration_ms,
                } => (
                    None,
                    Some(pathweft_core::VoiceMeta {
                        waveform_len: *waveform_len,
                    }),
                    Some(*duration_ms),
                    Some(pathweft_core::ItemCodec::AacLcMp4),
                    None,
                ),
                StoredMeta::Page { .. } => (None, None, None, None, row.meta.page()),
            };
            let offer = Inner::ItemOffer {
                item_id: wire,
                item_kind: row.kind,
                group_id: group,
                total_len: row.total_len,
                piece_size: row.piece_size,
                piece_count: row.piece_count,
                hash: row.hash,
                expiry_ms: row.expiry_ms,
                sent_at_ms: row.created_ms,
                key,
                photo,
                voice,
                duration_ms,
                codec,
                store: None,
                page,
            };
            let _ = self.item_secure_send(recipient, group, offer).await;
        }
        for _ in 0..SERVE_PER_TICK {
            let (next, served) = {
                let rt = self.items_rt.lock().unwrap();
                rt.serving.get(&wire).map_or((None, 0), |serving| {
                    (serving.queue.front().copied(), serving.served)
                })
            };
            let Some(index) = next else { break };
            if served >= u32::from(row.piece_count) * MAX_SERVES_PER_PIECE {
                let state = OutgoingState::Failed(OutgoingFailReason::Refused);
                self.item_end_outgoing(logical, recipient, wire, state)
                    .await;
                return;
            }
            let Ok(sealed) = self
                .items_call(move |store| store.outgoing_piece(wire, index))
                .await
            else {
                break;
            };
            let pin = match self.item_scoped(recipient, group) {
                Some(group) => self.scoped_authorized(group, recipient).ok(),
                None => self.contact(&recipient),
            };
            let Some(pin) = pin else { break };
            let Ok(packet) = self.identity.seal(
                pin,
                Payload::ItemPiece {
                    item_id: wire,
                    index,
                    data: encode_item_piece(&sealed),
                },
            ) else {
                break;
            };
            // A write that timed out may still have gone out (the clock includes
            // the bulk pause and waits behind normal frames): count it sent and
            // let the receiver's next want decide, never resend blind.
            if let Err(error) = self.item_transmit(&packet, recipient, group, true).await
                && !item_write_maybe_sent(&error)
            {
                break;
            }
            let sent = {
                let mut rt = self.items_rt.lock().unwrap();
                let Some(serving) = rt.serving.get_mut(&wire) else {
                    break;
                };
                serving.queue.pop_front();
                serving.queued.remove(&index);
                serving.sent.insert(index);
                serving.served += 1;
                (serving.sent.len() as u32).max(row.pieces_sent)
            };
            let _ = self
                .items_call(move |store| {
                    store.mark_outgoing(logical, recipient, OutgoingState::Sending, Some(sent))
                })
                .await;
        }
        let more = self
            .items_rt
            .lock()
            .unwrap()
            .serving
            .get(&wire)
            .is_some_and(|serving| !serving.queue.is_empty());
        if more {
            self.item_wake();
        }
    }

    /// An offer arrived (its ratchet step already committed). `scope` is the
    /// group of the group-only session it came over. Block and sender-fit
    /// checks first; a repeated offer writes nothing; then the rate limit and
    /// the store. The tick answers.
    pub(super) async fn item_offer_received(
        &self,
        key: PublicKey,
        source: NodeId,
        scope: Option<NodeId>,
        offer: ItemOfferMsg,
    ) {
        let internet_origin = internet::internet_origin();
        if self.is_blocked(&source) {
            return;
        }
        if !self.item_store_in_offer_allowed(key, source, scope, &offer) {
            return;
        }
        let fits = match (scope, offer.group_id) {
            (Some(scope), group) => group == Some(scope) && self.item_in_group(scope, source),
            (None, Some(group)) => {
                self.contact(&source) == Some(key) && self.item_in_group(group, source)
            }
            (None, None) => self.contact(&source) == Some(key),
        };
        if !fits {
            return;
        }
        if offer.kind == ItemKind::Page
            && let Some(meta) = offer.page.as_ref()
            && meta.visit
        {
            // A visit offer is taken only for a fitting open ask, before any row, key or
            // fetch exists; anything else is dropped (docs/names-and-visits V step 4).
            if offer.group_id.is_some() || meta.gone {
                return;
            }
            if !self.page_visit_offer_fits(source, meta).await {
                return;
            }
        }
        // A kind this build does not handle (voice until its sender lands) is refused
        // quietly: no row, no key, no notice, only the refusal to the sender.
        if !ITEM_KINDS.contains(&kind_name(offer.kind)) {
            self.items_rt.lock().unwrap().answer(
                offer.item_id,
                source,
                offer.group_id,
                ItemWantStatus::Refused,
                Some(ItemRefuseReason::Bad),
            );
            self.item_wake();
            return;
        }
        if offer.kind == ItemKind::Page {
            let mut rt = self.items_rt.lock().unwrap();
            let arrivals = rt.offer_arrivals.entry(source).or_default();
            while arrivals
                .front()
                .is_some_and(|at| at.elapsed() >= OFFER_ARRIVALS_WINDOW)
            {
                arrivals.pop_front();
            }
            if arrivals.len() >= OFFER_ARRIVALS_MAX {
                return;
            }
            arrivals.push_back(Instant::now());
        }
        if offer.kind == ItemKind::Page {
            let Some(meta) = offer.page.as_ref() else {
                return;
            };
            let allow_internet = offer.store.is_some() || internet_origin;
            let chk = self.page_offer_check(meta, offer.total_len, source).await;
            match chk {
                Ok(super::pages::PageOfferCheck::Blocked) => return,
                Ok(super::pages::PageOfferCheck::Full) => {
                    if meta.visit {
                        self.page_visit_problem(source, &meta.label, "space_full")
                            .await;
                    }
                    self.items_rt.lock().unwrap().answer_routed(
                        offer.item_id,
                        source,
                        offer.group_id,
                        ItemWantStatus::Refused,
                        Some(ItemRefuseReason::Full),
                        allow_internet,
                    );
                    self.item_wake();
                    return;
                }
                Ok(super::pages::PageOfferCheck::Ok) => {}
                Err(_) => return,
            }
            if self
                .page_gone_offer(meta, source, offer.group_id, offer.item_id, allow_internet)
                .await
            {
                return;
            }
        }
        let Ok(snapshot) = self.items_snapshot().await else {
            return;
        };
        let held = snapshot.rows.iter().find_map(|row| match row {
            Row::Incoming(row) if row.item_id == offer.item_id => Some(row),
            _ => None,
        });
        // A stalled one is not "held": the store starts it again.
        if let Some(row) = held.filter(|row| {
            row.sender != source || row.state != IncomingState::Failed(IncomingFailReason::Stalled)
        }) {
            if row.sender != source || row.group_id != offer.group_id {
                return;
            }
            let allow_internet = offer.store.is_some() || internet_origin || row.store_places > 0;
            match row.state {
                IncomingState::Received => {
                    self.item_store_in_repeat_done(
                        offer.item_id,
                        source,
                        offer.group_id,
                        allow_internet,
                    )
                    .await;
                    return;
                }
                IncomingState::Receiving | IncomingState::Paused => {
                    if let Some(place) = offer.store {
                        self.item_store_in_update_place(row, place).await;
                    }
                    // The sender is asking: say again what is missing, now.
                    let mut rt = self.items_rt.lock().unwrap();
                    if let Some(want) = rt.incoming_wants.get_mut(&offer.item_id) {
                        want.ask_again();
                    }
                    drop(rt);
                    self.item_wake();
                    return;
                }
                IncomingState::Failed(IncomingFailReason::SpaceFull) => {
                    self.items_rt.lock().unwrap().answer_routed(
                        offer.item_id,
                        source,
                        offer.group_id,
                        ItemWantStatus::Refused,
                        Some(ItemRefuseReason::Full),
                        allow_internet,
                    );
                }
                IncomingState::Failed(_) => {
                    self.items_rt.lock().unwrap().answer_routed(
                        offer.item_id,
                        source,
                        offer.group_id,
                        ItemWantStatus::Refused,
                        Some(ItemRefuseReason::Bad),
                        allow_internet,
                    );
                }
            }
            self.item_wake();
            return;
        }
        // Deleted here: `done`, so that the sender stops, and nothing comes back.
        if snapshot.deleted.iter().any(|gone| {
            gone.sender == source
                && gone.item_id == offer.item_id
                && gone.group_id == offer.group_id
        }) {
            let allow_internet = offer.store.is_some() || internet_origin;
            self.item_store_in_repeat_done(offer.item_id, source, offer.group_id, allow_internet)
                .await;
            return;
        }
        if offer.kind != ItemKind::Page {
            let mut rt = self.items_rt.lock().unwrap();
            let arrivals = rt.offer_arrivals.entry(source).or_default();
            while arrivals
                .front()
                .is_some_and(|at| at.elapsed() >= OFFER_ARRIVALS_WINDOW)
            {
                arrivals.pop_front();
            }
            if arrivals.len() >= OFFER_ARRIVALS_MAX {
                return;
            }
            arrivals.push_back(Instant::now());
        }
        let now = item_now_ms();
        let store_allowed = self.item_store_in_store_allowed(source);
        let refused = if validate_item_offer_expiry(offer.expiry_ms, now, offer.group_id.is_some())
            .is_err()
        {
            Some(ItemRefuseReason::TooLarge)
        } else {
            let meta = match (offer.kind, offer.photo, offer.voice, offer.page) {
                (ItemKind::Photo, Some(photo), _, None) => StoredMeta::Photo {
                    thumbnail_len: photo.thumbnail_len,
                    width: photo.width,
                    height: photo.height,
                    // A bad or overlong caption is cleaned and capped here, never refuses the photo.
                    caption: photo
                        .caption
                        .as_deref()
                        .and_then(pathweft_core::clean_caption),
                },
                (ItemKind::Voice, None, Some(voice), None) => StoredMeta::Voice {
                    waveform_len: voice.waveform_len,
                    duration_ms: offer.duration_ms.unwrap_or(0),
                },
                (ItemKind::Page, None, None, Some(page)) => StoredMeta::Page {
                    header_len: page.header_len,
                    page_key: page.page_key,
                    label: page.label,
                    version: page.version,
                    gone: page.gone,
                    visit: page.visit,
                },
                _ => return,
            };
            let accepted = self
                .items
                .accept_incoming_async(crate::items::AcceptIncoming {
                    item_id: offer.item_id,
                    sender: source,
                    group_id: offer.group_id,
                    kind: offer.kind,
                    meta,
                    total_len: offer.total_len,
                    piece_size: offer.piece_size,
                    piece_count: offer.piece_count,
                    hash: offer.hash,
                    expiry_ms: offer.expiry_ms,
                    key: offer.key,
                    created_ms: now,
                    sent_at_ms: offer.sent_at_ms,
                    store: offer.store.filter(|_| store_allowed),
                })
                .await;
            match accepted {
                Ok(crate::items::AcceptOutcome::RefusedFull { .. }) => Some(ItemRefuseReason::Full),
                _ => None,
            }
        };
        if let Some(reason) = refused {
            let allow_internet = offer.store.is_some() || internet_origin;
            self.items_rt.lock().unwrap().answer_routed(
                offer.item_id,
                source,
                offer.group_id,
                ItemWantStatus::Refused,
                Some(reason),
                allow_internet,
            );
        }
        self.item_wake();
    }

    /// A want arrived (its ratchet step already committed): hand it to the
    /// tick, which checks it against the row and applies it. Nearby wants use the
    /// piece path; internet wants follow the stored-copy answer rules.
    pub(super) fn item_want_received(
        &self,
        source: NodeId,
        scope: Option<NodeId>,
        want: ItemWantMsg,
    ) {
        self.item_want_received_as(source, scope, want, false);
    }

    pub(super) fn item_want_received_internet(
        &self,
        source: NodeId,
        scope: Option<NodeId>,
        want: ItemWantMsg,
    ) {
        self.item_want_received_as(source, scope, want, true);
    }

    fn item_want_received_as(
        &self,
        source: NodeId,
        scope: Option<NodeId>,
        want: ItemWantMsg,
        internet: bool,
    ) {
        if self.is_blocked(&source) {
            return;
        }
        {
            let mut rt = self.items_rt.lock().unwrap();
            if rt.inbox.len() >= WANT_INBOX_MAX
                || rt.inbox.iter().filter(|(peer, ..)| *peer == source).count()
                    >= WANT_INBOX_PER_PEER
            {
                return;
            }
            rt.inbox.push_back((source, scope, want, internet));
        }
        self.item_wake();
    }

    /// The group of an incomplete incoming item from `source`, if there is one.
    pub(super) async fn item_incoming_group(
        &self,
        source: NodeId,
        item_id: Uuid,
    ) -> Option<Option<NodeId>> {
        let snapshot = self.items_snapshot().await.ok()?;
        snapshot.rows.iter().find_map(|row| match row {
            Row::Incoming(row)
                if row.item_id == item_id && row.sender == source && row.state.is_incomplete() =>
            {
                Some(row.group_id)
            }
            _ => None,
        })
    }

    /// One piece arrived (plain envelope, authenticated). It is written only
    /// when a live incoming row from this sender names it.
    pub(super) async fn item_piece_received(
        &self,
        source: NodeId,
        item_id: Uuid,
        index: u32,
        data: &str,
    ) {
        if self.is_blocked(&source) || internet::internet_origin() {
            return;
        }
        let Some(group) = self.item_incoming_group(source, item_id).await else {
            // A piece of a photo that is already whole: the sender missed `done`.
            self.item_repeat_done(source, item_id).await;
            return;
        };
        if group.is_some_and(|group| !self.item_in_group(group, source)) {
            return;
        }
        let Ok(sealed) = pathweft_core::decode_item_piece(data) else {
            return;
        };
        if self
            .items
            .write_piece_async(item_id, index, sealed)
            .await
            .is_ok()
        {
            if let Some(want) = self
                .items_rt
                .lock()
                .unwrap()
                .incoming_wants
                .get_mut(&item_id)
            {
                want.active = Some(Instant::now());
            }
            self.item_wake();
        }
    }

    async fn item_repeat_done(&self, source: NodeId, item_id: Uuid) {
        let Ok(snapshot) = self.items_snapshot().await else {
            return;
        };
        let group = snapshot.rows.iter().find_map(|row| match row {
            Row::Incoming(row)
                if row.item_id == item_id
                    && row.sender == source
                    && row.state == IncomingState::Received =>
            {
                Some(row.group_id)
            }
            _ => None,
        });
        let group = group.or_else(|| {
            snapshot
                .deleted
                .iter()
                .find(|gone| gone.sender == source && gone.item_id == item_id)
                .map(|gone| gone.group_id)
        });
        let Some(group) = group else {
            return;
        };
        if group.is_some_and(|group| !self.item_in_group(group, source)) {
            return;
        }
        self.items_rt
            .lock()
            .unwrap()
            .answer(item_id, source, group, ItemWantStatus::Done, None);
        self.item_wake();
    }

    /// An authenticated frame from `peer` arrived, on a link not seen from
    /// them before if `new_link`. After a new link or a silence, both ends'
    /// open transfers are put in step by the next tick.
    pub(super) fn item_peer_back(&self, peer: NodeId, new_link: bool) {
        let back = {
            let mut rt = self.items_rt.lock().unwrap();
            let silent = rt
                .heard
                .insert(peer, Instant::now())
                .is_none_or(|at| at.elapsed() >= HEARD_GAP);
            (new_link || silent) && rt.back.insert(peer)
        };
        if back {
            self.item_route_found();
        }
    }

    /// A link, path or route may have appeared: look, if anything waits for one.
    pub(super) fn item_route_found(&self) {
        if self.items_rt.lock().unwrap().waiting {
            self.item_wake();
        }
    }

    /// The link to `peer` as it is now: `None` when none is up.
    fn item_link_mark(&self, peer: NodeId, group: Option<NodeId>) -> Option<Option<LinkBinding>> {
        if !self.item_live(peer, group) {
            return None;
        }
        if let Some((_, handle)) = self.links.group_adapter(peer) {
            return Some(Some(*handle.context().binding()));
        }
        let hop = self.router.lock().unwrap().next_hop(&peer);
        Some(hop.and_then(|hop| {
            self.links
                .live_tcp(hop.via, hop.expected_peer)
                .or_else(|| self.links.live_hop(hop.via))
                .map(|handle| *handle.context().binding())
        }))
    }

    /// Where a contact is back (their frame on a new link or after a silence,
    /// or this node's own link to them up again, which includes this node's
    /// start): the sender offers at once and the receiver asks at once,
    /// instead of after the next resend. One offer and one window of pieces per
    /// contact, at most every `RESYNC_MIN`.
    async fn items_resync(&self) {
        let Ok(snapshot) = self.items_snapshot().await else {
            return;
        };
        let mut open: HashMap<NodeId, Option<NodeId>> = HashMap::new();
        for row in &snapshot.rows {
            match row {
                Row::Outgoing(row) if row.state.is_waiting() => {
                    open.insert(row.recipient, row.group_id);
                }
                Row::Incoming(row) if row.state.is_incomplete() => {
                    open.insert(row.sender, row.group_id);
                }
                _ => {}
            }
        }
        let marks: Vec<(NodeId, Option<Option<LinkBinding>>)> = open
            .iter()
            .map(|(peer, group)| (*peer, self.item_link_mark(*peer, *group)))
            .collect();
        let mut rt = self.items_rt.lock().unwrap();
        let rt = &mut *rt;
        rt.link_marks.retain(|peer, _| open.contains_key(peer));
        for (peer, mark) in marks {
            match mark {
                Some(mark) => {
                    if rt.link_marks.insert(peer, mark) != Some(mark) {
                        rt.back.insert(peer);
                    }
                }
                None => {
                    rt.link_marks.remove(&peer);
                }
            }
        }
        rt.resynced.retain(|_, at| at.elapsed() < RESYNC_MIN);
        let due: Vec<NodeId> = rt
            .back
            .iter()
            .filter(|peer| !rt.resynced.contains_key(peer))
            .copied()
            .collect();
        for peer in due {
            rt.back.remove(&peer);
            // Nothing open with them and nothing to answer: nothing to do.
            if !open.contains_key(&peer) && !rt.answers.values().any(|a| a.peer == peer) {
                continue;
            }
            rt.resynced.insert(peer, Instant::now());
            #[cfg(test)]
            {
                rt.resyncs += 1;
            }
            for answer in rt.answers.values_mut().filter(|a| a.peer == peer) {
                answer.last = None;
            }
            for row in &snapshot.rows {
                match row {
                    Row::Outgoing(row) if row.recipient == peer => {
                        if let Some(serving) = rt.serving.get_mut(&row.wire_item_id) {
                            serving.offers = 0;
                            serving.last_offer = None;
                            serving.last_want = None;
                        }
                    }
                    Row::Incoming(row) if row.sender == peer => {
                        if let Some(want) = rt.incoming_wants.get_mut(&row.item_id) {
                            want.ask_again();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// A contact was blocked (or forgotten): their items leave this phone at
    /// once (design section 4.7). Blocked rows go with `block_only`;
    /// forgotten contacts take everything.
    pub(super) async fn item_peer_removed(&self, peer: NodeId, block_only: bool) {
        self.item_store_in_cancel_peer(peer);
        let store = Arc::clone(&self.items);
        let _ = tokio::task::spawn_blocking(move || store.delete_for_peer(peer, block_only)).await;
        self.item_wake();
    }

    /// The personal chat with `peer` was deleted: its items go too. Group items
    /// stay with their group. It waits for the storage thread on a thread of its
    /// own, because the store's blocking calls panic on an async one, and a
    /// deletion left over from before a stop is finished while the node starts.
    pub(super) fn item_chat_removed(&self, peer: NodeId) -> Result<()> {
        self.item_store_in_cancel_peer(peer);
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let snapshot = self.items.snapshot().map_err(item_store_error)?;
                    for row in &snapshot.rows {
                        let id = match row {
                            Row::Outgoing(row)
                                if row.group_id.is_none() && row.recipient == peer =>
                            {
                                row.logical_id
                            }
                            Row::Incoming(row) if row.group_id.is_none() && row.sender == peer => {
                                row.item_id
                            }
                            _ => continue,
                        };
                        match self.items.delete_item(id) {
                            Ok(_) | Err(ItemStoreError::NotFound) => {}
                            Err(error) => return Err(item_store_error(error)),
                        }
                    }
                    anyhow::Ok(())
                })
                .join()
                .map_err(|_| anyhow::anyhow!("photos of the chat were not deleted"))?
        })?;
        self.item_wake();
        Ok(())
    }

    /// A group was forgotten here: its items leave with it.
    pub(super) async fn item_group_removed(&self, group: NodeId) {
        self.item_store_in_cancel_group(group);
        let store = Arc::clone(&self.items);
        let _ = tokio::task::spawn_blocking(move || store.delete_for_group(group)).await;
        self.item_wake();
    }

    /// At start, drop item rows and files of groups this phone no longer holds (a crash
    /// between a group forget and its item deletion leaves them behind). Only called once
    /// the group store opened; `Groups::new` stops the start if it cannot be read.
    pub(super) async fn reconcile_item_groups(&self) {
        let held: HashSet<NodeId> = self.groups.held_groups().into_iter().collect();
        let Ok(snapshot) = self.items.snapshot_async().await else {
            return;
        };
        let mut gone: HashSet<NodeId> = HashSet::new();
        for row in &snapshot.rows {
            let group = match row {
                Row::Outgoing(row) => row.group_id,
                Row::Incoming(row) => row.group_id,
            };
            if let Some(group) = group
                && !held.contains(&group)
            {
                gone.insert(group);
            }
        }
        for group in gone {
            let store = Arc::clone(&self.items);
            let _ = tokio::task::spawn_blocking(move || store.delete_for_group(group)).await;
        }
    }

    /// At start, finish cleanups a stop between the saved decision and its work left behind:
    /// blocked page keys, blocked contacts, page item rows older than the stored version, broken
    /// visit rows, and the visit state of people who are no contacts. Chat copies and fine
    /// contacts' pages stay. Somebody missing from the contact list is NOT treated as a deleted
    /// contact: group members need not be contacts, and a phone can start with an empty list.
    /// Their photos and chat items stay; the app repeats an unfinished deletion by itself.
    pub(super) async fn reconcile_pages_and_items(&self) {
        let owner = self.identity.id();
        let now = self.page_now_ms();
        let contacts: HashSet<NodeId> = self.contact_ids().into_iter().collect();
        let blocked: HashSet<NodeId> = self.blocks.lock().unwrap().list().into_iter().collect();
        let mut peers: HashSet<NodeId> = blocked.clone();
        if let Ok(snapshot) = self.items.snapshot_async().await {
            for row in &snapshot.rows {
                match row {
                    Row::Outgoing(row) => {
                        peers.insert(row.recipient);
                    }
                    Row::Incoming(row) => {
                        peers.insert(row.sender);
                    }
                }
            }
        }
        let page_contacts = self
            .pages_call(|store| Ok(store.known_contacts()))
            .await
            .unwrap_or_default();
        peers.extend(page_contacts);
        let mut blocked_contacts: Vec<NodeId> = peers
            .iter()
            .filter(|peer| blocked.contains(peer))
            .copied()
            .collect();
        blocked_contacts.sort_unstable();
        let mut strangers: Vec<NodeId> = peers
            .iter()
            .filter(|peer| **peer != owner && !blocked.contains(peer) && !contacts.contains(peer))
            .copied()
            .collect();
        strangers.sort_unstable();
        for peer in blocked_contacts {
            self.item_peer_removed(peer, true).await;
            self.visit_forget_contact(peer);
            let _ = self
                .pages_call(move |store| store.forget_contact(peer))
                .await;
        }
        for peer in strangers {
            self.visit_forget_contact(peer);
            let _ = self
                .pages_call(move |store| store.forget_contact(peer))
                .await;
        }
        for key in self.pages.blocks() {
            let _ = self.pages_call(move |store| store.block(key)).await;
            let _ = self
                .items_call(move |store| store.purge_page_items(key, None, None, now))
                .await;
        }
        let versions = self
            .pages_call(|store| Ok(store.page_versions()))
            .await
            .unwrap_or_default();
        for (key, label, version) in versions {
            let _ = self
                .items_call(move |store| {
                    store.purge_page_items(key, Some(label), Some(version), now)
                })
                .await;
        }
        let Ok(snapshot) = self.items.snapshot_async().await else {
            return;
        };
        for row in snapshot.rows {
            match row {
                Row::Outgoing(row) if row.meta.is_visit() => {
                    let valid = !blocked.contains(&row.recipient)
                        && contacts.contains(&row.recipient)
                        && row.meta.page().is_some_and(|meta| {
                            self.pages
                                .own_live_published_version(&meta.page_key, &meta.label)
                                == Some(meta.version)
                        });
                    if !valid {
                        let logical = row.logical_id;
                        let _ = self
                            .items_call(move |store| store.delete_item(logical))
                            .await;
                    }
                }
                Row::Incoming(row) if row.meta.is_visit() => {
                    let fits = if let Some(meta) = row.meta.page() {
                        let (sender, key, label) = (row.sender, meta.page_key, meta.label);
                        self.pages_call(move |store| {
                            Ok(store.visit_offer_fits(sender, key, &label, now))
                        })
                        .await
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    if !fits {
                        let id = row.item_id;
                        let _ = self.items_call(move |store| store.delete_item(id)).await;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn a_disk_fault_is_not_called_a_bad_request() {
        let said = item_store_error(ItemStoreError::Io("/somewhere: no space".into())).to_string();
        assert!(said.starts_with("item_storage:"), "{said}");
        assert!(!said.contains("somewhere"), "{said}");
    }
}
