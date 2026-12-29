//! Pure spreading state machine for the Nearby public channel (`docs/nearby-design.md`,
//! sections A2, A4, A5, A6, and A7).
//!
//! No sockets, threads, files, or clocks: callers feed [`Input`]s with an explicit [`Clock`]
//! and perform the returned [`Output`]s.

use crate::PublicKey;
use crate::discovery::{Code, LinkId, Random};
use crate::nearby::{
    AuthorTag, FUTURE_TOLERANCE_SECS, MESSAGE_LIFETIME_SECS, MessageId, NearbyError, NearbyMessage,
    message_id_from_wire,
};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

pub const PWN1_MAGIC: &[u8; 4] = b"PWN1";
pub const CLASS_CHANNEL: u8 = 1;
pub const CLASS_ASK: u8 = 2;
pub const CLASS_ANNOUNCE: u8 = 3;

const FRAME_HAVE: u8 = 1;
const FRAME_WANT: u8 = 2;
const FRAME_ITEM: u8 = 3;
const FRAME_GONE: u8 = 4;

pub const MAX_HAVE_ITEMS: usize = 50;
pub const MAX_WANT_IDS: usize = 8;
pub const MAX_GONE_IDS: usize = 8;
pub const MAX_ITEM_PAYLOAD_BYTES: usize = 1024;
/// Exact maximum `PWN1` frame size: a 50-entry `have` frame (4 + 16 + 1 + 1 + 1 + 50 * 23).
pub const MAX_FRAME_BYTES: usize = 1173;

pub const MAX_HOPS: u8 = 8;
pub const MAX_RECEIVED_HOPS: u8 = 7;
pub const HAVE_BATCH_MS: u64 = 250;
/// What a neighbour has not shown to have is offered again, one `have` frame at a time: a
/// refused or lost offer comes back while the link stays up. A body that was sent does not show
/// that it arrived, so the repeats go on while the message lives, also when nothing was lost.
/// The pause starts at this and doubles after each round that brings no `want`, up to
/// [`HAVE_REPEAT_MAX_MS`]. A `want` or a new message brings it back.
pub const HAVE_REPEAT_MS: u64 = 300_000;
pub const HAVE_REPEAT_MAX_MS: u64 = 2_400_000;
pub const SEEN_CAPACITY: usize = 4_096;
pub const WANT_TIMEOUT_MS: u64 = 5_000;
/// An unanswered ID is asked of the same neighbour this often, with growing pauses.
pub const MAX_WANT_ATTEMPTS: usize = 5;
/// A body goes over one link at most this often, never twice within [`WANT_TIMEOUT_MS`].
pub const MAX_BODY_SENDS: usize = 4;
/// The count of them is forgotten this long after the last one: lost bodies are not final.
pub const BODY_SEND_FORGET_MS: u64 = 600_000;
pub const MAX_OUTSTANDING_BLE: usize = 2;
pub const MAX_OUTSTANDING_WIFI: usize = 8;
pub const BAD_ITEM_LIMIT: usize = 10;
pub const BAD_ITEM_WINDOW_MS: u64 = 600_000;
pub const BAD_PEER_MUTE_MS: u64 = 600_000;
pub const PRIVATE_DEFER_MS: u64 = 1_000;
/// Under private traffic without a break, one ID is still asked for this often, so that it does
/// not stop the channel on the link altogether.
pub const PRIVATE_TRICKLE_MS: u64 = 5_000;
/// A frame not reported as written for this long no longer holds its place on the link, so that
/// a lost report or a dropped frame cannot stop the link.
pub const WRITE_LAPSE_MS: u64 = 60_000;

pub const MAX_HELD_MESSAGES: usize = 200;
pub const MAX_HELD_PER_AUTHOR: usize = 30;
pub const NEIGHBOUR_KEEP_FLOOR: usize = 40;
pub const MAX_OFFERS_PER_NEIGHBOUR: usize = 200;
/// Names whose sending times are remembered.
pub const MAX_TRACKED_AUTHORS: usize = 4_096;

pub const AUTHOR_SIGNED_LIMIT: usize = 5;
pub const AUTHOR_SIGNED_WINDOW_SECS: u64 = 60;
pub const AUTHOR_ARRIVE_BURST: u64 = 30;
pub const AUTHOR_ARRIVE_PER_MIN: u64 = 5;

pub const DEVICE_LIVE_AGE_SECS: u64 = 120;
pub const DEVICE_LIVE_BURST: u64 = 60;
pub const DEVICE_LIVE_PER_MIN: u64 = 60;
pub const DEVICE_HISTORY_BURST: u64 = 200;
pub const DEVICE_HISTORY_PER_MIN: u64 = 20;

pub const NEIGHBOUR_GIVE_BURST: u64 = 200;
pub const NEIGHBOUR_GIVE_PER_MIN: u64 = 90;
pub const NEIGHBOUR_OFFER_BURST: u64 = 400;
pub const NEIGHBOUR_OFFER_PER_MIN: u64 = 120;

/// `have`, `want` and `gone` frames taken from a neighbour; more are dropped unread. An honest
/// one sends well under this (a `have` at most every 250 ms, a `want` for each body it may
/// fetch). Bodies are not counted: unasked ones are dropped cheaply anyway.
pub const NEIGHBOUR_FRAME_BURST: u64 = 600;
pub const NEIGHBOUR_FRAME_PER_MIN: u64 = 600;

pub const KNOWN_AUTHOR_AGE_MS: u64 = 600_000;
pub const TAKEN_WINDOW_MS: u64 = 600_000;

pub const WRONG_CLOCK_WINDOW_MS: u64 = 3_600_000;
pub const WRONG_CLOCK_MIN_MSGS: usize = 5;
pub const WRONG_CLOCK_MIN_AUTHORS: usize = 3;

pub const RANDOM_EIGHT_DAY_MS: u64 = 86_400_000;
/// Probability 1/4 per neighbour and day that an incoming `hops_left == 8` stays `8`.
const RANDOM_EIGHT_DIVISOR: u8 = 4;

const SWEEP_INTERVAL_MS: u64 = 1_000;
/// A due repeat waits this long while newer offers are on their way.
const REPEAT_BUSY_MS: u64 = 1_000;
/// Before the same neighbour is asked again; doubling. Long, because its first answer is most
/// likely still on the way: the links are reliable and only slow.
const RETRY_PAUSE_MS: u64 = 30_000;
const MAX_RETRY_PAUSE_MS: u64 = 120_000;
/// A reply to a timed-out `want` is still taken for this long.
const LATE_ACCEPT_MS: u64 = 300_000;
const MAX_LATE_WANTS: usize = 64;
/// IDs a neighbour left unanswered that are remembered (also across a reconnect, for
/// [`REMEMBER_NEIGHBOUR_MS`] after its last link ends).
const MAX_UNANSWERED: usize = MAX_OFFERS_PER_NEIGHBOUR;
const MAX_REFUSED_FOR_CLOCK: usize = 1_024;
/// How long mute and budgets of a neighbour that left are kept (longer than any of them lasts).
const REMEMBER_NEIGHBOUR_MS: u64 = 600_000;
const MAX_REMEMBERED_NEIGHBOURS: usize = 256;
const MS_PER_MIN: u64 = 60_000;
const MAX_CLOCK_SKEW_EVENTS: usize = 256;
/// Sends per link that may still be reported; older ones are forgotten.
const MAX_UNREPORTED_SENDS: usize = 32;
/// Places of the name table kept for names not yet known, so that new people can become known.
const NEW_NAME_PLACES: usize = 1_024;
const AUTHOR_FIRST_SEEN_TTL_MS: u64 = 86_400_000;
/// How much signed times and ages may differ among one author's messages for the signed order to
/// count ([`Spread::visible_messages`]).
const AUTHOR_ORDER_TOLERANCE_MS: i64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpreadFrameError {
    #[error("PWN1 frame is too short")]
    TooShort,
    #[error("PWN1 frame is too large")]
    TooLarge,
    #[error("missing PWN1 magic header")]
    BadMagic,
    #[error("unknown PWN1 frame kind: {0}")]
    UnknownKind(u8),
    #[error("invalid PWN1 class: {0}")]
    InvalidClass(u8),
    #[error("invalid PWN1 entry count")]
    InvalidCount,
    #[error("duplicate ID in PWN1 frame")]
    DuplicateId,
    #[error("invalid PWN1 item payload length")]
    InvalidLength,
    #[error("trailing bytes in PWN1 frame")]
    TrailingBytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaveEntry {
    pub id: MessageId,
    pub author_tag: AuthorTag,
    pub hops_left: u8,
    pub age_secs: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpreadFrame {
    Have {
        sender: Code,
        class: u8,
        entries: Vec<HaveEntry>,
    },
    Want {
        sender: Code,
        class: u8,
        ids: Vec<MessageId>,
    },
    Item {
        sender: Code,
        class: u8,
        hops_left: u8,
        age_secs: u16,
        bytes: Vec<u8>,
    },
    Gone {
        sender: Code,
        ids: Vec<MessageId>,
    },
}

fn valid_class(class: u8) -> bool {
    matches!(class, CLASS_CHANNEL | CLASS_ASK | CLASS_ANNOUNCE)
}

fn has_duplicate_ids(ids: &[MessageId]) -> bool {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.iter().any(|id| !seen.insert(*id))
}

impl SpreadFrame {
    pub fn sender_code(&self) -> Code {
        match self {
            Self::Have { sender, .. }
            | Self::Want { sender, .. }
            | Self::Item { sender, .. }
            | Self::Gone { sender, .. } => *sender,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, SpreadFrameError> {
        let mut out = Vec::new();
        out.extend_from_slice(PWN1_MAGIC);
        out.extend_from_slice(&self.sender_code().0);
        match self {
            Self::Have { class, entries, .. } => {
                if !valid_class(*class) {
                    return Err(SpreadFrameError::InvalidClass(*class));
                }
                if entries.is_empty() || entries.len() > MAX_HAVE_ITEMS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                if has_duplicate_ids(&entries.iter().map(|e| e.id).collect::<Vec<_>>()) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                out.push(FRAME_HAVE);
                out.push(*class);
                out.push(entries.len() as u8);
                for entry in entries {
                    out.extend_from_slice(&entry.id.0);
                    out.extend_from_slice(&entry.author_tag.0);
                    out.push(entry.hops_left);
                    out.extend_from_slice(&entry.age_secs.to_be_bytes());
                }
            }
            Self::Want { class, ids, .. } => {
                if !valid_class(*class) {
                    return Err(SpreadFrameError::InvalidClass(*class));
                }
                if ids.is_empty() || ids.len() > MAX_WANT_IDS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                if has_duplicate_ids(ids) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                out.push(FRAME_WANT);
                out.push(*class);
                out.push(ids.len() as u8);
                for id in ids {
                    out.extend_from_slice(&id.0);
                }
            }
            Self::Item {
                class,
                hops_left,
                age_secs,
                bytes,
                ..
            } => {
                if !valid_class(*class) {
                    return Err(SpreadFrameError::InvalidClass(*class));
                }
                if bytes.is_empty() || bytes.len() > MAX_ITEM_PAYLOAD_BYTES {
                    return Err(SpreadFrameError::InvalidLength);
                }
                out.push(FRAME_ITEM);
                out.push(*class);
                out.push(*hops_left);
                out.extend_from_slice(&age_secs.to_be_bytes());
                out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Self::Gone { ids, .. } => {
                if ids.is_empty() || ids.len() > MAX_GONE_IDS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                if has_duplicate_ids(ids) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                out.push(FRAME_GONE);
                out.push(ids.len() as u8);
                for id in ids {
                    out.extend_from_slice(&id.0);
                }
            }
        }
        if out.len() > MAX_FRAME_BYTES {
            return Err(SpreadFrameError::TooLarge);
        }
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Self, SpreadFrameError> {
        if data.len() > MAX_FRAME_BYTES {
            return Err(SpreadFrameError::TooLarge);
        }
        if data.len() < 21 {
            return Err(SpreadFrameError::TooShort);
        }
        if &data[..4] != PWN1_MAGIC {
            return Err(SpreadFrameError::BadMagic);
        }
        let sender: [u8; 16] = data[4..20]
            .try_into()
            .map_err(|_| SpreadFrameError::TooShort)?;
        let sender = Code(sender);
        let kind = data[20];
        match kind {
            FRAME_HAVE => {
                if data.len() < 23 {
                    return Err(SpreadFrameError::TooShort);
                }
                let class = data[21];
                if !valid_class(class) {
                    return Err(SpreadFrameError::InvalidClass(class));
                }
                let count = usize::from(data[22]);
                if count == 0 || count > MAX_HAVE_ITEMS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                let expected = 23 + count * 23;
                match data.len().cmp(&expected) {
                    std::cmp::Ordering::Less => return Err(SpreadFrameError::TooShort),
                    std::cmp::Ordering::Greater => return Err(SpreadFrameError::TrailingBytes),
                    std::cmp::Ordering::Equal => {}
                }
                let mut entries = Vec::with_capacity(count);
                let mut pos = 23;
                for _ in 0..count {
                    let id: [u8; 16] = data[pos..pos + 16]
                        .try_into()
                        .map_err(|_| SpreadFrameError::TooShort)?;
                    let tag: [u8; 4] = data[pos + 16..pos + 20]
                        .try_into()
                        .map_err(|_| SpreadFrameError::TooShort)?;
                    let hops_left = data[pos + 20];
                    let age_secs = u16::from_be_bytes([data[pos + 21], data[pos + 22]]);
                    entries.push(HaveEntry {
                        id: MessageId(id),
                        author_tag: AuthorTag(tag),
                        hops_left,
                        age_secs,
                    });
                    pos += 23;
                }
                if has_duplicate_ids(&entries.iter().map(|e| e.id).collect::<Vec<_>>()) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                Ok(Self::Have {
                    sender,
                    class,
                    entries,
                })
            }
            FRAME_WANT => {
                if data.len() < 23 {
                    return Err(SpreadFrameError::TooShort);
                }
                let class = data[21];
                if !valid_class(class) {
                    return Err(SpreadFrameError::InvalidClass(class));
                }
                let count = usize::from(data[22]);
                if count == 0 || count > MAX_WANT_IDS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                let expected = 23 + count * 16;
                match data.len().cmp(&expected) {
                    std::cmp::Ordering::Less => return Err(SpreadFrameError::TooShort),
                    std::cmp::Ordering::Greater => return Err(SpreadFrameError::TrailingBytes),
                    std::cmp::Ordering::Equal => {}
                }
                let mut ids = Vec::with_capacity(count);
                for i in 0..count {
                    let start = 23 + i * 16;
                    let id: [u8; 16] = data[start..start + 16]
                        .try_into()
                        .map_err(|_| SpreadFrameError::TooShort)?;
                    ids.push(MessageId(id));
                }
                if has_duplicate_ids(&ids) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                Ok(Self::Want { sender, class, ids })
            }
            FRAME_ITEM => {
                if data.len() < 27 {
                    return Err(SpreadFrameError::TooShort);
                }
                let class = data[21];
                if !valid_class(class) {
                    return Err(SpreadFrameError::InvalidClass(class));
                }
                let hops_left = data[22];
                let age_secs = u16::from_be_bytes([data[23], data[24]]);
                let payload_len = usize::from(u16::from_be_bytes([data[25], data[26]]));
                if payload_len == 0 || payload_len > MAX_ITEM_PAYLOAD_BYTES {
                    return Err(SpreadFrameError::InvalidLength);
                }
                let expected = 27 + payload_len;
                match data.len().cmp(&expected) {
                    std::cmp::Ordering::Less => return Err(SpreadFrameError::TooShort),
                    std::cmp::Ordering::Greater => return Err(SpreadFrameError::TrailingBytes),
                    std::cmp::Ordering::Equal => {}
                }
                Ok(Self::Item {
                    sender,
                    class,
                    hops_left,
                    age_secs,
                    bytes: data[27..expected].to_vec(),
                })
            }
            FRAME_GONE => {
                if data.len() < 22 {
                    return Err(SpreadFrameError::TooShort);
                }
                let count = usize::from(data[21]);
                if count == 0 || count > MAX_GONE_IDS {
                    return Err(SpreadFrameError::InvalidCount);
                }
                let expected = 22 + count * 16;
                match data.len().cmp(&expected) {
                    std::cmp::Ordering::Less => return Err(SpreadFrameError::TooShort),
                    std::cmp::Ordering::Greater => return Err(SpreadFrameError::TrailingBytes),
                    std::cmp::Ordering::Equal => {}
                }
                let mut ids = Vec::with_capacity(count);
                for i in 0..count {
                    let start = 22 + i * 16;
                    let id: [u8; 16] = data[start..start + 16]
                        .try_into()
                        .map_err(|_| SpreadFrameError::TooShort)?;
                    ids.push(MessageId(id));
                }
                if has_duplicate_ids(&ids) {
                    return Err(SpreadFrameError::DuplicateId);
                }
                Ok(Self::Gone { sender, ids })
            }
            _ => Err(SpreadFrameError::UnknownKind(kind)),
        }
    }
}

/// Caller-supplied monotonic clock plus optional trusted wall clock in Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub mono_ms: u64,
    pub wall_secs: Option<u64>,
}

/// The caller's name for the device at the other end, the same after a reconnect. Link
/// codes are new on every link, so they cannot serve.
///
/// Nobody else may be able to use it. Budgets, turns and the mute go by this key: whoever can
/// take another's key can use up its allowance and have it muted. A link address that can be
/// copied is therefore not enough, and a neighbour that is not bound to anything still needs a
/// stable key of its own. Both are for the caller to provide; the core cannot tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NeighbourKey(pub [u8; 16]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkMedium {
    Ble,
    Wifi,
}

impl LinkMedium {
    fn max_outstanding(self) -> usize {
        match self {
            Self::Ble => MAX_OUTSTANDING_BLE,
            Self::Wifi => MAX_OUTSTANDING_WIFI,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSkewDirection {
    /// Received messages look too far in the future, so this device's clock appears behind.
    Behind,
    /// Received messages with fresh travelled age already look expired, so this clock appears ahead.
    Ahead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveReason {
    Expired,
    Capacity,
    AuthorCap,
}

/// Why an own message was not taken, so that the app can tell the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It is held already, or was.
    Repeat,
    /// Signed 6 hours ago or more.
    TooOld,
    /// The sixth of this name in 60 seconds.
    TooFast,
    /// Older than all 30 held of this name.
    TooManyHeld,
}

#[derive(Clone, Debug)]
pub enum Input {
    NeighbourUp {
        link: LinkId,
        neighbour: NeighbourKey,
        medium: LinkMedium,
        own_code: Code,
        peer_code: Code,
    },
    NeighbourDown {
        link: LinkId,
    },
    PrivateActivity {
        link: LinkId,
    },
    Frame {
        link: Option<LinkId>,
        frame: SpreadFrame,
    },
    LocalMessage {
        message: NearbyMessage,
    },
    /// The [`Output::Send`] with this `number` has been handed to the link: items, `have` and
    /// `gone` frames wait for it. To be given for every frame written, in the order of the
    /// sends. A frame the caller drops is not reported; after [`WRITE_LAPSE_MS`], or when a
    /// later frame is reported, it counts as lost.
    Written {
        link: LinkId,
        number: u64,
    },
    Tick,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    Send {
        link: LinkId,
        /// To be given back in [`Input::Written`].
        number: u64,
        frame: SpreadFrame,
    },
    Delivered {
        message: NearbyMessage,
        shown_wall_secs: Option<u64>,
        own: bool,
    },
    OwnPassedOn {
        id: MessageId,
    },
    Removed {
        id: MessageId,
        reason: RemoveReason,
    },
    /// An [`Input::LocalMessage`] was not taken.
    Refused {
        id: MessageId,
        reason: Refusal,
    },
    ClockWarning(Option<ClockSkewDirection>),
    BusyChanged(bool),
}

/// Serialized record for persistence (section A2/A8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedMessage {
    pub wire: Vec<u8>,
    pub hops: u8,
    pub age_secs: u16,
    pub own: bool,
    pub passed_on: bool,
    pub shown_wall_secs: Option<u64>,
}

/// Exact integer token bucket: 1 token = 60_000 units (`rate_per_min` units per ms).
#[derive(Clone, Debug)]
struct TokenBucket {
    units: u64,
    at_ms: u64,
}

impl TokenBucket {
    fn new_full(now_ms: u64, burst: u64) -> Self {
        Self {
            units: burst.saturating_mul(MS_PER_MIN),
            at_ms: now_ms,
        }
    }

    fn refill(&mut self, now_ms: u64, rate_per_min: u64, burst: u64) {
        let elapsed = now_ms.saturating_sub(self.at_ms);
        self.at_ms = self.at_ms.max(now_ms);
        let cap = burst.saturating_mul(MS_PER_MIN);
        self.units = self
            .units
            .saturating_add(elapsed.saturating_mul(rate_per_min))
            .min(cap);
    }

    fn available_tokens(&mut self, now_ms: u64, rate_per_min: u64, burst: u64) -> u64 {
        self.refill(now_ms, rate_per_min, burst);
        self.units / MS_PER_MIN
    }

    /// When `tokens` will be there, if nothing is taken before. `None`: never.
    fn ready_at(&self, tokens: u64, rate_per_min: u64, burst: u64) -> Option<u64> {
        let missing = tokens.saturating_mul(MS_PER_MIN).saturating_sub(self.units);
        (tokens <= burst).then(|| self.at_ms.saturating_add(missing.div_ceil(rate_per_min)))
    }

    fn take(&mut self, now_ms: u64, rate_per_min: u64, burst: u64) -> bool {
        self.refill(now_ms, rate_per_min, burst);
        if self.units >= MS_PER_MIN {
            self.units -= MS_PER_MIN;
            true
        } else {
            false
        }
    }
}

/// Bounded FIFO set for deduplication (capacity 4,096).
struct SeenSet {
    capacity: usize,
    order: VecDeque<MessageId>,
    set: HashSet<MessageId>,
}

impl SeenSet {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            set: HashSet::new(),
        }
    }

    fn contains(&self, id: &MessageId) -> bool {
        self.set.contains(id)
    }

    fn insert(&mut self, id: MessageId) {
        if self.set.contains(&id) {
            return;
        }
        if self.order.len() >= self.capacity
            && let Some(old) = self.order.pop_front()
        {
            self.set.remove(&old);
        }
        self.order.push_back(id);
        self.set.insert(id);
    }

    fn len(&self) -> usize {
        self.set.len()
    }

    fn clear(&mut self) {
        self.order.clear();
        self.set.clear();
    }
}

/// Bounded FIFO map per message ID.
struct BoundedMap<V> {
    capacity: usize,
    order: VecDeque<MessageId>,
    map: HashMap<MessageId, V>,
}

impl<V: Copy> BoundedMap<V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            map: HashMap::new(),
        }
    }

    fn get(&self, id: &MessageId) -> Option<V> {
        self.map.get(id).copied()
    }

    fn insert(&mut self, id: MessageId, value: V) {
        if let Some(entry) = self.map.get_mut(&id) {
            *entry = value;
            return;
        }
        if self.order.len() >= self.capacity
            && let Some(old) = self.order.pop_front()
        {
            self.map.remove(&old);
        }
        self.order.push_back(id);
        self.map.insert(id, value);
    }
}

impl BoundedMap<u8> {
    /// The most hops the neighbour is known to have for `id`.
    fn hops(&self, id: &MessageId) -> u8 {
        self.get(id).unwrap_or(0)
    }

    fn raise(&mut self, id: MessageId, hops: u8) {
        self.insert(id, self.hops(&id).max(hops));
    }
}

struct HeldMessage {
    message: NearbyMessage,
    hops: u8,
    age_base_ms: u64,
    arrived_mono_ms: u64,
    /// The neighbour key it came from, kept across that neighbour's reconnects so its
    /// messages stay one eviction group. `None` for own and restored messages.
    origin: Option<NeighbourKey>,
    own: bool,
    passed_on: bool,
    shown_wall_secs: Option<u64>,
}

impl HeldMessage {
    fn age_ms(&self, mono_ms: u64) -> u64 {
        self.age_base_ms
            .saturating_add(mono_ms.saturating_sub(self.arrived_mono_ms))
    }

    fn age_secs(&self, mono_ms: u64) -> u16 {
        (self.age_ms(mono_ms) / 1000).min(u64::from(u16::MAX)) as u16
    }

    fn is_expired(&self, clock: Clock) -> bool {
        if self.age_ms(clock.mono_ms) >= MESSAGE_LIFETIME_SECS * 1000 {
            return true;
        }
        clock.wall_secs.is_some_and(|now| {
            now >= u64::from(self.message.sent_secs()).saturating_add(MESSAGE_LIFETIME_SECS)
        })
    }

    /// The monotonic time at which [`Self::is_expired`] turns true.
    fn ends_at_ms(&self, mono_ms: u64, wall_secs: Option<u64>) -> u64 {
        let lifetime_ms = MESSAGE_LIFETIME_SECS * 1000;
        let by_age = self
            .arrived_mono_ms
            .saturating_add(lifetime_ms.saturating_sub(self.age_base_ms));
        let by_signed_time = wall_secs.map(|wall| {
            let end = u64::from(self.message.sent_secs()).saturating_add(MESSAGE_LIFETIME_SECS);
            mono_ms.saturating_add(end.saturating_sub(wall).saturating_mul(1000))
        });
        by_signed_time.map_or(by_age, |t| by_age.min(t))
    }

    fn offerable(&self, clock: Clock) -> bool {
        self.hops >= 1 && !self.is_expired(clock)
    }

    /// Smaller is older. It goes by travelled age on the monotonic clock, not by the signed
    /// time, which on a device without a clock the author could set to anything.
    fn age_order_key(&self) -> AgeKey {
        (
            birth_ms(self.arrived_mono_ms, self.age_base_ms),
            self.message.sent_secs(),
            self.message.id(),
        )
    }
}

type AgeKey = (i64, u32, MessageId);

/// The monotonic time at which a message of this age was made; before start-up it is negative.
fn birth_ms(mono_ms: u64, age_ms: u64) -> i64 {
    let signed = |t| i64::try_from(t).unwrap_or(i64::MAX);
    signed(mono_ms).saturating_sub(signed(age_ms))
}

#[derive(Clone, Copy)]
struct OfferEntry {
    author_tag: AuthorTag,
    hops_left: u8,
    age_secs: u16,
    received_mono_ms: u64,
}

impl OfferEntry {
    fn effective_age_secs(&self, mono_ms: u64) -> u64 {
        u64::from(self.age_secs)
            .saturating_add(mono_ms.saturating_sub(self.received_mono_ms) / 1000)
    }

    fn is_live(&self, mono_ms: u64) -> bool {
        self.effective_age_secs(mono_ms) < DEVICE_LIVE_AGE_SECS
    }
}

/// What a neighbour did not answer. It belongs to the key: a second link with it is not asked
/// sooner, and neither is the same link after `gone` and a new offer.
#[derive(Clone, Copy)]
struct Unanswered {
    attempts: usize,
    /// Not asked of this neighbour again before this.
    not_before_ms: u64,
}

#[derive(Clone, Copy)]
struct InFlightWant {
    /// What was asked for, kept for an answer that outlives the offer.
    offer: OfferEntry,
    is_live: bool,
    /// Whether this ask still holds a promised place in its bucket. A want made by
    /// `schedule_wants` does; a late answer that spent its own neighbour's promised place
    /// gives one up (see `handle_item`), and an expired want in `late` has none.
    reserved: bool,
    /// When the answer is overdue; for a late entry, when it became so.
    expires_ms: u64,
}

/// A `Send` that is not yet reported as written.
#[derive(Clone, Copy)]
struct Sent {
    number: u64,
    kind: OnWay,
    /// The message whose body it carries.
    body: Option<MessageId>,
    at_ms: u64,
}

impl Sent {
    fn lapses_at_ms(&self) -> u64 {
        self.at_ms.saturating_add(WRITE_LAPSE_MS)
    }
}

/// What a `Send` that is not yet written carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnWay {
    Item,
    Have,
    Want,
    Gone,
}

/// What belongs to a neighbour and not to one of its links, so that neither a second link nor
/// a reconnect resets it.
struct KeyState {
    frames_in_bucket: TokenBucket,
    offers_in_bucket: TokenBucket,
    give_out_bucket: TokenBucket,
    bad_items: VecDeque<u64>,
    muted_until_ms: Option<u64>,
    unanswered: BoundedMap<Unanswered>,
    /// Links up with this key; with none, it is forgotten after [`REMEMBER_NEIGHBOUR_MS`].
    links: usize,
    left_at_ms: u64,
}

impl KeyState {
    fn new(now_ms: u64) -> Self {
        Self {
            frames_in_bucket: TokenBucket::new_full(now_ms, NEIGHBOUR_FRAME_BURST),
            offers_in_bucket: TokenBucket::new_full(now_ms, NEIGHBOUR_OFFER_BURST),
            give_out_bucket: TokenBucket::new_full(now_ms, NEIGHBOUR_GIVE_BURST),
            bad_items: VecDeque::new(),
            muted_until_ms: None,
            unanswered: BoundedMap::new(MAX_UNANSWERED),
            links: 0,
            left_at_ms: now_ms,
        }
    }

    fn forget_old_bad_items(&mut self, now_ms: u64) {
        while self
            .bad_items
            .front()
            .is_some_and(|&at| now_ms.saturating_sub(at) >= BAD_ITEM_WINDOW_MS)
        {
            self.bad_items.pop_front();
        }
    }

    /// An ask of this ID that brought nothing: silence, or `gone`. The next one of this
    /// neighbour waits. Returns true if it is given up: a later offer starts over, after one
    /// long pause.
    fn record_unanswered(&mut self, id: MessageId, now_ms: u64) -> bool {
        let mut attempts = self.unanswered.get(&id).map_or(0, |u| u.attempts) + 1;
        let given_up = attempts >= MAX_WANT_ATTEMPTS;
        let mut pause = MAX_RETRY_PAUSE_MS;
        if given_up {
            attempts = 0;
        } else {
            pause = pause.min(RETRY_PAUSE_MS << (attempts - 1).min(8));
        }
        let not_before_ms = now_ms.saturating_add(pause);
        let mark = Unanswered {
            attempts,
            not_before_ms,
        };
        self.unanswered.insert(id, mark);
        given_up
    }

    /// Returns true if this one mutes the neighbour.
    fn record_bad_item(&mut self, now_ms: u64) -> bool {
        self.forget_old_bad_items(now_ms);
        self.bad_items.push_back(now_ms);
        if self.bad_items.len() < BAD_ITEM_LIMIT {
            return false;
        }
        self.muted_until_ms = Some(now_ms.saturating_add(BAD_PEER_MUTE_MS));
        self.bad_items.clear();
        true
    }
}

struct NeighbourState {
    neighbour: NeighbourKey,
    medium: LinkMedium,
    own_code: Code,
    peer_code: Code,
    want_paused_until_ms: u64,
    /// Since when wants are held back without a break, or the last one that got through.
    held_back_since_ms: u64,
    offers: BTreeMap<MessageId, OfferEntry>,
    in_flight: BTreeMap<MessageId, InFlightWant>,
    /// Timed-out asks whose answer is still taken.
    late: BTreeMap<MessageId, InFlightWant>,
    pending_have: Vec<MessageId>,
    pending_have_set: HashSet<MessageId>,
    have_flush_at_ms: Option<u64>,
    /// Asked-for bodies waiting for a place on the link.
    item_queue: VecDeque<MessageId>,
    /// IDs for the next `gone`, while one is on the way. More than fit are left out: the
    /// asker's timeout covers them.
    pending_gone: Vec<MessageId>,
    on_way: VecDeque<Sent>,
    peer_knows: BoundedMap<u8>,
    /// What the neighbour listed or handed over itself, so need not be offered again.
    /// (`peer_knows` also holds what we merely told it, which may have been lost.)
    peer_has: SeenSet,
    repeat_at_ms: u64,
    repeat_pause_ms: u64,
    /// The last repeat ended here; the next goes on with what is older.
    repeat_below: Option<AgeKey>,
    /// Per body sent over this link: when last, and how often.
    sent_bodies: BoundedMap<(u64, usize)>,
    prefer_known_next: bool,
    /// The mute of this link's key.
    muted_until_ms: Option<u64>,
}

impl NeighbourState {
    fn new(neighbour: NeighbourKey, medium: LinkMedium, own_code: Code, peer_code: Code) -> Self {
        Self {
            neighbour,
            medium,
            own_code,
            peer_code,
            want_paused_until_ms: 0,
            held_back_since_ms: 0,
            offers: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            late: BTreeMap::new(),
            pending_have: Vec::new(),
            pending_have_set: HashSet::new(),
            have_flush_at_ms: None,
            item_queue: VecDeque::new(),
            pending_gone: Vec::new(),
            on_way: VecDeque::new(),
            peer_knows: BoundedMap::new(SEEN_CAPACITY),
            peer_has: SeenSet::new(SEEN_CAPACITY),
            repeat_at_ms: 0,
            repeat_pause_ms: HAVE_REPEAT_MS,
            repeat_below: None,
            sent_bodies: BoundedMap::new(SEEN_CAPACITY),
            prefer_known_next: true,
            muted_until_ms: None,
        }
    }

    fn is_muted(&self, now_ms: u64) -> bool {
        self.muted_until_ms.is_some_and(|until| now_ms < until)
    }

    fn queue_have(&mut self, id: MessageId, now_ms: u64) {
        if self.pending_have_set.insert(id) {
            // This `have` may be lost like any other.
            self.hurry_repeats(now_ms);
            self.pending_have.push(id);
            if self.have_flush_at_ms.is_none() {
                self.have_flush_at_ms = Some(now_ms.saturating_add(HAVE_BATCH_MS));
            }
        }
    }

    fn send(
        &mut self,
        link: LinkId,
        frame: SpreadFrame,
        now_ms: u64,
        next_number: &mut u64,
        outs: &mut Vec<Output>,
    ) {
        let (kind, body) = match &frame {
            SpreadFrame::Item { bytes, .. } => (OnWay::Item, message_id_from_wire(bytes)),
            SpreadFrame::Have { .. } => (OnWay::Have, None),
            SpreadFrame::Want { .. } => (OnWay::Want, None),
            SpreadFrame::Gone { .. } => (OnWay::Gone, None),
        };
        *next_number += 1;
        let number = *next_number;
        if self.on_way.len() >= MAX_UNREPORTED_SENDS {
            self.on_way.pop_front();
        }
        self.on_way.push_back(Sent {
            number,
            kind,
            body,
            at_ms: now_ms,
        });
        outs.push(Output::Send {
            link,
            number,
            frame,
        });
    }

    /// Those of `kind` that still hold a place on the link.
    fn holding(&self, kind: OnWay, now_ms: u64) -> impl Iterator<Item = &Sent> {
        self.on_way
            .iter()
            .filter(move |s| s.kind == kind && now_ms < s.lapses_at_ms())
    }

    fn on_way(&self, kind: OnWay, now_ms: u64) -> usize {
        self.holding(kind, now_ms).count()
    }

    /// Back to the short pause between repeats.
    fn hurry_repeats(&mut self, now_ms: u64) {
        self.repeat_pause_ms = HAVE_REPEAT_MS;
        self.repeat_at_ms = self.repeat_at_ms.min(next_repeat_ms(now_ms));
    }

    /// When the body last went over this link and how often, while that still counts.
    fn body_sends(&self, id: &MessageId, now_ms: u64) -> Option<(u64, usize)> {
        let sends = self.sent_bodies.get(id);
        sends.filter(|&(at, _)| now_ms.saturating_sub(at) < BODY_SEND_FORGET_MS)
    }

    /// The neighbour has not shown that it has the message, and could be given it.
    fn lacks(&self, id: &MessageId, held: &HeldMessage, clock: Clock) -> bool {
        !self.peer_has.contains(id) && held.offerable(clock)
    }

    /// Worth naming again in a repeated `have`.
    fn is_due(&self, id: &MessageId, held: &HeldMessage, clock: Clock) -> bool {
        self.lacks(id, held, clock)
            && self
                .body_sends(id, clock.mono_ms)
                .is_none_or(|(_, times)| times < MAX_BODY_SENDS)
    }

    /// Private traffic holds back the next `want`.
    fn holds_back(&self, now_ms: u64) -> bool {
        now_ms < self.want_paused_until_ms
            && now_ms < self.held_back_since_ms.saturating_add(PRIVATE_TRICKLE_MS)
    }

    fn mute(&mut self, until_ms: Option<u64>) {
        self.muted_until_ms = until_ms;
        self.in_flight.clear();
        self.late.clear();
        self.offers.clear();
        self.item_queue.clear();
        self.pending_gone.clear();
    }
}

/// Repeats of all links fall together, so that a phone wakes for them once.
fn next_repeat_ms(mono_ms: u64) -> u64 {
    (mono_ms / HAVE_REPEAT_MS)
        .saturating_add(1)
        .saturating_mul(HAVE_REPEAT_MS)
}

/// A signed time that a device showing `wall_secs` refuses (section A2).
fn out_of_range(sent_secs: u32, wall_secs: u64) -> bool {
    let sent = u64::from(sent_secs);
    sent > wall_secs.saturating_add(FUTURE_TOLERANCE_SECS)
        || wall_secs >= sent.saturating_add(MESSAGE_LIFETIME_SECS)
}

/// Checks whether adding `candidate` keeps every 60-second window at `<= AUTHOR_SIGNED_LIMIT`.
fn fits_signed_window(existing: &[u32], candidate: u32) -> bool {
    let mut times: Vec<u32> = existing.to_vec();
    times.push(candidate);
    times.sort_unstable();
    let mut left = 0_usize;
    for right in 0..times.len() {
        while u64::from(times[right]).saturating_sub(u64::from(times[left]))
            >= AUTHOR_SIGNED_WINDOW_SECS
        {
            left += 1;
        }
        if right - left + 1 > AUTHOR_SIGNED_LIMIT {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy)]
struct NameSeen {
    first_ms: u64,
    last_ms: u64,
}

/// The sending times of one name, for the 5-in-60-seconds rule.
#[derive(Default)]
struct SignedTimes {
    times: Vec<u32>,
    /// Monotonic, so that a device without a clock forgets too.
    touched_ms: u64,
}

/// Pure spreading state machine for Nearby messages.
pub struct Spread {
    /// Random per device and start; the daily choice per neighbour comes from it. `None`: an
    /// incoming 8 never stays an 8.
    eight_secret: Option<[u8; 16]>,
    held: BTreeMap<MessageId, HeldMessage>,
    seen: SeenSet,
    /// Refused because of this clock: the signed time per ID, so that a corrected clock lets
    /// them in again.
    refused_for_clock: BoundedMap<u32>,
    neighbours: BTreeMap<LinkId, NeighbourState>,
    /// Whose turn it is for the next free place: by neighbour, then among its links.
    turn_order: VecDeque<(NeighbourKey, VecDeque<LinkId>)>,
    /// One per linked neighbour key, and the recently gone ones.
    keys: BTreeMap<NeighbourKey, KeyState>,
    /// The number of the last `Send`.
    sends: u64,
    live_in_bucket: TokenBucket,
    history_in_bucket: TokenBucket,
    author_arrive_buckets: HashMap<PublicKey, TokenBucket>,
    author_signed_times: HashMap<PublicKey, SignedTimes>,
    author_tag_first_seen: HashMap<AuthorTag, NameSeen>,
    author_tag_recent: HashMap<AuthorTag, VecDeque<u64>>,
    clock_skew_events: VecDeque<(u64, MessageId, PublicKey, ClockSkewDirection)>,
    clock_warning: Option<ClockSkewDirection>,
    busy: bool,
    next_sweep_ms: u64,
    /// The time of the last input.
    now_ms: u64,
    wall_secs: Option<u64>,
    /// Places a waiting live or history offer needs in its bucket, set by `schedule_wants`.
    live_needed: Option<u64>,
    history_needed: Option<u64>,
    #[cfg(test)]
    schedule_runs: u64,
    /// Frames dropped for the frame budget.
    #[cfg(test)]
    dropped_frames: u64,
}

impl Spread {
    pub fn new(rng: Box<dyn Random>) -> Self {
        Self::with_random_eight(rng, true)
    }

    pub fn with_random_eight(mut rng: Box<dyn Random>, random_eight: bool) -> Self {
        let eight_secret = random_eight.then(|| {
            let mut secret = [0_u8; 16];
            rng.fill(&mut secret);
            secret
        });
        Self {
            eight_secret,
            held: BTreeMap::new(),
            seen: SeenSet::new(SEEN_CAPACITY),
            refused_for_clock: BoundedMap::new(MAX_REFUSED_FOR_CLOCK),
            neighbours: BTreeMap::new(),
            turn_order: VecDeque::new(),
            keys: BTreeMap::new(),
            sends: 0,
            live_in_bucket: TokenBucket::new_full(0, DEVICE_LIVE_BURST),
            history_in_bucket: TokenBucket::new_full(0, DEVICE_HISTORY_BURST),
            author_arrive_buckets: HashMap::new(),
            author_signed_times: HashMap::new(),
            author_tag_first_seen: HashMap::new(),
            author_tag_recent: HashMap::new(),
            clock_skew_events: VecDeque::new(),
            clock_warning: None,
            busy: false,
            next_sweep_ms: 0,
            now_ms: 0,
            wall_secs: None,
            live_needed: None,
            history_needed: None,
            #[cfg(test)]
            schedule_runs: 0,
            #[cfg(test)]
            dropped_frames: 0,
        }
    }

    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    pub fn held_ids(&self) -> Vec<MessageId> {
        self.held.keys().copied().collect()
    }

    pub fn get(&self, id: &MessageId) -> Option<&NearbyMessage> {
        self.held.get(id).map(|h| &h.message)
    }

    pub fn stored_hops(&self, id: &MessageId) -> Option<u8> {
        self.held.get(id).map(|h| h.hops)
    }

    pub fn is_own_passed_on(&self, id: &MessageId) -> Option<bool> {
        self.held.get(id).filter(|h| h.own).map(|h| h.passed_on)
    }

    pub fn shown_wall_secs(&self, id: &MessageId) -> Option<u64> {
        self.held.get(id).and_then(|h| h.shown_wall_secs)
    }

    /// Held messages in the order they were written, as far as this device can tell, whatever
    /// order they came in.
    ///
    /// The place goes by the travelled age, never by the author's clock: an age is never below
    /// zero, so no message can stand after one written once it was here. Ages are a little too
    /// low after a slow link, so the messages of one author take the order the author signed,
    /// within the places they have together. That is left out when signed times and ages differ
    /// by more than [`AUTHOR_ORDER_TOLERANCE_MS`] from one message to another: then the author's
    /// clock was changed, or an age is false.
    pub fn visible_messages(&self) -> Vec<&NearbyMessage> {
        let mut items: Vec<&HeldMessage> = self.held.values().collect();
        items.sort_by_key(|h| h.age_order_key());
        let mut places: HashMap<PublicKey, Vec<usize>> = HashMap::new();
        for (place, held) in items.iter().enumerate().filter(|(_, h)| !h.own) {
            places.entry(held.message.author()).or_default().push(place);
        }
        for places in places.into_values() {
            let mut signed: Vec<&HeldMessage> = places.iter().map(|&place| items[place]).collect();
            signed.sort_by_key(|h| h.message.sent_secs()); // Stable: equal times stay by age.
            // How far the author's clock is ahead of the ages; one honest clock keeps this steady.
            let ahead = |h: &&HeldMessage| {
                i64::from(h.message.sent_secs()) * 1000 - birth_ms(h.arrived_mono_ms, h.age_base_ms)
            };
            let (least, most) = (
                signed.iter().map(ahead).min(),
                signed.iter().map(ahead).max(),
            );
            if least
                .zip(most)
                .is_some_and(|(least, most)| most - least <= AUTHOR_ORDER_TOLERANCE_MS)
            {
                for (place, held) in places.into_iter().zip(signed) {
                    items[place] = held;
                }
            }
        }
        items.into_iter().map(|h| &h.message).collect()
    }

    pub fn seen_count(&self) -> usize {
        self.seen.len()
    }

    pub fn clock_warning(&self) -> Option<ClockSkewDirection> {
        self.clock_warning
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn is_neighbour_muted(&self, link: LinkId, now_ms: u64) -> bool {
        self.neighbours
            .get(&link)
            .is_some_and(|nb| nb.is_muted(now_ms))
    }

    /// Seconds the local user must wait before `author` may sign another message at `now_secs`
    /// under the 5-in-60-seconds rule.
    pub fn own_send_wait_secs(&self, author: &PublicKey, now_secs: u64) -> u64 {
        let Some(SignedTimes { times, .. }) = self.author_signed_times.get(author) else {
            return 0;
        };
        let window_start = now_secs.saturating_sub(AUTHOR_SIGNED_WINDOW_SECS - 1);
        let recent: Vec<u64> = times
            .iter()
            .copied()
            .map(u64::from)
            .filter(|&t| t >= window_start && t <= now_secs)
            .collect();
        if recent.len() < AUTHOR_SIGNED_LIMIT {
            return 0;
        }
        let earliest_blocking = recent[recent.len() - AUTHOR_SIGNED_LIMIT];
        earliest_blocking
            .saturating_add(AUTHOR_SIGNED_WINDOW_SECS)
            .saturating_sub(now_secs)
    }

    /// Earliest future monotonic timestamp with scheduled work (batch flush, want timeout,
    /// unpause, unmute, or sweep).
    pub fn next_timer_ms(&self) -> Option<u64> {
        let now = self.now_ms;
        let mut next: Option<u64> = None;
        let mut consider = |t: u64| {
            next = Some(next.map_or(t, |cur| cur.min(t)));
        };
        let budgets = [
            self.live_needed.and_then(|n| {
                self.live_in_bucket
                    .ready_at(n, DEVICE_LIVE_PER_MIN, DEVICE_LIVE_BURST)
            }),
            self.history_needed.and_then(|n| {
                self.history_in_bucket
                    .ready_at(n, DEVICE_HISTORY_PER_MIN, DEVICE_HISTORY_BURST)
            }),
        ];
        for t in budgets.into_iter().flatten().filter(|&t| t > now) {
            consider(t);
        }
        // Housekeeping is due when a message ends or the clock warning may change. Offers and
        // the other tables are cleaned on whatever wakes the caller next.
        let warning_ends = self
            .clock_warning
            .and(self.clock_skew_events.front())
            .map(|event| event.0.saturating_add(WRONG_CLOCK_WINDOW_MS));
        if let Some(t) = self
            .held
            .values()
            .map(|h| h.ends_at_ms(now, self.wall_secs))
            .chain(warning_ends)
            .min()
        {
            consider(t.max(self.next_sweep_ms));
        }
        let clock = Clock {
            mono_ms: now,
            wall_secs: self.wall_secs,
        };
        for nb in self.neighbours.values() {
            if let Some(at) = nb.have_flush_at_ms {
                consider(at);
            }
            if nb.repeat_at_ms > now && self.held.iter().any(|(id, h)| nb.lacks(id, h, clock)) {
                consider(nb.repeat_at_ms);
            }
            if let Some(until) = nb.muted_until_ms {
                consider(until);
            }
            if nb.want_paused_until_ms > now && !nb.offers.is_empty() {
                consider(nb.want_paused_until_ms);
                let trickle = nb.held_back_since_ms.saturating_add(PRIVATE_TRICKLE_MS);
                if trickle > now {
                    consider(trickle);
                }
            }
            if let Some(key) = self.keys.get(&nb.neighbour)
                && let Some(t) = nb
                    .offers
                    .keys()
                    .filter_map(|id| key.unanswered.get(id))
                    .map(|u| u.not_before_ms)
                    .filter(|&t| t > now)
                    .min()
            {
                consider(t);
            }
            if let Some(t) = nb.in_flight.values().map(|w| w.expires_ms).min() {
                consider(t);
            }
            // What waits for a place goes on when the place lapses, if no report frees it.
            let waiting = [
                (OnWay::Item, !nb.item_queue.is_empty()),
                (OnWay::Have, !nb.pending_have.is_empty()),
                (OnWay::Gone, !nb.pending_gone.is_empty()),
            ];
            for (kind, waits) in waiting {
                if waits && let Some(t) = nb.holding(kind, now).map(Sent::lapses_at_ms).min() {
                    consider(t);
                }
            }
        }
        next
    }

    /// Export all currently held messages for persistence. Call after a tick/sweep to exclude
    /// expired items.
    pub fn export(&self, mono_ms: u64) -> Vec<ExportedMessage> {
        self.held
            .values()
            .map(|h| ExportedMessage {
                wire: h.message.wire_bytes().to_vec(),
                hops: h.hops,
                age_secs: h.age_secs(mono_ms),
                own: h.own,
                passed_on: h.passed_on,
                shown_wall_secs: h.shown_wall_secs,
            })
            .collect()
    }

    /// The seen IDs, oldest first, to be saved with [`Self::export`].
    pub fn export_seen(&self) -> Vec<MessageId> {
        self.seen.order.iter().copied().collect()
    }

    /// Put back what [`Self::export_seen`] gave, after [`Self::restore`], so that deleted
    /// messages do not return.
    pub fn restore_seen(&mut self, ids: &[MessageId]) {
        // Without a trusted clock nothing was restored, so all of it is fetched again.
        if self.wall_secs.is_none() {
            return;
        }
        // The held ones were entered by `restore`; put them back in their old places.
        let held = std::mem::replace(&mut self.seen, SeenSet::new(SEEN_CAPACITY));
        for &id in ids.iter().chain(&held.order) {
            self.seen.insert(id);
        }
    }

    /// Restore messages after a restart with a trusted clock, adding `downtime_secs` to every
    /// stored age and dropping invalid or expired records (section A2).
    pub fn restore(
        exported: Vec<ExportedMessage>,
        downtime_secs: u64,
        clock: Clock,
        rng: Box<dyn Random>,
    ) -> Self {
        let mut s = Self::new(rng);
        s.now_ms = clock.mono_ms;
        s.wall_secs = clock.wall_secs;
        s.next_sweep_ms = clock.mono_ms.saturating_add(SWEEP_INTERVAL_MS);
        // Without a trusted clock the time off is unknown: start empty (section A2).
        let Some(wall) = clock.wall_secs else {
            return s;
        };
        for rec in exported {
            let Ok(message) = NearbyMessage::decode_verified(&rec.wire) else {
                continue;
            };
            let age_secs = u64::from(rec.age_secs).saturating_add(downtime_secs);
            if age_secs >= MESSAGE_LIFETIME_SECS {
                continue;
            }
            if wall >= u64::from(message.sent_secs()).saturating_add(MESSAGE_LIFETIME_SECS) {
                continue;
            }
            if s.held.len() >= MAX_HELD_MESSAGES {
                break;
            }
            let id = message.id();
            if s.held.contains_key(&id) {
                continue;
            }
            let author = message.author();
            let sent = message.sent_secs();
            s.record_author_signed_time(author, sent, clock.mono_ms);
            s.record_name(message.author_tag(), clock.mono_ms);
            s.seen.insert(id);
            s.held.insert(
                id,
                HeldMessage {
                    message,
                    hops: rec.hops.min(MAX_HOPS),
                    age_base_ms: age_secs.saturating_mul(1000),
                    arrived_mono_ms: clock.mono_ms,
                    origin: None,
                    own: rec.own,
                    passed_on: rec.passed_on,
                    shown_wall_secs: rec.shown_wall_secs,
                },
            );
        }
        s
    }

    /// Clear all held state and caches (used on restart when the device has no trusted clock).
    pub fn discard_all(&mut self) {
        self.held.clear();
        self.seen.clear();
        self.refused_for_clock = BoundedMap::new(MAX_REFUSED_FOR_CLOCK);
        self.author_arrive_buckets.clear();
        self.author_signed_times.clear();
        self.author_tag_first_seen.clear();
        self.author_tag_recent.clear();
        self.clock_skew_events.clear();
        self.clock_warning = None;
        self.busy = false;
        for nb in self.neighbours.values_mut() {
            nb.offers.clear();
            nb.in_flight.clear();
            nb.late.clear();
            nb.item_queue.clear();
            nb.pending_gone.clear();
            nb.pending_have.clear();
            nb.pending_have_set.clear();
            nb.have_flush_at_ms = None;
        }
    }

    pub fn handle(&mut self, clock: Clock, input: Input) -> Vec<Output> {
        let mut outs = Vec::new();
        self.now_ms = clock.mono_ms;
        self.wall_secs = clock.wall_secs;
        for nb in self.neighbours.values_mut() {
            if !nb.is_muted(clock.mono_ms) {
                nb.muted_until_ms = None;
            }
        }
        self.sweep_if_due(clock, &mut outs);
        // Before the input, so that what it brings is not repeated at once, and so that no
        // repeat time is left in the past.
        self.repeat_haves(clock, &mut outs);
        match input {
            Input::NeighbourUp {
                link,
                neighbour,
                medium,
                own_code,
                peer_code,
            } => {
                self.neighbour_down(clock, link, &mut outs);
                let nb = NeighbourState::new(neighbour, medium, own_code, peer_code);
                self.neighbour_up(clock, link, nb, &mut outs);
            }
            Input::NeighbourDown { link } => {
                self.neighbour_down(clock, link, &mut outs);
            }
            Input::PrivateActivity { link } => {
                self.handle_private_activity(clock, link, &mut outs);
            }
            Input::Frame { link, frame } => {
                self.handle_frame(clock, link, frame, &mut outs);
            }
            Input::LocalMessage { message } => {
                self.handle_local_message(clock, message, &mut outs);
            }
            Input::Written { link, number } => {
                self.handle_written(link, number, &mut outs);
            }
            Input::Tick => {
                self.flush_pending_haves(clock, &mut outs);
                self.expire_wants(clock);
                self.schedule_wants(clock, &mut outs);
            }
        }
        // Whatever the input was, nothing is left waiting for a place that is free.
        self.resume_sends(clock, &mut outs);
        outs
    }

    fn resume_sends(&mut self, clock: Clock, outs: &mut Vec<Output>) {
        let waiting: Vec<LinkId> = self
            .neighbours
            .iter()
            .filter(|(_, nb)| {
                !nb.item_queue.is_empty()
                    || !nb.pending_gone.is_empty()
                    || (!nb.pending_have.is_empty() && nb.have_flush_at_ms.is_none())
            })
            .map(|(&link, _)| link)
            .collect();
        for link in waiting {
            self.send_items(clock, link, outs);
            self.flush_gone(clock, link, outs);
            // Not while newer IDs are still being collected.
            if self
                .neighbours
                .get(&link)
                .is_some_and(|nb| nb.have_flush_at_ms.is_none() && !nb.pending_have.is_empty())
            {
                self.flush_have(clock, link, outs);
            }
        }
    }

    /// Section A5. The same answer for one neighbour all day, also after a reconnect.
    fn received_hops(
        secret: Option<[u8; 16]>,
        neighbour: NeighbourKey,
        now_ms: u64,
        hops_left: u8,
    ) -> u8 {
        let kept = hops_left == MAX_HOPS
            && secret.is_some_and(|secret| {
                let digest = Sha256::new()
                    .chain_update(secret)
                    .chain_update(neighbour.0)
                    .chain_update((now_ms / RANDOM_EIGHT_DAY_MS).to_be_bytes())
                    .finalize();
                digest[0] % RANDOM_EIGHT_DIVISOR == 0
            });
        if kept {
            MAX_HOPS
        } else {
            hops_left.min(MAX_HOPS).saturating_sub(1)
        }
    }

    fn neighbour_up(
        &mut self,
        clock: Clock,
        link: LinkId,
        mut nb: NeighbourState,
        outs: &mut Vec<Output>,
    ) {
        let state = self
            .keys
            .entry(nb.neighbour)
            .or_insert_with(|| KeyState::new(clock.mono_ms));
        if state.links == 0
            && clock.mono_ms.saturating_sub(state.left_at_ms) >= REMEMBER_NEIGHBOUR_MS
        {
            *state = KeyState::new(clock.mono_ms);
        }
        state.links += 1;
        nb.muted_until_ms = state.muted_until_ms.filter(|&until| until > clock.mono_ms);
        nb.repeat_at_ms = next_repeat_ms(clock.mono_ms);
        self.neighbours.insert(link, nb);
        let key = self.neighbours[&link].neighbour;
        match self.turn_order.iter_mut().find(|(k, _)| *k == key) {
            Some((_, links)) => links.push_back(link),
            None => self.turn_order.push_back((key, VecDeque::from([link]))),
        }
        self.send_newcomer_haves(clock, link, outs);
    }

    fn neighbour_down(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        let Some(nb) = self.neighbours.remove(&link) else {
            return;
        };
        // Asks outstanding on this link brought nothing: they count against the neighbour's
        // key, like a timeout or a `gone`. Dropping them silently would let two keys
        // alternate disconnect/reconnect and keep an ID from every honest neighbour
        // (review4 section 2.2). Late asks already counted when they timed out. A first
        // disconnect is recorded without a pause — an ordinary dropped link loses frames
        // honestly — and only later ones pause, as silence does; the rotation attack
        // needs the second disconnect of each key to be paused, and honest churn mostly
        // never reaches it. The record itself is what must survive the reconnect.
        let key = nb.neighbour;
        let mut given_up = Vec::new();
        if let Some(state) = self.keys.get_mut(&key) {
            for &id in nb.in_flight.keys() {
                if state.unanswered.get(&id).is_none() {
                    state.unanswered.insert(
                        id,
                        Unanswered {
                            attempts: 1,
                            not_before_ms: clock.mono_ms,
                        },
                    );
                } else if state.record_unanswered(id, clock.mono_ms) {
                    given_up.push((key, id));
                }
            }
        }
        self.release_key(clock.mono_ms, key);
        // Held messages carry the neighbour's key directly, so they stay its group across
        // reconnects with no reassignment here.
        self.turn_order.retain_mut(|(_, links)| {
            links.retain(|&id| id != link);
            !links.is_empty()
        });
        // A fifth unanswered ask drops this key's offers of the ID on every link.
        for (key, id) in given_up {
            self.drop_offers_of_key(key, id);
        }
        self.schedule_wants(clock, outs);
    }

    fn release_key(&mut self, now_ms: u64, key: NeighbourKey) {
        if let Some(state) = self.keys.get_mut(&key) {
            state.links = state.links.saturating_sub(1);
            if state.links == 0 {
                state.left_at_ms = now_ms;
                // The key's state, its unanswered asks included, is kept for
                // REMEMBER_NEIGHBOUR_MS (see the retain below and `neighbour_up`): a
                // reconnect inside that span must not wipe the record. The map is still
                // bounded (MAX_UNANSWERED per key, MAX_REMEMBERED_NEIGHBOURS keys).
            }
        }
        self.keys.retain(|_, state| {
            state.links > 0 || now_ms.saturating_sub(state.left_at_ms) < REMEMBER_NEIGHBOUR_MS
        });
        let gone = self.keys.iter().filter(|(_, state)| state.links == 0);
        if gone.clone().count() > MAX_REMEMBERED_NEIGHBOURS
            && let Some(oldest) = gone
                .min_by_key(|(_, state)| state.left_at_ms)
                .map(|(&key, _)| key)
        {
            self.keys.remove(&oldest);
        }
    }

    fn send_newcomer_haves(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        if let Some(nb) = self.neighbours.get_mut(&link) {
            for (&id, held) in &self.held {
                if held.offerable(clock) && nb.pending_have_set.insert(id) {
                    nb.pending_have.push(id);
                }
            }
        }
        self.flush_have(clock, link, outs);
    }

    /// Free the place; `resume_sends` then fills it.
    fn handle_private_activity(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        let Some((lapsed, has_offers)) = self.neighbours.get(&link).map(|nb| {
            (
                clock.mono_ms >= nb.want_paused_until_ms,
                !nb.offers.is_empty(),
            )
        }) else {
            return;
        };
        // Timers may lag behind all these frames: overdue asks expire here too, not only
        // on the next tick, or their places stay taken while new offers wait.
        self.expire_wants(clock);
        // A pause that is over is used before a new one starts: the timer for it may be late.
        if lapsed && has_offers {
            self.schedule_wants(clock, outs);
        }
        let Some(nb) = self.neighbours.get_mut(&link) else {
            return;
        };
        if lapsed {
            nb.held_back_since_ms = clock.mono_ms;
        }
        nb.want_paused_until_ms = clock.mono_ms.saturating_add(PRIVATE_DEFER_MS);
        // The one that is due may go now; a timer for it might never be reached, as each
        // private frame moves it.
        if !nb.holds_back(clock.mono_ms) && !nb.offers.is_empty() {
            self.schedule_wants(clock, outs);
            if let Some(nb) = self.neighbours.get_mut(&link) {
                // Nothing could be asked: look again after the same time.
                if !nb.holds_back(clock.mono_ms) {
                    nb.held_back_since_ms = clock.mono_ms;
                }
            }
        }
    }

    /// One `have` frame per link and period with what the neighbour may have missed, newest
    /// first, going on where the last one ended.
    fn repeat_haves(&mut self, clock: Clock, outs: &mut Vec<Output>) {
        for (&link, nb) in &mut self.neighbours {
            if clock.mono_ms < nb.repeat_at_ms {
                continue;
            }
            if nb.is_muted(clock.mono_ms) {
                nb.repeat_at_ms = next_repeat_ms(clock.mono_ms);
                continue;
            }
            if nb.on_way(OnWay::Have, clock.mono_ms) > 0 || !nb.pending_have.is_empty() {
                nb.repeat_at_ms = clock.mono_ms.saturating_add(REPEAT_BUSY_MS);
                continue;
            }
            let mut due: Vec<(AgeKey, &HeldMessage)> = self
                .held
                .iter()
                .filter(|(id, held)| nb.is_due(id, held, clock))
                .map(|(_, held)| (held.age_order_key(), held))
                .collect();
            due.sort_unstable_by_key(|&(key, _)| Reverse(key));
            let mut from = nb
                .repeat_below
                .map_or(0, |below| due.partition_point(|&(key, _)| key >= below));
            if from >= due.len() {
                from = 0;
            }
            let to = due.len().min(from + MAX_HAVE_ITEMS);
            nb.repeat_below = (to < due.len()).then(|| due[to - 1].0);
            // Every due message has been named once more and nothing was asked for: wait longer.
            if nb.repeat_below.is_none() {
                nb.repeat_pause_ms = (nb.repeat_pause_ms * 2).min(HAVE_REPEAT_MAX_MS);
            }
            let longer = nb.repeat_pause_ms - HAVE_REPEAT_MS;
            nb.repeat_at_ms = next_repeat_ms(clock.mono_ms).saturating_add(longer);
            let entries: Vec<HaveEntry> = due[from..to]
                .iter()
                .map(|(_, held)| HaveEntry {
                    id: held.message.id(),
                    author_tag: held.message.author_tag(),
                    hops_left: held.hops,
                    age_secs: held.age_secs(clock.mono_ms),
                })
                .collect();
            if entries.is_empty() {
                continue;
            }
            for e in &entries {
                nb.peer_knows.raise(e.id, e.hops_left);
            }
            let frame = SpreadFrame::Have {
                sender: nb.own_code,
                class: CLASS_CHANNEL,
                entries,
            };
            nb.send(link, frame, clock.mono_ms, &mut self.sends, outs);
        }
    }

    fn handle_written(&mut self, link: LinkId, number: u64, outs: &mut Vec<Output>) {
        let Some(nb) = self.neighbours.get_mut(&link) else {
            return;
        };
        let Some(at) = nb.on_way.iter().position(|s| s.number == number) else {
            return;
        };
        // Writes are in order, so what was sent before and not reported is lost.
        let Some(sent) = nb.on_way.drain(..=at).next_back() else {
            return;
        };
        if let Some(id) = sent.body
            && let Some(held) = self.held.get_mut(&id)
            && held.own
            && !held.passed_on
        {
            held.passed_on = true;
            outs.push(Output::OwnPassedOn { id });
        }
    }

    fn resolve_sender_link(&self, link: Option<LinkId>, sender: Code) -> Option<LinkId> {
        if let Some(l) = link {
            let nb = self.neighbours.get(&l)?;
            return (nb.peer_code == sender).then_some(l);
        }
        let mut found = None;
        for (&l, nb) in &self.neighbours {
            if nb.peer_code == sender {
                if found.is_some() {
                    return None;
                }
                found = Some(l);
            }
        }
        found
    }

    fn handle_frame(
        &mut self,
        clock: Clock,
        link: Option<LinkId>,
        frame: SpreadFrame,
        outs: &mut Vec<Output>,
    ) {
        let Some(link) = self.resolve_sender_link(link, frame.sender_code()) else {
            return;
        };
        if let Some(nb) = self.neighbours.get_mut(&link) {
            if nb.is_muted(clock.mono_ms) {
                return;
            }
            nb.muted_until_ms = None;
        }
        if !matches!(frame, SpreadFrame::Item { .. }) && !self.take_frame(clock, link) {
            return;
        }
        match frame {
            SpreadFrame::Have { class, entries, .. } if class == CLASS_CHANNEL => {
                self.handle_have(clock, link, entries, outs);
            }
            SpreadFrame::Want { class, ids, .. } if class == CLASS_CHANNEL => {
                self.handle_want(clock, link, ids, outs);
            }
            SpreadFrame::Item {
                class,
                hops_left,
                age_secs,
                bytes,
                ..
            } if class == CLASS_CHANNEL => {
                self.handle_item(clock, link, hops_left, age_secs, bytes, outs);
            }
            SpreadFrame::Gone { ids, .. } => {
                self.handle_gone(clock, link, ids, outs);
            }
            _ => {}
        }
    }

    fn take_frame(&mut self, clock: Clock, link: LinkId) -> bool {
        let Some(nb) = self.neighbours.get(&link) else {
            return false;
        };
        let taken = self.keys.get_mut(&nb.neighbour).is_some_and(|key| {
            key.frames_in_bucket.take(
                clock.mono_ms,
                NEIGHBOUR_FRAME_PER_MIN,
                NEIGHBOUR_FRAME_BURST,
            )
        });
        #[cfg(test)]
        {
            self.dropped_frames += u64::from(!taken);
        }
        taken
    }

    fn handle_have(
        &mut self,
        clock: Clock,
        link: LinkId,
        entries: Vec<HaveEntry>,
        outs: &mut Vec<Output>,
    ) {
        let mut raised_ids = Vec::new();
        for entry in entries {
            let Some(nb) = self.neighbours.get_mut(&link) else {
                return;
            };
            nb.peer_knows.raise(entry.id, entry.hops_left);
            nb.peer_has.insert(entry.id);
            if entry.hops_left == 0 {
                continue;
            }
            let keep_hops = Self::received_hops(
                self.eight_secret,
                nb.neighbour,
                clock.mono_ms,
                entry.hops_left,
            );
            if let Some(held) = self.held.get_mut(&entry.id) {
                if keep_hops > held.hops {
                    held.hops = keep_hops;
                    raised_ids.push(entry.id);
                }
                continue;
            }
            let refused = self
                .refused_for_clock
                .get(&entry.id)
                .zip(clock.wall_secs)
                .is_some_and(|(sent, wall)| out_of_range(sent, wall));
            if refused
                || self.seen.contains(&entry.id)
                || u64::from(entry.age_secs) >= MESSAGE_LIFETIME_SECS
            {
                continue;
            }
            if nb.in_flight.contains_key(&entry.id) {
                if let Some(offer) = nb.offers.get_mut(&entry.id) {
                    offer.hops_left = offer.hops_left.max(entry.hops_left);
                }
                continue;
            }
            // Only a new waiting offer takes memory, so only that uses the offer budget. A
            // reconnect repeats everything the neighbour holds, which is mostly known here.
            if !nb.offers.contains_key(&entry.id)
                && !self.keys.get_mut(&nb.neighbour).is_some_and(|key| {
                    key.offers_in_bucket.take(
                        clock.mono_ms,
                        NEIGHBOUR_OFFER_PER_MIN,
                        NEIGHBOUR_OFFER_BURST,
                    )
                })
            {
                continue;
            }
            let previous = nb.offers.get(&entry.id).map(|o| o.hops_left);
            let replace_offer = previous.is_none_or(|hops| entry.hops_left > hops);
            if replace_offer {
                if !nb.offers.contains_key(&entry.id) && nb.offers.len() >= MAX_OFFERS_PER_NEIGHBOUR
                {
                    let oldest = nb
                        .offers
                        .iter()
                        .max_by_key(|(id, o)| {
                            (
                                o.effective_age_secs(clock.mono_ms),
                                Reverse(o.received_mono_ms),
                                **id,
                            )
                        })
                        .map(|(id, o)| (*id, o.effective_age_secs(clock.mono_ms)));
                    if let Some((evict_id, evict_age)) = oldest {
                        if u64::from(entry.age_secs) >= evict_age {
                            continue;
                        }
                        nb.offers.remove(&evict_id);
                    }
                }
                nb.offers.insert(
                    entry.id,
                    OfferEntry {
                        author_tag: entry.author_tag,
                        hops_left: entry.hops_left,
                        age_secs: entry.age_secs,
                        received_mono_ms: clock.mono_ms,
                    },
                );
            }
        }
        for id in raised_ids {
            self.queue_have_for_others(id, Some(link), clock.mono_ms);
        }
        self.schedule_wants(clock, outs);
    }

    fn handle_want(
        &mut self,
        clock: Clock,
        link: LinkId,
        ids: Vec<MessageId>,
        outs: &mut Vec<Output>,
    ) {
        if let Some(nb) = self.neighbours.get_mut(&link)
            && !ids.is_empty()
        {
            nb.hurry_repeats(clock.mono_ms);
        }
        let mut gone = Vec::new();
        for id in ids {
            let Some(nb) = self.neighbours.get_mut(&link) else {
                return;
            };
            // A repeat is answered only once the asker's timeout has passed. Saying `gone`
            // would make it give up a body that may still be on the way.
            if nb.item_queue.contains(&id)
                || nb
                    .body_sends(&id, clock.mono_ms)
                    .is_some_and(|(at, times)| {
                        times >= MAX_BODY_SENDS
                            || clock.mono_ms.saturating_sub(at) < WANT_TIMEOUT_MS
                    })
            {
                continue;
            }
            if !self.held.get(&id).is_some_and(|h| h.offerable(clock)) {
                gone.push(id);
                continue;
            }
            if nb.item_queue.len() >= MAX_HELD_MESSAGES
                || !self.keys.get_mut(&nb.neighbour).is_some_and(|key| {
                    key.give_out_bucket.take(
                        clock.mono_ms,
                        NEIGHBOUR_GIVE_PER_MIN,
                        NEIGHBOUR_GIVE_BURST,
                    )
                })
            {
                break;
            }
            nb.item_queue.push_back(id);
        }
        self.send_gone(clock, link, gone, outs);
        self.send_items(clock, link, outs);
    }

    fn send_gone(
        &mut self,
        clock: Clock,
        link: LinkId,
        ids: Vec<MessageId>,
        outs: &mut Vec<Output>,
    ) {
        if let Some(nb) = self.neighbours.get_mut(&link) {
            for id in ids {
                if nb.pending_gone.len() < MAX_GONE_IDS && !nb.pending_gone.contains(&id) {
                    nb.pending_gone.push(id);
                }
            }
        }
        self.flush_gone(clock, link, outs);
    }

    /// At most one `gone` is on the way to a neighbour.
    fn flush_gone(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        let Some(nb) = self.neighbours.get_mut(&link) else {
            return;
        };
        if nb.pending_gone.is_empty() || nb.on_way(OnWay::Gone, clock.mono_ms) > 0 {
            return;
        }
        let ids = std::mem::take(&mut nb.pending_gone);
        let sender = nb.own_code;
        let frame = SpreadFrame::Gone { sender, ids };
        nb.send(link, frame, clock.mono_ms, &mut self.sends, outs);
    }

    /// Move queued bodies onto the link while it has room (section A7).
    fn send_items(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        let mut gone = Vec::new();
        let Some(nb) = self.neighbours.get_mut(&link) else {
            return;
        };
        while nb.on_way(OnWay::Item, clock.mono_ms) < nb.medium.max_outstanding() {
            let Some(id) = nb.item_queue.pop_front() else {
                break;
            };
            let Some(held) = self.held.get(&id).filter(|h| h.offerable(clock)) else {
                gone.push(id);
                continue;
            };
            let hops_left = held.hops;
            let times = nb
                .body_sends(&id, clock.mono_ms)
                .map_or(0, |(_, times)| times);
            nb.sent_bodies.insert(id, (clock.mono_ms, times + 1));
            nb.peer_knows.raise(id, hops_left);
            let frame = SpreadFrame::Item {
                sender: nb.own_code,
                class: CLASS_CHANNEL,
                hops_left,
                age_secs: held.age_secs(clock.mono_ms),
                bytes: held.message.wire_bytes().to_vec(),
            };
            nb.send(link, frame, clock.mono_ms, &mut self.sends, outs);
        }
        self.send_gone(clock, link, gone, outs);
    }

    fn handle_gone(
        &mut self,
        clock: Clock,
        link: LinkId,
        ids: Vec<MessageId>,
        outs: &mut Vec<Output>,
    ) {
        let mut changed = false;
        let mut given_up = Vec::new();
        if let Some(nb) = self.neighbours.get_mut(&link) {
            let key = nb.neighbour;
            for &id in &ids {
                // `gone` for what was asked counts as no answer. Or several links could pass
                // an ID round by offering it again, and no other neighbour would be asked.
                if nb.in_flight.remove(&id).is_some() {
                    changed = true;
                    let state = self.keys.get_mut(&key);
                    if state.is_some_and(|state| state.record_unanswered(id, clock.mono_ms)) {
                        given_up.push((key, id));
                    }
                }
                changed |= nb.late.remove(&id).is_some();
                changed |= nb.offers.remove(&id).is_some();
            }
        }
        for (key, id) in given_up {
            self.drop_offers_of_key(key, id);
        }
        // A frame that changes nothing costs next to nothing.
        if changed {
            self.schedule_wants(clock, outs);
        }
    }

    fn handle_item(
        &mut self,
        clock: Clock,
        link: LinkId,
        hops_left: u8,
        age_secs: u16,
        bytes: Vec<u8>,
        outs: &mut Vec<Output>,
    ) {
        // Hard rule (section A4): unsolicited items are dropped before signature verification.
        let Some(wire_id) = message_id_from_wire(&bytes) else {
            return;
        };
        let Some((want, late)) = self.neighbours.get_mut(&link).and_then(|nb| {
            let late = nb.late.remove(&wire_id);
            match nb.in_flight.remove(&wire_id) {
                Some(want) => Some((want, false)),
                None => late.map(|want| (want, true)),
            }
        }) else {
            return;
        };
        // Every body costs one place, whatever becomes of it (section A6). One asked for in
        // time and still reserved has its place promised, so it always pays. A late one, or
        // one whose promise was given up (below), may only use a place that is promised to
        // no other neighbour; otherwise the offer stays and is asked again.
        let own_key = self.neighbours.get(&link).map(|nb| nb.neighbour);
        let unreserved = late || !want.reserved;
        let promised = if unreserved {
            self.neighbours
                .values()
                .filter(|nb| Some(nb.neighbour) != own_key)
                .flat_map(|nb| &nb.in_flight)
                .filter(|&(_, w)| w.reserved && w.is_live == want.is_live)
                .count() as u64
        } else {
            0
        };
        let (bucket, per_min, burst) = if want.is_live {
            (
                &mut self.live_in_bucket,
                DEVICE_LIVE_PER_MIN,
                DEVICE_LIVE_BURST,
            )
        } else {
            (
                &mut self.history_in_bucket,
                DEVICE_HISTORY_PER_MIN,
                DEVICE_HISTORY_BURST,
            )
        };
        let tokens_before = bucket.available_tokens(clock.mono_ms, per_min, burst);
        let paid = tokens_before > promised && bucket.take(clock.mono_ms, per_min, burst);
        if !paid {
            self.schedule_wants(clock, outs);
            return;
        }
        if unreserved {
            // This answer spent a token that may have been covering one of this neighbour's
            // own reserved asks. Keep the invariant that the tokens left cover every
            // reserved ask: give up one of its own promises, or its owner could spend the
            // token promised to another neighbour next (review4 section 2.1).
            let available_after = tokens_before.saturating_sub(1);
            loop {
                let total_reserved = self
                    .neighbours
                    .values()
                    .flat_map(|nb| nb.in_flight.values())
                    .filter(|w| w.reserved && w.is_live == want.is_live)
                    .count() as u64;
                if available_after >= total_reserved {
                    break;
                }
                let mut given_up = false;
                if let Some(own_key) = own_key {
                    for nb in self
                        .neighbours
                        .values_mut()
                        .filter(|nb| nb.neighbour == own_key)
                    {
                        if let Some(w) = nb
                            .in_flight
                            .values_mut()
                            .find(|w| w.reserved && w.is_live == want.is_live)
                        {
                            w.reserved = false;
                            given_up = true;
                            break;
                        }
                    }
                }
                if !given_up {
                    break;
                }
            }
        }
        let own_offer = self
            .neighbours
            .get_mut(&link)
            .and_then(|nb| nb.offers.remove(&wire_id));

        let message = match NearbyMessage::decode_verified(&bytes) {
            Ok(message) => message,
            // A newer version may send what this one does not know. The ID is the hash of these
            // bytes, so remembering it shuts out nothing else.
            Err(
                NearbyError::UnsupportedVersion(_)
                | NearbyError::UnsupportedKind(_)
                | NearbyError::InvalidName(_)
                | NearbyError::InvalidText(_),
            ) => {
                self.seen.insert(wire_id);
                self.clear_offers_for_id(wire_id);
                self.schedule_wants(clock, outs);
                return;
            }
            Err(_) => {
                self.punish(clock, link);
                self.schedule_wants(clock, outs);
                return;
            }
        };
        if message.id() != wire_id || message.author_tag() != want.offer.author_tag {
            self.punish(clock, link);
            self.schedule_wants(clock, outs);
            return;
        }
        let id = message.id();
        let sent = u64::from(message.sent_secs());
        // Hops and age are unsigned. A false one costs this neighbour's offer only: the next
        // neighbour is asked and the ID is not marked as seen (section A5).
        if hops_left == 0 || u64::from(age_secs) >= MESSAGE_LIFETIME_SECS {
            // An honest device never offers or sends these.
            self.punish(clock, link);
            self.schedule_wants(clock, outs);
            return;
        }
        // The most the signed time allows the age to be, if this clock can judge it.
        let signed_bound = clock.wall_secs.and_then(|wall| {
            let in_range = sent <= wall.saturating_add(FUTURE_TOLERANCE_SECS)
                && wall < sent.saturating_add(MESSAGE_LIFETIME_SECS);
            in_range.then(|| {
                wall.saturating_sub(sent)
                    .saturating_add(FUTURE_TOLERANCE_SECS)
            })
        });
        let age_secs = match signed_bound {
            Some(bound) if u64::from(age_secs) > bound => {
                // A body older than the neighbour's own offer of it said is false or damaged:
                // refuse it and ask the next. It may be a wrong clock, so no bad item.
                let offer = own_offer.unwrap_or(want.offer);
                let offered = offer.effective_age_secs(clock.mono_ms);
                if u64::from(age_secs) > offered.saturating_add(FUTURE_TOLERANCE_SECS) {
                    self.schedule_wants(clock, outs);
                    return;
                }
                // Otherwise its author's clock is probably fast. Keeping the most the signed
                // time allows ends nothing early by more than the tolerance.
                bound as u16
            }
            _ => age_secs,
        };
        // Without a clock nothing bounds a false age, which would end the message here early.
        // So the lowest age anyone claims for it is believed. A liar gains a longer life for
        // it, as it could already by sending a low age itself (section A2).
        let age_secs = if clock.wall_secs.is_some() {
            age_secs
        } else {
            self.neighbours
                .values()
                .filter_map(|nb| nb.offers.get(&id))
                .chain(own_offer.as_ref())
                .chain(std::iter::once(&want.offer))
                .filter(|offer| offer.author_tag == message.author_tag())
                .map(|offer| offer.effective_age_secs(clock.mono_ms))
                .fold(u64::from(age_secs), u64::min) as u16
        };
        let stored_hops = {
            let Some(nb) = self.neighbours.get_mut(&link) else {
                return;
            };
            nb.peer_knows.raise(id, hops_left);
            nb.peer_has.insert(id);
            Self::received_hops(self.eight_secret, nb.neighbour, clock.mono_ms, hops_left)
        };
        // The sender may have offered more hops since it was asked, or another neighbour may.
        // The offer snapshot taken at ask time counts too, in case it has since been dropped.
        let asked = self.neighbours.get(&link).zip(own_offer.as_ref());
        let asked_for = self.neighbours.get(&link).map(|nb| (nb, &want.offer));
        let stored_hops = self
            .neighbours
            .values()
            .filter_map(|nb| Some((nb, nb.offers.get(&id)?)))
            .chain(asked)
            .chain(asked_for)
            .filter(|(_, offer)| offer.author_tag == message.author_tag())
            .map(|(nb, offer)| {
                Self::received_hops(
                    self.eight_secret,
                    nb.neighbour,
                    clock.mono_ms,
                    offer.hops_left,
                )
            })
            .fold(stored_hops, u8::max);
        self.clear_offers_for_id(id);

        if let Some(held) = self.held.get_mut(&id) {
            if stored_hops > held.hops {
                held.hops = stored_hops;
                self.queue_have_for_others(id, Some(link), clock.mono_ms);
            }
            self.schedule_wants(clock, outs);
            return;
        }
        if self.seen.contains(&id) {
            self.schedule_wants(clock, outs);
            return;
        }
        if let Some(wall) = clock.wall_secs {
            if sent > wall.saturating_add(FUTURE_TOLERANCE_SECS) {
                self.record_clock_skew(
                    clock.mono_ms,
                    id,
                    message.author(),
                    ClockSkewDirection::Behind,
                    outs,
                );
                self.refused_for_clock.insert(id, message.sent_secs());
                self.schedule_wants(clock, outs);
                return;
            }
            if wall >= sent.saturating_add(MESSAGE_LIFETIME_SECS) {
                // Near its end, clocks a little apart are enough; only a gap of more than the
                // tolerance between the signed time and the travelled age points at a clock.
                if wall.saturating_sub(sent)
                    > u64::from(age_secs).saturating_add(FUTURE_TOLERANCE_SECS)
                {
                    self.record_clock_skew(
                        clock.mono_ms,
                        id,
                        message.author(),
                        ClockSkewDirection::Ahead,
                        outs,
                    );
                }
                self.refused_for_clock.insert(id, message.sent_secs());
                self.schedule_wants(clock, outs);
                return;
            }
        }
        let author = message.author();
        let author_tag = message.author_tag();
        if !self.author_signed_allowed(&author, message.sent_secs()) {
            self.seen.insert(id);
            self.schedule_wants(clock, outs);
            return;
        }
        if !self
            .author_arrive_buckets
            .entry(author)
            .or_insert_with(|| TokenBucket::new_full(clock.mono_ms, AUTHOR_ARRIVE_BURST))
            .take(clock.mono_ms, AUTHOR_ARRIVE_PER_MIN, AUTHOR_ARRIVE_BURST)
        {
            self.seen.insert(id);
            self.schedule_wants(clock, outs);
            return;
        }
        let born = birth_ms(clock.mono_ms, u64::from(age_secs) * 1000);
        if !self.enforce_author_held_cap(&author, (born, message.sent_secs()), outs) {
            self.seen.insert(id);
            self.schedule_wants(clock, outs);
            return;
        }

        let shown_wall_secs = clock
            .wall_secs
            .map(|wall| wall.saturating_sub(u64::from(age_secs)));
        self.record_author_signed_time(author, message.sent_secs(), clock.mono_ms);
        self.record_author_taken(author_tag, clock.mono_ms);
        self.seen.insert(id);
        self.held.insert(
            id,
            HeldMessage {
                message: message.clone(),
                hops: stored_hops,
                age_base_ms: u64::from(age_secs).saturating_mul(1000),
                arrived_mono_ms: clock.mono_ms,
                origin: own_key,
                own: false,
                passed_on: false,
                shown_wall_secs,
            },
        );
        outs.push(Output::Delivered {
            message,
            shown_wall_secs,
            own: false,
        });
        self.enforce_global_cap(outs);
        if stored_hops >= 1 {
            self.queue_have_for_others(id, Some(link), clock.mono_ms);
        }
        self.schedule_wants(clock, outs);
    }

    fn handle_local_message(
        &mut self,
        clock: Clock,
        message: NearbyMessage,
        outs: &mut Vec<Output>,
    ) {
        let id = message.id();
        let mut refuse = |reason| outs.push(Output::Refused { id, reason });
        if self.held.contains_key(&id) || self.seen.contains(&id) {
            refuse(Refusal::Repeat);
            return;
        }
        let sent = u64::from(message.sent_secs());
        if clock
            .wall_secs
            .is_some_and(|wall| wall >= sent.saturating_add(MESSAGE_LIFETIME_SECS))
        {
            refuse(Refusal::TooOld);
            return;
        }
        let author = message.author();
        if !self.author_signed_allowed(&author, message.sent_secs()) {
            refuse(Refusal::TooFast);
            return;
        }
        let born = birth_ms(clock.mono_ms, 0);
        if !self.enforce_author_held_cap(&author, (born, message.sent_secs()), outs) {
            outs.push(Output::Refused {
                id,
                reason: Refusal::TooManyHeld,
            });
            return;
        }
        let shown_wall_secs = clock.wall_secs.or(Some(sent));
        self.record_author_signed_time(author, message.sent_secs(), clock.mono_ms);
        self.record_author_taken(message.author_tag(), clock.mono_ms);
        self.seen.insert(id);
        self.held.insert(
            id,
            HeldMessage {
                message: message.clone(),
                hops: MAX_HOPS,
                age_base_ms: 0,
                arrived_mono_ms: clock.mono_ms,
                origin: None,
                own: true,
                passed_on: false,
                shown_wall_secs,
            },
        );
        outs.push(Output::Delivered {
            message,
            shown_wall_secs,
            own: true,
        });
        self.enforce_global_cap(outs);
        self.queue_have_for_others(id, None, clock.mono_ms);
    }

    fn queue_have_for_others(&mut self, id: MessageId, exclude: Option<LinkId>, now_ms: u64) {
        let stored_hops = self.held.get(&id).map_or(0, |h| h.hops);
        if stored_hops == 0 {
            return;
        }
        for (&link, nb) in &mut self.neighbours {
            if Some(link) == exclude {
                continue;
            }
            if nb.peer_knows.hops(&id) >= stored_hops {
                continue;
            }
            nb.queue_have(id, now_ms);
        }
    }

    fn flush_pending_haves(&mut self, clock: Clock, outs: &mut Vec<Output>) {
        let due_links: Vec<LinkId> = self
            .neighbours
            .iter()
            .filter(|(_, nb)| nb.have_flush_at_ms.is_some_and(|at| clock.mono_ms >= at))
            .map(|(&l, _)| l)
            .collect();
        for link in due_links {
            self.flush_have(clock, link, outs);
        }
    }

    /// Send one `have` frame of what is waiting, newest first, unless one is already on the way.
    /// The rest follows when that one is written.
    fn flush_have(&mut self, clock: Clock, link: LinkId, outs: &mut Vec<Output>) {
        let Some(nb) = self.neighbours.get_mut(&link) else {
            return;
        };
        nb.have_flush_at_ms = None;
        if nb.on_way(OnWay::Have, clock.mono_ms) > 0 {
            return;
        }
        let pending = std::mem::take(&mut nb.pending_have);
        nb.pending_have_set.clear();
        if nb.is_muted(clock.mono_ms) {
            return;
        }
        let mut entries: Vec<(u16, Reverse<u32>, HaveEntry)> = pending
            .into_iter()
            .filter_map(|id| {
                let h = self.held.get(&id)?;
                if !h.offerable(clock) || nb.peer_knows.hops(&id) >= h.hops {
                    return None;
                }
                let age_secs = h.age_secs(clock.mono_ms);
                Some((
                    age_secs,
                    Reverse(h.message.sent_secs()),
                    HaveEntry {
                        id,
                        author_tag: h.message.author_tag(),
                        hops_left: h.hops,
                        age_secs,
                    },
                ))
            })
            .collect();
        entries.sort_by_key(|(age, rev_sent, e)| (*age, *rev_sent, e.id));
        for (_, _, e) in entries.split_off(entries.len().min(MAX_HAVE_ITEMS)) {
            nb.pending_have_set.insert(e.id);
            nb.pending_have.push(e.id);
        }
        if entries.is_empty() {
            return;
        }
        let entries: Vec<HaveEntry> = entries.into_iter().map(|(_, _, e)| e).collect();
        for e in &entries {
            nb.peer_knows.raise(e.id, e.hops_left);
        }
        let sender = nb.own_code;
        let frame = SpreadFrame::Have {
            sender,
            class: CLASS_CHANNEL,
            entries,
        };
        nb.send(link, frame, clock.mono_ms, &mut self.sends, outs);
    }

    /// An overdue answer frees its place and the next neighbour is asked. The offer stays:
    /// a slow link may still deliver, and it may be the only one that has the message.
    fn expire_wants(&mut self, clock: Clock) {
        let mut given_up = Vec::new();
        for nb in self.neighbours.values_mut() {
            let expired: Vec<(MessageId, InFlightWant)> = nb
                .in_flight
                .iter()
                .filter(|(_, w)| clock.mono_ms >= w.expires_ms)
                .map(|(&id, &w)| (id, w))
                .collect();
            for (id, mut want) in expired {
                nb.in_flight.remove(&id);
                // The promise lapses with the timeout; a late answer holds no place.
                want.reserved = false;
                if nb.late.len() >= MAX_LATE_WANTS
                    && !nb.late.contains_key(&id)
                    && let Some(oldest) = nb
                        .late
                        .iter()
                        .min_by_key(|(_, w)| w.expires_ms)
                        .map(|(&id, _)| id)
                {
                    nb.late.remove(&oldest);
                }
                nb.late.insert(id, want);
                let key = self.keys.get_mut(&nb.neighbour);
                if key.is_some_and(|key| key.record_unanswered(id, clock.mono_ms)) {
                    given_up.push((nb.neighbour, id));
                }
            }
        }
        for (key, id) in given_up {
            self.drop_offers_of_key(key, id);
        }
    }

    fn drop_offers_of_key(&mut self, key: NeighbourKey, id: MessageId) {
        for nb in self
            .neighbours
            .values_mut()
            .filter(|nb| nb.neighbour == key)
        {
            nb.offers.remove(&id);
        }
    }

    /// Count something an honest device never sends.
    fn punish(&mut self, clock: Clock, link: LinkId) {
        let Some(key) = self.neighbours.get(&link).map(|nb| nb.neighbour) else {
            return;
        };
        let Some(state) = self.keys.get_mut(&key) else {
            return;
        };
        if !state.record_bad_item(clock.mono_ms) {
            return;
        }
        // The mute holds for every link of this neighbour, and their offers go with it.
        for nb in self
            .neighbours
            .values_mut()
            .filter(|nb| nb.neighbour == key)
        {
            nb.mute(state.muted_until_ms);
        }
    }

    fn clear_offers_for_id(&mut self, id: MessageId) {
        for nb in self.neighbours.values_mut() {
            nb.offers.remove(&id);
            nb.in_flight.remove(&id);
            nb.late.remove(&id);
        }
    }

    fn taken_in_last_10m(&self, tag: &AuthorTag, now_ms: u64) -> usize {
        self.author_tag_recent.get(tag).map_or(0, |q| {
            q.iter()
                .filter(|&&at| now_ms.saturating_sub(at) < TAKEN_WINDOW_MS)
                .count()
        })
    }

    fn is_known_author(&self, tag: &AuthorTag, now_ms: u64) -> bool {
        self.author_tag_first_seen
            .get(tag)
            .is_some_and(|seen| now_ms.saturating_sub(seen.first_ms) >= KNOWN_AUTHOR_AGE_MS)
    }

    fn schedule_wants(&mut self, clock: Clock, outs: &mut Vec<Output>) {
        #[cfg(test)]
        {
            self.schedule_runs += 1;
        }
        let mut in_flight_live = 0_u64;
        let mut in_flight_history = 0_u64;
        let mut in_flight_all: HashSet<MessageId> = HashSet::new();
        let mut in_flight_by_tag: HashMap<AuthorTag, usize> = HashMap::new();
        for nb in self.neighbours.values() {
            for (&id, w) in &nb.in_flight {
                in_flight_all.insert(id);
                *in_flight_by_tag.entry(w.offer.author_tag).or_insert(0) += 1;
                // Only a reserved ask holds a promised token (see `handle_item`).
                if w.reserved && w.is_live {
                    in_flight_live += 1;
                } else if w.reserved {
                    in_flight_history += 1;
                }
            }
        }
        let mut live_avail = self
            .live_in_bucket
            .available_tokens(clock.mono_ms, DEVICE_LIVE_PER_MIN, DEVICE_LIVE_BURST)
            .saturating_sub(in_flight_live);
        let mut hist_avail = self
            .history_in_bucket
            .available_tokens(clock.mono_ms, DEVICE_HISTORY_PER_MIN, DEVICE_HISTORY_BURST)
            .saturating_sub(in_flight_history);

        let mut want_batches: BTreeMap<LinkId, Vec<MessageId>> = BTreeMap::new();
        let mut any_waiting_live = false;
        let mut any_waiting_history = false;

        loop {
            let mut picked_any = false;
            // Each neighbour in turn; its links are tried until one has something to ask.
            for _ in 0..self.turn_order.len() {
                let Some((neighbour, mut links)) = self.turn_order.pop_front() else {
                    break;
                };
                for _ in 0..links.len() {
                    links.rotate_left(1);
                    let Some(&link) = links.back() else {
                        break;
                    };
                    let Some(nb) = self.neighbours.get(&link) else {
                        continue;
                    };
                    if nb.is_muted(clock.mono_ms)
                        || nb.holds_back(clock.mono_ms)
                        || nb.in_flight.len() >= nb.medium.max_outstanding()
                    {
                        continue;
                    }
                    let unanswered = self.keys.get(&nb.neighbour).map(|k| &k.unanswered);
                    let paused = |id: MessageId| {
                        unanswered
                            .and_then(|u| u.get(&id))
                            .is_some_and(|u| u.not_before_ms > clock.mono_ms)
                    };
                    let mut known_candidates = Vec::new();
                    let mut new_candidates = Vec::new();
                    for (&id, offer) in &nb.offers {
                        if paused(id)
                            || self.held.contains_key(&id)
                            || self.seen.contains(&id)
                            || in_flight_all.contains(&id)
                        {
                            continue;
                        }
                        let is_live = offer.is_live(clock.mono_ms);
                        if is_live && live_avail == 0 {
                            any_waiting_live = true;
                            continue;
                        }
                        if !is_live && hist_avail == 0 {
                            any_waiting_history = true;
                            continue;
                        }
                        let taken = self.taken_in_last_10m(&offer.author_tag, clock.mono_ms)
                            + in_flight_by_tag
                                .get(&offer.author_tag)
                                .copied()
                                .unwrap_or(0);
                        let key = (
                            taken,
                            offer.effective_age_secs(clock.mono_ms),
                            Reverse(offer.hops_left),
                            id,
                        );
                        if self.is_known_author(&offer.author_tag, clock.mono_ms) {
                            known_candidates.push((key, id, offer.author_tag, is_live));
                        } else {
                            new_candidates.push((key, id, offer.author_tag, is_live));
                        }
                    }
                    known_candidates.sort_by_key(|c| c.0);
                    new_candidates.sort_by_key(|c| c.0);
                    let chosen = match (!known_candidates.is_empty(), !new_candidates.is_empty()) {
                        (true, true) => {
                            let pick_known = nb.prefer_known_next;
                            let nb_mut = self.neighbours.get_mut(&link).unwrap();
                            nb_mut.prefer_known_next = !pick_known;
                            if pick_known {
                                Some(known_candidates[0])
                            } else {
                                Some(new_candidates[0])
                            }
                        }
                        (true, false) => Some(known_candidates[0]),
                        (false, true) => Some(new_candidates[0]),
                        (false, false) => None,
                    };
                    if let Some((_, id, tag, is_live)) = chosen {
                        if is_live {
                            live_avail -= 1;
                        } else {
                            hist_avail -= 1;
                        }
                        in_flight_all.insert(id);
                        *in_flight_by_tag.entry(tag).or_insert(0) += 1;
                        let nb_mut = self.neighbours.get_mut(&link).unwrap();
                        // Under private traffic this was the one allowed through.
                        if clock.mono_ms < nb_mut.want_paused_until_ms {
                            nb_mut.held_back_since_ms = clock.mono_ms;
                        }
                        let offer = nb_mut.offers[&id];
                        nb_mut.in_flight.insert(
                            id,
                            InFlightWant {
                                offer,
                                is_live,
                                reserved: true,
                                expires_ms: clock.mono_ms.saturating_add(WANT_TIMEOUT_MS),
                            },
                        );
                        want_batches.entry(link).or_default().push(id);
                        picked_any = true;
                        break;
                    }
                }
                self.turn_order.push_back((neighbour, links));
                if picked_any {
                    break;
                }
            }
            if !picked_any {
                break;
            }
        }

        let reserved = |live: bool| {
            let wants = self
                .neighbours
                .values()
                .flat_map(|nb| nb.in_flight.values());
            wants.filter(|w| w.reserved && w.is_live == live).count() as u64
        };
        let live_needed = any_waiting_live.then(|| reserved(true) + 1);
        let history_needed = any_waiting_history.then(|| reserved(false) + 1);
        self.live_needed = live_needed;
        self.history_needed = history_needed;

        if any_waiting_live != self.busy {
            self.busy = any_waiting_live;
            outs.push(Output::BusyChanged(self.busy));
        }
        for (link, ids) in want_batches {
            let Some(nb) = self.neighbours.get_mut(&link) else {
                continue;
            };
            for chunk in ids.chunks(MAX_WANT_IDS) {
                let frame = SpreadFrame::Want {
                    sender: nb.own_code,
                    class: CLASS_CHANNEL,
                    ids: chunk.to_vec(),
                };
                nb.send(link, frame, clock.mono_ms, &mut self.sends, outs);
            }
        }
    }

    fn author_signed_allowed(&self, author: &PublicKey, sent_secs: u32) -> bool {
        match self.author_signed_times.get(author) {
            Some(signed) => fits_signed_window(&signed.times, sent_secs),
            None => true,
        }
    }

    fn record_author_signed_time(&mut self, author: PublicKey, sent_secs: u32, now_ms: u64) {
        if self.author_signed_times.len() >= MAX_TRACKED_AUTHORS
            && !self.author_signed_times.contains_key(&author)
            && let Some(oldest) = self
                .author_signed_times
                .iter()
                .min_by_key(|(key, signed)| (signed.touched_ms, key.to_bytes()))
                .map(|(&key, _)| key)
        {
            self.author_signed_times.remove(&oldest);
        }
        let signed = self.author_signed_times.entry(author).or_default();
        signed.touched_ms = now_ms;
        let times = &mut signed.times;
        times.push(sent_secs);
        times.sort_unstable();
        if times.len() > MAX_HELD_PER_AUTHOR * 4 {
            let drop_n = times.len() - MAX_HELD_PER_AUTHOR * 4;
            times.drain(0..drop_n);
        }
    }

    /// Note that a name wrote. When the table is full, the newcomers of the longest ago go
    /// first; a flood of names does not push out the people already known.
    fn record_name(&mut self, tag: AuthorTag, now_ms: u64) {
        let entry = self.author_tag_first_seen.entry(tag).or_insert(NameSeen {
            first_ms: now_ms,
            last_ms: now_ms,
        });
        entry.last_ms = now_ms;
        if self.author_tag_first_seen.len() <= MAX_TRACKED_AUTHORS {
            return;
        }
        self.author_tag_first_seen
            .retain(|_, seen| now_ms.saturating_sub(seen.last_ms) < AUTHOR_FIRST_SEEN_TTL_MS);
        if self.author_tag_first_seen.len() <= MAX_TRACKED_AUTHORS {
            return;
        }
        let known = |seen: &NameSeen| now_ms.saturating_sub(seen.first_ms) >= KNOWN_AUTHOR_AGE_MS;
        let names = self.author_tag_first_seen.iter();
        let new_names = names.clone().filter(|(_, seen)| !known(seen));
        let victim = if new_names.clone().count() > NEW_NAME_PLACES {
            new_names.min_by_key(|&(tag, seen)| (seen.last_ms, *tag))
        } else {
            // Among the known, the one known for the shortest time.
            names
                .filter(|(_, seen)| known(seen))
                .max_by_key(|&(tag, seen)| (seen.first_ms, *tag))
        };
        if let Some(victim) = victim.map(|(&tag, _)| tag) {
            self.author_tag_first_seen.remove(&victim);
        }
    }

    fn record_author_taken(&mut self, tag: AuthorTag, now_ms: u64) {
        self.record_name(tag, now_ms);
        let q = self.author_tag_recent.entry(tag).or_default();
        while q
            .front()
            .is_some_and(|&at| now_ms.saturating_sub(at) >= TAKEN_WINDOW_MS)
        {
            q.pop_front();
        }
        q.push_back(now_ms);
    }

    /// Make room for one more message of this name, unless it is older than all 30 held.
    fn enforce_author_held_cap(
        &mut self,
        author: &PublicKey,
        incoming: (i64, u32),
        outs: &mut Vec<Output>,
    ) -> bool {
        let of_author = || {
            self.held
                .values()
                .filter(|h| &h.message.author() == author)
                .map(HeldMessage::age_order_key)
        };
        if of_author().count() < MAX_HELD_PER_AUTHOR {
            return true;
        }
        let Some((born, sent, oldest_id)) = of_author().min() else {
            return true;
        };
        if incoming <= (born, sent) {
            return false;
        }
        self.held.remove(&oldest_id);
        outs.push(Output::Removed {
            id: oldest_id,
            reason: RemoveReason::AuthorCap,
        });
        true
    }

    /// Delete down to 200 (section A6). Own messages stay. The rest is counted per neighbour it
    /// came from (by key, so a reconnect keeps one group). Messages of no neighbour (own
    /// excluded, restored after a restart) form one group together. The 40 floor protects
    /// linked neighbours only. The group to delete from is chosen by that plain rule first
    /// (the most held, above the floor; the gone-key group has no floor). Decision D-116
    /// then chooses the message inside the chosen group: the oldest whose name is not yet
    /// known (first seen at least [`KNOWN_AUTHOR_AGE_MS`] ago counts as known, the same
    /// rule as the turns), and only if the group has none, its oldest overall. Sparing
    /// known names must never move the deletion onto another neighbour: a flooder whose
    /// fake names have aged into "known" still loses its own share first. Fresh names
    /// gain nothing by the rule: a name is not known the moment it first appears, and the
    /// remembered names are bounded by [`MAX_TRACKED_AUTHORS`].
    fn enforce_global_cap(&mut self, outs: &mut Vec<Output>) {
        while self.held.len() > MAX_HELD_MESSAGES {
            // A key with a live link is its own group (a reconnect rejoins it). Keys with
            // no link up count together, unprotected by the floor, as before.
            let live: HashSet<NeighbourKey> =
                self.neighbours.values().map(|nb| nb.neighbour).collect();
            let mut groups: BTreeMap<Option<NeighbourKey>, Vec<AgeKey>> = BTreeMap::new();
            for h in self.held.values().filter(|h| !h.own) {
                let group = h.origin.filter(|key| live.contains(key));
                groups.entry(group).or_default().push(h.age_order_key());
            }
            let rank = |(origin, msgs): &(&Option<NeighbourKey>, &Vec<AgeKey>)| {
                (
                    msgs.len(),
                    origin.is_none(),
                    Reverse(msgs.iter().copied().min()),
                )
            };
            let now = self.now_ms;
            let from_known_name = |id: &MessageId| {
                self.held
                    .get(id)
                    .is_some_and(|h| self.is_known_author(&h.message.author_tag(), now))
            };
            let eligible = |origin: &Option<NeighbourKey>, msgs: &Vec<AgeKey>| {
                origin.is_none() || msgs.len() > NEIGHBOUR_KEEP_FLOOR
            };
            // The victim inside the chosen group: its oldest not-yet-known name's message
            // if it has one, else its oldest overall (D-116 spares known names only here).
            let victim_in = |msgs: &Vec<AgeKey>| {
                msgs.iter()
                    .filter(|key| !from_known_name(&key.2))
                    .min()
                    .map(|oldest| oldest.2)
                    .unwrap_or_else(|| msgs.iter().min().expect("a group is never empty").2)
            };
            // The plain rule chooses the group: most held, above the floor (the gone-key
            // group, `None`, counts with no floor). Only when every live neighbour is at
            // or below the floor does the largest group overall lose one.
            let victim = groups
                .iter()
                .filter(|(origin, msgs)| eligible(origin, msgs))
                .max_by_key(rank)
                .or_else(|| groups.iter().max_by_key(rank))
                .map(|(_, msgs)| victim_in(msgs))
                // Only own messages are left.
                .or_else(|| {
                    self.held
                        .values()
                        .min_by_key(|h| h.age_order_key())
                        .map(|h| h.message.id())
                });
            let Some(id) = victim else {
                break;
            };
            self.held.remove(&id);
            outs.push(Output::Removed {
                id,
                reason: RemoveReason::Capacity,
            });
        }
    }

    fn record_clock_skew(
        &mut self,
        now_ms: u64,
        id: MessageId,
        author: PublicKey,
        dir: ClockSkewDirection,
        outs: &mut Vec<Output>,
    ) {
        self.prune_clock_skew(now_ms);
        if self
            .clock_skew_events
            .iter()
            .any(|(_, existing_id, _, existing_dir)| *existing_id == id && *existing_dir == dir)
        {
            return;
        }
        if self.clock_skew_events.len() >= MAX_CLOCK_SKEW_EVENTS {
            self.clock_skew_events.pop_front();
        }
        self.clock_skew_events.push_back((now_ms, id, author, dir));
        self.update_clock_warning(outs);
    }

    fn prune_clock_skew(&mut self, now_ms: u64) {
        while self
            .clock_skew_events
            .front()
            .is_some_and(|(at, _, _, _)| now_ms.saturating_sub(*at) >= WRONG_CLOCK_WINDOW_MS)
        {
            self.clock_skew_events.pop_front();
        }
    }

    fn update_clock_warning(&mut self, outs: &mut Vec<Output>) {
        let mut behind_msgs = 0_usize;
        let mut behind_authors = HashSet::new();
        let mut ahead_msgs = 0_usize;
        let mut ahead_authors = HashSet::new();
        for (_, _, author, dir) in &self.clock_skew_events {
            match dir {
                ClockSkewDirection::Behind => {
                    behind_msgs += 1;
                    behind_authors.insert(*author);
                }
                ClockSkewDirection::Ahead => {
                    ahead_msgs += 1;
                    ahead_authors.insert(*author);
                }
            }
        }
        let behind_hit =
            behind_msgs >= WRONG_CLOCK_MIN_MSGS && behind_authors.len() >= WRONG_CLOCK_MIN_AUTHORS;
        let ahead_hit =
            ahead_msgs >= WRONG_CLOCK_MIN_MSGS && ahead_authors.len() >= WRONG_CLOCK_MIN_AUTHORS;
        let new_warning = match (behind_hit, ahead_hit) {
            (true, false) => Some(ClockSkewDirection::Behind),
            (false, true) => Some(ClockSkewDirection::Ahead),
            (true, true) if behind_msgs > ahead_msgs => Some(ClockSkewDirection::Behind),
            (true, true) if ahead_msgs > behind_msgs => Some(ClockSkewDirection::Ahead),
            _ => None,
        };
        if new_warning != self.clock_warning {
            self.clock_warning = new_warning;
            outs.push(Output::ClockWarning(new_warning));
        }
    }

    fn sweep_if_due(&mut self, clock: Clock, outs: &mut Vec<Output>) {
        if clock.mono_ms < self.next_sweep_ms {
            return;
        }
        self.next_sweep_ms = clock.mono_ms.saturating_add(SWEEP_INTERVAL_MS);

        let expired_ids: Vec<MessageId> = self
            .held
            .iter()
            .filter(|(_, h)| h.is_expired(clock))
            .map(|(&id, _)| id)
            .collect();
        for id in expired_ids {
            self.held.remove(&id);
            outs.push(Output::Removed {
                id,
                reason: RemoveReason::Expired,
            });
        }

        for nb in self.neighbours.values_mut() {
            nb.late
                .retain(|_, w| clock.mono_ms.saturating_sub(w.expires_ms) < LATE_ACCEPT_MS);
            if nb
                .muted_until_ms
                .is_some_and(|until| clock.mono_ms >= until)
            {
                nb.muted_until_ms = None;
            }
            let expired_offers: Vec<MessageId> = nb
                .offers
                .iter()
                .filter(|(_, o)| o.effective_age_secs(clock.mono_ms) >= MESSAGE_LIFETIME_SECS)
                .map(|(&id, _)| id)
                .collect();
            for id in expired_offers {
                nb.offers.remove(&id);
            }
        }
        for state in self.keys.values_mut() {
            state.forget_old_bad_items(clock.mono_ms);
        }
        self.author_tag_recent.retain(|_, q| {
            while q
                .front()
                .is_some_and(|&at| clock.mono_ms.saturating_sub(at) >= TAKEN_WINDOW_MS)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
        self.author_arrive_buckets.retain(|_, bucket| {
            bucket.available_tokens(clock.mono_ms, AUTHOR_ARRIVE_PER_MIN, AUTHOR_ARRIVE_BURST)
                < AUTHOR_ARRIVE_BURST
        });
        let cutoff = clock
            .wall_secs
            .map_or(0, |wall| wall.saturating_sub(MESSAGE_LIFETIME_SECS));
        self.author_signed_times.retain(|_, signed| {
            signed.times.retain(|&t| u64::from(t) >= cutoff);
            !signed.times.is_empty()
                && clock.mono_ms.saturating_sub(signed.touched_ms) < MESSAGE_LIFETIME_SECS * 1000
        });
        self.prune_clock_skew(clock.mono_ms);
        self.update_clock_warning(outs);
    }
}

#[cfg(test)]
#[path = "spread_tests.rs"]
mod tests;
