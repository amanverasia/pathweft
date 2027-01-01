//! Deterministic route-discovery state machine (see `docs/discovery-spec.md`).
//!
//! No sockets, threads or clocks: the node feeds [`Input`]s with an explicit
//! millisecond timestamp and performs the [`Output`]s it gets back.
use crate::link::LinkBinding;
use crate::nearby::capability_echo;
use crate::{Envelope, Error, Identity, NodeId, PublicKey, crypto};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

pub const MAX_FRAME_BYTES: usize = 32 * 1024;
pub const MAX_CONTROL_FRAME_BYTES: usize = 2048;
pub const HELLO_INTERVAL_MS: u64 = 30_000;
pub const BINDING_TTL_MS: u64 = 90_000;
pub const MAX_HEARD: usize = 16;
pub const MAX_BINDINGS: usize = 64;
pub const MAX_HOPS_LEFT: u8 = 8;
pub const REQUEST_CACHE_CAPACITY: usize = 1024;
pub const REQUEST_CACHE_TTL_MS: u64 = 60_000;
pub const MAX_FORWARDED_COPIES: usize = 3;
pub const TARGET_WAIT_MS: u64 = 300;
/// How long an answered request may still take one strictly cheaper answer.
pub const ANSWERED_TTL_MS: u64 = 30_000;
pub const MAX_TARGET_ANSWERS: usize = 256;
pub const MAX_LABELS: usize = 256;
pub const MAX_LABELS_PER_REQ: u8 = 3;
pub const MAX_LABELS_PER_NEIGHBOUR: usize = 32;
pub const LABEL_IDLE_MS: u64 = 600_000;
pub const REQUEST_RATE_PER_SEC: u64 = 10;
pub const REQUEST_BURST: u64 = 20;
/// `hop` frames accepted per label and direction (E-5): a steady rate per second and a burst.
/// A frame over the limit is dropped before it is forwarded or opened. The highest honest rate seen
/// in the tests and in loopback backlog runs was about 40 a second on one label, in bursts of 3.
pub const HOP_RATE_PER_SEC: u64 = 100;
pub const HOP_BURST: u64 = 200;
/// `route_error` answers per neighbour to `hop` frames on labels this node does not know.
pub const UNKNOWN_LABEL_ERRORS_PER_SEC: u64 = 10;
pub const UNKNOWN_LABEL_ERROR_BURST: u64 = 20;
pub const DISCOVERY_TIMEOUT_MS: u64 = 3_000;
pub const BACKOFF_MS: [u64; 6] = [1_000, 2_000, 4_000, 8_000, 16_000, 30_000];
/// A new neighbour ends the pauses between searches, but only this many times in this period.
pub const SEARCH_AGAIN_TIMES: usize = 3;
pub const SEARCH_AGAIN_MS: u64 = 15_000;
/// Entries of a greeting that are always kept for saying "I am at the other end of that link,
/// too" (E-40). A greeting with room to spare says it for more links (E-100).
pub const MAX_SAME_END: usize = 4;
/// Two links to one neighbour that opened within this time opened together. The two sides may not
/// agree which one was first.
pub const TOGETHER_MS: u64 = 5_000;
/// From the decision to close a second link to one neighbour until it happens. By then both sides
/// have left it, and what was on its way has arrived.
pub const CLOSE_TWIN_MS: u64 = 1_000;
/// A link stays alone by closing at most this many others in [`CLOSED_TWINS_MS`]. A phone closes
/// one each time its neighbour's Bluetooth address changes, which is every 7 to 15 minutes. An
/// adapter that keeps dialling may then keep its second link: that costs less than new ones.
pub const MAX_CLOSED_TWINS: usize = 4;
pub const CLOSED_TWINS_MS: u64 = 300_000;
pub const UNPOWERED_RELAY_COST: u32 = 2;
// A Bluetooth link can stop carrying one direction without closing (F1). All these times are in
// the engine's time, which on a phone and a computer stands still while the processor sleeps.
/// A neighbour that greets on a link and has been quiet on it this long is asked to answer.
pub const QUIET_ASK_MS: u64 = 65_000;
/// The link is closed if nothing at all has arrived on it for this long.
pub const QUIET_CLOSE_MS: u64 = 110_000;
/// Greetings that do not echo our code: ask after this long.
pub const UNECHOED_ASK_MS: u64 = 15_000;
/// ... and close the link with the first such greeting after this long.
pub const UNECHOED_CLOSE_MS: u64 = 180_000;
/// Time between two questions on one link.
pub const ASK_AGAIN_MS: u64 = 15_000;
/// The node runs the engine several times a second. A longer gap means that it was stopped, with
/// what had arrived still unread. That time does not count as silence.
pub const STALL_MS: u64 = 5_000;
/// What a question's `hop` carries. Nothing sealed is this short.
pub const QUESTION: [u8; 1] = [0];
/// The cost of a request starts below this, at random.
const START_COSTS: u8 = 3;
/// The saved outgoing counter runs this far ahead of the one in use, so that searches save it only
/// once per this many (E-61). After a restart the next search starts above the saved value.
pub const COUNTER_STEP: u64 = 64;
/// Sealed route-request payload bound. Plaintext inside the anonymous box is the requester's
/// public identity (64 bytes), a counter (8) and an authenticated box of the auth text
/// (24 nonce + 16 MAC + 46 text = 86): 158 bytes, plus 48 bytes of sealed-box overhead = 206.
const MAX_SEALED_BYTES: usize = 512;
/// Length of a public identity inside a sealed route request (X25519 then Ed25519).
const REQUESTER_BYTES: usize = 64;
/// Purpose string that starts the plaintext of every sealed hop.
pub const HOP_PURPOSE: &[u8] = b"pathweft/hop/v1";
/// Largest accepted sealed hop. This covers ordinary envelopes and mailbox
/// datagrams while leaving room for base64 and metadata in a 32 KiB frame.
pub const MAX_SEALED_HOP_BYTES: usize = 24_000;
const DATAGRAM_PURPOSE: &[u8] = b"pathweft/discovery/datagram/v1";
const MAX_PROOF_BYTES: usize = 256;
const SWEEP_INTERVAL_MS: u64 = 1_000;

/// Local handle for one listed discovery link, chosen by the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Lan,
    DirectWifi,
    Ble,
    Other,
}
impl LinkKind {
    pub fn cost(self) -> u32 {
        match self {
            Self::Lan => 1,
            Self::DirectWifi => 2,
            Self::Ble | Self::Other => 4,
        }
    }
}

/// 16 random bytes (link codes, request ids, labels, tags), hex on the wire.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Code(pub [u8; 16]);
impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Code({})", hex::encode(self.0))
    }
}
impl Serialize for Code {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(self.0))
    }
}
impl<'de> Deserialize<'de> for Code {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let bytes = hex::decode(&text).map_err(de::Error::custom)?;
        let bytes: [u8; 16] = bytes
            .try_into()
            .map_err(|_| de::Error::custom("expected 16 bytes"))?;
        Ok(Self(bytes))
    }
}

/// Standard base64 with padding, strict on decode. Written here because the
/// sealed hop must be compact enough for the 32 KiB frame bound (hex doubles it).
mod b64vec {
    use super::*;
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(v: &[u8]) -> String {
        let mut out = String::with_capacity(v.len().div_ceil(3) * 4);
        for chunk in v.chunks(3) {
            let n = (u32::from(chunk[0]) << 16)
                | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                | u32::from(*chunk.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub fn decode(text: &str) -> Result<Vec<u8>, &'static str> {
        let bytes = text.as_bytes();
        if !bytes.len().is_multiple_of(4) {
            return Err("invalid base64 length");
        }
        let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
        for (index, quad) in bytes.chunks(4).enumerate() {
            let last = (index + 1) * 4 == bytes.len();
            let pad = quad.iter().rev().take_while(|b| **b == b'=').count();
            if pad > 2 || (pad > 0 && !last) {
                return Err("invalid base64 padding");
            }
            let mut n = 0_u32;
            for (i, b) in quad.iter().enumerate() {
                let value = if i >= 4 - pad {
                    0
                } else {
                    ALPHABET
                        .iter()
                        .position(|a| a == b)
                        .ok_or("invalid base64 character")? as u32
                };
                n = (n << 6) | value;
            }
            // Unused low bits must be zero, so each value has one encoding.
            if (pad == 1 && n & 0xff != 0) || (pad == 2 && n & 0xffff != 0) {
                return Err("non-canonical base64");
            }
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
        }
        Ok(out)
    }

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        decode(&String::deserialize(d)?).map_err(de::Error::custom)
    }
}

mod hexvec {
    use super::*;
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        hex::decode(String::deserialize(d)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    TowardTarget,
    TowardRequester,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case", deny_unknown_fields)]
pub enum Frame {
    Hello {
        link: Code,
        heard: Vec<Code>,
        powered: bool,
    },
    RouteRequest {
        req: Code,
        link: Code,
        tag: Code,
        #[serde(with = "hexvec")]
        sealed: Vec<u8>,
        hops_left: u8,
        cost: u32,
        powered_path: bool,
    },
    RouteReply {
        req: Code,
        link: Code,
        label: Code,
        cost: u32,
        #[serde(with = "hexvec")]
        proof: Vec<u8>,
    },
    RouteError {
        link: Code,
        label: Code,
    },
    Hop {
        link: Code,
        label: Code,
        dir: Direction,
        /// Present for a datagram, and decremented at every forwarding handoff.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hops_left: Option<u8>,
        /// `crypto_box_seal` to the destination endpoint: `HOP_PURPOSE` then the
        /// envelope's JSON bytes. Relays never open it. Base64 on the wire.
        #[serde(with = "b64vec")]
        sealed: Vec<u8>,
    },
}

impl Frame {
    /// Whether this is the `hop` of a question to a quiet neighbour, which carries no message.
    pub fn is_question(&self) -> bool {
        matches!(self, Self::Hop { sealed, .. } if sealed[..] == QUESTION)
    }

    /// The sender's link code carried by every frame.
    pub fn sender_code(&self) -> Code {
        match self {
            Self::Hello { link, .. }
            | Self::RouteRequest { link, .. }
            | Self::RouteReply { link, .. }
            | Self::RouteError { link, .. }
            | Self::Hop { link, .. } => *link,
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Hello { heard, .. } if heard.len() > MAX_HEARD => {
                Err(Error::InvalidEnvelope("too many heard codes"))
            }
            Self::RouteRequest {
                sealed, hops_left, ..
            } if sealed.is_empty()
                || sealed.len() > MAX_SEALED_BYTES
                || *hops_left > MAX_HOPS_LEFT =>
            {
                Err(Error::InvalidEnvelope("invalid route request"))
            }
            Self::RouteReply { proof, .. } if proof.is_empty() || proof.len() > MAX_PROOF_BYTES => {
                Err(Error::InvalidEnvelope("invalid route reply"))
            }
            Self::Hop {
                sealed, hops_left, ..
            } if sealed.is_empty()
                || sealed.len() > MAX_SEALED_HOP_BYTES
                || hops_left.is_some_and(|left| left >= crate::DEFAULT_HOPS) =>
            {
                Err(Error::InvalidEnvelope("invalid sealed hop"))
            }
            _ => Ok(()),
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        let limit = if matches!(self, Self::Hop { .. }) {
            MAX_FRAME_BYTES
        } else {
            MAX_CONTROL_FRAME_BYTES
        };
        if bytes.len() > limit {
            return Err(Error::InvalidEnvelope("frame too large"));
        }
        Ok(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkFrame {
    Legacy(Envelope),
    Discovery(Frame),
}

/// Classify wire bytes: a top-level `"frame"` key means a discovery frame,
/// otherwise a legacy bare envelope exactly as today.
pub fn parse_network_frame(bytes: &[u8]) -> Result<NetworkFrame, Error> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(Error::InvalidEnvelope("frame too large"));
    }
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    if value.as_object().is_some_and(|o| o.contains_key("frame")) {
        let frame: Frame = serde_json::from_value(value)?;
        if !matches!(frame, Frame::Hop { .. }) && bytes.len() > MAX_CONTROL_FRAME_BYTES {
            return Err(Error::InvalidEnvelope("frame too large"));
        }
        frame.validate()?;
        Ok(NetworkFrame::Discovery(frame))
    } else {
        Ok(NetworkFrame::Legacy(serde_json::from_value(value)?))
    }
}

/// Injected randomness so tests are deterministic.
pub trait Random: Send {
    fn fill(&mut self, buf: &mut [u8]);
}
/// Production randomness from libsodium.
pub struct SodiumRandom;
impl Random for SodiumRandom {
    fn fill(&mut self, buf: &mut [u8]) {
        crypto::random_fill(buf);
    }
}

/// Persistent per-contact counters, keyed by the contact's node ID.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterState {
    /// Per contact, a counter value at least as high as any this node used when asking it.
    pub outgoing: BTreeMap<NodeId, u64>,
    /// Highest counter value accepted from each contact.
    pub highest_seen: BTreeMap<NodeId, u64>,
}

/// The handshake of a protected Bluetooth link. Both ends know it and no other link has it.
#[derive(Clone, Copy, Debug)]
pub struct Handshake {
    pub binding: LinkBinding,
    /// We opened the link. The neighbour says the opposite.
    pub dialled: bool,
}

#[derive(Clone, Debug)]
pub enum Input {
    LinkUp {
        link: LinkId,
        kind: LinkKind,
        /// Only for Bluetooth links, which are few: at most one to each neighbour stays open.
        handshake: Option<Handshake>,
    },
    LinkDown {
        link: LinkId,
    },
    /// `link` is the arrival link when the node knows it; `None` for a shared listener.
    Frame {
        link: Option<LinkId>,
        frame: Frame,
    },
    Tick,
    /// Start discovery for a pinned contact.
    Want {
        destination: NodeId,
    },
    /// Find out whether and how this contact can be reached. Like `Want`, but it also searches when
    /// there is a path already, because the contact may have left or the length is not known.
    Look {
        destination: NodeId,
    },
    /// Wrap an envelope in `hop` along a known path.
    SendEnvelope {
        destination: NodeId,
        envelope: Envelope,
    },
    /// Send application bytes over a discovered path with a handoff limit.
    SendDatagram {
        destination: NodeId,
        bytes: Vec<u8>,
        max_hops: u8,
    },
    /// A previously emitted `Send` could not be written.
    ForwardFailed {
        link: LinkId,
        frame: Frame,
    },
    /// The node suspects the path (e.g. receipt timeout): forget it so `Want` rediscovers.
    Invalidate {
        destination: NodeId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    Send {
        link: LinkId,
        frame: Frame,
    },
    RouteFound {
        destination: NodeId,
    },
    RouteFailed {
        destination: NodeId,
    },
    RouteInvalidated {
        destination: NodeId,
    },
    NoRoute {
        destination: NodeId,
    },
    /// These Bluetooth links lead to one neighbour. The first one stays.
    SameNeighbour {
        links: Vec<LinkId>,
    },
    /// Close this link now. Another one leads to the same neighbour.
    CloseLink {
        link: LinkId,
    },
    /// Close this link now. It no longer carries both directions.
    CloseSilent {
        link: LinkId,
    },
    Deliver {
        envelope: Envelope,
    },
    DeliverDatagram {
        source: NodeId,
        bytes: Vec<u8>,
        hops_used: u8,
    },
    /// Counters changed; persist [`Discovery::counters`] before performing later sends, and
    /// call [`Discovery::counters_saved`] once that worked. Until then every search asks again.
    CountersChanged,
}

struct LinkState {
    kind: LinkKind,
    code: Code,
    next_hello: u64,
    last_hello_reply: Option<u64>,
    handshake: Option<Handshake>,
    opened_at: u64,
    /// The neighbour's code on this link, from the last greeting that came in on it.
    theirs: Option<Code>,
    /// Our other links to the same neighbour.
    twins: BTreeSet<LinkId>,
    /// When to close this link, because one of its twins stays.
    close_at: Option<u64>,
    /// The neighbour's last greeting carried the Nearby capability value for this link.
    nearby_peer: bool,
    /// When this link last got a greet-back for first learning the neighbour's code;
    /// limited so the extra greeting cannot be forced often (A7 review).
    greet_back_at: Option<u64>,
    /// When it was decided to close a twin of this link.
    closed_twins: VecDeque<u64>,
    /// When something last arrived on this link.
    heard_at: u64,
    /// Since when the greetings on this link have not echoed our code.
    unechoed_since: Option<u64>,
    /// The label of our last question on this link, until it is answered, and when we asked.
    question: Option<Code>,
    asked_at: Option<u64>,
}
impl LinkState {
    /// No question of ours is waiting for its answer, or it has waited long enough.
    fn may_ask(&self, now: u64) -> bool {
        self.question.is_none()
            || self
                .asked_at
                .is_none_or(|at| now.saturating_sub(at) >= ASK_AGAIN_MS)
    }
    /// Whether the rules for silent links apply: a protected Bluetooth link that stays open.
    fn watched(&self) -> bool {
        self.kind == LinkKind::Ble && self.handshake.is_some() && self.close_at.is_none()
    }
    /// Take `gap`, in which the engine was not run, out of every silence.
    fn stalled(&mut self, now: u64, gap: u64) {
        let later = |at: u64| at.saturating_add(gap).min(now);
        self.heard_at = self.heard_at.saturating_add(gap).min(now);
        self.unechoed_since = self.unechoed_since.map(later);
        self.asked_at = self.asked_at.map(later);
    }
}
struct Binding {
    link: LinkId,
    expires: u64,
    #[allow(dead_code)]
    powered: bool,
}
/// A token bucket counted in thousandths of a token.
struct Bucket {
    milli: u64,
    at: u64,
}
impl Bucket {
    fn full(now: u64, burst: u64) -> Self {
        Self {
            milli: burst * 1000,
            at: now,
        }
    }
    /// Refill for the time since the last call, then take one token if there is one.
    fn take(&mut self, now: u64, rate_per_sec: u64, burst: u64) -> bool {
        let elapsed = now.saturating_sub(self.at);
        self.at = self.at.max(now);
        self.milli = self
            .milli
            .saturating_add(elapsed.saturating_mul(rate_per_sec))
            .min(burst * 1000);
        if self.milli >= 1000 {
            self.milli -= 1000;
            true
        } else {
            false
        }
    }
}
struct ReqEntry {
    born: u64,
    /// The neighbour this request first arrived from; `None` for our own requests.
    origin: Option<LinkId>,
    own: bool,
    target: bool,
    copies: Vec<(LinkId, u32)>,
    /// Labels installed for this request (relay) so far.
    installs: u8,
}
/// A request of our own. It is remembered for as long as the devices on the way remember it,
/// because the contact sends on the new label from the moment of its answer, also if that comes
/// late.
struct Pending {
    destination: NodeId,
    asked: u64,
    /// The search has failed without an answer, another one has replaced it, or it was answered.
    over: bool,
    /// A contact answers its requests only in this order.
    counter: u64,
    /// What the cost of the request started with, so that nobody sees who asks.
    start: u32,
    /// Kept for 30 s after an answer, for at most one strictly cheaper second answer.
    answered: Option<AnsweredRequest>,
}
#[derive(Clone, Copy)]
struct AnsweredRequest {
    cost: u32,
    at: u64,
    label: Code,
    second_taken: bool,
    /// A newer request to the same contact was answered meanwhile.
    superseded: bool,
}
struct TargetPending {
    requester: PublicKey,
    in_link: LinkId,
    cost: u32,
    due: u64,
}
/// A request this node answered, kept for 30 s for at most one late, strictly cheaper copy.
struct TargetAnswer {
    requester: PublicKey,
    cost: u32,
    at: u64,
    late_answered: bool,
}
enum Role {
    Relay {
        toward_target: LinkId,
        toward_requester: LinkId,
    },
    Endpoint {
        link: LinkId,
        peer: NodeId,
        dir: Direction,
    },
}
struct LabelEntry {
    role: Role,
    installed_at: u64,
    last_used: u64,
    carried: bool,
    /// For our own paths: the least and the most that this one can cost. Who asked for it knows
    /// it. The other end does not know what the request started with.
    cost: (u32, u32),
    /// When a frame was last accepted from the contact on this label.
    heard_at: Option<u64>,
    /// `hop` frames accepted on this label, one bucket per direction (E-5). Per label, so a flood
    /// on one path does not starve other paths that share the same neighbour link.
    hops: [Bucket; 2],
}
impl LabelEntry {
    fn new(role: Role, now: u64) -> Self {
        Self {
            role,
            installed_at: now,
            last_used: now,
            carried: false,
            cost: (0, u32::MAX),
            heard_at: None,
            hops: [Bucket::full(now, HOP_BURST), Bucket::full(now, HOP_BURST)],
        }
    }
    fn record_hop(&mut self, now: u64) {
        self.last_used = now;
        self.carried = true;
    }
    fn neighbour(&self) -> LinkId {
        match self.role {
            Role::Relay { toward_target, .. } => toward_target,
            Role::Endpoint { link, .. } => link,
        }
    }
}
#[derive(Default)]
struct Attempt {
    inflight: Option<Code>,
    failures: u8,
    next_ok: u64,
}

pub struct Discovery {
    me: Identity,
    id: NodeId,
    relay: bool,
    powered: bool,
    rng: Box<dyn Random>,
    by_id: HashMap<NodeId, PublicKey>,
    by_key: HashSet<PublicKey>,
    /// Boxed, so the map moves only pointers when it grows: the identities' secrets are never
    /// left behind in a freed table (ratchet review K-3, S-23).
    route_identities: HashMap<NodeId, Box<Identity>>,
    counters: CounterState,
    /// Outgoing counters used since start. The saved ones in `counters` are up to
    /// [`COUNTER_STEP`] ahead of these.
    counters_used: HashMap<NodeId, u64>,
    /// `counters` changed and the node has not confirmed a save yet. A search then asks for
    /// the save again, so that no counter above the one on disk goes out when saving fails.
    counters_unsaved: bool,
    links: BTreeMap<LinkId, LinkState>,
    bindings: BTreeMap<Code, Binding>,
    limiters: BTreeMap<LinkId, Bucket>,
    /// Per neighbour: `route_error` answers to `hop` frames on unknown labels.
    error_limiters: BTreeMap<LinkId, Bucket>,
    /// `hop` frames dropped by the per-label limit since start.
    hops_rate_limited: u64,
    cache: BTreeMap<Code, ReqEntry>,
    pending: BTreeMap<Code, Pending>,
    targets: BTreeMap<Code, TargetPending>,
    target_answers: BTreeMap<Code, TargetAnswer>,
    labels: BTreeMap<Code, LabelEntry>,
    /// The label we send on, per contact.
    routes: HashMap<NodeId, Code>,
    /// The label we sent on before, per contact (E-51, see [`Discovery::use_label`]). It may be
    /// gone from `labels` already.
    spares: HashMap<NodeId, Code>,
    attempts: HashMap<NodeId, Attempt>,
    /// When new neighbours last ended the pauses between searches.
    searched_again: VecDeque<u64>,
    heard: VecDeque<(Code, u64)>,
    next_sweep: u64,
    /// When the engine last ran.
    ran_at: Option<u64>,
    /// Whether this engine signs its greetings for Nearby (design A9). Off by default, so
    /// with it off the bytes on the wire are exactly as before.
    nearby_enabled: bool,
    /// Tests only: behave like a neighbour from before the rules for silent links.
    #[cfg(test)]
    before_silence_rules: bool,
    /// Tests only: 0 = current, 27 = 0.3.27 rules, 26 = 0.3.26 rules.
    #[cfg(test)]
    legacy: u8,
}

/// A path to a contact, as far as we know it. Its length is an estimate from what it costs. Nobody
/// proves the cost, and a device in between could lie about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Path {
    pub link: LinkId,
    pub kind: LinkKind,
    /// The fewest and the most links that it can have. If both are the same, the length is known.
    pub hops: (u8, u8),
}
impl Path {
    pub fn length_is_known(&self) -> bool {
        self.hops.0 == self.hops.1
    }
}

/// The fewest links of a path that costs `rest` more than its first link. A further link adds 4
/// over Bluetooth or 1 over a LAN, and 2 if the device before it runs on its battery.
fn fewest_links(rest: u32) -> u8 {
    let mut sums = 1_u64; // Bit n: this many links can cost n more than the first one.
    for links in 1..MAX_HOPS_LEFT {
        if rest < u64::BITS && sums >> rest & 1 == 1 {
            return links;
        }
        sums = sums << 1 | sums << 3 | sums << 4 | sums << 6;
    }
    MAX_HOPS_LEFT
}

fn hash16(parts: &[&[u8]]) -> Code {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    let full = h.finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&full[..16]);
    Code(out)
}
fn echo(heard: &Code, own: &Code) -> Code {
    hash16(&[b"pathweft/heard/v1", &heard.0, &own.0])
}
/// An entry of a greeting on link `on`: its sender is also at the other end of link `other`, where
/// it got `code` from us. Only the two ends of `other` know that code. The handshakes make the
/// entry useless on any other link, so a neighbour cannot pass on what somebody else sent to it.
fn same_end(code: &Code, on: &LinkBinding, other: &LinkBinding) -> Code {
    hash16(&[
        b"pathweft/same-neighbour/v1",
        &code.0,
        on.as_bytes(),
        other.as_bytes(),
    ])
}
fn request_tag(target: &PublicKey, req: &Code) -> Code {
    hash16(&[b"pathweft/route-request/v1", &target.to_bytes(), &req.0])
}
fn auth_plain(req: &Code, counter: u64) -> Vec<u8> {
    let mut v = b"pathweft/route-auth/v1".to_vec();
    v.extend(req.0);
    v.extend(counter.to_be_bytes());
    v
}
fn proof_plain(req: &Code, label: &Code, cost: u32) -> Vec<u8> {
    let mut v = b"pathweft/route-proof/v1".to_vec();
    v.extend(req.0);
    v.extend(label.0);
    v.extend(cost.to_be_bytes());
    v
}

impl Discovery {
    pub fn new(
        identity: &Identity,
        contacts: impl IntoIterator<Item = PublicKey>,
        relay: bool,
        powered: bool,
        counters: CounterState,
        rng: Box<dyn Random>,
    ) -> Result<Self, Error> {
        let me = Identity::from_seed(*identity.seed_bytes())?;
        let mut d = Self {
            id: me.id(),
            me,
            relay,
            powered,
            rng,
            by_id: HashMap::new(),
            by_key: HashSet::new(),
            route_identities: HashMap::new(),
            counters,
            counters_used: HashMap::new(),
            counters_unsaved: false,
            links: BTreeMap::new(),
            bindings: BTreeMap::new(),
            limiters: BTreeMap::new(),
            error_limiters: BTreeMap::new(),
            hops_rate_limited: 0,
            cache: BTreeMap::new(),
            pending: BTreeMap::new(),
            targets: BTreeMap::new(),
            target_answers: BTreeMap::new(),
            labels: BTreeMap::new(),
            routes: HashMap::new(),
            spares: HashMap::new(),
            attempts: HashMap::new(),
            searched_again: VecDeque::new(),
            heard: VecDeque::new(),
            next_sweep: 0,
            ran_at: None,
            nearby_enabled: false,
            #[cfg(test)]
            before_silence_rules: false,
            #[cfg(test)]
            legacy: 0,
        };
        for c in contacts {
            d.add_contact(c);
        }
        Ok(d)
    }

    pub fn add_contact(&mut self, key: PublicKey) {
        if key.node_id() != self.id {
            self.by_id.insert(key.node_id(), key);
            self.by_key.insert(key);
        }
    }
    pub fn remove_contact(&mut self, key: PublicKey) {
        self.by_id.remove(&key.node_id());
        self.by_key.remove(&key);
    }
    /// Configure the separate local identity used to open a route to a pinned peer.
    /// Set this before requesting routes. Incoming discovery still uses the node identity.
    pub fn set_route_identity(&mut self, peer: PublicKey, identity: Identity) {
        self.add_contact(peer);
        self.route_identities
            .insert(peer.node_id(), Box::new(identity));
    }

    fn route_identity(&self, destination: NodeId) -> &Identity {
        self.route_identities
            .get(&destination)
            .map_or(&self.me, |identity| identity)
    }
    pub fn counters(&self) -> CounterState {
        self.counters.clone()
    }
    /// The node saved [`Discovery::counters`] (after [`Output::CountersChanged`]).
    pub fn counters_saved(&mut self) {
        self.counters_unsaved = false;
    }
    /// This node's current link code on a listed link (for diagnostics and tests).
    pub fn link_code(&self, link: LinkId) -> Option<Code> {
        self.links.get(&link).map(|l| l.code)
    }
    pub fn has_route(&self, destination: NodeId) -> bool {
        self.endpoint_route(destination).is_some()
    }
    /// A candidate first link, not evidence that the destination is the neighbour.
    pub fn first_link(&self, destination: NodeId) -> Option<LinkId> {
        self.endpoint_route(destination).map(|(_, link, _)| link)
    }
    pub fn route_label(&self, destination: NodeId) -> Option<Code> {
        self.endpoint_route(destination).map(|(label, _, _)| label)
    }
    pub fn spare_labels(&self) -> HashMap<NodeId, Code> {
        self.spares.clone()
    }
    pub fn link_kind(&self, link: LinkId) -> Option<LinkKind> {
        self.links.get(&link).map(|l| l.kind)
    }
    pub fn link_heard_at(&self, link: LinkId) -> Option<u64> {
        self.links.get(&link).map(|l| l.heard_at)
    }
    /// What we know about the path to a contact, if there is one.
    pub fn path(&self, destination: NodeId) -> Option<Path> {
        let (label, link, _) = self.endpoint_route(destination)?;
        let entry = self.labels.get(&label)?;
        let first = self.link_cost(link);
        let links = |cost: u32| fewest_links(cost.saturating_sub(first));
        let (least, most) = entry.cost;
        // At most the few values that a request can start with.
        let possible = || (least.max(first)..=most.max(first)).take(START_COSTS as usize);
        Some(Path {
            link,
            kind: self.links.get(&link)?.kind,
            hops: (
                possible().map(links).min().unwrap_or(1),
                possible().map(links).max().unwrap_or(1),
            ),
        })
    }
    /// Whether our path to `destination` was installed by our own search (so we are the
    /// requester on it). A new Look from us keeps the endpoint direction, so a later
    /// fallback to the spare label still matches it (E-137).
    pub fn route_toward_target(&self, destination: NodeId) -> bool {
        self.endpoint_route(destination)
            .is_some_and(|(_, _, dir)| dir == Direction::TowardTarget)
    }
    /// Whether a search for this contact is running.
    pub fn is_searching(&self, destination: NodeId) -> bool {
        self.attempts
            .get(&destination)
            .is_some_and(|a| a.inflight.is_some())
    }
    pub fn label_count(&self) -> usize {
        self.labels.len()
    }
    /// Live bound neighbours (distinct links with an unexpired binding), for status output.
    pub fn neighbour_count(&self, now: u64) -> usize {
        self.bound_links(now).len()
    }
    /// `hop` frames dropped by the per-label rate limit since this engine started.
    pub fn hops_rate_limited(&self) -> u64 {
        self.hops_rate_limited
    }
    /// Destinations with a usable discovered path, for status output.
    pub fn route_count(&self) -> usize {
        self.routed().len()
    }
    /// The contacts with a usable discovered path.
    pub fn routed(&self) -> Vec<NodeId> {
        self.routes
            .keys()
            .filter(|d| self.endpoint_route(**d).is_some())
            .copied()
            .collect()
    }
    /// The contacts with a usable path, each with the label that it uses. A new label means that the
    /// contact has just proved to be there. `true`: nobody has used the path for so long that it is
    /// about to end, or it never carried anything, so it may give way to another path (E-61).
    pub fn routes(&self, now: u64) -> HashMap<NodeId, (Code, bool)> {
        self.routes
            .keys()
            .filter_map(|contact| {
                let (label, ..) = self.endpoint_route(*contact)?;
                let entry = self.labels.get(&label)?;
                let unused = now.saturating_sub(entry.last_used) >= LABEL_IDLE_MS || !entry.carried;
                Some((*contact, (label, unused)))
            })
            .collect()
    }
    /// Follow a live relay on/off change; the state machine applies it to forwarding.
    pub fn set_relay(&mut self, enabled: bool) {
        self.relay = enabled;
    }
    /// Switch the Nearby greeting sign (design A9) on or off. Turning it off forgets every
    /// neighbour's sign at once, so nothing new is sent to or expected from a neighbour.
    pub fn set_nearby_enabled(&mut self, enabled: bool) {
        self.nearby_enabled = enabled;
        if !enabled {
            for link in self.links.values_mut() {
                link.nearby_peer = false;
            }
        }
    }
    /// Whether this engine currently signs its greetings for Nearby.
    pub fn nearby_enabled(&self) -> bool {
        self.nearby_enabled
    }
    /// Whether the neighbour on `link` signed its last greeting for Nearby. Only meaningful
    /// together with the link being bound (`bound_links`): a sign is never trusted from an
    /// unbound neighbour.
    /// Record that private traffic moved on `link` just now, so the silent-link
    /// rule does not close a link that is carrying private messages (3c). Only
    /// called by the node with Nearby enabled.
    pub fn note_activity(&mut self, link: LinkId, now: u64) {
        if let Some(l) = self.links.get_mut(&link) {
            l.heard_at = l.heard_at.max(now);
        }
    }

    pub fn nearby_capable(&self, link: LinkId) -> bool {
        self.links.get(&link).is_some_and(|l| l.nearby_peer)
    }
    /// The neighbour's own code on `link`, from its last greeting there.
    pub fn peer_code(&self, link: LinkId) -> Option<Code> {
        self.links.get(&link).and_then(|l| l.theirs)
    }

    pub fn handle(&mut self, now: u64, input: Input) -> Vec<Output> {
        let mut outs = Vec::new();
        if let Some(ran_at) = self.ran_at.replace(now) {
            let gap = now.saturating_sub(ran_at);
            if gap > STALL_MS {
                self.links.values_mut().for_each(|l| l.stalled(now, gap));
            }
        }
        // What has arrived is not silence, also if the timers were about to say so.
        if let Input::Frame {
            link: Some(link), ..
        } = &input
        {
            self.arrived(now, *link);
        }
        self.timers(now, &mut outs);
        match input {
            Input::Tick => {}
            Input::LinkUp {
                link,
                kind,
                handshake,
            } => self.link_up(now, link, kind, handshake, &mut outs),
            Input::LinkDown { link } => self.link_down(link, &mut outs),
            Input::Frame { link, frame } => self.on_frame(now, link, frame, &mut outs),
            Input::Want { destination } => self.want(now, destination, &mut outs),
            Input::Look { destination } => self.search(now, destination, &mut outs),
            Input::SendEnvelope {
                destination,
                envelope,
            } => self.send_envelope(now, destination, envelope, &mut outs),
            Input::SendDatagram {
                destination,
                bytes,
                max_hops,
            } => self.send_datagram(now, destination, bytes, max_hops, &mut outs),
            Input::ForwardFailed { link, frame } => self.forward_failed(link, frame, &mut outs),
            Input::Invalidate { destination } => {
                if let Some(label) = self.routes.remove(&destination) {
                    self.keep_spare(destination, label);
                    if let Some(entry) = self.labels.get_mut(&label) {
                        entry.heard_at = None;
                    }
                }
                if let Some(a) = self.attempts.get_mut(&destination) {
                    a.failures = 0;
                    a.next_ok = 0;
                }
            }
        }
        self.straighten_crossed(now);
        outs
    }

    /// Something arrived on `link`. The node also says so for what this engine does not read.
    pub fn arrived(&mut self, now: u64, link: LinkId) {
        if let Some(l) = self.links.get_mut(&link) {
            l.heard_at = l.heard_at.max(now);
        }
    }

    // ---------- helpers ----------

    fn rand16(&mut self) -> Code {
        let mut b = [0_u8; 16];
        self.rng.fill(&mut b);
        Code(b)
    }
    fn rand_below(&mut self, n: u8) -> u8 {
        let mut b = [0_u8; 1];
        self.rng.fill(&mut b);
        b[0] % n
    }
    fn send(&self, outs: &mut Vec<Output>, link: LinkId, build: impl FnOnce(Code) -> Frame) {
        if let Some(l) = self.links.get(&link) {
            outs.push(Output::Send {
                link,
                frame: build(l.code),
            });
        }
    }
    fn resolve(&self, now: u64, code: &Code) -> Option<LinkId> {
        self.bindings
            .get(code)
            .filter(|b| b.expires > now && self.links.contains_key(&b.link))
            .map(|b| b.link)
    }
    /// The links with a neighbour that answers on them.
    pub fn bound_links(&self, now: u64) -> Vec<LinkId> {
        let set: BTreeSet<LinkId> = self
            .bindings
            .values()
            .filter(|b| b.expires > now && self.links.contains_key(&b.link))
            .map(|b| b.link)
            .collect();
        set.into_iter().collect()
    }
    fn link_cost(&self, link: LinkId) -> u32 {
        self.links.get(&link).map_or(4, |l| l.kind.cost())
    }
    /// A crossed search leaves our answer open for the other person's sends (E-51).
    /// Protect it while we wait for their answer, then protect both labels of the pair.
    fn switching(&self, peer: NodeId) -> bool {
        let Some(current) = self.routes.get(&peer).and_then(|c| self.labels.get(c)) else {
            return false;
        };
        match current.role {
            Role::Endpoint {
                dir: Direction::TowardRequester,
                ..
            } => self
                .pending
                .values()
                .any(|p| p.destination == peer && !p.over),
            Role::Endpoint {
                dir: Direction::TowardTarget,
                ..
            } => self
                .spares
                .get(&peer)
                .and_then(|c| self.labels.get(c))
                .is_some_and(|old| {
                    matches!(
                        old.role,
                        Role::Endpoint {
                            dir: Direction::TowardRequester,
                            ..
                        }
                    )
                }),
            Role::Relay { .. } => false,
        }
    }
    /// Room for one more label through `neighbour`. `own` names the contact when the label is a
    /// path of our own; a label passed on for others takes only the place of a spare. Spares give
    /// way first (one that never carried anything before one that did), then our oldest path
    /// that never carried anything. Labels passed on for others stay, and so do labels that
    /// crossed (E-51).
    fn make_room(
        &mut self,
        neighbour: LinkId,
        own: Option<NodeId>,
        outs: &mut Vec<Output>,
    ) -> bool {
        let full = |d: &Self| {
            let local = d
                .labels
                .values()
                .filter(|l| l.neighbour() == neighbour)
                .count()
                >= MAX_LABELS_PER_NEIGHBOUR;
            (local, local || d.labels.len() >= MAX_LABELS)
        };
        if !full(self).1 {
            return true;
        }
        // Installing a new path for `own` closes its spare anyway (`use_label`). Close it now
        // only if that alone makes the room, so a failed install keeps it.
        if let Some(peer) = own
            && self.routes.contains_key(&peer)
            && let Some(&spare) = self.spares.get(&peer)
            && let Some(entry) = self.labels.get(&spare)
            && (entry.neighbour() == neighbour || !full(self).0)
        {
            self.spares.remove(&peer);
            self.labels.remove(&spare);
            return true;
        }
        let local_full = full(self).0;
        let candidate = self
            .labels
            .iter()
            .filter_map(|(&code, entry)| {
                let Role::Endpoint { peer, link, .. } = entry.role else {
                    return None;
                };
                let current = self.routes.get(&peer) == Some(&code);
                if (current && (entry.carried || own.is_none()))
                    || (link != neighbour && (local_full || current))
                    || self.switching(peer)
                {
                    return None;
                }
                Some((current, entry.carried, entry.last_used, code))
            })
            .min();
        let Some((.., code)) = candidate else {
            return false;
        };
        self.drop_label(code, None, outs);
        true
    }
    /// Of two old labels, keep the one the contact last sent on. A label never heard from the
    /// contact is older than one it was just heard on: installing a spare must not close the
    /// live shared route label the contact still sends on.
    fn keep_spare(&mut self, peer: NodeId, old: Code) {
        #[cfg(test)]
        let legacy = self.legacy;
        #[cfg(not(test))]
        let legacy = 0;
        let gone = if legacy == 26 {
            // 0.3.26: the old route replaces the spare; the earlier spare is closed.
            self.spares.insert(peer, old)
        } else {
            let heard = |c: &Code| self.labels.get(c).and_then(|l| l.heard_at).unwrap_or(0);
            match self.spares.get(&peer) {
                Some(spare) if heard(spare) > heard(&old) => Some(old),
                _ => self.spares.insert(peer, old),
            }
        };
        if let Some(gone) = gone {
            self.labels.remove(&gone);
        }
    }
    /// Send to `peer` on `label` from now on, and keep the label before it open for what `peer`
    /// sends. When two contacts look for each other at the same moment, each installs the label of
    /// its own answer and then switches to the label of the other one's answer. Each then sends on
    /// the label that the other one used before (E-51).
    fn use_label(&mut self, peer: NodeId, label: Code) {
        if let Some(before) = self.routes.insert(peer, label) {
            self.keep_spare(peer, before);
        }
    }
    /// A path of our own to `peer`, on which we send from now on.
    fn install_path(&mut self, now: u64, peer: NodeId, label: Code, role: Role, cost: (u32, u32)) {
        self.use_label(peer, label);
        let mut entry = LabelEntry::new(role, now);
        entry.cost = cost;
        self.labels.insert(label, entry);
    }
    fn endpoint_route(&self, destination: NodeId) -> Option<(Code, LinkId, Direction)> {
        let label = *self.routes.get(&destination)?;
        match self.labels.get(&label)?.role {
            Role::Endpoint { link, dir, .. } if self.links.contains_key(&link) => {
                Some((label, link, dir))
            }
            _ => None,
        }
    }
    /// The contact sent on our spare over another link than our route: follow it so the
    /// return path does not stay on a dead link. A same-link crossed spare is left to
    /// `straighten_crossed`.
    fn follow_peer_label(&mut self, peer: NodeId, label: Code, spare_link: LinkId) {
        if self.spares.get(&peer) != Some(&label) {
            return;
        }
        let Some(&current) = self.routes.get(&peer) else {
            return;
        };
        let Some(current_entry) = self.labels.get(&current) else {
            return;
        };
        if current_entry.neighbour() == spare_link {
            return;
        }
        if let Some(prev) = self.routes.insert(peer, label) {
            self.spares.insert(peer, prev);
        }
    }
    /// Make `label` the spare for `peer` and leave the earlier spare label open: the contact may
    /// still send on it. It stays in `labels` until the normal idle expiry and counts towards the
    /// label limits.
    fn set_spare_leaving_old_open(&mut self, peer: NodeId, label: Code) {
        self.spares.insert(peer, label);
    }
    /// Keep an already-open spare that was heard more recently than `candidate` as the
    /// fallback label; both labels stay open in `labels` until the idle expiry. Used when an
    /// earlier answer becomes a spare after a late or other-link answer, so a relay label
    /// that carried traffic is not replaced by a fresh label nobody has heard (E-127/E-137).
    fn set_spare_prefer_heard(&mut self, peer: NodeId, candidate: Code) {
        let heard = |c: &Code| self.labels.get(c).and_then(|l| l.heard_at).unwrap_or(0);
        match self.spares.get(&peer) {
            Some(spare) if heard(spare) > heard(&candidate) => {}
            _ => {
                self.spares.insert(peer, candidate);
            }
        }
    }
    /// A live shared route may be kept instead of a more expensive answer only when its own
    /// label was really heard within 10 s and later than the spare. A route whose label was
    /// never heard is kept while its link was heard within 10 s, it was installed less than
    /// 60 s ago, and the spare was not heard since then.
    fn can_keep_route(&self, peer: NodeId, new_cost: u32, now: u64) -> bool {
        #[cfg(test)]
        if self.legacy == 26 {
            return false;
        }
        let Some((label, link, _)) = self.endpoint_route(peer) else {
            return false;
        };
        let Some(existing) = self.labels.get(&label) else {
            return false;
        };
        if existing.cost.1 >= new_cost {
            return false;
        }
        let spare_heard = self
            .spares
            .get(&peer)
            .and_then(|spare| self.labels.get(spare))
            .and_then(|entry| entry.heard_at);
        match existing.heard_at {
            Some(heard) => {
                now.saturating_sub(heard) < 10_000 && spare_heard.is_none_or(|spare| heard > spare)
            }
            None => {
                let link_heard = self
                    .links
                    .get(&link)
                    .is_some_and(|state| now.saturating_sub(state.heard_at) < 10_000);
                link_heard
                    && now.saturating_sub(existing.installed_at) < 60_000
                    && spare_heard.is_none_or(|spare| spare < existing.installed_at)
            }
        }
    }
    /// Two crossed labels on one link work, but each side can straighten them into the shared
    /// label the contact already sends on. The smaller id moves after 2 s, the larger after 10 s.
    fn straighten_crossed(&mut self, now: u64) {
        #[cfg(test)]
        if self.legacy != 0 {
            return;
        }
        let peers: Vec<NodeId> = self.routes.keys().copied().collect();
        for peer in peers {
            if self
                .attempts
                .get(&peer)
                .is_some_and(|a| a.inflight.is_some())
                || self
                    .pending
                    .values()
                    .any(|p| p.destination == peer && !p.over)
            {
                continue;
            }
            let Some((route_label, route_link, _)) = self.endpoint_route(peer) else {
                continue;
            };
            let Some(route) = self.labels.get(&route_label) else {
                continue;
            };
            let wait = if self.id < peer { 2_000 } else { 10_000 };
            // The route must have been quiet for `wait`: since it was last heard, or since
            // it was installed when nobody has sent on it yet.
            let route_heard = route
                .heard_at
                .map_or(route.installed_at, |heard| heard.max(route.installed_at));
            if now.saturating_sub(route_heard) < wait {
                continue;
            }
            let Some(&spare) = self.spares.get(&peer) else {
                continue;
            };
            let Some(spare_entry) = self.labels.get(&spare) else {
                continue;
            };
            let Role::Endpoint {
                link: spare_link,
                peer: spare_peer,
                ..
            } = spare_entry.role
            else {
                continue;
            };
            if spare_peer != peer || spare_link != route_link {
                continue;
            }
            let Some(heard) = spare_entry.heard_at else {
                continue;
            };
            // The contact has sent on the spare since the route was last used, and within the
            // last 2 s. Requiring fresh traffic on the spare keeps the larger side from crossing
            // the pair back after the smaller side already straightened it and the pair went
            // quiet.
            if heard <= route_heard || now.saturating_sub(heard) >= 2_000 {
                continue;
            }
            let route_cost = route.cost;
            self.routes.insert(peer, spare);
            self.spares.insert(peer, route_label);
            if let Some(entry) = self.labels.get_mut(&spare) {
                entry.cost = route_cost;
            }
        }
    }
    fn allow_request(&mut self, now: u64, link: LinkId) -> bool {
        self.limiters
            .entry(link)
            .or_insert_with(|| Bucket::full(now, REQUEST_BURST))
            .take(now, REQUEST_RATE_PER_SEC, REQUEST_BURST)
    }
    fn allow_unknown_label_error(&mut self, now: u64, link: LinkId) -> bool {
        self.error_limiters
            .entry(link)
            .or_insert_with(|| Bucket::full(now, UNKNOWN_LABEL_ERROR_BURST))
            .take(now, UNKNOWN_LABEL_ERRORS_PER_SEC, UNKNOWN_LABEL_ERROR_BURST)
    }
    fn fail_discovery(&mut self, now: u64, dest: NodeId, outs: &mut Vec<Output>) {
        let has_path = self.endpoint_route(dest).is_some();
        let a = self.attempts.entry(dest).or_default();
        a.inflight = None;
        if has_path {
            return; // It was only about the length of that path. The next search need not wait.
        }
        a.failures = a.failures.saturating_add(1);
        let idx = (usize::from(a.failures) - 1).min(BACKOFF_MS.len() - 1);
        a.next_ok = now + BACKOFF_MS[idx];
        outs.push(Output::RouteFailed { destination: dest });
    }

    // ---------- timers ----------

    fn timers(&mut self, now: u64, outs: &mut Vec<Output>) {
        if now >= self.next_sweep {
            self.next_sweep = now + SWEEP_INTERVAL_MS;
            self.sweep(now, outs);
        }
        let due: Vec<Code> = self
            .targets
            .iter()
            .filter(|(_, t)| t.due <= now)
            .map(|(r, _)| *r)
            .collect();
        for req in due {
            if let Some(t) = self.targets.remove(&req)
                && self.reply_as_target(now, req, t.requester, t.in_link, t.cost, false, outs)
            {
                self.remember_target_answer(now, req, t.requester, t.cost);
            }
        }
        let expired: Vec<NodeId> = self
            .pending
            .values_mut()
            .filter(|p| !p.over && now >= p.asked + DISCOVERY_TIMEOUT_MS)
            .map(|p| {
                p.over = true;
                p.destination
            })
            .collect();
        for destination in expired {
            self.fail_discovery(now, destination, outs);
        }
        let close_due: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, l)| l.close_at.is_some_and(|at| at <= now))
            .map(|(k, _)| *k)
            .collect();
        for link in close_due {
            // The link that was to stay may be gone by now. Then this one is needed.
            let stays = |twin: &LinkId| self.links.get(twin).is_some_and(|l| l.close_at.is_none());
            let twin_stays = self.links[&link].twins.iter().any(stays);
            if let Some(l) = self.links.get_mut(&link) {
                l.close_at = twin_stays.then_some(u64::MAX);
            }
            if twin_stays {
                outs.push(Output::CloseLink { link });
            }
        }
        self.silent_links(now, outs);
        let hello_due: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(_, l)| l.next_hello <= now)
            .map(|(k, _)| *k)
            .collect();
        for link in hello_due {
            self.send_hello(now, link, None, outs);
            if let Some(l) = self.links.get_mut(&link) {
                l.next_hello = now + HELLO_INTERVAL_MS;
            }
        }
    }

    // ---------- links that fall silent ----------

    /// A neighbour that has greeted on a link does so every 30 s. One that has been quiet may be
    /// asleep, so it is asked first: its answer needs none of its timers.
    fn silent_links(&mut self, now: u64, outs: &mut Vec<Output>) {
        #[cfg(test)]
        if self.before_silence_rules {
            return;
        }
        let mut ask = Vec::new();
        let mut close = Vec::new();
        for (&link, l) in self.links.iter().filter(|(_, l)| l.watched()) {
            let age = |at: u64| now.saturating_sub(at);
            // A neighbour that never greeted may not do discovery at all.
            let quiet = l.theirs.map(|_| age(l.heard_at));
            if quiet.is_some_and(|quiet| quiet >= QUIET_CLOSE_MS) {
                close.push(link);
            } else if (quiet.is_some_and(|quiet| quiet >= QUIET_ASK_MS)
                || l.unechoed_since
                    .is_some_and(|at| age(at) >= UNECHOED_ASK_MS))
                && l.may_ask(now)
            {
                ask.push(link);
            }
        }
        for link in close {
            self.close_silent(link, outs);
        }
        for link in ask {
            self.ask(now, link, outs);
        }
    }

    fn close_silent(&mut self, link: LinkId, outs: &mut Vec<Output>) {
        if let Some(l) = self.links.get_mut(&link) {
            l.close_at = Some(u64::MAX);
            outs.push(Output::CloseSilent { link });
        }
    }

    /// Ask the neighbour on `link` to answer now: a greeting, so that it knows our code, then a
    /// `hop` on a label that nobody has. Every version answers that with `route_error`.
    fn ask(&mut self, now: u64, link: LinkId, outs: &mut Vec<Output>) {
        let label = self.rand16();
        let Some(l) = self.links.get_mut(&link) else {
            return;
        };
        l.question = Some(label);
        l.asked_at = Some(now);
        let theirs = l.theirs;
        self.send_hello(now, link, theirs, outs);
        self.send(outs, link, |link| Frame::Hop {
            link,
            label,
            dir: Direction::TowardTarget,
            hops_left: None,
            sealed: QUESTION.to_vec(),
        });
    }

    /// The answer to our question on `asked`: what we send on it arrives.
    fn answered(&mut self, now: u64, asked: LinkId) {
        let Some(l) = self.links.get_mut(&asked) else {
            return;
        };
        l.question = None;
        l.unechoed_since = None;
        // Both directions were seen since we asked: a second link can go.
        if l.asked_at.is_some_and(|at| l.heard_at >= at) && self.closes_twins_of(asked) {
            let twins = self.links[&asked].twins.clone();
            for other in twins {
                if self.links[&other].close_at.is_none()
                    && self.may_close_twin(now, asked)
                    && let Some(l) = self.links.get_mut(&other)
                {
                    l.close_at = Some(now + CLOSE_TWIN_MS);
                }
            }
        }
    }

    /// Whether `link` is the one that stays and we are the side that closes the others. Both
    /// sides know whose handshake is the smallest, so only one of them does.
    fn closes_twins_of(&self, link: LinkId) -> bool {
        let Some(l) = self.links.get(&link) else {
            return false;
        };
        let smallest = l
            .twins
            .iter()
            .chain([&link])
            .filter_map(|k| self.links[k].handshake)
            .min_by_key(|h| *h.binding.as_bytes());
        !l.twins.is_empty() && self.stays(link) == link && smallest.is_some_and(|h| h.dialled)
    }

    /// A greeting on `link` shows whether the neighbour hears us there: it echoes our code for
    /// 90 s after it last did. A full greeting may have left the echo out.
    fn judge_echo(
        &mut self,
        now: u64,
        link: LinkId,
        code: Code,
        heard: &[Code],
        outs: &mut Vec<Output>,
    ) {
        #[cfg(test)]
        if self.before_silence_rules {
            return;
        }
        let Some(l) = self.links.get_mut(&link).filter(|l| l.watched()) else {
            return;
        };
        if heard.contains(&echo(&l.code, &code)) {
            l.unechoed_since = None;
        } else if heard.len() < MAX_HEARD {
            let since = *l.unechoed_since.get_or_insert(now);
            if now.saturating_sub(since) >= UNECHOED_CLOSE_MS {
                self.close_silent(link, outs);
            }
        }
    }

    fn sweep(&mut self, now: u64, outs: &mut Vec<Output>) {
        self.bindings.retain(|_, b| b.expires > now);
        self.cache
            .retain(|_, e| now.saturating_sub(e.born) < REQUEST_CACHE_TTL_MS);
        self.target_answers
            .retain(|_, a| now.saturating_sub(a.at) < ANSWERED_TTL_MS);
        self.pending.retain(|_, p| match p.answered {
            Some(a) => now.saturating_sub(a.at) < ANSWERED_TTL_MS,
            None => now.saturating_sub(p.asked) < REQUEST_CACHE_TTL_MS,
        });
        self.heard
            .retain(|(_, t)| now.saturating_sub(*t) < BINDING_TTL_MS);
        let idle: Vec<Code> = self
            .labels
            .iter()
            .filter(|(_, l)| now.saturating_sub(l.last_used) >= LABEL_IDLE_MS)
            .map(|(c, _)| *c)
            .collect();
        for label in idle {
            if let Some(LabelEntry {
                role: Role::Endpoint { peer, .. },
                ..
            }) = self.labels.remove(&label)
                && self.routes.get(&peer) == Some(&label)
            {
                self.routes.remove(&peer);
                outs.push(Output::RouteInvalidated { destination: peer });
            }
        }
    }

    // ---------- links and hello ----------

    fn link_up(
        &mut self,
        now: u64,
        link: LinkId,
        kind: LinkKind,
        handshake: Option<Handshake>,
        outs: &mut Vec<Output>,
    ) {
        if self.links.contains_key(&link) {
            self.link_down(link, outs);
        }
        let code = self.rand16();
        self.links.insert(
            link,
            LinkState {
                kind,
                code,
                next_hello: now + HELLO_INTERVAL_MS,
                last_hello_reply: None,
                handshake,
                opened_at: now,
                theirs: None,
                twins: BTreeSet::new(),
                close_at: None,
                nearby_peer: false,
                greet_back_at: None,
                closed_twins: VecDeque::new(),
                heard_at: now,
                unechoed_since: None,
                question: None,
                asked_at: None,
            },
        );
        self.send_hello(now, link, None, outs);
    }

    fn link_down(&mut self, link: LinkId, outs: &mut Vec<Output>) {
        let twin = self
            .links
            .remove(&link)
            .and_then(|l| l.twins.first().copied());
        for l in self.links.values_mut() {
            l.twins.remove(&link);
        }
        self.limiters.remove(&link);
        self.error_limiters.remove(&link);
        if let Some(twin) = twin {
            // The neighbour is still there, and it does the same. So there is nothing to undo below.
            self.move_paths(link, self.stays(twin));
        }
        self.bindings.retain(|_, b| b.link != link);
        self.targets.retain(|_, t| t.in_link != link);
        let affected: Vec<Code> = self
            .labels
            .iter()
            .filter(|(_, l)| match l.role {
                Role::Relay {
                    toward_target,
                    toward_requester,
                } => toward_target == link || toward_requester == link,
                Role::Endpoint { link: l, .. } => l == link,
            })
            .map(|(c, _)| *c)
            .collect();
        for label in affected {
            self.drop_label(label, Some(link), outs);
        }
    }

    /// Which link to the neighbour on `link` stays (E-40): the one that opened first. Of those that
    /// opened together it is the one with the smallest handshake. So both sides find the same one.
    fn stays(&self, link: LinkId) -> LinkId {
        let Some(l) = self.links.get(&link) else {
            return link;
        };
        let all = || l.twins.iter().chain([&link]).map(|k| (k, &self.links[k]));
        let first = all().map(|(_, l)| l.opened_at).min().unwrap_or_default();
        let together = all().filter(|(_, l)| l.opened_at < first + TOGETHER_MS);
        let stays = together.min_by_key(|(_, l)| l.handshake.map(|h| *h.binding.as_bytes()));
        stays.map_or(link, |(k, _)| *k)
    }

    /// What went over the link `from` goes over `to` from now on. Both lead to one neighbour, which
    /// knows the paths by their labels and not by the link.
    fn move_paths(&mut self, from: LinkId, to: LinkId) {
        let mut used: Vec<&mut LinkId> = Vec::new();
        used.extend(self.bindings.values_mut().map(|b| &mut b.link));
        used.extend(self.targets.values_mut().map(|t| &mut t.in_link));
        for request in self.cache.values_mut() {
            used.extend(request.copies.iter_mut().map(|(link, _)| link));
        }
        for label in self.labels.values_mut() {
            match &mut label.role {
                Role::Relay {
                    toward_target,
                    toward_requester,
                } => used.extend([toward_target, toward_requester]),
                Role::Endpoint { link, .. } => used.push(link),
            }
        }
        for link in used {
            if *link == from {
                *link = to;
            }
        }
    }

    /// Remove a label; tell the far side (relay) or the node (endpoint).
    /// `failed` is the link that broke, which gets no error frame.
    fn drop_label(&mut self, label: Code, failed: Option<LinkId>, outs: &mut Vec<Output>) {
        let Some(entry) = self.labels.remove(&label) else {
            return;
        };
        self.spares.retain(|_, spare| *spare != label);
        match entry.role {
            Role::Relay {
                toward_target,
                toward_requester,
            } => {
                for other in [toward_target, toward_requester] {
                    if Some(other) != failed {
                        self.send(outs, other, |link| Frame::RouteError { link, label });
                    }
                }
            }
            Role::Endpoint { peer, dir, .. } => {
                if self.routes.get(&peer) == Some(&label) {
                    self.routes.remove(&peer);
                    let now = self.ran_at.unwrap_or(0);
                    // A RouteError raced ahead of a new label's reply falls back to the
                    // previous label of the same direction, still open as our spare.
                    let candidate = self.spares.remove(&peer);
                    let spare = candidate.filter(|spare| {
                        self.labels.get(spare).is_some_and(|entry| {
                            entry
                                .heard_at
                                .is_some_and(|at| now.saturating_sub(at) < 10_000)
                                && matches!(
                                    entry.role,
                                    Role::Endpoint { peer: p, dir: d, .. } if p == peer && d == dir
                                )
                        })
                    });
                    if let Some(spare) = spare {
                        self.routes.insert(peer, spare);
                    } else {
                        if let Some(refused) = candidate {
                            self.labels.remove(&refused);
                        }
                        outs.push(Output::RouteInvalidated { destination: peer });
                    }
                }
            }
        }
    }

    /// `first` is a code of the neighbour that the greeting echoes in any case.
    fn send_hello(&mut self, now: u64, link: LinkId, first: Option<Code>, outs: &mut Vec<Output>) {
        let Some(l) = self.links.get(&link) else {
            return;
        };
        let own = l.code;
        let mut codes: Vec<Code> = self
            .heard
            .iter()
            .filter(|(_, t)| now.saturating_sub(*t) < BINDING_TTL_MS)
            .map(|(c, _)| *c)
            .collect();
        // If there is not room for everybody, strangers are left out first (as in `on_hello`).
        codes.sort_by_key(|c| self.resolve(now, c).is_none());
        // A greeting has room for 16 entries. What the codes leave free is for links that may lead
        // to the same neighbour, and a few are always for them.
        let room = MAX_HEARD.saturating_sub(codes.len()).max(MAX_SAME_END);
        let mut heard: Vec<Code> = Vec::new();
        // Nearby sign (A9): one extra value before the ordinary echoes, so a version that
        // does not know it simply counts it among the heard codes and is never sent a
        // Nearby frame. It needs the neighbour's code on this link, which the first
        // greeting (sent before any greeting arrived) cannot have yet; replies carry it.
        if self.nearby_enabled
            && let Some(theirs) = l.theirs
        {
            heard.push(capability_echo(own, theirs));
        }
        heard.extend(first.iter().map(|c| echo(c, &own)));
        heard.extend(self.same_ends(link, room));
        codes.retain(|c| first != Some(*c));
        heard.extend(codes.iter().map(|c| echo(c, &own)));
        heard.truncate(MAX_HEARD);
        outs.push(Output::Send {
            link,
            frame: Frame::Hello {
                link: own,
                heard,
                powered: self.powered,
            },
        });
    }

    /// Tells the neighbour on `link` at which other adapter links of the same kind we are its other
    /// end, too. We do not know which of them lead to it, so there is an entry for each, the known ones first.
    fn same_ends(&self, link: LinkId, room: usize) -> Vec<Code> {
        let Some((on, this_kind, twins)) = self
            .links
            .get(&link)
            .and_then(|l| Some((l.handshake?, l.kind, &l.twins)))
        else {
            return Vec::new();
        };
        let mut others: Vec<_> = self
            .links
            .iter()
            .filter(|(k, l)| **k != link && l.kind == this_kind)
            .collect();
        // Known second links first, then the newest: a second link to a neighbour is usually a new
        // one (E-100: with many links, the oldest few would hide it).
        others.sort_by_key(|(k, l)| (!twins.contains(k), std::cmp::Reverse((l.opened_at, **k))));
        let entry = |l: &LinkState| {
            let other = l.handshake?;
            Some(same_end(&l.theirs?, &on.binding, &other.binding))
        };
        let entries = others.into_iter().filter_map(|(_, l)| entry(l));
        entries.take(room).collect()
    }

    /// Two phones that dial each other have two links of the same kind, and a phone that changed
    /// its Bluetooth address is dialled once more (E-40). Each link takes one of the few seats on
    /// both sides, so one per link kind is enough. A greeting that came in on `link` shows which
    /// of our other same-kind links have the same neighbour. Returns whether it has any, and those
    /// that deserve a greeting now.
    fn on_twins(
        &mut self,
        now: u64,
        link: LinkId,
        code: Code,
        heard: &[Code],
        outs: &mut Vec<Output>,
    ) -> (bool, BTreeSet<LinkId>) {
        let none = (false, BTreeSet::new());
        let Some((on, this_kind)) = self.links.get_mut(&link).and_then(|l| {
            l.theirs = Some(code);
            Some((l.handshake?, l.kind))
        }) else {
            return none;
        };
        let proven: Vec<LinkId> = self
            .links
            .iter()
            .filter(|(k, l)| {
                **k != link
                    && l.kind == this_kind
                    && l.handshake.is_some_and(|other| {
                        heard.contains(&same_end(&l.code, &on.binding, &other.binding))
                    })
            })
            .map(|(k, _)| *k)
            .collect();
        let mut all: BTreeSet<LinkId> = self.links[&link].twins.clone();
        for other in &proven {
            all.insert(*other);
            all.extend(&self.links[other].twins);
        }
        all.insert(link);
        if all.len() < 2 {
            return none;
        }
        let news = self.links[&link].twins.len() + 1 < all.len();
        if news {
            for l in &all {
                let twins = all.iter().copied().filter(|other| other != l).collect();
                if let Some(l) = self.links.get_mut(l) {
                    l.twins = twins;
                }
            }
        }
        let stays = self.stays(link);
        if news {
            let mut links: Vec<LinkId> = all.iter().copied().collect();
            links.sort_by_key(|l| *l != stays);
            // The greeting that goes out on all of them comes before anything that we send on the
            // one that stays. So the neighbour does the same before it gets there.
            for l in &links[1..] {
                self.move_paths(*l, stays);
            }
            outs.push(Output::SameNeighbour { links });
        }
        // A greeting that arrived proves only one direction of the link that stays. So before
        // the others are closed, the neighbour has to answer a question on it.
        let open = |other: &LinkId| self.links[other].close_at.is_none();
        if link == stays
            && self.links[&link].may_ask(now)
            && self.may_close_more(now, link)
            && self.closes_twins_of(link)
            && self.links[&link].twins.iter().any(open)
        {
            self.ask(now, link, outs);
        }
        (true, if news { all } else { BTreeSet::new() })
    }

    /// Whether `stays` has a closing left, so that it is worth asking a question for one.
    fn may_close_more(&self, now: u64, stays: LinkId) -> bool {
        let recent = |at: &&u64| now < **at + CLOSED_TWINS_MS;
        self.links[&stays]
            .closed_twins
            .iter()
            .filter(recent)
            .count()
            < MAX_CLOSED_TWINS
    }

    fn may_close_twin(&mut self, now: u64, stays: LinkId) -> bool {
        let Some(l) = self.links.get_mut(&stays) else {
            return false;
        };
        l.closed_twins.retain(|at| now < at + CLOSED_TWINS_MS);
        let allowed = l.closed_twins.len() < MAX_CLOSED_TWINS;
        if allowed {
            l.closed_twins.push_back(now);
        }
        allowed
    }

    fn on_hello(
        &mut self,
        now: u64,
        arrived: Option<LinkId>,
        code: Code,
        heard: &[Code],
        powered: bool,
        outs: &mut Vec<Output>,
    ) {
        self.heard
            .retain(|(_, t)| now.saturating_sub(*t) < BINDING_TTL_MS);
        // Nearby sign (A9): the value a greeting carries for the link it arrived on is
        // `capability_echo(sender_code, our_code_on_that_link)`. On a known arrival link
        // the greeting also proves the sign by its absence; unattributed, only a match
        // counts (the same code may be echoed through several neighbours).
        match arrived {
            // With Nearby off nothing is looked for, so no greeting costs a hash.
            _ if !self.nearby_enabled => {}
            Some(link) => {
                if let Some(l) = self.links.get_mut(&link) {
                    l.nearby_peer = heard.contains(&capability_echo(code, l.code));
                }
            }
            None => {
                let ids: Vec<LinkId> = self.links.keys().copied().collect();
                for id in ids {
                    if heard.contains(&capability_echo(code, self.links[&id].code))
                        && let Some(l) = self.links.get_mut(&id)
                    {
                        l.nearby_peer = true;
                    }
                }
            }
        }
        let is_new = if let Some(e) = self.heard.iter_mut().find(|(c, _)| *c == code) {
            e.1 = now;
            false
        } else {
            if self.heard.len() >= MAX_HEARD {
                // Drop the oldest code that is not a bound neighbour. Strangers can never bind
                // (binding needs an echo of our own link code), so a flood of their hellos cannot
                // push real neighbours out (discovery review D-2). If all are bound, drop the oldest.
                let victim = self
                    .heard
                    .iter()
                    .position(|(c, _)| self.resolve(now, c).is_none())
                    .unwrap_or(0);
                self.heard.remove(victim);
            }
            self.heard.push_back((code, now));
            true
        };
        // A greeting can echo codes heard through other neighbours. When the transport identifies
        // the arrival link, require its echo. Keep an existing binding when an unattributed
        // greeting echoes it, and use link order only for a new unattributed binding.
        let matched = |link: &LinkState| heard.contains(&echo(&link.code, &code));
        let chosen = match arrived {
            Some(link) => self.links.get(&link).filter(|l| matched(l)).map(|_| link),
            None => match self.resolve(now, &code) {
                Some(link) => matched(&self.links[&link]).then_some(link),
                None => self
                    .links
                    .iter()
                    .find(|(_, l)| matched(l))
                    .map(|(id, _)| *id),
            },
        };
        if let Some(link) = arrived {
            self.judge_echo(now, link, code, heard, outs);
        }
        let (twins, mut greet) = match arrived {
            Some(link) => self.on_twins(now, link, code, heard, outs),
            None => (false, BTreeSet::new()),
        };
        let mut new_neighbour = false;
        if let Some(p) = chosen.map(|p| self.stays(p))
            && (self.bindings.contains_key(&code) || self.bindings.len() < MAX_BINDINGS)
        {
            // An unattributed greeting never went through `on_twins`, so record the
            // neighbour's code on the chosen link here: replies (and the Nearby sign)
            // name the neighbour by it.
            if arrived.is_none()
                && self.nearby_enabled
                && let Some(l) = self.links.get_mut(&p)
                && l.theirs != Some(code)
            {
                l.theirs = Some(code);
                // Greet back at once: the reply now names the neighbour (and can carry
                // the Nearby sign), instead of waiting for the periodic greeting. At
                // most one such extra greeting per link every few seconds, so a
                // neighbour cycling codes cannot force a greeting flood. Only with
                // Nearby enabled (3b): with it off, no `theirs` is recorded here
                // and no extra greeting is sent, exactly as before Nearby.
                if l.greet_back_at
                    .is_none_or(|at| now.saturating_sub(at) >= 3_000)
                {
                    l.greet_back_at = Some(now);
                    greet.insert(p);
                } else if let Some(at) = l.greet_back_at {
                    // Rate-limited: send the greeting as soon as the limit allows,
                    // so the neighbour learns our Nearby sign without waiting for
                    // the next 30 s hello.
                    l.next_hello = l.next_hello.min(at.saturating_add(3_000));
                }
            }
            let known = |b: &Binding| b.link == p && b.expires > now;
            new_neighbour = !self.bindings.get(&code).is_some_and(known);
            self.bindings.insert(
                code,
                Binding {
                    link: p,
                    expires: now + BINDING_TTL_MS,
                    powered,
                },
            );
        }
        if is_new {
            let ids: Vec<LinkId> = self.links.keys().copied().collect();
            for link in ids {
                let ok = self.links.get(&link).is_some_and(|l| {
                    l.last_hello_reply
                        .is_none_or(|t| now.saturating_sub(t) >= 1000)
                });
                if ok {
                    if let Some(l) = self.links.get_mut(&link) {
                        l.last_hello_reply = Some(now);
                    }
                    greet.insert(link);
                } else if let Some(l) = self.links.get_mut(&link) {
                    // Rate-limited: owe this link a hello as soon as the limit allows, rather
                    // than leaving a second new neighbour unbound until the 30 s hello.
                    let allowed = l.last_hello_reply.map_or(now, |t| t + 1000);
                    l.next_hello = l.next_hello.min(allowed);
                }
            }
        }
        for link in greet {
            self.send_hello(now, link, None, outs);
        }
        // After our own hello: a neighbour that has not seen it drops our requests. A second link
        // to a neighbour that we have does not count.
        if new_neighbour && !twins {
            self.search_again(now, outs);
        }
    }

    /// A new neighbour may be the way to a contact, or the contact itself (E-56). Searches that
    /// failed may start again at once. Running ones start again here, because the neighbour does
    /// not know them. A link that comes and goes cannot turn the pauses off.
    fn search_again(&mut self, now: u64, outs: &mut Vec<Output>) {
        self.searched_again.retain(|at| now < at + SEARCH_AGAIN_MS);
        if self.searched_again.len() >= SEARCH_AGAIN_TIMES {
            return;
        }
        self.searched_again.push_back(now);
        self.attempts.clear();
        let mut again = Vec::new();
        for search in self.pending.values_mut().filter(|p| !p.over) {
            search.over = true;
            again.push(search.destination);
        }
        for destination in again {
            self.want(now, destination, outs);
        }
    }

    // ---------- frames ----------

    fn on_frame(&mut self, now: u64, link: Option<LinkId>, frame: Frame, outs: &mut Vec<Output>) {
        if link.is_some_and(|l| !self.links.contains_key(&l)) || frame.validate().is_err() {
            return;
        }
        if let Frame::Hello {
            link: code,
            heard,
            powered,
        } = &frame
        {
            self.on_hello(now, link, *code, heard, *powered, outs);
            return;
        }
        if let Frame::RouteError { label, .. } = &frame
            && link.is_some()
            && let Some((&asked, _)) = self.links.iter().find(|(_, l)| l.question == Some(*label))
        {
            self.answered(now, asked);
            return;
        }
        let Some(from) = self.resolve(now, &frame.sender_code()) else {
            return;
        };
        match frame {
            Frame::Hello { .. } => {}
            Frame::RouteRequest {
                req,
                tag,
                sealed,
                hops_left,
                cost,
                powered_path,
                ..
            } => self.on_request(
                now,
                from,
                req,
                tag,
                sealed,
                hops_left,
                cost,
                powered_path,
                outs,
            ),
            Frame::RouteReply {
                req,
                label,
                cost,
                proof,
                ..
            } => self.on_reply(now, from, req, label, cost, proof, outs),
            Frame::RouteError { label, .. } => self.on_error(from, label, outs),
            Frame::Hop {
                label,
                dir,
                sealed,
                hops_left,
                ..
            } => self.on_hop(now, from, label, dir, sealed, hops_left, outs),
        }
    }

    fn cache_insert(&mut self, now: u64, req: Code, entry: ReqEntry) -> bool {
        if self.cache.len() >= REQUEST_CACHE_CAPACITY {
            self.cache
                .retain(|_, e| now.saturating_sub(e.born) < REQUEST_CACHE_TTL_MS);
        }
        if self.cache.len() >= REQUEST_CACHE_CAPACITY {
            // Full: make room by dropping the oldest entry of the neighbour that holds the most
            // places, so neighbours sending at the allowed rate cannot shut everyone else out
            // (discovery review D-4). That neighbour cannot push out its own entries, and our own
            // requests (no origin) are never dropped.
            let mut held: BTreeMap<LinkId, usize> = BTreeMap::new();
            for e in self.cache.values() {
                if let Some(origin) = e.origin {
                    *held.entry(origin).or_default() += 1;
                }
            }
            let Some(heaviest) = held
                .iter()
                .max_by_key(|(_, count)| **count)
                .map(|(link, _)| *link)
            else {
                return false;
            };
            if entry.origin == Some(heaviest) {
                return false;
            }
            let oldest = self
                .cache
                .iter()
                .filter(|(_, e)| e.origin == Some(heaviest))
                .min_by_key(|(_, e)| e.born)
                .map(|(code, _)| *code);
            match oldest {
                Some(code) => {
                    self.cache.remove(&code);
                }
                None => return false,
            }
        }
        self.cache.insert(req, entry);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn on_request(
        &mut self,
        now: u64,
        from: LinkId,
        req: Code,
        tag: Code,
        sealed: Vec<u8>,
        hops_left: u8,
        cost: u32,
        powered_path: bool,
        outs: &mut Vec<Output>,
    ) {
        if !self.allow_request(now, from) || hops_left == 0 {
            return;
        }
        let arrive_cost = cost.saturating_add(self.link_cost(from));
        let live = self
            .cache
            .get(&req)
            .is_some_and(|e| now.saturating_sub(e.born) < REQUEST_CACHE_TTL_MS);
        if live {
            let e = self.cache.get(&req).expect("checked above");
            if e.own {
                return;
            }
            let mut late = None;
            if e.target {
                if let Some(t) = self.targets.get_mut(&req) {
                    if arrive_cost < t.cost {
                        t.cost = arrive_cost;
                        t.in_link = from;
                    }
                } else if let Some(a) = self.target_answers.get_mut(&req)
                    && now.saturating_sub(a.at) < ANSWERED_TTL_MS
                    && !a.late_answered
                    && arrive_cost < a.cost
                {
                    a.late_answered = true;
                    late = Some(a.requester);
                }
            }
            // A target forwards later copies exactly like a relay (see the target branch below).
            if self.relay {
                let e = self.cache.get(&req).expect("checked above");
                let fwd_cost = self.forward_cost(arrive_cost);
                let better = e.copies.iter().all(|(_, c)| fwd_cost < *c);
                if e.copies.len() < MAX_FORWARDED_COPIES && better {
                    self.forward_request(
                        now,
                        from,
                        req,
                        tag,
                        sealed,
                        hops_left,
                        fwd_cost,
                        powered_path,
                        outs,
                    );
                    if let Some(e) = self.cache.get_mut(&req) {
                        e.copies.push((from, fwd_cost));
                    }
                }
            }
            if let Some(requester) = late {
                self.reply_as_target(now, req, requester, from, arrive_cost, true, outs);
            }
            return;
        }
        let is_target = tag == request_tag(&self.me.public_key(), &req);
        if is_target {
            let fwd_cost = self.forward_cost(arrive_cost);
            let entry = ReqEntry {
                born: now,
                origin: Some(from),
                own: false,
                target: true,
                copies: if self.relay {
                    vec![(from, fwd_cost)]
                } else {
                    Vec::new()
                },
                // No relay labels are ever installed for a request aimed at us.
                installs: MAX_LABELS_PER_REQ,
            };
            if !self.cache_insert(now, req, entry) {
                return;
            }
            // Forward it exactly as a relay forwards any other request, so a neighbour cannot
            // tell from our silence that we are the person sought (discovery review D-1).
            if self.relay {
                self.forward_request(
                    now,
                    from,
                    req,
                    tag,
                    sealed.clone(),
                    hops_left,
                    fwd_cost,
                    powered_path,
                    outs,
                );
            }
            if let Some(requester) = self.check_sealed(&req, &sealed, outs) {
                self.targets.insert(
                    req,
                    TargetPending {
                        requester,
                        in_link: from,
                        cost: arrive_cost,
                        due: now + TARGET_WAIT_MS,
                    },
                );
            }
        } else if self.relay {
            let fwd_cost = self.forward_cost(arrive_cost);
            let entry = ReqEntry {
                born: now,
                origin: Some(from),
                own: false,
                target: false,
                copies: vec![(from, fwd_cost)],
                installs: 0,
            };
            if !self.cache_insert(now, req, entry) {
                return;
            }
            self.forward_request(
                now,
                from,
                req,
                tag,
                sealed,
                hops_left,
                fwd_cost,
                powered_path,
                outs,
            );
        }
    }

    fn forward_cost(&self, arrive_cost: u32) -> u32 {
        if self.powered {
            arrive_cost
        } else {
            arrive_cost.saturating_add(UNPOWERED_RELAY_COST)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_request(
        &mut self,
        now: u64,
        from: LinkId,
        req: Code,
        tag: Code,
        sealed: Vec<u8>,
        hops_left: u8,
        cost: u32,
        powered_path: bool,
        outs: &mut Vec<Output>,
    ) {
        if hops_left <= 1 {
            return;
        }
        let powered_path = powered_path && self.powered;
        for p in self.bound_links(now) {
            if p != from {
                let sealed = sealed.clone();
                self.send(outs, p, |link| Frame::RouteRequest {
                    req,
                    link,
                    tag,
                    sealed,
                    hops_left: hops_left - 1,
                    cost,
                    powered_path,
                });
            }
        }
    }

    /// Open and check a request aimed at us. `None` means silence.
    fn check_sealed(
        &mut self,
        req: &Code,
        sealed: &[u8],
        outs: &mut Vec<Output>,
    ) -> Option<PublicKey> {
        let inner = self.me.open_anonymous(sealed).ok()?;
        if inner.len() < REQUESTER_BYTES + 8 {
            return None;
        }
        // The requester's whole public identity (both keys), validated like any parsed key.
        let key: PublicKey = hex::encode(&inner[..REQUESTER_BYTES]).parse().ok()?;
        let counter = u64::from_be_bytes(
            inner[REQUESTER_BYTES..REQUESTER_BYTES + 8]
                .try_into()
                .ok()?,
        );
        if !self.by_key.contains(&key) {
            return None;
        }
        let plain = self.me.box_from(key, &inner[REQUESTER_BYTES + 8..]).ok()?;
        if plain.as_slice() != auth_plain(req, counter).as_slice() {
            return None;
        }
        let seen = self
            .counters
            .highest_seen
            .get(&key.node_id())
            .copied()
            .unwrap_or(0);
        if counter <= seen {
            return None;
        }
        self.counters.highest_seen.insert(key.node_id(), counter);
        self.counters_unsaved = true;
        outs.push(Output::CountersChanged);
        Some(key)
    }

    fn remember_target_answer(&mut self, now: u64, req: Code, requester: PublicKey, cost: u32) {
        self.target_answers
            .retain(|_, a| now.saturating_sub(a.at) < ANSWERED_TTL_MS);
        self.target_answers.remove(&req);
        while self.target_answers.len() >= MAX_TARGET_ANSWERS {
            let Some(oldest) = self
                .target_answers
                .iter()
                .min_by_key(|(_, a)| a.at)
                .map(|(code, _)| *code)
            else {
                break;
            };
            self.target_answers.remove(&oldest);
        }
        self.target_answers.insert(
            req,
            TargetAnswer {
                requester,
                cost,
                at: now,
                late_answered: false,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn reply_as_target(
        &mut self,
        now: u64,
        req: Code,
        requester: PublicKey,
        in_link: LinkId,
        req_cost: u32,
        late: bool,
        outs: &mut Vec<Output>,
    ) -> bool {
        #[cfg(test)]
        let legacy = self.legacy;
        #[cfg(not(test))]
        let legacy = 0;
        let peer = requester.node_id();
        if !self.links.contains_key(&in_link) || !self.make_room(in_link, Some(peer), outs) {
            return false;
        }
        let label = loop {
            let c = self.rand16();
            if !self.labels.contains_key(&c) {
                break c;
            }
        };
        let Ok(proof) = self
            .me
            .box_to(requester, &proof_plain(&req, &label, req_cost))
        else {
            return false;
        };
        let role = Role::Endpoint {
            link: in_link,
            peer,
            dir: Direction::TowardRequester,
        };
        let mut cost = (
            req_cost.saturating_sub(u32::from(START_COSTS) - 1),
            req_cost,
        );
        // It is most likely the path whose cost we found out ourselves.
        if let Some((before, link, _)) = self.endpoint_route(peer)
            && let Some(known) = self.labels.get(&before).map(|entry| entry.cost)
            && self.link_kind(link) == self.link_kind(in_link)
            && known.0 == known.1
            && (cost.0..=cost.1).contains(&known.0)
        {
            cost = known;
        }
        if legacy == 0 && self.can_keep_route(peer, cost.0, now) {
            self.set_spare_leaving_old_open(peer, label);
            let mut entry = LabelEntry::new(role, now);
            entry.cost = cost;
            self.labels.insert(label, entry);
        } else {
            let old = self
                .endpoint_route(peer)
                .map(|(old_label, old_link, _)| (old_label, old_link));
            // A late answer may be ignored by the requester, and a reply over another link
            // leaves the old route in use by the contact; keep earlier labels open for the idle
            // expiry and the label limits in those cases.
            if (late || old.is_some_and(|(_, old_link)| old_link != in_link))
                && let Some((old_label, _)) = old
            {
                self.routes.insert(peer, label);
                self.set_spare_prefer_heard(peer, old_label);
                let mut entry = LabelEntry::new(role, now);
                entry.cost = cost;
                self.labels.insert(label, entry);
            } else {
                self.install_path(now, peer, label, role, cost);
            }
        }
        self.send(outs, in_link, |link| Frame::RouteReply {
            req,
            link,
            label,
            cost: req_cost,
            proof,
        });
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn on_reply(
        &mut self,
        now: u64,
        from: LinkId,
        req: Code,
        label: Code,
        cost: u32,
        proof: Vec<u8>,
        outs: &mut Vec<Output>,
    ) {
        if let Some(p) = self.pending.get(&req) {
            let (dest, start, counter, answered) = (p.destination, p.start, p.counter, p.answered);
            let Some(&target) = self.by_id.get(&dest) else {
                return;
            };
            let ok = self
                .route_identity(dest)
                .box_from(target, &proof)
                .is_ok_and(|plain| plain.as_slice() == proof_plain(&req, &label, cost).as_slice());
            if !ok || self.labels.contains_key(&label) {
                return;
            }
            let cost = cost.saturating_sub(start);
            #[cfg(test)]
            let legacy = self.legacy;
            #[cfg(not(test))]
            let legacy = 0;
            if let Some(first) = answered {
                let role = Role::Endpoint {
                    link: from,
                    peer: dest,
                    dir: Direction::TowardTarget,
                };
                if first.second_taken || first.superseded || cost >= first.cost {
                    if !self.make_room(from, Some(dest), outs) {
                        self.send(outs, from, |link| Frame::RouteError { link, label });
                        return;
                    }
                    // Not taken as the route, but the contact may send on this fresh label.
                    let mut entry = LabelEntry::new(role, now);
                    entry.cost = (cost, cost);
                    self.labels.insert(label, entry);
                    return;
                }
                let keep_route = legacy != 26 && self.can_keep_route(dest, cost, now);
                if !self.make_room(from, Some(dest), outs) {
                    self.send(outs, from, |link| Frame::RouteError { link, label });
                    return;
                }
                if let Some(p) = self.pending.get_mut(&req)
                    && let Some(a) = p.answered.as_mut()
                {
                    a.second_taken = true;
                }
                if keep_route {
                    self.set_spare_leaving_old_open(dest, label);
                } else {
                    self.routes.insert(dest, label);
                    self.set_spare_leaving_old_open(dest, first.label);
                }
                let mut entry = LabelEntry::new(role, now);
                entry.cost = (cost, cost);
                self.labels.insert(label, entry);
                if !keep_route {
                    let a = self.attempts.entry(dest).or_default();
                    *a = Attempt::default();
                    outs.push(Output::RouteFound { destination: dest });
                }
                return;
            }
            let keep_route = legacy != 26 && self.can_keep_route(dest, cost, now);
            if !self.make_room(from, Some(dest), outs) {
                self.send(outs, from, |link| Frame::RouteError { link, label });
                return;
            }
            let keep_old_answer = (legacy != 26)
                .then(|| {
                    self.endpoint_route(dest).and_then(|(old_label, _, dir)| {
                        let entry = self.labels.get(&old_label)?;
                        (dir == Direction::TowardRequester && entry.heard_at.is_none())
                            .then_some(old_label)
                    })
                })
                .flatten();
            // The contact has left the labels of its earlier answers. Keep answered requests for
            // 30 s for at most one strictly cheaper second answer; a newer answer supersedes
            // earlier ones.
            self.pending.retain(|&k, p| {
                if k == req || p.destination != dest || p.counter > counter {
                    return true;
                }
                p.answered.is_some()
            });
            for p in self
                .pending
                .values_mut()
                .filter(|p| p.destination == dest && p.counter < counter && p.answered.is_some())
            {
                if let Some(a) = p.answered.as_mut() {
                    a.superseded = true;
                }
            }
            if let Some(p) = self.pending.get_mut(&req) {
                p.over = true;
                p.answered = Some(AnsweredRequest {
                    cost,
                    at: now,
                    label,
                    second_taken: false,
                    superseded: false,
                });
            }
            let role = Role::Endpoint {
                link: from,
                peer: dest,
                dir: Direction::TowardTarget,
            };
            if keep_route {
                self.set_spare_leaving_old_open(dest, label);
                let mut entry = LabelEntry::new(role, now);
                entry.cost = (cost, cost);
                #[cfg(test)]
                if legacy == 27 {
                    entry.heard_at = Some(now);
                }
                self.labels.insert(label, entry);
            } else if let Some(old_label) = keep_old_answer {
                self.routes.insert(dest, label);
                if let Some(gone) = self.spares.insert(dest, old_label) {
                    self.labels.remove(&gone);
                }
                let mut entry = LabelEntry::new(role, now);
                entry.cost = (cost, cost);
                self.labels.insert(label, entry);
            } else {
                self.install_path(now, dest, label, role, (cost, cost));
            }
            let a = self.attempts.entry(dest).or_default();
            *a = Attempt::default();
            outs.push(Output::RouteFound { destination: dest });
            return;
        }
        if !self.relay {
            return;
        }
        let Some(e) = self.cache.get(&req) else {
            return;
        };
        if e.own
            || e.target
            || e.installs >= MAX_LABELS_PER_REQ
            || now.saturating_sub(e.born) >= REQUEST_CACHE_TTL_MS
        {
            return;
        }
        let Some(&(toward_requester, _)) = e
            .copies
            .iter()
            .filter(|(l, _)| *l != from)
            .min_by_key(|(_, c)| *c)
        else {
            return;
        };
        if self.labels.contains_key(&label) || !self.make_room(from, None, outs) {
            return;
        }
        if let Some(e) = self.cache.get_mut(&req) {
            e.installs += 1;
        }
        self.labels.insert(
            label,
            LabelEntry::new(
                Role::Relay {
                    toward_target: from,
                    toward_requester,
                },
                now,
            ),
        );
        self.send(outs, toward_requester, |link| Frame::RouteReply {
            req,
            link,
            label,
            cost,
            proof,
        });
    }

    fn on_error(&mut self, from: LinkId, label: Code, outs: &mut Vec<Output>) {
        let valid = match self.labels.get(&label).map(|l| &l.role) {
            Some(Role::Relay {
                toward_target,
                toward_requester,
            }) => from == *toward_target || from == *toward_requester,
            Some(Role::Endpoint { link, .. }) => from == *link,
            None => false,
        };
        if valid {
            self.drop_label(label, Some(from), outs);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_hop(
        &mut self,
        now: u64,
        from: LinkId,
        label: Code,
        dir: Direction,
        sealed: Vec<u8>,
        hops_left: Option<u8>,
        outs: &mut Vec<Output>,
    ) {
        if sealed.is_empty() || sealed.len() > MAX_SEALED_HOP_BYTES {
            return;
        }
        let Some(entry) = self.labels.get_mut(&label) else {
            if self.allow_unknown_label_error(now, from) {
                self.send(outs, from, |link| Frame::RouteError { link, label });
            }
            return;
        };
        match entry.role {
            Role::Relay {
                toward_target,
                toward_requester,
            } => {
                let (expect_from, forward_to) = match dir {
                    Direction::TowardTarget => (toward_requester, toward_target),
                    Direction::TowardRequester => (toward_target, toward_requester),
                };
                if !self.relay || from != expect_from || hops_left == Some(0) {
                    return;
                }
                if !entry.hops[dir as usize].take(now, HOP_RATE_PER_SEC, HOP_BURST) {
                    self.hops_rate_limited += 1;
                    return;
                }
                entry.record_hop(now);
                self.send(outs, forward_to, |link| Frame::Hop {
                    link,
                    label,
                    dir,
                    hops_left: hops_left.map(|hops| hops - 1),
                    sealed,
                });
            }
            Role::Endpoint {
                link,
                dir: ours,
                peer,
            } => {
                let incoming_ok = dir != ours && from == link;
                if !incoming_ok {
                    return;
                }
                // Before the box is opened: opening costs a key exchange.
                if !entry.hops[dir as usize].take(now, HOP_RATE_PER_SEC, HOP_BURST) {
                    self.hops_rate_limited += 1;
                    return;
                }
                let identity = if ours == Direction::TowardTarget {
                    self.route_identities
                        .get(&peer)
                        .map_or(&self.me, |identity| identity)
                } else {
                    &self.me
                };
                let Ok(plain) = identity.open_anonymous(&sealed) else {
                    return;
                };
                if let Some(left) = hops_left {
                    let Some((&max_hops, bytes)) = plain
                        .strip_prefix(DATAGRAM_PURPOSE)
                        .and_then(|body| body.split_first())
                    else {
                        return;
                    };
                    if !bytes.is_empty() && max_hops <= crate::DEFAULT_HOPS && left < max_hops {
                        let spare_link = entry.neighbour();
                        entry.record_hop(now);
                        entry.heard_at = Some(now);
                        self.follow_peer_label(peer, label, spare_link);
                        outs.push(Output::DeliverDatagram {
                            source: peer,
                            bytes: bytes.to_vec(),
                            hops_used: max_hops - left,
                        });
                    }
                    return;
                }
                let Some(body) = plain.strip_prefix(HOP_PURPOSE) else {
                    return;
                };
                let Ok(envelope) = serde_json::from_slice::<Envelope>(body) else {
                    return;
                };
                if envelope.validate().is_ok() && envelope.destination == self.id {
                    let spare_link = entry.neighbour();
                    entry.record_hop(now);
                    entry.heard_at = Some(now);
                    self.follow_peer_label(peer, label, spare_link);
                    outs.push(Output::Deliver { envelope });
                }
            }
        }
    }

    // ---------- local actions ----------

    fn want(&mut self, now: u64, destination: NodeId, outs: &mut Vec<Output>) {
        if self.by_id.contains_key(&destination) && self.endpoint_route(destination).is_some() {
            outs.push(Output::RouteFound { destination });
            return;
        }
        self.search(now, destination, outs);
    }

    /// Ask the neighbours for a path, also when there is one already.
    fn search(&mut self, now: u64, destination: NodeId, outs: &mut Vec<Output>) {
        let Some(&target) = self.by_id.get(&destination) else {
            outs.push(Output::RouteFailed { destination });
            return;
        };
        let attempt = self.attempts.entry(destination).or_default();
        if attempt.inflight.is_some() {
            return;
        }
        if now < attempt.next_ok {
            outs.push(Output::RouteFailed { destination });
            return;
        }
        let links = self.bound_links(now);
        if links.is_empty() {
            self.fail_discovery(now, destination, outs);
            return;
        }
        let saved = self
            .counters
            .outgoing
            .get(&destination)
            .copied()
            .unwrap_or(0);
        let counter = self
            .counters_used
            .get(&destination)
            .copied()
            .unwrap_or(saved)
            + 1;
        let req = self.rand16();
        let sealed = (|| -> Result<Vec<u8>, Error> {
            let identity = self.route_identity(destination);
            let mut inner = identity.public_key().to_bytes().to_vec();
            inner.extend(counter.to_be_bytes());
            inner.extend(identity.box_to(target, &auth_plain(&req, counter))?);
            crypto::seal_anonymous(target, &inner)
        })();
        let Ok(sealed) = sealed else {
            self.fail_discovery(now, destination, outs);
            return;
        };
        let entry = ReqEntry {
            born: now,
            origin: None,
            own: true,
            target: false,
            copies: Vec::new(),
            installs: MAX_LABELS_PER_REQ,
        };
        if !self.cache_insert(now, req, entry) {
            self.fail_discovery(now, destination, outs);
            return;
        }
        self.counters_used.insert(destination, counter);
        if counter > saved {
            self.counters
                .outgoing
                .insert(destination, counter + COUNTER_STEP - 1);
            self.counters_unsaved = true;
        }
        if self.counters_unsaved {
            // The node saves this before it sends the request; if it cannot, it drops the
            // request, and the next search asks again.
            outs.push(Output::CountersChanged);
        }
        self.attempts.entry(destination).or_default().inflight = Some(req);
        let hops_left = 6 + self.rand_below(3);
        let cost = u32::from(self.rand_below(START_COSTS));
        self.pending.insert(
            req,
            Pending {
                destination,
                asked: now,
                over: false,
                counter,
                start: cost,
                answered: None,
            },
        );
        let tag = request_tag(&target, &req);
        let powered_path = self.powered;
        for p in links {
            let sealed = sealed.clone();
            self.send(outs, p, |link| Frame::RouteRequest {
                req,
                link,
                tag,
                sealed,
                hops_left,
                cost,
                powered_path,
            });
        }
    }

    fn send_envelope(
        &mut self,
        now: u64,
        destination: NodeId,
        envelope: Envelope,
        outs: &mut Vec<Output>,
    ) {
        let Some((label, link, dir)) = self.endpoint_route(destination) else {
            outs.push(Output::NoRoute { destination });
            return;
        };
        let sealed = self.by_id.get(&destination).and_then(|key| {
            let mut plain = HOP_PURPOSE.to_vec();
            plain.extend(serde_json::to_vec(&envelope).ok()?);
            crypto::seal_anonymous(*key, &plain).ok()
        });
        let Some(sealed) = sealed else {
            outs.push(Output::NoRoute { destination });
            return;
        };
        if let Some(l) = self.labels.get_mut(&label) {
            l.record_hop(now);
        }
        self.send(outs, link, |code| Frame::Hop {
            link: code,
            label,
            dir,
            hops_left: None,
            sealed,
        });
    }

    fn send_datagram(
        &mut self,
        now: u64,
        destination: NodeId,
        bytes: Vec<u8>,
        max_hops: u8,
        outs: &mut Vec<Output>,
    ) {
        let route = self
            .endpoint_route(destination)
            .zip(self.by_id.get(&destination).copied());
        let Some(((label, link, dir), key)) = route else {
            outs.push(Output::NoRoute { destination });
            return;
        };
        if !(1..=crate::DEFAULT_HOPS).contains(&max_hops)
            || bytes.is_empty()
            || DATAGRAM_PURPOSE.len() + 1 + bytes.len() + 48 > MAX_SEALED_HOP_BYTES
        {
            return;
        }
        let mut plain = DATAGRAM_PURPOSE.to_vec();
        plain.push(max_hops);
        plain.extend(bytes);
        let Ok(sealed) = crypto::seal_anonymous(key, &plain) else {
            return;
        };
        if let Some(entry) = self.labels.get_mut(&label) {
            entry.record_hop(now);
        }
        self.send(outs, link, |code| Frame::Hop {
            link: code,
            label,
            dir,
            hops_left: Some(max_hops - 1),
            sealed,
        });
    }

    fn forward_failed(&mut self, link: LinkId, frame: Frame, outs: &mut Vec<Output>) {
        if let Frame::Hop { label, .. } = frame {
            self.drop_label(label, Some(link), outs);
            // A relay still owes the other side an error; `drop_label` skipped
            // only the failed link, so nothing more to do here.
        }
    }
}

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
