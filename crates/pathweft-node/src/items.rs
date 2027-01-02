//! Large-item store (docs/large-items-design.md sections 4.3, 4.5, 4.8 and 5; the items node
//! contract for states, space and revision): one row per outgoing recipient or incoming item,
//! part files holding piece ciphertext, sealed final files, and one index file saved atomically.
//!
//! All disk work runs on ONE dedicated blocking thread with a bounded queue. The thread owns the
//! in-memory rows; callers send a job and wait for its reply, so no lock is held across a save
//! and a piece is reported as held only after its part-file write, sync and index save finished.
//! This module is not connected to the send path, links or node startup yet (step P4 does that);
//! with nothing calling it, behaviour is exactly as before.

use anyhow::{Context, Result};
use pathweft_core::{
    Identity, ItemKind, NodeId, PageKey, PageLabel, PageMeta, PhotoMeta, PieceRange, VoiceMeta,
    expected_piece_len, item_hash, missing_item_ranges, open_item_piece, seal_item_piece,
    validate_item_offer,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{SyncSender, channel, sync_channel},
    },
    thread::JoinHandle,
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

pub(crate) const MAX_INCOMPLETE_PER_SENDER: usize = 2;
pub(crate) const MAX_INCOMPLETE_TOTAL: usize = 8;
pub(crate) const MAX_BYTES_PER_CHAT: u64 = 16 * 1024 * 1024;
pub(crate) const MAX_BYTES_TOTAL: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_WAITING_TO_SEND: usize = 20;
/// A visit item runs at most 24 hours (docs/names-and-visits-design.md V).
pub(crate) const VISIT_ITEM_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// Maximum visit items running in all (docs/names-and-visits V); the oldest without progress
/// goes when a ninth starts.
pub(crate) const MAX_VISIT_ITEMS_TOTAL: usize = 8;
pub(crate) const INDEX_VERSION: u32 = crate::storage::version::ITEMS_INDEX;
/// Plaintext limit of the sealed index file. This store's own limit (the general 128 KiB
/// limit for other state files is unchanged): the 64 MiB space limit allows about 320 full
/// photos, and group photos carry one row per recipient, so the index must hold [`MAX_ROWS`]
/// worst-case rows (see the `worst_case_row_fits_index_cap` test) plus the caption budget
/// below. Sealing adds 41 bytes.
pub(crate) const INDEX_LIMIT: usize =
    WORST_ROW_BYTES * MAX_ROWS + INDEX_OVERHEAD + CAPTION_TOTAL_MAX as usize;
const INDEX_FILE_LIMIT: usize = INDEX_LIMIT + 4096;
/// Hard row cap. At [`MAX_ROWS`] rows the store answers `space_full` for new items; the cap
/// times the worst-case row size stays under [`INDEX_LIMIT`].
pub(crate) const MAX_ROWS: usize = 8192;
/// Largest plaintext row (without a caption), measured by `worst_case_row_fits_index_cap`.
const WORST_ROW_BYTES: usize = 979;
/// Fixed room around the rows: separators, the index envelope, the at most
/// [`MAX_TOMBSTONES`] tombstones and [`MAX_PENDING_STORE_DELETES`] pending store deletes.
const INDEX_OVERHEAD: usize = 512 * 1024;
/// E-139 caption budgets, counted as the caption occupies the saved row JSON (`,"cap":"..."`,
/// escapes included). Captions have their own fixed room so one contact cannot fill the index:
/// an over-budget caption is refused `space_full` like a full photo space.
pub(crate) const CAPTION_TOTAL_MAX: u64 = 2 * 1024 * 1024;
pub(crate) const CAPTION_CHAT_MAX: u64 = 256 * 1024;
/// Failed incoming rows kept per sender (they hold no data, but a row each): refusals past
/// this many keep no row at all, and older failed rows are dropped first.
pub(crate) const MAX_FAILED_PER_SENDER: usize = 4;
/// Deleted incoming items remembered, so that a repeated offer is answered `done`
/// and nothing comes back. One sender holds at most the first number; when the
/// whole list is full the sender who holds the most loses their oldest, so no
/// sender can push out the few of another.
pub(crate) const MAX_TOMBSTONES_PER_SENDER: usize = 128;
pub(crate) const MAX_TOMBSTONES: usize = 1024;
/// Pieces written to a part file before the index is saved again (design 4.3 step 5).
pub(crate) const PIECES_PER_INDEX_SAVE: u32 = 8;
pub(crate) const QUEUE_CAPACITY: usize = 64;
/// Failed incoming rows (no data) are removed after this long (items node contract).
pub(crate) const FAILED_INCOMING_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Received group photos are removed after this long (design 4.8).
pub(crate) const GROUP_RECEIVED_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemLimits {
    pub(crate) max_incomplete_per_sender: usize,
    pub(crate) max_incomplete_total: usize,
    pub(crate) max_bytes_per_chat: u64,
    pub(crate) max_bytes_total: u64,
    pub(crate) max_waiting_to_send: usize,
}

impl Default for ItemLimits {
    fn default() -> Self {
        Self {
            max_incomplete_per_sender: MAX_INCOMPLETE_PER_SENDER,
            max_incomplete_total: MAX_INCOMPLETE_TOTAL,
            max_bytes_per_chat: MAX_BYTES_PER_CHAT,
            max_bytes_total: MAX_BYTES_TOTAL,
            max_waiting_to_send: MAX_WAITING_TO_SEND,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutgoingFailReason {
    NoRoom,
    Expired,
    Refused,
}

impl OutgoingFailReason {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::NoRoom => "no_room",
            Self::Expired => "expired",
            Self::Refused => "refused",
        }
    }
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "no_room" => Self::NoRoom,
            "expired" => Self::Expired,
            "refused" => Self::Refused,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IncomingFailReason {
    Broken,
    GaveUp,
    /// No new piece for a day, or its place was taken; a new offer starts it again.
    Stalled,
    Expired,
    SpaceFull,
    /// A page header's version or publish time is more than a day ahead of this phone.
    PageFuture,
}

impl IncomingFailReason {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Broken => "broken",
            Self::GaveUp => "gave_up",
            Self::Stalled => "stalled",
            Self::Expired => "expired",
            Self::SpaceFull => "space_full",
            Self::PageFuture => "page_future",
        }
    }
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "broken" => Self::Broken,
            "gave_up" => Self::GaveUp,
            "stalled" => Self::Stalled,
            "expired" => Self::Expired,
            "space_full" => Self::SpaceFull,
            "page_future" => Self::PageFuture,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutgoingState {
    Waiting,
    Sending,
    Sent,
    Failed(OutgoingFailReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IncomingState {
    Receiving,
    Paused,
    Received,
    Failed(IncomingFailReason),
}

impl IncomingState {
    pub(crate) fn is_incomplete(self) -> bool {
        matches!(self, Self::Receiving | Self::Paused)
    }
    fn encode(self) -> String {
        match self {
            Self::Receiving => "receiving".into(),
            Self::Paused => "paused".into(),
            Self::Received => "received".into(),
            Self::Failed(reason) => format!("failed:{}", reason.name()),
        }
    }
    fn decode(text: &str) -> Option<Self> {
        Some(match text {
            "receiving" => Self::Receiving,
            "paused" => Self::Paused,
            "received" => Self::Received,
            _ => Self::Failed(IncomingFailReason::from_name(
                text.strip_prefix("failed:")?,
            )?),
        })
    }
}

impl OutgoingState {
    fn encode(self) -> String {
        match self {
            Self::Waiting => "waiting".into(),
            Self::Sending => "sending".into(),
            Self::Sent => "sent".into(),
            Self::Failed(reason) => format!("failed:{}", reason.name()),
        }
    }
    fn decode(text: &str) -> Option<Self> {
        Some(match text {
            "waiting" => Self::Waiting,
            "sending" => Self::Sending,
            "sent" => Self::Sent,
            _ => Self::Failed(OutgoingFailReason::from_name(
                text.strip_prefix("failed:")?,
            )?),
        })
    }
    pub(crate) fn is_waiting(self) -> bool {
        matches!(self, Self::Waiting | Self::Sending)
    }
    pub(crate) fn is_ended(self) -> bool {
        matches!(self, Self::Sent | Self::Failed(_))
    }
}

/// Per-kind metadata kept with a row: photo thumbnail/dimensions, or voice waveform/duration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StoredMeta {
    Photo {
        thumbnail_len: u32,
        width: u32,
        height: u32,
        /// Optional caption, already cleaned when stored (sealed with the index).
        caption: Option<String>,
    },
    Voice {
        waveform_len: u32,
        duration_ms: u32,
    },
    /// Page item: signed header in `thumbnail`, HTML in `data`; the offer's `PageMeta`
    /// must equal the verified header.
    Page {
        header_len: u32,
        page_key: PageKey,
        label: PageLabel,
        version: u64,
        gone: bool,
        /// A visit item: asked for from the author's list, hidden from chat lists and the
        /// waiting-send count, and never carried in a group (docs/names-and-visits V).
        visit: bool,
    },
}

impl StoredMeta {
    pub(crate) fn thumbnail_len(&self) -> u32 {
        match self {
            Self::Photo { thumbnail_len, .. } => *thumbnail_len,
            Self::Voice { waveform_len, .. } => *waveform_len,
            Self::Page { header_len, .. } => *header_len,
        }
    }
    pub(crate) fn kind(&self) -> ItemKind {
        match self {
            Self::Photo { .. } => ItemKind::Photo,
            Self::Voice { .. } => ItemKind::Voice,
            Self::Page { .. } => ItemKind::Page,
        }
    }
    pub(crate) fn caption(&self) -> Option<&str> {
        match self {
            Self::Photo { caption, .. } => caption.as_deref(),
            Self::Voice { .. } | Self::Page { .. } => None,
        }
    }
    fn photo(&self) -> Option<PhotoMeta> {
        match self {
            Self::Photo {
                thumbnail_len,
                width,
                height,
                caption,
            } => Some(PhotoMeta {
                thumbnail_len: *thumbnail_len,
                width: *width,
                height: *height,
                caption: caption.clone(),
            }),
            Self::Voice { .. } | Self::Page { .. } => None,
        }
    }
    fn voice(&self) -> Option<VoiceMeta> {
        match self {
            Self::Voice { waveform_len, .. } => Some(VoiceMeta {
                waveform_len: *waveform_len,
            }),
            Self::Photo { .. } | Self::Page { .. } => None,
        }
    }
    fn duration_ms(&self) -> Option<u32> {
        match self {
            Self::Voice { duration_ms, .. } => Some(*duration_ms),
            Self::Photo { .. } | Self::Page { .. } => None,
        }
    }
    fn codec(&self) -> Option<pathweft_core::ItemCodec> {
        match self {
            Self::Voice { .. } => Some(pathweft_core::ItemCodec::AacLcMp4),
            Self::Photo { .. } | Self::Page { .. } => None,
        }
    }
    pub(crate) fn page(&self) -> Option<PageMeta> {
        match self {
            Self::Page {
                header_len,
                page_key,
                label,
                version,
                gone,
                visit,
            } => Some(PageMeta {
                header_len: *header_len,
                page_key: *page_key,
                label: label.clone(),
                version: *version,
                gone: *gone,
                visit: *visit,
            }),
            Self::Photo { .. } | Self::Voice { .. } => None,
        }
    }
    /// Whether a page row is a hidden visit transfer.
    pub(crate) fn is_visit(&self) -> bool {
        matches!(self, Self::Page { visit: true, .. })
    }
}

/// Whether an outgoing row is a visit transfer still running (waiting or sending).
fn visit_running(row: &OutgoingRow) -> bool {
    row.meta.is_visit()
        && !row.dropped
        && matches!(row.state, OutgoingState::Waiting | OutgoingState::Sending)
}

/// Whether a row is a visit transfer (hidden from chat lists, events and the waiting-send
/// count, docs/names-and-visits V).
pub(crate) fn row_is_visit(row: &Row) -> bool {
    match row {
        Row::Outgoing(r) => r.meta.is_visit(),
        Row::Incoming(r) => r.meta.is_visit(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutgoingRow {
    /// The user-facing own item id (one logical item, one sealed file, many recipients).
    pub(crate) logical_id: Uuid,
    /// This recipient's wire item id; replaced (with a fresh key) on retry after ending.
    pub(crate) wire_item_id: Uuid,
    pub(crate) recipient: NodeId,
    pub(crate) group_id: Option<NodeId>,
    pub(crate) kind: ItemKind,
    pub(crate) meta: StoredMeta,
    pub(crate) total_len: u32,
    pub(crate) piece_size: u32,
    pub(crate) piece_count: u16,
    pub(crate) hash: [u8; 32],
    pub(crate) expiry_ms: u64,
    pub(crate) created_ms: u64,
    /// Sealed piece key `K`; deleted (set to `None`) when the row ends or expires.
    pub(crate) key_sealed: Option<Vec<u8>>,
    pub(crate) state: OutgoingState,
    pub(crate) pieces_sent: u32,
    progress_reported: u8,
    /// Stored-copy place for the internet path (E-134), if this row uses it.
    pub(crate) store: Option<StoreRef>,
    /// Page bytes were dropped (gone notice, delete, block or newer version): the row
    /// stays with its state but has no item file and counts at the small weight.
    pub(crate) dropped: bool,
    /// This visit page item was made for an ahead ask (loading ahead); its stored copy
    /// is uploaded only while this phone is on unmetered Wi-Fi.
    pub(crate) ahead: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncomingRow {
    pub(crate) item_id: Uuid,
    pub(crate) sender: NodeId,
    pub(crate) group_id: Option<NodeId>,
    pub(crate) kind: ItemKind,
    pub(crate) meta: StoredMeta,
    pub(crate) total_len: u32,
    pub(crate) piece_size: u32,
    pub(crate) piece_count: u16,
    pub(crate) hash: [u8; 32],
    pub(crate) expiry_ms: u64,
    pub(crate) created_ms: u64,
    /// The sender's time of sending from the offer (kept as sent; the app hides an implausible clock).
    pub(crate) sent_at_ms: u64,
    /// Sealed piece key `K`; deleted when the item finishes, fails or expires.
    pub(crate) key_sealed: Option<Vec<u8>>,
    /// Sorted, non-overlapping half-open received ranges (canonical form).
    pub(crate) received: Vec<PieceRange>,
    pub(crate) state: IncomingState,
    pub(crate) completed_ms: Option<u64>,
    pub(crate) failed_at_ms: Option<u64>,
    /// Trusted time of the last new piece (or of the offer); 0 once ended.
    pub(crate) piece_ms: u64,
    progress_reported: u8,
    /// Pieces in `received` not yet in a saved index (memory only, never persisted).
    uncommitted: u32,
    /// Stored-copy place for the internet path (E-134), if this row waits on one.
    pub(crate) store: Option<IncomingStoreRef>,
    /// How many stored places this item has had (max [`MAX_INCOMING_STORE_PLACES`]).
    pub(crate) store_places: u8,
    /// True when the item was completed from a stored copy (E-134).
    pub(crate) store_received: bool,
    /// Page bytes were dropped (see [`OutgoingRow::dropped`]).
    pub(crate) dropped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Outgoing(OutgoingRow),
    Incoming(IncomingRow),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ItemStoreError {
    SpaceFull,
    QueueFull,
    TooLarge,
    Invalid(&'static str),
    InvalidPiece,
    HashMismatch,
    NotFound,
    NotReady,
    NotRetryable,
    Io(String),
    Closed,
    /// The bounded job queue was full on a non-blocking (async) send.
    JobQueueFull,
    /// The offer's expiry is in the past or further away than the longest allowed
    /// lifetime (plus a day of clock-difference grace) for its context.
    ExpiryOutOfRange,
}

impl std::fmt::Display for ItemStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpaceFull => f.write_str("item space full"),
            Self::QueueFull => f.write_str("too many items waiting to send"),
            Self::TooLarge => f.write_str("item too large"),
            Self::Invalid(what) => write!(f, "invalid item: {what}"),
            Self::InvalidPiece => f.write_str("invalid item piece"),
            Self::HashMismatch => f.write_str("item hash mismatch"),
            Self::NotFound => f.write_str("item not found"),
            Self::NotReady => f.write_str("item not ready"),
            Self::NotRetryable => f.write_str("item not retryable"),
            Self::Io(msg) => write!(f, "item store io: {msg}"),
            Self::Closed => f.write_str("item store closed"),
            Self::JobQueueFull => f.write_str("item store queue full"),
            Self::ExpiryOutOfRange => f.write_str("item offer expiry out of range"),
        }
    }
}
impl std::error::Error for ItemStoreError {}

pub(crate) type ItemResult<T> = std::result::Result<T, ItemStoreError>;

fn ioerr(error: std::io::Error) -> ItemStoreError {
    ItemStoreError::Io(error.to_string())
}

#[derive(Clone)]
pub(crate) struct AcceptIncoming {
    pub(crate) item_id: Uuid,
    pub(crate) sender: NodeId,
    pub(crate) group_id: Option<NodeId>,
    pub(crate) kind: ItemKind,
    pub(crate) meta: StoredMeta,
    pub(crate) total_len: u32,
    pub(crate) piece_size: u32,
    pub(crate) piece_count: u16,
    pub(crate) hash: [u8; 32],
    pub(crate) expiry_ms: u64,
    pub(crate) key: [u8; 32],
    pub(crate) created_ms: u64,
    pub(crate) sent_at_ms: u64,
    /// Stored-copy place when the offer carried one (E-134).
    pub(crate) store: Option<pathweft_core::StorePlace>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcceptOutcome {
    Accepted {
        revision: u64,
    },
    /// No room: a failed row with no data was kept, and no key or part file was stored.
    RefusedFull {
        revision: u64,
    },
    /// Every place is taken by a transfer that moved lately: nothing was kept,
    /// and the sender offers again later.
    Busy {
        revision: u64,
    },
    /// The same item id from the same sender was already known; nothing changed.
    AlreadyKnown {
        revision: u64,
    },
}

#[derive(Clone)]
pub(crate) struct OutgoingRecipient {
    pub(crate) recipient: NodeId,
    pub(crate) wire_item_id: Uuid,
    pub(crate) key: [u8; 32],
}

#[derive(Clone)]
pub(crate) struct AddOutgoing {
    pub(crate) logical_id: Uuid,
    pub(crate) kind: ItemKind,
    pub(crate) meta: StoredMeta,
    pub(crate) group_id: Option<NodeId>,
    pub(crate) recipients: Vec<OutgoingRecipient>,
    /// `thumbnail || data` (photo) or `waveform || data` (voice), at most 200 KiB + prefix.
    pub(crate) item: Vec<u8>,
    pub(crate) created_ms: u64,
    pub(crate) expiry_ms: u64,
    /// Page visit item made for an ahead ask (loading ahead).
    pub(crate) ahead: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpaceSnapshot {
    pub(crate) used: u64,
    pub(crate) limit: u64,
    pub(crate) per_chat_limit: u64,
    /// Logical own items plus incoming rows currently held.
    pub(crate) count: usize,
    pub(crate) waiting_to_send: usize,
    pub(crate) waiting_limit: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct StoreSnapshot {
    pub(crate) revision: u64,
    /// Rows skipped at load because they were damaged or duplicated (the rest survived).
    pub(crate) skipped_rows: usize,
    pub(crate) rows: Vec<Row>,
    pub(crate) deleted: Vec<Tombstone>,
    /// Stored objects still to delete (E-134).
    pub(crate) store_deletes: Vec<PendingDelete>,
    pub(crate) space: SpaceSnapshot,
    pub(crate) per_kind: Vec<(ItemKind, u64, usize)>,
}

impl Drop for AcceptIncoming {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl Drop for OutgoingRecipient {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl Drop for AddOutgoing {
    fn drop(&mut self) {
        for recipient in &mut self.recipients {
            recipient.key.zeroize();
        }
        self.item.zeroize();
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DeleteOutcome {
    pub(crate) freed: u64,
    pub(crate) count: usize,
    pub(crate) revision: u64,
    pub(crate) found: bool,
}

/// Stored-copy reference of one outgoing recipient (E-134). The whole index is sealed at rest;
/// the object id and delete token are never exposed in events, status or errors. The node saves
/// this row before it starts the upload, so a crash can never leave an undeletable object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoreRef {
    #[serde(rename = "i", with = "hex16_store")]
    pub(crate) object_id: [u8; 16],
    #[serde(rename = "t", with = "hex16_store")]
    pub(crate) delete_token: [u8; 16],
    #[serde(rename = "u", default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) uploaded: bool,
    /// Next upload/offer attempt, Unix milliseconds (the node's item clock).
    #[serde(rename = "n", default, skip_serializing_if = "is_zero64")]
    pub(crate) next_ms: u64,
    #[serde(rename = "a", default, skip_serializing_if = "is_zero8")]
    pub(crate) attempts: u8,
    /// Fresh copies made after a `gone` refusal (max 3), durable so a restart cannot make more.
    #[serde(rename = "c", default, skip_serializing_if = "is_zero8")]
    pub(crate) copies: u8,
    /// No more store copies: wait for a nearby route only (after 3 fresh copies were refused).
    #[serde(rename = "x", default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) stopped: bool,
}

/// Incoming stored-copy place and retry state (E-134 receiving side). Sealed with the
/// rest of the index; the object id and delete token are never exposed in row JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IncomingStoreRef {
    #[serde(rename = "i", with = "hex16_store")]
    pub(crate) object_id: [u8; 16],
    #[serde(rename = "t", with = "hex16_store")]
    pub(crate) delete_token: [u8; 16],
    /// Next fetch attempt, Unix milliseconds (the node's store clock).
    #[serde(rename = "n", default, skip_serializing_if = "is_zero64")]
    pub(crate) next_ms: u64,
    /// Last fetch attempt start, Unix milliseconds (rate limit for wake retries).
    #[serde(rename = "l", default, skip_serializing_if = "is_zero64")]
    pub(crate) last_ms: u64,
    /// Consecutive offline/slow/bad-server failures.
    #[serde(rename = "a", default, skip_serializing_if = "is_zero8")]
    pub(crate) attempts: u8,
    /// Not-found/wrong-bytes failures (0 or 1; the second refuses `gone`).
    #[serde(rename = "b", default, skip_serializing_if = "is_zero8")]
    pub(crate) bad_tries: u8,
    /// A fetch is running now; shown as `"downloading"`.
    #[serde(rename = "d", default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) downloading: bool,
}

/// The most stored places accepted for one incoming item before it comes only nearby.
pub(crate) const MAX_INCOMING_STORE_PLACES: u8 = 4;

/// Retry waits after an offline, slow or bad-server store fetch (the fifth and later use 6 h).
pub(crate) const STORE_TRANSFER_RETRY_MS: [u64; 5] =
    [30_000, 120_000, 600_000, 3_600_000, 21_600_000];
/// A not-found/wrong-bytes store retry waits this long once before refusing `gone`.
pub(crate) const STORE_BAD_RETRY_MS: u64 = 60_000;
/// After policy refused a store fetch, look again after this long (no attempt counted).
pub(crate) const STORE_POLICY_RETRY_MS: u64 = 60_000;
/// Store DELETE retry waits: 1 min, 10 min, 1 h, 6 h.
pub(crate) const STORE_DELETE_RETRY_MS: [u64; 4] = [60_000, 600_000, 3_600_000, 21_600_000];

/// What a not-found/wrong-bytes failure did to the place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IncomingStoreBadOutcome {
    /// First failure: keep the place, retry after 60 s.
    Retry,
    /// Second failure: the place was dropped and refused.
    Dropped,
}

/// A stored object waiting for DELETE. Kept in the same sealed index as the rows so removing a
/// row and queueing its deletion commit together. Given up after 8 days (the object expires on
/// the server after 7 days anyway).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingDelete {
    #[serde(rename = "i", with = "hex16_store")]
    pub(crate) object_id: [u8; 16],
    #[serde(rename = "t", with = "hex16_store")]
    pub(crate) delete_token: [u8; 16],
    /// Trusted time (see `TrustedClock`), persisted with the index.
    #[serde(rename = "c")]
    pub(crate) created_ms: u64,
    #[serde(rename = "n", default, skip_serializing_if = "is_zero64")]
    pub(crate) next_ms: u64,
    #[serde(rename = "a", default, skip_serializing_if = "is_zero8")]
    pub(crate) attempts: u8,
}

/// Bound on pending stored-object deletions held in the index. When full the oldest is dropped
/// (its object expires on the server within 7 days regardless).
pub(crate) const MAX_PENDING_STORE_DELETES: usize = 1024;
/// Pending stored-object deletions are given up after this long (trusted time).
pub(crate) const STORE_DELETE_GIVE_UP_MS: u64 = 8 * 24 * 60 * 60 * 1000;

mod hex16_store {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 16], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 16], D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 32
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom("expected 32 lowercase hex characters"));
        }
        let mut out = [0_u8; 16];
        hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
        Ok(out)
    }
}

/// What is kept of a deleted incoming item (sealed with the index).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tombstone {
    #[serde(rename = "p")]
    pub(crate) sender: NodeId,
    #[serde(rename = "id")]
    pub(crate) item_id: Uuid,
    #[serde(
        rename = "g",
        default,
        skip_serializing_if = "Option::is_none",
        with = "pathweft_core::item::option_group_id"
    )]
    pub(crate) group_id: Option<NodeId>,
    /// The offer's expiry: the sender offers nothing after it.
    #[serde(rename = "exp")]
    pub(crate) expiry_ms: u64,
}

impl Tombstone {
    /// Kept one day past the expiry, by the raw clock.
    fn over(&self, raw_ms: u64) -> bool {
        raw_ms >= self.expiry_ms.saturating_add(DAY_MS)
    }
}

fn remember_deleted(list: &mut Vec<Tombstone>, new: Tombstone) {
    if list
        .iter()
        .any(|old| old.sender == new.sender && old.item_id == new.item_id)
    {
        return;
    }
    let mut held: HashMap<NodeId, usize> = HashMap::new();
    for old in list.iter() {
        *held.entry(old.sender).or_default() += 1;
    }
    let victim = if held.get(&new.sender).copied().unwrap_or(0) >= MAX_TOMBSTONES_PER_SENDER {
        Some(new.sender)
    } else if list.len() >= MAX_TOMBSTONES {
        held.into_iter()
            .max_by_key(|(_, count)| *count)
            .map(|(sender, _)| sender)
    } else {
        None
    };
    // The list is in the order of deletion: the first of the victim's is oldest.
    if let Some(at) = victim.and_then(|sender| list.iter().position(|old| old.sender == sender)) {
        list.remove(at);
    }
    list.push(new);
}

fn tombstone_of(row: &IncomingRow) -> Tombstone {
    Tombstone {
        sender: row.sender,
        item_id: row.item_id,
        group_id: row.group_id,
        expiry_ms: row.expiry_ms,
    }
}

// ----- index file -----

mod hex32_store {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom("expected 64 lowercase hex characters"));
        }
        let mut out = [0_u8; 32];
        hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
        Ok(out)
    }
}

#[derive(Serialize)]
struct IndexFile {
    version: u32,
    /// Trusted time (see `TrustedClock`), persisted with every save.
    #[serde(flatten)]
    clock: TrustedClock,
    rows: Vec<RowFile>,
    #[serde(rename = "x", skip_serializing_if = "Vec::is_empty")]
    deleted: Vec<Tombstone>,
    /// Pending stored-object deletes (E-134); absent in files saved by 0.3.31.
    #[serde(rename = "sd", default, skip_serializing_if = "Vec::is_empty")]
    store_deletes: Vec<PendingDelete>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowFile {
    // Short wire names keep a worst-case row small enough that MAX_ROWS of them always fit
    // INDEX_LIMIT (the index is sealed, so these names are never seen outside this device).
    #[serde(rename = "d")]
    direction: String,
    #[serde(rename = "log", default, skip_serializing_if = "Option::is_none")]
    logical_id: Option<Uuid>,
    #[serde(rename = "wire", default, skip_serializing_if = "Option::is_none")]
    wire_item_id: Option<Uuid>,
    #[serde(rename = "id", default, skip_serializing_if = "Option::is_none")]
    item_id: Option<Uuid>,
    #[serde(rename = "p")]
    peer: NodeId,
    #[serde(
        rename = "g",
        default,
        skip_serializing_if = "Option::is_none",
        with = "pathweft_core::item::option_group_id"
    )]
    group_id: Option<NodeId>,
    #[serde(rename = "k")]
    kind: ItemKind,
    #[serde(rename = "t", default, skip_serializing_if = "Option::is_none")]
    thumbnail_len: Option<u32>,
    #[serde(rename = "w", default, skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(rename = "h", default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    /// Photo caption (cleaned), in the sealed index like the rest of the photo's record.
    #[serde(rename = "cap", default, skip_serializing_if = "Option::is_none")]
    caption: Option<String>,
    #[serde(rename = "wv", default, skip_serializing_if = "Option::is_none")]
    waveform_len: Option<u32>,
    #[serde(rename = "du", default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u32>,
    #[serde(rename = "tl")]
    total_len: u32,
    #[serde(rename = "ps")]
    piece_size: u32,
    #[serde(rename = "pc")]
    piece_count: u16,
    #[serde(rename = "sha", with = "hex32_store")]
    hash: [u8; 32],
    #[serde(rename = "exp")]
    expiry_ms: u64,
    #[serde(rename = "cr")]
    created_ms: u64,
    #[serde(rename = "sa", default, skip_serializing_if = "is_zero64")]
    sent_at_ms: u64,
    #[serde(rename = "key", default, with = "crate::storage::optional_base64")]
    key_sealed: Option<Vec<u8>>,
    #[serde(rename = "s")]
    state: String,
    /// Half-open received ranges as `[start, end]` pairs (compact in the sealed index).
    #[serde(rename = "r", default, skip_serializing_if = "Vec::is_empty")]
    received: Vec<[u32; 2]>,
    #[serde(rename = "sent", default, skip_serializing_if = "is_zero32")]
    pieces_sent: u32,
    #[serde(rename = "pr", default, skip_serializing_if = "is_zero8")]
    progress_reported: u8,
    #[serde(rename = "done", default, skip_serializing_if = "Option::is_none")]
    completed_ms: Option<u64>,
    #[serde(rename = "failed", default, skip_serializing_if = "Option::is_none")]
    failed_at_ms: Option<u64>,
    #[serde(rename = "lp", default, skip_serializing_if = "is_zero64")]
    piece_ms: u64,
    /// Stored-copy reference for an outgoing row (E-134); absent in 0.3.31 files.
    #[serde(rename = "so", default, skip_serializing_if = "Option::is_none")]
    store: Option<StoreRef>,
    /// Stored-copy place for an incoming row (E-134); absent in 0.3.31 files.
    #[serde(rename = "si", default, skip_serializing_if = "Option::is_none")]
    incoming_store: Option<IncomingStoreRef>,
    /// Places an incoming item has used (0..=4).
    #[serde(rename = "sp", default, skip_serializing_if = "is_zero8")]
    store_places: u8,
    /// An incoming item arrived from a stored copy (E-134); absent in 0.3.31 files.
    #[serde(rename = "sr", default, skip_serializing_if = "std::ops::Not::not")]
    store_received: bool,
    /// Page item fields; absent in older files and for other kinds.
    #[serde(rename = "pk", default, skip_serializing_if = "Option::is_none")]
    page_key: Option<PageKey>,
    #[serde(rename = "pl", default, skip_serializing_if = "Option::is_none")]
    page_label: Option<PageLabel>,
    #[serde(rename = "pv", default, skip_serializing_if = "Option::is_none")]
    page_version: Option<u64>,
    #[serde(rename = "pg", default, skip_serializing_if = "std::ops::Not::not")]
    page_gone: bool,
    /// Page visit item flag (docs/names-and-visits-design.md V).
    #[serde(rename = "pvz", default, skip_serializing_if = "std::ops::Not::not")]
    page_visit: bool,
    /// Page item bytes were dropped; the row stays without its item file.
    #[serde(rename = "dp", default, skip_serializing_if = "std::ops::Not::not")]
    dropped: bool,
    /// Outgoing visit item made for an ahead ask (loading ahead).
    #[serde(rename = "ah", default, skip_serializing_if = "std::ops::Not::not")]
    ahead: bool,
}

fn is_zero64(value: &u64) -> bool {
    *value == 0
}

fn is_zero32(value: &u32) -> bool {
    *value == 0
}

fn is_zero8(value: &u8) -> bool {
    *value == 0
}

struct MetaFileFields {
    thumbnail_len: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
    waveform_len: Option<u32>,
    duration_ms: Option<u32>,
    page_key: Option<PageKey>,
    page_label: Option<PageLabel>,
    page_version: Option<u64>,
    page_gone: bool,
    page_visit: bool,
}

fn meta_to_file(meta: &StoredMeta) -> MetaFileFields {
    match meta {
        StoredMeta::Photo {
            thumbnail_len,
            width,
            height,
            ..
        } => MetaFileFields {
            thumbnail_len: Some(*thumbnail_len),
            width: Some(*width),
            height: Some(*height),
            waveform_len: None,
            duration_ms: None,
            page_key: None,
            page_label: None,
            page_version: None,
            page_gone: false,
            page_visit: false,
        },
        StoredMeta::Voice {
            waveform_len,
            duration_ms,
        } => MetaFileFields {
            thumbnail_len: None,
            width: None,
            height: None,
            waveform_len: Some(*waveform_len),
            duration_ms: Some(*duration_ms),
            page_key: None,
            page_label: None,
            page_version: None,
            page_gone: false,
            page_visit: false,
        },
        StoredMeta::Page {
            header_len,
            page_key,
            label,
            version,
            gone,
            visit,
        } => MetaFileFields {
            thumbnail_len: Some(*header_len),
            width: None,
            height: None,
            waveform_len: None,
            duration_ms: None,
            page_key: Some(*page_key),
            page_label: Some(label.clone()),
            page_version: Some(*version),
            page_gone: *gone,
            page_visit: *visit,
        },
    }
}

fn meta_from_file(file: &RowFile) -> Option<StoredMeta> {
    if file.kind == ItemKind::Page {
        if file.thumbnail_len.is_some()
            && file.width.is_none()
            && file.height.is_none()
            && file.waveform_len.is_none()
            && file.duration_ms.is_none()
        {
            return Some(StoredMeta::Page {
                header_len: file.thumbnail_len?,
                page_key: file.page_key?,
                label: file.page_label.clone()?,
                version: file.page_version?,
                gone: file.page_gone,
                visit: file.page_visit,
            });
        }
        return None;
    }
    let photo = match (file.thumbnail_len, file.width, file.height) {
        (Some(thumbnail_len), Some(width), Some(height)) => Some(PhotoMeta {
            thumbnail_len,
            width,
            height,
            caption: None,
        }),
        (None, None, None) => None,
        _ => return None,
    };
    match (file.kind, photo, file.waveform_len, file.duration_ms) {
        // A damaged or tampered caption is cleaned on load and never blocks the row.
        (ItemKind::Photo, Some(meta), None, None) => Some(StoredMeta::Photo {
            thumbnail_len: meta.thumbnail_len,
            width: meta.width,
            height: meta.height,
            caption: file
                .caption
                .as_deref()
                .and_then(pathweft_core::clean_caption),
        }),
        (ItemKind::Voice, None, Some(waveform_len), Some(duration_ms)) => Some(StoredMeta::Voice {
            waveform_len,
            duration_ms,
        }),
        (ItemKind::Page, None, None, None) => Some(StoredMeta::Page {
            header_len: file.thumbnail_len?,
            page_key: file.page_key?,
            label: file.page_label.clone()?,
            version: file.page_version?,
            gone: file.page_gone,
            visit: file.page_visit,
        }),
        _ => None,
    }
}

fn row_to_file(row: &Row) -> RowFile {
    match row {
        Row::Outgoing(r) => {
            let meta = meta_to_file(&r.meta);
            let (thumbnail_len, width, height, waveform_len, duration_ms) = (
                meta.thumbnail_len,
                meta.width,
                meta.height,
                meta.waveform_len,
                meta.duration_ms,
            );
            let (page_key, page_label, page_version, page_gone, page_visit) = (
                meta.page_key,
                meta.page_label,
                meta.page_version,
                meta.page_gone,
                meta.page_visit,
            );
            RowFile {
                direction: "outgoing".into(),
                logical_id: Some(r.logical_id),
                wire_item_id: Some(r.wire_item_id),
                item_id: None,
                peer: r.recipient,
                group_id: r.group_id,
                kind: r.kind,
                thumbnail_len,
                width,
                height,
                caption: r.meta.caption().map(str::to_owned),
                waveform_len,
                duration_ms,
                total_len: r.total_len,
                piece_size: r.piece_size,
                piece_count: r.piece_count,
                hash: r.hash,
                expiry_ms: r.expiry_ms,
                created_ms: r.created_ms,
                sent_at_ms: 0,
                key_sealed: r.key_sealed.clone(),
                state: r.state.encode(),
                received: Vec::new(),
                pieces_sent: r.pieces_sent,
                progress_reported: r.progress_reported,
                completed_ms: None,
                failed_at_ms: None,
                piece_ms: 0,
                store: r.store,
                incoming_store: None,
                store_places: 0,
                store_received: false,
                page_key,
                page_label,
                page_version,
                page_gone,
                page_visit,
                dropped: r.dropped,
                ahead: r.ahead,
            }
        }
        Row::Incoming(r) => {
            let meta = meta_to_file(&r.meta);
            let (thumbnail_len, width, height, waveform_len, duration_ms) = (
                meta.thumbnail_len,
                meta.width,
                meta.height,
                meta.waveform_len,
                meta.duration_ms,
            );
            let (page_key, page_label, page_version, page_gone, page_visit) = (
                meta.page_key,
                meta.page_label,
                meta.page_version,
                meta.page_gone,
                meta.page_visit,
            );
            RowFile {
                direction: "incoming".into(),
                logical_id: None,
                wire_item_id: None,
                item_id: Some(r.item_id),
                peer: r.sender,
                group_id: r.group_id,
                kind: r.kind,
                thumbnail_len,
                width,
                height,
                caption: r.meta.caption().map(str::to_owned),
                waveform_len,
                duration_ms,
                total_len: r.total_len,
                piece_size: r.piece_size,
                piece_count: r.piece_count,
                hash: r.hash,
                expiry_ms: r.expiry_ms,
                created_ms: r.created_ms,
                sent_at_ms: r.sent_at_ms,
                key_sealed: r.key_sealed.clone(),
                state: r.state.encode(),
                received: r
                    .received
                    .iter()
                    .map(|range| [range.start, range.end])
                    .collect(),
                pieces_sent: 0,
                progress_reported: r.progress_reported,
                completed_ms: r.completed_ms,
                failed_at_ms: r.failed_at_ms,
                piece_ms: r.piece_ms,
                store: None,
                incoming_store: r.store,
                store_places: r.store_places,
                store_received: r.store_received,
                page_key,
                page_label,
                page_version,
                page_gone,
                page_visit,
                dropped: r.dropped,
                ahead: false,
            }
        }
    }
}

fn check_row_shape(
    kind: ItemKind,
    meta: &StoredMeta,
    total_len: u32,
    piece_size: u32,
    piece_count: u16,
    hash: &[u8; 32],
    expiry_ms: u64,
) -> bool {
    // A dummy non-zero key: only sizes, counts, kind limits and meta are checked here;
    // the sealed key's presence is checked by the caller per state.
    validate_item_offer(
        Uuid::from_u128(1),
        kind,
        total_len,
        piece_size,
        piece_count,
        hash,
        expiry_ms,
        &[1_u8; 32],
        meta.photo().as_ref(),
        meta.voice().as_ref(),
        meta.duration_ms(),
        meta.codec(),
        None,
        meta.page().as_ref(),
    )
    .is_ok()
}

/// Stored received ranges: same shape rules as a want's ranges (in bounds, sorted,
/// non-overlapping) but no 16-range cap: alternating pieces of a 67-piece item legitimately
/// store 34 ranges. The 16 cap is a wire limit for `ItemWant`, not a storage limit.
fn validate_stored_ranges(ranges: &[PieceRange], piece_count: u16) -> Option<()> {
    let mut prev: Option<PieceRange> = None;
    for range in ranges {
        if range.start >= range.end || range.end > u32::from(piece_count) {
            return None;
        }
        if let Some(prev) = prev
            && (range.start <= prev.start || range.start < prev.end)
        {
            return None;
        }
        prev = Some(*range);
    }
    Some(())
}

fn file_to_row(file: RowFile) -> Option<Row> {
    let meta = meta_from_file(&file)?;
    if meta.is_visit() && file.group_id.is_some() {
        return None;
    }
    if !check_row_shape(
        file.kind,
        &meta,
        file.total_len,
        file.piece_size,
        file.piece_count,
        &file.hash,
        file.expiry_ms,
    ) {
        return None;
    }
    match file.direction.as_str() {
        "outgoing" => {
            let state = OutgoingState::decode(&file.state)?;
            if !file.received.is_empty()
                || file.completed_ms.is_some()
                || file.failed_at_ms.is_some()
            {
                return None;
            }
            if let Some(store) = &file.store
                && (!state.is_waiting()
                    || store.object_id == [0; 16]
                    || store.delete_token == [0; 16])
            {
                return None;
            }
            if state.is_ended() && file.key_sealed.is_some() {
                return None;
            }
            if state.is_waiting() && file.key_sealed.is_none() && !file.dropped {
                return None;
            }
            if file.piece_count > 0 && file.pieces_sent > u32::from(file.piece_count) {
                return None;
            }
            let ahead = file.ahead && meta.is_visit();
            Some(Row::Outgoing(OutgoingRow {
                logical_id: file.logical_id?,
                wire_item_id: file.wire_item_id?,
                recipient: file.peer,
                group_id: file.group_id,
                kind: file.kind,
                meta,
                total_len: file.total_len,
                piece_size: file.piece_size,
                piece_count: file.piece_count,
                hash: file.hash,
                expiry_ms: file.expiry_ms,
                created_ms: file.created_ms,
                key_sealed: file.key_sealed,
                state,
                pieces_sent: file.pieces_sent,
                progress_reported: file.progress_reported,
                store: file.store,
                dropped: file.dropped && file.kind == ItemKind::Page,
                ahead,
            }))
        }
        "incoming" => {
            if file.store.is_some() || file.store_places > MAX_INCOMING_STORE_PLACES {
                return None;
            }
            if let Some(store) = &file.incoming_store
                && (store.object_id == [0; 16]
                    || store.delete_token == [0; 16]
                    || !IncomingState::decode(&file.state)?.is_incomplete())
            {
                return None;
            }
            let state = IncomingState::decode(&file.state)?;
            if file.store_received && state != IncomingState::Received {
                return None;
            }
            let received: Vec<PieceRange> = file
                .received
                .iter()
                .map(|pair| PieceRange::new(pair[0], pair[1]))
                .collect();
            validate_stored_ranges(&received, file.piece_count)?;
            if state.is_incomplete() && file.key_sealed.is_none() {
                return None;
            }
            if matches!(state, IncomingState::Received) && file.key_sealed.is_some() {
                return None;
            }
            if matches!(state, IncomingState::Failed(_))
                && (file.key_sealed.is_some() || !received.is_empty())
            {
                return None;
            }
            if state == IncomingState::Received
                && received_count(&received) != u32::from(file.piece_count)
            {
                return None;
            }
            Some(Row::Incoming(IncomingRow {
                item_id: file.item_id?,
                sender: file.peer,
                group_id: file.group_id,
                kind: file.kind,
                meta,
                total_len: file.total_len,
                piece_size: file.piece_size,
                piece_count: file.piece_count,
                hash: file.hash,
                expiry_ms: file.expiry_ms,
                created_ms: file.created_ms,
                sent_at_ms: file.sent_at_ms,
                key_sealed: file.key_sealed,
                received,
                state,
                completed_ms: file.completed_ms,
                failed_at_ms: file.failed_at_ms,
                piece_ms: file.piece_ms,
                progress_reported: file.progress_reported,
                uncommitted: 0,
                store: file.incoming_store,
                store_places: file.store_places,
                store_received: file.store_received,
                dropped: file.dropped && file.kind == ItemKind::Page,
            }))
        }
        _ => None,
    }
}

/// The re-encoding guard of design section 4.2, shared with the app's scan:
/// the file must be a plain JPEG stream — SOI, only JFIF APP0 / DQT / DHT /
/// SOF0 / length-carrying segments before SOS, then entropy data to EOI.
/// APP1–APP15 (EXIF, XMP, ICC), COM and every other marker fail the send.
pub(crate) fn jpeg_markers_ok(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 || bytes[2] != 0xFF {
        return false;
    }
    if bytes[bytes.len() - 2] != 0xFF || bytes[bytes.len() - 1] != 0xD9 {
        return false;
    }
    let mut at = 2usize;
    loop {
        if at + 1 >= bytes.len() || bytes[at] != 0xFF {
            return false;
        }
        let marker = bytes[at + 1];
        match marker {
            // Restart markers carry no length (only valid inside scan data,
            // but harmless to accept in the walk).
            0xD0..=0xD7 => at += 2,
            0xD8 => return false,                 // a second SOI
            0xD9 => return at + 2 == bytes.len(), // EOI ends the file
            0xDA => {
                // SOS: a length block, then entropy data. In entropy data 0xFF
                // is only stuffed (00), a restart, fill, or the closing EOI.
                if at + 4 > bytes.len() {
                    return false;
                }
                let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
                if len < 2 || at + 2 + len > bytes.len() {
                    return false;
                }
                let data = &bytes[at + 2 + len..];
                return data.len() >= 2
                    && data.windows(2).enumerate().all(|(index, pair)| {
                        pair[0] != 0xFF
                            || matches!(pair[1], 0x00 | 0xD0..=0xD7 | 0xFF)
                            || (pair[1] == 0xD9 && index + 2 == data.len())
                    });
            }
            // Allowed length-carrying markers before SOS.
            0xC0 | 0xC4 | 0xDB | 0xE0 => {
                if at + 4 > bytes.len() {
                    return false;
                }
                let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
                if len < 2 || at + 2 + len > bytes.len() {
                    return false;
                }
                at += 2 + len;
            }
            _ => return false,
        }
    }
}

// ----- space accounting -----

/// Chat key for the per-chat limit: the group when there is one, else the other person.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ChatKey {
    Peer(NodeId),
    Group(NodeId),
}

fn received_bytes(row: &IncomingRow) -> u64 {
    let mut total = 0_u64;
    for range in &row.received {
        for index in range.start..range.end {
            if let Some(len) =
                expected_piece_len(row.total_len, row.piece_size, row.piece_count, index)
            {
                total += len as u64;
            }
        }
    }
    total
}

fn received_count(ranges: &[PieceRange]) -> u32 {
    ranges.iter().map(|range| range.end - range.start).sum()
}

fn progress_pct(done: u32, total: u32) -> u8 {
    if total == 0 {
        return 0;
    }
    ((done as u64 * 100) / total as u64).min(100) as u8
}

/// Minimum space every row counts, whatever its item size (finding F3): tiny items then
/// cannot fill the row cap inside the byte limits, and one contact's many tiny rows stay
/// within its per-chat share. 8,192 rows x 8 KiB = the 64 MiB total, so the row cap can
/// never be reached by space alone.
pub(crate) const MIN_ROW_SPACE: u64 = 8 * 1024;

fn logical_recipient_counts(rows: &[Row]) -> HashMap<Uuid, u64> {
    let mut counts: HashMap<Uuid, u64> = HashMap::new();
    for row in rows {
        if let Row::Outgoing(r) = row {
            *counts.entry(r.logical_id).or_insert(0) += 1;
        }
    }
    counts
}

/// Space weight of one row: at least [`MIN_ROW_SPACE`]; a received item at its total, an
/// incomplete incoming item at the plaintext bytes received (part files), an own copy
/// shared across its recipients (each recipient row carries its share, still at least the
/// minimum, so a group row set counts at least 8 KiB per recipient), a failed row at the
/// minimum (its index entry is real storage and counts toward its chat's share).
fn row_weight(row: &Row, logical_counts: &HashMap<Uuid, u64>) -> u64 {
    let dropped = match row {
        Row::Outgoing(r) => r.dropped,
        Row::Incoming(r) => r.dropped,
    };
    if dropped {
        return MIN_ROW_SPACE;
    }
    match row {
        Row::Outgoing(r) => {
            let share = logical_counts
                .get(&r.logical_id)
                .copied()
                .unwrap_or(1)
                .max(1);
            (u64::from(r.total_len).div_ceil(share)).max(MIN_ROW_SPACE)
        }
        Row::Incoming(r) => match r.state {
            IncomingState::Received => u64::from(r.total_len).max(MIN_ROW_SPACE),
            IncomingState::Receiving | IncomingState::Paused => {
                received_bytes(r).max(MIN_ROW_SPACE)
            }
            IncomingState::Failed(_) => MIN_ROW_SPACE,
        },
    }
}

/// Bytes a caption occupies in the saved row JSON: `,"cap":"..."` with JSON escapes counted
/// exactly as serde_json writes the string. None costs nothing.
pub(crate) fn caption_json_bytes(caption: Option<&str>) -> u64 {
    let Some(text) = caption else {
        return 0;
    };
    let quoted = serde_json::to_string(text)
        .map(|quoted| quoted.len() as u64)
        .unwrap_or(text.len() as u64 + 2);
    // Comma before the field + `"cap":`.
    quoted + 7
}

fn row_caption(row: &Row) -> Option<&str> {
    match row {
        Row::Outgoing(r) => r.meta.caption(),
        Row::Incoming(r) => r.meta.caption(),
    }
}

fn row_chat_key(row: &Row) -> ChatKey {
    match row {
        Row::Outgoing(r) => match r.group_id {
            Some(group) => ChatKey::Group(group),
            None => ChatKey::Peer(r.recipient),
        },
        Row::Incoming(r) => match r.group_id {
            Some(group) => ChatKey::Group(group),
            None => ChatKey::Peer(r.sender),
        },
    }
}

/// Caption bytes in all rows (except an incoming row being replaced by a retry).
fn caption_used(rows: &[Row], skip_incoming: Option<Uuid>) -> u64 {
    rows.iter()
        .filter(|row| !matches!(row, Row::Incoming(r) if Some(r.item_id) == skip_incoming))
        .map(|row| caption_json_bytes(row_caption(row)))
        .sum()
}

/// Caption bytes in one chat (except an incoming row being replaced).
fn chat_caption_used(rows: &[Row], chat: ChatKey, skip_incoming: Option<Uuid>) -> u64 {
    rows.iter()
        .filter(|row| {
            !matches!(row, Row::Incoming(r) if Some(r.item_id) == skip_incoming)
                && row_chat_key(row) == chat
        })
        .map(|row| caption_json_bytes(row_caption(row)))
        .sum()
}

/// Bytes counted for `rows` under the limits (see `row_weight`).
fn space_used(rows: &[Row]) -> u64 {
    let counts = logical_recipient_counts(rows);
    rows.iter().map(|row| row_weight(row, &counts)).sum()
}

fn chat_used(rows: &[Row], chat: ChatKey) -> u64 {
    let counts = logical_recipient_counts(rows);
    let mut used = 0_u64;
    for row in rows {
        if row_chat_key(row) == chat {
            used += row_weight(row, &counts);
        }
    }
    used
}

fn chat_key(group_id: Option<NodeId>, peer: NodeId) -> ChatKey {
    match group_id {
        Some(group) => ChatKey::Group(group),
        None => ChatKey::Peer(peer),
    }
}

fn waiting_to_send(rows: &[Row]) -> usize {
    let mut logical = HashSet::new();
    for row in rows {
        if let Row::Outgoing(r) = row
            && r.state.is_waiting()
            && !r.dropped
            && !r.meta.is_visit()
        {
            logical.insert(r.logical_id);
        }
    }
    logical.len()
}

fn space_snapshot(rows: &[Row], limits: &ItemLimits) -> SpaceSnapshot {
    let mut logical = HashSet::new();
    let mut count = 0_usize;
    for row in rows {
        match row {
            Row::Outgoing(r) => {
                if logical.insert(r.logical_id) {
                    count += 1;
                }
            }
            Row::Incoming(_) => count += 1,
        }
    }
    SpaceSnapshot {
        used: space_used(rows),
        limit: limits.max_bytes_total,
        per_chat_limit: limits.max_bytes_per_chat,
        count,
        waiting_to_send: waiting_to_send(rows),
        waiting_limit: limits.max_waiting_to_send,
    }
}

fn merge_range(ranges: &mut Vec<PieceRange>, index: u32) {
    let single = PieceRange::new(index, index + 1);
    let mut merged = Vec::with_capacity(ranges.len() + 1);
    let mut cur = single;
    for range in ranges.drain(..) {
        if range.end < cur.start {
            merged.push(range);
        } else if cur.end < range.start {
            merged.push(cur);
            cur = range;
        } else {
            cur.start = cur.start.min(range.start);
            cur.end = cur.end.max(range.end);
        }
    }
    merged.push(cur);
    merged.sort_by_key(|range| range.start);
    *ranges = merged;
}

// ----- the blocking storage thread -----

/// Test-only crash injection, keyed by item id so parallel tests cannot steal each other's
/// simulated crash: the named item's next piece write stops after the part-file sync.
#[cfg(test)]
static FAIL_BEFORE_INDEX_SAVE: std::sync::OnceLock<std::sync::Mutex<HashSet<Uuid>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
fn arm_fail_before_index_save(item_id: Uuid) {
    FAIL_BEFORE_INDEX_SAVE
        .get_or_init(|| std::sync::Mutex::new(HashSet::new()))
        .lock()
        .unwrap()
        .insert(item_id);
}

#[cfg(test)]
static FAIL_AFTER_COMPLETE_SAVE: std::sync::OnceLock<std::sync::Mutex<HashSet<Uuid>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
fn arm_fail_after_complete_save(item_id: Uuid) {
    FAIL_AFTER_COMPLETE_SAVE
        .get_or_init(|| std::sync::Mutex::new(HashSet::new()))
        .lock()
        .unwrap()
        .insert(item_id);
}

#[cfg(test)]
fn fail_after_complete_save_armed(item_id: &Uuid) -> bool {
    FAIL_AFTER_COMPLETE_SAVE
        .get()
        .is_some_and(|set| set.lock().unwrap().remove(item_id))
}

#[cfg(test)]
fn fail_before_index_save_armed(item_id: &Uuid) -> bool {
    FAIL_BEFORE_INDEX_SAVE
        .get()
        .is_some_and(|set| set.lock().unwrap().remove(item_id))
}

/// Test-only failure injection keyed by index path: the next `times` saves of that index fail
/// before anything is written, like a full disk or an unwritable folder.
#[cfg(test)]
static FAIL_INDEX_SAVE: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, usize>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn arm_fail_index_save(path: &Path, times: usize) {
    FAIL_INDEX_SAVE
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .insert(path.to_path_buf(), times);
}

#[cfg(test)]
pub(crate) fn disarm_fail_index_save(path: &Path) {
    if let Some(rows) = FAIL_INDEX_SAVE.get() {
        rows.lock().unwrap().remove(path);
    }
}

#[cfg(test)]
fn fail_index_save_armed(path: &Path) -> bool {
    let Some(rows) = FAIL_INDEX_SAVE.get() else {
        return false;
    };
    let mut rows = rows.lock().unwrap();
    match rows.get_mut(path) {
        Some(times) if *times > 0 => {
            *times -= 1;
            true
        }
        _ => false,
    }
}

/// Monotonic time that counts sleep (CLOCK_BOOTTIME where available), in milliseconds.
/// Abstracted so tests can drive time deterministically.
pub(crate) trait ItemClock: Send {
    fn now_ms(&self) -> u64;
}

/// Production clock: CLOCK_BOOTTIME via libc (counts suspension on Linux/Android),
/// falling back to a process `Instant` where the call is unavailable.
struct BootClock {
    start: std::time::Instant,
}

impl BootClock {
    fn new() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }
}

impl ItemClock for BootClock {
    fn now_ms(&self) -> u64 {
        #[cfg(target_os = "macos")]
        let id = libc::CLOCK_MONOTONIC;
        #[cfg(not(target_os = "macos"))]
        let id = libc::CLOCK_BOOTTIME;
        let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(id, &mut ts) } == 0 {
            (ts.tv_sec as u64).saturating_mul(1000) + (ts.tv_nsec as u64) / 1_000_000
        } else {
            u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
        }
    }
}

fn system_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// One day in milliseconds: how much counted time a clock watch must span.
/// An incomplete transfer without a new piece for this long fails.
const STALLED_AFTER_MS: u64 = 24 * 60 * 60 * 1000;
/// Without a new piece for this long, its place may go to a new offer.
const PLACE_KEPT_MS: u64 = 10 * 60 * 1000;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// Wall-clock disagreement beyond this (one hour) counts as a different reading.
const DRIFT_THRESHOLD_MS: u64 = 60 * 60 * 1000;
/// Readings a watch needs; with at most two wrong in a row, one of them is right.
/// Only readings an hour apart count: one moment can read the clock many times.
const WATCH_READINGS: u32 = 4;
/// A larger gap is taken for a wrong clock and never counted.
const MAX_GAP_MS: u64 = GROUP_RECEIVED_TTL_MS + 7 * DAY_MS;

/// Trusted time `T`, which decides when held data is old enough to delete.
///
/// `T` is counted by the boot clock alone (it includes sleep, and the saved boot
/// reading carries it over app restarts), so no wall reading can move it. Only the
/// time lost across a device restart is taken from the wall clock: the smallest
/// excess over the offset confirmed before, seen in a watch of at least
/// `WATCH_READINGS` separate readings spanning a day of `T`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct TrustedClock {
    #[serde(rename = "t")]
    trusted_ms: u64,
    /// Boot reading that belongs to `t` in the saved index.
    #[serde(rename = "b")]
    boot_ms: Option<u64>,
    /// Wall clock minus `T`, and whether a watch has confirmed it.
    #[serde(rename = "o")]
    offset_ms: i64,
    #[serde(rename = "oc")]
    confirmed: bool,
    /// Set after a device restart: `T` then; only older stamps age by the gap.
    #[serde(rename = "g")]
    gap_since: Option<u64>,
    /// The watch: direction of the readings against the offset (+1, 0, -1), `T`
    /// when it started, readings so far, and the value it would apply.
    #[serde(rename = "wd")]
    watch_dir: i8,
    #[serde(rename = "ws")]
    watch_start: u64,
    #[serde(rename = "wn")]
    watch_readings: u32,
    /// `T` at the last reading counted.
    #[serde(rename = "wl")]
    watch_last: u64,
    #[serde(rename = "wv")]
    watch_value: i64,
}

impl TrustedClock {
    /// Carry a saved clock over to a new store whose boot clock reads `boot`.
    fn resume(mut self, boot: u64, raw: u64) -> Self {
        if self.trusted_ms == 0 {
            return Self {
                trusted_ms: raw,
                ..Self::default()
            };
        }
        if let Some(saved) = self.boot_ms {
            // Either way no more than the time that really passed since the save.
            let restarted = boot < saved;
            let passed = if restarted { boot } else { boot - saved };
            if restarted && self.gap_since.is_none() {
                // A watch from before the restart says nothing about the gap.
                self.watch_readings = 0;
                self.gap_since = self.confirmed.then_some(self.trusted_ms);
            }
            self.trusted_ms = self.trusted_ms.saturating_add(passed);
        }
        self
    }

    /// Take one wall reading `raw` at trusted time `now`. Returns a confirmed gap
    /// to add to `T`, with the stamp limit above which stamps move along.
    fn observe(&mut self, now: u64, raw: u64) -> Option<(u64, u64)> {
        let diff = i64::try_from(i128::from(raw) - i128::from(now)).unwrap_or(0);
        let excess = diff.saturating_sub(self.offset_ms);
        let hour = DRIFT_THRESHOLD_MS as i64;
        let dir: i8 = if excess > hour {
            1
        } else if excess < -hour {
            -1
        } else {
            0
        };
        let value = if dir == 0 { diff } else { excess };
        if self.watch_readings == 0 || self.watch_dir != dir {
            self.watch_dir = dir;
            self.watch_start = now;
            self.watch_readings = 1;
            self.watch_last = now;
            self.watch_value = value;
        } else {
            if now.saturating_sub(self.watch_last) >= DRIFT_THRESHOLD_MS {
                self.watch_readings = self.watch_readings.saturating_add(1);
                self.watch_last = now;
            }
            // The careful value: smallest change, or (agreeing) largest offset.
            self.watch_value = if dir == 1 {
                self.watch_value.min(value)
            } else {
                self.watch_value.max(value)
            };
        }
        if self.watch_readings < WATCH_READINGS || now.saturating_sub(self.watch_start) < DAY_MS {
            return None;
        }
        self.watch_readings = 0;
        let value = self.watch_value;
        if dir == 0 {
            self.offset_ms = value;
            self.confirmed = true;
            self.gap_since = None;
            return None;
        }
        if dir == 1
            && value <= MAX_GAP_MS as i64
            && let Some(since) = self.gap_since
        {
            return Some((value as u64, since));
        }
        // The clock itself was changed: follow it without moving `T`.
        self.offset_ms = self.offset_ms.saturating_add(value);
        self.confirmed = false;
        self.gap_since = None;
        None
    }
}

struct Worker {
    dir: PathBuf,
    identity: Arc<Identity>,
    owner: NodeId,
    limits: ItemLimits,
    revision: u64,
    rows: Vec<Row>,
    /// Deleted incoming items, oldest deletion first.
    deleted: Vec<Tombstone>,
    /// Pending stored-object deletes, oldest first (E-134).
    store_deletes: Vec<PendingDelete>,
    moved_aside: Option<PathBuf>,
    /// Rows+revision as of the last successful index save, while pieces are accumulating
    /// toward the next batched save; restored if that save fails.
    pending_checkpoint: Option<(Vec<Row>, u64)>,
    /// Boot-time clock (counts sleep); see `ItemClock`.
    clock: Box<dyn ItemClock>,
    /// Trusted time at `anchor_boot_ms` and what is known about the wall clock.
    trusted: TrustedClock,
    /// Boot reading when `trusted.trusted_ms` was anchored.
    anchor_boot_ms: u64,
    /// Trusted time as last persisted in the index.
    saved_trusted_ms: u64,
    /// Test-only extra elapsed milliseconds added to the boot clock.
    clock_test_extra_ms: u64,
    /// Tests only: successful index saves.
    #[cfg(test)]
    saves: usize,
    /// Rows skipped at load (damaged or duplicate); see `StoreSnapshot::skipped_rows`.
    skipped_rows: usize,
    /// Files to delete only after the next successful index save (finding F5).
    pending_file_deletes: Vec<PathBuf>,
    /// The in-memory state is ahead of the saved index (a failed startup reconcile or
    /// a deletion whose files are already gone): try saving again on the next job.
    needs_save: bool,
}

/// A random high start, inside the signed 64-bit range: the app reads `revision` with Android's JSON
/// parser, which turns a larger number into one fixed value, so a chat never saw it move.
fn random_revision() -> u64 {
    let id = Uuid::new_v4();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&id.as_bytes()[..8]);
    (u64::from_be_bytes(bytes) >> 2) | (1_u64 << 61) | 1
}

/// Associated data of the sealed index: its own label, bound to this identity's node id.
pub(crate) fn index_label(owner: &NodeId) -> Vec<u8> {
    let mut label = b"itemindex\0".to_vec();
    label.extend_from_slice(owner.as_bytes());
    label
}

fn prune_corrupt_indexes(dir: &Path) {
    let mut corrupt: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("index.corrupt-")
                && let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
            {
                corrupt.push((modified, entry.path()));
            }
        }
    }
    corrupt.sort();
    // Keep at most the newest one for recovery; the rest are deleted.
    if corrupt.len() > 1 {
        for (_, path) in &corrupt[..corrupt.len() - 1] {
            let _ = fs::remove_file(path);
        }
        sync_dir(dir);
    }
}

fn key_label(item_id: &Uuid) -> Vec<u8> {
    crate::storage::at_rest_label("itemkey", *item_id)
}

fn final_label(item_id: &Uuid) -> Vec<u8> {
    crate::storage::at_rest_label("item", *item_id)
}

fn sync_dir(dir: &Path) {
    if let Ok(dir_file) = fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
}

fn remove_quiet(path: &Path) {
    let _ = fs::remove_file(path);
    sync_dir(path.parent().unwrap_or(path));
}

/// Write `bytes` to `path` atomically: private temp file, sync, rename, sync the folder.
fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("item file needs a parent")?;
    crate::storage::private_directory(parent)?;
    let tmp = parent.join(format!(
        ".{}-{}",
        path.file_name().unwrap().to_string_lossy(),
        Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    sync_dir(parent);
    Ok(())
}

impl Worker {
    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn note_progress_value(reported: &mut u8, done: u32, total: u32) -> bool {
        let pct = progress_pct(done, total);
        let stepped = pct / 5 != *reported / 5;
        *reported = pct;
        stepped
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("index.json")
    }
    fn part_path(&self, item_id: &Uuid) -> PathBuf {
        self.dir.join(format!("{item_id}.part"))
    }
    fn final_path(&self, id: &Uuid) -> PathBuf {
        self.dir.join(format!("{id}.final"))
    }

    /// Save the sealed index. Every save first syncs all part files with uncommitted
    /// pieces (finding F4), and on success clears their counters and deletes any files
    /// queued in `pending_file_deletes` — deletions only ever follow a durable save.
    fn save_index(&mut self) -> ItemResult<()> {
        #[cfg(test)]
        if fail_index_save_armed(&self.index_path()) {
            return Err(ItemStoreError::Io("injected index save failure".into()));
        }
        self.sync_pending_parts()?;
        let file = IndexFile {
            version: INDEX_VERSION,
            clock: TrustedClock {
                trusted_ms: self.current_trusted(),
                boot_ms: Some(self.boot_now()),
                ..self.trusted.clone()
            },
            rows: self.rows.iter().map(row_to_file).collect(),
            deleted: self.deleted.clone(),
            store_deletes: self.store_deletes.clone(),
        };
        let plain = serde_json::to_vec(&file).map_err(|e| ItemStoreError::Io(e.to_string()))?;
        if plain.len() > INDEX_LIMIT {
            return Err(ItemStoreError::Io("item index exceeds size limit".into()));
        }
        // The index names peers, times and item hashes: seal it like the item files, under
        // its own label, instead of leaving it as plain JSON.
        let sealed = self
            .identity
            .seal_at_rest(&index_label(&self.owner), &plain)
            .map_err(|_| ItemStoreError::Io("sealing item index failed".into()))?;
        crate::storage::write_private_state(
            &self.index_path(),
            self.owner,
            &sealed,
            INDEX_FILE_LIMIT,
        )
        .map_err(|e| ItemStoreError::Io(format!("{e:#}")))?;
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        self.saved_trusted_ms = self.current_trusted();
        #[cfg(test)]
        {
            self.saves += 1;
        }
        for path in self.pending_file_deletes.drain(..) {
            remove_quiet(&path);
        }
        Ok(())
    }

    fn seal_key(&self, item_id: &Uuid, key: &[u8; 32]) -> ItemResult<Vec<u8>> {
        self.identity
            .seal_at_rest(&key_label(item_id), key)
            .map_err(|_| ItemStoreError::Io("sealing item key failed".into()))
    }

    fn open_key(&self, item_id: &Uuid, sealed: &[u8]) -> ItemResult<Zeroizing<[u8; 32]>> {
        let bytes = self
            .identity
            .open_at_rest(&key_label(item_id), sealed)
            .map_err(|_| ItemStoreError::InvalidPiece)?;
        let key: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| ItemStoreError::InvalidPiece)?;
        Ok(Zeroizing::new(key))
    }

    fn snapshot(&self) -> StoreSnapshot {
        let counts = logical_recipient_counts(&self.rows);
        let mut per_kind_map: HashMap<ItemKind, (u64, usize)> = HashMap::new();
        let mut seen_logical = HashSet::new();
        for row in &self.rows {
            let (kind, logical) = match row {
                Row::Outgoing(r) => (r.kind, Some(r.logical_id)),
                Row::Incoming(r) => (r.kind, None),
            };
            let entry = per_kind_map.entry(kind).or_insert((0, 0));
            entry.0 += row_weight(row, &counts);
            if logical.is_none_or(|id| seen_logical.insert(id)) {
                entry.1 += 1;
            }
        }
        StoreSnapshot {
            revision: self.revision,
            skipped_rows: self.skipped_rows,
            rows: self.rows.clone(),
            deleted: self.deleted.clone(),
            store_deletes: self.store_deletes.clone(),
            space: space_snapshot(&self.rows, &self.limits),
            per_kind: per_kind_map
                .into_iter()
                .map(|(k, (u, c))| (k, u, c))
                .collect(),
        }
    }

    fn push_store_delete(&mut self, store: StoreRef, created_ms: u64) {
        self.push_pending_delete(store.object_id, store.delete_token, created_ms);
    }

    fn push_incoming_store_delete(&mut self, store: IncomingStoreRef, created_ms: u64) {
        self.push_pending_delete(store.object_id, store.delete_token, created_ms);
    }

    fn push_pending_delete(
        &mut self,
        object_id: [u8; 16],
        delete_token: [u8; 16],
        created_ms: u64,
    ) {
        if object_id == [0; 16]
            || delete_token == [0; 16]
            || self
                .store_deletes
                .iter()
                .any(|old| old.object_id == object_id && old.delete_token == delete_token)
        {
            return;
        }
        while self.store_deletes.len() >= MAX_PENDING_STORE_DELETES {
            self.store_deletes.remove(0);
        }
        self.store_deletes.push(PendingDelete {
            object_id,
            delete_token,
            created_ms,
            next_ms: 0,
            attempts: 0,
        });
    }

    fn set_incoming_store_place(
        &mut self,
        item_id: Uuid,
        sender: NodeId,
        object_id: [u8; 16],
        delete_token: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let (previous, places) = match &self.rows[at] {
            Row::Incoming(r) => {
                if r.sender != sender || !r.state.is_incomplete() {
                    return Err(ItemStoreError::NotReady);
                }
                (r.store, r.store_places)
            }
            Row::Outgoing(_) => return Err(ItemStoreError::NotFound),
        };
        if object_id == [0; 16] || delete_token == [0; 16] {
            return Err(ItemStoreError::Invalid("invalid item store place"));
        }
        if previous
            .is_some_and(|old| old.object_id == object_id && old.delete_token == delete_token)
        {
            return Ok(self.revision);
        }
        if places >= MAX_INCOMING_STORE_PLACES {
            return Ok(self.revision);
        }
        let old = previous;
        if let Row::Incoming(r) = &mut self.rows[at] {
            r.store = Some(IncomingStoreRef {
                object_id,
                delete_token,
                next_ms: 0,
                last_ms: 0,
                attempts: 0,
                bad_tries: 0,
                downloading: false,
            });
            r.store_places = places.saturating_add(1);
        }
        if let Some(old) = old {
            self.push_incoming_store_delete(old, now_ms);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn begin_incoming_store_get(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let mut changed = false;
        if let Row::Incoming(r) = &mut self.rows[at] {
            let Some(store) = &mut r.store else {
                return Err(ItemStoreError::NotReady);
            };
            if !r.state.is_incomplete() || store.object_id != object_id {
                return Err(ItemStoreError::NotReady);
            }
            if !store.downloading {
                store.downloading = true;
                changed = true;
            }
            if store.last_ms != now_ms {
                store.last_ms = now_ms;
                changed = true;
            }
        } else {
            return Err(ItemStoreError::NotFound);
        }
        if !changed {
            return Ok(self.revision);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn incoming_store_get_succeeded(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let mut changed = false;
        if let Row::Incoming(r) = &mut self.rows[at] {
            let Some(store) = &mut r.store else {
                return Err(ItemStoreError::NotReady);
            };
            if !r.state.is_incomplete() || store.object_id != object_id {
                return Err(ItemStoreError::NotReady);
            }
            // bad_tries stays until the copy actually completes (or a new place
            // replaces it): a fetched-but-wrong copy must not get endless retries.
            if store.attempts != 0 || store.next_ms != 0 || store.last_ms != now_ms {
                store.attempts = 0;
                store.next_ms = 0;
                store.last_ms = now_ms;
                changed = true;
            }
        } else {
            return Err(ItemStoreError::NotFound);
        }
        if !changed {
            return Ok(self.revision);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn incoming_store_transient_failure(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<(u64, u8, u64)> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let mut result = None;
        if let Row::Incoming(r) = &mut self.rows[at] {
            let Some(store) = &mut r.store else {
                return Err(ItemStoreError::NotReady);
            };
            if !r.state.is_incomplete() || store.object_id != object_id {
                return Err(ItemStoreError::NotReady);
            }
            store.attempts = store.attempts.saturating_add(1);
            store.next_ms = now_ms.saturating_add(
                STORE_TRANSFER_RETRY_MS[usize::from(store.attempts.saturating_sub(1))
                    .min(STORE_TRANSFER_RETRY_MS.len() - 1)],
            );
            store.last_ms = now_ms;
            store.downloading = false;
            result = Some((store.attempts, store.next_ms));
        }
        let Some((attempts, next_ms)) = result else {
            return Err(ItemStoreError::NotFound);
        };
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok((self.revision, attempts, next_ms))
    }

    fn incoming_store_not_allowed(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        if let Row::Incoming(r) = &mut self.rows[at] {
            let Some(store) = &mut r.store else {
                return Err(ItemStoreError::NotReady);
            };
            if !r.state.is_incomplete() || store.object_id != object_id {
                return Err(ItemStoreError::NotReady);
            }
            store.downloading = false;
            store.last_ms = now_ms;
            store.next_ms = now_ms.saturating_add(STORE_POLICY_RETRY_MS);
            // Not allowed by policy: no attempt is counted.
        } else {
            return Err(ItemStoreError::NotFound);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn incoming_store_bad_failure(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        queue_delete: bool,
    ) -> ItemResult<(u64, IncomingStoreBadOutcome)> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let outcome = match &mut self.rows[at] {
            Row::Incoming(r) => {
                let Some(store) = &mut r.store else {
                    return Err(ItemStoreError::NotReady);
                };
                if !r.state.is_incomplete() || store.object_id != object_id {
                    return Err(ItemStoreError::NotReady);
                }
                // Every piece of a wrong copy is thrown away before the second try
                // (and before falling back to nearby after the second).
                r.received.clear();
                r.uncommitted = 0;
                r.progress_reported = 0;
                r.piece_ms = now_ms;
                if store.bad_tries == 0 {
                    store.bad_tries = 1;
                    store.attempts = 0;
                    store.next_ms = now_ms.saturating_add(STORE_BAD_RETRY_MS);
                    store.last_ms = now_ms;
                    store.downloading = false;
                    IncomingStoreBadOutcome::Retry
                } else {
                    let dropped = r.store.take();
                    if queue_delete && let Some(store) = dropped {
                        self.push_incoming_store_delete(store, now_ms);
                    }
                    IncomingStoreBadOutcome::Dropped
                }
            }
            Row::Outgoing(_) => return Err(ItemStoreError::NotFound),
        };
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        // The wrong copy's part file goes too, after its row change is durable.
        remove_quiet(&self.part_path(&item_id));
        Ok((self.revision, outcome))
    }

    fn set_outgoing_store(
        &mut self,
        logical_id: Uuid,
        recipient: NodeId,
        store: Option<StoreRef>,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let mut found = false;
        let mut changed = false;
        let mut replaced: Vec<StoreRef> = Vec::new();
        for row in &mut self.rows {
            if let Row::Outgoing(r) = row
                && r.logical_id == logical_id
                && r.recipient == recipient
            {
                found = true;
                if !r.state.is_waiting() {
                    return Err(ItemStoreError::NotRetryable);
                }
                if r.store != store {
                    if let Some(old) = r.store {
                        let queue_old = match store {
                            None => true,
                            Some(new) => {
                                old.object_id != new.object_id
                                    || old.delete_token != new.delete_token
                                    || (new.stopped && !old.stopped)
                            }
                        };
                        if queue_old {
                            replaced.push(old);
                        }
                    }
                    r.store = store;
                    changed = true;
                }
            }
        }
        if !found {
            return Err(ItemStoreError::NotFound);
        }
        if !changed {
            return Ok(self.revision);
        }
        let now = self.current_trusted();
        for old in replaced {
            self.push_store_delete(old, now);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    /// Compare-and-set the stored copy of a waiting outgoing row. Only changes the row
    /// when its current object id is still `expected`; otherwise the stale update is
    /// dropped and, when `queue_if_stale` is set, the object the work created is queued
    /// for deletion. Returns false when the row was no longer the one the work started
    /// with.
    fn compare_and_set_outgoing_store(
        &mut self,
        logical_id: Uuid,
        recipient: NodeId,
        expected: Option<[u8; 16]>,
        store: StoreRef,
        queue_if_stale: bool,
    ) -> ItemResult<bool> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let mut found = false;
        let mut matches = false;
        for row in &self.rows {
            if let Row::Outgoing(r) = row
                && r.logical_id == logical_id
                && r.recipient == recipient
            {
                found = true;
                matches = r.state.is_waiting() && r.store.map(|s| s.object_id) == expected;
                break;
            }
        }
        if !found || !matches {
            if queue_if_stale {
                let now = self.current_trusted();
                self.push_store_delete(store, now);
                self.bump();
                if let Err(error) = self.save_index() {
                    self.rows = saved_rows;
                    self.revision = saved_revision;
                    self.store_deletes = saved_store_deletes;
                    return Err(error);
                }
                self.clear_uncommitted();
                self.pending_checkpoint = None;
            }
            return Ok(false);
        }
        let mut replaced: Vec<StoreRef> = Vec::new();
        let mut changed = false;
        for row in &mut self.rows {
            if let Row::Outgoing(r) = row
                && r.logical_id == logical_id
                && r.recipient == recipient
            {
                if r.store != Some(store) {
                    if let Some(old) = r.store {
                        let queue_old = old.object_id != store.object_id
                            || old.delete_token != store.delete_token
                            || (store.stopped && !old.stopped);
                        if queue_old {
                            replaced.push(old);
                        }
                    }
                    r.store = Some(store);
                    changed = true;
                }
                break;
            }
        }
        if !changed {
            return Ok(true);
        }
        let now = self.current_trusted();
        for old in replaced {
            self.push_store_delete(old, now);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(true)
    }

    fn store_delete_done(&mut self, object_id: [u8; 16]) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let before = self.store_deletes.len();
        self.store_deletes.retain(|d| d.object_id != object_id);
        if self.store_deletes.len() == before {
            return Ok(self.revision);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn reschedule_store_delete(
        &mut self,
        object_id: [u8; 16],
        next_ms: u64,
        attempts: u8,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let mut changed = false;
        for delete in &mut self.store_deletes {
            if delete.object_id == object_id {
                delete.next_ms = next_ms;
                delete.attempts = attempts;
                changed = true;
                break;
            }
        }
        if !changed {
            return Ok(self.revision);
        }
        self.bump();
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            return Err(error);
        }
        self.clear_uncommitted();
        self.pending_checkpoint = None;
        Ok(self.revision)
    }

    fn incoming_index(&self, item_id: &Uuid) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Incoming(r) if r.item_id == *item_id))
    }

    fn purge_incoming_files(&self, row: &IncomingRow) {
        remove_quiet(&self.part_path(&row.item_id));
        if row.state == IncomingState::Received {
            remove_quiet(&self.final_path(&row.item_id));
        }
    }

    /// Mark an incoming row failed and clear its data references. The part file is
    /// deleted by the caller only after the index save that records this (finding F5).
    fn fail_incoming(&mut self, index: usize, reason: IncomingFailReason, now_ms: u64) {
        let store = match &mut self.rows[index] {
            Row::Incoming(row) => row.store.take(),
            Row::Outgoing(_) => None,
        };
        if let Some(store) = store
            && reason != IncomingFailReason::Stalled
        {
            self.push_incoming_store_delete(store, now_ms);
        }
        if let Row::Incoming(row) = &mut self.rows[index] {
            row.key_sealed = None;
            row.received = Vec::new();
            row.state = IncomingState::Failed(reason);
            row.failed_at_ms = Some(now_ms);
            row.completed_ms = None;
            row.piece_ms = 0;
            row.uncommitted = 0;
        }
    }

    /// Run `change`, then save the index; on any failure restore rows and revision so
    /// memory and disk agree. The save is skipped when the change did not bump the revision.
    /// Part files with uncommitted pieces are synced first, and their counters cleared
    /// only after the save succeeds.
    fn commit<T>(&mut self, change: impl FnOnce(&mut Self) -> ItemResult<T>) -> ItemResult<T> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        match change(self) {
            Ok(value) => {
                if self.revision == saved_revision {
                    return Ok(value);
                }
                if let Err(error) = self.save_index() {
                    self.rows = saved_rows;
                    self.revision = saved_revision;
                    self.store_deletes = saved_store_deletes;
                    self.pending_file_deletes.clear();
                    return Err(error);
                }
                self.clear_uncommitted();
                self.pending_checkpoint = None;
                Ok(value)
            }
            Err(error) => {
                self.rows = saved_rows;
                self.revision = saved_revision;
                self.store_deletes = saved_store_deletes;
                self.pending_file_deletes.clear();
                Err(error)
            }
        }
    }

    fn clear_uncommitted(&mut self) {
        for row in &mut self.rows {
            if let Row::Incoming(r) = row {
                r.uncommitted = 0;
            }
        }
    }

    fn sync_pending_parts(&self) -> ItemResult<()> {
        for row in &self.rows {
            if let Row::Incoming(r) = row
                && r.uncommitted > 0
            {
                let file = OpenOptions::new()
                    .write(true)
                    .open(self.part_path(&r.item_id))
                    .map_err(ioerr)?;
                file.sync_all().map_err(ioerr)?;
            }
        }
        Ok(())
    }

    /// Flush batched piece writes: sync part files, save the index, clear the counters.
    /// On failure restore the checkpoint taken before the batch.
    fn flush_pending(&mut self) -> ItemResult<u64> {
        if self.pending_checkpoint.is_none()
            && !self
                .rows
                .iter()
                .any(|row| matches!(row, Row::Incoming(r) if r.uncommitted > 0))
        {
            return Ok(self.revision);
        }
        let checkpoint = self.pending_checkpoint.take();
        match self.save_index() {
            Ok(()) => {
                self.clear_uncommitted();
                Ok(self.revision)
            }
            Err(error) => {
                if let Some((rows, revision)) = checkpoint {
                    self.rows = rows;
                    self.revision = revision;
                    self.pending_file_deletes.clear();
                }
                Err(error)
            }
        }
    }

    fn failed_count(&self, sender: NodeId) -> usize {
        self.rows
            .iter()
            .filter(|row| {
                matches!(row, Row::Incoming(r) if r.sender == sender && matches!(r.state, IncomingState::Failed(_)))
            })
            .count()
    }

    /// Drop this sender's oldest failed incoming rows beyond the per-sender cap.
    fn prune_failed(&mut self, sender: NodeId) {
        while self.failed_count(sender) > MAX_FAILED_PER_SENDER {
            let Some(at) = self.rows.iter().position(|row| {
                matches!(row, Row::Incoming(r) if r.sender == sender && matches!(r.state, IncomingState::Failed(_)))
            }) else {
                break;
            };
            let row = match self.rows.remove(at) {
                Row::Incoming(r) => r,
                Row::Outgoing(_) => unreachable!(),
            };
            // Queue, do not delete yet: files go only after the next successful save.
            self.pending_file_deletes.push(self.part_path(&row.item_id));
            self.pending_file_deletes
                .push(self.final_path(&row.item_id));
        }
    }

    fn boot_now(&self) -> u64 {
        self.clock.now_ms().saturating_add(self.clock_test_extra_ms)
    }

    /// Trusted time now, without a wall reading: the anchored value plus boot time.
    fn current_trusted(&self) -> u64 {
        self.trusted
            .trusted_ms
            .saturating_add(self.boot_now().saturating_sub(self.anchor_boot_ms))
    }

    /// Count the time up to now, then let the wall reading `raw` be watched.
    /// Returns the trusted time, the only source of completed/failed stamps. A
    /// call that confirms a gap returns the time before it, so the reading that
    /// completes a watch never deletes anything itself.
    fn refresh_trusted(&mut self, raw: u64) -> u64 {
        let boot = self.boot_now();
        let now = self
            .trusted
            .trusted_ms
            .saturating_add(boot.saturating_sub(self.anchor_boot_ms));
        self.trusted.trusted_ms = now;
        self.anchor_boot_ms = boot;
        let Some((gap, since)) = self.trusted.observe(now, raw) else {
            return now;
        };
        let new_now = now.saturating_add(gap);
        let rows_before = self.rows.clone();
        self.trusted.trusted_ms = new_now;
        // Stamps from after the restart keep their age; older ones gain the gap.
        for row in &mut self.rows {
            if let Row::Incoming(r) = row {
                if r.piece_ms > since {
                    r.piece_ms = r.piece_ms.saturating_add(gap).min(new_now);
                }
                for stamp in [&mut r.completed_ms, &mut r.failed_at_ms] {
                    if let Some(value) = stamp
                        && *value > since
                    {
                        *value = value.saturating_add(gap).min(new_now);
                    }
                }
            }
        }
        // The gap and the moved stamps are saved together or not at all, so no
        // later rollback of rows can separate them.
        if self.save_index().is_ok() {
            self.clear_uncommitted();
            self.pending_checkpoint = None;
        } else {
            self.rows = rows_before;
            self.trusted.trusted_ms = now;
        }
        now
    }

    fn accept_incoming(&mut self, req: AcceptIncoming) -> ItemResult<AcceptOutcome> {
        validate_item_offer(
            req.item_id,
            req.kind,
            req.total_len,
            req.piece_size,
            req.piece_count,
            &req.hash,
            req.expiry_ms,
            &req.key,
            req.meta.photo().as_ref(),
            req.meta.voice().as_ref(),
            req.meta.duration_ms(),
            req.meta.codec(),
            req.store.as_ref(),
            req.meta.page().as_ref(),
        )
        .map_err(|_| ItemStoreError::TooLarge)?;
        // The sender's expiry may not claim an unlimited lifetime: at most 30 days for a
        // group item, 7 days one-to-one, from now (finding F6).
        pathweft_core::validate_item_offer_expiry(
            req.expiry_ms,
            req.created_ms,
            req.group_id.is_some(),
        )
        .map_err(|_| ItemStoreError::ExpiryOutOfRange)?;
        if self
            .deleted
            .iter()
            .any(|gone| gone.sender == req.sender && gone.item_id == req.item_id)
        {
            return Ok(AcceptOutcome::AlreadyKnown {
                revision: self.revision,
            });
        }
        // A stalled row of the same offer is started again in its place.
        let mut again = false;
        if let Some(index) = self.incoming_index(&req.item_id) {
            let same = matches!(&self.rows[index], Row::Incoming(r) if r.sender == req.sender);
            again = same
                && matches!(&self.rows[index], Row::Incoming(r)
                    if r.state == IncomingState::Failed(IncomingFailReason::Stalled));
            if same && !again {
                return Ok(AcceptOutcome::AlreadyKnown {
                    revision: self.revision,
                });
            }
            if !same {
                return Err(ItemStoreError::Invalid(
                    "item id already held for another sender",
                ));
            }
        }
        // Hard row cap: at the cap, refuse with no new row (the index must always fit).
        if !again && self.rows.len() >= MAX_ROWS {
            return Ok(AcceptOutcome::RefusedFull {
                revision: self.revision,
            });
        }
        let held = |row: &Row| match row {
            Row::Incoming(r) if r.state.is_incomplete() => Some((r.sender, r.piece_ms, r.item_id)),
            _ => None,
        };
        let places: Vec<(NodeId, u64, Uuid)> = self.rows.iter().filter_map(held).collect();
        let own = places.iter().filter(|(who, ..)| *who == req.sender).count();
        let sender_full = own >= self.limits.max_incomplete_per_sender;
        // Whose place to take: this sender's own when it is over its share.
        let quiet = if sender_full || places.len() >= self.limits.max_incomplete_total {
            let now = self.current_trusted();
            let oldest = places
                .iter()
                .filter(|(who, at, _)| {
                    (!sender_full || *who == req.sender) && now >= at.saturating_add(PLACE_KEPT_MS)
                })
                .min_by_key(|(_, at, _)| *at);
            let Some(&(sender, _, item_id)) = oldest else {
                return Ok(AcceptOutcome::Busy {
                    revision: self.revision,
                });
            };
            Some((sender, item_id))
        } else {
            None
        };
        let chat = chat_key(req.group_id, req.sender);
        // Projected with the per-row minimum (finding F3): a tiny item still counts
        // MIN_ROW_SPACE against both limits, exactly as it will once stored.
        let projected = u64::from(req.total_len).max(MIN_ROW_SPACE);
        let skip = if again { Some(req.item_id) } else { None };
        let caption_bytes = caption_json_bytes(req.meta.caption());
        let caption_full = caption_bytes > 0
            && (caption_used(&self.rows, skip).saturating_add(caption_bytes) > CAPTION_TOTAL_MAX
                || chat_caption_used(&self.rows, chat, skip).saturating_add(caption_bytes)
                    > CAPTION_CHAT_MAX);
        let full = space_used(&self.rows).saturating_add(projected) > self.limits.max_bytes_total
            || chat_used(&self.rows, chat).saturating_add(projected)
                > self.limits.max_bytes_per_chat
            || caption_full;
        if full {
            // Keep a failed row for the bubble only while this sender has few: past the
            // per-sender failed cap a refusal adds no row at all, so refusals cannot fill
            // the index.
            if again || self.failed_count(req.sender) >= MAX_FAILED_PER_SENDER {
                return Ok(AcceptOutcome::RefusedFull {
                    revision: self.revision,
                });
            }
            // The placeholder is a new row too: never let its caption break the budgets.
            let mut failed_meta = req.meta.clone();
            if caption_bytes > 0
                && (caption_used(&self.rows, None).saturating_add(caption_bytes)
                    > CAPTION_TOTAL_MAX
                    || chat_caption_used(&self.rows, chat, None).saturating_add(caption_bytes)
                        > CAPTION_CHAT_MAX)
                && let StoredMeta::Photo { caption, .. } = &mut failed_meta
            {
                *caption = None;
            }
            let stamp = self.refresh_trusted(req.created_ms);
            let revision = self.commit(|this| {
                this.rows.push(Row::Incoming(IncomingRow {
                    item_id: req.item_id,
                    sender: req.sender,
                    group_id: req.group_id,
                    kind: req.kind,
                    meta: failed_meta,
                    total_len: req.total_len,
                    piece_size: req.piece_size,
                    piece_count: req.piece_count,
                    hash: req.hash,
                    expiry_ms: req.expiry_ms,
                    created_ms: req.created_ms,
                    sent_at_ms: req.sent_at_ms,
                    key_sealed: None,
                    received: Vec::new(),
                    state: IncomingState::Failed(IncomingFailReason::SpaceFull),
                    completed_ms: None,
                    failed_at_ms: Some(stamp),
                    piece_ms: 0,
                    progress_reported: 0,
                    uncommitted: 0,
                    store: None,
                    store_places: 0,
                    store_received: false,
                    dropped: false,
                }));
                this.prune_failed(req.sender);
                this.bump();
                Ok(this.revision)
            })?;
            return Ok(AcceptOutcome::RefusedFull { revision });
        }
        let key_sealed = self.seal_key(&req.item_id, &req.key)?;
        let trusted = self.current_trusted();
        // Every accepted incomplete row has its (possibly empty) part file from now on,
        // so a missing part at startup always means the item was deleted, never a fresh row.
        let part_path = self.part_path(&req.item_id);
        let had_part = part_path.exists();
        let part = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&part_path)
            .map_err(ioerr)?;
        part.sync_all().map_err(ioerr)?;
        drop(part);
        if !had_part {
            sync_dir(&self.dir);
        }
        let revision = match self.commit(|this| {
            if again {
                this.rows
                    .retain(|row| !matches!(row, Row::Incoming(r) if r.item_id == req.item_id));
            }
            if let Some(place) = req.store {
                this.store_deletes
                    .retain(|delete| delete.object_id != place.object_id);
            }
            if let Some((sender, item_id)) = quiet
                && let Some(at) = this.incoming_index(&item_id)
            {
                this.fail_incoming(at, IncomingFailReason::Stalled, trusted);
                this.prune_failed(sender);
            }
            this.rows.push(Row::Incoming(IncomingRow {
                item_id: req.item_id,
                sender: req.sender,
                group_id: req.group_id,
                kind: req.kind,
                meta: req.meta.clone(),
                total_len: req.total_len,
                piece_size: req.piece_size,
                piece_count: req.piece_count,
                hash: req.hash,
                expiry_ms: req.expiry_ms,
                created_ms: req.created_ms,
                sent_at_ms: req.sent_at_ms,
                key_sealed: Some(key_sealed.clone()),
                received: Vec::new(),
                state: IncomingState::Receiving,
                completed_ms: None,
                failed_at_ms: None,
                piece_ms: trusted,
                progress_reported: 0,
                uncommitted: 0,
                store: req.store.map(|place| IncomingStoreRef {
                    object_id: place.object_id,
                    delete_token: place.delete_token,
                    next_ms: 0,
                    last_ms: 0,
                    attempts: 0,
                    bad_tries: 0,
                    downloading: false,
                }),
                store_places: u8::from(req.store.is_some()),
                store_received: false,
                dropped: false,
            }));
            this.bump();
            Ok(this.revision)
        }) {
            Ok(revision) => revision,
            Err(error) => {
                remove_quiet(&part_path);
                return Err(error);
            }
        };
        if let Some((_, item_id)) = quiet {
            remove_quiet(&self.part_path(&item_id));
        }
        Ok(AcceptOutcome::Accepted { revision })
    }

    fn write_piece(&mut self, item_id: Uuid, index: u32, sealed: &[u8]) -> ItemResult<u64> {
        self.write_piece_checked(item_id, index, sealed, None)
    }

    fn write_piece_store(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        index: u32,
        sealed: &[u8],
    ) -> ItemResult<u64> {
        self.write_piece_checked(item_id, index, sealed, Some(object_id))
    }

    fn write_piece_checked(
        &mut self,
        item_id: Uuid,
        index: u32,
        sealed: &[u8],
        expected_object: Option<[u8; 16]>,
    ) -> ItemResult<u64> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let (key_sealed, total_len, _piece_size, piece_count, hash, already) = match &self.rows[at]
        {
            Row::Incoming(r) if r.state.is_incomplete() => {
                if let Some(object_id) = expected_object
                    && r.store.is_none_or(|store| store.object_id != object_id)
                {
                    return Err(ItemStoreError::NotReady);
                }
                (
                    r.key_sealed.clone().ok_or(ItemStoreError::NotReady)?,
                    r.total_len,
                    r.piece_size,
                    r.piece_count,
                    r.hash,
                    r.received
                        .iter()
                        .any(|range| range.start <= index && index < range.end),
                )
            }
            _ => return Err(ItemStoreError::NotReady),
        };
        let key = self.open_key(&item_id, &key_sealed)?;
        // Authenticate before anything reaches disk: a bad piece is never reported as held.
        // A repeated piece is answered from the index alone (after the same state checks
        // and this authentication): no disk work at all.
        open_item_piece(&key, &item_id, index, piece_count, total_len, &hash, sealed)
            .map_err(|_| ItemStoreError::InvalidPiece)?;
        if already {
            return Ok(self.revision);
        }
        if self.pending_checkpoint.is_none() {
            self.pending_checkpoint = Some((self.rows.clone(), self.revision));
        }
        let path = self.part_path(&item_id);
        let created_part = !path.exists();
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)
                .map_err(ioerr)?;
            file.seek(SeekFrom::Start(
                u64::from(index) * u64::from(pathweft_core::MAX_ITEM_PIECE_BYTES as u32),
            ))
            .map_err(ioerr)?;
            file.write_all(sealed).map_err(ioerr)?;
            // A new part file's directory entry is synced now, so the file itself
            // survives a crash even before its first data sync with a batched save.
            if created_part {
                file.sync_all().map_err(ioerr)?;
                sync_dir(&self.dir);
            }
            // No data sync yet: the part file is synced with the batched index save below (or
            // on flush/completion). A crash before that save simply re-asks for the piece.
        }
        #[cfg(test)]
        if fail_before_index_save_armed(&item_id) {
            return Err(ItemStoreError::Io(
                "simulated crash after piece write, before index save".into(),
            ));
        }
        let trusted = self.current_trusted();
        let (stepped, due) = if let Row::Incoming(row) = &mut self.rows[at] {
            row.piece_ms = trusted;
            merge_range(&mut row.received, index);
            row.uncommitted += 1;
            let done = received_count(&row.received);
            let total = u32::from(row.piece_count);
            (
                Self::note_progress_value(&mut row.progress_reported, done, total),
                row.uncommitted >= PIECES_PER_INDEX_SAVE || done == total,
            )
        } else {
            (false, false)
        };
        if stepped {
            self.bump();
        }
        if due {
            // Sync the part file, then save: only then are these pieces durable.
            self.flush_pending()?;
        }
        Ok(self.revision)
    }

    fn complete_incoming(&mut self, item_id: Uuid, now_ms: u64) -> ItemResult<u64> {
        self.complete_incoming_impl(item_id, now_ms, false, None)
    }

    fn complete_incoming_store(
        &mut self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.complete_incoming_impl(item_id, now_ms, true, Some(object_id))
    }

    fn complete_incoming_impl(
        &mut self,
        item_id: Uuid,
        now_ms: u64,
        store_bad_keeps_row: bool,
        expected_object: Option<[u8; 16]>,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let (key_sealed, total_len, piece_count, hash) = match &self.rows[at] {
            Row::Incoming(r) if r.state.is_incomplete() => {
                if let Some(object_id) = expected_object
                    && r.store.is_none_or(|store| store.object_id != object_id)
                {
                    return Err(ItemStoreError::NotReady);
                }
                if received_count(&r.received) != u32::from(r.piece_count) {
                    return Err(ItemStoreError::NotReady);
                }
                (
                    r.key_sealed.clone().ok_or(ItemStoreError::NotReady)?,
                    r.total_len,
                    r.piece_count,
                    r.hash,
                )
            }
            _ => return Err(ItemStoreError::NotReady),
        };
        let key = self.open_key(&item_id, &key_sealed)?;
        // Completion syncs the part file first: every piece must be durable before the
        // plaintext is assembled from it.
        {
            let file = OpenOptions::new()
                .write(true)
                .open(self.part_path(&item_id))
                .map_err(ioerr)?;
            file.sync_all().map_err(ioerr)?;
        }
        let part = fs::read(self.part_path(&item_id)).map_err(ioerr)?;
        let mut plain = Vec::with_capacity(total_len as usize);
        let mut bad_piece = false;
        for index in 0..u32::from(piece_count) {
            let Some(want) =
                expected_piece_len(total_len, piece_size_of(&self.rows, at), piece_count, index)
            else {
                bad_piece = true;
                break;
            };
            let want = want + pathweft_core::ITEM_PIECE_TAG_BYTES;
            let start = index as usize * pathweft_core::MAX_ITEM_PIECE_BYTES;
            if part.len() < start + want {
                return Err(ItemStoreError::NotReady);
            }
            match open_item_piece(
                &key,
                &item_id,
                index,
                piece_count,
                total_len,
                &hash,
                &part[start..start + want],
            ) {
                Ok(piece) => plain.extend_from_slice(&piece),
                Err(_) => {
                    bad_piece = true;
                    break;
                }
            }
        }
        // A photo is shown by a decoder, so it must be what the sender's own check
        // lets through: the preview and the picture, each a plain JPEG.
        let plain_photo = match &self.rows[at] {
            Row::Incoming(r) if matches!(r.meta, StoredMeta::Photo { .. }) => {
                let split = r.meta.thumbnail_len() as usize;
                plain
                    .split_at_checked(split)
                    .is_some_and(|(thumb, data)| jpeg_markers_ok(thumb) && jpeg_markers_ok(data))
            }
            _ => true,
        };
        if bad_piece
            || plain.len() != total_len as usize
            || item_hash(&plain) != hash
            || !plain_photo
        {
            let now = self.refresh_trusted(now_ms);
            if store_bad_keeps_row {
                // Wrong bytes from the store: keep the row, its key and its place so the
                // second try can fetch it again; start its pieces over.
                if let Row::Incoming(row) = &mut self.rows[at] {
                    row.received.clear();
                    row.uncommitted = 0;
                    row.progress_reported = 0;
                }
            } else {
                self.fail_incoming(at, IncomingFailReason::Broken, now);
            }
            self.bump();
            match self.save_index() {
                Ok(()) => remove_quiet(&self.part_path(&item_id)),
                Err(_) => {
                    self.rows = saved_rows;
                    self.revision = saved_revision;
                    self.store_deletes = saved_store_deletes;
                }
            }
            return Err(ItemStoreError::HashMismatch);
        }
        let sealed_final = self
            .identity
            .seal_at_rest(&final_label(&item_id), &plain)
            .map_err(|_| ItemStoreError::Io("sealing final item failed".into()))?;
        write_file_atomic(&self.final_path(&item_id), &sealed_final)
            .map_err(|e| ItemStoreError::Io(format!("{e:#}")))?;
        let completed_at = self.refresh_trusted(now_ms);
        let moved_store = match &mut self.rows[at] {
            Row::Incoming(row) => {
                row.key_sealed = None;
                row.state = IncomingState::Received;
                row.completed_ms = Some(completed_at);
                row.failed_at_ms = None;
                row.piece_ms = 0;
                row.uncommitted = 0;
                row.store_received = expected_object.is_some();
                row.store.take()
            }
            Row::Outgoing(_) => None,
        };
        if let Some(store) = moved_store {
            self.push_incoming_store_delete(store, completed_at);
        }
        self.bump();
        // Save the index as received (key removed) FIRST; only then delete the part file.
        // A crash between the two leaves a stray part file next to a received row, which
        // startup cleanup removes, and the sealed final file already holds the item.
        if let Err(error) = self.save_index() {
            self.rows = saved_rows;
            self.revision = saved_revision;
            self.store_deletes = saved_store_deletes;
            self.pending_file_deletes.clear();
            return Err(error);
        }
        self.pending_checkpoint = None;
        #[cfg(test)]
        if fail_after_complete_save_armed(&item_id) {
            return Err(ItemStoreError::Io(
                "simulated crash after received index save, before part deletion".into(),
            ));
        }
        remove_quiet(&self.part_path(&item_id));
        Ok(self.revision)
    }

    fn read_final(&self, id: &Uuid) -> ItemResult<Zeroizing<Vec<u8>>> {
        let sealed = fs::read(self.final_path(id)).map_err(ioerr)?;
        self.identity
            .open_at_rest(&final_label(id), &sealed)
            .map_err(|_| ItemStoreError::Io("final item failed authentication".into()))
    }

    fn add_outgoing(&mut self, req: AddOutgoing) -> ItemResult<u64> {
        if req.recipients.is_empty() {
            return Err(ItemStoreError::Invalid("outgoing item needs a recipient"));
        }
        let total_len = req.item.len() as u32;
        let piece_count = u16::try_from(req.item.len().div_ceil(pathweft_core::ITEM_PIECE_BYTES))
            .map_err(|_| ItemStoreError::TooLarge)?;
        let hash = item_hash(&req.item);
        for recip in &req.recipients {
            validate_item_offer(
                recip.wire_item_id,
                req.kind,
                total_len,
                pathweft_core::ITEM_PIECE_BYTES as u32,
                piece_count,
                &hash,
                req.expiry_ms,
                &recip.key,
                req.meta.photo().as_ref(),
                req.meta.voice().as_ref(),
                req.meta.duration_ms(),
                req.meta.codec(),
                None,
                req.meta.page().as_ref(),
            )
            .map_err(|_| ItemStoreError::TooLarge)?;
        }
        if self
            .rows
            .iter()
            .any(|row| matches!(row, Row::Outgoing(r) if r.logical_id == req.logical_id))
        {
            return Err(ItemStoreError::Invalid("duplicate own item id"));
        }
        if self.rows.len().saturating_add(req.recipients.len()) > MAX_ROWS {
            return Err(ItemStoreError::SpaceFull);
        }
        if !req.meta.is_visit() && waiting_to_send(&self.rows) >= self.limits.max_waiting_to_send {
            return Err(ItemStoreError::QueueFull);
        }
        let chat = match req.group_id {
            Some(group) => ChatKey::Group(group),
            None => ChatKey::Peer(req.recipients[0].recipient),
        };
        // Projected row weights: each recipient row counts at least MIN_ROW_SPACE,
        // and the shared total_len split across recipients (see row_weight).
        let share = u64::from(total_len).div_ceil(req.recipients.len() as u64);
        let projected = (share.max(MIN_ROW_SPACE)).saturating_mul(req.recipients.len() as u64);
        // A group item writes its caption once per recipient row; captions have their own
        // total and per-chat budgets (saved-JSON bytes), refusing like a full photo space.
        let caption_each = caption_json_bytes(req.meta.caption());
        let caption_added = caption_each.saturating_mul(req.recipients.len() as u64);
        let caption_full = caption_added > 0
            && (caption_used(&self.rows, None).saturating_add(caption_added) > CAPTION_TOTAL_MAX
                || chat_caption_used(&self.rows, chat, None).saturating_add(caption_added)
                    > CAPTION_CHAT_MAX);
        if space_used(&self.rows).saturating_add(projected) > self.limits.max_bytes_total
            || chat_used(&self.rows, chat).saturating_add(projected)
                > self.limits.max_bytes_per_chat
            || caption_full
        {
            return Err(ItemStoreError::SpaceFull);
        }
        let sealed_final = self
            .identity
            .seal_at_rest(&final_label(&req.logical_id), &req.item)
            .map_err(|_| ItemStoreError::Io("sealing final item failed".into()))?;
        write_file_atomic(&self.final_path(&req.logical_id), &sealed_final)
            .map_err(|e| ItemStoreError::Io(format!("{e:#}")))?;
        let mut new_rows = Vec::new();
        let mut fail: Option<ItemStoreError> = None;
        for recip in &req.recipients {
            match self.seal_key(&recip.wire_item_id, &recip.key) {
                Ok(key_sealed) => new_rows.push(Row::Outgoing(OutgoingRow {
                    logical_id: req.logical_id,
                    wire_item_id: recip.wire_item_id,
                    recipient: recip.recipient,
                    group_id: req.group_id,
                    kind: req.kind,
                    meta: req.meta.clone(),
                    total_len,
                    piece_size: pathweft_core::ITEM_PIECE_BYTES as u32,
                    piece_count,
                    hash,
                    expiry_ms: req.expiry_ms,
                    created_ms: req.created_ms,
                    key_sealed: Some(key_sealed),
                    state: OutgoingState::Waiting,
                    pieces_sent: 0,
                    progress_reported: 0,
                    store: None,
                    dropped: false,
                    ahead: req.ahead && req.meta.is_visit(),
                })),
                Err(error) => {
                    fail = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = fail {
            remove_quiet(&self.final_path(&req.logical_id));
            return Err(error);
        }
        let logical_id = req.logical_id;
        match self.commit(|this| {
            this.rows.extend(new_rows);
            this.bump();
            Ok(this.revision)
        }) {
            Ok(revision) => Ok(revision),
            Err(error) => {
                remove_quiet(&self.final_path(&logical_id));
                Err(error)
            }
        }
    }

    fn outgoing_piece(&self, wire_item_id: Uuid, index: u32) -> ItemResult<Vec<u8>> {
        let row = self
            .rows
            .iter()
            .find_map(|row| match row {
                Row::Outgoing(r)
                    if r.wire_item_id == wire_item_id && r.state.is_waiting() && !r.dropped =>
                {
                    Some(r)
                }
                _ => None,
            })
            .ok_or(ItemStoreError::NotFound)?;
        let key = self.open_key(
            &wire_item_id,
            row.key_sealed.as_ref().ok_or(ItemStoreError::NotReady)?,
        )?;
        let plain = self.read_final(&row.logical_id)?;
        let start = index as usize * row.piece_size as usize;
        let want = expected_piece_len(row.total_len, row.piece_size, row.piece_count, index)
            .ok_or(ItemStoreError::InvalidPiece)?;
        if plain.len() < start + want {
            return Err(ItemStoreError::NotReady);
        }
        seal_item_piece(
            &key,
            &wire_item_id,
            index,
            row.piece_count,
            row.total_len,
            &row.hash,
            &plain[start..start + want],
        )
        .map_err(|_| ItemStoreError::InvalidPiece)
    }

    fn retry_outgoing(
        &mut self,
        logical_id: Uuid,
        retries: Vec<(NodeId, Uuid, [u8; 32])>,
        expiry_ms: u64,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let mut changed = false;
        let mut any = false;
        for (recipient, new_wire_id, new_key) in &retries {
            let mut eligible = false;
            for row in &mut self.rows {
                if let Row::Outgoing(r) = row
                    && r.logical_id == logical_id
                    && r.recipient == *recipient
                    && matches!(r.state, OutgoingState::Failed(_))
                    && !r.dropped
                {
                    eligible = true;
                    any = true;
                }
            }
            if !eligible {
                continue;
            }
            // A retry always makes a new wire id and key; the ended key was already deleted.
            let sealed = self.seal_key(new_wire_id, new_key)?;
            for row in &mut self.rows {
                if let Row::Outgoing(r) = row
                    && r.logical_id == logical_id
                    && r.recipient == *recipient
                    && matches!(r.state, OutgoingState::Failed(_))
                    && !r.dropped
                {
                    r.wire_item_id = *new_wire_id;
                    r.key_sealed = Some(sealed.clone());
                    r.state = OutgoingState::Waiting;
                    r.pieces_sent = 0;
                    r.progress_reported = 0;
                    r.expiry_ms = expiry_ms;
                    r.store = None;
                    changed = true;
                }
            }
        }
        if !any {
            return Err(ItemStoreError::NotRetryable);
        }
        if changed {
            self.bump();
            if let Err(error) = self.save_index() {
                self.rows = saved_rows;
                self.revision = saved_revision;
                return Err(error);
            }
            self.clear_uncommitted();
            self.pending_checkpoint = None;
        }
        Ok(self.revision)
    }

    fn mark_outgoing(
        &mut self,
        logical_id: Uuid,
        recipient: NodeId,
        state: OutgoingState,
        pieces_sent: Option<u32>,
    ) -> ItemResult<u64> {
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_store_deletes = self.store_deletes.clone();
        let mut found = false;
        let mut changed = false;
        let mut pending: Vec<StoreRef> = Vec::new();
        let mut remove_visits: Vec<usize> = Vec::new();
        for (index, row) in self.rows.iter_mut().enumerate() {
            if let Row::Outgoing(r) = row
                && r.logical_id == logical_id
                && r.recipient == recipient
            {
                found = true;
                if r.dropped {
                    // A dropped page row keeps its ended state; a late piece or answer
                    // must not bring it back to waiting.
                    continue;
                }
                if r.meta.is_visit() && state.is_ended() {
                    // A visit row never stays on the author's phone once it ended.
                    r.key_sealed = None;
                    if let Some(store) = r.store.take() {
                        pending.push(store);
                    }
                    remove_visits.push(index);
                    changed = true;
                    continue;
                }
                if r.state != state {
                    changed = true;
                }
                r.state = state;
                if let Some(sent) = pieces_sent {
                    r.pieces_sent = sent;
                    let total = u32::from(r.piece_count);
                    if Self::note_progress_value(&mut r.progress_reported, sent, total) {
                        changed = true;
                    }
                }
                if state.is_ended() {
                    // Both sides delete the key when an item ends (design section 6).
                    r.key_sealed = None;
                    if let Some(store) = r.store.take() {
                        pending.push(store);
                        changed = true;
                    }
                }
            }
        }
        if !found {
            return Err(ItemStoreError::NotFound);
        }
        for index in remove_visits.into_iter().rev() {
            self.rows.remove(index);
        }
        if !pending.is_empty() {
            let now = self.current_trusted();
            for store in pending {
                self.push_store_delete(store, now);
            }
        }
        if changed {
            self.bump();
            if let Err(error) = self.save_index() {
                self.rows = saved_rows;
                self.revision = saved_revision;
                self.store_deletes = saved_store_deletes;
                return Err(error);
            }
            self.clear_uncommitted();
            self.pending_checkpoint = None;
            if !self
                .rows
                .iter()
                .any(|row| matches!(row, Row::Outgoing(r) if r.logical_id == logical_id))
            {
                remove_quiet(&self.final_path(&logical_id));
            }
        }
        Ok(self.revision)
    }

    fn fail_page_incoming_impl(
        &mut self,
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
    ) -> ItemResult<u64> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        let sender = match &self.rows[at] {
            Row::Incoming(r) if r.kind == ItemKind::Page => r.sender,
            _ => return Err(ItemStoreError::NotReady),
        };
        let now = self.refresh_trusted(now_ms);
        let revision = self.commit(|this| {
            this.fail_incoming(at, reason, now);
            this.prune_failed(sender);
            this.bump();
            Ok(this.revision)
        })?;
        remove_quiet(&self.part_path(&item_id));
        remove_quiet(&self.final_path(&item_id));
        Ok(revision)
    }

    /// Drop the sealed item bytes of page rows matching `key` (and `label`, when given)
    /// whose page version is below `before_version` (all versions when `None`). Rows keep
    /// their state for completed/sent items, waiting outgoing rows are cancelled, space
    /// falls to the small row weight and the item files are removed after the save.
    fn purge_page_items(
        &mut self,
        key: PageKey,
        label: Option<PageLabel>,
        before_version: Option<u64>,
        now_ms: u64,
    ) -> ItemResult<u64> {
        let mut changed = false;
        let mut store_deletes: Vec<(StoreRef, u64)> = Vec::new();
        let mut incoming_deletes: Vec<(IncomingStoreRef, u64)> = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        let mut logicals: HashSet<Uuid> = HashSet::new();
        let trusted = self.current_trusted();
        let failed_at = if now_ms == 0 { trusted } else { now_ms };
        let match_row = |meta: &StoredMeta| -> Option<u64> {
            match meta {
                StoredMeta::Page {
                    page_key,
                    label: row_label,
                    version,
                    ..
                } if *page_key == key
                    && label.as_ref().is_none_or(|want| want == row_label)
                    && before_version.is_none_or(|limit| *version < limit) =>
                {
                    Some(*version)
                }
                _ => None,
            }
        };
        let row_count = self.rows.len();
        for index in 0..row_count {
            let is_page = match &self.rows[index] {
                Row::Outgoing(r) => !r.dropped && match_row(&r.meta).is_some(),
                Row::Incoming(r) => !r.dropped && match_row(&r.meta).is_some(),
            };
            if !is_page {
                continue;
            }
            changed = true;
            let page_paths = match &self.rows[index] {
                Row::Incoming(r) => Some((self.part_path(&r.item_id), self.final_path(&r.item_id))),
                Row::Outgoing(_) => None,
            };
            match &mut self.rows[index] {
                Row::Outgoing(r) => {
                    if r.state.is_waiting() {
                        r.state = OutgoingState::Failed(OutgoingFailReason::Refused);
                        r.key_sealed = None;
                        if let Some(store) = r.store.take() {
                            store_deletes.push((store, trusted));
                        }
                    }
                    r.dropped = true;
                    logicals.insert(r.logical_id);
                }
                Row::Incoming(r) => {
                    if let Some(store) = r.store.take() {
                        incoming_deletes.push((store, trusted));
                    }
                    r.dropped = true;
                    if r.state.is_incomplete() {
                        r.state = IncomingState::Failed(IncomingFailReason::Broken);
                        r.failed_at_ms = Some(failed_at);
                        r.completed_ms = None;
                        r.piece_ms = 0;
                        r.key_sealed = None;
                        r.received.clear();
                        r.uncommitted = 0;
                        if let Some((part, _)) = &page_paths {
                            files.push(part.clone());
                        }
                    }
                    if let Some((_, final_path)) = &page_paths {
                        files.push(final_path.clone());
                    }
                }
            }
        }
        if !changed {
            return Ok(self.revision);
        }
        for (store, at) in store_deletes {
            self.push_store_delete(store, at);
        }
        for (store, at) in incoming_deletes {
            self.push_incoming_store_delete(store, at);
        }
        let revision = self.commit(|this| {
            this.rows
                .retain(|row| !matches!(row, Row::Outgoing(r) if r.meta.is_visit() && r.dropped));
            this.bump();
            Ok(this.revision)
        })?;
        for logical in logicals {
            let still_live = self.rows.iter().any(
                |row| matches!(row, Row::Outgoing(r) if r.logical_id == logical && !r.dropped),
            );
            if !still_live {
                files.push(self.final_path(&logical));
            }
        }
        for path in files {
            remove_quiet(&path);
        }
        Ok(revision)
    }

    fn cancel_outgoing_visit_row(
        &mut self,
        index: usize,
        store_deletes: &mut Vec<StoreRef>,
    ) -> bool {
        let Row::Outgoing(r) = &mut self.rows[index] else {
            return false;
        };
        if !r.meta.is_visit()
            || r.dropped
            || (r.state != OutgoingState::Waiting && r.state != OutgoingState::Sending)
        {
            return false;
        }
        r.state = OutgoingState::Failed(OutgoingFailReason::Refused);
        r.key_sealed = None;
        if let Some(store) = r.store.take() {
            store_deletes.push(store);
        }
        r.dropped = true;
        true
    }

    fn finish_visit_cancel(
        &mut self,
        mut logicals: HashSet<Uuid>,
        store_deletes: Vec<StoreRef>,
    ) -> ItemResult<u64> {
        let trusted = self.current_trusted();
        for row in &self.rows {
            if let Row::Outgoing(r) = row
                && r.meta.is_visit()
                && (r.dropped || r.state.is_ended())
            {
                logicals.insert(r.logical_id);
            }
        }
        for store in store_deletes {
            self.push_store_delete(store, trusted);
        }
        let revision = self.commit(|this| {
            this.rows.retain(|row| {
                !matches!(row, Row::Outgoing(r) if r.meta.is_visit() && (r.dropped || r.state.is_ended()))
            });
            this.bump();
            Ok(this.revision)
        })?;
        for logical in logicals {
            let still_live = self.rows.iter().any(
                |row| matches!(row, Row::Outgoing(r) if r.logical_id == logical && !r.dropped),
            );
            if !still_live {
                remove_quiet(&self.final_path(&logical));
            }
        }
        Ok(revision)
    }

    /// Make room for a visit page item to `contact`: one visit item per contact (an ask for
    /// another page replaces the running one; the same page and version simply goes on), and
    /// at most eight running in all (the oldest without progress goes).
    fn prepare_visit_send(
        &mut self,
        contact: NodeId,
        key: PageKey,
        label: PageLabel,
        version: u64,
        ahead: bool,
    ) -> ItemResult<bool> {
        let mut store_deletes: Vec<StoreRef> = Vec::new();
        let mut logicals: HashSet<Uuid> = HashSet::new();
        let mut same_running = false;
        let mut clear_ahead: Option<usize> = None;
        for index in 0..self.rows.len() {
            let Row::Outgoing(r) = &self.rows[index] else {
                continue;
            };
            if !visit_running(r) || r.recipient != contact {
                continue;
            }
            let same = matches!(
                &r.meta,
                StoredMeta::Page {
                    page_key,
                    label: row_label,
                    version: row_version,
                    ..
                } if *page_key == key && *row_label == label && *row_version == version
            );
            if same && !same_running {
                same_running = true;
                if !ahead && r.ahead {
                    clear_ahead = Some(index);
                }
                continue;
            }
            let logical = r.logical_id;
            if self.cancel_outgoing_visit_row(index, &mut store_deletes) {
                logicals.insert(logical);
            }
        }
        if same_running {
            if let Some(index) = clear_ahead {
                // An ordinary tap for the same page turns the running ahead item ordinary.
                self.commit(|this| {
                    if let Row::Outgoing(r) = &mut this.rows[index] {
                        r.ahead = false;
                    }
                    this.bump();
                    Ok(())
                })?;
            }
            if !logicals.is_empty() {
                self.finish_visit_cancel(logicals, store_deletes)?;
            }
            return Ok(false);
        }
        if ahead {
            // An ahead item never pushes out another visit item: with eight running, only the
            // list goes.
            let running = self
                .rows
                .iter()
                .filter(|row| matches!(row, Row::Outgoing(r) if visit_running(r)))
                .count();
            if running >= MAX_VISIT_ITEMS_TOTAL {
                if !logicals.is_empty() {
                    self.finish_visit_cancel(logicals, store_deletes)?;
                }
                return Ok(false);
            }
        }
        loop {
            let mut waiting: Vec<(u64, u32, Uuid, usize)> = Vec::new();
            let mut count = 0u32;
            for (index, row) in self.rows.iter().enumerate() {
                let Row::Outgoing(r) = row else {
                    continue;
                };
                if visit_running(r) {
                    count += 1;
                    waiting.push((r.created_ms, r.pieces_sent, r.logical_id, index));
                }
            }
            if count < MAX_VISIT_ITEMS_TOTAL as u32 {
                break;
            }
            // Oldest without progress first; if every one has progress, the oldest still goes.
            waiting.sort_by_key(|(created, progress, logical, _)| {
                (*progress != 0, *created, *logical)
            });
            let Some(&(_, _, logical, index)) = waiting.first() else {
                break;
            };
            if self.cancel_outgoing_visit_row(index, &mut store_deletes) {
                logicals.insert(logical);
            } else {
                break;
            }
        }
        if !logicals.is_empty() {
            self.finish_visit_cancel(logicals, store_deletes)?;
        }
        Ok(true)
    }

    fn cancel_visit_page(&mut self, key: PageKey, label: PageLabel) -> ItemResult<u64> {
        let mut store_deletes: Vec<StoreRef> = Vec::new();
        let mut logicals: HashSet<Uuid> = HashSet::new();
        for index in 0..self.rows.len() {
            let Row::Outgoing(r) = &self.rows[index] else {
                continue;
            };
            if !visit_running(r)
                || !matches!(
                    &r.meta,
                    StoredMeta::Page {
                        page_key,
                        label: row_label,
                        ..
                    } if *page_key == key && *row_label == label
                )
            {
                continue;
            }
            let logical = r.logical_id;
            if self.cancel_outgoing_visit_row(index, &mut store_deletes) {
                logicals.insert(logical);
            }
        }
        if logicals.is_empty() {
            return Ok(self.revision);
        }
        self.finish_visit_cancel(logicals, store_deletes)
    }

    /// Cancel outgoing page rows older than `new_version` that are still waiting to go out
    /// (on an update or take-down by the author), dropping their bytes and deleting their
    /// copies in the internet store.
    fn cancel_older_page_items(
        &mut self,
        key: PageKey,
        label: PageLabel,
        new_version: u64,
        now_ms: u64,
    ) -> ItemResult<u64> {
        let trusted = self.current_trusted();
        let _ = now_ms;
        let mut changed = false;
        let mut store_deletes: Vec<StoreRef> = Vec::new();
        let mut logicals: HashSet<Uuid> = HashSet::new();
        for row in &mut self.rows {
            let Row::Outgoing(r) = row else {
                continue;
            };
            if r.dropped || r.state != OutgoingState::Waiting && r.state != OutgoingState::Sending {
                continue;
            }
            let matches = matches!(
                &r.meta,
                StoredMeta::Page {
                    page_key,
                    label: row_label,
                    version,
                    ..
                } if *page_key == key && *row_label == label && *version < new_version
            );
            if !matches {
                continue;
            }
            r.state = OutgoingState::Failed(OutgoingFailReason::Refused);
            r.key_sealed = None;
            if let Some(store) = r.store.take() {
                store_deletes.push(store);
            }
            r.dropped = true;
            logicals.insert(r.logical_id);
            changed = true;
        }
        if !changed {
            return Ok(self.revision);
        }
        for store in store_deletes {
            self.push_store_delete(store, trusted);
        }
        let revision = self.commit(|this| {
            this.rows
                .retain(|row| !matches!(row, Row::Outgoing(r) if r.meta.is_visit() && r.dropped));
            this.bump();
            Ok(this.revision)
        })?;
        for logical in logicals {
            let still_live = self.rows.iter().any(
                |row| matches!(row, Row::Outgoing(r) if r.logical_id == logical && !r.dropped),
            );
            if !still_live {
                remove_quiet(&self.final_path(&logical));
            }
        }
        Ok(revision)
    }

    fn mark_failed_incoming(
        &mut self,
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
    ) -> ItemResult<u64> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        if matches!(&self.rows[at], Row::Incoming(r) if r.state == IncomingState::Received) {
            return Err(ItemStoreError::NotReady);
        }
        let sender = match &self.rows[at] {
            Row::Incoming(r) => r.sender,
            Row::Outgoing(_) => unreachable!(),
        };
        let now = self.refresh_trusted(now_ms);
        let revision = self.commit(|this| {
            this.fail_incoming(at, reason, now);
            this.prune_failed(sender);
            this.bump();
            Ok(this.revision)
        })?;
        // Only after the save recorded the failure (finding F5).
        remove_quiet(&self.part_path(&item_id));
        Ok(revision)
    }

    fn set_incoming_paused(&mut self, item_id: Uuid, paused: bool) -> ItemResult<u64> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        self.commit(|this| {
            if let Row::Incoming(row) = &mut this.rows[at] {
                row.state = if paused {
                    IncomingState::Paused
                } else {
                    IncomingState::Receiving
                };
            }
            this.bump();
            Ok(this.revision)
        })
    }

    fn read_incoming_thumbnail(&self, item_id: Uuid) -> ItemResult<Vec<u8>> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        if matches!(&self.rows[at], Row::Incoming(r) if r.dropped) {
            return Err(ItemStoreError::NotFound);
        }
        let (key_sealed, total_len, piece_count, hash, thumb_len) = match &self.rows[at] {
            Row::Incoming(r) => (
                r.key_sealed.clone(),
                r.total_len,
                r.piece_count,
                r.hash,
                r.meta.thumbnail_len(),
            ),
            _ => return Err(ItemStoreError::NotFound),
        };
        // A received item's key is gone; its thumbnail comes from the sealed final file.
        if let Row::Incoming(r) = &self.rows[at]
            && r.state == IncomingState::Received
        {
            let plain = self.read_final(&item_id)?;
            return plain
                .get(..thumb_len as usize)
                .map(<[u8]>::to_vec)
                .ok_or(ItemStoreError::InvalidPiece);
        }
        let key_sealed = key_sealed.ok_or(ItemStoreError::NotReady)?;
        let key = self.open_key(&item_id, &key_sealed)?;
        let Row::Incoming(row) = &self.rows[at] else {
            return Err(ItemStoreError::NotFound);
        };
        let needed = thumb_len.div_ceil(row.piece_size);
        if received_count(&row.received) < needed
            || missing_item_ranges(row.piece_count, &row.received)
                .iter()
                .any(|range| range.start < needed)
        {
            return Err(ItemStoreError::NotReady);
        }
        let part = fs::read(self.part_path(&item_id)).map_err(ioerr)?;
        let mut out = Vec::with_capacity(thumb_len as usize);
        for index in 0..needed {
            let want = expected_piece_len(total_len, row.piece_size, piece_count, index)
                .ok_or(ItemStoreError::InvalidPiece)?
                + pathweft_core::ITEM_PIECE_TAG_BYTES;
            let start = index as usize * pathweft_core::MAX_ITEM_PIECE_BYTES;
            if part.len() < start + want {
                return Err(ItemStoreError::NotReady);
            }
            let piece = open_item_piece(
                &key,
                &item_id,
                index,
                piece_count,
                total_len,
                &hash,
                &part[start..start + want],
            )
            .map_err(|_| ItemStoreError::InvalidPiece)?;
            out.extend_from_slice(&piece);
        }
        out.get(..thumb_len as usize)
            .map(<[u8]>::to_vec)
            .ok_or(ItemStoreError::NotReady)
    }

    fn read_incoming_data(&self, item_id: Uuid) -> ItemResult<Vec<u8>> {
        let at = self
            .incoming_index(&item_id)
            .ok_or(ItemStoreError::NotFound)?;
        match &self.rows[at] {
            Row::Incoming(r) if r.dropped => Err(ItemStoreError::NotFound),
            Row::Incoming(r) if r.state == IncomingState::Received => {
                Ok(self.read_final(&item_id)?.to_vec())
            }
            _ => Err(ItemStoreError::NotReady),
        }
    }

    fn sweep(&mut self, now_ms: u64) -> ItemResult<usize> {
        self.sweep_inner(now_ms, None)
    }

    fn page_still_here(meta: &StoredMeta, pages: Option<&crate::pages::PageStore>) -> bool {
        match meta {
            StoredMeta::Page {
                page_key, label, ..
            } => pages.is_some_and(|pages| pages.existing(page_key, label).is_some()),
            _ => false,
        }
    }

    fn sweep_inner(
        &mut self,
        now_ms: u64,
        pages: Option<&crate::pages::PageStore>,
    ) -> ItemResult<usize> {
        // Two clocks: keys and waiting/incomplete rows expire by the RAW clock
        // (early is safe); deleting held data (failed rows, received group items)
        // goes by trusted time alone, which no wrong reading can push ahead.
        let raw_ms = now_ms;
        let now_ms = self.refresh_trusted(raw_ms);
        let saved_rows = self.rows.clone();
        let saved_revision = self.revision;
        let saved_deleted = self.deleted.clone();
        let saved_store_deletes = self.store_deletes.clone();
        self.deleted.retain(|gone| !gone.over(raw_ms));
        let forgot = self.deleted.len() != saved_deleted.len();
        self.store_deletes
            .retain(|delete| now_ms < delete.created_ms.saturating_add(STORE_DELETE_GIVE_UP_MS));
        let forgot_store = self.store_deletes.len() != saved_store_deletes.len();
        #[derive(PartialEq)]
        enum Action {
            None,
            ExpireOutgoing,
            DropOutgoing,
            ExpireIncoming,
            StallIncoming,
            DropRow,
        }
        let mut changed = 0_usize;
        let mut delete_after_save: Vec<PathBuf> = Vec::new();
        let mut failed_senders: Vec<NodeId> = Vec::new();
        let mut index = 0_usize;
        while index < self.rows.len() {
            let action = match &self.rows[index] {
                Row::Outgoing(r)
                    if r.meta.is_visit()
                        && (r.dropped
                            || r.state.is_ended()
                            || (r.state.is_waiting() && raw_ms >= r.expiry_ms)) =>
                {
                    Action::DropOutgoing
                }
                Row::Outgoing(r) if r.state.is_waiting() && raw_ms >= r.expiry_ms => {
                    Action::ExpireOutgoing
                }
                Row::Outgoing(r)
                    if r.group_id.is_some()
                        && now_ms >= r.expiry_ms
                        && !(r.kind == ItemKind::Page && Self::page_still_here(&r.meta, pages)) =>
                {
                    Action::DropOutgoing
                }
                Row::Incoming(r) if r.state.is_incomplete() && raw_ms >= r.expiry_ms => {
                    Action::ExpireIncoming
                }
                Row::Incoming(r)
                    if r.state.is_incomplete()
                        && r.store.is_none()
                        && now_ms >= r.piece_ms.saturating_add(STALLED_AFTER_MS) =>
                {
                    Action::StallIncoming
                }
                Row::Incoming(r)
                    if matches!(r.state, IncomingState::Failed(_))
                        && r.failed_at_ms.is_some_and(|at| {
                            now_ms >= at.saturating_add(FAILED_INCOMING_TTL_MS)
                        }) =>
                {
                    Action::DropRow
                }
                Row::Incoming(r)
                    if r.state == IncomingState::Received
                        && r.group_id.is_some()
                        && r.completed_ms.is_some_and(|at| {
                            now_ms >= at.saturating_add(GROUP_RECEIVED_TTL_MS)
                        })
                        && !(r.kind == ItemKind::Page && Self::page_still_here(&r.meta, pages)) =>
                {
                    Action::DropRow
                }
                _ => Action::None,
            };
            match action {
                Action::None => index += 1,
                Action::ExpireOutgoing => {
                    let mut store = None;
                    if let Row::Outgoing(row) = &mut self.rows[index] {
                        row.state = OutgoingState::Failed(OutgoingFailReason::Expired);
                        row.key_sealed = None;
                        store = row.store.take();
                    }
                    if let Some(store) = store {
                        self.push_store_delete(store, now_ms);
                    }
                    changed += 1;
                    index += 1;
                }
                Action::DropOutgoing => {
                    let logical = match &self.rows[index] {
                        Row::Outgoing(row) => row.logical_id,
                        _ => unreachable!(),
                    };
                    let store = match &mut self.rows[index] {
                        Row::Outgoing(row) => row.store.take(),
                        _ => None,
                    };
                    if let Some(store) = store {
                        self.push_store_delete(store, now_ms);
                    }
                    self.rows.remove(index);
                    changed += 1;
                    if !self
                        .rows
                        .iter()
                        .any(|row| matches!(row, Row::Outgoing(r) if r.logical_id == logical))
                    {
                        delete_after_save.push(self.final_path(&logical));
                    }
                }
                Action::ExpireIncoming | Action::StallIncoming => {
                    let reason = if action == Action::StallIncoming {
                        IncomingFailReason::Stalled
                    } else {
                        IncomingFailReason::Expired
                    };
                    if let Row::Incoming(r) = &self.rows[index]
                        && !failed_senders.contains(&r.sender)
                    {
                        failed_senders.push(r.sender);
                    }
                    if let Row::Incoming(r) = &self.rows[index] {
                        delete_after_save.push(self.part_path(&r.item_id));
                    }
                    let stamp = self.current_trusted();
                    self.fail_incoming(index, reason, stamp);
                    changed += 1;
                    index += 1;
                }
                Action::DropRow => {
                    let row = match &self.rows[index] {
                        Row::Incoming(r) => r.clone(),
                        _ => unreachable!(),
                    };
                    delete_after_save.push(self.part_path(&row.item_id));
                    if row.state == IncomingState::Received {
                        delete_after_save.push(self.final_path(&row.item_id));
                    }
                    if let Some(store) = row.store {
                        self.push_incoming_store_delete(store, now_ms);
                    }
                    // Its offer may still be live: it must not be fetched again.
                    let tombstone = tombstone_of(&row);
                    if !tombstone.over(raw_ms) {
                        remember_deleted(&mut self.deleted, tombstone);
                    }
                    self.rows.remove(index);
                    changed += 1;
                }
            }
        }
        for sender in failed_senders {
            let before = self.failed_count(sender);
            self.prune_failed(sender);
            if self.failed_count(sender) != before {
                changed += 1;
            }
        }
        if changed > 0 {
            self.bump();
            if let Err(error) = self.save_index() {
                self.rows = saved_rows;
                self.revision = saved_revision;
                self.deleted = saved_deleted;
                self.store_deletes = saved_store_deletes;
                self.pending_file_deletes.clear();
                return Err(error);
            }
            self.clear_uncommitted();
            self.pending_checkpoint = None;
            for path in delete_after_save {
                remove_quiet(&path);
            }
        } else if forgot || forgot_store || self.current_trusted() != self.saved_trusted_ms {
            // Persist trusted time at least once per sweep,
            // so a restart does not lose a day of trusted progress.
            if let Err(error) = self.save_index() {
                self.rows = saved_rows;
                self.revision = saved_revision;
                self.deleted = saved_deleted;
                self.store_deletes = saved_store_deletes;
                self.pending_file_deletes.clear();
                return Err(error);
            }
        }
        Ok(changed)
    }

    fn delete_matching<F: Fn(&Row) -> bool>(&mut self, pred: F) -> ItemResult<DeleteOutcome> {
        let backup_rows = self.rows.clone();
        let backup_revision = self.revision;
        let backup_store_deletes = self.store_deletes.clone();
        let before = space_used(&self.rows);
        let mut removed: Vec<Row> = Vec::new();
        let mut kept: Vec<Row> = Vec::new();
        for row in self.rows.drain(..) {
            if pred(&row) {
                removed.push(row);
            } else {
                kept.push(row);
            }
        }
        let kept_logical: HashSet<Uuid> = kept
            .iter()
            .filter_map(|row| match row {
                Row::Outgoing(r) => Some(r.logical_id),
                _ => None,
            })
            .collect();
        let after = space_used(&kept);
        let count = {
            let mut logical = HashSet::new();
            let mut n = 0_usize;
            for row in &removed {
                match row {
                    Row::Outgoing(r) => {
                        if logical.insert(r.logical_id) {
                            n += 1;
                        }
                    }
                    Row::Incoming(_) => n += 1,
                }
            }
            n
        };
        let found = !removed.is_empty();
        if found {
            self.rows = kept;
            let backup_deleted = self.deleted.clone();
            let now = self.current_trusted();
            for row in &removed {
                if let Row::Incoming(row) = row {
                    remember_deleted(&mut self.deleted, tombstone_of(row));
                    if let Some(store) = row.store {
                        self.push_incoming_store_delete(store, now);
                    }
                }
                if let Row::Outgoing(row) = row
                    && let Some(store) = row.store
                {
                    self.push_store_delete(store, now);
                }
            }
            self.bump();
            // Free the files first: on a full disk the index write needs the space the
            // deletion just returned. A crash before the index write is repaired at the
            // next start (missing files mean the rows go and incoming ones are tombstoned).
            let mut deleted_paths: Vec<PathBuf> = Vec::new();
            for row in &removed {
                match row {
                    Row::Incoming(r) => {
                        deleted_paths.push(self.part_path(&r.item_id));
                        if r.state == IncomingState::Received {
                            deleted_paths.push(self.final_path(&r.item_id));
                        }
                        self.purge_incoming_files(r);
                    }
                    Row::Outgoing(r) if !kept_logical.contains(&r.logical_id) => {
                        let path = self.final_path(&r.logical_id);
                        remove_quiet(&path);
                        deleted_paths.push(path);
                    }
                    _ => {}
                }
            }
            if let Err(error) = self.save_index() {
                if deleted_paths.iter().any(|path| path.exists()) {
                    self.rows = backup_rows;
                    self.revision = backup_revision;
                    self.deleted = backup_deleted;
                    self.store_deletes = backup_store_deletes;
                    return Err(error);
                }
                // The files are gone, so the deletion must stand even though the index
                // could not be written; the next job tries the save again, and a restart
                // repairs it from the missing files.
                self.needs_save = true;
                self.pending_checkpoint = None;
            } else {
                self.clear_uncommitted();
                self.pending_checkpoint = None;
            }
        } else {
            self.rows = kept;
        }
        Ok(DeleteOutcome {
            freed: before.saturating_sub(after),
            count,
            revision: self.revision,
            found,
        })
    }

    /// Delete every item file and corrupt index in the directory (used by delete-all
    /// with no kind, so it also frees files whose rows are gone — e.g. preserved after
    /// a whole-index move-aside). Returns (bytes freed, files deleted).
    fn sweep_item_files(&mut self) -> (u64, usize) {
        let mut freed = 0_u64;
        let mut n = 0_usize;
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".part")
                    || name.ends_with(".final")
                    || name.starts_with("index.corrupt-")
                {
                    if let Ok(meta) = entry.metadata() {
                        freed += meta.len();
                    }
                    if fs::remove_file(entry.path()).is_ok() {
                        n += 1;
                    }
                }
            }
        }
        if n > 0 {
            sync_dir(&self.dir);
        }
        (freed, n)
    }

    fn apply(&mut self, job: Job) {
        if self.needs_save && self.save_index().is_ok() {
            self.needs_save = false;
        }
        self.apply_job(job);
    }

    fn apply_job(&mut self, job: Job) {
        match job {
            Job::AcceptIncoming { req, reply } => {
                let _ = reply.send(self.accept_incoming(req));
            }
            Job::WritePiece {
                item_id,
                index,
                sealed,
                reply,
            } => {
                let _ = reply.send(self.write_piece(item_id, index, &sealed));
            }
            Job::Complete {
                item_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.complete_incoming(item_id, now_ms));
            }
            Job::AddOutgoing { req, reply } => {
                let _ = reply.send(self.add_outgoing(req));
            }
            Job::OutgoingPiece {
                wire_item_id,
                index,
                reply,
            } => {
                let _ = reply.send(self.outgoing_piece(wire_item_id, index));
            }
            Job::Retry {
                logical_id,
                retries,
                expiry_ms,
                reply,
            } => {
                let _ = reply.send(self.retry_outgoing(logical_id, retries, expiry_ms));
            }
            Job::MarkOutgoing {
                logical_id,
                recipient,
                state,
                pieces_sent,
                reply,
            } => {
                let _ = reply.send(self.mark_outgoing(logical_id, recipient, state, pieces_sent));
            }
            Job::SetOutgoingStore {
                logical_id,
                recipient,
                store,
                reply,
            } => {
                let _ = reply.send(self.set_outgoing_store(logical_id, recipient, store));
            }
            Job::CompareAndSetOutgoingStore {
                logical_id,
                recipient,
                expected,
                store,
                queue_if_stale,
                reply,
            } => {
                let _ = reply.send(self.compare_and_set_outgoing_store(
                    logical_id,
                    recipient,
                    expected,
                    store,
                    queue_if_stale,
                ));
            }
            Job::StoreDeleteDone { object_id, reply } => {
                let _ = reply.send(self.store_delete_done(object_id));
            }
            Job::RescheduleStoreDelete {
                object_id,
                next_ms,
                attempts,
                reply,
            } => {
                let _ = reply.send(self.reschedule_store_delete(object_id, next_ms, attempts));
            }
            Job::SetIncomingStorePlace {
                item_id,
                sender,
                object_id,
                delete_token,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.set_incoming_store_place(
                    item_id,
                    sender,
                    object_id,
                    delete_token,
                    now_ms,
                ));
            }
            Job::BeginIncomingStoreGet {
                item_id,
                object_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.begin_incoming_store_get(item_id, object_id, now_ms));
            }
            Job::IncomingStoreGetSucceeded {
                item_id,
                object_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.incoming_store_get_succeeded(item_id, object_id, now_ms));
            }
            Job::IncomingStoreTransientFailure {
                item_id,
                object_id,
                now_ms,
                reply,
            } => {
                let _ =
                    reply.send(self.incoming_store_transient_failure(item_id, object_id, now_ms));
            }
            Job::IncomingStoreNotAllowed {
                item_id,
                object_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.incoming_store_not_allowed(item_id, object_id, now_ms));
            }
            Job::IncomingStoreBadFailure {
                item_id,
                object_id,
                now_ms,
                queue_delete,
                reply,
            } => {
                let _ = reply.send(self.incoming_store_bad_failure(
                    item_id,
                    object_id,
                    now_ms,
                    queue_delete,
                ));
            }
            Job::WritePieceStore {
                item_id,
                object_id,
                index,
                sealed,
                reply,
            } => {
                let _ = reply.send(self.write_piece_store(item_id, object_id, index, &sealed));
            }
            Job::CompleteIncomingStore {
                item_id,
                object_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.complete_incoming_store(item_id, object_id, now_ms));
            }
            Job::MarkFailedIncoming {
                item_id,
                reason,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.mark_failed_incoming(item_id, reason, now_ms));
            }
            Job::FailPageIncoming {
                item_id,
                reason,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.fail_page_incoming_impl(item_id, reason, now_ms));
            }
            Job::SetPaused {
                item_id,
                paused,
                reply,
            } => {
                let _ = reply.send(self.set_incoming_paused(item_id, paused));
            }
            Job::ReadOwn { logical_id, reply } => {
                let dropped_only = self.rows.iter().any(|row| {
                    matches!(row, Row::Outgoing(r) if r.logical_id == logical_id && r.dropped)
                }) && !self.rows.iter().any(|row| {
                    matches!(row, Row::Outgoing(r) if r.logical_id == logical_id && !r.dropped)
                });
                let outcome = if dropped_only {
                    Err(ItemStoreError::NotFound)
                } else {
                    self.read_final(&logical_id).map(|bytes| bytes.to_vec())
                };
                let _ = reply.send(outcome);
            }
            Job::ReadIncomingData { item_id, reply } => {
                let _ = reply.send(self.read_incoming_data(item_id));
            }
            Job::ReadThumbnail { item_id, reply } => {
                let _ = reply.send(self.read_incoming_thumbnail(item_id));
            }
            Job::Snapshot { reply } => {
                let _ = reply.send(self.snapshot());
            }
            Job::Sweep { now_ms, reply } => {
                let _ = reply.send(self.sweep(now_ms));
            }
            Job::SweepWithPages {
                now_ms,
                pages,
                reply,
            } => {
                let _ = reply.send(self.sweep_inner(now_ms, Some(&pages)));
            }
            Job::DeleteItem { id, reply } => {
                let outcome = self.delete_matching(|row| match row {
                    Row::Outgoing(r) => r.logical_id == id,
                    Row::Incoming(r) => r.item_id == id,
                });
                let _ = reply.send(outcome);
            }
            Job::DeleteAll { kind, reply } => {
                // Deleting everything really deletes everything, including files whose
                // rows are gone (preserved after a whole-index move-aside) and the
                // corrupt index files themselves. Files go before the index write so a
                // full disk is freed first and a crash in between is repaired at startup.
                let (sweep_freed, sweep_count) = if kind.is_none() {
                    self.sweep_item_files()
                } else {
                    (0, 0)
                };
                let mut outcome = self.delete_matching(|row| match row {
                    Row::Outgoing(r) => kind.is_none_or(|k| k == r.kind),
                    Row::Incoming(r) => kind.is_none_or(|k| k == r.kind),
                });
                if let Ok(out) = &mut outcome {
                    out.freed += sweep_freed;
                    out.count += sweep_count;
                    if sweep_count > 0 {
                        out.found = true;
                    }
                }
                let _ = reply.send(outcome);
            }
            Job::DeleteForPeer {
                peer,
                block_only,
                reply,
            } => {
                let outcome = self.delete_matching(|row| match row {
                    Row::Incoming(r) => {
                        r.sender == peer && (!block_only || r.state.is_incomplete())
                    }
                    // A block cancels only still-waiting outgoing rows; sent and failed
                    // rows (the record of the exchange) stay, like received items.
                    Row::Outgoing(r) => {
                        r.recipient == peer && (!block_only || r.state.is_waiting())
                    }
                });
                let _ = reply.send(outcome);
            }
            Job::DeleteForGroup { group, reply } => {
                let outcome = self.delete_matching(|row| match row {
                    Row::Outgoing(r) => r.group_id == Some(group),
                    Row::Incoming(r) => r.group_id == Some(group),
                });
                let _ = reply.send(outcome);
            }
            Job::PurgePageItems {
                key,
                label,
                before_version,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.purge_page_items(key, label, before_version, now_ms));
            }
            Job::CancelOlderPageItems {
                key,
                label,
                new_version,
                now_ms,
                reply,
            } => {
                let _ = reply.send(self.cancel_older_page_items(key, label, new_version, now_ms));
            }
            Job::PrepareVisitSend {
                contact,
                key,
                label,
                version,
                ahead,
                reply,
            } => {
                let _ = reply.send(self.prepare_visit_send(contact, key, label, version, ahead));
            }
            Job::CancelVisitPage { key, label, reply } => {
                let _ = reply.send(self.cancel_visit_page(key, label));
            }
            Job::Flush { reply } => {
                let _ = reply.send(self.flush_pending());
            }
            #[cfg(test)]
            Job::Saves { reply } => {
                let _ = reply.send(self.saves);
            }
            #[cfg(test)]
            Job::AdvanceClock { ms, reply } => {
                self.clock_test_extra_ms = self.clock_test_extra_ms.saturating_add(ms);
                let _ = reply.send(());
            }
        }
    }
}

fn piece_size_of(rows: &[Row], at: usize) -> u32 {
    match &rows[at] {
        Row::Incoming(r) => r.piece_size,
        Row::Outgoing(_) => 0,
    }
}

type Reply<T> = tokio::sync::oneshot::Sender<T>;

enum Job {
    #[cfg(test)]
    Saves {
        reply: Reply<usize>,
    },
    AcceptIncoming {
        req: AcceptIncoming,
        reply: Reply<ItemResult<AcceptOutcome>>,
    },
    WritePiece {
        item_id: Uuid,
        index: u32,
        sealed: Vec<u8>,
        reply: Reply<ItemResult<u64>>,
    },
    Complete {
        item_id: Uuid,
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    AddOutgoing {
        req: AddOutgoing,
        reply: Reply<ItemResult<u64>>,
    },
    OutgoingPiece {
        wire_item_id: Uuid,
        index: u32,
        reply: Reply<ItemResult<Vec<u8>>>,
    },
    Retry {
        logical_id: Uuid,
        retries: Vec<(NodeId, Uuid, [u8; 32])>,
        expiry_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    MarkOutgoing {
        logical_id: Uuid,
        recipient: NodeId,
        state: OutgoingState,
        pieces_sent: Option<u32>,
        reply: Reply<ItemResult<u64>>,
    },
    SetOutgoingStore {
        logical_id: Uuid,
        recipient: NodeId,
        store: Option<StoreRef>,
        reply: Reply<ItemResult<u64>>,
    },
    CompareAndSetOutgoingStore {
        logical_id: Uuid,
        recipient: NodeId,
        expected: Option<[u8; 16]>,
        store: StoreRef,
        queue_if_stale: bool,
        reply: Reply<ItemResult<bool>>,
    },
    StoreDeleteDone {
        object_id: [u8; 16],
        reply: Reply<ItemResult<u64>>,
    },
    RescheduleStoreDelete {
        object_id: [u8; 16],
        next_ms: u64,
        attempts: u8,
        reply: Reply<ItemResult<u64>>,
    },
    SetIncomingStorePlace {
        item_id: Uuid,
        sender: NodeId,
        object_id: [u8; 16],
        delete_token: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    BeginIncomingStoreGet {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    IncomingStoreGetSucceeded {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    IncomingStoreTransientFailure {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<(u64, u8, u64)>>,
    },
    IncomingStoreNotAllowed {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    IncomingStoreBadFailure {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        queue_delete: bool,
        reply: Reply<ItemResult<(u64, IncomingStoreBadOutcome)>>,
    },
    WritePieceStore {
        item_id: Uuid,
        object_id: [u8; 16],
        index: u32,
        sealed: Vec<u8>,
        reply: Reply<ItemResult<u64>>,
    },
    CompleteIncomingStore {
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    MarkFailedIncoming {
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    FailPageIncoming {
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    SetPaused {
        item_id: Uuid,
        paused: bool,
        reply: Reply<ItemResult<u64>>,
    },
    ReadOwn {
        logical_id: Uuid,
        reply: Reply<ItemResult<Vec<u8>>>,
    },
    ReadIncomingData {
        item_id: Uuid,
        reply: Reply<ItemResult<Vec<u8>>>,
    },
    ReadThumbnail {
        item_id: Uuid,
        reply: Reply<ItemResult<Vec<u8>>>,
    },
    Snapshot {
        reply: Reply<StoreSnapshot>,
    },
    Sweep {
        now_ms: u64,
        reply: Reply<ItemResult<usize>>,
    },
    SweepWithPages {
        now_ms: u64,
        pages: Arc<crate::pages::PageStore>,
        reply: Reply<ItemResult<usize>>,
    },
    DeleteItem {
        id: Uuid,
        reply: Reply<ItemResult<DeleteOutcome>>,
    },
    DeleteAll {
        kind: Option<ItemKind>,
        reply: Reply<ItemResult<DeleteOutcome>>,
    },
    DeleteForPeer {
        peer: NodeId,
        block_only: bool,
        reply: Reply<ItemResult<DeleteOutcome>>,
    },
    DeleteForGroup {
        group: NodeId,
        reply: Reply<ItemResult<DeleteOutcome>>,
    },
    Flush {
        reply: Reply<ItemResult<u64>>,
    },
    PurgePageItems {
        key: PageKey,
        label: Option<PageLabel>,
        before_version: Option<u64>,
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    CancelOlderPageItems {
        key: PageKey,
        label: PageLabel,
        new_version: u64,
        now_ms: u64,
        reply: Reply<ItemResult<u64>>,
    },
    PrepareVisitSend {
        contact: NodeId,
        key: PageKey,
        label: PageLabel,
        version: u64,
        ahead: bool,
        reply: Reply<ItemResult<bool>>,
    },
    CancelVisitPage {
        key: PageKey,
        label: PageLabel,
        reply: Reply<ItemResult<u64>>,
    },
    #[cfg(test)]
    AdvanceClock {
        ms: u64,
        reply: Reply<()>,
    },
}

fn load_worker(
    dir: &Path,
    identity: Arc<Identity>,
    owner: NodeId,
    limits: ItemLimits,
    clock: Box<dyn ItemClock>,
    raw_now_ms: u64,
) -> Result<Worker> {
    crate::storage::private_directory(dir)?;
    let index_path = dir.join("index.json");
    let mut rows: Vec<Row> = Vec::new();
    let mut moved_aside: Option<PathBuf> = None;
    let mut skipped_rows: usize = 0;
    let mut deleted: Vec<Tombstone> = Vec::new();
    let mut store_deletes: Vec<PendingDelete> = Vec::new();
    let mut saved_clock = TrustedClock::default();
    match fs::symlink_metadata(&index_path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            // Whole-index damage (unopenable seal, unparseable JSON, wrong version or
            // shape) still moves the file aside below. Anything less than that is a
            // per-row problem: a bad, duplicate or over-cap row is skipped and counted,
            // and the rest of the index (and its items) survives.
            type LoadedIndex = (
                Vec<serde_json::Value>,
                TrustedClock,
                Vec<serde_json::Value>,
                Vec<serde_json::Value>,
            );
            let row_values: Option<LoadedIndex> = (|| {
                if meta.len() > INDEX_FILE_LIMIT as u64 || meta.permissions().mode() & 0o077 != 0 {
                    return None;
                }
                let sealed = fs::read(&index_path).ok()?;
                let plain = identity.open_at_rest(&index_label(&owner), &sealed).ok()?;
                let value: serde_json::Value = serde_json::from_slice(&plain).ok()?;
                let object = value.as_object()?;
                if object.get("version")?.as_u64()? != u64::from(INDEX_VERSION) {
                    return None;
                }
                // A damaged clock only starts over (later deletion, never sooner).
                let clock = TrustedClock::deserialize(&value).unwrap_or_default();
                let gone = object.get("x").and_then(|x| x.as_array()).cloned();
                let store_gone = object.get("sd").and_then(|x| x.as_array()).cloned();
                Some((
                    object.get("rows")?.as_array()?.clone(),
                    clock,
                    gone.unwrap_or_default(),
                    store_gone.unwrap_or_default(),
                ))
            })();
            match row_values {
                Some((values, clock, gone, store_gone)) => {
                    saved_clock = clock;
                    for value in gone.into_iter().take(MAX_TOMBSTONES) {
                        if let Ok(tombstone) = serde_json::from_value(value) {
                            remember_deleted(&mut deleted, tombstone);
                        }
                    }
                    for value in store_gone.into_iter().take(MAX_PENDING_STORE_DELETES) {
                        if let Ok(delete) = serde_json::from_value::<PendingDelete>(value)
                            && delete.object_id != [0; 16]
                            && delete.delete_token != [0; 16]
                            && !store_deletes.iter().any(|old| {
                                old.object_id == delete.object_id
                                    && old.delete_token == delete.delete_token
                            })
                        {
                            store_deletes.push(delete);
                        }
                    }
                    let mut seen_incoming = HashSet::new();
                    let mut seen_wire = HashSet::new();
                    for value in values {
                        let parsed = serde_json::from_value::<RowFile>(value)
                            .ok()
                            .and_then(file_to_row);
                        let Some(row) = parsed else {
                            skipped_rows += 1;
                            continue;
                        };
                        let duplicate = match &row {
                            Row::Incoming(r) => !seen_incoming.insert(r.item_id),
                            Row::Outgoing(r) => !seen_wire.insert(r.wire_item_id),
                        };
                        if duplicate || rows.len() >= MAX_ROWS {
                            skipped_rows += 1;
                            continue;
                        }
                        rows.push(row);
                    }
                }
                None => {
                    let aside = dir.join(format!("index.corrupt-{}", Uuid::new_v4()));
                    fs::rename(&index_path, &aside).context("moving damaged item index aside")?;
                    sync_dir(dir);
                    moved_aside = Some(aside);
                }
            }
        }
        Ok(_) => {
            // Not a regular file: move it aside rather than stopping the node.
            let aside = dir.join(format!("index.corrupt-{}", Uuid::new_v4()));
            fs::rename(&index_path, &aside).context("moving damaged item index aside")?;
            sync_dir(dir);
            moved_aside = Some(aside);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Reconcile with files on disk. Files are freed before the index write on a deletion,
    // so a row whose data file vanished is a deletion whose index write did not happen:
    // remove the row and remember an incoming one as deleted, instead of asking for it
    // again or bringing it back. Every accepted incomplete row has a part file already.
    let mut adjusted = false;
    let mut lost_stores: Vec<StoreRef> = Vec::new();
    let mut reconciled = Vec::with_capacity(rows.len());
    for mut row in rows.drain(..) {
        if let Row::Incoming(r) = &mut row
            && let Some(store) = &mut r.store
        {
            // A fetch never survives a restart: the row is waiting again until it is
            // picked up with the saved pieces and the saved place.
            if store.downloading {
                store.downloading = false;
                adjusted = true;
            }
        }
        let dropped = match &row {
            Row::Incoming(r) => r.dropped,
            Row::Outgoing(r) => r.dropped,
        };
        let keep = if dropped {
            // A dropped page row stays with its state and has no item file on purpose.
            true
        } else {
            match &row {
                Row::Incoming(r) if r.state.is_incomplete() => {
                    if dir.join(format!("{}.part", r.item_id)).exists() {
                        true
                    } else {
                        remember_deleted(&mut deleted, tombstone_of(r));
                        adjusted = true;
                        false
                    }
                }
                Row::Incoming(r) if r.state == IncomingState::Received => {
                    if dir.join(format!("{}.final", r.item_id)).exists() {
                        true
                    } else {
                        remember_deleted(&mut deleted, tombstone_of(r));
                        adjusted = true;
                        false
                    }
                }
                Row::Outgoing(r) if !dir.join(format!("{}.final", r.logical_id)).exists() => {
                    if let Some(store) = r.store {
                        lost_stores.push(store);
                    }
                    adjusted = true;
                    false
                }
                _ => true,
            }
        };
        if keep {
            reconciled.push(row);
        }
    }
    rows = reconciled;
    // Remove orphan item files (a crash after a file write but before its index save) —
    // but never while an `index.corrupt-*` file exists (finding F1): after a whole-index
    // move-aside the item files are the only copy left, possibly recoverable with the
    // corrupt index, so they stay until the user deletes all items (which sweeps every
    // item file and the corrupt indexes). While preserved they are not counted in
    // `item_space` (accounting is row-based); delete-all frees them.
    let has_corrupt_index = fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("index.corrupt-")
        })
    });
    if !has_corrupt_index {
        let referenced: HashSet<String> = rows
            .iter()
            .filter(|row| match row {
                Row::Incoming(r) => !r.dropped,
                Row::Outgoing(r) => !r.dropped,
            })
            .flat_map(|row| match row {
                Row::Incoming(r) => vec![
                    format!("{}.part", r.item_id),
                    format!("{}.final", r.item_id),
                ],
                Row::Outgoing(r) => vec![format!("{}.final", r.logical_id)],
            })
            .collect();
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if (name.ends_with(".part") || name.ends_with(".final") || name.starts_with('.'))
                    && !referenced.contains(&name)
                    && name != "index.json"
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
    prune_corrupt_indexes(dir);
    // Trusted time carries on from the save by the boot clock; the wall reading
    // only starts it when there is no saved value. No stamp ever seeds it.
    let boot0 = clock.now_ms();
    let saved_trusted_ms = saved_clock.trusted_ms;
    let trusted = saved_clock.resume(boot0, raw_now_ms);
    let lost_at = trusted.trusted_ms;
    for store in lost_stores {
        if store.object_id != [0; 16]
            && store.delete_token != [0; 16]
            && !store_deletes.iter().any(|old| {
                old.object_id == store.object_id && old.delete_token == store.delete_token
            })
        {
            while store_deletes.len() >= MAX_PENDING_STORE_DELETES {
                store_deletes.remove(0);
            }
            store_deletes.push(PendingDelete {
                object_id: store.object_id,
                delete_token: store.delete_token,
                created_ms: lost_at,
                next_ms: 0,
                attempts: 0,
            });
        }
    }
    let mut worker = Worker {
        dir: dir.to_path_buf(),
        identity,
        owner,
        limits,
        revision: random_revision(),
        rows,
        deleted,
        store_deletes,
        moved_aside,
        pending_checkpoint: None,
        clock,
        trusted,
        anchor_boot_ms: boot0,
        saved_trusted_ms,
        clock_test_extra_ms: 0,
        #[cfg(test)]
        saves: 0,
        skipped_rows,
        pending_file_deletes: Vec::new(),
        needs_save: false,
    };
    if adjusted && worker.save_index().is_err() {
        // Keep the reconciled state in memory and try the save again on the next job;
        // a full disk at start must not stop the node or lock texts out.
        worker.needs_save = true;
    }
    Ok(worker)
}

/// Handle to the item store. Every method blocks until the storage thread replies; because the
/// thread owns the rows, no lock is held across any save.
pub(crate) struct ItemStore {
    tx: Option<SyncSender<Job>>,
    handle: Option<JoinHandle<()>>,
    pub(crate) moved_aside: Option<PathBuf>,
    pub(crate) skipped_rows: usize,
}

impl ItemStore {
    pub(crate) fn open(dir: PathBuf, identity: Arc<Identity>, owner: NodeId) -> Result<Self> {
        Self::open_with_limits(dir, identity, owner, ItemLimits::default())
    }

    pub(crate) fn open_with_limits(
        dir: PathBuf,
        identity: Arc<Identity>,
        owner: NodeId,
        limits: ItemLimits,
    ) -> Result<Self> {
        Self::open_with_clock(
            dir,
            identity,
            owner,
            limits,
            Box::new(BootClock::new()),
            system_now_ms(),
        )
    }

    /// Open with an explicit boot clock and the raw wall-clock reading at load.
    /// Production passes `BootClock` and the system time; tests pass a fake clock
    /// and simulated raw readings.
    pub(crate) fn open_with_clock(
        dir: PathBuf,
        identity: Arc<Identity>,
        owner: NodeId,
        limits: ItemLimits,
        clock: Box<dyn ItemClock>,
        raw_now_ms: u64,
    ) -> Result<Self> {
        let (tx, rx) = sync_channel::<Job>(QUEUE_CAPACITY);
        let (ready_tx, ready_rx) = channel::<Result<(Option<PathBuf>, usize)>>();
        let handle = std::thread::Builder::new()
            .name("pathweft-items".into())
            .spawn(move || {
                let (worker_result, rx) = (
                    load_worker(&dir, identity, owner, limits, clock, raw_now_ms),
                    rx,
                );
                match worker_result {
                    Ok(mut worker) => {
                        let moved = worker.moved_aside.take();
                        let skipped = worker.skipped_rows;
                        let _ = ready_tx.send(Ok((moved, skipped)));
                        while let Ok(job) = rx.recv() {
                            worker.apply(job);
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })
            .context("spawning item storage thread")?;
        let (moved_aside, skipped_rows) = match ready_rx.recv() {
            Ok(Ok(pair)) => pair,
            Ok(Err(error)) => {
                let _ = handle.join();
                return Err(error);
            }
            Err(_) => {
                let _ = handle.join();
                anyhow::bail!("item storage thread exited during startup");
            }
        };
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
            moved_aside,
            skipped_rows,
        })
    }

    /// Blocking call for non-async callers (tests, plain threads). Never call this from a
    /// tokio worker: use the `_async` methods, which `try_send` into the bounded queue and
    /// await the reply without stalling a worker thread.
    fn call<T>(&self, job: impl FnOnce(Reply<ItemResult<T>>) -> Job) -> ItemResult<T> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let tx = self.tx.as_ref().ok_or(ItemStoreError::Closed)?;
        tx.send(job(reply_tx)).map_err(|_| ItemStoreError::Closed)?;
        reply_rx
            .blocking_recv()
            .map_err(|_| ItemStoreError::Closed)?
    }

    fn call_plain<T>(&self, job: impl FnOnce(Reply<T>) -> Job) -> ItemResult<T> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let tx = self.tx.as_ref().ok_or(ItemStoreError::Closed)?;
        tx.send(job(reply_tx)).map_err(|_| ItemStoreError::Closed)?;
        reply_rx.blocking_recv().map_err(|_| ItemStoreError::Closed)
    }

    /// Async-safe call for tokio tasks (step P4): `try_send` into the bounded job queue
    /// (fails with `JobQueueFull` instead of blocking) and awaits the storage thread's
    /// reply on a oneshot channel, so no tokio worker is stalled by disk work.
    async fn call_async<T>(&self, job: impl FnOnce(Reply<ItemResult<T>>) -> Job) -> ItemResult<T> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let tx = self.tx.as_ref().ok_or(ItemStoreError::Closed)?;
        tx.try_send(job(reply_tx))
            .map_err(|_| ItemStoreError::JobQueueFull)?;
        reply_rx.await.map_err(|_| ItemStoreError::Closed)?
    }

    async fn call_plain_async<T>(&self, job: impl FnOnce(Reply<T>) -> Job) -> ItemResult<T> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let tx = self.tx.as_ref().ok_or(ItemStoreError::Closed)?;
        tx.try_send(job(reply_tx))
            .map_err(|_| ItemStoreError::JobQueueFull)?;
        reply_rx.await.map_err(|_| ItemStoreError::Closed)
    }

    pub(crate) async fn accept_incoming_async(
        &self,
        req: AcceptIncoming,
    ) -> ItemResult<AcceptOutcome> {
        self.call_async(|reply| Job::AcceptIncoming { req, reply })
            .await
    }

    pub(crate) async fn write_piece_async(
        &self,
        item_id: Uuid,
        index: u32,
        sealed: Vec<u8>,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::WritePiece {
            item_id,
            index,
            sealed,
            reply,
        })
        .await
    }

    pub(crate) async fn complete_incoming_async(
        &self,
        item_id: Uuid,
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::Complete {
            item_id,
            now_ms,
            reply,
        })
        .await
    }

    pub(crate) async fn snapshot_async(&self) -> ItemResult<StoreSnapshot> {
        self.call_plain_async(|reply| Job::Snapshot { reply }).await
    }

    pub(crate) fn accept_incoming(&self, req: AcceptIncoming) -> ItemResult<AcceptOutcome> {
        self.call(|reply| Job::AcceptIncoming { req, reply })
    }
    pub(crate) fn write_piece(
        &self,
        item_id: Uuid,
        index: u32,
        sealed: Vec<u8>,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::WritePiece {
            item_id,
            index,
            sealed,
            reply,
        })
    }
    pub(crate) fn complete_incoming(&self, item_id: Uuid, now_ms: u64) -> ItemResult<u64> {
        self.call(|reply| Job::Complete {
            item_id,
            now_ms,
            reply,
        })
    }
    pub(crate) fn add_outgoing(&self, req: AddOutgoing) -> ItemResult<u64> {
        self.call(|reply| Job::AddOutgoing { req, reply })
    }
    pub(crate) fn outgoing_piece(&self, wire_item_id: Uuid, index: u32) -> ItemResult<Vec<u8>> {
        self.call(|reply| Job::OutgoingPiece {
            wire_item_id,
            index,
            reply,
        })
    }
    pub(crate) fn retry_outgoing(
        &self,
        logical_id: Uuid,
        retries: Vec<(NodeId, Uuid, [u8; 32])>,
        expiry_ms: u64,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::Retry {
            logical_id,
            retries,
            expiry_ms,
            reply,
        })
    }
    pub(crate) fn mark_outgoing(
        &self,
        logical_id: Uuid,
        recipient: NodeId,
        state: OutgoingState,
        pieces_sent: Option<u32>,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::MarkOutgoing {
            logical_id,
            recipient,
            state,
            pieces_sent,
            reply,
        })
    }
    pub(crate) fn set_outgoing_store(
        &self,
        logical_id: Uuid,
        recipient: NodeId,
        store: Option<StoreRef>,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::SetOutgoingStore {
            logical_id,
            recipient,
            store,
            reply,
        })
    }
    pub(crate) fn compare_and_set_outgoing_store(
        &self,
        logical_id: Uuid,
        recipient: NodeId,
        expected: Option<[u8; 16]>,
        store: StoreRef,
        queue_if_stale: bool,
    ) -> ItemResult<bool> {
        self.call(|reply| Job::CompareAndSetOutgoingStore {
            logical_id,
            recipient,
            expected,
            store,
            queue_if_stale,
            reply,
        })
    }
    pub(crate) fn store_delete_done(&self, object_id: [u8; 16]) -> ItemResult<u64> {
        self.call(|reply| Job::StoreDeleteDone { object_id, reply })
    }
    pub(crate) fn reschedule_store_delete(
        &self,
        object_id: [u8; 16],
        next_ms: u64,
        attempts: u8,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::RescheduleStoreDelete {
            object_id,
            next_ms,
            attempts,
            reply,
        })
    }
    pub(crate) async fn set_incoming_store_place_async(
        &self,
        item_id: Uuid,
        sender: NodeId,
        object_id: [u8; 16],
        delete_token: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::SetIncomingStorePlace {
            item_id,
            sender,
            object_id,
            delete_token,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) async fn begin_incoming_store_get_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::BeginIncomingStoreGet {
            item_id,
            object_id,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) async fn incoming_store_get_succeeded_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::IncomingStoreGetSucceeded {
            item_id,
            object_id,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) async fn incoming_store_transient_failure_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<(u64, u8, u64)> {
        self.call_async(|reply| Job::IncomingStoreTransientFailure {
            item_id,
            object_id,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) async fn incoming_store_not_allowed_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::IncomingStoreNotAllowed {
            item_id,
            object_id,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) async fn incoming_store_bad_failure_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
        queue_delete: bool,
    ) -> ItemResult<(u64, IncomingStoreBadOutcome)> {
        self.call_async(|reply| Job::IncomingStoreBadFailure {
            item_id,
            object_id,
            now_ms,
            queue_delete,
            reply,
        })
        .await
    }
    pub(crate) async fn write_piece_store_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        index: u32,
        sealed: Vec<u8>,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::WritePieceStore {
            item_id,
            object_id,
            index,
            sealed,
            reply,
        })
        .await
    }
    pub(crate) async fn complete_incoming_store_async(
        &self,
        item_id: Uuid,
        object_id: [u8; 16],
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call_async(|reply| Job::CompleteIncomingStore {
            item_id,
            object_id,
            now_ms,
            reply,
        })
        .await
    }
    pub(crate) fn mark_failed_incoming(
        &self,
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::MarkFailedIncoming {
            item_id,
            reason,
            now_ms,
            reply,
        })
    }
    pub(crate) fn set_incoming_paused(&self, item_id: Uuid, paused: bool) -> ItemResult<u64> {
        self.call(|reply| Job::SetPaused {
            item_id,
            paused,
            reply,
        })
    }
    pub(crate) fn read_own(&self, logical_id: Uuid) -> ItemResult<Vec<u8>> {
        self.call(|reply| Job::ReadOwn { logical_id, reply })
    }
    pub(crate) fn read_incoming_data(&self, item_id: Uuid) -> ItemResult<Vec<u8>> {
        self.call(|reply| Job::ReadIncomingData { item_id, reply })
    }
    pub(crate) fn read_incoming_thumbnail(&self, item_id: Uuid) -> ItemResult<Vec<u8>> {
        self.call(|reply| Job::ReadThumbnail { item_id, reply })
    }
    pub(crate) fn snapshot(&self) -> ItemResult<StoreSnapshot> {
        self.call_plain(|reply| Job::Snapshot { reply })
    }
    pub(crate) fn sweep(&self, now_ms: u64) -> ItemResult<usize> {
        self.call(|reply| Job::Sweep { now_ms, reply })
    }
    pub(crate) fn sweep_with_pages(
        &self,
        now_ms: u64,
        pages: Arc<crate::pages::PageStore>,
    ) -> ItemResult<usize> {
        self.call(|reply| Job::SweepWithPages {
            now_ms,
            pages,
            reply,
        })
    }
    /// Fail a page row after its header was refused (future or bad) or its page
    /// could not be stored; allowed even after the item bytes arrived.
    pub(crate) fn fail_page_incoming(
        &self,
        item_id: Uuid,
        reason: IncomingFailReason,
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::FailPageIncoming {
            item_id,
            reason,
            now_ms,
            reply,
        })
    }
    pub(crate) fn purge_page_items(
        &self,
        key: PageKey,
        label: Option<PageLabel>,
        before_version: Option<u64>,
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::PurgePageItems {
            key,
            label,
            before_version,
            now_ms,
            reply,
        })
    }
    pub(crate) fn cancel_older_page_items(
        &self,
        key: PageKey,
        label: PageLabel,
        new_version: u64,
        now_ms: u64,
    ) -> ItemResult<u64> {
        self.call(|reply| Job::CancelOlderPageItems {
            key,
            label,
            new_version,
            now_ms,
            reply,
        })
    }
    pub(crate) fn delete_item(&self, id: Uuid) -> ItemResult<DeleteOutcome> {
        self.call(|reply| Job::DeleteItem { id, reply })
    }
    pub(crate) fn prepare_visit_send(
        &self,
        contact: NodeId,
        key: PageKey,
        label: PageLabel,
        version: u64,
    ) -> ItemResult<bool> {
        self.call(|reply| Job::PrepareVisitSend {
            contact,
            key,
            label,
            version,
            ahead: false,
            reply,
        })
    }
    pub(crate) fn prepare_ahead_visit_send(
        &self,
        contact: NodeId,
        key: PageKey,
        label: PageLabel,
        version: u64,
    ) -> ItemResult<bool> {
        self.call(|reply| Job::PrepareVisitSend {
            contact,
            key,
            label,
            version,
            ahead: true,
            reply,
        })
    }
    pub(crate) fn cancel_visit_page(&self, key: PageKey, label: PageLabel) -> ItemResult<u64> {
        self.call(|reply| Job::CancelVisitPage { key, label, reply })
    }
    pub(crate) fn delete_all(&self, kind: Option<ItemKind>) -> ItemResult<DeleteOutcome> {
        self.call(|reply| Job::DeleteAll { kind, reply })
    }
    /// Delete a peer's items: incoming from them and outgoing to them. With `block_only`
    /// (a block), only incomplete incoming rows go; received photos stay like received texts.
    pub(crate) fn delete_for_peer(
        &self,
        peer: NodeId,
        block_only: bool,
    ) -> ItemResult<DeleteOutcome> {
        self.call(|reply| Job::DeleteForPeer {
            peer,
            block_only,
            reply,
        })
    }
    pub(crate) fn delete_for_group(&self, group: NodeId) -> ItemResult<DeleteOutcome> {
        self.call(|reply| Job::DeleteForGroup { group, reply })
    }
    /// Barrier: returns once every job queued before it has finished. Also syncs part
    /// files and saves batched piece writes (the route-gone case of design 4.3 step 5).
    pub(crate) fn flush(&self) -> ItemResult<u64> {
        self.call(|reply| Job::Flush { reply })
    }

    #[cfg(test)]
    #[cfg(test)]
    pub(crate) fn saves_for_test(&self) -> usize {
        self.call_plain(|reply| Job::Saves { reply }).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn advance_clock_for_test(&self, ms: u64) {
        self.call_plain(|reply| Job::AdvanceClock { ms, reply })
            .unwrap();
    }

    pub(crate) fn close(mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ItemStore {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::{ITEM_PIECE_BYTES as PIECE, Identity};
    use std::os::unix::fs::PermissionsExt;

    const NOW: u64 = 1_800_000_000_000;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = PathBuf::from(format!("/tmp/pw-items-{tag}-{}", Uuid::new_v4()));
            crate::storage::private_directory(&path).unwrap();
            Self(path)
        }
        fn items(&self) -> PathBuf {
            self.0.join("items")
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.items(), fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn peer() -> NodeId {
        Identity::generate().unwrap().id()
    }

    fn open(dir: &TempDir, identity: &Arc<Identity>) -> ItemStore {
        ItemStore::open(dir.items(), Arc::clone(identity), identity.id()).unwrap()
    }

    /// Two plain JPEG streams, the first 100 bytes long as `photo_meta(100)` says.
    fn make_item(total: usize) -> Vec<u8> {
        let jpeg = |len: usize| {
            let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02];
            bytes.extend((0..len.saturating_sub(8)).map(|i| ((i * 7 + 3) % 251) as u8));
            bytes.extend([0xFF, 0xD9]);
            bytes
        };
        let mut item = jpeg(total.min(100));
        item.extend(jpeg(total.saturating_sub(100).max(8)));
        item.truncate(total);
        item
    }

    #[test]
    fn a_finished_item_that_is_not_two_plain_jpegs_is_broken() {
        let dir = TempDir::new("jpeg");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        // Metadata segments in the picture, then in the preview.
        for at in [102, 2] {
            let id = Uuid::new_v4();
            let mut item = make_item(7000);
            item[at..at + 4].copy_from_slice(&[0xFF, 0xE1, 0x00, 0x02]);
            store
                .accept_incoming(accept_for(id, peer(), &item, [1; 32], NOW))
                .unwrap();
            for (index, piece) in seal_pieces(&id, &[1; 32], &item).into_iter().enumerate() {
                store.write_piece(id, index as u32, piece).unwrap();
            }
            assert!(store.complete_incoming(id, NOW + 1).is_err(), "{at}");
            assert_eq!(
                incoming(&store, &id).state,
                IncomingState::Failed(IncomingFailReason::Broken)
            );
            assert!(store.read_incoming_data(id).is_err());
        }
        store.close();
    }

    fn photo_meta(thumb: u32) -> StoredMeta {
        StoredMeta::Photo {
            thumbnail_len: thumb,
            width: 1280,
            height: 960,
            caption: None,
        }
    }

    fn accept_for(
        item_id: Uuid,
        sender: NodeId,
        item: &[u8],
        key: [u8; 32],
        created_ms: u64,
    ) -> AcceptIncoming {
        AcceptIncoming {
            item_id,
            sender,
            group_id: None,
            kind: ItemKind::Photo,
            meta: photo_meta(100),
            total_len: item.len() as u32,
            piece_size: PIECE as u32,
            piece_count: item.len().div_ceil(PIECE) as u16,
            hash: item_hash(item),
            expiry_ms: created_ms + 7 * 24 * 60 * 60 * 1000,
            key,
            created_ms,
            sent_at_ms: created_ms,
            store: None,
        }
    }

    fn seal_pieces(item_id: &Uuid, key: &[u8; 32], item: &[u8]) -> Vec<Vec<u8>> {
        let count = item.len().div_ceil(PIECE) as u16;
        let hash = item_hash(item);
        (0..u32::from(count))
            .map(|index| {
                let start = index as usize * PIECE;
                let end = ((index + 1) as usize * PIECE).min(item.len());
                seal_item_piece(
                    key,
                    item_id,
                    index,
                    count,
                    item.len() as u32,
                    &hash,
                    &item[start..end],
                )
                .unwrap()
            })
            .collect()
    }

    fn incoming(store: &ItemStore, item_id: &Uuid) -> IncomingRow {
        store
            .snapshot()
            .unwrap()
            .rows
            .into_iter()
            .find_map(|row| match row {
                Row::Incoming(r) if r.item_id == *item_id => Some(r),
                _ => None,
            })
            .expect("incoming row")
    }

    fn outgoing(store: &ItemStore, logical: &Uuid) -> Vec<OutgoingRow> {
        store
            .snapshot()
            .unwrap()
            .rows
            .into_iter()
            .filter_map(|row| match row {
                Row::Outgoing(r) if r.logical_id == *logical => Some(r),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn incoming_happy_path_and_thumbnail_before_complete() {
        let dir = TempDir::new("happy");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let sender = peer();
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [9_u8; 32];
        let rev0 = store.snapshot().unwrap().revision;
        assert!(
            rev0 >= 1 << 61 && rev0 <= i64::MAX as u64,
            "revision starts high"
        );
        assert_eq!(
            store
                .accept_incoming(accept_for(item_id, sender, &item, key, NOW))
                .unwrap(),
            AcceptOutcome::Accepted { revision: rev0 + 1 }
        );
        let pieces = seal_pieces(&item_id, &key, &item);
        // Out of order: piece 2, then 0. Thumbnail (first 100 bytes) readable after piece 0.
        store.write_piece(item_id, 2, pieces[2].clone()).unwrap();
        assert!(store.read_incoming_thumbnail(item_id).is_err());
        store.write_piece(item_id, 0, pieces[0].clone()).unwrap();
        assert_eq!(store.read_incoming_thumbnail(item_id).unwrap(), item[..100]);
        assert_eq!(
            incoming(&store, &item_id).received,
            vec![PieceRange::new(0, 1), PieceRange::new(2, 3)]
        );
        store.write_piece(item_id, 1, pieces[1].clone()).unwrap();
        store.complete_incoming(item_id, NOW + 1).unwrap();
        let row = incoming(&store, &item_id);
        assert_eq!(row.state, IncomingState::Received);
        assert!(row.key_sealed.is_none(), "key deleted on completion");
        assert_eq!(store.read_incoming_data(item_id).unwrap(), item);
        assert!(!dir.items().join(format!("{item_id}.part")).exists());
        assert!(dir.items().join(format!("{item_id}.final")).exists());
        assert!(store.snapshot().unwrap().revision > rev0 + 1);
        store.close();
    }

    #[test]
    fn tampered_piece_is_never_held() {
        let dir = TempDir::new("tamper");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [3_u8; 32];
        store
            .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
            .unwrap();
        let mut bad = seal_pieces(&item_id, &key, &item)[0].clone();
        bad[5] ^= 1;
        assert_eq!(
            store.write_piece(item_id, 0, bad).unwrap_err(),
            ItemStoreError::InvalidPiece
        );
        assert!(incoming(&store, &item_id).received.is_empty());
        let part = dir.items().join(format!("{item_id}.part"));
        assert!(!part.exists() || fs::metadata(part).unwrap().len() == 0);
        store.close();
    }

    #[test]
    fn crash_between_piece_write_and_index_save_then_restart() {
        let dir = TempDir::new("crash");
        let identity = Arc::new(Identity::generate().unwrap());
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [5_u8; 32];
        let pieces = seal_pieces(&item_id, &key, &item);
        {
            let store = open(&dir, &identity);
            store
                .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
                .unwrap();
            arm_fail_before_index_save(item_id);
            assert!(matches!(
                store
                    .write_piece(item_id, 0, pieces[0].clone())
                    .unwrap_err(),
                ItemStoreError::Io(_)
            ));
            // Piece bytes are on disk in the part file, but the saved index does not claim it.
            assert!(dir.items().join(format!("{item_id}.part")).exists());
            store.close();
        }
        let store = open(&dir, &identity);
        let row = incoming(&store, &item_id);
        assert!(
            row.received.is_empty(),
            "uncommitted piece must be asked for again"
        );
        assert_eq!(
            missing_item_ranges(row.piece_count, &row.received),
            vec![PieceRange::new(0, 3)]
        );
        store.write_piece(item_id, 0, pieces[0].clone()).unwrap();
        assert_eq!(
            incoming(&store, &item_id).received,
            vec![PieceRange::new(0, 1)]
        );
        store.close();
    }

    #[test]
    fn restart_mid_transfer_resumes() {
        let dir = TempDir::new("restart");
        let identity = Arc::new(Identity::generate().unwrap());
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [6_u8; 32];
        let pieces = seal_pieces(&item_id, &key, &item);
        let rev_before;
        {
            let store = open(&dir, &identity);
            store
                .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
                .unwrap();
            store.write_piece(item_id, 0, pieces[0].clone()).unwrap();
            store.write_piece(item_id, 2, pieces[2].clone()).unwrap();
            // Pieces are batched: flush (route gone) makes them durable before restart.
            store.flush().unwrap();
            rev_before = store.snapshot().unwrap().revision;
            store.close();
        }
        let store = open(&dir, &identity);
        let row = incoming(&store, &item_id);
        assert_eq!(
            row.received,
            vec![PieceRange::new(0, 1), PieceRange::new(2, 3)]
        );
        assert_ne!(store.snapshot().unwrap().revision, rev_before);
        store.write_piece(item_id, 1, pieces[1].clone()).unwrap();
        store.complete_incoming(item_id, NOW + 5).unwrap();
        assert_eq!(store.read_incoming_data(item_id).unwrap(), item);
        store.close();
    }

    #[allow(clippy::too_many_arguments)]
    fn add_visit_outgoing(
        store: &ItemStore,
        logical: Uuid,
        recipient: NodeId,
        wire: Uuid,
        page_key: pathweft_core::PageKey,
        label: &str,
        version: u64,
        created: u64,
        key: [u8; 32],
    ) -> Result<u64, ItemStoreError> {
        let header_len = 100u32;
        let item = vec![0x42u8; header_len as usize + 200];
        store.add_outgoing(AddOutgoing {
            logical_id: logical,
            kind: ItemKind::Page,
            meta: StoredMeta::Page {
                header_len,
                page_key,
                label: pathweft_core::PageLabel::parse(label).unwrap(),
                version,
                gone: false,
                visit: true,
            },
            group_id: None,
            recipients: vec![OutgoingRecipient {
                recipient,
                wire_item_id: wire,
                key,
            }],
            item,
            created_ms: created,
            expiry_ms: created + VISIT_ITEM_TTL_MS,
            ahead: false,
        })
    }

    #[test]
    fn visit_items_replace_running_transfers_keep_same_and_cancel_on_stop() {
        let dir = TempDir::new("visititems");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let signer = pathweft_core::SigningKey::from_seed([0x61; 32]).unwrap();
        let page_key = pathweft_core::PageKey::from_signing_key(&signer);
        let alice = peer();
        let one = Uuid::new_v4();
        add_visit_outgoing(
            &store,
            one,
            alice,
            Uuid::new_v4(),
            page_key,
            "one",
            1,
            NOW,
            [1; 32],
        )
        .unwrap();
        // A transfer already sending is still the same transfer: no restart.
        store
            .mark_outgoing(one, alice, OutgoingState::Sending, Some(0))
            .unwrap();
        assert!(
            !store
                .prepare_visit_send(
                    alice,
                    page_key,
                    pathweft_core::PageLabel::parse("one").unwrap(),
                    1
                )
                .unwrap()
        );
        let rows: Vec<_> = store
            .snapshot()
            .unwrap()
            .rows
            .into_iter()
            .filter_map(|row| match row {
                Row::Outgoing(r) if r.meta.is_visit() => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].dropped);
        // A tap on another page replaces the sending visit item.
        assert!(
            store
                .prepare_visit_send(
                    alice,
                    page_key,
                    pathweft_core::PageLabel::parse("two").unwrap(),
                    1
                )
                .unwrap()
        );
        let rows: Vec<_> = store
            .snapshot()
            .unwrap()
            .rows
            .into_iter()
            .filter_map(|row| match row {
                Row::Outgoing(r) if r.meta.is_visit() => Some(r),
                _ => None,
            })
            .collect();
        assert!(rows.iter().all(|r| r.dropped));
        let two = Uuid::new_v4();
        add_visit_outgoing(
            &store,
            two,
            alice,
            Uuid::new_v4(),
            page_key,
            "two",
            1,
            NOW + 1,
            [2; 32],
        )
        .unwrap();
        // Stop publishing cancels a sending visit item too.
        store
            .mark_outgoing(two, alice, OutgoingState::Sending, Some(0))
            .unwrap();
        store
            .cancel_visit_page(page_key, pathweft_core::PageLabel::parse("two").unwrap())
            .unwrap();
        assert!(store.snapshot().unwrap().rows.iter().all(|row| match row {
            Row::Outgoing(r) if r.meta.is_visit() => r.dropped,
            _ => true,
        }));
        // Eight running visits in all: a ninth drops the oldest without progress.
        let contacts: Vec<NodeId> = (0..8).map(|_| peer()).collect();
        let mut logicals = Vec::new();
        for (i, contact) in contacts.iter().enumerate() {
            let logical = Uuid::new_v4();
            logicals.push(logical);
            add_visit_outgoing(
                &store,
                logical,
                *contact,
                Uuid::new_v4(),
                page_key,
                "menu",
                1,
                NOW + 10 + i as u64,
                [3; 32],
            )
            .unwrap();
        }
        // The oldest has progress; the next oldest without progress goes.
        store
            .mark_outgoing(logicals[0], contacts[0], OutgoingState::Sending, Some(2))
            .unwrap();
        let ninth = peer();
        assert!(
            store
                .prepare_visit_send(
                    ninth,
                    page_key,
                    pathweft_core::PageLabel::parse("menu").unwrap(),
                    1
                )
                .unwrap()
        );
        let snap = store.snapshot().unwrap();
        let visits: Vec<_> = snap
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Outgoing(r) if r.meta.is_visit() => Some(r),
                _ => None,
            })
            .collect();
        let running: Vec<_> = visits
            .iter()
            .filter(|r| {
                !r.dropped && matches!(r.state, OutgoingState::Waiting | OutgoingState::Sending)
            })
            .collect();
        assert_eq!(running.len(), 7, "room made for the ninth");
        assert!(
            !visits.iter().any(|r| r.logical_id == logicals[1]),
            "oldest without progress went"
        );
        assert!(
            !visits
                .iter()
                .find(|r| r.logical_id == logicals[0])
                .unwrap()
                .dropped,
            "the one with progress stayed"
        );
        assert!(
            visits
                .iter()
                .find(|r| r.logical_id == logicals[7])
                .is_some_and(|r| !r.dropped)
        );
        store.close();
    }

    #[test]
    fn ended_visit_rows_leave_no_row_file_or_space_and_queue_server_delete() {
        let dir = TempDir::new("visitend");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let signer = pathweft_core::SigningKey::from_seed([0x62; 32]).unwrap();
        let page_key = pathweft_core::PageKey::from_signing_key(&signer);
        let alice = peer();
        let before = store.snapshot().unwrap().space.used;
        let mut servers = Vec::new();
        let scenarios = ["done", "refusal", "expiry", "cancel"];
        for (i, scenario) in scenarios.iter().enumerate() {
            let label = format!("v{i}");
            let logical = Uuid::new_v4();
            let wire = Uuid::new_v4();
            add_visit_outgoing(
                &store, logical, alice, wire, page_key, &label, 1, NOW, [4; 32],
            )
            .unwrap();
            let place = store_ref(0x70 + i as u8, false, NOW, 0);
            servers.push(place.object_id);
            store
                .set_outgoing_store(logical, alice, Some(place))
                .unwrap();
            assert!(store.snapshot().unwrap().space.used > before, "{scenario}");
            assert!(dir.items().join(format!("{logical}.final")).exists());
            match *scenario {
                "done" => {
                    store
                        .mark_outgoing(logical, alice, OutgoingState::Sent, Some(0))
                        .unwrap();
                }
                "refusal" => {
                    store
                        .mark_outgoing(
                            logical,
                            alice,
                            OutgoingState::Failed(OutgoingFailReason::Refused),
                            None,
                        )
                        .unwrap();
                }
                "expiry" => {
                    store.sweep(NOW + VISIT_ITEM_TTL_MS).unwrap();
                }
                "cancel" => {
                    store
                        .cancel_visit_page(
                            page_key,
                            pathweft_core::PageLabel::parse(&label).unwrap(),
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let snap = store.snapshot().unwrap();
            assert!(
                snap.rows.iter().all(|row| match row {
                    Row::Outgoing(r) => r.logical_id != logical,
                    _ => true,
                }),
                "{scenario}: ended visit row stayed"
            );
            assert!(
                !dir.items().join(format!("{logical}.final")).exists(),
                "{scenario}: visit file stayed"
            );
            assert_eq!(
                snap.space.used, before,
                "{scenario}: ended visit row still counts as space"
            );
            assert!(
                snap.store_deletes
                    .iter()
                    .any(|delete| delete.object_id == place.object_id),
                "{scenario}: server copy delete not queued"
            );
        }
        store.close();
    }

    fn add_outgoing_for(
        store: &ItemStore,
        logical: Uuid,
        recipient: NodeId,
        wire: Uuid,
        item: &[u8],
        key: [u8; 32],
    ) -> Result<u64, ItemStoreError> {
        store.add_outgoing(AddOutgoing {
            logical_id: logical,
            kind: ItemKind::Photo,
            meta: photo_meta(100),
            group_id: None,
            recipients: vec![OutgoingRecipient {
                recipient,
                wire_item_id: wire,
                key,
            }],
            item: item.to_vec(),
            created_ms: NOW,
            expiry_ms: NOW + 7 * 24 * 60 * 60 * 1000,
            ahead: false,
        })
    }

    #[test]
    fn a_row_without_a_new_piece_for_a_day_fails_and_can_be_offered_again() {
        let dir = TempDir::new("stalled");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let alice = peer();
        let item = make_item(7000);
        let id = Uuid::new_v4();
        let offer = accept_for(id, alice, &item, [1; 32], NOW);
        store.accept_incoming(offer.clone()).unwrap();
        store.advance_clock_for_test(DAY_MS - 60_000);
        let piece = seal_pieces(&id, &[1; 32], &item).remove(0);
        store.write_piece(id, 0, piece).unwrap();
        store.advance_clock_for_test(DAY_MS - 60_000);
        store.sweep(NOW + 2 * DAY_MS).unwrap();
        assert!(
            incoming(&store, &id).state.is_incomplete(),
            "a piece counts"
        );
        store.advance_clock_for_test(120_000);
        store.sweep(NOW + 2 * DAY_MS).unwrap();
        assert_eq!(
            incoming(&store, &id).state,
            IncomingState::Failed(IncomingFailReason::Stalled)
        );
        assert!(matches!(
            store.accept_incoming(offer).unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        assert_eq!(incoming(&store, &id).state, IncomingState::Receiving);
        assert_eq!(store.snapshot().unwrap().rows.len(), 1);
        store.close();
    }

    #[test]
    fn a_new_offer_takes_the_place_of_the_oldest_quiet_one() {
        let dir = TempDir::new("places");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(7000);
        let senders: Vec<NodeId> = (0..5).map(|_| peer()).collect();
        let offer = |id, sender| accept_for(id, sender, &item, [1; 32], NOW);
        let ids: Vec<Uuid> = (0..8).map(|_| Uuid::new_v4()).collect();
        for (at, id) in ids.iter().enumerate() {
            store.accept_incoming(offer(*id, senders[at / 2])).unwrap();
            store.advance_clock_for_test(1000);
        }
        // Every place moved lately: nothing is kept of the new offer.
        for sender in [senders[0], senders[4]] {
            let id = Uuid::new_v4();
            assert!(matches!(
                store.accept_incoming(offer(id, sender)).unwrap(),
                AcceptOutcome::Busy { .. }
            ));
        }
        assert_eq!(store.snapshot().unwrap().rows.len(), 8);
        store.advance_clock_for_test(10 * 60_000);
        let stalled = IncomingState::Failed(IncomingFailReason::Stalled);
        // A sender over its own two gives up its own oldest, not another's.
        assert!(matches!(
            store
                .accept_incoming(offer(Uuid::new_v4(), senders[1]))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        assert_eq!(incoming(&store, &ids[2]).state, stalled);
        assert!(incoming(&store, &ids[0]).state.is_incomplete());
        // All places full: the oldest quiet one of anybody goes.
        assert!(matches!(
            store
                .accept_incoming(offer(Uuid::new_v4(), senders[4]))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        assert_eq!(incoming(&store, &ids[0]).state, stalled);
        store.close();
    }

    #[test]
    fn limits_incomplete_counts_and_default_values() {
        assert_eq!(ItemLimits::default().max_incomplete_per_sender, 2);
        assert_eq!(ItemLimits::default().max_incomplete_total, 8);
        assert_eq!(ItemLimits::default().max_bytes_per_chat, 16 * 1024 * 1024);
        assert_eq!(ItemLimits::default().max_bytes_total, 64 * 1024 * 1024);
        assert_eq!(ItemLimits::default().max_waiting_to_send, 20);
        let dir = TempDir::new("limits");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let alice = peer();
        let bob = peer();
        let item = make_item(7000);
        for _ in 0..2 {
            assert!(matches!(
                store
                    .accept_incoming(accept_for(Uuid::new_v4(), alice, &item, [1; 32], NOW))
                    .unwrap(),
                AcceptOutcome::Accepted { .. }
            ));
        }
        let third = Uuid::new_v4();
        assert!(matches!(
            store
                .accept_incoming(accept_for(third, alice, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::Busy { .. }
        ));
        assert_eq!(store.snapshot().unwrap().rows.len(), 2);
        // Another sender still has room.
        assert!(matches!(
            store
                .accept_incoming(accept_for(Uuid::new_v4(), bob, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        store.close();
    }

    #[test]
    fn limits_bytes_per_chat_total_and_waiting_to_send() {
        let dir = TempDir::new("bytes");
        let identity = Arc::new(Identity::generate().unwrap());
        let limits = ItemLimits {
            max_bytes_per_chat: 10_000,
            max_bytes_total: 100_000,
            max_waiting_to_send: 2,
            ..ItemLimits::default()
        };
        let store =
            ItemStore::open_with_limits(dir.items(), Arc::clone(&identity), identity.id(), limits)
                .unwrap();
        let alice = peer();
        let item = make_item(7000);
        // First 7,000-byte item fits the chat; the second would exceed 10,000 for that chat.
        store
            .accept_incoming(accept_for(Uuid::new_v4(), alice, &item, [1; 32], NOW))
            .unwrap();
        let refused_id = Uuid::new_v4();
        // Complete the first so its bytes count at full total, then a second from Alice refuses.
        let first_id = {
            let snap = store.snapshot().unwrap();
            match &snap.rows[0] {
                Row::Incoming(r) => r.item_id,
                _ => unreachable!(),
            }
        };
        for (i, piece) in seal_pieces(&first_id, &[1; 32], &item)
            .into_iter()
            .enumerate()
        {
            store.write_piece(first_id, i as u32, piece).unwrap();
        }
        store.complete_incoming(first_id, NOW + 1).unwrap();
        assert!(matches!(
            store
                .accept_incoming(accept_for(refused_id, alice, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::RefusedFull { .. }
        ));
        // Own copies count too: two waiting sends fit, the third is queue-full.
        for _ in 0..2 {
            add_outgoing_for(
                &store,
                Uuid::new_v4(),
                peer(),
                Uuid::new_v4(),
                &item[..1000],
                [2; 32],
            )
            .unwrap();
        }
        assert_eq!(
            add_outgoing_for(
                &store,
                Uuid::new_v4(),
                peer(),
                Uuid::new_v4(),
                &item[..1000],
                [2; 32]
            )
            .unwrap_err(),
            ItemStoreError::QueueFull
        );
        assert_eq!(store.snapshot().unwrap().space.waiting_to_send, 2);
        store.close();
    }

    #[test]
    fn outgoing_retry_makes_new_wire_id_and_key_and_ended_key_is_gone() {
        let dir = TempDir::new("retry");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let recipient = peer();
        let logical = Uuid::new_v4();
        let wire1 = Uuid::new_v4();
        let item = make_item(7000);
        add_outgoing_for(&store, logical, recipient, wire1, &item, [4; 32]).unwrap();
        assert_eq!(store.read_own(logical).unwrap(), item);
        // Serving a piece is deterministic and opens under the first key.
        let sealed = store.outgoing_piece(wire1, 1).unwrap();
        assert_eq!(
            &*open_item_piece(&[4; 32], &wire1, 1, 3, 7000, &item_hash(&item), &sealed).unwrap(),
            &item[3072..6144]
        );
        store
            .mark_outgoing(
                logical,
                recipient,
                OutgoingState::Failed(OutgoingFailReason::NoRoom),
                None,
            )
            .unwrap();
        let ended = outgoing(&store, &logical);
        assert!(
            ended[0].key_sealed.is_none(),
            "ended key deleted on the sender side"
        );
        assert!(store.outgoing_piece(wire1, 0).is_err());
        // Retry: stable logical (app row) id, NEW wire id and key.
        let wire2 = Uuid::new_v4();
        store
            .retry_outgoing(logical, vec![(recipient, wire2, [8; 32])], NOW + 1000)
            .unwrap();
        let retried = outgoing(&store, &logical);
        assert_eq!(retried[0].logical_id, logical);
        assert_eq!(retried[0].wire_item_id, wire2);
        assert_ne!(retried[0].wire_item_id, wire1);
        assert!(retried[0].key_sealed.is_some());
        assert_eq!(retried[0].state, OutgoingState::Waiting);
        let sealed2 = store.outgoing_piece(wire2, 0).unwrap();
        assert_eq!(
            &*open_item_piece(&[8; 32], &wire2, 0, 3, 7000, &item_hash(&item), &sealed2).unwrap(),
            &item[..3072]
        );
        assert!(store.outgoing_piece(wire1, 0).is_err());
        // A sent row cannot be retried.
        store
            .mark_outgoing(logical, recipient, OutgoingState::Sent, Some(3))
            .unwrap();
        assert_eq!(
            store
                .retry_outgoing(
                    logical,
                    vec![(recipient, Uuid::new_v4(), [1; 32])],
                    NOW + 2000
                )
                .unwrap_err(),
            ItemStoreError::NotRetryable
        );
        store.close();
    }

    #[test]
    fn expiry_sweep_and_failed_row_removal() {
        let dir = TempDir::new("expiry");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let store = open_sim(&dir, &identity, &boot, NOW);
        let sender = peer();
        let item = make_item(7000);
        let key = [2; 32];
        // Incomplete incoming expiring at NOW+1000.
        let item_id = Uuid::new_v4();
        let mut req = accept_for(item_id, sender, &item, key, NOW);
        req.expiry_ms = NOW + 1000;
        store.accept_incoming(req).unwrap();
        store
            .write_piece(item_id, 0, seal_pieces(&item_id, &key, &item)[0].clone())
            .unwrap();
        *boot.lock().unwrap() = NOW + 999;
        assert_eq!(store.sweep(NOW + 999).unwrap(), 0);
        *boot.lock().unwrap() = NOW + 1000;
        assert_eq!(store.sweep(NOW + 1000).unwrap(), 1);
        let row = incoming(&store, &item_id);
        assert_eq!(
            row.state,
            IncomingState::Failed(IncomingFailReason::Expired)
        );
        assert!(row.key_sealed.is_none() && row.received.is_empty());
        assert!(!dir.items().join(format!("{item_id}.part")).exists());
        // Failed rows with no data go after 7 days.
        *boot.lock().unwrap() = NOW + 1000 + FAILED_INCOMING_TTL_MS - 1;
        assert_eq!(
            store
                .sweep(NOW + 1000 + FAILED_INCOMING_TTL_MS - 1)
                .unwrap(),
            0
        );
        *boot.lock().unwrap() = NOW + 1000 + FAILED_INCOMING_TTL_MS;
        assert_eq!(store.sweep(NOW + 1000 + FAILED_INCOMING_TTL_MS).unwrap(), 1);
        assert!(store.snapshot().unwrap().rows.is_empty());
        // Outgoing waiting past expiry fails expired, key gone, file kept for retry.
        let logical = Uuid::new_v4();
        let recipient = peer();
        add_outgoing_for(&store, logical, recipient, Uuid::new_v4(), &item, [3; 32]).unwrap();
        let expiry = outgoing(&store, &logical)[0].expiry_ms;
        *boot.lock().unwrap() = expiry;
        assert_eq!(store.sweep(expiry).unwrap(), 1);
        let row = outgoing(&store, &logical);
        assert_eq!(
            row[0].state,
            OutgoingState::Failed(OutgoingFailReason::Expired)
        );
        assert!(row[0].key_sealed.is_none());
        assert!(dir.items().join(format!("{logical}.final")).exists());
        store.close();
    }

    #[test]
    fn group_received_expires_after_30_days_personal_stays() {
        let dir = TempDir::new("groupttl");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let store = open_sim(&dir, &identity, &boot, NOW);
        let item = make_item(1000);
        let key = [7; 32];
        for group in [true, false] {
            let item_id = Uuid::new_v4();
            let mut req = accept_for(item_id, peer(), &item, key, NOW);
            if group {
                req.group_id = Some(peer());
            }
            // Photo meta thumbnail 100 must be < total 1000: ok.
            store.accept_incoming(req).unwrap();
            store
                .write_piece(item_id, 0, seal_pieces(&item_id, &key, &item)[0].clone())
                .unwrap();
            store.complete_incoming(item_id, NOW).unwrap();
        }
        // Own photos: a group photo goes at its 30-day expiry with its file;
        // a personal photo (even with its offer expiry passed) stays.
        let group_logical = Uuid::new_v4();
        let group_recipient = peer();
        let group_wire = Uuid::new_v4();
        store
            .add_outgoing(AddOutgoing {
                logical_id: group_logical,
                kind: ItemKind::Photo,
                meta: photo_meta(100),
                group_id: Some(peer()),
                recipients: vec![OutgoingRecipient {
                    recipient: group_recipient,
                    wire_item_id: group_wire,
                    key: [9; 32],
                }],
                item: item.clone(),
                created_ms: NOW,
                expiry_ms: NOW + GROUP_RECEIVED_TTL_MS,
                ahead: false,
            })
            .unwrap();
        let personal_logical = Uuid::new_v4();
        let personal_recipient = peer();
        let personal_wire = Uuid::new_v4();
        store
            .add_outgoing(AddOutgoing {
                logical_id: personal_logical,
                kind: ItemKind::Photo,
                meta: photo_meta(100),
                group_id: None,
                recipients: vec![OutgoingRecipient {
                    recipient: personal_recipient,
                    wire_item_id: personal_wire,
                    key: [8; 32],
                }],
                item: item.clone(),
                created_ms: NOW,
                expiry_ms: NOW + 7 * 24 * 60 * 60 * 1000,
                ahead: false,
            })
            .unwrap();
        store
            .mark_outgoing(
                personal_logical,
                personal_recipient,
                OutgoingState::Sent,
                Some(1),
            )
            .unwrap();
        store
            .mark_outgoing(group_logical, group_recipient, OutgoingState::Sent, Some(1))
            .unwrap();
        let group_file = dir.items().join(format!("{group_logical}.final"));
        let personal_file = dir.items().join(format!("{personal_logical}.final"));
        assert!(group_file.exists() && personal_file.exists());
        // A raw clock far ahead for one sweep drops nothing already sent: held
        // deletions go by trusted time alone.
        let day = 24 * 60 * 60 * 1000_u64;
        assert_eq!(store.sweep(NOW + 10 * 365 * day).unwrap(), 0);
        let rows = store.snapshot().unwrap().rows;
        assert_eq!(rows.len(), 4, "a raw clock jump dropped rows");
        assert!(group_file.exists() && personal_file.exists());
        *boot.lock().unwrap() = NOW + GROUP_RECEIVED_TTL_MS;
        assert_eq!(store.sweep(NOW + GROUP_RECEIVED_TTL_MS).unwrap(), 2);
        let rows = store.snapshot().unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[0], Row::Incoming(r) if r.group_id.is_none()));
        assert!(
            matches!(&rows[1], Row::Outgoing(r) if r.logical_id == personal_logical && r.group_id.is_none())
        );
        assert!(!group_file.exists(), "the own group photo file was kept");
        assert!(
            personal_file.exists(),
            "the personal photo file was deleted"
        );
        assert!(rows.iter().all(|row| match row {
            Row::Outgoing(r) => r.logical_id != group_logical,
            Row::Incoming(r) => r.group_id.is_none(),
        }));
        store.close();
    }

    #[test]
    fn group_page_rows_stay_while_the_page_exists_and_go_after_delete() {
        let dir = TempDir::new("grouppage");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let store = open_sim(&dir, &identity, &boot, NOW);
        let pages = crate::pages::PageStore::open(
            &dir.0.join("control.sock"),
            Arc::clone(&identity),
            identity.id(),
        )
        .unwrap();
        let html = b"<p>page</p>";
        let header = pages.publish("", "Hello", "", 0, html, NOW).unwrap().header;
        let meta = StoredMeta::Page {
            header_len: header.bytes().len() as u32,
            page_key: header.page_key,
            label: header.label.clone(),
            version: header.page_version,
            gone: header.gone,
            visit: false,
        };
        let mut item = header.bytes().to_vec();
        item.extend_from_slice(html);
        let key = [7; 32];
        // One own group page row, sent.
        let group_logical = Uuid::new_v4();
        let group_recipient = peer();
        store
            .add_outgoing(AddOutgoing {
                logical_id: group_logical,
                kind: ItemKind::Page,
                meta: meta.clone(),
                group_id: Some(peer()),
                recipients: vec![OutgoingRecipient {
                    recipient: group_recipient,
                    wire_item_id: Uuid::new_v4(),
                    key: [9; 32],
                }],
                item: item.clone(),
                created_ms: NOW,
                expiry_ms: NOW + GROUP_RECEIVED_TTL_MS,
                ahead: false,
            })
            .unwrap();
        store
            .mark_outgoing(group_logical, group_recipient, OutgoingState::Sent, Some(1))
            .unwrap();
        // One received group page row.
        let item_id = Uuid::new_v4();
        let group = peer();
        store
            .accept_incoming(AcceptIncoming {
                item_id,
                sender: peer(),
                group_id: Some(group),
                kind: ItemKind::Page,
                meta,
                total_len: item.len() as u32,
                piece_size: PIECE as u32,
                piece_count: item.len().div_ceil(PIECE) as u16,
                hash: item_hash(&item),
                expiry_ms: NOW + GROUP_RECEIVED_TTL_MS,
                key,
                created_ms: NOW,
                sent_at_ms: NOW,
                store: None,
            })
            .unwrap();
        for (index, piece) in seal_pieces(&item_id, &key, &item).into_iter().enumerate() {
            store.write_piece(item_id, index as u32, piece).unwrap();
        }
        store.complete_incoming(item_id, NOW).unwrap();
        assert_eq!(store.snapshot().unwrap().rows.len(), 2);
        // 30 days on, with the page still stored: both group rows stay.
        *boot.lock().unwrap() = NOW + GROUP_RECEIVED_TTL_MS;
        let then = NOW + GROUP_RECEIVED_TTL_MS;
        assert_eq!(store.sweep_with_pages(then, Arc::clone(&pages)).unwrap(), 0);
        assert_eq!(store.snapshot().unwrap().rows.len(), 2);
        // Once the stored page is gone, the same sweep drops both rows.
        pages.delete(&header.page_key, &header.label).unwrap();
        assert_eq!(store.sweep_with_pages(then, Arc::clone(&pages)).unwrap(), 2);
        assert!(store.snapshot().unwrap().rows.is_empty());
        store.close();
    }

    fn complete_incoming_for(
        store: &ItemStore,
        sender: NodeId,
        item: &[u8],
        key: [u8; 32],
    ) -> Uuid {
        let item_id = Uuid::new_v4();
        store
            .accept_incoming(accept_for(item_id, sender, item, key, NOW))
            .unwrap();
        for (i, piece) in seal_pieces(&item_id, &key, item).into_iter().enumerate() {
            store.write_piece(item_id, i as u32, piece).unwrap();
        }
        store.complete_incoming(item_id, NOW + 1).unwrap();
        item_id
    }

    /// Pieces are saved every eight, so a crash can lose some: what was not saved
    /// reads as missing afterwards, is asked for again, and the item completes.
    #[test]
    fn after_a_crash_unsaved_pieces_are_missing_and_can_be_taken_again() {
        let (dir, copy) = (TempDir::new("crash"), TempDir::new("crashed"));
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(12 * PIECE);
        let (item_id, key) = (Uuid::new_v4(), [1; 32]);
        store
            .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
            .unwrap();
        let pieces = seal_pieces(&item_id, &key, &item);
        for (index, piece) in pieces.iter().enumerate().take(11) {
            store
                .write_piece(item_id, index as u32, piece.clone())
                .unwrap();
        }
        // The phone dies here: what is on disk now is all there is.
        crate::storage::private_directory(&copy.items()).unwrap();
        for entry in fs::read_dir(dir.items()).unwrap().flatten() {
            fs::copy(entry.path(), copy.items().join(entry.file_name())).unwrap();
        }
        let store = open(&copy, &identity);
        let held = |store: &ItemStore| match &store.snapshot().unwrap().rows[0] {
            Row::Incoming(row) => missing_item_ranges(row.piece_count, &row.received),
            Row::Outgoing(_) => panic!("incoming"),
        };
        assert_eq!(held(&store), vec![PieceRange { start: 8, end: 12 }]);
        for index in 8..12 {
            store
                .write_piece(item_id, index, pieces[index as usize].clone())
                .unwrap();
        }
        store.complete_incoming(item_id, NOW + 1).unwrap();
        assert_eq!(store.read_incoming_data(item_id).unwrap(), item);
    }

    #[test]
    fn a_deleted_item_is_remembered_until_a_day_after_its_expiry() {
        let dir = TempDir::new("tombstone");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let sender = peer();
        let item = make_item(7000);
        let item_id = complete_incoming_for(&store, sender, &item, [1; 32]);
        store.delete_item(item_id).unwrap();
        store.close();
        let store = open(&dir, &identity);
        assert_eq!(store.snapshot().unwrap().deleted.len(), 1);
        // The same offer again: nothing is made of it.
        let again = store
            .accept_incoming(accept_for(item_id, sender, &item, [1; 32], NOW))
            .unwrap();
        assert!(matches!(again, AcceptOutcome::AlreadyKnown { .. }));
        assert!(store.snapshot().unwrap().rows.is_empty());
        let expiry = NOW + 7 * DAY_MS;
        store.sweep(expiry + DAY_MS - 1).unwrap();
        assert_eq!(store.snapshot().unwrap().deleted.len(), 1);
        store.sweep(expiry + DAY_MS).unwrap();
        assert!(store.snapshot().unwrap().deleted.is_empty());
    }

    #[test]
    fn a_sender_with_many_deleted_items_cannot_push_out_the_others() {
        let of = |sender| Tombstone {
            sender,
            item_id: Uuid::new_v4(),
            group_id: None,
            expiry_ms: NOW,
        };
        let (quiet, mut list) = (peer(), Vec::new());
        let kept = of(quiet);
        remember_deleted(&mut list, kept);
        let loud = peer();
        for _ in 0..2 * MAX_TOMBSTONES {
            remember_deleted(&mut list, of(loud));
        }
        assert_eq!(list.len(), 1 + MAX_TOMBSTONES_PER_SENDER);
        // Many loud senders fill the list: it stays bounded and the quiet one stays.
        for _ in 0..16 {
            let loud = peer();
            for _ in 0..MAX_TOMBSTONES_PER_SENDER {
                remember_deleted(&mut list, of(loud));
            }
        }
        assert_eq!(list.len(), MAX_TOMBSTONES);
        assert!(list.contains(&kept));
    }

    #[test]
    fn deletion_by_peer_block_group_and_item_removes_files() {
        let dir = TempDir::new("delete");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let alice = peer();
        let bob = peer();
        let item = make_item(7000);
        let alice_item = complete_incoming_for(&store, alice, &item, [1; 32]);
        let bob_item = complete_incoming_for(&store, bob, &item, [1; 32]);
        let logical = Uuid::new_v4();
        add_outgoing_for(&store, logical, alice, Uuid::new_v4(), &item, [2; 32]).unwrap();
        // Block: received incoming stays, incomplete incoming and outgoing to Alice go.
        let incomplete_id = Uuid::new_v4();
        store
            .accept_incoming(accept_for(incomplete_id, alice, &item, [3; 32], NOW))
            .unwrap();
        store
            .write_piece(
                incomplete_id,
                0,
                seal_pieces(&incomplete_id, &[3; 32], &item)[0].clone(),
            )
            .unwrap();
        let blocked = store.delete_for_peer(alice, true).unwrap();
        assert!(blocked.found);
        assert!(dir.items().join(format!("{bob_item}.final")).exists());
        assert!(
            dir.items().join(format!("{alice_item}.final")).exists(),
            "received stays on block"
        );
        assert!(!dir.items().join(format!("{incomplete_id}.part")).exists());
        assert!(
            !dir.items().join(format!("{logical}.final")).exists(),
            "outgoing to blocked peer gone"
        );
        assert!(outgoing(&store, &logical).is_empty());
        // Chat/contact deletion removes Alice's received item and its file.
        let gone = store.delete_for_peer(alice, false).unwrap();
        assert!(gone.found && gone.freed >= 7000);
        assert!(!dir.items().join(format!("{alice_item}.final")).exists());
        assert_eq!(incoming(&store, &bob_item).state, IncomingState::Received);
        // Delete one by id, then the rest.
        let one = store.delete_item(bob_item).unwrap();
        assert!(one.found);
        assert!(!dir.items().join(format!("{bob_item}.final")).exists());
        assert!(store.snapshot().unwrap().rows.is_empty());
        assert!(!store.delete_item(bob_item).unwrap().found);
        store.close();
    }

    #[test]
    fn delete_all_by_kind_and_group_chat() {
        let dir = TempDir::new("delall");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(7000);
        complete_incoming_for(&store, peer(), &item, [1; 32]);
        // A voice incoming item in a group chat.
        let voice_item = make_item(4000);
        let vkey = [5; 32];
        let vid = Uuid::new_v4();
        let group = peer();
        store
            .accept_incoming(AcceptIncoming {
                item_id: vid,
                sender: peer(),
                group_id: Some(group),
                kind: ItemKind::Voice,
                meta: StoredMeta::Voice {
                    waveform_len: 64,
                    duration_ms: 5000,
                },
                total_len: voice_item.len() as u32,
                piece_size: PIECE as u32,
                piece_count: voice_item.len().div_ceil(PIECE) as u16,
                hash: item_hash(&voice_item),
                expiry_ms: NOW + 100_000,
                key: vkey,
                created_ms: NOW,
                sent_at_ms: NOW,
                store: None,
            })
            .unwrap();
        for (i, piece) in seal_pieces(&vid, &vkey, &voice_item)
            .into_iter()
            .enumerate()
        {
            // Voice pieces use the same seal/open helpers with the voice total/hash.
            store.write_piece(vid, i as u32, piece).unwrap();
        }
        store.complete_incoming(vid, NOW + 1).unwrap();
        assert_eq!(
            store.read_incoming_thumbnail(vid).unwrap(),
            voice_item[..64]
        );
        let photos = store.delete_all(Some(ItemKind::Photo)).unwrap();
        assert_eq!(photos.count, 1);
        assert_eq!(store.snapshot().unwrap().rows.len(), 1);
        let group_gone = store.delete_for_group(group).unwrap();
        assert!(group_gone.found);
        assert!(!dir.items().join(format!("{vid}.final")).exists());
        assert!(store.snapshot().unwrap().rows.is_empty());
        store.close();
    }

    #[test]
    fn damaged_and_newer_index_moved_aside_not_fatal() {
        let dir = TempDir::new("damaged");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        {
            let store = open(&dir, &identity);
            complete_incoming_for(&store, peer(), &item, [1; 32]);
            store.close();
        }
        // Corrupt the index bytes.
        fs::write(dir.items().join("index.json"), b"{not json").unwrap();
        // write_private_state files are 0600; fs::write rewrote an existing file keeping mode.
        {
            let store = open(&dir, &identity);
            assert!(store.snapshot().unwrap().rows.is_empty());
            let aside = store
                .moved_aside
                .clone()
                .expect("damaged index moved aside");
            assert!(aside.exists());
            assert!(
                aside
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("index.corrupt-")
            );
            // The node keeps working.
            complete_incoming_for(&store, peer(), &item, [1; 32]);
            store.close();
        }
        // A newer version is also moved aside, never interpreted.
        fs::write(
            dir.items().join("index.json"),
            br#"{"version":99,"rows":[]}"#,
        )
        .unwrap();
        let store = open(&dir, &identity);
        assert!(store.snapshot().unwrap().rows.is_empty());
        assert!(store.moved_aside.is_some());
        store.close();
        // At most one corrupt index is kept.
        let corrupt = fs::read_dir(dir.items())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("index.corrupt-")
            })
            .count();
        assert_eq!(corrupt, 1);
    }

    #[test]
    fn failing_write_is_not_reported_held_and_retry_after_fix_works() {
        let dir = TempDir::new("readonly");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [4; 32];
        store
            .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
            .unwrap();
        let part = dir.items().join(format!("{item_id}.part"));
        fs::set_permissions(&part, fs::Permissions::from_mode(0o400)).unwrap();
        let pieces = seal_pieces(&item_id, &key, &item);
        assert!(matches!(
            store
                .write_piece(item_id, 0, pieces[0].clone())
                .unwrap_err(),
            ItemStoreError::Io(_)
        ));
        fs::set_permissions(&part, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(incoming(&store, &item_id).received.is_empty());
        store.write_piece(item_id, 0, pieces[0].clone()).unwrap();
        assert_eq!(
            incoming(&store, &item_id).received,
            vec![PieceRange::new(0, 1)]
        );
        store.close();
    }

    #[test]
    fn own_group_copy_counts_once_in_space() {
        let dir = TempDir::new("ownspace");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(10_000);
        let logical = Uuid::new_v4();
        let group = peer();
        store
            .add_outgoing(AddOutgoing {
                logical_id: logical,
                kind: ItemKind::Photo,
                meta: photo_meta(100),
                group_id: Some(group),
                recipients: vec![
                    OutgoingRecipient {
                        recipient: peer(),
                        wire_item_id: Uuid::new_v4(),
                        key: [1; 32],
                    },
                    OutgoingRecipient {
                        recipient: peer(),
                        wire_item_id: Uuid::new_v4(),
                        key: [2; 32],
                    },
                ],
                item: item.clone(),
                created_ms: NOW,
                expiry_ms: NOW + 100_000,
                ahead: false,
            })
            .unwrap();
        let snap = store.snapshot().unwrap();
        // One shared 10,000-byte copy, but each of the 2 recipient rows counts at
        // least MIN_ROW_SPACE (8 KiB), so the counted space is 2 x 8 KiB (finding F3).
        assert_eq!(snap.space.used, 2 * MIN_ROW_SPACE);
        assert_eq!(snap.rows.len(), 2);
        store.close();
        // Restart: both recipient rows survive with the shared final file.
        let store = open(&dir, &identity);
        assert_eq!(outgoing(&store, &logical).len(), 2);
        assert_eq!(store.read_own(logical).unwrap(), item);
        store.close();
    }

    #[test]
    fn thousand_refusals_from_one_contact_do_not_fill_index() {
        let dir = TempDir::new("refusals");
        let identity = Arc::new(Identity::generate().unwrap());
        // Room for two rows in a chat, and no limit on places in the way.
        let limits = ItemLimits {
            max_incomplete_per_sender: 8,
            max_bytes_per_chat: 2 * MIN_ROW_SPACE,
            ..ItemLimits::default()
        };
        let store =
            ItemStore::open_with_limits(dir.items(), Arc::clone(&identity), identity.id(), limits)
                .unwrap();
        let alice = peer();
        let item = make_item(7000);
        for _ in 0..2 {
            store
                .accept_incoming(accept_for(Uuid::new_v4(), alice, &item, [1; 32], NOW))
                .unwrap();
        }
        // 1,000 refused offers: only MAX_FAILED_PER_SENDER failed rows are kept, the rest
        // add no row, and every save still succeeds.
        for _ in 0..1000 {
            assert!(matches!(
                store
                    .accept_incoming(accept_for(Uuid::new_v4(), alice, &item, [1; 32], NOW))
                    .unwrap(),
                AcceptOutcome::RefusedFull { .. }
            ));
        }
        let snap = store.snapshot().unwrap();
        assert_eq!(snap.rows.len(), 2 + MAX_FAILED_PER_SENDER);
        // An honest offer from another contact still works and saves.
        assert!(matches!(
            store
                .accept_incoming(accept_for(Uuid::new_v4(), peer(), &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        store.close();
    }

    #[test]
    fn failed_save_rolls_back_memory_and_disk_agree() {
        let dir = TempDir::new("rollback");
        let identity = Arc::new(Identity::generate().unwrap());
        crate::storage::private_directory(&dir.items()).unwrap();
        fs::set_permissions(dir.items(), fs::Permissions::from_mode(0o500)).unwrap();
        let store = ItemStore::open(dir.items(), Arc::clone(&identity), identity.id()).unwrap();
        let rev = store.snapshot().unwrap().revision;
        let item = make_item(7000);
        assert!(matches!(
            store
                .accept_incoming(accept_for(Uuid::new_v4(), peer(), &item, [1; 32], NOW))
                .unwrap_err(),
            ItemStoreError::Io(_)
        ));
        fs::set_permissions(dir.items(), fs::Permissions::from_mode(0o700)).unwrap();
        let snap = store.snapshot().unwrap();
        assert!(
            snap.rows.is_empty(),
            "rolled-back row must not linger in memory"
        );
        assert_eq!(snap.revision, rev);
        // And the same accept works once disk works again.
        assert!(matches!(
            store
                .accept_incoming(accept_for(Uuid::new_v4(), peer(), &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        store.close();
    }

    fn worst_case_row() -> Row {
        let received: Vec<PieceRange> = (0..67_u32)
            .step_by(2)
            .map(|i| PieceRange::new(i, i + 1))
            .collect();
        Row::Incoming(IncomingRow {
            item_id: Uuid::new_v4(),
            sender: peer(),
            group_id: Some(peer()),
            kind: ItemKind::Voice,
            meta: StoredMeta::Voice {
                waveform_len: 128,
                duration_ms: 61_000,
            },
            total_len: 204_928,
            piece_size: PIECE as u32,
            piece_count: 67,
            hash: [7; 32],
            expiry_ms: NOW + 100_000,
            created_ms: NOW,
            sent_at_ms: NOW,
            key_sealed: Some(vec![9_u8; 73]),
            received,
            state: IncomingState::Receiving,
            completed_ms: None,
            failed_at_ms: None,
            piece_ms: NOW,
            progress_reported: 0,
            uncommitted: 0,
            store: Some(IncomingStoreRef {
                object_id: [1; 16],
                delete_token: [2; 16],
                next_ms: u64::MAX,
                last_ms: u64::MAX,
                attempts: u8::MAX,
                bad_tries: 1,
                downloading: true,
            }),
            store_places: MAX_INCOMING_STORE_PLACES,
            store_received: false,
            dropped: false,
        })
    }

    fn worst_case_photo_row(caption: Option<String>) -> Row {
        let mut row = worst_case_row();
        if let Row::Incoming(r) = &mut row {
            r.kind = ItemKind::Photo;
            r.meta = StoredMeta::Photo {
                thumbnail_len: 6144,
                width: 2048,
                height: 2048,
                caption,
            };
            r.total_len = 200 * 1024;
            r.piece_count = 67;
        }
        row
    }

    #[test]
    fn worst_case_row_fits_index_cap() {
        let voice = serde_json::to_vec(&row_to_file(&worst_case_row()))
            .unwrap()
            .len();
        let photo = serde_json::to_vec(&row_to_file(&worst_case_photo_row(None)))
            .unwrap()
            .len();
        let row_bytes = voice.max(photo);
        assert_eq!(row_bytes, WORST_ROW_BYTES);
        assert_eq!(
            WORST_ROW_BYTES * MAX_ROWS + INDEX_OVERHEAD + CAPTION_TOTAL_MAX as usize,
            INDEX_LIMIT,
            "INDEX_LIMIT is the worst-row room plus the caption budget"
        );
        assert!(
            row_bytes * MAX_ROWS + INDEX_OVERHEAD + CAPTION_TOTAL_MAX as usize == INDEX_LIMIT,
            "worst row {row_bytes} B x {MAX_ROWS} + caption budget must fit the {INDEX_LIMIT} B index"
        );
    }

    #[test]
    fn caption_json_bytes_counts_quotes_and_backslashes() {
        let quotes = "\"".repeat(500);
        let slashes = "\\".repeat(500);
        let lines = "\n".repeat(500);
        let emoji = "\u{1F600}".repeat(500);
        assert_eq!(caption_json_bytes(Some(&quotes)), 7 + 2 + 1_000);
        assert_eq!(caption_json_bytes(Some(&slashes)), 7 + 2 + 1_000);
        assert_eq!(caption_json_bytes(Some(&lines)), 7 + 2 + 1_000);
        assert_eq!(caption_json_bytes(Some(&emoji)), 7 + 2 + 2_000);
        assert_eq!(caption_json_bytes(None), 0);
    }

    #[test]
    fn full_caption_budget_with_worst_rows_saves_and_loads_again() {
        let dir = TempDir::new("captioncap");
        let identity = Arc::new(Identity::generate().unwrap());
        let emoji_caption = "\u{1F600}".repeat(500);
        let ascii_500 = "a".repeat(500);
        let ascii_229 = "b".repeat(229);
        // 1,043 x 2,009 B + 3 x 509 B + 238 B = exactly CAPTION_TOTAL_MAX.
        let mut captions: Vec<String> = vec![emoji_caption.clone(); 1_043];
        captions.extend([ascii_500.clone(), ascii_500.clone(), ascii_500]);
        captions.push(ascii_229);
        let total: u64 = captions
            .iter()
            .map(|caption| caption_json_bytes(Some(caption)))
            .sum();
        assert_eq!(total, CAPTION_TOTAL_MAX);
        let sender = peer();
        let group = peer();
        let mut rows: Vec<Row> = captions
            .into_iter()
            .map(|caption| worst_case_photo_row(Some(caption)))
            .collect();
        while rows.len() < MAX_ROWS {
            rows.push(worst_case_row());
        }
        assert_eq!(caption_used(&rows, None), CAPTION_TOTAL_MAX);
        {
            let mut worker = load_worker(
                &dir.items(),
                Arc::clone(&identity),
                identity.id(),
                ItemLimits::default(),
                Box::new(BootClock::new()),
                system_now_ms(),
            )
            .unwrap();
            for row in &mut rows {
                if let Row::Incoming(r) = row {
                    r.item_id = Uuid::new_v4();
                    r.sender = sender;
                    r.group_id = Some(group);
                    fs::write(dir.items().join(format!("{}.part", r.item_id)), []).unwrap();
                }
            }
            worker.rows = rows;
            worker.deleted = (0..MAX_TOMBSTONES)
                .map(|index| Tombstone {
                    sender: format!("{:064x}", index + 1).parse().unwrap(),
                    item_id: Uuid::new_v4(),
                    group_id: Some(group),
                    expiry_ms: NOW + 100_000,
                })
                .collect();
            worker.store_deletes = (0..MAX_PENDING_STORE_DELETES)
                .map(|index| {
                    let mut object_id = [0_u8; 16];
                    object_id[..8].copy_from_slice(&(index as u64 + 1).to_be_bytes());
                    let mut delete_token = [9_u8; 16];
                    delete_token[..8].copy_from_slice(&(index as u64 + 1).to_be_bytes());
                    PendingDelete {
                        object_id,
                        delete_token,
                        created_ms: NOW,
                        next_ms: 0,
                        attempts: 0,
                    }
                })
                .collect();
            worker.save_index().unwrap();
        }
        let worker = load_worker(
            &dir.items(),
            Arc::clone(&identity),
            identity.id(),
            ItemLimits::default(),
            Box::new(BootClock::new()),
            system_now_ms(),
        )
        .unwrap();
        assert_eq!(worker.rows.len(), MAX_ROWS);
        assert!(worker.moved_aside.is_none());
        assert_eq!(worker.deleted.len(), MAX_TOMBSTONES);
        assert_eq!(worker.store_deletes.len(), MAX_PENDING_STORE_DELETES);
        assert_eq!(caption_used(&worker.rows, None), CAPTION_TOTAL_MAX);
        assert!(
            worker
                .rows
                .iter()
                .any(|row| row_caption(row) == Some(emoji_caption.as_str()))
        );
    }

    #[test]
    fn caption_budget_is_per_chat_and_delete_frees() {
        let dir = TempDir::new("capchat");
        let identity = Arc::new(Identity::generate().unwrap());
        let limits = ItemLimits {
            max_waiting_to_send: 1_000,
            ..ItemLimits::default()
        };
        let store =
            ItemStore::open_with_limits(dir.items(), Arc::clone(&identity), identity.id(), limits)
                .unwrap();
        let alice = peer();
        let bob = peer();
        let caption = "\u{1F600}".repeat(500);
        let each = caption_json_bytes(Some(&caption));
        assert_eq!(each, 2_009);
        let item = make_item(7000);
        let meta = || StoredMeta::Photo {
            thumbnail_len: 100,
            width: 1280,
            height: 960,
            caption: Some(caption.clone()),
        };
        let send = |recipient: NodeId, group: Option<NodeId>, logical: Uuid| {
            store.add_outgoing(AddOutgoing {
                logical_id: logical,
                kind: ItemKind::Photo,
                meta: meta(),
                group_id: group,
                recipients: vec![OutgoingRecipient {
                    recipient,
                    wire_item_id: Uuid::new_v4(),
                    key: [7; 32],
                }],
                item: item.clone(),
                created_ms: NOW,
                expiry_ms: NOW + 7 * 24 * 60 * 60 * 1000,
                ahead: false,
            })
        };
        let mut alice_ids = Vec::new();
        for _ in 0..130 {
            let logical = Uuid::new_v4();
            send(alice, None, logical).unwrap();
            alice_ids.push(logical);
        }
        assert_eq!(
            caption_used(&store.snapshot().unwrap().rows, None),
            130 * each
        );
        assert!(matches!(
            send(alice, None, Uuid::new_v4()),
            Err(ItemStoreError::SpaceFull)
        ));
        // Another contact still has room.
        send(bob, None, Uuid::new_v4()).unwrap();
        // A group item counts its caption once per recipient row.
        let group = peer();
        let wide = store.add_outgoing(AddOutgoing {
            logical_id: Uuid::new_v4(),
            kind: ItemKind::Photo,
            meta: meta(),
            group_id: Some(group),
            recipients: (0..131)
                .map(|_| OutgoingRecipient {
                    recipient: bob,
                    wire_item_id: Uuid::new_v4(),
                    key: [8; 32],
                })
                .collect(),
            item: item.clone(),
            created_ms: NOW,
            expiry_ms: NOW + 7 * 24 * 60 * 60 * 1000,
            ahead: false,
        });
        assert!(matches!(wide, Err(ItemStoreError::SpaceFull)));
        // Deleting a photo frees its caption room.
        store.delete_item(alice_ids[0]).unwrap();
        send(alice, None, Uuid::new_v4()).unwrap();
        store.close();
    }

    #[test]
    fn incoming_caption_budget_refuses_full_and_another_contact_can_send() {
        let dir = TempDir::new("capin");
        let identity = Arc::new(Identity::generate().unwrap());
        let mut worker = load_worker(
            &dir.items(),
            Arc::clone(&identity),
            identity.id(),
            ItemLimits::default(),
            Box::new(BootClock::new()),
            system_now_ms(),
        )
        .unwrap();
        let alice = peer();
        let bob = peer();
        let caption = "\u{1F600}".repeat(500);
        worker.rows = (0..130)
            .map(|_| {
                let mut row = worst_case_photo_row(Some(caption.clone()));
                if let Row::Incoming(r) = &mut row {
                    r.item_id = Uuid::new_v4();
                    r.sender = alice;
                    r.group_id = None;
                    r.total_len = 1_000;
                    r.piece_count = 1;
                    r.received = Vec::new();
                    r.state = IncomingState::Received;
                    r.completed_ms = Some(NOW);
                }
                row
            })
            .collect();
        let item = make_item(7000);
        let offer = |sender: NodeId, id: Uuid| {
            let mut req = accept_for(id, sender, &item, [1; 32], NOW);
            req.meta = StoredMeta::Photo {
                thumbnail_len: 100,
                width: 1280,
                height: 960,
                caption: Some(caption.clone()),
            };
            req
        };
        let refused_id = Uuid::new_v4();
        assert!(matches!(
            worker.accept_incoming(offer(alice, refused_id)).unwrap(),
            AcceptOutcome::RefusedFull { .. }
        ));
        // The refused placeholder never carries a caption that would break the index.
        for row in &worker.rows {
            if let Row::Incoming(r) = row
                && r.item_id == refused_id
            {
                assert_eq!(r.meta.caption(), None);
            }
        }
        assert!(matches!(
            worker.accept_incoming(offer(bob, Uuid::new_v4())).unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        // Deleting received photos from the first contact frees their caption room.
        worker
            .delete_matching(|row| {
                matches!(row, Row::Incoming(r)
                    if r.sender == alice && r.state == IncomingState::Received)
            })
            .unwrap();
        assert!(matches!(
            worker
                .accept_incoming(offer(alice, Uuid::new_v4()))
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
    }

    #[test]
    fn row_cap_saves_and_loads_again() {
        let dir = TempDir::new("rowcap");
        let identity = Arc::new(Identity::generate().unwrap());
        {
            let mut worker = load_worker(
                &dir.items(),
                Arc::clone(&identity),
                identity.id(),
                ItemLimits::default(),
                Box::new(BootClock::new()),
                system_now_ms(),
            )
            .unwrap();
            worker.rows = (0..MAX_ROWS)
                .map(|_| {
                    let mut row = worst_case_row();
                    if let Row::Incoming(r) = &mut row {
                        r.item_id = Uuid::new_v4();
                        r.sender = peer();
                        r.group_id = Some(peer());
                        fs::write(dir.items().join(format!("{}.part", r.item_id)), []).unwrap();
                    }
                    row
                })
                .collect();
            worker.save_index().unwrap();
        }
        let worker = load_worker(
            &dir.items(),
            Arc::clone(&identity),
            identity.id(),
            ItemLimits::default(),
            Box::new(BootClock::new()),
            system_now_ms(),
        )
        .unwrap();
        assert_eq!(worker.rows.len(), MAX_ROWS);
        assert!(worker.moved_aside.is_none());
    }

    #[test]
    fn stored_bad_waveform_row_never_stops_the_store() {
        let dir = TempDir::new("badrow");
        let identity = Arc::new(Identity::generate().unwrap());
        {
            let mut worker = load_worker(
                &dir.items(),
                Arc::clone(&identity),
                identity.id(),
                ItemLimits::default(),
                Box::new(BootClock::new()),
                system_now_ms(),
            )
            .unwrap();
            let mut row = worst_case_row();
            if let Row::Incoming(r) = &mut row {
                r.total_len = 100; // waveform 128 >= total 100: invalid, as a hostile sender's row would be
                r.piece_count = 1;
                r.received = vec![PieceRange::new(0, 1)];
            }
            worker.rows = vec![row];
            worker.save_index().unwrap();
        }
        // Reopening must not panic or fail: the bad row is skipped (counted), the
        // index itself survives, and the store works.
        let store = open(&dir, &identity);
        assert!(store.moved_aside.is_none());
        let snap = store.snapshot().unwrap();
        assert!(snap.rows.is_empty());
        assert_eq!(snap.skipped_rows, 1);
        assert_eq!(store.skipped_rows, 1);
        let item = make_item(1000);
        let done = complete_incoming_for(&store, peer(), &item, [1; 32]);
        assert_eq!(store.read_incoming_thumbnail(done).unwrap(), item[..100]);
        store.close();
    }

    #[test]
    fn batched_saves_crash_reasks_only_uncommitted_pieces() {
        let dir = TempDir::new("batched");
        let identity = Arc::new(Identity::generate().unwrap());
        let item_id = Uuid::new_v4();
        let item = make_item(30_000); // 10 pieces
        let key = [6_u8; 32];
        let pieces = seal_pieces(&item_id, &key, &item);
        {
            let store = open(&dir, &identity);
            store
                .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
                .unwrap();
            for i in 0..9 {
                store
                    .write_piece(item_id, i, pieces[i as usize].clone())
                    .unwrap();
            }
            // A repeated piece answers Ok with no disk work, even with the crash hook armed.
            arm_fail_before_index_save(item_id);
            let rev = store.snapshot().unwrap().revision;
            assert_eq!(
                store.write_piece(item_id, 0, pieces[0].clone()).unwrap(),
                rev
            );
            store.close();
        }
        let store = open(&dir, &identity);
        let row = incoming(&store, &item_id);
        // Only the first batched save (8 pieces) is durable; piece 8 is asked for again.
        assert_eq!(row.received, vec![PieceRange::new(0, 8)]);
        assert_eq!(
            missing_item_ranges(row.piece_count, &row.received),
            vec![PieceRange::new(8, 10)]
        );
        store.close();
    }

    #[test]
    fn block_keeps_sent_and_failed_outgoing_rows() {
        let dir = TempDir::new("blockscope");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let alice = peer();
        let item = make_item(7000);
        let (sent_logical, waiting_logical, failed_logical) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        add_outgoing_for(&store, sent_logical, alice, Uuid::new_v4(), &item, [1; 32]).unwrap();
        add_outgoing_for(
            &store,
            waiting_logical,
            alice,
            Uuid::new_v4(),
            &item,
            [1; 32],
        )
        .unwrap();
        add_outgoing_for(
            &store,
            failed_logical,
            alice,
            Uuid::new_v4(),
            &item,
            [1; 32],
        )
        .unwrap();
        store
            .mark_outgoing(sent_logical, alice, OutgoingState::Sent, Some(3))
            .unwrap();
        store
            .mark_outgoing(
                failed_logical,
                alice,
                OutgoingState::Failed(OutgoingFailReason::Expired),
                None,
            )
            .unwrap();
        store.delete_for_peer(alice, true).unwrap();
        assert_eq!(
            outgoing(&store, &sent_logical).len(),
            1,
            "sent row survives a block"
        );
        assert_eq!(
            outgoing(&store, &failed_logical).len(),
            1,
            "failed row survives a block"
        );
        assert!(
            outgoing(&store, &waiting_logical).is_empty(),
            "waiting row is cancelled"
        );
        assert!(dir.items().join(format!("{sent_logical}.final")).exists());
        assert!(
            !dir.items()
                .join(format!("{waiting_logical}.final"))
                .exists()
        );
        store.close();
    }

    #[test]
    fn crash_after_received_save_before_part_delete_keeps_item() {
        let dir = TempDir::new("completecrash");
        let identity = Arc::new(Identity::generate().unwrap());
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [8; 32];
        {
            let store = open(&dir, &identity);
            store
                .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
                .unwrap();
            for (i, piece) in seal_pieces(&item_id, &key, &item).into_iter().enumerate() {
                store.write_piece(item_id, i as u32, piece).unwrap();
            }
            arm_fail_after_complete_save(item_id);
            assert!(matches!(
                store.complete_incoming(item_id, NOW + 1).unwrap_err(),
                ItemStoreError::Io(_)
            ));
            store.close();
        }
        let store = open(&dir, &identity);
        let row = incoming(&store, &item_id);
        assert_eq!(
            row.state,
            IncomingState::Received,
            "index save landed before the crash"
        );
        assert!(row.key_sealed.is_none());
        assert_eq!(store.read_incoming_data(item_id).unwrap(), item);
        store.close();
    }

    #[test]
    fn index_file_is_sealed_not_plain_json() {
        let dir = TempDir::new("sealed");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let sender = peer();
        let item = make_item(7000);
        store
            .accept_incoming(accept_for(Uuid::new_v4(), sender, &item, [1; 32], NOW))
            .unwrap();
        let bytes = fs::read(dir.items().join("index.json")).unwrap();
        assert_eq!(bytes[0], 1, "at-rest version byte, not plain JSON");
        let sender_hex = hex::encode(sender.as_bytes());
        assert!(
            !bytes
                .windows(sender_hex.len())
                .any(|w| w == sender_hex.as_bytes()),
            "peer id must not appear in plain text in the index"
        );
        let hash_hex = hex::encode(item_hash(&item));
        assert!(
            !bytes
                .windows(hash_hex.len())
                .any(|w| w == hash_hex.as_bytes()),
            "item hash must not appear in plain text in the index"
        );
        store.close();
    }

    #[test]
    fn far_forward_clock_jump_cannot_expire_received_items() {
        let dir = TempDir::new("clockjump");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let store = open_sim(&dir, &identity, &boot, NOW);
        let item = make_item(1000);
        let key = [7; 32];
        // A completed group item and a completed personal item at NOW.
        for group in [true, false] {
            let item_id = Uuid::new_v4();
            let mut req = accept_for(item_id, peer(), &item, key, NOW);
            if group {
                req.group_id = Some(peer());
            }
            store.accept_incoming(req).unwrap();
            store
                .write_piece(item_id, 0, seal_pieces(&item_id, &key, &item)[0].clone())
                .unwrap();
            store.complete_incoming(item_id, NOW).unwrap();
        }
        // Clock jumps ten years forward for one reading: trusted time does not
        // follow it, so nothing received is dropped.
        assert_eq!(
            store.sweep(NOW + 10 * 365 * 24 * 60 * 60 * 1000).unwrap(),
            0
        );
        assert_eq!(store.snapshot().unwrap().rows.len(), 2);
        // The ahead clock stays for 20 boot days: the photo is 20 days old.
        let day = 24 * 60 * 60 * 1000_u64;
        *boot.lock().unwrap() += 20 * day;
        assert_eq!(store.sweep(NOW + 10 * 365 * day).unwrap(), 0);
        // Normal clock again, up to day 29, then past day 30: only the group
        // item goes.
        for (passed, at) in [(1, 21), (1, 22), (7, 29)] {
            *boot.lock().unwrap() += passed * day;
            assert_eq!(store.sweep(NOW + at * day).unwrap(), 0);
        }
        *boot.lock().unwrap() += 2 * day;
        assert_eq!(store.sweep(NOW + 31 * day).unwrap(), 1);
        let rows = store.snapshot().unwrap().rows;
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0], Row::Incoming(r) if r.group_id.is_none()));
        store.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_calls_do_not_block_and_complete() {
        let dir = TempDir::new("asynccall");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item_id = Uuid::new_v4();
        let item = make_item(7000);
        let key = [3; 32];
        assert!(matches!(
            store
                .accept_incoming_async(accept_for(item_id, peer(), &item, key, NOW))
                .await
                .unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        for (i, piece) in seal_pieces(&item_id, &key, &item).into_iter().enumerate() {
            store
                .write_piece_async(item_id, i as u32, piece)
                .await
                .unwrap();
        }
        store
            .complete_incoming_async(item_id, NOW + 1)
            .await
            .unwrap();
        let snap = store.snapshot_async().await.unwrap();
        assert_eq!(snap.rows.len(), 1);
        assert!(matches!(&snap.rows[0], Row::Incoming(r) if r.state == IncomingState::Received));
        store.close();
    }

    #[test]
    fn bad_duplicate_and_unknown_field_rows_are_skipped_neighbours_stay() {
        let dir = TempDir::new("skiprows");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let (first, second) = {
            let store = open(&dir, &identity);
            let a = complete_incoming_for(&store, peer(), &item, [1; 32]);
            let b = complete_incoming_for(&store, peer(), &item, [1; 32]);
            store.close();
            (a, b)
        };
        // Tamper inside the sealed index: one nonsense row, one duplicate of the first
        // row, one otherwise-valid row carrying an unknown field.
        let index = dir.items().join("index.json");
        let sealed = fs::read(&index).unwrap();
        let plain = identity
            .open_at_rest(&index_label(&identity.id()), &sealed)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        let rows = value["rows"].as_array_mut().unwrap();
        let first_row = rows[0].clone();
        let mut unknown_field = first_row.clone();
        unknown_field["id"] = serde_json::json!(Uuid::new_v4().to_string());
        unknown_field["surprise"] = serde_json::json!(1);
        rows.push(serde_json::json!({"d": "bogus"}));
        rows.push(first_row);
        rows.push(unknown_field);
        let plain2 = serde_json::to_vec(&value).unwrap();
        let sealed2 = identity
            .seal_at_rest(&index_label(&identity.id()), &plain2)
            .unwrap();
        crate::storage::write_private_state(&index, identity.id(), &sealed2, INDEX_FILE_LIMIT)
            .unwrap();
        let store = open(&dir, &identity);
        assert!(store.moved_aside.is_none());
        let snap = store.snapshot().unwrap();
        assert_eq!(snap.rows.len(), 2, "the two honest rows survive");
        assert_eq!(snap.skipped_rows, 3);
        assert_eq!(store.skipped_rows, 3);
        assert_eq!(store.read_incoming_data(first).unwrap(), item);
        assert_eq!(store.read_incoming_data(second).unwrap(), item);
        assert!(dir.items().join(format!("{first}.final")).exists());
        store.close();
    }

    #[test]
    fn whole_index_aside_preserves_files_until_delete_all() {
        let dir = TempDir::new("asidekeep");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let kept = {
            let store = open(&dir, &identity);
            let id = complete_incoming_for(&store, peer(), &item, [1; 32]);
            store.close();
            id
        };
        fs::write(dir.items().join("index.json"), b"garbage-not-sealed").unwrap();
        let store = open(&dir, &identity);
        assert!(store.moved_aside.is_some());
        assert!(store.snapshot().unwrap().rows.is_empty());
        // No item file is deleted while the corrupt index exists.
        assert!(dir.items().join(format!("{kept}.final")).exists());
        // Deleting all photos really deletes everything, files and corrupt indexes.
        let out = store.delete_all(None).unwrap();
        assert!(out.found && out.freed >= 1000);
        assert!(!dir.items().join(format!("{kept}.final")).exists());
        let corrupt_left = fs::read_dir(dir.items())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("index.corrupt-")
            })
            .count();
        assert_eq!(corrupt_left, 0);
        store.close();
    }

    #[test]
    fn a_failed_startup_reconcile_save_keeps_state_and_tries_again_later() {
        let dir = TempDir::new("startfull");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let sender = peer();
        let item_id = {
            let store = open(&dir, &identity);
            let id = complete_incoming_for(&store, sender, &item, [1; 32]);
            store.close();
            id
        };
        // Simulate a crash after the file was freed and before the index was written.
        fs::remove_file(dir.items().join(format!("{item_id}.final"))).unwrap();
        let index = dir.items().join("index.json");
        arm_fail_index_save(&index, 1);
        let store = open(&dir, &identity);
        let snap = store.snapshot().unwrap();
        assert!(snap.rows.is_empty(), "deleted row reconciled away");
        assert_eq!(snap.deleted.len(), 1, "incoming item tombstoned");
        assert!(
            store.saves_for_test() >= 1,
            "the reconciled state was saved on the next job"
        );
        disarm_fail_index_save(&index);
        store.close();
        let store = open(&dir, &identity);
        let snap = store.snapshot().unwrap();
        assert!(snap.rows.is_empty());
        assert_eq!(snap.deleted.len(), 1);
        assert!(matches!(
            store
                .accept_incoming(accept_for(item_id, sender, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::AlreadyKnown { .. }
        ));
        store.close();
    }

    #[test]
    fn deleting_frees_files_before_the_index_and_a_crash_is_repaired() {
        let dir = TempDir::new("delfull");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(7000);
        let sender = peer();
        let (done_id, partial_id) = {
            let store = open(&dir, &identity);
            let done = complete_incoming_for(&store, sender, &item, [1; 32]);
            let partial = Uuid::new_v4();
            store
                .accept_incoming(accept_for(partial, sender, &item, [2; 32], NOW))
                .unwrap();
            store
                .write_piece(
                    partial,
                    0,
                    seal_pieces(&partial, &[2; 32], &item)[0].clone(),
                )
                .unwrap();
            store.close();
            (done, partial)
        };
        let final_path = dir.items().join(format!("{done_id}.final"));
        let part_path = dir.items().join(format!("{partial_id}.part"));
        assert!(final_path.exists() && part_path.exists());
        let index = dir.items().join("index.json");
        arm_fail_index_save(&index, 1);
        let store = open(&dir, &identity);
        let out = store.delete_all(None).unwrap();
        assert!(out.found);
        assert!(
            !final_path.exists() && !part_path.exists(),
            "the files are freed before the failing index write"
        );
        // Stop before the retry: the old index still names both rows on disk.
        store.close();
        disarm_fail_index_save(&index);
        let store = open(&dir, &identity);
        let snap = store.snapshot().unwrap();
        assert!(
            snap.rows.is_empty(),
            "reopen repairs the deleted rows: {:?}",
            snap.rows
        );
        assert_eq!(snap.deleted.len(), 2);
        assert!(!final_path.exists() && !part_path.exists());
        assert!(matches!(
            store
                .accept_incoming(accept_for(done_id, sender, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::AlreadyKnown { .. }
        ));
        assert!(matches!(
            store
                .accept_incoming(accept_for(partial_id, sender, &item, [2; 32], NOW))
                .unwrap(),
            AcceptOutcome::AlreadyKnown { .. }
        ));
        store.close();

        // A batched piece write leaves a checkpoint. A delete on a still-full disk
        // must clear it, or the next failed save restores the deleted row.
        let store = open(&dir, &identity);
        let doomed = Uuid::new_v4();
        store
            .accept_incoming(accept_for(doomed, sender, &item, [3; 32], NOW))
            .unwrap();
        store
            .write_piece(doomed, 0, seal_pieces(&doomed, &[3; 32], &item)[0].clone())
            .unwrap();
        arm_fail_index_save(&index, 3);
        let out = store.delete_item(doomed).unwrap();
        assert!(out.found);
        // The next job retries the failed save (second failure), then the flush
        // fails again: the stale checkpoint must not bring the row back.
        let _ = store.flush();
        let snap = store.snapshot().unwrap();
        assert!(
            snap.rows.is_empty(),
            "deleted row returned from the pending checkpoint: {:?}",
            snap.rows
        );
        disarm_fail_index_save(&index);
        store.close();
    }

    #[test]
    fn ten_days_ahead_expires_incomplete_but_not_received_group() {
        let dir = TempDir::new("tendays");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(1000);
        let key = [7; 32];
        // A received group item at NOW (deletion guarded by the guarded clock).
        let group_id = Uuid::new_v4();
        let mut greq = accept_for(group_id, peer(), &item, key, NOW);
        greq.group_id = Some(peer());
        store.accept_incoming(greq).unwrap();
        store
            .write_piece(group_id, 0, seal_pieces(&group_id, &key, &item)[0].clone())
            .unwrap();
        store.complete_incoming(group_id, NOW).unwrap();
        // An incomplete item expiring in 5 days (expiry follows the raw clock).
        let inc_id = Uuid::new_v4();
        let mut ireq = accept_for(inc_id, peer(), &item, key, NOW);
        ireq.expiry_ms = NOW + 5 * 24 * 60 * 60 * 1000;
        store.accept_incoming(ireq).unwrap();
        // Clock jumps 10 days ahead.
        let changed = store.sweep(NOW + 10 * 24 * 60 * 60 * 1000).unwrap();
        assert_eq!(changed, 1, "only the incomplete item expires (raw clock)");
        assert_eq!(
            incoming(&store, &inc_id).state,
            IncomingState::Failed(IncomingFailReason::Expired)
        );
        assert_eq!(
            incoming(&store, &group_id).state,
            IncomingState::Received,
            "received group item is guarded against the jump"
        );
        store.close();
    }

    #[test]
    fn five_years_ahead_once_then_normal_heals() {
        let dir = TempDir::new("heals");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let store = open_sim(&dir, &identity, &boot, NOW);
        let item = make_item(1000);
        let key = [7; 32];
        let group_id = Uuid::new_v4();
        let mut greq = accept_for(group_id, peer(), &item, key, NOW);
        greq.group_id = Some(peer());
        store.accept_incoming(greq).unwrap();
        store
            .write_piece(group_id, 0, seal_pieces(&group_id, &key, &item)[0].clone())
            .unwrap();
        store.complete_incoming(group_id, NOW).unwrap();
        // One wild reading 5 years ahead: clamped, drops nothing, does not stick.
        assert_eq!(store.sweep(NOW + 5 * 365 * 24 * 60 * 60 * 1000).unwrap(), 0);
        // Normal readings afterwards behave normally (healed): +2 days drops nothing,
        // and after 31 real days the group item goes by the ordinary rule.
        *boot.lock().unwrap() = NOW + 2 * 24 * 60 * 60 * 1000;
        assert_eq!(store.sweep(NOW + 2 * 24 * 60 * 60 * 1000).unwrap(), 0);
        *boot.lock().unwrap() += 31 * 24 * 60 * 60 * 1000;
        assert_eq!(store.sweep(NOW + 31 * 24 * 60 * 60 * 1000).unwrap(), 1);
        assert!(store.snapshot().unwrap().rows.is_empty());
        store.close();
    }

    #[test]
    fn stored_future_stamp_cannot_delete_early_and_clock_back_is_safe() {
        let dir = TempDir::new("seedanchor");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let key = [7; 32];
        let group_id = {
            let store = open(&dir, &identity);
            let gid = Uuid::new_v4();
            let mut req = accept_for(gid, peer(), &item, key, NOW);
            req.group_id = Some(peer());
            store.accept_incoming(req).unwrap();
            store
                .write_piece(gid, 0, seal_pieces(&gid, &key, &item)[0].clone())
                .unwrap();
            store.complete_incoming(gid, NOW).unwrap();
            store.close();
            gid
        };
        // Poison the stored completed time five years into the future, then reopen:
        // the anchor seeds from it, but deletion needs BOTH clocks past stamp+30d,
        // and the raw clock at NOW+1d is nowhere near the poisoned stamp.
        {
            let mut worker = load_worker(
                &dir.items(),
                Arc::clone(&identity),
                identity.id(),
                ItemLimits::default(),
                Box::new(BootClock::new()),
                system_now_ms(),
            )
            .unwrap();
            for row in &mut worker.rows {
                if let Row::Incoming(r) = row {
                    r.completed_ms = Some(NOW + 5 * 365 * 24 * 60 * 60 * 1000);
                }
            }
            worker.save_index().unwrap();
        }
        let store = open(&dir, &identity);
        assert_eq!(store.sweep(NOW + 24 * 60 * 60 * 1000).unwrap(), 0);
        assert_eq!(incoming(&store, &group_id).state, IncomingState::Received);
        // Clock set far back: nothing is dropped, and a normal reading after is fine.
        assert_eq!(store.sweep(NOW - 5 * 365 * 24 * 60 * 60 * 1000).unwrap(), 0);
        assert_eq!(incoming(&store, &group_id).state, IncomingState::Received);
        assert_eq!(store.sweep(NOW + 2 * 24 * 60 * 60 * 1000).unwrap(), 0);
        assert_eq!(incoming(&store, &group_id).state, IncomingState::Received);
        store.close();
    }

    #[test]
    fn tiny_items_count_at_least_min_row_space() {
        let dir = TempDir::new("minrow");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(1000);
        let done = complete_incoming_for(&store, peer(), &item, [1; 32]);
        let snap = store.snapshot().unwrap();
        assert_eq!(snap.space.used, MIN_ROW_SPACE);
        let _ = done;
        store.close();
    }

    #[test]
    fn completion_save_syncs_other_pending_parts() {
        let dir = TempDir::new("syncall");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(7000);
        let key_a = [1; 32];
        let a_id = Uuid::new_v4();
        store
            .accept_incoming(accept_for(a_id, peer(), &item, key_a, NOW))
            .unwrap();
        store
            .write_piece(a_id, 0, seal_pieces(&a_id, &key_a, &item)[0].clone())
            .unwrap();
        // Make A's pending part unsyncable: replace the file with a directory.
        let part = dir.items().join(format!("{a_id}.part"));
        fs::remove_file(&part).unwrap();
        fs::create_dir(&part).unwrap();
        // Completing B saves the index; that save must first sync A's pending part and
        // fail (instead of claiming a durable index over unsynced pieces), leaving B
        // incomplete in memory exactly as on disk.
        let key_b = [2; 32];
        let b_id = Uuid::new_v4();
        // The next index save (accepting B) must sync A's pending part first and fail
        // without claiming B, rather than saving an index over unsynced pieces.
        assert!(matches!(
            store
                .accept_incoming(accept_for(b_id, peer(), &item, key_b, NOW))
                .unwrap_err(),
            ItemStoreError::Io(_)
        ));
        assert_eq!(store.snapshot().unwrap().rows.len(), 1, "B was rolled back");
        // Repair A's part file, then B can be accepted and completed.
        fs::remove_dir(&part).unwrap();
        fs::write(&part, vec![0_u8; 3088]).unwrap();
        store
            .accept_incoming(accept_for(b_id, peer(), &item, key_b, NOW))
            .unwrap();
        let b_pieces = seal_pieces(&b_id, &key_b, &item);
        for (i, piece) in b_pieces.into_iter().enumerate() {
            store.write_piece(b_id, i as u32, piece).unwrap();
        }
        store.complete_incoming(b_id, NOW + 1).unwrap();
        assert_eq!(store.read_incoming_data(b_id).unwrap(), item);
        store.close();
    }

    #[test]
    fn mark_failed_keeps_part_until_save_and_refuses_received() {
        let dir = TempDir::new("failpart");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(7000);
        let key = [1; 32];
        let item_id = Uuid::new_v4();
        store
            .accept_incoming(accept_for(item_id, peer(), &item, key, NOW))
            .unwrap();
        store
            .write_piece(item_id, 0, seal_pieces(&item_id, &key, &item)[0].clone())
            .unwrap();
        store.flush().unwrap();
        // A failing save (read-only directory) must not lose the part file.
        fs::set_permissions(dir.items(), fs::Permissions::from_mode(0o500)).unwrap();
        assert!(matches!(
            store
                .mark_failed_incoming(item_id, IncomingFailReason::GaveUp, NOW + 1)
                .unwrap_err(),
            ItemStoreError::Io(_)
        ));
        fs::set_permissions(dir.items(), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(dir.items().join(format!("{item_id}.part")).exists());
        assert!(incoming(&store, &item_id).state.is_incomplete());
        // With disk working the failure lands and the part file goes.
        store
            .mark_failed_incoming(item_id, IncomingFailReason::GaveUp, NOW + 2)
            .unwrap();
        assert!(!dir.items().join(format!("{item_id}.part")).exists());
        assert_eq!(
            incoming(&store, &item_id).state,
            IncomingState::Failed(IncomingFailReason::GaveUp)
        );
        // A received row cannot be marked failed.
        let done = complete_incoming_for(&store, peer(), &item, key);
        assert_eq!(
            store
                .mark_failed_incoming(done, IncomingFailReason::Broken, NOW + 3)
                .unwrap_err(),
            ItemStoreError::NotReady
        );
        assert_eq!(incoming(&store, &done).state, IncomingState::Received);
        assert_eq!(store.read_incoming_data(done).unwrap(), item);
        store.close();
    }

    #[test]
    fn far_future_offer_expiry_is_refused_by_context() {
        let dir = TempDir::new("farexpiry");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(1000);
        let sender = peer();
        let day = 24 * 60 * 60 * 1000_u64;
        // One-to-one: 7 days + 1 day of clock-difference grace is allowed even when
        // the receiver's clock is a day behind the sender's; 9 days out is refused
        // with the expiry error, not TooLarge.
        let mut req = accept_for(Uuid::new_v4(), sender, &item, [1; 32], NOW);
        req.expiry_ms = NOW + 8 * day;
        assert!(matches!(
            store.accept_incoming(req).unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        let mut req = accept_for(Uuid::new_v4(), sender, &item, [1; 32], NOW);
        req.expiry_ms = NOW + 9 * day;
        assert_eq!(
            store.accept_incoming(req).unwrap_err(),
            ItemStoreError::ExpiryOutOfRange
        );
        // Group: 31 days (30 + grace) accepted, 32 days refused the same way.
        let mut greq = accept_for(Uuid::new_v4(), sender, &item, [1; 32], NOW);
        greq.group_id = Some(peer());
        greq.expiry_ms = NOW + 31 * day;
        assert!(matches!(
            store.accept_incoming(greq).unwrap(),
            AcceptOutcome::Accepted { .. }
        ));
        let mut greq = accept_for(Uuid::new_v4(), sender, &item, [1; 32], NOW);
        greq.group_id = Some(peer());
        greq.expiry_ms = NOW + 32 * day;
        assert_eq!(
            store.accept_incoming(greq).unwrap_err(),
            ItemStoreError::ExpiryOutOfRange
        );
        store.close();
    }

    #[test]
    fn key_carrying_requests_wipe_their_keys_on_drop() {
        let mut req = std::mem::ManuallyDrop::new(accept_for(
            Uuid::new_v4(),
            peer(),
            &make_item(1000),
            [0xAB; 32],
            NOW,
        ));
        let key_ptr: *const u8 = std::ptr::addr_of!(req.key) as *const u8;
        // SAFETY: req is ManuallyDrop; drop_in_place runs our Drop exactly once and the
        // storage stays allocated for the readback.
        unsafe { std::ptr::drop_in_place(&mut *req) };
        let wiped: Vec<u8> = (0..32).map(|i| unsafe { key_ptr.add(i).read() }).collect();
        assert!(
            wiped.iter().all(|b| *b == 0),
            "accept key wiped on drop: {wiped:?}"
        );
    }
    fn complete_group_at(store: &ItemStore, item: &[u8], key: [u8; 32], clock_ms: u64) -> Uuid {
        let item_id = Uuid::new_v4();
        let mut req = accept_for(item_id, peer(), item, key, clock_ms);
        req.group_id = Some(peer());
        req.expiry_ms = clock_ms + 20 * 24 * 60 * 60 * 1000;
        store.accept_incoming(req).unwrap();
        for (i, piece) in seal_pieces(&item_id, &key, item).into_iter().enumerate() {
            store.write_piece(item_id, i as u32, piece).unwrap();
        }
        store.complete_incoming(item_id, clock_ms).unwrap();
        item_id
    }

    #[test]
    fn clock_five_years_ahead_at_restart_does_not_delete_just_received() {
        let dir = TempDir::new("restartjump");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let group_id = {
            let store = open(&dir, &identity);
            let id = complete_group_at(&store, &item, [7; 32], NOW);
            store.close();
            id
        };
        // Restart with the clock five years ahead: the first reading must not be
        // trusted to delete a photo received just before the restart.
        let store = open(&dir, &identity);
        assert_eq!(store.sweep(NOW + 5 * 365 * 24 * 60 * 60 * 1000).unwrap(), 0);
        assert_eq!(incoming(&store, &group_id).state, IncomingState::Received);
        assert_eq!(store.read_incoming_data(group_id).unwrap(), item);
        store.close();
    }

    #[test]
    fn far_back_reading_then_normal_does_not_poison_stamps() {
        let dir = TempDir::new("farback");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let key = [7; 32];
        let (a_id, b_id) = {
            let store = open(&dir, &identity);
            let a = complete_group_at(&store, &item, key, NOW);
            // One reading five years back, then normal readings again.
            assert_eq!(store.sweep(NOW - 5 * 365 * 24 * 60 * 60 * 1000).unwrap(), 0);
            let b = complete_group_at(&store, &item, key, NOW);
            store.close();
            (a, b)
        };
        let store = open(&dir, &identity);
        assert_eq!(store.sweep(NOW + 2 * 24 * 60 * 60 * 1000).unwrap(), 0);
        assert_eq!(incoming(&store, &a_id).state, IncomingState::Received);
        assert_eq!(
            incoming(&store, &b_id).state,
            IncomingState::Received,
            "B's stamp must not be the far-back reading"
        );
        store.close();
    }

    #[test]
    fn sleep_does_not_age_received_group_photos() {
        let dir = TempDir::new("sleepage");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let key = [7; 32];
        let day = 24 * 60 * 60 * 1000_u64;
        let (a_id, b_id) = {
            let store = open(&dir, &identity);
            let a = complete_group_at(&store, &item, key, NOW);
            // The phone sleeps 20 days: true time passes, the monotonic estimate
            // does not (no advance_clock_for_test). B arrives on true day 20; its
            // stamp is max(raw, guarded) = the raw day-20 reading, not the lagging
            // estimate.
            let b = complete_group_at(&store, &item, key, NOW + 20 * day);
            (a, b)
        };
        let store = open(&dir, &identity);
        // True day 25: B is 5 true days old, A is 25 — neither may be gone.
        assert_eq!(store.sweep(NOW + 25 * day).unwrap(), 0);
        assert_eq!(incoming(&store, &a_id).state, IncomingState::Received);
        assert_eq!(incoming(&store, &b_id).state, IncomingState::Received);
        store.close();
    }

    /// Fake boot clock for true-time tests: the cell holds current boot ms, which in
    /// the simulated world always advances with true time (BOOTTIME counts sleep).
    struct FakeBoot(std::sync::Arc<std::sync::Mutex<u64>>);
    impl ItemClock for FakeBoot {
        fn now_ms(&self) -> u64 {
            *self.0.lock().unwrap()
        }
    }

    fn open_sim(
        dir: &TempDir,
        identity: &Arc<Identity>,
        boot: &std::sync::Arc<std::sync::Mutex<u64>>,
        raw_now_ms: u64,
    ) -> ItemStore {
        ItemStore::open_with_clock(
            dir.items(),
            Arc::clone(identity),
            identity.id(),
            ItemLimits::default(),
            Box::new(FakeBoot(Arc::clone(boot))),
            raw_now_ms,
        )
        .unwrap()
    }

    #[test]
    fn random_walk_never_deletes_group_photo_early_or_keeps_it_forever() {
        let day = 24 * 60 * 60 * 1000_u64;
        for seed in (1..=24_u64).chain([42, 0xdead_beef]) {
            let dir = TempDir::new("randwalk");
            let identity = Arc::new(Identity::generate().unwrap());
            let item = make_item(1000);
            let key = [7; 32];
            let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
            let mut rng: u64 = seed ^ 0x9e37_79b9_7f4a_7c15;
            let mut next = move || {
                rng ^= rng >> 12;
                rng ^= rng << 25;
                rng ^= rng >> 27;
                rng.wrapping_mul(0x2545_f491_4f6c_dd1d)
            };
            let offsets = [
                0_i64,
                0,
                10 * day as i64,
                5 * 365 * day as i64,
                -(5 * 365 * day as i64),
                -(10 * day as i64),
            ];
            fn check_invariant(
                store: &ItemStore,
                received: &[(Uuid, u64)],
                true_ms: u64,
                clock: u64,
                seed: u64,
            ) {
                let day = 24 * 60 * 60 * 1000_u64;
                let snap = store.snapshot().unwrap();
                for (id, at) in received {
                    if true_ms < at + 30 * day {
                        let row = snap
                            .rows
                            .iter()
                            .find(|row| matches!(row, Row::Incoming(r) if r.item_id == *id));
                        assert!(
                            matches!(row, Some(Row::Incoming(r)) if r.state == IncomingState::Received),
                            "seed {seed}: group photo received at true {at} deleted early at true {true_ms} (clock {clock})"
                        );
                    }
                }
            }
            // Every third walk starts on a wrong first reading.
            let first = match seed % 6 {
                0 => NOW + 10 * day,
                3 => NOW - 10 * day,
                _ => NOW,
            };
            let mut store = open_sim(&dir, &identity, &boot, first);
            let mut true_ms = NOW;
            // Boot time is true time minus this; a device restart raises it.
            let mut boot_epoch = 0_u64;
            let mut received: Vec<(Uuid, u64)> = Vec::new();
            // Clock jumps are isolated events: a wrong offset lasts for one or two
            // readings, then at least one reading is right again.
            let mut wrong_offset: i64 = 0;
            let mut wrong_left: u64 = 0;
            let sweep_clock = |true_ms: u64,
                               wrong_offset: &mut i64,
                               wrong_left: &mut u64,
                               next: &mut dyn FnMut() -> u64| {
                if *wrong_left == 0 && *wrong_offset == 0 && next().is_multiple_of(8) {
                    *wrong_offset = offsets[(next() % 6) as usize];
                    *wrong_left = 1 + next() % 2;
                }
                if *wrong_left > 0 {
                    *wrong_left -= 1;
                    ((true_ms as i64 + *wrong_offset).max(0)) as u64
                } else {
                    *wrong_offset = 0;
                    true_ms
                }
            };
            for _step in 0..220 {
                match next() % 8 {
                    0 => {
                        // Awake 1-3 days.
                        true_ms += (1 + next() % 3) * day;
                    }
                    1 => {
                        // Asleep 1-10 days. Boot time advances either way.
                        true_ms += (1 + next() % 10) * day;
                    }
                    2 => {
                        *boot.lock().unwrap() = true_ms - boot_epoch;
                        let raw =
                            sweep_clock(true_ms, &mut wrong_offset, &mut wrong_left, &mut next);
                        store.close();
                        store = open_sim(&dir, &identity, &boot, raw);
                    }
                    3 => {
                        *boot.lock().unwrap() = true_ms - boot_epoch;
                        let clock =
                            sweep_clock(true_ms, &mut wrong_offset, &mut wrong_left, &mut next);
                        let id = complete_group_at(&store, &item, key, clock);
                        received.push((id, true_ms));
                    }
                    6 => {
                        // Regular closing: app closed for 2-9 days (boot time
                        // counts it), then reopened at an isolated reading.
                        store.close();
                        true_ms += (2 + next() % 8) * day;
                        *boot.lock().unwrap() = true_ms - boot_epoch;
                        let raw =
                            sweep_clock(true_ms, &mut wrong_offset, &mut wrong_left, &mut next);
                        store = open_sim(&dir, &identity, &boot, raw);
                    }
                    7 => {
                        // Device off for 1-10 days, then up for a while.
                        store.close();
                        true_ms += (1 + next() % 10) * day;
                        boot_epoch = true_ms;
                        true_ms += 1 + next() % (2 * day);
                        *boot.lock().unwrap() = true_ms - boot_epoch;
                        let raw =
                            sweep_clock(true_ms, &mut wrong_offset, &mut wrong_left, &mut next);
                        store = open_sim(&dir, &identity, &boot, raw);
                    }
                    _ => {}
                }
                *boot.lock().unwrap() = true_ms - boot_epoch;
                let clock = sweep_clock(true_ms, &mut wrong_offset, &mut wrong_left, &mut next);
                store.sweep(clock).unwrap();
                check_invariant(&store, &received, true_ms, clock, seed);
            }
            // Not stuck: 45 ordinary days (boot = true, raw = true) delete everything
            // received in the walk, each item at or after true age 30 days.
            for _ in 0..45 {
                true_ms += day;
                *boot.lock().unwrap() = true_ms - boot_epoch;
                store.sweep(true_ms).unwrap();
                check_invariant(&store, &received, true_ms, true_ms, seed);
            }
            let remaining = store
                .snapshot()
                .unwrap()
                .rows
                .iter()
                .filter(|row| matches!(row, Row::Incoming(r) if r.state == IncomingState::Received))
                .count();
            assert_eq!(
                remaining, 0,
                "seed {seed}: walk items must all be gone by now"
            );
            store.close();
        }
    }

    /// Day 0: a photo. Daily sweeps to day 5, device off until day 20, another
    /// photo, then two readings a day. `wrong` replaces the clock offset of two
    /// readings in a row from reading `at` on. Returns the days both photos went.
    /// The sweep after `full_disk` half days cannot save.
    fn restart_gap_run(at: u64, wrong: i64, full_disk: u64) -> (u64, u64) {
        let day = 24 * 60 * 60 * 1000_u64;
        let half = day / 2;
        let dir = TempDir::new("restartgap");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(1000);
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let mut reading = 0_u64;
        let mut raw = |true_ms: u64| {
            reading += 1;
            let offset = if reading == at || reading == at + 1 {
                wrong
            } else {
                0
            };
            true_ms.saturating_add_signed(offset)
        };
        let store = open_sim(&dir, &identity, &boot, raw(NOW));
        let old = complete_group_at(&store, &item, [7; 32], raw(NOW));
        for d in 1..=5 {
            *boot.lock().unwrap() = NOW + d * day;
            store.sweep(raw(NOW + d * day)).unwrap();
        }
        store.close();
        let up = NOW + 20 * day;
        *boot.lock().unwrap() = 1;
        let store = open_sim(&dir, &identity, &boot, raw(up));
        let new = complete_group_at(&store, &item, [7; 32], raw(up));
        let (mut old_gone, mut new_gone) = (0, 0);
        for step in 1..=80_u64 {
            *boot.lock().unwrap() = 1 + step * half;
            let mode = |mode| {
                std::fs::set_permissions(dir.items(), std::fs::Permissions::from_mode(mode))
                    .unwrap();
            };
            if step == full_disk {
                mode(0o500);
            }
            let swept = store.sweep(raw(up + step * half));
            if step == full_disk {
                mode(0o700);
            } else {
                swept.unwrap();
            }
            let rows = store.snapshot().unwrap().rows;
            let present = |id| {
                rows.iter()
                    .any(|row| matches!(row, Row::Incoming(r) if r.item_id == id))
            };
            if old_gone == 0 && !present(old) {
                old_gone = 20 + step / 2;
            }
            if new_gone == 0 && !present(new) {
                new_gone = 20 + step / 2;
            }
        }
        store.close();
        (old_gone, new_gone)
    }

    #[test]
    fn time_off_across_a_restart_is_counted_and_newer_photos_keep_their_age() {
        assert_eq!(restart_gap_run(u64::MAX - 1, 0, 0), (30, 50));
    }

    #[test]
    fn a_failed_save_at_any_moment_never_deletes_early() {
        for step in 1..=20 {
            let (old, new) = restart_gap_run(u64::MAX - 1, 0, step);
            assert!((30..=45).contains(&old), "step {step}: old gone day {old}");
            assert!((50..=52).contains(&new), "step {step}: new gone day {new}");
        }
    }

    #[test]
    fn two_wrong_readings_at_any_moment_never_delete_early() {
        let day = 24 * 60 * 60 * 1000_i64;
        let mut worst = (0, 0);
        for at in 1..=40 {
            for days in [10, -10, 15, -15, 1825, -1825] {
                let (old, new) = restart_gap_run(at, days * day, 0);
                assert!(old >= 30, "reading {at}, {days} days: old gone day {old}");
                assert!(new >= 50, "reading {at}, {days} days: new gone day {new}");
                worst = (worst.0.max(old), worst.1.max(new));
            }
        }
        assert!(worst.0 <= 45 && worst.1 <= 52, "too late: {worst:?}");
    }

    #[test]
    fn trusted_clock_day_table() {
        let day = 24 * 60 * 60 * 1000_u64;
        let year5 = 5 * 365 * day;
        // Each scenario: complete a group photo on true day 0, then step true days,
        // sweeping (and optionally restarting) with the scenario's raw offsets, and
        // record the first true day the row is gone.
        struct Sim {
            dir: TempDir,
            identity: Arc<Identity>,
            boot: std::sync::Arc<std::sync::Mutex<u64>>,
            store: Option<ItemStore>,
        }
        impl Sim {
            fn open(dir: TempDir, boot_ms: u64, raw_load: u64) -> Self {
                let identity = Arc::new(Identity::generate().unwrap());
                let boot = std::sync::Arc::new(std::sync::Mutex::new(boot_ms));
                let store = open_sim(&dir, &identity, &boot, raw_load);
                Self {
                    dir,
                    identity,
                    boot,
                    store: Some(store),
                }
            }
            fn store(&self) -> &ItemStore {
                self.store.as_ref().unwrap()
            }
            fn set_boot(&self, true_ms: u64) {
                *self.boot.lock().unwrap() = true_ms;
            }
            fn restart(&mut self, raw_load: u64) {
                self.store.take().unwrap().close();
                self.store = Some(open_sim(&self.dir, &self.identity, &self.boot, raw_load));
            }
            fn present(&self, id: &Uuid) -> bool {
                self.store()
                    .snapshot()
                    .unwrap()
                    .rows
                    .iter()
                    .any(|row| matches!(row, Row::Incoming(r) if r.item_id == *id))
            }
        }
        let item = make_item(1000);
        let key = [7; 32];
        // (name, personal photo 100 days before, restart pattern, raw offset per day, first-reading ahead)
        type Scenario = (&'static str, bool, &'static str, fn(u64) -> i64, bool);
        let scenarios: Vec<Scenario> = vec![
            ("awake", false, "none", |_| 0, false),
            ("asleep95", false, "none", |_| 0, false),
            ("restart-daily", false, "daily", |_| 0, false),
            ("restart-and-sleep", false, "daily", |_| 0, false),
            ("old-personal", true, "none", |_| 0, false),
            ("closed-3-weeks", false, "none", |_| 0, false),
            ("jump-at-restart-day5", false, "day5jump", |_| 0, false),
            (
                "one-far-back",
                false,
                "none",
                |d| {
                    if d == 10 {
                        -(5 * 365 * 24 * 60 * 60 * 1000_i64)
                    } else {
                        0
                    }
                },
                false,
            ),
            (
                "two-ahead-in-a-row",
                false,
                "none",
                |d| {
                    if d == 10 || d == 11 {
                        5 * 365 * 24 * 60 * 60 * 1000_i64
                    } else {
                        0
                    }
                },
                false,
            ),
            ("first-reading-ahead", false, "none", |_| 0, true),
            ("closed-2-in-7", false, "none", |_| 0, false),
            ("closed-3w-twice", false, "none", |_| 0, false),
            ("closed-30h-every2", false, "none", |_| 0, false),
        ];
        for (name, personal_first, restart, offset, first_ahead) in scenarios {
            let boot0 = NOW - 100 * day;
            let mut sim = Sim::open(
                TempDir::new("daytable"),
                if personal_first { boot0 } else { NOW },
                if first_ahead {
                    NOW + year5
                } else if personal_first {
                    boot0
                } else {
                    NOW
                },
            );
            if personal_first {
                let pid = Uuid::new_v4();
                sim.store()
                    .accept_incoming(accept_for(pid, peer(), &item, key, boot0))
                    .unwrap();
                sim.store()
                    .write_piece(pid, 0, seal_pieces(&pid, &key, &item)[0].clone())
                    .unwrap();
                sim.store().complete_incoming(pid, boot0).unwrap();
                // Jump true time to day 0 (100 days later, boot counted it all).
                sim.set_boot(NOW);
            }
            let raw0 = if first_ahead { NOW + year5 } else { NOW };
            let gid = complete_group_at(sim.store(), &item, key, raw0);
            let mut gone: Option<u64> = None;
            let mut personal_id: Option<Uuid> = None;
            if personal_first {
                personal_id =
                    sim.store()
                        .snapshot()
                        .unwrap()
                        .rows
                        .iter()
                        .find_map(|row| match row {
                            Row::Incoming(r) if r.group_id.is_none() => Some(r.item_id),
                            _ => None,
                        });
            }
            for d in 1..=90_u64 {
                let true_ms = NOW + d * day;
                sim.set_boot(true_ms);
                if name == "closed-2-in-7" || name == "closed-30h-every2" {
                    let closed_day = if name == "closed-2-in-7" {
                        d % 7 == 2 || d % 7 == 3
                    } else {
                        d % 2 == 1
                    };
                    if closed_day {
                        if let Some(store) = sim.store.take() {
                            store.close();
                        }
                        continue;
                    }
                    if sim.store.is_none() {
                        sim.store = Some(open_sim(&sim.dir, &sim.identity, &sim.boot, true_ms));
                    }
                }
                if name == "closed-3w-twice" {
                    if d == 1 || d == 29 {
                        if let Some(store) = sim.store.take() {
                            store.close();
                        }
                        continue;
                    }
                    if (2..=21).contains(&d) || (30..=49).contains(&d) {
                        continue;
                    }
                    if (d == 22 || d == 50) && sim.store.is_none() {
                        sim.store = Some(open_sim(&sim.dir, &sim.identity, &sim.boot, true_ms));
                    }
                }
                if name == "closed-3-weeks" {
                    if d == 1 {
                        // Close for 3 weeks: reopen at day 22 (boot counted the
                        // closure even though no sweep ran).
                        sim.store.take().unwrap().close();
                        continue;
                    }
                    if d < 22 {
                        continue;
                    }
                    if d == 22 {
                        sim.set_boot(NOW + 22 * day);
                        sim.store =
                            Some(open_sim(&sim.dir, &sim.identity, &sim.boot, NOW + 22 * day));
                    }
                }
                match restart {
                    "daily" => sim.restart(true_ms),
                    "day5jump" if d == 5 => sim.restart(true_ms + year5),
                    _ => {}
                }
                let raw = ((true_ms as i128) + offset(d) as i128).max(0) as u64;
                sim.store().sweep(raw).unwrap();
                if !sim.present(&gid) {
                    gone = Some(d);
                    break;
                }
            }
            let gone_day = gone.unwrap_or(u64::MAX);
            eprintln!("scenario {name}: gone day {gone_day}");
            assert!(gone_day >= 30, "{name}: deleted early at day {gone_day}");
            if [
                "awake",
                "asleep95",
                "restart-daily",
                "restart-and-sleep",
                "old-personal",
            ]
            .contains(&name)
            {
                assert!(gone_day <= 33, "{name}: stuck, gone day {gone_day}");
            } else if name == "closed-2-in-7" || name == "closed-30h-every2" {
                assert!(gone_day <= 37, "{name}: stuck, gone day {gone_day}");
            } else if name == "closed-3w-twice" {
                assert!(gone_day <= 75, "{name}: stuck, gone day {gone_day}");
            } else if name != "closed-3-weeks" {
                assert!(gone.is_some(), "{name}: never deleted within 90 days");
            } else {
                assert!(
                    gone_day <= 30 + 21 + 3,
                    "{name}: stuck, gone day {gone_day}"
                );
            }
            if let Some(pid) = personal_id {
                assert!(
                    sim.present(&pid),
                    "personal photo must never be deleted by time"
                );
            }
            if let Some(store) = sim.store.take() {
                store.close();
            }
        }
    }

    #[test]
    fn accept_projection_counts_the_min_row_space() {
        let dir = TempDir::new("acceptmin");
        let identity = Arc::new(Identity::generate().unwrap());
        let limits = ItemLimits {
            max_bytes_per_chat: 9000,
            ..ItemLimits::default()
        };
        let store =
            ItemStore::open_with_limits(dir.items(), Arc::clone(&identity), identity.id(), limits)
                .unwrap();
        let alice = peer();
        let item = make_item(1000);
        // First tiny item counts 8 KiB against the 9,000-byte chat share and fits;
        // the second would exceed it even though both items are only 1,000 bytes.
        complete_incoming_for(&store, alice, &item, [1; 32]);
        assert!(matches!(
            store
                .accept_incoming(accept_for(Uuid::new_v4(), alice, &item, [1; 32], NOW))
                .unwrap(),
            AcceptOutcome::RefusedFull { .. }
        ));
        store.close();
    }

    #[test]
    fn revision_starts_high_and_stays_readable_as_a_signed_number() {
        for _ in 0..64 {
            let start = random_revision();
            assert!(start >= 1 << 61, "{start}");
            assert!(start < 1 << 62, "{start}");
        }
    }
    fn store_ref(seed: u8, uploaded: bool, next_ms: u64, attempts: u8) -> StoreRef {
        StoreRef {
            object_id: [seed; 16],
            delete_token: [seed.wrapping_add(0x80); 16],
            uploaded,
            next_ms,
            attempts,
            copies: 0,
            stopped: false,
        }
    }

    #[test]
    fn stored_ref_persists_through_restart_and_ending_queues_delete() {
        let dir = TempDir::new("storeref");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(7000);
        let logical = Uuid::new_v4();
        let wire = Uuid::new_v4();
        let alice = peer();
        let saved = store_ref(0x11, false, NOW + 30_000, 2);
        {
            let store = open(&dir, &identity);
            add_outgoing_for(&store, logical, alice, wire, &item, [4; 32]).unwrap();
            assert!(outgoing(&store, &logical)[0].store.is_none());
            // Set before upload, as the sender does: durable before the PUT starts.
            store
                .set_outgoing_store(logical, alice, Some(saved))
                .unwrap();
            let row = outgoing(&store, &logical);
            assert_eq!(row[0].store, Some(saved));
            store.close();
        }
        {
            let store = open(&dir, &identity);
            // Still there after a restart, with token/state/retry fields intact.
            assert_eq!(outgoing(&store, &logical)[0].store, Some(saved));
            // Upload succeeded: state Sending keeps the store ref and updates it.
            let mut uploaded = saved;
            uploaded.uploaded = true;
            uploaded.next_ms = NOW + 120_000;
            uploaded.attempts = 3;
            store
                .mark_outgoing(logical, alice, OutgoingState::Sending, Some(1))
                .unwrap();
            store
                .set_outgoing_store(logical, alice, Some(uploaded))
                .unwrap();
            assert_eq!(outgoing(&store, &logical)[0].store, Some(uploaded));
            // Done: the row ends, its key and store ref go, and the delete is queued.
            store
                .mark_outgoing(logical, alice, OutgoingState::Sent, Some(3))
                .unwrap();
            let row = outgoing(&store, &logical);
            assert!(row[0].key_sealed.is_none());
            assert!(row[0].store.is_none());
            let snap = store.snapshot().unwrap();
            assert_eq!(snap.store_deletes.len(), 1);
            assert_eq!(snap.store_deletes[0].object_id, saved.object_id);
            assert_eq!(snap.store_deletes[0].delete_token, saved.delete_token);
            assert_eq!(snap.store_deletes[0].next_ms, 0);
            assert_eq!(snap.store_deletes[0].attempts, 0);
            store.close();
        }
        {
            let store = open(&dir, &identity);
            // Pending delete survives a restart and can be rescheduled.
            let snap = store.snapshot().unwrap();
            assert_eq!(snap.store_deletes.len(), 1);
            store
                .reschedule_store_delete(saved.object_id, NOW + 500_000, 4)
                .unwrap();
            store.close();
        }
        {
            let store = open(&dir, &identity);
            let snap = store.snapshot().unwrap();
            assert_eq!(snap.store_deletes[0].next_ms, NOW + 500_000);
            assert_eq!(snap.store_deletes[0].attempts, 4);
            store.store_delete_done(saved.object_id).unwrap();
            assert!(store.snapshot().unwrap().store_deletes.is_empty());
            store.close();
        }
        let store = open(&dir, &identity);
        assert!(store.snapshot().unwrap().store_deletes.is_empty());
        store.close();
    }

    #[test]
    fn every_removal_path_queues_a_pending_delete() {
        let dir = TempDir::new("storedeletes");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(7000);
        let alice = peer();
        let bob = peer();
        let group = peer();
        let mut expected: Vec<[u8; 16]> = Vec::new();

        let add = |logical: Uuid, peer: NodeId, group_id: Option<NodeId>, expiry: u64| {
            let wire = Uuid::new_v4();
            store
                .add_outgoing(AddOutgoing {
                    logical_id: logical,
                    kind: ItemKind::Photo,
                    meta: photo_meta(100),
                    group_id,
                    recipients: vec![OutgoingRecipient {
                        recipient: peer,
                        wire_item_id: wire,
                        key: [5; 32],
                    }],
                    item: item.clone(),
                    created_ms: NOW,
                    expiry_ms: expiry,
                    ahead: false,
                })
                .unwrap();
            logical
        };
        // Cancel / delete own item.
        let deleted = add(Uuid::new_v4(), alice, None, NOW + 7 * DAY_MS);
        let r1 = store_ref(0x31, false, NOW, 0);
        store.set_outgoing_store(deleted, alice, Some(r1)).unwrap();
        store.delete_item(deleted).unwrap();
        expected.push(r1.object_id);
        // Block cancels waiting outgoing rows.
        let blocked = add(Uuid::new_v4(), bob, None, NOW + 7 * DAY_MS);
        let r2 = store_ref(0x32, true, NOW, 1);
        store.set_outgoing_store(blocked, bob, Some(r2)).unwrap();
        store.delete_for_peer(bob, true).unwrap();
        expected.push(r2.object_id);
        // Contact removal.
        let removed = add(Uuid::new_v4(), bob, None, NOW + 7 * DAY_MS);
        let r3 = store_ref(0x33, false, NOW, 0);
        store.set_outgoing_store(removed, bob, Some(r3)).unwrap();
        store.delete_for_peer(bob, false).unwrap();
        expected.push(r3.object_id);
        // Leaving/forgetting a group removes its rows.
        let group_item = add(Uuid::new_v4(), alice, Some(group), NOW + 7 * DAY_MS);
        let r4 = store_ref(0x34, true, NOW, 2);
        store
            .set_outgoing_store(group_item, alice, Some(r4))
            .unwrap();
        store.delete_for_group(group).unwrap();
        expected.push(r4.object_id);
        // Expiry after 7 days marks the row failed and queues its delete.
        let expiring = add(Uuid::new_v4(), alice, None, NOW + 1_000);
        let r5 = store_ref(0x35, false, NOW, 0);
        store.set_outgoing_store(expiring, alice, Some(r5)).unwrap();
        store.sweep(NOW + 1_000).unwrap();
        assert_eq!(
            outgoing(&store, &expiring)[0].state,
            OutgoingState::Failed(OutgoingFailReason::Expired)
        );
        assert!(outgoing(&store, &expiring)[0].store.is_none());
        expected.push(r5.object_id);

        let snap = store.snapshot().unwrap();
        let got: Vec<[u8; 16]> = snap.store_deletes.iter().map(|d| d.object_id).collect();
        for id in &expected {
            assert!(got.contains(id), "missing pending delete for {id:?}");
        }
        assert_eq!(got.len(), expected.len());
        store.close();
        // All pending deletes survive the restart.
        let store = open(&dir, &identity);
        let snap = store.snapshot().unwrap();
        assert_eq!(snap.store_deletes.len(), expected.len());
        store.close();
    }

    #[test]
    fn a_reoffered_place_drops_its_pending_delete_and_stall_keeps_the_copy() {
        let dir = TempDir::new("stalledplace");
        let identity = Arc::new(Identity::generate().unwrap());
        let store = open(&dir, &identity);
        let item = make_item(4000);
        let alice = peer();
        let logical = Uuid::new_v4();
        let place_ref = store_ref(0x51, true, NOW, 0);
        add_outgoing_for(&store, logical, alice, Uuid::new_v4(), &item, [5; 32]).unwrap();
        store
            .set_outgoing_store(logical, alice, Some(place_ref))
            .unwrap();
        store.delete_item(logical).unwrap();
        assert_eq!(store.snapshot().unwrap().store_deletes.len(), 1);
        let id = Uuid::new_v4();
        let mut req = accept_for(id, alice, &item, [6; 32], NOW);
        req.store = Some(pathweft_core::StorePlace {
            object_id: place_ref.object_id,
            delete_token: place_ref.delete_token,
        });
        store.accept_incoming(req).unwrap();
        assert!(
            store.snapshot().unwrap().store_deletes.is_empty(),
            "pending delete kept for the place taken again"
        );
        store
            .mark_failed_incoming(id, IncomingFailReason::Stalled, NOW + 1)
            .unwrap();
        let snap = store.snapshot().unwrap();
        assert!(
            snap.store_deletes.is_empty(),
            "stalled row queued a delete of an unreceived copy"
        );
        let row = incoming(&store, &id);
        assert!(row.store.is_none());
        assert_eq!(
            row.state,
            IncomingState::Failed(IncomingFailReason::Stalled)
        );
        store.close();
    }

    #[test]
    fn pending_deletes_are_given_up_after_eight_days() {
        let dir = TempDir::new("storegiveup");
        let identity = Arc::new(Identity::generate().unwrap());
        let boot = std::sync::Arc::new(std::sync::Mutex::new(NOW));
        let item = make_item(7000);
        let alice = peer();
        let logical = Uuid::new_v4();
        let store = open_sim(&dir, &identity, &boot, NOW);
        add_outgoing_for(&store, logical, alice, Uuid::new_v4(), &item, [4; 32]).unwrap();
        let r = store_ref(0x44, false, NOW, 0);
        store.set_outgoing_store(logical, alice, Some(r)).unwrap();
        store.delete_item(logical).unwrap();
        // One millisecond short of eight days: still kept.
        *boot.lock().unwrap() = NOW + STORE_DELETE_GIVE_UP_MS - 1;
        store.sweep(NOW + STORE_DELETE_GIVE_UP_MS - 1).unwrap();
        assert_eq!(store.snapshot().unwrap().store_deletes.len(), 1);
        // At eight days: given up.
        *boot.lock().unwrap() = NOW + STORE_DELETE_GIVE_UP_MS + 1;
        store.sweep(NOW + STORE_DELETE_GIVE_UP_MS + 1).unwrap();
        assert!(store.snapshot().unwrap().store_deletes.is_empty());
        store.close();
    }

    #[test]
    fn a_0_3_31_item_index_without_store_fields_still_loads() {
        let dir = TempDir::new("oldindex");
        let identity = Arc::new(Identity::generate().unwrap());
        let item = make_item(7000);
        let alice = peer();
        let key = [6; 32];
        let logical = Uuid::new_v4();
        let (incoming_id, _sent) = {
            let store = open(&dir, &identity);
            add_outgoing_for(
                &store,
                logical,
                alice,
                Uuid::new_v4(),
                &item[..1000],
                [4; 32],
            )
            .unwrap();
            let incoming_id = complete_incoming_for(&store, alice, &item, key);
            let sent = store.snapshot().unwrap().revision;
            store.close();
            (incoming_id, sent)
        };
        // Simulate a file written by 0.3.31: no outgoing `so` store field and no `sd` list.
        let index = dir.items().join("index.json");
        let sealed = fs::read(&index).unwrap();
        let plain = identity
            .open_at_rest(&index_label(&identity.id()), &sealed)
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert!(value.get("sd").is_none(), "no deletes in this fixture");
        for row in value["rows"].as_array().unwrap() {
            assert!(row.get("so").is_none());
            assert!(row.get("d").is_some());
        }
        value.as_object_mut().unwrap().remove("sd");
        let old_plain = serde_json::to_vec(&value).unwrap();
        let old_sealed = identity
            .seal_at_rest(&index_label(&identity.id()), &old_plain)
            .unwrap();
        crate::storage::write_private_state(&index, identity.id(), &old_sealed, INDEX_FILE_LIMIT)
            .unwrap();
        // Loads without damage; both rows and the photo bytes are intact.
        let store = open(&dir, &identity);
        assert!(store.moved_aside.is_none());
        assert_eq!(store.skipped_rows, 0);
        let snap = store.snapshot().unwrap();
        assert_eq!(snap.rows.len(), 2);
        assert!(snap.store_deletes.is_empty());
        assert!(outgoing(&store, &logical)[0].store.is_none());
        assert_eq!(store.read_incoming_data(incoming_id).unwrap(), item);
        store.close();
    }
}
