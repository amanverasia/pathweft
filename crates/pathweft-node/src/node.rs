pub(crate) mod internet;
pub(crate) mod internet_offer;
pub(crate) mod internet_pacing;
use crate::apps::{AppOperation, AppPass, AppRequest, Grant, Registry};
use crate::blocks::BlockList;
use crate::feednet::{self, FeedRuntime, FeedsConfig};
use crate::inbox::{Acceptance, Inbox, ReceiptSlot, Scope, ShareFull};
use crate::internet::service::RouteAnswer;
use crate::mailbox::advertisements::{Advertisements, Status as AdvertisementStatus};
use crate::mailbox::{
    self, Deposit, DropTarget, MailboxConfig, MailboxRelay, MailboxRoute, PickupConfig,
};
use crate::outbox::{self, DeliveryState, Failure, Outbox};
use crate::protected::{
    AdapterEnded, AdapterHello, AdapterNeighbour, AdapterRole, AdapterTransport,
    BLE_HANDSHAKE_TIMEOUT, DuplexOutcome, LINK_BULK_SEND_QUEUE, LINK_LOW_SEND_QUEUE,
    LINK_SEND_QUEUE, LaneReceivers, LinkClass, LinkContext, LinkPool, OutboundHandle, PoolKey,
    ProtectedStream, TCP_HANDSHAKE_TIMEOUT, run_duplex_link,
};
use crate::sessions::{
    ContactGuard, FirstFlight, Label, MAX_SESSIONS, PEER_SILENT_AFTER, PendingCreated,
    RECEIPT_SEND_LIMIT, ReceiveKind, Received, ResetApplied, ResetVerdict, RestartEntry,
    SessionError, SessionStore, UndecryptableReason, UnsentToken, reset_verdict,
};
use crate::{EventSink, ReplyTarget, Request, Response, storage, wire};
use anyhow::{Context, Result, anyhow, bail, ensure};
use internet::internet_origin;
use pathweft_core::{
    Action, AppChannel, ContactMailbox, DropReason, Envelope, Error as CoreError, FORMAT, Identity,
    Inner, NodeId, Origin, Payload, PublicKey, ResetReason, Router, check_inner_id,
    discovery::{
        CounterState, Discovery, Frame, Handshake, Input, LinkId, LinkKind, NetworkFrame, Output,
        SodiumRandom, parse_network_frame,
    },
    pair::{PWP1_MAGIC, Pwp1Frame},
    random_secret,
    ratchet::{self, Header, Init},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, OpenOptions},
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::{Notify, mpsc, oneshot},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval, sleep, timeout, timeout_at},
};
use uuid::Uuid;

mod group_adapter;
mod groupmsg;
mod groupnet;
mod invitations;
pub(crate) mod items;
pub(crate) mod items_store_in;
pub(crate) mod items_store_out;
pub(crate) mod lan;
mod long_text;
mod nearby;
mod nearby_ask;
mod network_view;
pub(crate) mod page_visits;
pub(crate) mod pages;
pub(crate) mod pair;
pub(crate) mod personal_chat;
mod reactions;
mod scoped;
mod scoped_routes;
pub(crate) mod store_slot;
// delivery check (D-94)
#[path = "check.rs"]
pub(crate) mod check;
// iroh trial (D-97): direct-check rules without iroh; remove with direct_check.rs.
#[path = "direct_check.rs"]
pub(crate) mod direct_check;

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(200);
const MAX_NETWORK_HANDLERS: usize = 32;
const MAX_CONTROL_HANDLERS: usize = 32;
const MAX_APP_HANDLERS: usize = 8;
/// Pause after a listener's `accept()` fails for lack of resources (for example, too many
/// open files), so the loop does not spin while handlers finish and release descriptors.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);
const MAX_PENDING: usize = 64;
pub(crate) const MAX_CONTACTS: usize = 256;
/// Entries in one page of the drop-off list (`mailbox_drops`).
const DROPS_PAGE: usize = 64;
const MAX_DISCOVERY_LINKS: usize = 16;
const DISCOVERY_TICK: Duration = Duration::from_millis(250);
/// How often Nearby cleans up when discovery, which otherwise ticks it, is off.
const NEARBY_ALONE_TICK: Duration = Duration::from_secs(60);
const DISCOVERY_STATE_LIMIT: usize = 256 * 1024;
const MAX_DISCOVERY_STEPS: usize = 16;
/// E-43: a new protected link or a changed usable route bypasses the activity cooldown for a
/// pinned contact at most this often (memory only, keyed by contact).
///
/// Review follow-up: keep sequential reconnects from forcing a resend on every new binding.
const CONTROL_NEW_LINK_BYPASS_MS: u64 = 60_000;
/// E-56: a path to a contact that was just found ends the pauses of what waits for them, but not
/// more often than this. A path that keeps breaking does not turn the pauses off.
const REACHED_AGAIN_MS: u64 = 5_000;
/// E-56: how many contacts a new neighbour is asked about at once, those who have waited longest
/// first. Less than `MAX_DISCOVERY_STEPS`; the others are searched for at their next planned try.
const SEARCH_WAITING_CONTACTS: usize = 8;
/// A Hello lives as long as any outbox entry can (24 hours).
const HELLO_TTL_MS: u64 = outbox::MAX_TTL_MS;
/// At most this many Hello entries are live in the outbox at once.
const HELLO_MAX_LIVE: usize = 8;
/// A Hello is never queued when fewer than this many outbox slots would remain free afterwards.
const HELLO_RESERVE_SLOTS: usize = 16;
/// Group copies never use the last this-many outbox slots (owner decision D-23, 5 December 2026):
/// the forward-secrecy hellos' own reserve plus the same number again for the owner's messages.
/// With only `HELLO_RESERVE_SLOTS` left free, a hello (which needs more than that many free
/// slots) could not be queued.
const GROUP_RESERVE_SLOTS: usize = 2 * HELLO_RESERVE_SLOTS;
/// An unacknowledged key is queued again (same key, new envelope) after this long without a
/// live entry.
const HELLO_REQUEUE_MS: u64 = 60 * 60 * 1000;
const HELLO_TICK: Duration = Duration::from_secs(60);
const APP_EXPIRY_TICK: Duration = Duration::from_secs(60);
/// A live Hello may be preempted only after it has been queued this long (the outbox's receipt
/// wait), so a reachable contact's Hello that is about to complete is not dropped.
const HELLO_PREEMPT_MIN_AGE_MS: u64 = 10_000;
/// E-123: a live Hello that has gone this long without a receipt is treated as stale/evictable
/// even if the contact appears to have a nearby path, so unresponsive contacts cannot hold offer
/// slots for 24 hours.
const HELLO_STALE_MS: u64 = 3 * 60 * 1000;
/// A `SessionReset` lives as long as any outbox entry can (24 hours).
const RESET_TTL_MS: u64 = outbox::MAX_TTL_MS;
/// At most this many reset entries are live in the outbox at once.
const RESET_MAX_LIVE: usize = 16;
/// A reset is never queued when fewer than this many outbox slots would remain free afterwards.
const RESET_RESERVE_SLOTS: usize = 16;
/// At most one reset per (contact, failed ratchet key) in this time (memory only).
const RESET_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Bound of the in-memory reset rate-limit table.
const RESET_MEMORY: usize = 1024;
/// The least time between two pending-session confirmations for one contact (memory only).
const PENDING_CONFIRM_INTERVAL: Duration = Duration::from_secs(3);
/// How long leaving a mailbox may spend removing its labels at the relay (S-25).
const MAILBOX_LEAVE_DEADLINE: Duration = Duration::from_secs(10);
/// Rolling window and per-contact caps for accepted restarts and automatic re-encryption starts.
const RESTART_ACCEPT_WINDOW: Duration = Duration::from_secs(60 * 60);
const RESTART_ACCEPT_LIMIT: usize = 4;
const REENCRYPT_START_WINDOW: Duration = Duration::from_secs(60 * 60);
const REENCRYPT_START_LIMIT: usize = 4;

/// An app's inbox reply: its entries and how many of its messages expired since the node started
/// (E-15; kept in memory, so a restart loses the count).
fn app_inbox_reply(inbox: &Inbox, scope: Scope<'_>) -> Value {
    let expired = match scope {
        Scope::App { channel, .. } => inbox.expired_count(channel),
        Scope::Owner(_) => 0,
    };
    json!({"entries": inbox.entries(scope), "expired": expired})
}

fn default_listen() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}
fn default_relay() -> bool {
    true
}
fn default_powered() -> bool {
    true
}
/// E-42: forward secrecy and discovery are on unless the config says `false`.
fn default_true() -> bool {
    true
}

/// The owner's own send refused because the contact is blocked. A typed error so the app paths can
/// tell it from every other failure and answer as for a contact outside the grant.
#[derive(Debug)]
struct ContactBlocked;

impl std::fmt::Display for ContactBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this contact is blocked; unblock them before sending")
    }
}

impl std::error::Error for ContactBlocked {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub name: String,
    pub identity: PathBuf,
    pub control_socket: PathBuf,
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    #[serde(default = "default_relay")]
    pub relay: bool,
    #[serde(default)]
    pub contacts: Vec<PublicKey>,
    #[serde(default)]
    pub routes: Vec<Route>,
    /// Opt-in discovery links (neighbour addresses). A non-empty list turns discovery on.
    #[serde(default)]
    pub links: Vec<DiscoveryLink>,
    /// Turn discovery on even with no static links; links then arrive with `link_up`.
    #[serde(default)]
    pub discovery: bool,
    /// Whether this node is on mains power (a discovery path-cost hint).
    #[serde(default = "default_powered")]
    pub powered: bool,
    /// Explicitly enable offline storage on a loopback prototype relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<MailboxConfig>,
    /// Check one pinned relay automatically with a separate private mailbox identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pickup: Option<PickupConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_route: Option<MailboxRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mailbox_route_contacts: Vec<PublicKey>,
    /// Announcement feed storage and exchange. Off unless configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeds: Option<FeedsConfig>,
    /// Experimental forward secrecy (docs/forward-secrecy-spec.md). On when the field is absent
    /// (E-42); an explicit `false` is kept. Always written, so a saved `false` is never lost.
    #[serde(default = "default_true")]
    pub forward_secrecy: bool,
    /// Contacts for which strict restart approval is required from startup (fail-closed D14,
    /// unioned with the node's durable `strict_contacts.json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strict_contacts: Vec<NodeId>,
    /// Prove this node's Identity v2 key during link handshakes (explicit infrastructure relay mode).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public_relay: bool,
    /// Private 0600 Unix socket where local raw-pipe BLE adapters attach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_socket: Option<PathBuf>,
    /// The Nearby public channel (docs/nearby-design.md). One switch for the whole feature:
    /// off by default, so with it off no greeting carries the Nearby sign and no Nearby
    /// frame is ever sent. The main agent turns it on for a release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nearby: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryLinkKind {
    Lan,
    DirectWifi,
    Ble,
    Other,
}
impl From<DiscoveryLinkKind> for LinkKind {
    fn from(kind: DiscoveryLinkKind) -> Self {
        match kind {
            DiscoveryLinkKind::Lan => Self::Lan,
            DiscoveryLinkKind::DirectWifi => Self::DirectWifi,
            DiscoveryLinkKind::Ble => Self::Ble,
            DiscoveryLinkKind::Other => Self::Other,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryLink {
    pub address: SocketAddr,
    pub kind: DiscoveryLinkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_peer: Option<PublicKey>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub destination: NodeId,
    pub via: SocketAddr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_peer: Option<PublicKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RouteHop {
    via: SocketAddr,
    expected_peer: Option<PublicKey>,
    /// Set only for an ephemeral, contact-confirmed direct group hop, never in the router.
    adapter_id: Option<u64>,
}

#[derive(Default)]
struct Counters {
    forwarded: AtomicU64,
    delivered: AtomicU64,
    rejected: AtomicU64,
    duplicates: AtomicU64,
    receipts: AtomicU64,
    ignored_receipts: AtomicU64,
    connect_retries: AtomicU64,
    /// Hellos received while forward secrecy is off (acknowledged, otherwise ignored).
    hello_ignored: AtomicU64,
    hello_refused: AtomicU64,
    skipped_keys_expired: AtomicU64,
    /// E-15: messages refused because their app's inbox share was full, and app messages
    /// deleted 7 days after they arrived.
    app_share_refused: AtomicU64,
    app_messages_expired: AtomicU64,
    /// E-14: incoming messages dropped because the sender is in the personal block list.
    blocked_dropped: AtomicU64,
    hello_received: AtomicU64,
    /// Forward-secrecy text messages (slice 3a): sent and accepted, `Secure` messages a node with
    /// the switch off ignored, ones that could not be decrypted, plain messages that arrived after
    /// a `Secure` one from the same contact, and refusals at 950 sends since the last receive.
    secure_sent: AtomicU64,
    secure_received: AtomicU64,
    secure_ignored: AtomicU64,
    undecryptable: AtomicU64,
    plain_after_secure: AtomicU64,
    session_full: AtomicU64,
    /// Slice 3b: `Secure` receipts minted and applied, receipt requests minted, stored receipts
    /// sent again, receipts and requests that fell back to plain (800 sends since the last
    /// receive), unsent direct sends that gave their message number back.
    secure_receipts_sent: AtomicU64,
    secure_receipts_received: AtomicU64,
    secure_requests_sent: AtomicU64,
    receipts_resent: AtomicU64,
    receipts_plain: AtomicU64,
    sends_rolled_back: AtomicU64,
    /// Slice 4a: resets queued by this node (we could not read the peer), resets received, resets
    /// that matched none of our sending keys (or arrived at a node with the switch off), resets
    /// not queued (rate limit, cap, no room), stragglers and stale live-chain messages that did
    /// NOT cause a reset, sessions marked dead by a matching reset, messages re-encrypted onto a
    /// new session and re-encryptions that failed for good.
    resets_sent: AtomicU64,
    resets_received: AtomicU64,
    resets_ignored: AtomicU64,
    resets_suppressed: AtomicU64,
    stragglers_ignored: AtomicU64,
    stale_ignored: AtomicU64,
    sessions_lost: AtomicU64,
    messages_reencrypted: AtomicU64,
    reencrypt_failed: AtomicU64,
    /// Slice 4b-1: pending restart sessions created, promoted on proof, deferred by accept budget,
    /// expired after 7 days, and automatic re-encryption session starts deferred by the start cap.
    restarts_pending: AtomicU64,
    restarts_promoted: AtomicU64,
    restarts_deferred: AtomicU64,
    restarts_expired: AtomicU64,
    reencrypt_deferred: AtomicU64,
    /// Slice 4b-2: `Inner::SessionAck` messages minted/sent and received.
    session_acks_sent: AtomicU64,
    session_acks_received: AtomicU64,
}
struct Pending {
    recipient: NodeId,
    own_text: bool,
    reply: oneshot::Sender<Uuid>,
}
// A send can be cancelled at any await point, including during shutdown.
// Keep cleanup in Drop so every exit path releases the pending-send slot.
struct PendingSend<'a> {
    id: Uuid,
    pending: &'a Mutex<HashMap<Uuid, Pending>>,
}
impl Drop for PendingSend<'_> {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.id);
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterFile {
    version: u8,
    owner: NodeId,
    counters: CounterState,
}

/// What a batch of discovery outputs asked of the node.
#[derive(Default)]
struct Summary {
    found: Vec<NodeId>,
    failed: Vec<NodeId>,
    no_route: bool,
    deliver: Vec<Envelope>,
    datagrams: Vec<(NodeId, Vec<u8>, u8)>,
    sent_datagram: bool,
}

/// The reply candidate a payload carries, if any (step R4). The gate in
/// `prepare_text`/`prepare_secure` decides whether it is sealed; the sender's own link is
/// saved from the candidate either way.
fn reply_candidate_of(payload: &Payload) -> Option<pathweft_core::ReplyRef> {
    match payload {
        Payload::Text { reply, .. } => *reply,
        _ => None,
    }
}

/// A payload with any reply candidate left out (step R4 plain side).
fn strip_reply_candidate(payload: Payload) -> Payload {
    match payload {
        Payload::Text {
            text, sent_at_ms, ..
        } => Payload::Text {
            text,
            reply: None,
            sent_at_ms,
        },
        other => other,
    }
}

/// A text envelope ready to send (see `State::prepare_text`).
struct PreparedText {
    packet: Envelope,
    /// The plain payload to keep sealed at rest beside a `Secure` envelope in the outbox, so a
    /// later slice can re-encrypt it; `None` for a plain envelope.
    inner: Option<Payload>,
    /// The sealed envelope carries a reply link.
    linked: bool,
    /// How the session this send started was keyed; `None` when it started none.
    started: Option<FirstFlight>,
    /// Gives the message number back if the send fails before any byte was written (only a direct
    /// send uses it); `None` for a plain envelope.
    unsent: Option<UnsentToken>,
    /// For a queued `Secure` envelope, the contact's lock. The caller keeps it until the entry
    /// is saved so a reset or promotion cannot miss the entry when re-encrypting the outbox.
    /// Direct sends and plain envelopes return without the lock.
    guard: Option<ContactGuard>,
}

/// Who asks for a group operation on behalf of an app. The channel always comes from the grant,
/// never from the request.
enum GroupCaller {
    /// A desktop pass. The node keeps this grant and checks it again when a change commits.
    Pass(AppPass),
    /// An app of a platform host that keeps its own grants (Android). The host checks the grant
    /// right before the call and again before it answers. `own_chat` is the host's own chat
    /// (Android's built-in chat), never another app (D-56).
    Host {
        channel: AppChannel,
        contacts: Vec<NodeId>,
        own_chat: bool,
    },
}

/// Where a prepared text goes, so everything foreseeable is checked before the ratchet advances.
enum Destination {
    /// A direct send: no outbox entry.
    Direct,
    /// A queued entry with this lifetime and optional mailbox deposit.
    Outbox {
        ttl_ms: u64,
        target: Option<(MailboxRelay, Uuid)>,
    },
    /// An app-queued entry with up to 7-day lifetime. The channel is checked against the D-16
    /// outbox caps before anything is encrypted.
    AppOutbox { ttl_ms: u64, channel: AppChannel },
}

/// What accepting a `Secure` message came to, for the caller's receipt and relay acknowledgement.
enum SecureOutcome {
    /// Committed, or already known: the relay copy may be acknowledged; then answer with the
    /// receipt of message `answer` when it is `Some` on the answer record for `via` (not for a
    /// message the owner forgot, and never for a receipt), and send a `SessionAck` if `ack_due`
    /// names an initiator record that just became established.
    Done {
        answer: Option<Uuid>,
        group: Option<NodeId>,
        /// The membership answer taken under the session lock already decided this
        /// answer is a stored group receipt (a duplicate or a receipt request): the
        /// caller sends it as one without asking again.
        group_receipt: bool,
        /// delivery check (D-94): the message was handled by the check module; send its
        /// receipt (over internet too) and then forget it from the inbox.
        check_receipt: bool,
        via: Option<u32>,
        ack_due: Option<u32>,
    },
    /// A valid restart first flight was deferred (rate limit or capacity): do not acknowledge a
    /// relay copy and send no receipt.
    Deferred,
    /// A valid restart first flight for a strict contact was held awaiting approval: do not
    /// acknowledge a relay copy and send no receipt.
    RestartRequested,
    /// `ack`: a relay copy of it may be released (it can never decrypt, and any reset it called
    /// for is queued or already queued); false when the reset could not be queued (cap, no room,
    /// a failure) and releasing the copy would lose it silently.
    Undecryptable { ack: bool },
    /// Nothing stored, nothing sent: the switch is off, or the message was refused before the
    /// session commit (a blocked contact, a refused replacement key, a group not held yet).
    Ignored,
    /// A ratcheted group-message copy, receipt or receipt query was committed. `answer` is the
    /// (group, delivery ID) a receipt is due for, from the held store (E-7 step 3a).
    GroupMessage {
        answer: Option<(NodeId, Uuid)>,
        via: Option<u32>,
        ack_due: Option<u32>,
    },
    /// A ratcheted catch-up frame was committed; `reply` is sent after the commit, and
    /// `ack_due` still sends a owed SessionAck.
    CatchUp {
        reply: Option<Box<groupmsg::DeferredCatchupReply>>,
        ack_due: Option<u32>,
    },
    /// An internet-setup offer (D-95) was handled; send our descriptor back
    /// once when `send_answer` (never for an answer, never receipted).
    InternetOffer {
        send_answer: bool,
        ack_due: Option<u32>,
    },
    /// An item offer was committed (step P4); handle it with no session lock held.
    ItemOffer {
        offer: Box<items::ItemOfferMsg>,
        ack_due: Option<u32>,
    },
    /// An item want was committed (step P4), handled like `ItemOffer`.
    ItemWant {
        want: items::ItemWantMsg,
        ack_due: Option<u32>,
    },
    /// A page-key claim was committed; accepted only after the commit from the
    /// pinned, unblocked contact whose NodeId equals the claim's identity.
    PageClaim {
        claim: Box<pathweft_core::PageClaim>,
        shelf: pathweft_core::PageShelf,
        ack_due: Option<u32>,
    },
    /// A page visit ask was committed; answered only after the commit by a pinned, unblocked
    /// contact (never receipted).
    PageAsk {
        label: Option<pathweft_core::PageLabel>,
        have: Option<u64>,
        ahead: bool,
        over_internet: bool,
        ack_due: Option<u32>,
    },
}

/// What happened to the reset an undecryptable message called for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetOutcome {
    Queued,
    /// A reset for this (contact, key) was queued within the last 10 minutes.
    Deduplicated,
    Suppressed,
}

/// Which way an authenticated sender's format version differs from [`FORMAT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FormatNote {
    Older,
    Newer,
}

impl FormatNote {
    fn name(self) -> &'static str {
        match self {
            FormatNote::Older => "older",
            FormatNote::Newer => "newer",
        }
    }
}

/// What a committed `Secure` message was.
enum Body {
    /// A text (or app text): its INNER id, which is the message id (the outer envelope id is
    /// transport only), its content when it is shown now, and the sender's time of sending.
    Text {
        id: Uuid,
        text: Option<(String, Option<AppChannel>)>,
        sent_at_ms: Option<u64>,
    },
    /// A delivery confirmation, already applied (before the session commit).
    Receipt,
    /// A question about the message with this id. `group` is the decision taken under
    /// the session lock: the id names a stored group receipt and (over the internet)
    /// the membership answer allowed it.
    Request {
        message_id: Uuid,
        group: bool,
    },
    /// A payload-free `SessionAck` (never stored, never receipted; may have promoted a pending).
    SessionAck,
    /// A kind this step does not handle yet (group reaction): committed with the session, then
    /// ignored — no receipt, no event, nothing saved.
    Ignored,
    /// A personal reaction (step R5): applied (or confirmed-and-ignored) before the commit;
    /// `receipt` confirms it when the save landed, `changed` says the extras changed.
    Reaction {
        receipt: Option<Uuid>,
        changed: bool,
    },
    Group {
        group: NodeId,
        answer: Option<Uuid>,
    },
    ContactMailbox(Option<Uuid>),
    GroupMessage {
        answer: Option<(NodeId, Uuid)>,
    },
    CatchUp {
        reply: Option<Box<groupmsg::DeferredCatchupReply>>,
    },
    InternetOffer {
        send_answer: bool,
    },
    /// An item offer (step P4): carried out and handled only after the session
    /// commit, so no store call happens under the session lock.
    ItemOffer {
        offer: Box<items::ItemOfferMsg>,
    },
    /// An item want (step P4), handled like `ItemOffer` above.
    ItemWant {
        want: items::ItemWantMsg,
    },
    /// A page-key claim, handled only after the session commit (never receipted).
    PageClaim {
        claim: Box<pathweft_core::PageClaim>,
        shelf: pathweft_core::PageShelf,
    },
    /// A page visit ask, handled only after the session commit (never receipted).
    PageAsk {
        label: Option<pathweft_core::PageLabel>,
        have: Option<u64>,
        ahead: bool,
        over_internet: bool,
    },
}

/// What goes on the wire as the answer to a message that is due a receipt.
enum Reply {
    /// A receipt minted just now (and stored): send this very envelope.
    Fresh(Box<Envelope>),
    /// A receipt minted earlier: send the stored envelope unchanged, inside a `Redelivery`
    /// wrapper (a fresh outer id, so the local and relay duplicate filters do not stop it).
    Stored(Box<Envelope>),
    /// The ordinary plain receipt.
    Plain,
    Nothing,
}

/// What the inbox said about a `Secure` text that decrypted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// A new message (or a text that is not a message at all).
    No,
    /// The owner forgot this message: neither shown nor receipted.
    Forgotten,
    /// The inbox already holds this inner id from this source (an earlier delivery, or the
    /// original and a re-encryption of it): no second record, the stored receipt is sent again.
    Duplicate,
}

/// The result of the guarded part of a `Secure` receive.
enum SecureStep {
    Blocked,
    GroupReplacementRefused,
    /// A direct membership batch for a group this node does not hold (yet): dropped with nothing
    /// committed, so the same sealed copy can be read again once the group is held (E-64).
    GroupNotHeld,
    /// A direct membership batch refused by an hourly limit: dropped with nothing committed, so
    /// the same sealed copy can be read again once the limit allows it (E-65).
    GroupLimited,
    IgnoredMailboxCopy,
    /// Authenticated content carried another format version: dropped with nothing changed.
    FormatMismatch,
    /// The label was consumed before: nothing was decrypted. `answer` is the id of the retained
    /// message that carries the label (its receipt is sent again), if the inbox still holds it;
    /// `via` is the session record whose `seen_labels` owns the label, if still present.
    Duplicate {
        answer: Option<Uuid>,
        /// Decided once, under the lock: `answer` is a stored group receipt.
        group: bool,
        via: Option<u32>,
    },
    Deferred {
        reason: &'static str,
    },
    RestartRequested {
        duplicate: bool,
        first_flight: FirstFlight,
    },
    Undecryptable(UndecryptableReason, ResetVerdict),
    Committed {
        body: Body,
        seen: Seen,
        via: u32,
        started: Option<FirstFlight>,
        pending_created: Option<PendingCreated>,
        promoted: Option<RestartEntry>,
        unconfirmed: bool,
        ack_due_session: Option<u32>,
        replacement: bool,
    },
}

enum PreparedStream {
    Protected(OutboundHandle),
}

struct Prepared {
    link: LinkId,
    frame: Frame,
    stream: PreparedStream,
    addr: String,
}
enum Opened {
    NoRoute,
    ConnectFailed,
    Ready(Box<Prepared>),
}

#[derive(Clone)]
enum DiscoveryTarget {
    Tcp {
        address: SocketAddr,
        expected_peer: Option<PublicKey>,
    },
    Adapter {
        slot: String,
        link_id: u64,
    },
}

impl DiscoveryTarget {
    fn label(&self) -> String {
        match self {
            Self::Tcp { address, .. } => address.to_string(),
            Self::Adapter { slot, .. } => slot.clone(),
        }
    }
}

/// A dialled connection knows the listening address. An accepted one knows only the peer IP.
#[derive(Clone, Copy)]
pub(crate) enum DiscoveryTcpArrival {
    Dialled(SocketAddr),
    Accepted(std::net::IpAddr),
}

/// What one run of the state machine asks for.
#[derive(Default)]
struct Stepped {
    outputs: Vec<Output>,
    sending: Vec<Sending>,
    new_neighbour: bool,
    /// Discovery links a frame was queued on in this step (for Nearby PrivateActivity).
    sent_links: Vec<LinkId>,
}

type SentFuture = std::pin::Pin<Box<dyn Future<Output = bool> + Send>>;

/// A frame on its way to a neighbour. `sent` tells whether it got there.
struct Sending {
    link: LinkId,
    frame: Frame,
    label: String,
    sent: SentFuture,
}

#[derive(Clone)]
struct DiscoveryLinkEntry {
    id: LinkId,
    kind: DiscoveryLinkKind,
    transport: Option<AdapterTransport>,
    target: DiscoveryTarget,
    /// Listed because its neighbour was heard on the local network (E-18), so it goes when the
    /// neighbour or the network goes. A `link_up` for the same address takes it over.
    lan_dial: Option<Arc<lan::Dial>>,
}

struct DiscoveryRuntime {
    engine: Mutex<Discovery>,
    links: Mutex<Vec<DiscoveryLinkEntry>>,
    next_link: std::sync::atomic::AtomicU32,
    /// Neighbours on the local network (E-18).
    lan: lan::Lan,
    /// For each adapter slot whose neighbour had more than one Bluetooth link: all those links
    /// (E-40). A row stays when its link ends, until the slot is used again, so that the adapter
    /// can ask about it.
    same_neighbour: Mutex<HashMap<String, Vec<LinkId>>>,
    path: PathBuf,
    owner: NodeId,
    /// Woken whenever a route is found, fails or is invalidated.
    changed: Notify,
    started: std::time::Instant,
    /// Tests only: milliseconds that the engine's clock is ahead.
    #[cfg(test)]
    skew: std::sync::atomic::AtomicU64,
    /// Tests only: turn off the local multi-process demo exception.
    #[cfg(test)]
    local_demo_off: std::sync::atomic::AtomicBool,
}

impl DiscoveryRuntime {
    fn open(
        config: &Config,
        identity: &Identity,
        contacts: impl IntoIterator<Item = PublicKey>,
    ) -> Result<Self> {
        let owner = identity.id();
        let path = storage::state_path(&config.control_socket, ".discovery.json")?;
        storage::discard_private_temporary(&path, owner, DISCOVERY_STATE_LIMIT)?;
        let counters =
            match storage::read_private_json::<CounterFile>(&path, DISCOVERY_STATE_LIMIT)? {
                Some(file) => {
                    ensure!(
                        file.version == storage::version::DISCOVERY,
                        "unsupported discovery state version"
                    );
                    ensure!(file.owner == owner, "{}", storage::OLDER_IDENTITY);
                    file.counters
                }
                None => CounterState::default(),
            };
        let mut engine = Discovery::new(
            identity,
            contacts,
            config.relay,
            config.powered,
            counters,
            Box::new(SodiumRandom),
        )?;
        engine.set_nearby_enabled(config.nearby);
        for &key in &config.mailbox_route_contacts {
            engine.add_contact(key);
        }
        if let Some(route) = &config.mailbox_route {
            let alias = storage::load_identity(&route.identity)?;
            ensure!(
                alias.id() != owner && alias.public_key() != route.relay_key,
                "mailbox discovery requires a distinct route identity"
            );
            engine.set_route_identity(route.relay_key, alias);
        }
        Ok(Self {
            engine: Mutex::new(engine),
            links: Mutex::new(
                config
                    .links
                    .iter()
                    .enumerate()
                    .map(|(i, link)| DiscoveryLinkEntry {
                        id: LinkId(i as u32),
                        kind: link.kind,
                        transport: None,
                        target: DiscoveryTarget::Tcp {
                            address: link.address,
                            expected_peer: link.expected_peer,
                        },
                        lan_dial: None,
                    })
                    .collect(),
            ),
            next_link: std::sync::atomic::AtomicU32::new(config.links.len() as u32),
            lan: lan::Lan::new(),
            same_neighbour: Mutex::default(),
            path,
            owner,
            changed: Notify::new(),
            started: std::time::Instant::now(),
            #[cfg(test)]
            skew: Default::default(),
            #[cfg(test)]
            local_demo_off: Default::default(),
        })
    }

    fn now(&self) -> u64 {
        let now = self.started.elapsed().as_millis() as u64;
        #[cfg(test)]
        let now = now + self.skew.load(Ordering::Relaxed);
        now
    }

    fn link_entry(&self, link: LinkId) -> Option<DiscoveryLinkEntry> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.id == link)
            .cloned()
    }

    fn link_transport(&self, link: LinkId) -> Option<AdapterTransport> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.id == link)
            .and_then(|entry| entry.transport)
    }

    fn target(&self, link: LinkId) -> Option<(DiscoveryTarget, String)> {
        let target = self.link_entry(link)?.target;
        let label = target.label();
        Some((target, label))
    }

    fn tcp_arrival(&self, from: DiscoveryTcpArrival) -> Option<LinkId> {
        let links = self.links.lock().unwrap();
        let mut matches = links.iter().filter(|entry| match entry.target {
            DiscoveryTarget::Tcp { address, .. } => match from {
                DiscoveryTcpArrival::Dialled(target) => address == target,
                DiscoveryTcpArrival::Accepted(ip) => {
                    address.ip().to_canonical() == ip.to_canonical()
                }
            },
            DiscoveryTarget::Adapter { .. } => false,
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first.id)
    }

    // A local multi-process demo has several ports on the same loopback IP.
    // Permit its legacy echo matching only inside a loopback-only topology.
    fn local_demo(&self, from: DiscoveryTcpArrival) -> bool {
        #[cfg(test)]
        if self.local_demo_off.load(Ordering::Relaxed) {
            return false;
        }
        let DiscoveryTcpArrival::Accepted(ip) = from else {
            return false;
        };
        let links = self.links.lock().unwrap();
        ip.is_loopback() && links.len() > 1 && links.iter().all(|entry| {
            matches!(entry.target, DiscoveryTarget::Tcp { address, .. } if address.ip() == ip)
        })
    }

    // Keep the same lock order as note_same_neighbour. A group may outlive its oldest link.
    #[allow(clippy::type_complexity)]
    fn map_open_links(&self) -> Vec<(LinkId, LinkKind, Option<AdapterTransport>, Option<LinkId>)> {
        let open = self.links.lock().unwrap();
        let rows = self.same_neighbour.lock().unwrap();
        let kinds: HashMap<_, _> = open.iter().map(|e| (e.id, e.kind)).collect();
        open.iter()
            .map(|entry| {
                let kind = LinkKind::from(entry.kind);
                let transport = entry.transport.filter(|_| kind == LinkKind::DirectWifi);
                let same = rows
                    .values()
                    .filter(|group| group.contains(&entry.id))
                    .flatten()
                    .copied()
                    .filter(|id| *id < entry.id && kinds.get(id) == Some(&entry.kind))
                    .min();
                (entry.id, kind, transport, same)
            })
            .collect()
    }

    fn note_same_neighbour(&self, links: &[LinkId]) {
        let open = self.links.lock().unwrap();
        let mut rows = self.same_neighbour.lock().unwrap();
        // A row without any open link has nothing to tell any more.
        let is_open = |link: &LinkId| open.iter().any(|entry| entry.id == *link);
        rows.retain(|_, links| links.iter().any(is_open));
        for entry in open.iter().filter(|entry| links.contains(&entry.id)) {
            if let DiscoveryTarget::Adapter { slot, .. } = &entry.target {
                rows.insert(slot.clone(), links.to_vec());
            }
        }
    }

    /// The slot of another open link to the neighbour that `slot` has or had, if there is one.
    fn also_on(&self, slot: &str) -> Option<String> {
        let open = self.links.lock().unwrap();
        let rows = self.same_neighbour.lock().unwrap();
        let mut others = rows.get(slot)?.iter().filter_map(|link| {
            let entry = open.iter().find(|entry| entry.id == *link)?;
            match &entry.target {
                DiscoveryTarget::Adapter { slot: other, .. } if other != slot => Some(other),
                _ => None,
            }
        });
        others.next().cloned()
    }

    fn persist(&self, counters: &CounterState) -> Result<()> {
        let bytes = serde_json::to_vec(&CounterFile {
            version: storage::version::DISCOVERY,
            owner: self.owner,
            counters: counters.clone(),
        })?;
        storage::write_private_state(&self.path, self.owner, &bytes, DISCOVERY_STATE_LIMIT)
    }
}

fn mark_written(written: Option<&AtomicBool>) {
    if let Some(written) = written {
        written.store(true, Ordering::SeqCst);
    }
}

type ResetKey = (NodeId, Option<NodeId>, [u8; 32]);

struct SentReset {
    at: std::time::Instant,
    awaiting_ack: Option<Uuid>,
}

/// Why a learned drop-off target cannot be used (E-37). The codes are owner-only and documented in
/// docs/contact-mailbox-spec.md.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropUnavailableReason {
    Blocked,
    PinNeeded,
    ReceiveOrderingLost,
    ManualOnly,
    ManualOverride,
    ManualClearPaused,
    Withdrawn,
    RouteNeeded,
    AddressNotDirect,
}

impl DropUnavailableReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::PinNeeded => "pin_needed",
            Self::ReceiveOrderingLost => "receive_ordering_lost",
            Self::ManualOnly => "manual_only",
            Self::ManualOverride => "manual_override",
            Self::ManualClearPaused => "manual_clear_paused",
            Self::Withdrawn => "withdrawn",
            Self::RouteNeeded => "route_needed",
            Self::AddressNotDirect => "address_not_direct",
        }
    }
}

/// One consistent read of everything that decides the effective drop-off target and why a learned
/// target is unusable. Both `effective_drop` and `mailbox_drop_status` use this resolution so a
/// concurrent update cannot make the reply contradict itself.
struct DropResolution {
    source: &'static str,
    state: &'static str,
    target: Option<DropTarget>,
    saved_target: Option<DropTarget>,
    reason: Option<DropUnavailableReason>,
    outbound: Option<AdvertisementStatus>,
    receive_ordering_lost: bool,
    send_ordering_lost: bool,
}

impl DropResolution {
    fn target_only(target: Option<DropTarget>) -> Self {
        Self {
            source: "unset",
            state: "",
            target,
            saved_target: None,
            reason: None,
            outbound: None,
            receive_ordering_lost: false,
            send_ordering_lost: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropQuery {
    /// The send path only needs the effective target and skips status-only reads.
    Target,
    /// The owner status reply needs the target, reason, state and outbound result.
    Status,
}

/// Fields copied from the drop store and advertisements while both locks are held.
struct DropInputs {
    blocked: bool,
    pinned: bool,
    source: &'static str,
    saved_target: Option<DropTarget>,
    receive_ordering_lost: bool,
    has_learned_target: bool,
    send_ordering_lost: bool,
    contact_manual_only: bool,
    outbound: Option<AdvertisementStatus>,
}

struct DropDecision {
    target: Option<DropTarget>,
    reason: Option<DropUnavailableReason>,
    state: &'static str,
}

enum LearnedDrop {
    Usable(DropTarget),
    Unusable(DropUnavailableReason),
}

/// The learned-target dial policy, shared by the target and reason decisions. A configured route
/// whose key matches is usable; otherwise a missing address needs a route first, then an
/// ordinary direct address.
fn decide_learned_drop(candidate: DropTarget, route_key: Option<PublicKey>) -> LearnedDrop {
    if route_key == Some(candidate.relay.public_key) {
        let mut target = candidate;
        target.relay.address = None;
        LearnedDrop::Usable(target)
    } else if candidate.relay.address.is_none() {
        LearnedDrop::Unusable(DropUnavailableReason::RouteNeeded)
    } else if !candidate
        .relay
        .address
        .is_some_and(|addr| mailbox::drops::automatic_address(addr.ip()))
    {
        LearnedDrop::Unusable(DropUnavailableReason::AddressNotDirect)
    } else {
        LearnedDrop::Usable(candidate)
    }
}

/// Resolve the target, owner-only reason and status from copied inputs. `full_status` skips the
/// status-only reason and state work for the send path.
fn decide_drop(
    inputs: &DropInputs,
    route_key: Option<PublicKey>,
    full_status: bool,
) -> DropDecision {
    let learned = if inputs.source == "learned" && !inputs.contact_manual_only {
        inputs
            .saved_target
            .map(|candidate| decide_learned_drop(candidate, route_key))
    } else {
        None
    };
    let target = if inputs.blocked || !inputs.pinned {
        None
    } else if let Some(candidate) = inputs.saved_target {
        if inputs.source == "learned" {
            if inputs.contact_manual_only {
                None
            } else {
                match learned {
                    Some(LearnedDrop::Usable(target)) => Some(target),
                    _ => None,
                }
            }
        } else {
            Some(candidate)
        }
    } else {
        None
    };
    if !full_status {
        return DropDecision {
            target,
            reason: None,
            state: "",
        };
    }
    let reason = if inputs.blocked {
        Some(DropUnavailableReason::Blocked)
    } else if !inputs.pinned {
        Some(DropUnavailableReason::PinNeeded)
    } else if inputs.receive_ordering_lost {
        Some(DropUnavailableReason::ReceiveOrderingLost)
    } else if inputs.contact_manual_only {
        Some(DropUnavailableReason::ManualOnly)
    } else {
        match inputs.source {
            "manual" => inputs
                .has_learned_target
                .then_some(DropUnavailableReason::ManualOverride),
            "suppressed" => Some(DropUnavailableReason::ManualClearPaused),
            "withdrawn" => Some(DropUnavailableReason::Withdrawn),
            "learned" => match learned {
                Some(LearnedDrop::Unusable(reason)) => Some(reason),
                _ => None,
            },
            _ => None,
        }
    };
    let state = if inputs.blocked {
        "blocked"
    } else if !inputs.pinned {
        "pin_needed"
    } else if inputs.send_ordering_lost
        || inputs.contact_manual_only
        || inputs.receive_ordering_lost
    {
        "manual_only"
    } else if inputs.source == "learned" && target.is_none() {
        "route_or_approval_needed"
    } else {
        inputs.source
    };
    DropDecision {
        target,
        reason,
        state,
    }
}

/// At most two first-flight texts may be on one live BLE link at once (per link, so
/// contacts behind the same third phone share its two places).
const BLE_MAX_INFLIGHT_PER_LINK: usize = 2;

struct BleFlight {
    envelope_id: Uuid,
    message_id: Uuid,
    destination: NodeId,
    link_id: u64,
    seq: u64,
    wait_start_ms: u64,
}

#[derive(Clone, Copy)]
struct QueriedRoute {
    destination: NodeId,
    label: pathweft_core::discovery::Code,
    link: LinkId,
}

#[derive(Default)]
struct BleFlightTracker {
    next_seq: u64,
    flights: Vec<BleFlight>,
    queried_routes: HashMap<Uuid, QueriedRoute>,
    last_route_resend_ms: HashMap<Uuid, u64>,
}

struct BleOutboxSchedule {
    inflight_per_link: HashMap<u64, usize>,
    wait_starts: HashMap<Uuid, u64>,
    dest_ble_link: HashMap<NodeId, u64>,
    broken_link_queues: HashSet<outbox::BleQueueKey>,
}

impl BleOutboxSchedule {
    fn hold_queued(&self, entry: &outbox::Entry) -> bool {
        entry.state == DeliveryState::Queued
            && self
                .dest_ble_link
                .get(&entry.packet.destination)
                .is_some_and(|link_id| {
                    (self.inflight_per_link.get(link_id).copied().unwrap_or(0)
                        >= BLE_MAX_INFLIGHT_PER_LINK)
                        || self.broken_link_queues.contains(&entry.queue_key())
                })
    }

    fn receipt_wait_start(&self, entry: &outbox::Entry) -> u64 {
        entry
            .last_attempt_ms()
            .unwrap_or(0)
            .max(self.wait_starts.get(&entry.packet.id).copied().unwrap_or(0))
    }
}

pub(crate) struct State {
    name: String,
    identity: Arc<Identity>,
    control_socket: PathBuf,
    groups: crate::groups::Groups,
    invitations: invitations::Invitations,
    group_network: groupnet::Network,
    /// Live delivery of group messages between pinned contacts (E-7 step 3a).
    groupmsg: groupmsg::Runtime,
    /// Owner routes for group-only peers, and the counters of the group-only exchange.
    scoped_routes: Arc<scoped_routes::ScopedRoutes>,
    scoped_live: scoped::ScopedLive,
    scoped_sent: AtomicU64,
    scoped_received: AtomicU64,
    scoped_proofs: AtomicU64,
    listen: SocketAddr,
    public_relay: bool,
    links: Arc<LinkPool>,
    router: Mutex<Router<RouteHop>>,
    /// Pinned endpoint keys by node ID. Writable only through `add_contact`, which never replaces a key.
    contacts: Arc<RwLock<HashMap<NodeId, PublicKey>>>,
    /// Persistent personal block list (`<control_socket>.blocks.json`).
    blocks: Mutex<BlockList>,
    pub(crate) pending_group_replies:
        Mutex<std::collections::VecDeque<([u8; 32], internet::Reply)>>,
    pub(crate) group_publication: tokio::sync::Notify,
    /// 5B (A2): one-shot internet sends (group summaries), memory only.
    internet_sends: Mutex<std::collections::VecDeque<internet::InternetSend>>,
    /// Test only: hold all internet membership traffic (copy-only tests keep exact counts).
    #[cfg(test)]
    pub(crate) hold_internet_membership: AtomicBool,
    /// Test only: the contact's session lock is held by `secure_step`.
    #[cfg(test)]
    pub(crate) membership_locked: AtomicBool,
    /// Test only: answer Unknown before the session lock, Allowed after it.
    #[cfg(test)]
    pub(crate) stale_membership_before_lock: AtomicBool,
    /// Test only: answer Refused once the session lock is held.
    #[cfg(test)]
    pub(crate) revoked_after_lock: AtomicBool,
    /// Test only: answer Unknown once the plaintext filter has run for a log
    /// receipt (`receipt_filter_ran`), however the lock is held.
    #[cfg(test)]
    pub(crate) stale_membership_after_filter: AtomicBool,
    #[cfg(test)]
    pub(crate) receipt_filter_ran: AtomicBool,
    /// 5B-2 (A5): saved summary pacing and the per-pair cap, plus the reachable set.
    internet_pacing: Mutex<internet_pacing::PacingState>,
    /// A7: hold internet summary starts (the live relay check counts only copies and receipts).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) hold_internet_starts: AtomicBool,
    group_endpoint: Mutex<std::sync::Weak<crate::internet::endpoint::Endpoint>>,
    internet_store: Mutex<Option<crate::internet::transport_store::TransportStore>>,
    // Take before writing contacts. Explicit adds transfer ownership to the owner.
    internet_only: Mutex<HashSet<NodeId>>,
    advertisements: Mutex<Advertisements>,
    /// Where each contact's mail is left when they cannot be reached directly (mapping M2).
    drops: Mutex<mailbox::drops::DropStore>,
    pending: Mutex<HashMap<Uuid, Pending>>,
    outbox: Mutex<Outbox>,
    inbox: Mutex<Inbox>,
    /// delivery check (D-94)
    check: Arc<check::CheckState>,
    /// iroh trial (D-97): direct-check state; remove with direct_check.rs.
    direct: Arc<direct_check::DirectState>,
    /// One personal conversation is deleted at a time (E-49).
    chat_deletion: Mutex<()>,
    /// Per-chat reply links, reactions and unconfirmed sends (0.3.23 step R3). A damaged
    /// chat file opens empty inside it and never stops the node.
    chat_extras: Arc<crate::chat_extras::ChatExtras>,
    /// The last format version note from an authenticated sender, in memory only: older or newer
    /// than [`FORMAT`]. Equal content clears it.
    format_notes: Mutex<HashMap<NodeId, FormatNote>>,
    /// The item store (photos and later kinds, steps P3/P4): rows and files live on its
    /// own blocking storage thread; this handle is only ever called async or off-thread.
    pub(super) items: Arc<crate::items::ItemStore>,
    /// Sender-side piece keys sealed by this module (the store keeps its own sealed
    /// copies for its thread; offers need the plaintext key from here).
    pub(super) item_keys: Arc<items::ItemKeys>,
    /// Transfer pacing and serving state, memory only (node/items.rs).
    pub(super) items_rt: Mutex<items::ItemRuntime>,
    /// Wakes the item transfer tick (a want arrived, a piece was written, a send saved).
    pub(super) items_wake: Arc<Notify>,
    /// The PAGES store (docs/pages-design.md): sealed page files, counters, claims, blocks.
    pub(super) pages: Arc<crate::pages::PageStore>,
    /// Page event pacing and claims sent per node start (node/pages.rs).
    pub(super) pages_rt: Arc<Mutex<pages::PagesRuntime>>,
    /// One loading-ahead pass at a time (node/page_visits.rs).
    page_ahead_lock: tokio::sync::Mutex<()>,
    /// One pending loading-ahead retry for the whole node (node/page_visits.rs).
    page_ahead_again: std::sync::Mutex<page_visits::PageAheadAgain>,
    /// Wakes the loading-ahead retry timer early (session ready, clock advance, stop).
    page_ahead_again_wake: Arc<tokio::sync::Notify>,
    /// Tests only: live loading-ahead retry timer tasks and their high-water mark.
    #[cfg(test)]
    page_ahead_timer_live: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    page_ahead_timer_max_live: Arc<std::sync::atomic::AtomicUsize>,
    /// Owner command `page_network`: this phone is on Wi-Fi that is not metered (used when the
    /// direct-check facts are absent, as below Android 12). Memory only; false until told.
    page_unmetered_wifi: AtomicBool,
    /// Weak self handle so `pages_changed` can spawn its coalescing loop from
    /// methods that only have `&self`.
    pages_self: std::sync::OnceLock<std::sync::Weak<State>>,
    /// Stored-copy receiving state (node/items_store_in.rs), memory only.
    pub(crate) store_in: Arc<Mutex<items_store_in::StoreIn>>,
    /// Stored-copy sending state (node/items_store_out.rs), memory only.
    pub(crate) store_out: Arc<Mutex<items_store_out::StoreOut>>,
    /// The one shared store HTTPS transfer slot (sending and receiving).
    pub(crate) store_slot: Arc<store_slot::StoreSlot>,
    /// Owner reaction intents waiting out their 2 s of rest (step R5): (emoji, generation)
    /// per (contact, message). Memory only; a restart drops an unsent intent.
    reaction_intents: Mutex<HashMap<(NodeId, Uuid), (u8, u64)>>,
    /// Reaction send times in the last minute (step R5 sender limit, 30 a minute in total).
    reaction_out_times: Mutex<std::collections::VecDeque<u64>>,
    /// Reaction arrival times per sender (step R5 receiver limit, 60 an hour per person).
    reaction_in_times: Mutex<HashMap<NodeId, std::collections::VecDeque<u64>>>,
    /// The reaction debounce in milliseconds (2 s; tests lower it).
    reaction_debounce_ms: AtomicU64,
    apps: Option<Arc<Mutex<Registry>>>,
    // Desktop queue holds this from authentication through save, revoke through cancellation.
    app_queue_lock: tokio::sync::Mutex<()>,
    outbox_wake: Notify,
    ble_flights: Mutex<BleFlightTracker>,
    counters: Counters,
    events: EventSink,
    discovery: Option<DiscoveryRuntime>,
    mailbox: Option<Mutex<mailbox::store::Store>>,
    mailbox_client: Mutex<mailbox::client::ClientStore>,
    pickup: Mutex<Option<PickupRuntime>>,
    pickup_wake: Notify,
    /// Wakes the worker that removes revoked mailbox labels at the relay (E-14 follow-up).
    label_removal_wake: Notify,
    /// One label-removal pass at a time (the inline attempt of a block and the worker).
    label_removal_lock: tokio::sync::Mutex<()>,
    /// The pickup came from the settings file (`pickup`), not from a redeemed invite.
    pickup_from_settings: bool,
    /// The mailbox key file the settings' discovery route uses, if any (never deleted on leave).
    mailbox_route_identity: Option<PathBuf>,
    /// Redeem and leave run one at a time, so a redemption in flight cannot undo a leave.
    mailbox_ops: tokio::sync::Mutex<()>,
    pub(crate) mailbox_network: mailbox::routed::Network,
    mailbox_route_key: Option<PublicKey>,
    mailbox_route_contacts: RwLock<HashSet<NodeId>>,
    feeds: Option<Arc<FeedRuntime>>,
    /// Nearby public channel state; `None` unless the `nearby` switch is on.
    nearby: Option<Arc<nearby::NearbyRuntime>>,
    /// E-121 local pairing state and shared invite ledger (`<control>.pair-*.json`).
    pair: pair::PairRuntime,
    /// The Nearby state file, also used while Nearby is off.
    nearby_file: PathBuf,
    /// Host UTC offset override for Nearby day keys (B9); `i32::MIN` = unset, fall
    /// back to the delivery check's reported offset.
    utc_offset: std::sync::atomic::AtomicI32,
    /// Present only when the `forward_secrecy` switch is on.
    sessions: Option<SessionStore>,
    disabled_session_store: Option<SessionStore>,
    /// Wakes the hello driver (a contact was added, a receipt arrived).
    hello_wake: Notify,
    /// Sessions (contact, record id) for which `receipts_plain` was already reported.
    plain_notified: Mutex<HashSet<(NodeId, u32)>>,
    /// Sessions (contact, record id) for which `peer_silent` was already reported in this run.
    peer_silent_notified: Mutex<HashSet<(NodeId, u32)>>,
    /// Minimum age of a live Hello before another contact may preempt it (tests lower it).
    hello_preempt_min_age_ms: AtomicU64,
    /// Age after which an unconfirmed live Hello is no longer protected as in reach (tests lower it).
    hello_stale_ms: AtomicU64,
    /// Contacts who had an offer of a hello key since this start, or for whom one was still waiting.
    hello_offered: Mutex<HashSet<NodeId>>,
    /// Contacts whose live Hello was preempted before going stale; only if discovery genuinely
    /// reaches them (`contacts_reached`) do they move into `hello_reached_bypass` (E-123).
    hello_preempted: Mutex<HashSet<NodeId>>,
    /// Preempted contacts that were genuinely reached again by discovery and may bypass
    /// `HELLO_REQUEUE_MS` once (E-123). Never populated for dead static routes or offline internet.
    hello_reached_bypass: Mutex<HashSet<NodeId>>,
    /// Resets sent in the last 10 minutes, keyed by peer, scope and failed ratchet key.
    reset_sent: Mutex<HashMap<ResetKey, SentReset>>,
    /// The last pending-session confirmation sent to each contact, for its rate limit.
    pending_confirmations: Mutex<HashMap<NodeId, std::time::Instant>>,
    /// Accepted restart first flights per contact in the last rolling hour (max 4, memory only).
    restart_accepted: Mutex<HashMap<NodeId, VecDeque<std::time::Instant>>>,
    /// App channels already reported full (E-15), so a sender's retries do not repeat the event.
    share_full_reported: Mutex<HashSet<AppChannel>>,
    /// Last `restart_deferred` event emitted per contact (at most one per contact per hour).
    restart_deferred_notified: Mutex<HashMap<NodeId, std::time::Instant>>,
    /// Automatic re-encryption-driven session starts per contact in the last rolling hour (max 4).
    reencrypt_starts: Mutex<HashMap<NodeId, VecDeque<std::time::Instant>>>,
    /// E-43: last activity-triggered group control resend and last authenticated link per pinned
    /// contact. Memory only; not saved.
    contact_activity: Mutex<HashMap<NodeId, ContactActivity>>,
    /// What a screen about the network shows (D-56).
    view: network_view::NetworkView,
    /// Tests only: moves the monotonic clock of reset/restart/re-encrypt limiters forward (ms).
    reset_skew_ms: AtomicU64,
    /// Tests only: moves the wall clock seen by session operations forward (milliseconds).
    session_skew_ms: AtomicU64,
    /// Tests only: moves the wall clock seen by page operations forward (milliseconds).
    #[cfg(test)]
    page_skew_ms: AtomicU64,
    /// Tests only: loading ahead is on unless a test turns it off.
    #[cfg(test)]
    page_ahead_enabled: AtomicBool,
    /// Tests only: loading-ahead passes spawned and not finished yet.
    #[cfg(test)]
    page_ahead_pending: AtomicUsize,
    /// Tests only: wakes when the last loading-ahead pass finishes.
    #[cfg(test)]
    page_ahead_idle: tokio::sync::Notify,
    /// Tests (and Android bridge tests): loading-ahead passes spawned for all contacts.
    #[cfg(any(test, feature = "test-support"))]
    page_ahead_all_spawns: AtomicUsize,
    /// Tests only: the next `SessionAck` is minted but its one transmit is dropped (a lost ack).
    #[cfg(test)]
    drop_next_session_ack: std::sync::atomic::AtomicBool,
    /// Tests only: make the node stop with an error at one step of a send or receive, the way a
    /// crash would (everything durable stays, everything in memory is dropped).
    #[cfg(test)]
    crash: Mutex<Option<CrashPoint>>,
    /// Tests only: the next queued text stops after it was encrypted and before its outbox entry is
    /// saved, signals the first `Notify` and waits for the second (see `pause_before_outbox_save`).
    #[cfg(test)]
    queue_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Tests only: the next mailbox deposit stops after its entry was marked in flight and before
    /// the connection is made, and the next label issued for a contact stops after the relay
    /// answered and before the map is written (`pause_before_mailbox_deposit`).
    #[cfg(test)]
    mailbox_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Tests only: when set, the outbox worker stops at the start of its next pass, signals the
    /// first `Notify` and waits for the second (`pause_outbox_worker`).
    #[cfg(test)]
    outbox_worker_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Tests only: a group copy that was just sealed stops before its write, signals the first
    /// `Notify` and waits for the second (`pause_after_group_seal`).
    #[cfg(test)]
    group_seal_pause: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// Tests only: how long (ms) the NEXT receipt answer waits before it is sent, standing in for
    /// a machine too busy to answer at once (E-32). It is used once; zero means no wait.
    #[cfg(test)]
    reply_delay_ms: AtomicU64,
}

/// The steps of a `Secure` send and receive at which a test can simulate a crash.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CrashPoint {
    /// Sending: after the advanced session was saved, before the outbox entry.
    AfterEncrypt,
    /// Receiving: after the decrypt, before the message is saved in the inbox.
    BeforeInboxSave,
    /// Receiving: after the inbox save, before the session commit.
    AfterInboxSave,
    /// Receiving: group work was evaluated, before the ratchet commit.
    BeforeSessionCommit,
    /// Receiving: the session saved but the consumed hello key not yet deleted.
    BeforeHelloDeletion,
    /// Receiving: after the commit, before the receipt is answered.
    BeforeReceipt,
    /// Receiving: the receipt was minted and the session saved, its bytes not yet stored.
    AfterReceiptMint,
    /// Receiving: the receipt bytes are stored in the inbox, not yet sent.
    AfterReceiptStore,
    /// Sender of the text: a Secure receipt confirmed the delivery, the session not yet committed.
    AfterReceiptConfirm,
    AfterMailboxStatus,
    /// Recovery: the Secure receipt request was minted (session saved), not yet stored in the
    /// outbox entry.
    AfterQueryMint,
    /// Re-encryption: the entry's new message was encrypted (new session saved), the outbox not
    /// yet rewritten.
    AfterReencryptEncrypt,
    /// Re-encryption: one entry was rewritten, the next not yet.
    AfterReencryptEntry,
    /// Promotion: after the promotion commit, before re-encrypting the old session's orphans.
    AfterPromotionBeforeReencrypt,
    /// Promotion: after the promotion commit (and re-encryption), before `session_restarted`.
    AfterPromotionBeforeEvent,
    /// SessionAck: after establishing commit set `ack_due`, before minting the ack (driver heals).
    BeforeSessionAckMint,
    /// SessionAck: after minting the ack and clearing `ack_due`, before sending it.
    AfterSessionAckMint,
}

/// E-43: activity-triggered group control resends for one pinned contact (memory only).
#[derive(Default)]
struct ContactActivity {
    /// Last activity, new-link or usable-route trigger, on the outbox wall clock.
    last_trigger_ms: Option<u64>,
    /// Last new-link or changed-route bypass, keyed by contact so it survives link turnover.
    last_bypass_ms: Option<u64>,
    /// Last time a path to the contact made their waiting messages due (E-56).
    last_reached_ms: Option<u64>,
    /// Protected links recently authenticated from the contact, with the last time seen. Kept
    /// for one slow interval and capped so link churn cannot grow memory.
    seen_links: Vec<(pathweft_core::link::LinkBinding, u64)>,
}

#[derive(Clone)]
struct PickupRuntime {
    relay: MailboxRelay,
    identity: Arc<Identity>,
    labels: Vec<Uuid>,
}

impl State {
    #[cfg(test)]
    fn new(
        config: &Config,
        identity: Identity,
        listen: SocketAddr,
        events: EventSink,
        outbox: Outbox,
        inbox: Inbox,
        mailbox_network: mailbox::routed::Network,
    ) -> Result<Self> {
        Self::new_with_clock(
            config,
            identity,
            listen,
            events,
            outbox,
            inbox,
            mailbox_network,
            #[cfg(test)]
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_clock(
        config: &Config,
        identity: Identity,
        listen: SocketAddr,
        events: EventSink,
        outbox: Outbox,
        inbox: Inbox,
        mailbox_network: mailbox::routed::Network,
        #[cfg(test)] nearby_clock: Option<Arc<AtomicU64>>,
    ) -> Result<Self> {
        let scoped_routes = Arc::new(scoped_routes::ScopedRoutes::open(
            &config.control_socket,
            identity.id(),
            config.public_relay,
        )?);
        let (contacts, router) = config.routing(identity.id())?;
        let blocks = BlockList::open(&config.control_socket, identity.id())?;
        // Repair a block made while the node was stopped (Android can block then): the contact's
        // waiting messages are cancelled now (D-18).
        let mut outbox = outbox;
        for contact in blocks.list() {
            outbox.cancel_waiting_for_contact(contact, outbox::now_ms().unwrap_or(0))?;
        }
        let mut drops = mailbox::drops::DropStore::open(&config.control_socket, identity.id())?;
        let mut advertisements = Advertisements::open(&config.control_socket, identity.id())?;
        // Saved before anything below can create `.sessions` or another file the ordering check
        // counts: a first start that fails later must not leave that file without them (E-68).
        drops.initialize()?;
        advertisements.initialize()?;
        let view = network_view::NetworkView::open(&config.control_socket, identity.id())?;
        let discovery = if config.links.is_empty() && !config.discovery {
            None
        } else {
            Some(DiscoveryRuntime::open(
                config,
                &identity,
                contacts
                    .values()
                    .copied()
                    .filter(|key| !blocks.contains(&key.node_id())),
            )?)
        };
        let mailbox = config
            .mailbox
            .map(|settings| {
                mailbox::store::Store::open(&config.control_socket, identity.id(), settings)
                    .map(Mutex::new)
            })
            .transpose()?;
        let mut mailbox_route_contacts: HashSet<NodeId> = config
            .mailbox_route_contacts
            .iter()
            .map(|key| key.node_id())
            .collect();
        if let Some(store) = &mailbox {
            let keys = store.lock().unwrap().mailbox_keys();
            for key in keys {
                mailbox_route_contacts.insert(key.node_id());
                if let Some(rt) = &discovery {
                    rt.engine.lock().unwrap().add_contact(key);
                }
            }
        }
        let mut mailbox_client =
            mailbox::client::ClientStore::open(&config.control_socket, identity.id())?;
        // A blocked contact must not keep a live deposit label: repair a block made while the node
        // was stopped, or one cut short between the two files.
        mailbox_client.queue_removals_for(&blocks.list())?;
        let pickup = if let Some(pickup) = &config.pickup {
            Some(PickupRuntime {
                relay: pickup.relay,
                identity: Arc::new(pickup.load_identity(identity.id())?),
                labels: pickup.labels.clone(),
            })
        } else if let Some((relay, pickup_id, doc)) = mailbox_client.load_identity(identity.id())?
            && doc.redeemed
        {
            Some(PickupRuntime {
                relay,
                identity: Arc::new(pickup_id),
                labels: doc.labels.clone(),
            })
        } else {
            None
        };
        let identity = Arc::new(identity);
        let feeds = config
            .feeds
            .as_ref()
            .map(|settings| {
                FeedRuntime::open(
                    settings,
                    identity.clone(),
                    config.public_relay,
                    &config.name,
                    events.clone(),
                )
            })
            .transpose()?;
        let nearby_file = storage::state_path(&config.control_socket, ".nearby.json")?;
        let nearby_rt = if config.nearby {
            #[cfg(test)]
            let rt = match nearby_clock {
                Some(clock) => nearby::NearbyRuntime::open_with_clock(config, &identity, clock)?,
                None => nearby::NearbyRuntime::open(config, &identity)?,
            };
            #[cfg(not(test))]
            let rt = nearby::NearbyRuntime::open(config, &identity)?;
            Some(Arc::new(rt))
        } else {
            // Item 10: with Nearby off, yesterday's saved day keys go too.
            let _ = nearby::NearbyRuntime::discard_saved_at(&nearby_file, &identity, None);
            None
        };
        let links = LinkPool::new(
            identity.clone(),
            config.public_relay,
            config.mailbox.is_some(),
            events.clone(),
            config.name.clone(),
        );
        let sessions = config
            .forward_secrecy
            .then(|| {
                let mut store = SessionStore::open(
                    SessionStore::dir_for(&config.control_socket)?,
                    identity.id(),
                    MAX_CONTACTS,
                )?;
                store.merge_strict_contacts(&config.strict_contacts)?;
                let events = events.clone();
                let name = config.name.clone();
                store.on_scope_evicted(move |peer, group| {
                    events(json!({"node":name,"event":"group_session_evicted",
                        "details":{"group":group,"peer":peer}}));
                });
                Ok::<_, anyhow::Error>(store)
            })
            .transpose()?;
        let owner = identity.id();
        let disabled_session_store = if sessions.is_none() && !config.public_relay {
            let dir = SessionStore::dir_for(&config.control_socket)?;
            if dir.try_exists()? {
                match SessionStore::open(dir, owner, MAX_CONTACTS) {
                    Ok(store) => Some(store),
                    Err(_) => {
                        events(json!({"node":config.name,"event":"sessions_error","details":{}}));
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let groups =
            crate::groups::Groups::new(&config.control_socket, owner, config.public_relay)?;
        // delivery check (D-94)
        let check = check::CheckState::open(&config.control_socket, owner, &identity, None);
        // testing telemetry (D-118): attach lock-free counters to outbox and group outboxes.
        let mut outbox = outbox;
        outbox.set_telemetry(Arc::clone(&check.telemetry));
        groups
            .message_outboxes
            .lock()
            .unwrap()
            .set_telemetry(Arc::clone(&check.telemetry));
        // iroh trial (D-97): own sealed store; off unless its own switch says on.
        let direct = direct_check::DirectState::open(&config.control_socket, owner, &identity);
        let chat_extras = crate::chat_extras::ChatExtras::open(
            crate::chat_extras::ChatExtras::directory_for(&config.control_socket)?,
            owner,
        )?;
        let items = Arc::new(crate::items::ItemStore::open(
            storage::state_path(&config.control_socket, ".items")?,
            identity.clone(),
            owner,
        )?);
        let item_keys = items::ItemKeys::open(&config.control_socket, identity.clone(), owner);
        let pages = crate::pages::PageStore::open(&config.control_socket, identity.clone(), owner)?;
        let has_page_key = pages.page_key().is_some() && pages.has_own_page();
        // Files of groups this node no longer knows (forgotten while it was stopped) are
        // removed now, not left for ever. Personal chats are not reconciled: the saved
        // chat-deletion record covers them, and a contact missing from a desktop config
        // keeps their messages and extras.
        chat_extras.reconcile(&groups.held_groups().into_iter().collect());
        let groupmsg = groupmsg::Runtime::new(Arc::clone(&groups.message_outboxes));
        let pair_runtime = pair::PairRuntime::new(&config.control_socket, identity.public_key())?;
        let items_wake: Arc<Notify> = Arc::new(Notify::new());
        let store_slot = Arc::new(store_slot::StoreSlot::new(Arc::clone(&items_wake)));
        Ok(Self {
            name: config.name.clone(),
            group_network: groupnet::Network::open(
                &config.control_socket,
                identity.id(),
                config.public_relay,
            )?,
            groupmsg,
            scoped_routes,
            scoped_live: scoped::ScopedLive::default(),
            scoped_sent: AtomicU64::new(0),
            scoped_received: AtomicU64::new(0),
            scoped_proofs: AtomicU64::new(0),
            identity,
            control_socket: config.control_socket.clone(),
            invitations: invitations::Invitations::new(),
            groups,
            listen,
            public_relay: config.public_relay,
            links,
            router: Mutex::new(router),
            contacts: Arc::new(RwLock::new(contacts)),
            blocks: Mutex::new(blocks),
            pending_group_replies: Default::default(),
            group_publication: Default::default(),
            internet_sends: Mutex::default(),
            #[cfg(test)]
            hold_internet_membership: AtomicBool::new(false),
            #[cfg(test)]
            membership_locked: AtomicBool::new(false),
            #[cfg(test)]
            stale_membership_before_lock: AtomicBool::new(false),
            #[cfg(test)]
            revoked_after_lock: AtomicBool::new(false),
            #[cfg(test)]
            stale_membership_after_filter: AtomicBool::new(false),
            #[cfg(test)]
            receipt_filter_ran: AtomicBool::new(false),
            internet_pacing: Mutex::default(),
            #[cfg(any(test, feature = "test-support"))]
            hold_internet_starts: AtomicBool::new(false),
            group_endpoint: Mutex::default(),
            internet_store: Mutex::default(),
            internet_only: Mutex::default(),
            drops: Mutex::new(drops),
            advertisements: Mutex::new(advertisements),
            pending: Mutex::new(HashMap::new()),
            outbox: Mutex::new(outbox),
            inbox: Mutex::new(inbox),
            // delivery check (D-94)
            check,
            // iroh trial (D-97)
            direct,
            chat_deletion: Mutex::new(()),
            chat_extras,
            format_notes: Mutex::new(HashMap::new()),
            items,
            item_keys,
            items_rt: Mutex::new(items::ItemRuntime::default()),
            items_wake,
            pages_rt: Arc::new(Mutex::new(pages::PagesRuntime::new(has_page_key))),
            page_ahead_lock: tokio::sync::Mutex::new(()),
            page_ahead_again: std::sync::Mutex::new(Default::default()),
            page_ahead_again_wake: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            page_ahead_timer_live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            page_ahead_timer_max_live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            page_unmetered_wifi: AtomicBool::new(false),
            pages_self: std::sync::OnceLock::new(),
            pages,
            store_in: Arc::new(Mutex::new(items_store_in::StoreIn::default())),
            store_out: Arc::new(Mutex::new(items_store_out::StoreOut::default())),
            store_slot,
            reaction_intents: Mutex::new(HashMap::new()),
            reaction_out_times: Mutex::new(std::collections::VecDeque::new()),
            reaction_in_times: Mutex::new(HashMap::new()),
            reaction_debounce_ms: AtomicU64::new(reactions::DEBOUNCE_MS),
            apps: None,
            app_queue_lock: tokio::sync::Mutex::new(()),
            outbox_wake: Notify::new(),
            ble_flights: Mutex::new(BleFlightTracker::default()),
            counters: Counters::default(),
            events,
            discovery,
            mailbox,
            mailbox_client: Mutex::new(mailbox_client),
            pickup: Mutex::new(pickup),
            pickup_wake: Notify::new(),
            label_removal_wake: Notify::new(),
            label_removal_lock: tokio::sync::Mutex::new(()),
            pickup_from_settings: config.pickup.is_some(),
            mailbox_route_identity: config
                .mailbox_route
                .as_ref()
                .map(|route| route.identity.clone()),
            mailbox_ops: tokio::sync::Mutex::new(()),
            mailbox_network,
            mailbox_route_key: config.mailbox_route.as_ref().map(|route| route.relay_key),
            mailbox_route_contacts: RwLock::new(mailbox_route_contacts),
            feeds,
            nearby: nearby_rt,
            pair: pair_runtime,
            nearby_file,
            utc_offset: std::sync::atomic::AtomicI32::new(i32::MIN),
            sessions,
            disabled_session_store,
            hello_wake: Notify::new(),
            plain_notified: Mutex::new(HashSet::new()),
            peer_silent_notified: Mutex::new(HashSet::new()),
            hello_preempt_min_age_ms: AtomicU64::new(HELLO_PREEMPT_MIN_AGE_MS),
            hello_stale_ms: AtomicU64::new(HELLO_STALE_MS),
            hello_offered: Mutex::new(HashSet::new()),
            hello_preempted: Mutex::new(HashSet::new()),
            hello_reached_bypass: Mutex::new(HashSet::new()),
            reset_sent: Mutex::new(HashMap::new()),
            pending_confirmations: Mutex::new(HashMap::new()),
            restart_accepted: Mutex::new(HashMap::new()),
            share_full_reported: Mutex::new(HashSet::new()),
            restart_deferred_notified: Mutex::new(HashMap::new()),
            reencrypt_starts: Mutex::new(HashMap::new()),
            contact_activity: Mutex::new(HashMap::new()),
            view,
            reset_skew_ms: AtomicU64::new(0),
            session_skew_ms: AtomicU64::new(0),
            #[cfg(test)]
            page_skew_ms: AtomicU64::new(0),
            #[cfg(test)]
            page_ahead_enabled: AtomicBool::new(true),
            #[cfg(test)]
            page_ahead_pending: AtomicUsize::new(0),
            #[cfg(test)]
            page_ahead_idle: tokio::sync::Notify::new(),
            #[cfg(any(test, feature = "test-support"))]
            page_ahead_all_spawns: AtomicUsize::new(0),
            #[cfg(test)]
            drop_next_session_ack: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            crash: Mutex::new(None),
            #[cfg(test)]
            queue_pause: Mutex::new(None),
            #[cfg(test)]
            mailbox_pause: Mutex::new(None),
            #[cfg(test)]
            outbox_worker_pause: Mutex::new(None),
            #[cfg(test)]
            group_seal_pause: Mutex::new(None),
            #[cfg(test)]
            reply_delay_ms: AtomicU64::new(0),
        })
    }

    fn contact(&self, id: &NodeId) -> Option<PublicKey> {
        self.contacts.read().unwrap().get(id).copied()
    }

    fn is_blocked(&self, id: &NodeId) -> bool {
        self.blocks.lock().unwrap().contains(id)
    }

    /// Refuse a 1-to-1 send to a blocked contact (E-14 follow-up, owner decision 4 Dec 2026). Called
    /// before any envelope is built, so nothing is saved and no forward-secrecy ratchet advances.
    fn refuse_blocked(&self, to: &NodeId) -> Result<()> {
        if self.is_blocked(to) {
            return Err(anyhow::Error::new(ContactBlocked));
        }
        Ok(())
    }

    /// What an app is told when a block lands between its first grant check and the send: the
    /// owner-only "blocked" refusal becomes the answer for a contact outside the grant, so an app
    /// cannot tell a blocked contact from an ungranted one (D-18 review).
    fn hide_block_from_app(result: Result<Value>) -> Result<Value> {
        result.map_err(|error| {
            if error.downcast_ref::<ContactBlocked>().is_some() {
                anyhow!("recipient is outside the app grant")
            } else {
                error
            }
        })
    }

    fn receive_contact(&self, id: &NodeId) -> Option<PublicKey> {
        if self.is_blocked(id) {
            None
        } else {
            self.contact(id)
        }
    }

    /// E-43: wake the waiting group control copies of a pinned contact after authenticated
    /// activity (`link` is the Protected Link it arrived on, `None` for a legacy packet) or when
    /// a usable direct route or a new authenticated link opens (`fresh_link`). Activity on the
    /// same link triggers at most once per `CONTROL_RESEND_SLOW_MS` per contact; a new protected
    /// link binding or a usable route bypasses that cooldown once.
    fn contact_reconnected(&self, contact: NodeId, link: Option<&LinkContext>, fresh_link: bool) {
        let Ok(now) = outbox::now_ms() else {
            return;
        };
        let link_is_new;
        let trigger = {
            let mut activity = self.contact_activity.lock().unwrap();
            let entry = activity.entry(contact).or_default();
            const SEEN_LINKS: usize = 32;
            entry.seen_links.retain(|(_, at)| {
                now < *at || now < at.saturating_add(outbox::CONTROL_RESEND_SLOW_MS)
            });
            let new_link = link.is_some_and(|context| {
                let binding = *context.binding();
                if let Some((_, at)) = entry
                    .seen_links
                    .iter_mut()
                    .find(|(seen, _)| *seen == binding)
                {
                    *at = now;
                    false
                } else {
                    if entry.seen_links.len() >= SEEN_LINKS {
                        entry.seen_links.remove(0);
                    }
                    entry.seen_links.push((binding, now));
                    true
                }
            });
            let bypass = fresh_link || new_link;
            link_is_new = bypass;
            let bypass_allowed = bypass
                && entry
                    .last_bypass_ms
                    .is_none_or(|at| now >= at.saturating_add(CONTROL_NEW_LINK_BYPASS_MS));
            let allowed = bypass_allowed
                || entry
                    .last_trigger_ms
                    .is_none_or(|at| now >= at.saturating_add(outbox::CONTROL_RESEND_SLOW_MS));
            if allowed {
                entry.last_trigger_ms = Some(now);
                if bypass_allowed {
                    entry.last_bypass_ms = Some(now);
                }
            }
            allowed
        };
        self.item_peer_back(contact, link_is_new);
        if !trigger {
            return;
        }
        let changed = self
            .outbox
            .lock()
            .unwrap()
            .contact_reconnected(contact, now)
            .unwrap_or(0);
        if changed > 0 {
            self.outbox_wake.notify_one();
        }
    }

    fn record_blocked_dropped(&self, source: NodeId) {
        self.counters
            .blocked_dropped
            .fetch_add(1, Ordering::Relaxed);
        self.emit("blocked_text_dropped", json!({"source": source}));
    }

    /// Remember the format version an authenticated sender used. Equal clears the note.
    fn note_format(&self, sender: NodeId, supplied: u8) {
        let mut notes = self.format_notes.lock().unwrap();
        if supplied == FORMAT {
            notes.remove(&sender);
        } else {
            notes.insert(
                sender,
                if supplied < FORMAT {
                    FormatNote::Older
                } else {
                    FormatNote::Newer
                },
            );
        }
    }

    pub(crate) fn format_note(&self, sender: NodeId) -> Option<&'static str> {
        self.format_notes
            .lock()
            .unwrap()
            .get(&sender)
            .map(|n| n.name())
    }

    /// Open an authenticated outer box for an incoming packet. A different format version is
    /// dropped with no other effect, after remembering older or newer for the sender.
    fn open_incoming(&self, key: PublicKey, packet: &Envelope) -> Result<Option<Payload>> {
        match self.identity.open_authenticated(key, packet) {
            Ok(payload) => Ok(Some(payload)),
            Err(CoreError::FormatMismatch(supplied)) => {
                self.note_format(packet.source, supplied);
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Block `contact`. Their deposit label on this node's own relay mailbox (mapping M1) is
    /// revoked: it moves to the pending removals at once, one try is made now, and the background
    /// worker retries until the relay answers. A revoked label is never reused (D-9).
    async fn contact_block(&self, contact: NodeId) -> Result<Value> {
        // Block FIRST (durably saved) before any cleanup. If a pair decision commits concurrently
        // it either saw the block and refused, or committed before this write and the cleanup
        // below removes its record; startup never pins a blocked/forgotten key.
        let (added, cancel) = {
            let mut blocks = self.blocks.lock().unwrap();
            let mut outbox = self.outbox.lock().unwrap();
            let added = blocks.block(contact)?;
            let cancel = outbox.cancel_waiting_for_contact(contact, outbox::now_ms().unwrap_or(0));
            (added, cancel)
        };
        let mut first_error: Option<anyhow::Error> = None;
        if let Err(error) = self.pair_mark_forgotten(contact) {
            first_error.get_or_insert(error);
        }
        if let Err(error) = self.pair_forget_node(contact).await {
            first_error.get_or_insert(error);
        }
        self.direct.wake.notify_one(); // iroh trial (D-97): settle any run (H4)
        let key = self.contact(&contact);
        let is_mailbox_route = self
            .mailbox_route_contacts
            .read()
            .unwrap()
            .contains(&contact)
            || self
                .mailbox_route_key
                .is_some_and(|k| k.node_id() == contact);
        if let (Some(key), false, Some(rt)) = (key, is_mailbox_route, &self.discovery) {
            rt.engine.lock().unwrap().remove_contact(key);
        }
        if let Err(error) = self.internet_revoke(contact, Some(true)).await {
            first_error.get_or_insert(error);
        }
        let cancelled = match cancel {
            Ok(cancelled) => {
                if cancelled > 0 {
                    self.emit(
                        "contact_outbox_cancelled",
                        json!({"contact": contact, "count": cancelled}),
                    );
                }
                cancelled
            }
            Err(error) => {
                first_error.get_or_insert(error.context(
                    "the contact is blocked and the block itself was saved, but their waiting messages could not be cancelled",
                ));
                0
            }
        };
        if let Err(error) = self.close_blocked_invitations(contact).await {
            first_error.get_or_insert_with(|| {
                error.context(
                    "the contact is blocked and the block itself was saved, but their invitation stages could not be closed",
                )
            });
        }
        self.sweep_scopes().await;
        // Their items leave too, at once and with no answer (step P4); the block
        // itself is already saved, so a failure here only delays the cleanup.
        self.item_peer_removed(contact, true).await;
        self.visit_forget_contact(contact);
        match self
            .pages_call(move |store| store.forget_contact(contact))
            .await
        {
            Ok(Some(revision)) => self.pages_changed(revision),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
        let queued = self
            .mailbox_client
            .lock()
            .unwrap()
            .queue_label_removal(contact);
        let queued = match queued {
            Ok(queued) => queued,
            Err(error) => {
                first_error.get_or_insert_with(|| {
                    error.context(
                        "the contact is blocked and the block itself was saved, but their mailbox label could not be queued for removal",
                    )
                });
                None
            }
        };
        self.groupmsg.catchup_wake.notify_one();
        self.outbox_wake.notify_one();
        if queued.is_some() {
            self.label_removal_wake.notify_one();
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        // Remove the crash marker only after every cleanup step (including internet_revoke) succeeded.
        let _ = self.pair_clear_forgotten(contact);
        let mut result = json!({
            "contact": contact,
            "blocked": true,
            "added": added,
            "cancelled_messages": cancelled,
        });
        if let Some(label) = queued {
            let removed = timeout(IO_TIMEOUT, self.remove_pending_labels())
                .await
                .is_ok_and(|outcome| outcome.is_ok_and(|failed| failed == 0));
            result["mailbox_label"] = json!(label);
            result["mailbox_label_removed"] = json!(removed);
            result["mailbox_label_pending"] = json!(!removed);
        }
        Ok(result)
    }

    /// One pass over the pending label removals: ask the relay to remove each. Returns how many
    /// could not be removed this time. A relay that no longer knows the account has no label left,
    /// which counts as removed. Only one pass runs at a time.
    async fn remove_pending_labels(&self) -> Result<usize> {
        let _one_pass = self.label_removal_lock.lock().await;
        let pending: Vec<Uuid> = self
            .mailbox_client
            .lock()
            .unwrap()
            .get()
            .map(|doc| doc.pending_removals.clone())
            .unwrap_or_default();
        let mut failed = 0;
        for label in pending {
            let outcome = async {
                let (relay, identity) = self.pickup_target()?;
                let wire = self.mailbox_transport(relay).await?;
                match mailbox::account::remove_label(wire, relay, &identity, label).await {
                    Ok(()) => Ok(()),
                    Err(mailbox::account::ClientError::Rejected(code))
                        if code == "mailbox_unknown" =>
                    {
                        Ok(())
                    }
                    Err(error) => Err(anyhow::Error::msg(error.to_string())),
                }
            }
            .await;
            match outcome {
                Ok(()) => {
                    let _ = self.update_pickup_labels(|list| list.retain(|item| *item != label));
                    self.mailbox_client
                        .lock()
                        .unwrap()
                        .finish_label_removal(label)?;
                    self.emit("mailbox_label_removed", json!({}));
                }
                Err(_) => failed += 1,
            }
        }
        Ok(failed)
    }

    /// The worker behind `remove_pending_labels`: sleeps until a label is waiting, then retries
    /// with the pickup's own back-off (2 s up to 30 s) until the relay has answered for all.
    async fn run_label_removals(&self) {
        let mut failures = 0_u32;
        loop {
            let wake = self.label_removal_wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            let waiting = self
                .mailbox_client
                .lock()
                .unwrap()
                .get()
                .is_some_and(|doc| !doc.pending_removals.is_empty());
            if !waiting {
                failures = 0;
                wake.await;
                continue;
            }
            match self.remove_pending_labels().await {
                Ok(0) => failures = 0,
                _ => {
                    if failures == 0 {
                        self.emit("mailbox_label_removal_failed", json!({}));
                    }
                    failures = failures.saturating_add(1);
                    tokio::select! {
                        _ = sleep(mailbox::pickup_delay(failures, false)) => {},
                        _ = self.label_removal_wake.notified() => {},
                    }
                }
            }
        }
    }

    fn contact_unblock(&self, contact: NodeId) -> Result<Value> {
        let removed = self.blocks.lock().unwrap().unblock(contact)?;
        if let Some(key) = self.contact(&contact) {
            if let Some(rt) = &self.discovery {
                rt.engine.lock().unwrap().add_contact(key);
            }
            if self.sessions.is_some() {
                self.hello_wake.notify_one();
            }
        }
        self.groupmsg.catchup_wake.notify_one();
        self.outbox_wake.notify_one();
        self.item_route_found();
        Ok(json!({"contact": contact, "blocked": false, "removed": removed}))
    }

    fn contact_blocks(&self) -> Value {
        let blocked = self.blocks.lock().unwrap().list();
        json!({"blocked": blocked})
    }

    /// The owner deleted `contact` (D-62, E-66). Their waiting entries are cancelled, of every kind
    /// but the group's membership copies and group-only rows, which the group keeps for its member.
    /// Open invitations to or from them close (`close_invitations_with`). Once they are no contact
    /// any more (the app asks again after starting without them), their deposit label on this
    /// node's own mailbox is revoked as `contact_block` revokes it: one try now, then the background
    /// worker until the relay answers; a revoked label is never used again (D-9). While they are
    /// still a contact the label stays, because revoking it would queue an update that tells them.
    /// The block list, the contact's session and where mail for them is left are not touched:
    /// without the pin none of them is used, and they apply again if the contact is added again.
    /// Nothing is sent to them.
    async fn contact_forget(&self, contact: NodeId) -> Result<Value> {
        ensure!(
            contact != self.identity.id(),
            "cannot delete your own identity"
        );
        let mut first_error: Option<anyhow::Error> = None;
        if let Err(error) = self.pair_mark_forgotten(contact) {
            first_error.get_or_insert(error);
        }
        if let Err(error) = self.pair_forget_node(contact).await {
            first_error.get_or_insert(error);
        }
        if let Err(error) = self.nearby_ask_forget_contact(contact).await {
            first_error.get_or_insert(error);
        }
        if let Err(error) = self.internet_revoke(contact, Some(false)).await {
            first_error.get_or_insert(error);
        }
        let now = outbox::now_ms().unwrap_or(0);
        let cancelled = match self
            .outbox
            .lock()
            .unwrap()
            .cancel_all_for_contact(contact, now)
        {
            Ok(cancelled) => {
                if cancelled > 0 {
                    self.emit(
                        "contact_outbox_cancelled",
                        json!({"contact": contact, "count": cancelled}),
                    );
                }
                cancelled
            }
            Err(error) => {
                first_error.get_or_insert(error);
                0
            }
        };
        self.outbox_wake.notify_one();
        self.direct.wake.notify_one(); // iroh trial (D-97): settle any run (H4)
        // Their items leave with the contact (step P4).
        self.item_peer_removed(contact, false).await;
        self.visit_forget_contact(contact);
        match self
            .pages_call(move |store| store.forget_contact(contact))
            .await
        {
            Ok(Some(revision)) => self.pages_changed(revision),
            Ok(None) => {}
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
        let invitations = match self.close_invitations_with(contact).await {
            Ok(invitations) => invitations,
            Err(error) => {
                first_error.get_or_insert(error);
                0
            }
        };
        let mut result = json!({
            "contact": contact,
            "cancelled_messages": cancelled,
            "closed_invitations": invitations,
        });
        if self.contact(&contact).is_none() {
            let queued = match self
                .mailbox_client
                .lock()
                .unwrap()
                .queue_label_removal(contact)
            {
                Ok(queued) => queued,
                Err(error) => {
                    first_error.get_or_insert(error);
                    None
                }
            };
            if let Some(label) = queued {
                self.label_removal_wake.notify_one();
                let removed = timeout(IO_TIMEOUT, self.remove_pending_labels())
                    .await
                    .is_ok_and(|outcome| outcome.is_ok_and(|failed| failed == 0));
                result["mailbox_label"] = json!(label);
                result["mailbox_label_removed"] = json!(removed);
                result["mailbox_label_pending"] = json!(!removed);
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        // Remove the crash marker only after every cleanup step (including internet_revoke) succeeded.
        let _ = self.pair_clear_forgotten(contact);
        Ok(result)
    }

    /// Pin a new endpoint key while running. Idempotent for an existing key; a key can never
    /// replace another because each key has its own node ID. Not written to the config file.
    fn add_contact(&self, key: PublicKey) -> Result<Value> {
        let id = key.node_id();
        let (added, blocked) = {
            let blocks = self.blocks.lock().unwrap();
            let blocked = blocks.contains(&id);
            let added = self.add_contact_insert_locked(key)?;
            (added, blocked)
        };
        self.add_contact_finish(key, added, blocked);
        Ok(json!({"id":id, "public_key":key, "added":added}))
    }

    /// Insert a contact while the caller holds `self.blocks` for the block check + insertion
    /// only. Never touches `discovery.engine`, files or `emit` while `blocks` is held.
    fn add_contact_insert_locked(&self, key: PublicKey) -> Result<bool> {
        self.ensure_not_personal("pin a contact")?;
        let id = key.node_id();
        ensure!(
            id != self.identity.id(),
            "cannot add your own key as a contact"
        );
        let mut temporary = self.internet_only.lock().unwrap();
        temporary.remove(&id);
        let mut contacts = self.contacts.write().unwrap();
        if contacts.contains_key(&id) {
            return Ok(false);
        }
        if contacts.len() >= MAX_CONTACTS {
            ensure!(
                temporary.is_empty(),
                "too many contacts: temporary internet contacts also use contact slots"
            );
            bail!("too many contacts");
        }
        contacts.insert(id, key);
        Ok(true)
    }

    /// Post-insertion work done AFTER `self.blocks` (and any pair locks) have been dropped.
    /// Closes the concurrent `contact_block` race without holding `blocks` across file I/O,
    /// `discovery.engine` or `emit`.
    fn add_contact_finish(&self, key: PublicKey, added: bool, blocked: bool) {
        let id = key.node_id();
        if !blocked {
            let _ = self.pair_clear_forgotten_if_unblocked(id);
            if added {
                if let Some(rt) = &self.discovery
                    && !self.is_blocked(&id)
                {
                    rt.engine.lock().unwrap().add_contact(key);
                    if self.is_blocked(&id) {
                        rt.engine.lock().unwrap().remove_contact(key);
                    }
                }
                if self.sessions.is_some() && !self.is_blocked(&id) {
                    // Only a wake-up: the hello driver does the work, never this synchronous function.
                    self.hello_wake.notify_one();
                }
            }
        }
        if added {
            self.item_route_found();
            self.emit("contact_added", json!({"id":id}));
        }
    }

    /// E-19 (decision D-8): a node running with `public_relay` must stay a dedicated relay, so a
    /// request that would give it a pinned contact or an app grant is refused.
    fn ensure_not_personal(&self, action: &str) -> Result<()> {
        ensure!(
            !self.public_relay,
            "{PUBLIC_RELAY_DEDICATED_ONLY}; this node cannot {action} while public_relay is on"
        );
        Ok(())
    }

    fn feed_runtime(&self) -> Result<&Arc<FeedRuntime>> {
        self.feeds
            .as_ref()
            .context("feed storage is disabled (no feeds section in the config)")
    }

    fn emit(&self, event: &str, details: Value) {
        if event == "forwarded" {
            self.view.passed_on();
        }
        (self.events)(json!({"node":self.name,"event":event,"details":details}));
    }

    pub(crate) fn record_rejected(&self, error: &anyhow::Error) {
        self.counters.rejected.fetch_add(1, Ordering::Relaxed);
        self.emit("rejected", json!({"error":format!("{error:#}")}));
    }

    /// `link` is the Protected Link the frame arrived on. Only a protected link carries
    /// group-scoped traffic.
    pub(crate) fn dispatch_network_frame_on<'a>(
        &'a self,
        bytes: &'a [u8],
        link: Option<&'a LinkContext>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
        self.dispatch_network_frame_from(bytes, link, None)
    }

    pub(crate) fn dispatch_network_frame_from<'a>(
        &'a self,
        bytes: &'a [u8],
        link: Option<&'a LinkContext>,
        tcp: Option<DiscoveryTcpArrival>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            // E-121 PWP1 pairing frames are binary and discriminated before JSON parsing.
            // They are never forwarded; malformed frames are dropped without closing the link.
            if bytes.starts_with(PWP1_MAGIC) {
                if let Some(ctx) = link {
                    let _ = self.pair_ingress_frame(bytes, ctx, tcp).await;
                }
                return Ok(());
            }
            // Nearby frames (`PWNK` proof, `PWN1` spread) are told apart before JSON is
            // parsed, like the group probe. They only ever travel on a bound discovery
            // link; anything else carrying the magic is dropped here.
            // With Nearby off they are any other unreadable frame.
            if self.nearby.is_some()
                && (bytes.starts_with(b"PWNK")
                    || bytes.starts_with(pathweft_core::spread::PWN1_MAGIC))
            {
                // Nearby travels only on protected links (A2/A4): a frame with no link
                // context (plain TCP) is dropped before it can count as arrival or be
                // credited to any discovery link.
                let Some(ctx) = link else {
                    return Ok(());
                };
                let sender_code = if bytes.starts_with(b"PWNK") {
                    bytes.get(5..21)
                } else {
                    bytes.get(4..20)
                }
                .and_then(|raw| <[u8; 16]>::try_from(raw).ok())
                .map(pathweft_core::discovery::Code);
                let arrived = ctx
                    .discovery_link()
                    .or_else(|| tcp.and_then(|t| self.discovery.as_ref()?.tcp_arrival(t)))
                    .or_else(|| {
                        // Sender-code resolution only inside a protected TCP
                        // arrival, and only for a link at the arrival IP (4).
                        match tcp {
                            Some(DiscoveryTcpArrival::Accepted(ip)) => {
                                sender_code.and_then(|c| self.nearby_resolve_sender(c, ip))
                            }
                            _ => None,
                        }
                    });
                if let Some(link) = arrived
                    && self.nearby_frame(link, bytes, Some(ctx))
                {
                    self.discovery_arrived(link);
                }
                return Ok(());
            }
            match parse_network_frame(bytes)? {
                NetworkFrame::Legacy(packet) => {
                    if let Some(link) = link.and_then(LinkContext::discovery_link) {
                        // Recorded without the Nearby lock: a private frame
                        // never waits for a status, a read or a save.
                        self.nearby_note_activity(link);
                        // A link carrying private messages must not look silent to
                        // discovery (3c). Only with Nearby enabled: with it off
                        // the wire behaviour is exactly as before.
                        if self.nearby.is_some()
                            && let Some(rt) = &self.discovery
                        {
                            let mut engine = rt.engine.lock().unwrap();
                            engine.note_activity(link, rt.now());
                        }
                    }
                    let arrival = self.legacy_arrival_over(&packet, link);
                    self.received_on_over(packet, link, arrival).await
                }
                NetworkFrame::Discovery(frame) => {
                    let arrived = link
                        .and_then(LinkContext::discovery_link)
                        .or_else(|| self.discovery.as_ref()?.tcp_arrival(tcp?));
                    // Protected TCP must not use the legacy echo fallback when a
                    // source has no listed target or shares its IP with another.
                    if let Some(from) = tcp
                        && arrived.is_none()
                        && matches!(frame, Frame::Hello { .. })
                        && !self
                            .discovery
                            .as_ref()
                            .is_some_and(|rt| rt.local_demo(from))
                    {
                        return Ok(());
                    }
                    if let Some(link) = arrived {
                        self.nearby_note_activity(link);
                    }
                    self.discovery_frame(arrived, frame).await
                }
            }
        })
    }

    fn mailbox_client_status(&self) -> Value {
        let client_doc = self.mailbox_client.lock().unwrap().get().cloned();
        let pickup_snapshot = {
            let guard = self.pickup.lock().unwrap();
            guard
                .as_ref()
                .map(|rt| (rt.relay, rt.identity.public_key(), rt.labels.clone()))
        };
        if let Some(doc) = client_doc
            && doc.redeemed
        {
            let (mailbox_key, labels) = match pickup_snapshot {
                Some((_, key, live_labels)) => (Some(key), live_labels),
                None => (None, doc.labels),
            };
            return json!({
                "configured": true,
                "redeemed": true,
                "relay": doc.relay,
                "relay_id": doc.relay.public_key.node_id(),
                "mailbox_key": mailbox_key,
                "max_labels": doc.max_labels,
                "max_wait_ms": doc.max_wait_ms,
                "labels": labels,
                "contact_labels": doc.contact_labels.len(),
                "pending_label_removals": doc.pending_removals.len(),
            });
        }
        if let Some((relay, mailbox_key, labels)) = pickup_snapshot {
            return json!({
                "configured": true,
                "redeemed": false,
                "relay": relay,
                "relay_id": relay.public_key.node_id(),
                "mailbox_key": mailbox_key,
                "max_labels": 16,
                "max_wait_ms": Value::Null,
                "labels": labels,
            });
        }
        json!({"configured": false})
    }

    /// What the owner's status needs to know about reaching group members: the block list, the
    /// pinned contacts with a direct route and the saved routes of group-only members. Memory
    /// only, and the router and routes are each locked on their own.
    fn exchange_view(
        &self,
        contacts: &HashMap<NodeId, PublicKey>,
        invitations: Vec<Value>,
    ) -> crate::groups::ExchangeView {
        // One lock at a time, each released at the end of its own statement. In one struct
        // expression the block-list guard lived until the whole expression was built, so it was
        // held while the router and the scoped-route locks were taken; start-up's
        // `restore_scoped_routes` takes the scoped-route lock and then the block list, and the two
        // deadlocked (seen once on Linux in `removal_ends_the_scope_and_a_restart_keeps_only_
        // authorised_rows`).
        let blocked = self.blocks.lock().unwrap().list().into_iter().collect();
        let direct = contacts
            .keys()
            .filter(|peer| self.group_route_exists(**peer))
            .copied()
            .collect();
        let scoped = self.scoped_routes.pairs().into_iter().collect();
        crate::groups::ExchangeView {
            blocked,
            direct,
            scoped,
            invitations,
        }
    }

    /// The `group_network` section: the traffic counters of the network path and the owner's
    /// group counters (E-7 part 2c, step 5). The group counters never wait for a file or the
    /// store.
    fn group_network_status(&self, contacts: &HashMap<NodeId, PublicKey>) -> Value {
        let mut status = self.group_network.status();
        let view = self.exchange_view(contacts, Vec::new());
        let counters = self
            .groups
            .network_status(self.identity.id(), contacts, &view);
        if let (Some(status), Some(counters)) = (status.as_object_mut(), counters.as_object()) {
            for (name, value) in counters {
                status.insert(name.clone(), value.clone());
            }
        }
        status["invitations"] = self.invitations.status();
        status
    }

    /// The host UTC offset for Nearby day keys: the recorded override if the host set
    /// one (B9, also when the delivery check is off), else the check device's offset.
    fn utc_offset_secs(&self) -> i32 {
        let stored = self.utc_offset.load(Ordering::Relaxed);
        if stored == i32::MIN {
            self.check.utc_offset_secs()
        } else {
            stored
        }
    }

    fn status(&self) -> Value {
        // A copy of the contacts, so the group status never holds the contacts guard while it
        // waits for anything else.
        let contacts = self.contacts.read().unwrap().clone();
        let (routes, relay) = {
            let r = self.router.lock().unwrap();
            (r.route_count(), r.relay_enabled())
        };
        json!({"name":self.name, "id":self.identity.id(), "public_key":self.identity.public_key(),
            "listen":self.listen, "relay":relay, "routes":routes,
            "pending":self.pending.lock().unwrap().len(),
            "group_network":self.group_network_status(&contacts),
            "group_messages":self.group_message_status(),
            "group_only_exchange":self.scoped_status(),
            "group_invitations":self.invitations.status(),
            "group_state":self.groups.status(self.identity.id(), &contacts),
            "forwarded":self.counters.forwarded.load(Ordering::Relaxed),
            "delivered_texts":self.counters.delivered.load(Ordering::Relaxed),
            "rejected":self.counters.rejected.load(Ordering::Relaxed),
            "duplicates":self.counters.duplicates.load(Ordering::Relaxed),
            "receipts":self.counters.receipts.load(Ordering::Relaxed),
            "ignored_receipts":self.counters.ignored_receipts.load(Ordering::Relaxed),
            "connect_retries":self.counters.connect_retries.load(Ordering::Relaxed),
            "forward_secrecy":self.sessions.is_some(),
            "public_relay":self.public_relay,
            "active_protected_links":self.links.tcp_pool_count(),
            "adapter_links":self.links.adapter_count(),
            "link_auth_failures":self.links.auth_failures(),
            "links_aborted":self.links.aborted_count(),
            "hello_ignored":self.counters.hello_ignored.load(Ordering::Relaxed),
            "hello_refused":self.counters.hello_refused.load(Ordering::Relaxed),
            "skipped_keys_expired":self.counters.skipped_keys_expired.load(Ordering::Relaxed),
            "app_share_refused":self.counters.app_share_refused.load(Ordering::Relaxed),
            "app_messages_expired":self.counters.app_messages_expired.load(Ordering::Relaxed),
            "blocked_dropped":self.counters.blocked_dropped.load(Ordering::Relaxed),
            "hello_received":self.counters.hello_received.load(Ordering::Relaxed),
            "secure_sent":self.counters.secure_sent.load(Ordering::Relaxed),
            "secure_received":self.counters.secure_received.load(Ordering::Relaxed),
            "secure_ignored":self.counters.secure_ignored.load(Ordering::Relaxed),
            "undecryptable":self.counters.undecryptable.load(Ordering::Relaxed),
            "plain_after_secure":self.counters.plain_after_secure.load(Ordering::Relaxed),
            "session_full":self.counters.session_full.load(Ordering::Relaxed),
            "secure_receipts_sent":self.counters.secure_receipts_sent.load(Ordering::Relaxed),
            "secure_receipts_received":self.counters.secure_receipts_received.load(Ordering::Relaxed),
            "secure_requests_sent":self.counters.secure_requests_sent.load(Ordering::Relaxed),
            "receipts_resent":self.counters.receipts_resent.load(Ordering::Relaxed),
            "receipts_plain":self.counters.receipts_plain.load(Ordering::Relaxed),
            "sends_rolled_back":self.counters.sends_rolled_back.load(Ordering::Relaxed),
            "resets_sent":self.counters.resets_sent.load(Ordering::Relaxed),
            "resets_received":self.counters.resets_received.load(Ordering::Relaxed),
            "resets_ignored":self.counters.resets_ignored.load(Ordering::Relaxed),
            "resets_suppressed":self.counters.resets_suppressed.load(Ordering::Relaxed),
            "stragglers_ignored":self.counters.stragglers_ignored.load(Ordering::Relaxed),
            "stale_ignored":self.counters.stale_ignored.load(Ordering::Relaxed),
            "sessions_lost":self.counters.sessions_lost.load(Ordering::Relaxed),
            "messages_reencrypted":self.counters.messages_reencrypted.load(Ordering::Relaxed),
            "reencrypt_failed":self.counters.reencrypt_failed.load(Ordering::Relaxed),
            "restarts_pending":self.counters.restarts_pending.load(Ordering::Relaxed),
            "restarts_promoted":self.counters.restarts_promoted.load(Ordering::Relaxed),
            "restarts_deferred":self.counters.restarts_deferred.load(Ordering::Relaxed),
            "restarts_expired":self.counters.restarts_expired.load(Ordering::Relaxed),
            "reencrypt_deferred":self.counters.reencrypt_deferred.load(Ordering::Relaxed),
            "session_acks_sent":self.counters.session_acks_sent.load(Ordering::Relaxed),
            "session_acks_received":self.counters.session_acks_received.load(Ordering::Relaxed),
            "sessions":self.sessions_status(),
            "discovery":self.discovery_status(),
            "mailbox":self.mailbox.as_ref().map(|store| store.lock().unwrap().summary()),
            "mailbox_client":self.mailbox_client_status(),
            "outbox":self.outbox.lock().unwrap().summary(),
            "inbox":self.inbox.lock().unwrap().summary(),
            "feeds":self.feeds.as_ref().map_or(json!({"enabled":false}), |feeds| feeds.status())})
    }

    /// Counts only: never a key, a secret or a hello value.
    fn sessions_status(&self) -> Value {
        let Some(sessions) = &self.sessions else {
            return json!({"enabled":false});
        };
        let live = self
            .outbox
            .lock()
            .unwrap()
            .hello_entries(outbox::now_ms().unwrap_or(0))
            .iter()
            .filter(|entry| entry.live)
            .count();
        let mut status = sessions.summary();
        status["enabled"] = json!(true);
        status["live_hello_outbox_entries"] = json!(live);
        status
    }

    fn discovery_status(&self) -> Value {
        match &self.discovery {
            None => {
                json!({"enabled":false,"links":0,"neighbours":0,"routes":0,"hops_rate_limited":0})
            }
            Some(rt) => {
                let engine = rt.engine.lock().unwrap();
                let links = rt.links.lock().unwrap();
                let now = rt.now();
                let bound = engine.bound_links(now);
                let lan_links = links
                    .iter()
                    .filter(|entry| entry.lan_dial.is_some() && bound.contains(&entry.id))
                    .count();
                json!({"enabled":true,"links":links.len(),
                    "neighbours":engine.neighbour_count(now),"routes":engine.route_count(),
                    "hops_rate_limited":engine.hops_rate_limited(),"lan":rt.lan.status(lan_links)})
            }
        }
    }

    /// Add (or refresh) a live discovery link and let the engine send its first hello.
    async fn link_up(
        &self,
        address: SocketAddr,
        kind: DiscoveryLinkKind,
        expected_peer: Option<PublicKey>,
    ) -> Result<Value> {
        let rt = self
            .discovery
            .as_ref()
            .context("discovery is not enabled on this node")?;
        ensure!(address.port() != 0, "discovery link port must not be zero");
        if expected_peer.is_some() {
            ensure!(
                expected_peer != Some(self.identity.public_key()),
                "expected_peer must not match this node's own identity"
            );
        }
        let link = {
            let mut links = rt.links.lock().unwrap();
            if let Some(entry) = links.iter_mut().find(|entry| {
                matches!(&entry.target, DiscoveryTarget::Tcp { address: existing, .. } if *existing == address)
            }) {
                entry.kind = kind;
                entry.transport = None;
                entry.lan_dial = None;
                if let DiscoveryTarget::Tcp { expected_peer: pinned, .. } = &mut entry.target {
                    *pinned = expected_peer;
                }
                entry.id
            } else {
                ensure!(
                    links.len() < MAX_DISCOVERY_LINKS,
                    "too many discovery links"
                );
                let id = LinkId(rt.next_link.fetch_add(1, Ordering::Relaxed));
                links.push(DiscoveryLinkEntry {
                    id,
                    kind,
                    transport: None,
                    target: DiscoveryTarget::Tcp {
                        address,
                        expected_peer,
                    },
                    lan_dial: None,
                });
                id
            }
        };
        if let Some(feeds) = &self.feeds {
            feeds.neighbour_up(address);
        }
        self.discover(Input::LinkUp {
            link,
            kind: kind.into(),
            handshake: None,
        })
        .await;
        Ok(json!({"address":address,"kind":kind}))
    }

    async fn link_down(&self, address: SocketAddr) -> Result<Value> {
        let rt = self
            .discovery
            .as_ref()
            .context("discovery is not enabled on this node")?;
        let link = {
            let mut links = rt.links.lock().unwrap();
            let at = links.iter().position(|entry| {
                matches!(&entry.target, DiscoveryTarget::Tcp { address: existing, .. } if *existing == address)
            });
            at.map(|i| links.remove(i).id)
        };
        if let Some(feeds) = &self.feeds {
            feeds.neighbour_down(address);
        }
        if let Some(link) = link {
            self.discover(Input::LinkDown { link }).await;
        }
        Ok(json!({"address":address,"removed":link.is_some()}))
    }

    fn register_adapter_discovery_link(
        &self,
        slot: &str,
        kind: DiscoveryLinkKind,
        transport: Option<AdapterTransport>,
        link_id: u64,
    ) -> Option<(LinkId, bool)> {
        let rt = self.discovery.as_ref()?;
        let parsed_addr = slot.parse::<SocketAddr>().ok();
        let mut links = rt.links.lock().unwrap();
        if let Some(addr) = parsed_addr
            && let Some(existing) = links.iter_mut().find(|entry| {
                matches!(&entry.target, DiscoveryTarget::Tcp { address, .. } if *address == addr)
            })
        {
            existing.kind = kind;
            existing.transport = transport;
            existing.lan_dial = None;
            Some((existing.id, false))
        } else if links.len() < MAX_DISCOVERY_LINKS {
            let id = LinkId(rt.next_link.fetch_add(1, Ordering::Relaxed));
            rt.same_neighbour.lock().unwrap().remove(slot);
            links.push(DiscoveryLinkEntry {
                id,
                kind,
                transport,
                target: DiscoveryTarget::Adapter {
                    slot: slot.to_owned(),
                    link_id,
                },
                lan_dial: None,
            });
            Some((id, true))
        } else {
            None
        }
    }

    fn current_route_info(
        &self,
        destination: NodeId,
    ) -> Option<(pathweft_core::discovery::Code, LinkId)> {
        let rt = self.discovery.as_ref()?;
        let engine = rt.engine.lock().unwrap();
        Some((
            engine.route_label(destination)?,
            engine.first_link(destination)?,
        ))
    }
    fn current_route_label(&self, destination: NodeId) -> Option<pathweft_core::discovery::Code> {
        self.current_route_info(destination).map(|(label, _)| label)
    }
    fn current_route_link(&self, destination: NodeId) -> Option<LinkId> {
        self.current_route_info(destination).map(|(_, link)| link)
    }
    fn route_link_quiet(&self, link: LinkId) -> bool {
        let Some(rt) = &self.discovery else {
            return false;
        };
        let now = rt.now();
        rt.engine
            .lock()
            .unwrap()
            .link_heard_at(link)
            .is_some_and(|at| now.saturating_sub(at) >= 10_000)
    }

    fn is_live_ble_prepared(&self, prepared: &Prepared) -> Option<u64> {
        match &prepared.stream {
            PreparedStream::Protected(handle)
                if self.discovery_link_kind(prepared.link)
                    == Some(pathweft_core::discovery::LinkKind::Ble)
                    && self.links.adapter_live(handle.id()) =>
            {
                Some(handle.id())
            }
            _ => None,
        }
    }

    fn note_ble_flight_confirmed(&self, confirmed_id: Uuid, source: NodeId, now: u64) {
        let route_label = self.current_route_label(source);
        let removed_any = {
            let mut tracker = self.ble_flights.lock().unwrap();
            let mut removed = Vec::new();
            tracker.flights.retain(|f| {
                if f.envelope_id == confirmed_id || f.message_id == confirmed_id {
                    removed.push((f.link_id, f.seq));
                    false
                } else {
                    true
                }
            });
            if !removed.is_empty() {
                for (link_id, seq) in &removed {
                    for flight in &mut tracker.flights {
                        if flight.link_id == *link_id && flight.seq > *seq {
                            flight.wait_start_ms = flight.wait_start_ms.max(now);
                        }
                    }
                }
                if let Some(label) = route_label {
                    tracker.queried_routes.retain(|_, queried| {
                        !(queried.destination == source && queried.label == label)
                    });
                }
            }
            !removed.is_empty()
        };
        if removed_any {
            self.outbox_wake.notify_one();
        }
    }

    fn note_ble_link_down(&self, link_id: u64) {
        let lost: Vec<Uuid> = {
            let mut tracker = self.ble_flights.lock().unwrap();
            let mut lost = Vec::new();
            tracker.flights.retain(|f| {
                if f.link_id == link_id {
                    lost.push(f.envelope_id);
                    false
                } else {
                    true
                }
            });
            lost
        };
        if !lost.is_empty() {
            // Frames queued on the closed link will not be answered. Mark them unconfirmed
            // at once so their receipt wait does not keep newer texts of the same contact
            // waiting for a dead link; E-71 keeps the newer texts behind them in order.
            let mut outbox = self.outbox.lock().unwrap();
            for id in lost {
                let _ = outbox.unconfirmed(id, Failure::WriteFailed);
            }
            drop(outbox);
            self.outbox_wake.notify_one();
        }
    }

    fn ble_outbox_schedule(&self, now: u64) -> BleOutboxSchedule {
        let snapshot = self.outbox.lock().unwrap().ble_flight_snapshot(now);
        let (inflight_per_link, wait_starts) = {
            let mut tracker = self.ble_flights.lock().unwrap();
            tracker
                .flights
                .retain(|f| snapshot.in_flight.contains(&f.envelope_id));
            tracker
                .queried_routes
                .retain(|mid, _| snapshot.waiting_msgs.contains(mid));
            tracker
                .last_route_resend_ms
                .retain(|mid, _| snapshot.waiting_msgs.contains(mid));
            let mut per_link: HashMap<u64, usize> = HashMap::new();
            let mut wait_starts: HashMap<Uuid, u64> = HashMap::new();
            for f in &tracker.flights {
                *per_link.entry(f.link_id).or_default() += 1;
                wait_starts.insert(f.envelope_id, f.wait_start_ms);
            }
            (per_link, wait_starts)
        };
        let mut dest_ble_link = HashMap::new();
        if let Some(rt) = &self.discovery {
            for dest in snapshot.queued_dests {
                if self.router.lock().unwrap().next_hop(&dest).is_some() {
                    continue;
                }
                let ble_link = {
                    let engine = rt.engine.lock().unwrap();
                    engine.first_link(dest).filter(|link| {
                        engine.link_kind(*link) == Some(pathweft_core::discovery::LinkKind::Ble)
                    })
                };
                let Some(link) = ble_link else {
                    continue;
                };
                if let Some((DiscoveryTarget::Adapter { link_id, .. }, _)) = rt.target(link)
                    && self.links.adapter_live(link_id)
                {
                    dest_ble_link.insert(dest, link_id);
                }
            }
        }
        BleOutboxSchedule {
            inflight_per_link,
            wait_starts,
            dest_ble_link,
            broken_link_queues: snapshot.broken_link_queues,
        }
    }

    async fn adapter_link_down(&self, link: LinkId, dynamic: bool, link_id: u64) {
        self.note_ble_link_down(link_id);
        let Some(rt) = &self.discovery else {
            return;
        };
        if dynamic {
            let mut links = rt.links.lock().unwrap();
            if let Some(pos) = links.iter().position(|entry| {
                entry.id == link
                    && matches!(&entry.target, DiscoveryTarget::Adapter { link_id: lid, .. } if *lid == link_id)
            }) {
                links.remove(pos);
            }
        }
        self.discover(Input::LinkDown { link }).await;
    }

    fn dropped(&self, packet: &Envelope, reason: DropReason) -> Result<()> {
        if reason == DropReason::Duplicate {
            self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
        }
        self.emit(
            "dropped",
            json!({"message_id":packet.id, "reason":reason.as_str()}),
        );
        if reason == DropReason::Duplicate {
            Ok(())
        } else {
            bail!("packet dropped: {}", reason.as_str())
        }
    }

    async fn transmit(&self, packet: &Envelope, hop: RouteHop, relay: bool) -> Result<()> {
        let bytes = serde_json::to_vec(packet)?;
        self.nearby_private_addr(hop.via);
        self.links
            .send_hop(hop.via, hop.expected_peer, bytes)
            .await?;
        if relay {
            self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
        }
        self.emit(
            if relay { "forwarded" } else { "originated" },
            json!({"message_id":packet.id,"source":packet.source,"destination":packet.destination,
                "remaining_hops":packet.remaining_hops,"via":hop.via}),
        );
        Ok(())
    }

    async fn transmit_protected_handle(
        &self,
        packet: &Envelope,
        via: SocketAddr,
        relay: bool,
        handle: OutboundHandle,
    ) -> Result<()> {
        self.transmit_protected_handle_as(packet, via, relay, handle, false)
            .await
    }

    /// `block_exempt` is the typed group-message exception (D-42): the packet is a group
    /// message copy, receipt, query, probe or content-free shared-group catch-up reply.
    async fn transmit_protected_handle_as(
        &self,
        packet: &Envelope,
        via: SocketAddr,
        relay: bool,
        handle: OutboundHandle,
        block_exempt: bool,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(packet)?;
        if !relay && !block_exempt {
            self.refuse_blocked(&packet.destination)?;
        }
        self.nearby_private_addr(via);
        handle.send_frame(bytes).await?;
        if relay {
            self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
        }
        self.emit(
            if relay { "forwarded" } else { "originated" },
            json!({"message_id":packet.id,"source":packet.source,"destination":packet.destination,
                "remaining_hops":packet.remaining_hops,"via":via}),
        );
        Ok(())
    }

    async fn connect_protected_for_send(
        &self,
        hop: RouteHop,
        message_id: Uuid,
        deadline: Instant,
    ) -> Result<OutboundHandle> {
        timeout_at(deadline, async {
            loop {
                match self.links.ensure_hop(hop.via, hop.expected_peer).await {
                    Ok(handle) => return Ok(handle),
                    Err(err) if err.is_auth_failure() => {
                        return Err(anyhow::Error::new(err));
                    }
                    Err(_) => {}
                }
                sleep(CONNECT_RETRY_DELAY).await;
                self.counters
                    .connect_retries
                    .fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "connect_retry",
                    json!({"message_id":message_id,"via":hop.via}),
                );
            }
        })
        .await
        .context("next hop unavailable before send deadline")?
    }

    /// True when this node uses discovery for a destination that has no manual route.
    fn discovery_applies(&self, action: &Action<RouteHop>, destination: &NodeId) -> bool {
        self.discovery.is_some()
            && matches!(action, Action::Drop(DropReason::NoRoute))
            && self.contact(destination).is_some()
    }

    /// Send a locally created envelope. Returns whether a discovered path was used.
    async fn originate(&self, packet: Envelope, deadline: Option<Instant>) -> Result<bool> {
        self.originate_tracked(packet, deadline, None).await
    }

    /// [`State::originate`], and when `written` is given it is set to true SYNCHRONOUSLY just
    /// before the first await that can write a byte of the envelope to any connection. A failure
    /// seen while it is still false proves that no byte of the envelope left this node (routing
    /// failed, no route, route discovery failed, the connect failed or timed out), which is what
    /// lets a direct `Secure` send give its message number back.
    async fn originate_tracked(
        &self,
        packet: Envelope,
        deadline: Option<Instant>,
        written: Option<&AtomicBool>,
    ) -> Result<bool> {
        self.originate_tracked_move(packet, deadline, written, false)
            .await
    }

    async fn originate_tracked_move(
        &self,
        mut packet: Envelope,
        deadline: Option<Instant>,
        written: Option<&AtomicBool>,
        record_out: bool,
    ) -> Result<bool> {
        let action = self
            .router
            .lock()
            .unwrap()
            .route(&mut packet, Origin::Local)?;
        if self.discovery_applies(&action, &packet.destination) {
            self.originate_discovered(&packet, deadline.is_some(), written, record_out)
                .await?;
            return Ok(true);
        }
        let note_fixed = || {
            if record_out {
                self.view.moved_out(
                    packet.id,
                    packet.destination,
                    outbox::now_ms().unwrap_or(0),
                    Some(network_view::MoveOver::Fixed),
                    false,
                );
            }
        };
        match action {
            Action::Forward(hop) => {
                if let Some(deadline) = deadline {
                    let handle = self
                        .connect_protected_for_send(hop, packet.id, deadline)
                        .await?;
                    mark_written(written);
                    note_fixed();
                    self.transmit_protected_handle(&packet, hop.via, false, handle)
                        .await?;
                } else {
                    mark_written(written);
                    note_fixed();
                    self.transmit(&packet, hop, false).await?;
                }
                Ok(false)
            }
            Action::Drop(reason) => self.dropped(&packet, reason).map(|()| false),
            Action::Deliver => bail!("local self-delivery is not supported"),
        }
    }

    async fn originate_discovered(
        &self,
        packet: &Envelope,
        wait: bool,
        written: Option<&AtomicBool>,
        record_out: bool,
    ) -> Result<()> {
        let rt = self.discovery.as_ref().context("discovery is disabled")?;
        let destination = packet.destination;
        loop {
            // Register interest first so a route event during the attempt is not missed.
            let changed = rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            match self.open_discovered(packet).await? {
                Opened::Ready(prepared) => {
                    self.refuse_blocked(&packet.destination)?;
                    mark_written(written);
                    if record_out {
                        let over = self
                            .discovery_link_kind(prepared.link)
                            .map(network_view::MoveOver::from_link_kind);
                        self.view.moved_out(
                            packet.id,
                            packet.destination,
                            outbox::now_ms().unwrap_or(0),
                            over,
                            false,
                        );
                    }
                    return self.finish_discovered(packet, prepared).await;
                }
                Opened::ConnectFailed if wait => sleep(CONNECT_RETRY_DELAY).await,
                Opened::ConnectFailed => bail!("discovered next hop unreachable"),
                Opened::NoRoute => {
                    let summary = self.discover(Input::Want { destination }).await;
                    if !wait {
                        bail!("no route yet (discovering)");
                    }
                    if summary.failed.contains(&destination) {
                        bail!("route discovery failed");
                    }
                    if !summary.found.contains(&destination) {
                        changed.await;
                    }
                }
            }
        }
    }

    /// Feed one input to the state machine and carry out everything it asks for.
    /// `Deliver` outputs are returned for the caller to process.
    async fn discover(&self, input: Input) -> Summary {
        let mut summary = Summary::default();
        let mut queue = VecDeque::from([input]);
        self.discover_queue(&mut queue, &mut summary).await;
        summary
    }

    async fn discover_queue(&self, queue: &mut VecDeque<Input>, summary: &mut Summary) {
        let mut steps = 0;
        while let Some(input) = queue.pop_front() {
            steps += 1;
            if steps > MAX_DISCOVERY_STEPS {
                break;
            }
            let relaying = matches!(input, Input::Frame { .. });
            let stepped = self.step(input);
            let sent_links = stepped.sent_links.clone();
            // Activity first (B5): the neighbour can react to the frame itself
            // before our own send path finishes carrying it out.
            for link in sent_links {
                self.nearby_note_activity(link);
            }
            self.carry_out(stepped, relaying, queue, summary).await;
        }
    }

    /// Do what a [`State::step`] asks for. New inputs go into `queue`.
    async fn carry_out(
        &self,
        stepped: Stepped,
        relaying: bool,
        queue: &mut VecDeque<Input>,
        summary: &mut Summary,
    ) {
        self.apply(stepped.outputs, stepped.sending, relaying, queue, summary)
            .await;
        if stepped.new_neighbour {
            let waiting = self.waiting_contacts();
            queue.extend(waiting.map(|destination| Input::Want { destination }));
        }
    }

    /// E-56: the contacts to search for when a neighbour appears, because something waits for
    /// them and no route was set by hand.
    fn waiting_contacts(&self) -> impl Iterator<Item = NodeId> {
        let now = outbox::now_ms().unwrap_or(0);
        let mut waiting = self.outbox.lock().unwrap().waiting_contacts(now);
        waiting.retain(|to| {
            self.contact(to).is_some() && self.router.lock().unwrap().next_hop(to).is_none()
        });
        waiting.into_iter().take(SEARCH_WAITING_CONTACTS)
    }

    /// E-56: a path to these contacts was just found. What waits for them goes out now, not after
    /// the rest of its pause.
    fn contacts_reached(&self, contacts: &[NodeId]) {
        self.item_route_found();
        for contact in contacts {
            self.poke_group_message_rows_for_route(*contact);
        }
        let Ok(now) = outbox::now_ms() else {
            return;
        };
        let mut any_reached = false;
        for contact in contacts {
            {
                let mut activity = self.contact_activity.lock().unwrap();
                let last = &mut activity.entry(*contact).or_default().last_reached_ms;
                if last.is_some_and(|at| at <= now && now < at + REACHED_AGAIN_MS) {
                    continue;
                }
                *last = Some(now);
            }
            any_reached = true;
            if self.hello_preempted.lock().unwrap().remove(contact) {
                self.hello_reached_bypass.lock().unwrap().insert(*contact);
            }
            let due = self.outbox.lock().unwrap().contact_reached(*contact, now);
            if due.is_ok_and(|due| due > 0) {
                self.outbox_wake.notify_one();
            }
        }
        if any_reached && self.sessions.is_some() {
            self.hello_wake.notify_one();
        }
    }

    /// E-115: a route set by hand to `contact` just changed. What waits for them goes out
    /// on the new route now, not after the rest of its pause on the old one.
    fn route_changed(&self, contact: NodeId) {
        self.item_route_found();
        let Ok(now) = outbox::now_ms() else {
            return;
        };
        let due = self
            .outbox
            .lock()
            .unwrap()
            .contact_route_changed(contact, now);
        if due.is_ok_and(|due| due > 0) {
            self.outbox_wake.notify_one();
        }
    }

    /// Tests only: let `ms` pass on the discovery engine's clock, then run its timers.
    #[cfg(test)]
    async fn pass_discovery_time(&self, ms: u64) {
        if let Some(rt) = &self.discovery {
            rt.skew.fetch_add(ms, Ordering::Relaxed);
            self.discover(Input::Tick).await;
        }
    }

    /// Tests only: let `ms` pass on the discovery engine's clock without running anything.
    #[cfg(test)]
    fn skew_discovery_clock(&self, ms: u64) {
        if let Some(rt) = &self.discovery {
            rt.skew.fetch_add(ms, Ordering::Relaxed);
        }
    }

    /// Tests only: let `ms` pass on the discovery engine's clock and run its timers, without
    /// waiting for anything that they send. Whether they want a silent link closed.
    #[cfg(test)]
    fn tick_discovery_clock(&self, ms: u64) -> bool {
        self.skew_discovery_clock(ms);
        let outputs = self.step(Input::Tick).outputs;
        outputs
            .iter()
            .any(|o| matches!(o, Output::CloseSilent { .. }))
    }

    /// Something arrived on a discovery link, also what the engine does not read.
    fn discovery_arrived(&self, link: LinkId) {
        if let Some(rt) = &self.discovery {
            let mut engine = rt.engine.lock().unwrap();
            engine.arrived(rt.now(), link);
        }
    }

    /// Run the state machine; counters are persisted before any send of the same batch.
    ///
    /// The frames get their places in the queues of their links here, in the order of the
    /// decisions (E-58). Otherwise a message could overtake the answer that opens its path, and
    /// the neighbour would drop it. Only the message's hop of a [`Input::SendEnvelope`] stays in
    /// `outputs`: its caller checks the link first. A question that is due in the same step is
    /// sent like any other frame.
    fn step(&self, input: Input) -> Stepped {
        self.step_if(input, false)
    }

    /// Bring up a link at start, unless the engine already has it up. An adapter
    /// whose slot equals a configured address shares that entry, and its attach has
    /// then brought the link up with the handshake; a second bring-up would lose it.
    async fn bring_up_at_start(&self, link: LinkId, kind: LinkKind) {
        let handshake = None;
        let stepped = self.step_if(
            Input::LinkUp {
                link,
                kind,
                handshake,
            },
            true,
        );
        let (mut queue, mut summary) = (VecDeque::new(), Summary::default());
        self.carry_out(stepped, false, &mut queue, &mut summary)
            .await;
        self.discover_queue(&mut queue, &mut summary).await;
    }

    /// [`State::step`]; with `only_new`, a `LinkUp` for a link that is already up
    /// does nothing (checked under the engine lock).
    fn step_if(&self, input: Input, only_new: bool) -> Stepped {
        let Some(rt) = &self.discovery else {
            return Stepped::default();
        };
        let keep_hop = matches!(input, Input::SendEnvelope { .. });
        let mut engine = rt.engine.lock().unwrap();
        if only_new
            && let Input::LinkUp { link, .. } = &input
            && engine.link_kind(*link).is_some()
        {
            return Stepped::default();
        }
        let now = rt.now();
        let bound = engine.bound_links(now);
        let before = engine.routes(now);
        let before_spares = engine.spare_labels();
        let link_changed = match &input {
            Input::LinkUp { link, kind, .. } => {
                Some((*link, *kind, true, engine.link_kind(*link).is_none()))
            }
            Input::LinkDown { link } => engine
                .link_kind(*link)
                .map(|kind| (*link, kind, false, true)),
            _ => None,
        };
        let mut outputs = engine.handle(now, input);
        let bound_after = engine.bound_links(now);
        let new_neighbour = bound_after.iter().any(|l| !bound.contains(l));
        let after = engine.routes(now);
        let found: HashMap<_, _> = after
            .keys()
            .filter(|contact| !before.contains_key(contact))
            .filter_map(|contact| Some((*contact, engine.path(*contact)?)))
            .collect();
        if outputs.iter().any(|o| matches!(o, Output::CountersChanged)) {
            match rt.persist(&engine.counters()) {
                Ok(()) => engine.counters_saved(),
                Err(error) => {
                    outputs.retain(|o| !matches!(o, Output::Send { .. }));
                    self.emit(
                        "discovery_error",
                        json!({"error":format!("could not persist discovery counters: {error:#}")}),
                    );
                }
            }
        }
        let mut stepped = Stepped {
            new_neighbour,
            ..Stepped::default()
        };
        for output in outputs {
            if let Output::Send { link, frame } = &output
                && matches!(frame, Frame::Hop { .. })
                && !frame.is_question()
            {
                stepped.sent_links.push(*link);
            }
            match output {
                Output::Send { link, frame }
                    if !(keep_hop
                        && matches!(frame, Frame::Hop { .. })
                        && !frame.is_question()) =>
                {
                    stepped.sending.extend(self.start_sending(
                        rt,
                        link,
                        frame,
                        bound_after.contains(&link),
                    ));
                }
                other => stepped.outputs.push(other),
            }
        }
        drop(engine);
        if new_neighbour {
            // A phone's timers stand still while its processor sleeps, so a waiting message can be
            // overdue without the worker noticing (E-53). It looks at the clock again now.
            self.outbox_wake.notify_one();
            self.view.new_neighbour();
        }
        if !found.is_empty() {
            // Somebody may wait for a path that the contact has opened.
            rt.changed.notify_waiters();
        }
        self.contacts_reached(&found.keys().copied().collect::<Vec<_>>());
        if let Some((link, kind, opened, log)) = link_changed {
            let transport = opened.then(|| rt.link_transport(link)).flatten();
            self.view.link_changed(link, kind, transport, opened, log);
        }
        self.paths_changed(&before, &after, &before_spares, &found);
        stepped
    }

    fn start_sending(
        &self,
        rt: &DiscoveryRuntime,
        link: LinkId,
        frame: Frame,
        bound: bool,
    ) -> Option<Sending> {
        let DiscoveryLinkEntry {
            target, lan_dial, ..
        } = rt.link_entry(link)?;
        let label = target.label();
        let bytes = frame.to_bytes().ok()?;
        let links = self.links.clone();
        let sent: SentFuture = match target {
            DiscoveryTarget::Adapter { slot, .. } => {
                let open = links.lookup_adapter(&slot, None).ok().flatten();
                let written = open.map(|handle| handle.queue_relay_frame(bytes));
                Box::pin(async move {
                    match written {
                        Some(written) => written.await.is_ok(),
                        None => false,
                    }
                })
            }
            DiscoveryTarget::Tcp {
                address,
                expected_peer,
            } => match links.live_tcp(address, expected_peer) {
                Some(handle) => {
                    let written = handle.queue_relay_frame(bytes);
                    Box::pin(async move { written.await.is_ok() })
                }
                None if let Some(dial) = lan_dial => Box::pin(async move {
                    let key = PoolKey {
                        addr: address,
                        expected_peer,
                    };
                    match dial.open(&links, key, bound).await {
                        Ok(handle) => handle.send_relay_frame(bytes).await.is_ok(),
                        Err(_) => false,
                    }
                }),
                None => Box::pin(async move {
                    let sent = links.send_hop(address, expected_peer, bytes).await;
                    sent.is_ok()
                }),
            },
        };
        Some(Sending {
            link,
            frame,
            label,
            sent,
        })
    }

    async fn apply(
        &self,
        outputs: Vec<Output>,
        sending: Vec<Sending>,
        relaying: bool,
        queue: &mut VecDeque<Input>,
        summary: &mut Summary,
    ) {
        let Some(rt) = &self.discovery else {
            return;
        };
        let mut sends = JoinSet::new();
        for Sending {
            link,
            frame,
            label,
            sent,
        } in sending
        {
            // A relay records only the label and size: it never opens a hop.
            let relayed = match (&frame, relaying) {
                (Frame::Hop { label, sealed, .. }, true) if !frame.is_question() => {
                    Some((hex::encode(label.0), sealed.len()))
                }
                _ => None,
            };
            sends.spawn(async move { (link, frame, label, relayed, sent.await) });
        }
        for output in outputs {
            match output {
                Output::Send { .. } => {} // Only `open_discovered` gets one, and takes it out.
                Output::RouteFound { destination } => {
                    summary.found.push(destination);
                    self.emit("route_found", json!({"destination":destination}));
                    rt.changed.notify_waiters();
                    if self.links.adapter_count() > 0
                        && (self.invitations.needs_contact(destination)
                            || self.groups.shares_group(self.identity.id(), destination))
                    {
                        let _ = self.probe_group_candidate(destination).await;
                    }
                }
                Output::RouteFailed { destination } => {
                    summary.failed.push(destination);
                    self.emit("route_failed", json!({"destination":destination}));
                    rt.changed.notify_waiters();
                }
                Output::RouteInvalidated { destination } => {
                    self.emit("route_invalidated", json!({"destination":destination}));
                    rt.changed.notify_waiters();
                }
                Output::NoRoute { .. } => summary.no_route = true,
                Output::SameNeighbour { links } => rt.note_same_neighbour(&links),
                Output::CloseLink { link } => self.close_adapter_link(rt, link, true),
                Output::CloseSilent { link } => self.close_adapter_link(rt, link, false),
                Output::Deliver { envelope } => summary.deliver.push(envelope),
                Output::DeliverDatagram {
                    source,
                    bytes,
                    hops_used,
                } => summary.datagrams.push((source, bytes, hops_used)),
                Output::CountersChanged => {}
            }
        }
        while let Some(done) = sends.join_next().await {
            let Ok((link, frame, addr, relayed, sent)) = done else {
                continue;
            };
            if sent {
                if matches!(
                    frame,
                    Frame::Hop {
                        hops_left: Some(_),
                        ..
                    }
                ) {
                    summary.sent_datagram = true;
                }
                if let Some((label, sealed_bytes)) = relayed {
                    self.counters.forwarded.fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "forwarded",
                        json!({"label":label,"sealed_bytes":sealed_bytes,"via":addr,"discovered":true}),
                    );
                }
            } else if matches!(frame, Frame::Hop { .. }) {
                queue.push_back(Input::ForwardFailed { link, frame });
            }
        }
    }

    /// End an adapter's link, because its neighbour has another one to us (E-40) or because it no
    /// longer carries both directions. The adapter sees an ordinary end and frees the seat.
    fn close_adapter_link(&self, rt: &DiscoveryRuntime, link: LinkId, second: bool) {
        let Some((DiscoveryTarget::Adapter { slot, link_id }, _)) = rt.target(link) else {
            return;
        };
        if let Ok(Some(handle)) = self.links.lookup_adapter(&slot, None)
            && handle.id() == link_id
        {
            if second {
                let stays = rt.also_on(&slot);
                self.emit("second_link_closed", json!({"slot": slot, "stays": stays}));
            } else {
                self.check.telemetry.record_ble_silent_closed(); // testing telemetry (D-118)
                self.emit("silent_link_closed", json!({"slot": slot}));
            }
            tokio::spawn(async move { handle.close().await });
        }
    }

    /// Ask discovery to wrap and address `packet`, then connect to the first link
    /// before anything is written, so a failed connect never risks a duplicate.
    async fn open_discovered(&self, packet: &Envelope) -> Result<Opened> {
        let rt = self.discovery.as_ref().context("discovery is disabled")?;
        let stepped = self.step(Input::SendEnvelope {
            destination: packet.destination,
            envelope: packet.clone(),
        });
        let mut hop = None;
        let mut rest = Vec::new();
        for output in stepped.outputs {
            match output {
                Output::Send {
                    link,
                    frame: frame @ Frame::Hop { .. },
                } if hop.is_none() => hop = Some((link, frame)),
                other => rest.push(other),
            }
        }
        let mut summary = Summary::default();
        let mut queue = VecDeque::new();
        self.apply(rest, stepped.sending, false, &mut queue, &mut summary)
            .await;
        self.discover_queue(&mut queue, &mut summary).await;
        let Some((link, frame)) = hop else {
            return Ok(Opened::NoRoute);
        };
        let DiscoveryLinkEntry {
            target, lan_dial, ..
        } = rt.link_entry(link).context("unknown discovery link")?;
        let addr_label = target.label();
        let opened = match target {
            DiscoveryTarget::Tcp {
                address,
                expected_peer,
            } => {
                let open = async {
                    if let Some(dial) = lan_dial {
                        let bound = rt
                            .engine
                            .lock()
                            .unwrap()
                            .bound_links(rt.now())
                            .contains(&link);
                        let key = PoolKey {
                            addr: address,
                            expected_peer,
                        };
                        dial.open(&self.links, key, bound).await
                    } else {
                        self.links.ensure_hop(address, expected_peer).await
                    }
                };
                timeout(IO_TIMEOUT, open).await.ok().and_then(Result::ok)
            }
            DiscoveryTarget::Adapter { slot, .. } => {
                self.links.lookup_adapter(&slot, None).ok().flatten()
            }
        };
        if let Some(handle) = opened {
            return Ok(Opened::Ready(Box::new(Prepared {
                link,
                frame,
                stream: PreparedStream::Protected(handle),
                addr: addr_label,
            })));
        }
        self.discover(Input::ForwardFailed { link, frame }).await;
        Ok(Opened::ConnectFailed)
    }

    async fn finish_discovered(&self, packet: &Envelope, prepared: Box<Prepared>) -> Result<()> {
        self.finish_discovered_as(packet, prepared, false).await
    }

    async fn finish_discovered_as(
        &self,
        packet: &Envelope,
        prepared: Box<Prepared>,
        block_exempt: bool,
    ) -> Result<()> {
        if !block_exempt {
            self.refuse_blocked(&packet.destination)?;
        }
        let Prepared {
            link,
            frame,
            stream,
            addr,
        } = *prepared;
        let written = async {
            let bytes = frame.to_bytes()?;
            match stream {
                PreparedStream::Protected(handle) => handle.send_frame(bytes).await,
            }
        }
        .await;
        if let Err(error) = written {
            self.discover(Input::ForwardFailed { link, frame }).await;
            return Err(error.context("discovered next-hop write failed"));
        }
        self.emit(
            "originated",
            json!({"message_id":packet.id,"source":packet.source,"destination":packet.destination,
                "remaining_hops":packet.remaining_hops,"via":addr,"discovered":true}),
        );
        Ok(())
    }

    fn discovery_arrival_over(&self, link: Option<LinkId>) -> Option<network_view::MoveOver> {
        let rt = self.discovery.as_ref()?;
        let engine = rt.engine.lock().unwrap();
        let id = link?;
        engine
            .link_kind(id)
            .map(network_view::MoveOver::from_link_kind)
    }

    fn legacy_arrival_over(
        &self,
        packet: &Envelope,
        link: Option<&LinkContext>,
    ) -> Option<network_view::MoveOver> {
        if let Some(id) = link.and_then(LinkContext::discovery_link) {
            return self
                .discovery_link_kind(id)
                .map(network_view::MoveOver::from_link_kind);
        }
        self.router
            .lock()
            .unwrap()
            .next_hop(&packet.source)
            .is_some()
            .then_some(network_view::MoveOver::Fixed)
    }

    /// Handle one discovery frame from the network; deliveries go through the normal receive path.
    /// `link` identifies the arrival when the transport can map it to one discovery link.
    async fn discovery_frame(&self, link: Option<LinkId>, frame: Frame) -> Result<()> {
        ensure!(self.discovery.is_some(), "discovery is not enabled");
        let arrival = matches!(frame, Frame::Hop { .. })
            .then(|| self.discovery_arrival_over(link))
            .flatten();
        let summary = self.discover(Input::Frame { link, frame }).await;
        for (source, bytes, hops) in summary.datagrams {
            let allow_open = self.mailbox.is_some()
                && self
                    .mailbox_route_contacts
                    .read()
                    .unwrap()
                    .contains(&source);
            self.mailbox_network
                .incoming(source, bytes, hops, allow_open);
        }
        let mut result = Ok(());
        for envelope in summary.deliver {
            if let Err(error) = self.received_on_over(envelope, None, arrival).await {
                result = Err(error);
            }
        }
        result
    }

    pub(crate) async fn send_mailbox_datagram(
        &self,
        peer: NodeId,
        bytes: Vec<u8>,
        max_hops: u8,
    ) -> Result<()> {
        let rt = self
            .discovery
            .as_ref()
            .context("mailbox discovery is disabled")?;
        loop {
            let changed = rt.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if rt.engine.lock().unwrap().has_route(peer) {
                break;
            }
            ensure!(
                self.mailbox_route_key
                    .is_some_and(|key| key.node_id() == peer),
                "mailbox return route is closed"
            );
            let summary = self.discover(Input::Want { destination: peer }).await;
            ensure!(
                !summary.failed.contains(&peer),
                "mailbox relay route pending"
            );
            if !summary.found.contains(&peer) {
                changed.await;
            }
        }
        let summary = self
            .discover(Input::SendDatagram {
                destination: peer,
                bytes,
                max_hops,
            })
            .await;
        ensure!(summary.sent_datagram, "mailbox next hop unavailable");
        Ok(())
    }

    async fn mailbox_transport(
        &self,
        relay: MailboxRelay,
    ) -> Result<mailbox::protocol::Transport<'_>> {
        if let Some(address) = relay.address {
            let auth_cfg = self.links.auth_config_outbound(Some(relay.public_key));
            let link_res = timeout(TCP_HANDSHAKE_TIMEOUT, async {
                let stream = TcpStream::connect(address).await?;
                ProtectedStream::connect_initiator(stream, auth_cfg).await
            })
            .await;
            let link = match link_res {
                Ok(Ok(link)) => link,
                Ok(Err(err)) => {
                    if err.is_auth_failure() {
                        self.links.record_auth_failure(&address.to_string(), &err);
                    }
                    return Err(anyhow::Error::new(err));
                }
                Err(_) => bail!("protected mailbox connection/handshake timed out"),
            };
            return Ok(mailbox::protocol::Transport::Protected(Box::new(link)));
        }
        ensure!(
            self.mailbox_route_key == Some(relay.public_key),
            "pin a mailbox discovery route and its separate identity first"
        );
        let circuit = mailbox::routed::Circuit::client(self, relay.public_key.node_id())?;
        Ok(mailbox::protocol::Transport::Discovered(circuit))
    }

    #[cfg(test)]
    fn accept_receipt(&self, message_id: Uuid, source: NodeId, receipt_id: Uuid) -> Result<()> {
        self.accept_receipt_over(message_id, source, receipt_id, None)
    }

    fn accept_receipt_over(
        &self,
        message_id: Uuid,
        source: NodeId,
        receipt_id: Uuid,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<()> {
        let (immediate, immediate_class) = {
            let mut pending = self.pending.lock().unwrap();
            if pending
                .get(&message_id)
                .is_some_and(|p| p.recipient == source)
            {
                let own_text = pending.remove(&message_id).is_some_and(|p| {
                    let own = p.own_text;
                    let _ = p.reply.send(receipt_id);
                    own
                });
                (true, own_text.then_some(outbox::MoveClass::OwnText))
            } else {
                (false, None)
            }
        };
        let (own_text, move_class) = if immediate {
            (true, immediate_class)
        } else {
            let outbox = self.outbox.lock().unwrap();
            (
                outbox.is_for_own_text(message_id, source),
                outbox.move_class_for_receipt(message_id, source),
            )
        };
        let durable = if immediate {
            false
        } else {
            let entry = self
                .outbox
                .lock()
                .unwrap()
                .group_entry_for_receipt(message_id, source)
                .cloned();
            if let Some(entry) = entry {
                // Group commits take blocks and contacts before outbox. Open the saved payload
                // without the outbox lock, then recheck the current row before confirming it.
                let blocks = self.blocks.lock().unwrap();
                let contacts = self.contacts.read().unwrap();
                let Some(&key) = contacts.get(&source).filter(|_| !blocks.contains(&source)) else {
                    return Ok(());
                };
                let Ok(group) = entry.group_id(&self.identity, key) else {
                    return Ok(());
                };
                let mut outbox = self.outbox.lock().unwrap();
                if !outbox
                    .group_entry_for_receipt(message_id, source)
                    .is_some_and(|current| current.packet.id == entry.packet.id)
                    || !self.groups.allows_replacement(group, source, &contacts)
                {
                    return Ok(());
                }
                // Keep the authorization guards through the durable confirmation.
                outbox.confirm(message_id, source, receipt_id)?
            } else {
                let mut outbox = self.outbox.lock().unwrap();
                if outbox.group_entry_for_receipt(message_id, source).is_some() {
                    return Ok(());
                }
                outbox.confirm(message_id, source, receipt_id)?
            }
        };
        if immediate || durable {
            self.note_ble_flight_confirmed(message_id, source, outbox::now_ms().unwrap_or(0));
            if durable {
                // A confirmed group copy is finished: its slot goes back (owner confirmed,
                // D-23; see `Outbox::sweep_group_entries`).
                if let Ok(now) = outbox::now_ms() {
                    let _ = self.outbox.lock().unwrap().sweep_group_entries(now);
                }
                self.outbox_wake.notify_one();
                if self.sessions.is_some() {
                    // A confirmed Hello is marked acknowledged and its entry cleared.
                    self.hello_wake.notify_one();
                }
            }
            self.counters.receipts.fetch_add(1, Ordering::Relaxed);
            if own_text && !internet_origin() {
                self.view.confirmed(source);
            }
            if let Some(class) = move_class {
                let over = if internet_origin() {
                    Some(network_view::MoveOver::Internet)
                } else {
                    arrival
                };
                self.view
                    .moved_in(message_id, source, over, class == outbox::MoveClass::Check);
            }
            self.emit(
                "delivery_confirmed",
                json!({"message_id":message_id,"recipient":source}),
            );
        } else {
            self.counters
                .ignored_receipts
                .fetch_add(1, Ordering::Relaxed);
            self.emit(
                "ignored_receipt",
                json!({"message_id":message_id,"source":source}),
            );
        }
        Ok(())
    }

    /// Save plain text in the inbox. `plain_after_secure` marks text that arrived after a `Secure`
    /// message from the same contact was accepted: it is stored and receipted all the same (it is
    /// authenticated by the outer envelope and may be an older plain outbox entry of the peer),
    /// but the record, the app event and the counters say so.
    /// `(handled, is_new)`: a duplicate is still handled (receipted again) but is not new
    /// authenticated traffic for E-121 pairing completion (M6).
    fn save_text(
        &self,
        key: PublicKey,
        packet: &Envelope,
        redelivery_id: Option<Uuid>,
        plain_after_secure: bool,
    ) -> Result<(bool, bool)> {
        self.expire_app_messages();
        let now = outbox::now_ms()?;
        // The inbox lock is released before a refusal is reported (the event sink may call back).
        let result = self.inbox.lock().unwrap().accept_flagged(
            &self.identity,
            key,
            packet,
            now,
            plain_after_secure,
        );
        let accepted = result.inspect_err(|error| self.note_inbox_refusal(error))?;
        self.router.lock().unwrap().confirm_delivery(packet.id);
        if let Some(redelivery_id) = redelivery_id {
            self.emit(
                "redelivery_received",
                json!({"message_id":packet.id,"redelivery_id":redelivery_id}),
            );
        }
        let mut is_new = false;
        match accepted {
            Acceptance::New {
                legacy_text,
                sent_at_ms,
            } => {
                is_new = true;
                self.counters.delivered.fetch_add(1, Ordering::Relaxed);
                if plain_after_secure {
                    self.counters
                        .plain_after_secure
                        .fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "plain_after_secure",
                        json!({"contact":packet.source,"message_id":packet.id}),
                    );
                }
                let mut details = json!({"message_id":packet.id});
                if let Some(sent) = storage::visible_sent_at_ms(sent_at_ms, now) {
                    details["sent_at_ms"] = json!(sent);
                }
                if plain_after_secure {
                    details["plain_after_secure"] = json!(true);
                }
                if let Some(text) = legacy_text {
                    details["source"] = json!(packet.source);
                    details["text"] = json!(text);
                    self.emit("text_received", details);
                // delivery check (D-94): reserved-channel texts are consumed and forgotten
                // by the check module and never emit this event.
                } else if !self.check_intercept(packet.source, packet.id, None, None) {
                    self.emit("app_text_received", details);
                }
            }
            Acceptance::Duplicate => {
                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
            }
            Acceptance::Forgotten => {
                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
                // delivery check (D-94): answer redelivered check messages whose receipt was lost.
                return Ok((self.check_was_received(packet.source, packet.id), false));
            }
        }
        Ok((true, is_new))
    }

    /// True when a `Secure` message from `contact` was accepted before (always false with the
    /// switch off): a plain text from it is then flagged `plain_after_secure`.
    async fn plain_after_secure(&self, contact: NodeId) -> Result<bool> {
        match &self.sessions {
            Some(sessions) => sessions.peer_secure_seen(contact).await,
            None => Ok(false),
        }
    }

    async fn accept_text(
        &self,
        key: PublicKey,
        packet: &Envelope,
        redelivery_id: Option<Uuid>,
    ) -> Result<bool> {
        let flagged = self.plain_after_secure(packet.source).await?;
        let (accepted, is_new) = self.save_text(key, packet, redelivery_id, flagged)?;
        if accepted {
            if is_new {
                self.pair_real_contact_traffic(key, "text").await;
            }
            if internet_origin() {
                self.item_store_note_internet_message(packet.source);
            }
            self.issue_receipt(key, packet.id).await?;
        }
        Ok(is_new)
    }

    fn save_contact_mailbox(
        &self,
        key: PublicKey,
        packet: &Envelope,
        update: &ContactMailbox,
        secure_label: Option<Label>,
    ) -> Result<bool> {
        ensure!(
            packet.source == key.node_id()
                && packet.destination == self.identity.id()
                && self.contact(&packet.source) == Some(key),
            "mailbox issuer is not pinned"
        );
        let verified = update.verify(key, self.identity.id())?;
        ensure!(
            secure_label.is_some() || verified.id == packet.id,
            "mailbox envelope id mismatch"
        );
        if self.is_blocked(&packet.source)
            || self
                .advertisements
                .lock()
                .unwrap()
                .contact_manual_only(packet.source)
        {
            return Ok(false);
        }
        let result =
            self.drops
                .lock()
                .unwrap()
                .accept_if(packet.source, verified, secure_label, || {
                    let blocks = self.blocks.lock().unwrap();
                    (!blocks.contains(&packet.source)).then_some(blocks)
                });
        if result.is_err() {
            self.emit(
                "contact_mailbox_storage_error",
                json!({"contact": packet.source}),
            );
        }
        self.outbox_wake.notify_one();
        result
    }

    async fn mailbox_secure_required(&self, contact: NodeId) -> Result<bool> {
        if let Some(sessions) = &self.sessions {
            return sessions.peer_secure_seen(contact).await;
        }
        let dir = SessionStore::dir_for(&self.control_socket)?;
        if !dir.try_exists()? {
            return Ok(false);
        }
        SessionStore::open(dir, self.identity.id(), MAX_CONTACTS)?
            .peer_secure_seen(contact)
            .await
    }

    async fn receive_plain_contact_mailbox(
        &self,
        key: PublicKey,
        packet: &Envelope,
        update: ContactMailbox,
    ) -> Result<()> {
        let accepted = if let Some(sessions) = &self.sessions {
            let guard = sessions.lock(packet.source).await?;
            !sessions.peer_secure_seen_locked(&guard)?
                && self.save_contact_mailbox(key, packet, &update, None)?
        } else {
            !self.mailbox_secure_required(packet.source).await?
                && self.save_contact_mailbox(key, packet, &update, None)?
        };
        if accepted {
            self.answer_contact_mailbox(key, packet.id, None).await?;
        }
        Ok(())
    }

    async fn answer_contact_mailbox(
        &self,
        key: PublicKey,
        id: Uuid,
        via: Option<u32>,
    ) -> Result<()> {
        let contact = key.node_id();
        if self.is_blocked(&contact)
            || self
                .advertisements
                .lock()
                .unwrap()
                .contact_manual_only(contact)
        {
            return Ok(());
        }
        let Some(was_secure) = self.drops.lock().unwrap().receipt(contact, id) else {
            return Ok(());
        };
        let must_secure = was_secure || self.mailbox_secure_required(contact).await?;
        let payload = if must_secure {
            let Some(sessions) = &self.sessions else {
                return Ok(());
            };
            let guard = sessions.lock(contact).await?;
            if self.is_blocked(&contact)
                || self.drops.lock().unwrap().receipt(contact, id).is_none()
            {
                return Ok(());
            }
            let Some(record) = sessions.reply_record_locked(&guard, via)? else {
                return Ok(());
            };
            let plaintext = Inner::Receipt { message_id: id }.to_bytes()?;
            let Some(sealed) =
                self.mint_on_locked(sessions, &guard, contact, record, &plaintext)?
            else {
                return Ok(());
            };
            Payload::secure(&sealed.header, &sealed.ciphertext)
        } else {
            Payload::Receipt { message_id: id }
        };
        let packet = self.identity.seal(key, payload)?;
        if !self.is_blocked(&contact) && self.drops.lock().unwrap().receipt(contact, id).is_some() {
            // The peer can ask again after a lost receipt or a missing return path.
            let _ = self.originate(packet, None).await;
        }
        Ok(())
    }

    #[cfg(test)]
    async fn received(&self, packet: Envelope) -> Result<()> {
        self.received_on(packet, None).await
    }

    #[cfg(test)]
    async fn received_on(&self, packet: Envelope, link: Option<&LinkContext>) -> Result<()> {
        self.received_on_over(packet, link, None).await
    }

    async fn received_on_over(
        &self,
        mut packet: Envelope,
        link: Option<&LinkContext>,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<()> {
        if packet.destination == self.identity.id() {
            if self.is_scoped_sender(&packet.source) {
                return self.receive_scoped(&packet, link).await;
            }
            if self.is_blocked(&packet.source) {
                // Count and report only what the blocked contact really sent: a forged source
                // fails here, as for any stranger. Opening the box changes no state.
                let key = self
                    .contact(&packet.source)
                    .context("sender has no pinned contact key")?;
                let Some(opened) = self.open_incoming(key, &packet)? else {
                    return Ok(());
                };
                // The one typed exception (D-42): group-message copies, receipts, receipt
                // queries and capability probes still cross a personal block. Ordinary text,
                // membership work, personal receipts and session acks stay blocked.
                if self.blocked_exception(key, &packet, &opened, link).await? {
                    return Ok(());
                }
                if opened.is_group_log() {
                    self.group_network.drop("blocked");
                }
                self.record_blocked_dropped(packet.source);
                return Ok(());
            }
            let key = self
                .receive_contact(&packet.source)
                .context("sender has no pinned contact key")?;
            let Some(payload) = self.open_incoming(key, &packet)? else {
                return Ok(());
            };
            self.contact_reconnected(packet.source, link, false);
            if self.contact(&packet.source).is_some()
                && let Ok(now) = outbox::now_ms()
            {
                self.view.reached(packet.source, now);
            }
            match payload {
                Payload::ScopedGroup(scoped) => {
                    self.receive_contact_group_proof(key, &packet, &scoped, link)
                        .await?;
                }
                Payload::GroupInvitation(_) => {
                    bail!("scoped group exchange requires a checked direct link")
                }
                family @ (Payload::GroupMsg(_)
                | Payload::GroupMsgReceipt(_)
                | Payload::GroupMsgReceiptRequest(_)
                | Payload::GroupMsgCapability(_)
                | Payload::GroupMsgHave(_)
                | Payload::GroupMsgWant(_)
                | Payload::GroupMsgSync(_)) => {
                    let lane = groupmsg::catchup_payload_group(&family)
                        .map(|group| groupmsg::catchup_lane(link, &key, group))
                        .unwrap_or(groupmsg::CatchupLane::NonDirect);
                    self.receive_group_family(key, &packet, family, lane)
                        .await?;
                }
                Payload::ContactMailbox(update) => {
                    self.receive_plain_contact_mailbox(key, &packet, update)
                        .await?
                }
                Payload::Text { .. } | Payload::AppText { .. } => {
                    self.accept_text(key, &packet, None).await?;
                }
                group if group.is_group_log() => {
                    let scope = groupnet::group_id(&group);
                    // A summary has no receipt of its own to repeat, so a replay of the very same
                    // envelope is dropped by the router's seen set, as for a receipt request.
                    if matches!(group, Payload::GroupHave { .. })
                        && !self.router.lock().unwrap().confirm_delivery(packet.id)
                    {
                        return self.dropped(&packet, DropReason::Duplicate);
                    }
                    if self
                        .receive_group(
                            packet.source,
                            &packet,
                            packet.id,
                            group,
                            packet.remaining_hops == 0,
                        )
                        .await?
                        .receipt()
                    {
                        self.group_receipt(key, packet.id, None, scope).await?;
                    }
                }
                // Item pieces are not connected yet (steps P1/P3); P4 handles them. Until
                // then a piece envelope, which no current sender produces, is dropped.
                Payload::ItemPiece {
                    item_id,
                    index,
                    data,
                } => {
                    // Step P4: write the piece only for a live incoming row
                    // from this authenticated sender (checks inside).
                    self.item_piece_received(packet.source, item_id, index, &data)
                        .await;
                }
                Payload::Hello { id, hk_public } => {
                    self.accept_hello(key, &packet, None, id, hk_public).await?;
                }
                Payload::Secure { .. } => {
                    self.accept_secure_link_over(key, &packet, &payload, None, link, arrival)
                        .await?;
                }
                Payload::SessionReset {
                    failed_ratchet_pub,
                    reason,
                    hello_floor,
                } => {
                    // A replay of the very same envelope is dropped (the router's seen set); a
                    // lost receipt is recovered through the `Redelivery` wrapper below.
                    if !self.router.lock().unwrap().confirm_delivery(packet.id) {
                        return self.dropped(&packet, DropReason::Duplicate);
                    }
                    self.accept_reset(key, &packet, None, failed_ratchet_pub, reason, hello_floor)
                        .await?;
                }
                Payload::Redelivery {
                    packet: mut original,
                } => {
                    ensure!(
                        original.source == packet.source
                            && original.destination == packet.destination
                            && original.id != packet.id,
                        "redelivery endpoint/id mismatch"
                    );
                    // A redelivered Hello is handled exactly like a direct one (and never enters
                    // the inbox). Anything else keeps the text path, which authenticates again.
                    let Some(inner) = self.open_incoming(key, &original)? else {
                        return Ok(());
                    };
                    match inner {
                        family if groupmsg::is_group_family(&family) => {
                            self.receive_group_family(
                                key,
                                &original,
                                family,
                                groupmsg::CatchupLane::Redelivery,
                            )
                            .await?;
                        }
                        Payload::ContactMailbox(update) => {
                            self.receive_plain_contact_mailbox(key, &original, update)
                                .await?
                        }
                        group if group.is_group_log() => {
                            let scope = groupnet::group_id(&group);
                            if self
                                .receive_group(
                                    original.source,
                                    &original,
                                    original.id,
                                    group,
                                    packet.remaining_hops == 0,
                                )
                                .await?
                                .receipt()
                            {
                                self.group_receipt(key, original.id, None, scope).await?;
                            }
                        }
                        Payload::Hello { id, hk_public } => {
                            self.accept_hello(key, &original, Some(packet.id), id, hk_public)
                                .await?;
                        }
                        inner @ Payload::Secure { .. } => {
                            original.remaining_hops = packet.remaining_hops;
                            self.accept_secure_link_over(
                                key,
                                &original,
                                &inner,
                                Some(packet.id),
                                link,
                                arrival,
                            )
                            .await?;
                        }
                        Payload::SessionReset {
                            failed_ratchet_pub,
                            reason,
                            hello_floor,
                        } => {
                            // Handled like a direct reset (idempotent) and receipted again, so a
                            // reset entry whose first receipt was lost completes.
                            self.router.lock().unwrap().confirm_delivery(original.id);
                            self.accept_reset(
                                key,
                                &original,
                                Some(packet.id),
                                failed_ratchet_pub,
                                reason,
                                hello_floor,
                            )
                            .await?;
                        }
                        Payload::ScopedGroup(_) | Payload::GroupInvitation(_) => {
                            bail!("scoped group exchange requires a checked direct link")
                        }
                        _ => {
                            self.accept_text(key, &original, Some(packet.id)).await?;
                        }
                    }
                    self.router.lock().unwrap().confirm_delivery(packet.id);
                }
                Payload::GroupEvents { .. } | Payload::GroupHave { .. } => {
                    bail!("group payload reached the generic receive path")
                }
                Payload::Receipt { message_id } => {
                    let secure_control = self
                        .outbox
                        .lock()
                        .unwrap()
                        .contact_mailbox_entry(packet.source)
                        .is_some_and(|entry| {
                            entry.message_id() == message_id && entry.has_secure_inner()
                        });
                    let mailbox_control = self
                        .advertisements
                        .lock()
                        .unwrap()
                        .get(packet.source)
                        .is_some_and(|entry| entry.id == message_id);
                    if secure_control
                        || (mailbox_control && self.mailbox_secure_required(packet.source).await?)
                    {
                        return Ok(());
                    }
                    if self.router.lock().unwrap().confirm_delivery(packet.id) {
                        self.accept_receipt_over(message_id, packet.source, packet.id, arrival)?;
                        self.pair_real_contact_traffic(key, "receipt").await;
                    } else {
                        self.dropped(&packet, DropReason::Duplicate)?;
                    }
                }
                Payload::ReceiptRequest { message_id } => {
                    if !self.router.lock().unwrap().confirm_delivery(packet.id) {
                        return self.dropped(&packet, DropReason::Duplicate);
                    }
                    if packet.remaining_hops == 0
                        && self.group_network.knows_receipt(packet.source, message_id)
                    {
                        return self.group_receipt(key, message_id, None, None).await;
                    }
                    let mailbox = self
                        .drops
                        .lock()
                        .unwrap()
                        .receipt(packet.source, message_id);
                    if let Some(secure) = mailbox {
                        if !secure && !self.mailbox_secure_required(packet.source).await? {
                            self.answer_contact_mailbox(key, message_id, None).await?;
                        }
                        return Ok(());
                    }
                    let mut known = self
                        .inbox
                        .lock()
                        .unwrap()
                        .retained_from(message_id, packet.source)?
                        || self.check_was_received(packet.source, message_id);
                    if !known && let Some(sessions) = &self.sessions {
                        // A Hello we accepted is not in the inbox; the session file remembers it.
                        known = sessions
                            .hello_accepted_envelope(packet.source, message_id)
                            .await?;
                    }
                    self.emit(
                        "receipt_requested",
                        json!({"message_id":message_id,"requester":packet.source,"known":known}),
                    );
                    if known {
                        self.answer_receipt(key, packet.source, message_id, None)
                            .await?;
                    }
                }
            }
            return Ok(());
        }
        let action = self
            .router
            .lock()
            .unwrap()
            .route(&mut packet, Origin::Network)?;
        match action {
            Action::Forward(hop) => self.transmit(&packet, hop, true).await,
            Action::Drop(reason) => self.dropped(&packet, reason),
            Action::Deliver => bail!("unexpected transit delivery"),
        }
    }

    /// A Hello from a pinned contact (`packet` is the Hello's own envelope, which for a
    /// redelivery is the original). With the switch on its key is stored; with it off the content
    /// is ignored and counted. Either way the ordinary plain receipt is sent, after any write
    /// succeeded, so the sender's outbox entry completes. A duplicate in any form (same envelope,
    /// redelivery) is receipted again and changes nothing. A Hello never enters the inbox.
    async fn accept_hello(
        &self,
        key: PublicKey,
        packet: &Envelope,
        redelivery_id: Option<Uuid>,
        id: u64,
        hk_public: [u8; 32],
    ) -> Result<bool> {
        self.router.lock().unwrap().confirm_delivery(packet.id);
        if let Some(redelivery_id) = redelivery_id {
            self.emit(
                "redelivery_received",
                json!({"message_id":packet.id,"redelivery_id":redelivery_id}),
            );
        }
        let mut accepted_new = false;
        if let Some(sessions) = &self.sessions {
            let (changed, floor, reoffer) = {
                let guard = sessions.lock(packet.source).await?;
                let was_speaking = sessions.peer_speaks_locked(&guard)?;
                let floor = sessions.peer_hello_floor_locked(&guard)?;
                let changed = sessions.record_peer_hello_locked(
                    &guard,
                    id,
                    hk_public,
                    packet.id,
                    outbox::now_ms()?,
                )?;
                let reoffer = !was_speaking && sessions.view(packet.source).reoffer_hello;
                (changed, floor, reoffer)
            };
            accepted_new = changed;
            if accepted_new {
                self.pair_real_contact_traffic(key, "hello").await;
            }
            if reoffer {
                self.hello_wake.notify_one();
            }
            self.counters.hello_received.fetch_add(1, Ordering::Relaxed);
            self.emit(
                "hello_received",
                json!({"contact":packet.source,"id":id,"changed":changed}),
            );
            if id < floor {
                // Already used or below the peer's reset floor. Still receipt the retry
                // so the sender's outbox entry can complete (E-27, E-46).
                self.counters.hello_refused.fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "hello_refused",
                    json!({"contact":packet.source,"id":id,"reason":"below_reset_floor"}),
                );
            }
        } else {
            self.counters.hello_ignored.fetch_add(1, Ordering::Relaxed);
            self.emit("hello_ignored", json!({"contact":packet.source,"id":id}));
        }
        self.issue_receipt(key, packet.id).await?;
        Ok(accepted_new)
    }

    // ----- forward secrecy: SessionReset (slice 4a) -----

    /// A `SessionReset` from a pinned contact (`packet` is the reset's own envelope, which for a
    /// redelivery is the original). With the switch on and a reset that names one of OUR recent
    /// sending keys: in one durable save the matching session record is removed (and the stored
    /// peer hello is dropped if it is older than `hello_floor`), `session_lost` is emitted for an
    /// active session, and the contact's orphaned outbox entries are re-encrypted. Any reset is
    /// then answered with the ordinary plain receipt, after the durable changes (so the sender's
    /// reset entry completes). A reset that names no key of ours, or arrives at a node with the
    /// switch off, changes nothing, is counted (`resets_ignored`) and receipted all the same. It
    /// carries no content and never enters the inbox. The handler is idempotent: a second delivery
    /// finds no matching record.
    async fn accept_reset(
        &self,
        key: PublicKey,
        packet: &Envelope,
        redelivery_id: Option<Uuid>,
        failed_ratchet_pub: [u8; 32],
        reason: ResetReason,
        hello_floor: u64,
    ) -> Result<()> {
        let contact = packet.source;
        if let Some(redelivery_id) = redelivery_id {
            self.emit(
                "redelivery_received",
                json!({"message_id":packet.id,"redelivery_id":redelivery_id}),
            );
        }
        self.counters
            .resets_received
            .fetch_add(1, Ordering::Relaxed);
        match &self.sessions {
            Some(sessions) => {
                let now_ms = self.session_now_ms()?;
                let applied = {
                    let guard = sessions.lock(contact).await?;
                    let applied = sessions.apply_reset_locked(
                        &guard,
                        failed_ratchet_pub,
                        hello_floor,
                        now_ms,
                    )?;
                    if let ResetApplied::ActiveLost { .. } = applied {
                        self.counters.sessions_lost.fetch_add(1, Ordering::Relaxed);
                        self.peer_silent_notified
                            .lock()
                            .unwrap()
                            .retain(|(c, _)| *c != contact);
                        self.emit(
                            "session_lost",
                            json!({"contact":contact,"reason":reason.name()}),
                        );
                    }
                    if matches!(
                        applied,
                        ResetApplied::ActiveLost { .. } | ResetApplied::RetiredDropped
                    ) {
                        // The session is saved before any entry is rewritten. A failure here
                        // leaves the orphans for the next driver pass (every 60 seconds).
                        if self
                            .reencrypt_locked(sessions, &guard, contact, key)
                            .is_err()
                        {
                            self.emit("reencrypt_error", json!({"contact":contact}));
                        }
                    }
                    applied
                };
                match applied {
                    ResetApplied::NoMatch => {
                        self.counters.resets_ignored.fetch_add(1, Ordering::Relaxed);
                        self.emit(
                            "reset_ignored",
                            json!({"contact":contact,"reason":"no_matching_key"}),
                        );
                    }
                    ResetApplied::ActiveLost { hello_cleared } => {
                        self.emit(
                            "reset_applied",
                            json!({"contact":contact,"reason":reason.name(),
                                "session":"active","hello_cleared":hello_cleared}),
                        );
                        self.hello_wake.notify_one();
                    }
                    ResetApplied::PendingDropped => {
                        self.emit("session_restart_abandoned", json!({"contact":contact}));
                        self.emit(
                            "reset_applied",
                            json!({"contact":contact,"reason":reason.name(),"session":"pending"}),
                        );
                    }
                    ResetApplied::RetiredDropped => {
                        self.emit(
                            "reset_applied",
                            json!({"contact":contact,"reason":reason.name(),"session":"retired"}),
                        );
                    }
                }
            }
            None => {
                self.counters.resets_ignored.fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "reset_ignored",
                    json!({"contact":contact,"reason":"switch_off"}),
                );
            }
        }
        self.issue_receipt(key, packet.id).await
    }

    fn reset_now(&self) -> std::time::Instant {
        std::time::Instant::now()
            + Duration::from_millis(self.reset_skew_ms.load(Ordering::Relaxed))
    }

    /// E-15: a message was refused because its app's share of the inbox is full. Counted each
    /// time; reported once per channel until that channel has room again.
    fn note_inbox_refusal(&self, error: &anyhow::Error) {
        let Some(full) = error.downcast_ref::<ShareFull>() else {
            return;
        };
        self.counters
            .app_share_refused
            .fetch_add(1, Ordering::Relaxed);
        if self
            .share_full_reported
            .lock()
            .unwrap()
            .insert(full.channel.clone())
        {
            self.emit(
                "inbox_app_share_full",
                json!({"channel":full.channel,"reason":full.reason}),
            );
        }
    }

    /// E-15: delete app messages 7 days after they arrived, and say how many each app lost.
    fn expire_app_messages(&self) {
        let Ok(now) = outbox::now_ms() else {
            return;
        };
        let result = self.inbox.lock().unwrap().expire_apps(now);
        let Ok(expired) = result else {
            return;
        };
        if !expired.is_empty() {
            // Room for every app: a channel refused for the all-apps limits may fit again.
            self.share_full_reported.lock().unwrap().clear();
        }
        for (channel, count) in expired {
            self.counters
                .app_messages_expired
                .fetch_add(count as u64, Ordering::Relaxed);
            self.emit(
                "inbox_app_messages_expired",
                json!({"channel":channel,"count":count}),
            );
        }
    }

    /// E-23: stored skipped message keys of `contact` were deleted for age (8 days).
    fn note_skipped_expired(&self, contact: NodeId, count: usize) {
        self.counters
            .skipped_keys_expired
            .fetch_add(count as u64, Ordering::Relaxed);
        self.emit(
            "skipped_keys_expired",
            json!({"contact":contact,"count":count}),
        );
    }

    fn session_now_ms(&self) -> Result<u64> {
        Ok(outbox::now_ms()?.saturating_add(self.session_skew_ms.load(Ordering::Relaxed)))
    }

    /// The wall clock used for page ask, visit and loading-ahead limits.
    pub(super) fn page_now_ms(&self) -> u64 {
        let base = items::item_now_ms();
        #[cfg(test)]
        {
            base.saturating_add(self.page_skew_ms.load(Ordering::Relaxed))
        }
        #[cfg(not(test))]
        {
            base
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn advance_page_clock_for_test(&self, ms: u64) {
        self.page_skew_ms.fetch_add(ms, Ordering::Relaxed);
        self.page_ahead_clock_advanced();
    }

    fn restart_allowed(&self, contact: NodeId) -> bool {
        let now = self.reset_now();
        let mut map = self.restart_accepted.lock().unwrap();
        if let Some(times) = map.get_mut(&contact) {
            while times
                .front()
                .is_some_and(|at| now.saturating_duration_since(*at) >= RESTART_ACCEPT_WINDOW)
            {
                times.pop_front();
            }
            times.len() < RESTART_ACCEPT_LIMIT
        } else {
            true
        }
    }

    fn record_restart_accepted(&self, contact: NodeId) {
        let now = self.reset_now();
        let mut map = self.restart_accepted.lock().unwrap();
        let times = map.entry(contact).or_default();
        while times
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RESTART_ACCEPT_WINDOW)
        {
            times.pop_front();
        }
        times.push_back(now);
    }

    fn note_restart_deferred(&self, contact: NodeId, reason: &'static str) {
        self.counters
            .restarts_deferred
            .fetch_add(1, Ordering::Relaxed);
        let now = self.reset_now();
        let should_emit = {
            let mut notified = self.restart_deferred_notified.lock().unwrap();
            let emit = notified
                .get(&contact)
                .is_none_or(|at| now.saturating_duration_since(*at) >= RESTART_ACCEPT_WINDOW);
            if emit {
                notified.insert(contact, now);
            }
            emit
        };
        if should_emit {
            self.emit(
                "restart_deferred",
                json!({"contact":contact,"reason":reason}),
            );
        }
    }

    fn reencrypt_start_allowed(&self, contact: NodeId) -> bool {
        let now = self.reset_now();
        let mut map = self.reencrypt_starts.lock().unwrap();
        if let Some(times) = map.get_mut(&contact) {
            while times
                .front()
                .is_some_and(|at| now.saturating_duration_since(*at) >= REENCRYPT_START_WINDOW)
            {
                times.pop_front();
            }
            times.len() < REENCRYPT_START_LIMIT
        } else {
            true
        }
    }

    fn record_reencrypt_start(&self, contact: NodeId) {
        let now = self.reset_now();
        let mut map = self.reencrypt_starts.lock().unwrap();
        let times = map.entry(contact).or_default();
        while times
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= REENCRYPT_START_WINDOW)
        {
            times.pop_front();
        }
        times.push_back(now);
    }

    fn reserve_reset(&self, peer: NodeId, group: Option<NodeId>, failed: [u8; 32]) -> bool {
        let now = self.reset_now();
        let mut sent = self.reset_sent.lock().unwrap();
        sent.retain(|_, reset| now.saturating_duration_since(reset.at) < RESET_INTERVAL);
        // Only a group-scoped reservation is bounded per peer (the per-peer session bound, shared
        // with that peer's personal entries), so one group-only member cannot fill the shared
        // table. A personal reservation keeps its older rule (the global bound only).
        if sent.len() >= RESET_MEMORY
            || sent.contains_key(&(peer, group, failed))
            || (group.is_some()
                && sent.keys().filter(|(other, _, _)| *other == peer).count() >= MAX_SESSIONS)
        {
            return false;
        }
        sent.insert(
            (peer, group, failed),
            SentReset {
                at: now,
                awaiting_ack: None,
            },
        );
        true
    }

    /// Queue a `SessionReset` for a message that could not be decrypted. At most one per
    /// (contact, failed ratchet key) per 10 minutes (memory only), at most 16 live reset entries
    /// in the outbox, never when fewer than 16 outbox slots would remain free. A repeat is
    /// `Deduplicated` (the earlier reset will cause the re-encryption); anything that stops the
    /// reset from being queued is `Suppressed` and counted, and the caller must not acknowledge a
    /// relay copy that called for it.
    async fn send_reset(
        &self,
        key: PublicKey,
        contact: NodeId,
        failed_ratchet_pub: [u8; 32],
        reason: UndecryptableReason,
    ) -> ResetOutcome {
        let suppressed = |why: &str| {
            self.counters
                .resets_suppressed
                .fetch_add(1, Ordering::Relaxed);
            self.emit("reset_suppressed", json!({"contact":contact,"reason":why}));
            ResetOutcome::Suppressed
        };
        let Some(sessions) = &self.sessions else {
            return ResetOutcome::Suppressed;
        };
        let reason = match reason {
            UndecryptableReason::NoSession => ResetReason::NoSession,
            UndecryptableReason::UnknownHello => ResetReason::UnknownHello,
            UndecryptableReason::Auth => ResetReason::Auth,
            UndecryptableReason::SkipLimit => ResetReason::SkipLimit,
            UndecryptableReason::Malformed => ResetReason::Malformed,
        };
        let now = self.reset_now();
        {
            // Reserve the slot first so two handlers racing on one key queue one reset.
            let mut sent = self.reset_sent.lock().unwrap();
            sent.retain(|_, reset| now.saturating_duration_since(reset.at) < RESET_INTERVAL);
            if sent.contains_key(&(contact, None, failed_ratchet_pub)) {
                drop(sent);
                suppressed("rate_limited");
                return ResetOutcome::Deduplicated;
            }
            if sent.len() >= RESET_MEMORY {
                drop(sent);
                return suppressed("memory");
            }
            sent.insert(
                (contact, None, failed_ratchet_pub),
                SentReset {
                    at: now,
                    awaiting_ack: None,
                },
            );
        }
        let queued = async {
            let now_ms = outbox::now_ms()?;
            let hello_floor = {
                let guard = sessions.lock(contact).await?;
                sessions.hello_floor_locked(&guard, now_ms)?
            };
            let packet = self.identity.seal(
                key,
                Payload::SessionReset {
                    failed_ratchet_pub,
                    reason,
                    hello_floor,
                },
            )?;
            let mut outbox = self.outbox.lock().unwrap();
            let live = outbox
                .reset_entries(now_ms)
                .iter()
                .filter(|entry| entry.live)
                .count();
            if live >= RESET_MAX_LIVE {
                return Ok::<_, anyhow::Error>(Err("cap"));
            }
            match outbox.enqueue_reset(packet, RESET_TTL_MS, now_ms, RESET_RESERVE_SLOTS) {
                Ok(summary) => Ok(Ok(summary)),
                Err(_) => Ok(Err("no_room")),
            }
        }
        .await;
        match queued {
            Ok(Ok(summary)) => {
                self.counters.resets_sent.fetch_add(1, Ordering::Relaxed);
                self.emit("queued", summary);
                self.emit(
                    "reset_queued",
                    json!({"contact":contact,"reason":reason.name()}),
                );
                self.outbox_wake.notify_one();
                ResetOutcome::Queued
            }
            Ok(Err(why)) => {
                self.reset_sent
                    .lock()
                    .unwrap()
                    .remove(&(contact, None, failed_ratchet_pub));
                suppressed(why)
            }
            Err(_) => {
                self.reset_sent
                    .lock()
                    .unwrap()
                    .remove(&(contact, None, failed_ratchet_pub));
                suppressed("error")
            }
        }
    }

    // ----- forward secrecy: re-encryption of orphaned outbox entries (slice 4a) -----

    /// Re-encrypt every ORPHANED outbox entry of the contact onto the current session. An entry is
    /// orphaned when it is a live `message` entry with a sealed inner payload whose envelope is a
    /// `Secure` message under a ratchet key that NO current session record lists among its sending
    /// keys (the session it was sealed under is gone). Stateless: nothing remembers the dead
    /// record, so this heals right after a reset, at startup and on every hello-driver pass, and an
    /// entry already re-encrypted is no longer an orphan. Writes nothing when there is none. The
    /// session (and its new message number) is saved before each entry is rewritten, so a crash
    /// between them loses one number (a harmless gap) and never reuses a key. Returns how many
    /// entries were rewritten; an error leaves the rest for the next pass.
    fn reencrypt_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        contact: NodeId,
        key: PublicKey,
    ) -> Result<usize> {
        // The group message copies on a lost session move too (E-7 step 3a).
        let groups_done = match self.group_copy_reencrypt_locked(sessions, guard, contact, key) {
            Ok(done) => done,
            Err(error) => {
                // Not swallowed: the copies stay on the lost session and the next pass tries
                // again, as for the personal entries below.
                self.emit(
                    "reencrypt_error",
                    json!({"contact": contact, "scope": "group_messages", "error": error.to_string()}),
                );
                0
            }
        };
        let entries = self
            .outbox
            .lock()
            .unwrap()
            .secure_entries(contact, outbox::now_ms()?);
        if entries.is_empty() {
            return Ok(groups_done);
        }
        let keys = sessions.live_sending_keys_locked(guard)?;
        let mut done = 0;
        for entry in entries {
            let Ok(sealed_payload) = self.identity.open_sent(key, &entry.packet) else {
                continue;
            };
            let Ok((header, _)) = sealed_payload.decode_secure() else {
                continue;
            };
            if keys.contains(&header.ratchet_pub) {
                continue;
            }
            if sessions.active_summary_locked(guard)?.is_none()
                && !self.reencrypt_start_allowed(contact)
            {
                self.counters
                    .reencrypt_deferred
                    .fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "reencrypt_deferred",
                    json!({"contact":contact,"reason":"start_limit"}),
                );
                break;
            }
            if self.reencrypt_entry(sessions, guard, contact, key, &entry, false)? {
                done += 1;
            }
            #[cfg(test)]
            self.crash_at(CrashPoint::AfterReencryptEntry)?;
        }
        Ok(done)
    }

    /// One orphan: decrypt its stored inner payload at rest, encrypt it as an `Inner` that keeps
    /// the ORIGINAL message id on the current session (starting one if there is none), wrap it in a
    /// NEW outer envelope with a new id, and replace the entry's packet (and its mailbox copy).
    fn reencrypt_entry(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        contact: NodeId,
        key: PublicKey,
        entry: &outbox::SecureEntry,
        keep_attempts: bool,
    ) -> Result<bool> {
        let now_ms = outbox::now_ms()?;
        let session_now_ms = self.session_now_ms()?;
        let Some(payload) = self
            .outbox
            .lock()
            .unwrap()
            .read_inner(entry.packet.id, &self.identity)?
        else {
            return Ok(false);
        };
        if let Some(group) = groupnet::group_id(&payload)
            && self.group_exchange_contact(group, contact).is_err()
        {
            return Ok(false);
        }
        let inner = Inner::from_payload(entry.message_id, &payload)
            .context("only text can be re-encrypted")?;
        let plaintext = inner.to_bytes()?;
        if self
            .ensure_session_locked(sessions, guard, contact, key, session_now_ms)?
            .is_some()
        {
            self.record_reencrypt_start(contact);
        }
        let sealed = match sessions.encrypt_locked(guard, &plaintext) {
            Ok(sealed) => sealed,
            Err(error) => {
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::SessionFull)
                ) {
                    self.counters.session_full.fetch_add(1, Ordering::Relaxed);
                    self.emit("session_full", json!({"contact":contact}));
                }
                return Err(error);
            }
        };
        self.note_active_send(contact, &sealed);
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterReencryptEncrypt)?;
        let mut packet = self.identity.seal_with_id(
            key,
            Payload::secure(&sealed.header, &sealed.ciphertext),
            Uuid::new_v4(),
        )?;
        packet.remaining_hops = entry.packet.remaining_hops;
        let envelope_id = packet.id;
        // A copy the relay accepted from the automatic drop-off is not made again: the new
        // envelope goes out directly only (D-18 review).
        let deposit = match entry.deposit.filter(|_| !entry.accepted_automatic_deposit) {
            Some((relay, label)) => match Deposit::new(relay, label, key, &packet) {
                Ok(deposit) => Some(deposit),
                Err(_) => {
                    // The first-flight header is longer than the one the entry was sealed with
                    // and the new envelope no longer fits a mailbox copy: finish the entry
                    // visibly instead of dropping it silently.
                    self.outbox
                        .lock()
                        .unwrap()
                        .fail_reencryption(entry.packet.id, now_ms)?;
                    self.counters
                        .reencrypt_failed
                        .fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "reencrypt_failed",
                        json!({"contact":contact,"message_id":entry.message_id,
                            "reason":"mailbox_copy_too_large"}),
                    );
                    return Ok(false);
                }
            },
            None => None,
        };
        let replaced = self.outbox.lock().unwrap().replace_envelope(
            entry.packet.id,
            packet,
            deposit,
            now_ms,
            keep_attempts,
        )?;
        if replaced {
            self.counters
                .messages_reencrypted
                .fetch_add(1, Ordering::Relaxed);
            self.emit(
                "message_reencrypted",
                json!({"contact":contact,"message_id":entry.message_id,"envelope_id":envelope_id}),
            );
            self.outbox_wake.notify_one();
        }
        Ok(replaced)
    }

    /// Review H1b: reseal one waiting entry in its stored plain form on the current session,
    /// keeping the same inner message id. Used when the first receipt query went unanswered:
    /// the receiver may have dropped the first flight as malformed (a reply-carrying form an
    /// older phone cannot read), so the text goes out again without the link; a receiver that
    /// did take the first flight dedups by inner id and keeps its quote. The stored payload
    /// is plain since review H1, so this is the re-encryption seal with the plain payload.
    /// Returns true when the entry's envelope was replaced.
    async fn reseal_entry_plain(&self, contact: NodeId, message_id: Uuid) -> Result<bool> {
        let Some(sessions) = &self.sessions else {
            return Ok(false);
        };
        let Some(key) = self.contact(&contact) else {
            return Ok(false);
        };
        let entry = self
            .outbox
            .lock()
            .unwrap()
            .secure_entries(contact, outbox::now_ms()?)
            .into_iter()
            .find(|entry| entry.message_id == message_id);
        let Some(entry) = entry else {
            return Ok(false);
        };
        let guard = sessions.lock(contact).await?;
        self.reencrypt_entry(sessions, &guard, contact, key, &entry, true)
    }

    /// Test hook: when a test armed `queue_pause`, the queued send stops here (after the
    /// encryption, before the outbox save), tells the test it arrived and waits to be released.
    #[cfg(test)]
    async fn pause_before_outbox_save(&self) {
        let pause = self.queue_pause.lock().unwrap().take();
        if let Some((arrived, release)) = pause {
            arrived.notify_one();
            release.notified().await;
        }
    }

    /// Test hook: see `mailbox_pause`.
    #[cfg(test)]
    async fn pause_before_mailbox_deposit(&self) {
        let pause = self.mailbox_pause.lock().unwrap().take();
        if let Some((arrived, release)) = pause {
            arrived.notify_one();
            release.notified().await;
        }
    }

    /// Test hook: stop the outbox worker at the start of its next pass, so a test can block a
    /// contact before the worker's own blocked-contact path cancels the waiting entries.
    #[cfg(test)]
    async fn pause_outbox_worker(&self) {
        let pause = self.outbox_worker_pause.lock().unwrap().take();
        if let Some((arrived, release)) = pause {
            arrived.notify_one();
            release.notified().await;
        }
    }

    /// Test hook: stop here with an error, like a crash, when the test asked for this point.
    #[cfg(test)]
    fn crash_at(&self, point: CrashPoint) -> Result<()> {
        let mut armed = self.crash.lock().unwrap();
        if *armed == Some(point) {
            *armed = None;
            bail!("simulated crash at {point:?}");
        }
        Ok(())
    }

    // ----- forward secrecy: the one place text envelopes are built, and the one place a Secure
    // text is accepted -----

    /// Build the envelope for one text message. Every text send path (direct `send`, app sends,
    /// `queue`, `queue_mailbox`) goes through here and nothing else builds a text envelope.
    /// With the switch off, or while the contact has not shown that it speaks the protocol, the
    /// text is sealed plain exactly as before. Otherwise it is `Secure`: under the contact's lock
    /// (held for the whole function, only `_locked` calls inside) a session is started if there is
    /// none, the text is encrypted, the advanced session is saved durably BEFORE this returns, and
    /// the envelope is built with the inner message id as its id. For a queued send the lock is
    /// returned with the envelope so the caller can save it first. Direct sends release the lock
    /// before returning. A crash or an error after the
    /// session was saved loses one message number (a gap the receiver skips) and never reuses a
    /// key. Everything that can fail for a foreseeable reason (size, mailbox copy, outbox room) is
    /// checked first, so a refusal normally costs no message number.
    async fn prepare_text(
        &self,
        to: NodeId,
        key: PublicKey,
        payload: Payload,
        destination: &Destination,
    ) -> Result<PreparedText> {
        // Every text send builds its envelope here, so a blocked contact is refused for all of them.
        self.refuse_blocked(&to)?;
        let check_group = || {
            if let Some(group) = groupnet::group_id(&payload) {
                self.group_exchange_contact(group, to)?;
            }
            Ok::<_, anyhow::Error>(())
        };
        if let Some(sessions) = &self.sessions {
            let guard = sessions.lock(to).await?;
            // A block can finish while this send waits for the contact's lock (blocking does not
            // take it): check again before the ratchet advances (D-18 re-review).
            self.refuse_blocked(&to)?;
            check_group()?;
            if sessions.peer_speaks_locked(&guard)? {
                return self.prepare_secure(sessions, guard, to, key, payload, destination);
            }
        }
        check_group()?;
        // Step R4 gate, plain side: a plain envelope is the 0.3.22 form byte for byte, so a
        // reply candidate is always left out here. The secure side decides under the lock.
        let payload = strip_reply_candidate(payload);
        Ok(PreparedText {
            packet: self.identity.seal(key, payload)?,
            inner: None,
            linked: false,
            started: None,
            unsent: None,
            guard: None,
        })
    }

    fn prepare_secure(
        &self,
        sessions: &SessionStore,
        guard: ContactGuard,
        to: NodeId,
        key: PublicKey,
        payload: Payload,
        destination: &Destination,
    ) -> Result<PreparedText> {
        let id = match &payload {
            Payload::ContactMailbox(update) => update.id()?,
            _ => Uuid::new_v4(),
        };
        // The reply link always goes in the authenticated content. What is kept at rest (outbox,
        // then history) is the plain form (`reply: None`); the link lives in the chat-extras file
        // and is added here when sealing the first time.
        let linked = reply_candidate_of(&payload).is_some();
        let inner =
            Inner::from_payload(id, &payload).context("payload has no secure message form")?;
        let plaintext = inner.to_bytes()?;
        self.precheck_secure(key, id, plaintext.len(), destination)?;
        if let Some(group) = groupnet::group_id(&payload) {
            self.group_exchange_contact(group, to)?;
        }
        let now_ms = self.session_now_ms()?;
        let started = self.ensure_session_locked(sessions, &guard, to, key, now_ms)?;
        let sealed = match sessions.encrypt_locked(&guard, &plaintext) {
            Ok(sealed) => sealed,
            Err(error) => {
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::SessionFull)
                ) {
                    self.counters.session_full.fetch_add(1, Ordering::Relaxed);
                    self.emit("session_full", json!({"contact":to}));
                }
                return Err(error);
            }
        };
        self.note_active_send(to, &sealed);
        // From here the message number is spent: a failure leaves a harmless gap.
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterEncrypt)?;
        let packet = self.identity.seal_with_id(
            key,
            Payload::secure(&sealed.header, &sealed.ciphertext),
            id,
        )?;
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        let unsent = sealed.unsent;
        Ok(PreparedText {
            packet,
            // At rest always plain (review H1); the sealed envelope above carries the gate's
            // decision for this first flight.
            inner: Some(strip_reply_candidate(payload)),
            linked,
            started,
            unsent: Some(unsent),
            guard: (!matches!(destination, Destination::Direct)).then_some(guard),
        })
    }

    /// Start a session as the initiator when the contact has no active one (the peer's newest
    /// hello key if we hold one, which this session consumes, else the weak fallback). Returns how
    /// the first flight is keyed when a session was started. Used by every send and by
    /// re-encryption.
    fn ensure_session_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        to: NodeId,
        key: PublicKey,
        now_ms: u64,
    ) -> Result<Option<FirstFlight>> {
        if sessions.active_summary_locked(guard)?.is_some() {
            return Ok(None);
        }
        let hello = sessions.peer_hello_locked(guard)?;
        let session = ratchet::start_session(
            &self.identity,
            key,
            hello,
            *random_secret(),
            *random_secret(),
        )
        .map_err(|error| anyhow::anyhow!("could not start a session: {}", error.name()))?;
        let init = session
            .init()
            .context("a new session has no first-flight data")?;
        let first_flight = if hello.is_some() {
            FirstFlight::Hello
        } else {
            FirstFlight::Fallback
        };
        sessions.begin_session_initiator_locked(
            guard,
            &session,
            first_flight,
            init.ek_pub,
            now_ms,
        )?;
        self.emit(
            "session_started",
            json!({"contact":to,"first_flight":first_flight,"role":"initiator"}),
        );
        Ok(Some(first_flight))
    }

    /// The failures that can be foreseen from the size of the inner message, checked before the
    /// ratchet advances. The largest `Secure` envelope for this inner size is the first flight (the
    /// header is longest), with every envelope ciphertext byte three digits wide (the widest JSON
    /// number array): it must seal, fit the mailbox copy when one is wanted, and fit the outbox
    /// file. The wrapper a redelivery would need is NOT checked: that was never a send-time error
    /// (an oversize wrapper is recorded as `redelivery_send_failed`, docs/protocol.md).
    fn precheck_secure(
        &self,
        key: PublicKey,
        id: Uuid,
        inner_len: usize,
        destination: &Destination,
    ) -> Result<()> {
        let (ttl_ms, app) = match destination {
            Destination::Direct => return Ok(()),
            Destination::Outbox { ttl_ms, .. } => (*ttl_ms, None),
            Destination::AppOutbox { ttl_ms, channel } => (*ttl_ms, Some(channel)),
        };
        let entry_bytes = self.worst_entry_bytes(key, id, inner_len, destination)?;
        self.outbox
            .lock()
            .unwrap()
            .check_room(ttl_ms, Some(entry_bytes + 1_000), app)
    }

    /// The widest one outbox entry for a `Secure` inner message of `inner_len` bytes (the first
    /// flight, every ciphertext byte three digits wide), plus its mailbox copy when one is
    /// wanted. Sealing the copy here is also the check that it fits at all. Zero for a direct
    /// send, which has no entry.
    fn worst_entry_bytes(
        &self,
        key: PublicKey,
        id: Uuid,
        inner_len: usize,
        destination: &Destination,
    ) -> Result<usize> {
        let target = match destination {
            Destination::Direct => return Ok(0),
            Destination::Outbox { target, .. } => target.as_ref(),
            Destination::AppOutbox { .. } => None,
        };
        let header = Header {
            ratchet_pub: [1; 32],
            pn: u32::MAX,
            n: u32::MAX,
            init: Some(Init {
                ek_pub: [1; 32],
                hello_id: Some(u64::MAX),
            }),
        };
        let mut worst = self.identity.seal_with_id(
            key,
            Payload::secure(&header, &vec![0; inner_len + 16]),
            id,
        )?;
        worst.ciphertext.fill(255);
        let mut entry_bytes = serde_json::to_vec(&worst)?.len() + 6_000;
        if let Some((relay, label)) = target {
            let deposit = Deposit::new(*relay, *label, key, &worst)?;
            entry_bytes += serde_json::to_vec(&deposit)?.len();
        }
        Ok(entry_bytes)
    }

    /// A `Secure` message from a pinned contact (`packet` is the original envelope, which for a
    /// redelivery is the unchanged inner one): the full receive, then the answer (the receipt of a
    /// text, or of the message a receipt request names; nothing for a receipt or session ack), and
    /// a `SessionAck` if an initiator record just became established.
    async fn accept_secure(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
    ) -> Result<()> {
        self.accept_secure_link(key, packet, payload, redelivery_id, None)
            .await
    }

    async fn accept_secure_link(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
        link: Option<&LinkContext>,
    ) -> Result<()> {
        self.accept_secure_link_over(key, packet, payload, redelivery_id, link, None)
            .await
    }

    async fn accept_secure_link_over(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
        link: Option<&LinkContext>,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<()> {
        let outcome = self
            .accept_secure_store(key, packet, payload, redelivery_id, link, arrival)
            .await?;
        if internet_origin() {
            self.item_store_note_internet_message(packet.source);
        }
        if let SecureOutcome::GroupMessage {
            answer,
            via,
            ack_due,
        } = outcome
        {
            // A group-message copy, receipt or query: answered from the held store, never from
            // the inbox (E-7 step 3a).
            if let Some((group, id)) = answer {
                #[cfg(test)]
                self.crash_at(CrashPoint::BeforeReceipt)?;
                self.group_message_receipt(key, group, id, via).await?;
                // A receipt on this record already proves the next ratchet
                // key and clears ack_due in encrypt_on_locked. If it could
                // not be minted, let the owed ack use the single reply slot.
                if internet::has_group_reply() {
                    return Ok(());
                }
            }
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::InternetOffer {
            send_answer,
            ack_due,
        } = outcome
        {
            if send_answer {
                self.send_internet_offer_answer(key, packet.source).await;
            }
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::ItemOffer { offer, ack_due } = outcome {
            // The ratchet committed; now (no session lock held) check the sender
            // against the row the offer names and answer with a want or silence.
            self.item_offer_received(key, packet.source, None, *offer)
                .await;
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::ItemWant { want, ack_due } = outcome {
            if internet_origin() {
                self.item_want_received_internet(packet.source, None, want);
            } else {
                self.item_want_received(packet.source, None, want);
            }
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::PageClaim {
            claim,
            shelf,
            ack_due,
        } = outcome
        {
            self.page_claim_received(key, packet.source, *claim, shelf)
                .await;
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::PageAsk {
            label,
            have,
            ahead,
            over_internet,
            ack_due,
        } = outcome
        {
            self.page_ask_received(key, packet.source, over_internet, label, have, ahead)
                .await;
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::CatchUp { reply, ack_due } = outcome {
            // The ratchet committed first, resetting the session's catch-up send credit; now
            // answer the committed request if one is due.
            if let Some(reply) = reply {
                self.deliver_catchup_reply(
                    packet.source,
                    crate::groups::message_outbox::Via::Contact,
                    *reply,
                )
                .await;
            }
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
            return Ok(());
        }
        if let SecureOutcome::Done {
            answer,
            group,
            group_receipt,
            check_receipt,
            via,
            ack_due,
        } = outcome
        {
            if let Some(id) = answer {
                #[cfg(test)]
                self.crash_at(CrashPoint::BeforeReceipt)?;
                let contact_mailbox = self
                    .drops
                    .lock()
                    .unwrap()
                    .receipt(packet.source, id)
                    .is_some();
                let reply_result = if internet_origin() {
                    // A carried `group_receipt` was decided under the lock; do not ask
                    // again here, where a since-staled cache would swallow it.
                    if group.is_some()
                        || group_receipt
                        || (self.internet_membership(packet.source)
                            && self.group_network.knows_receipt(packet.source, id))
                    {
                        self.group_receipt(key, id, via, group).await
                    } else if check_receipt || self.internet_known(packet.source, id)? {
                        self.answer_receipt(key, packet.source, id, via).await
                    } else {
                        Ok(())
                    }
                } else if contact_mailbox {
                    self.answer_contact_mailbox(key, id, via).await
                } else if group.is_some()
                    || group_receipt
                    || (packet.remaining_hops == 0
                        && self.group_network.knows_receipt(packet.source, id))
                {
                    self.group_receipt(key, id, via, group).await
                } else {
                    self.answer_receipt(key, packet.source, id, via).await
                };
                if check_receipt {
                    self.check_forget(packet.source, id);
                }
                reply_result?;
            }
            if let Some(record_id) = ack_due {
                self.send_session_ack(key, packet.source, record_id).await?;
            }
        }
        Ok(())
    }

    /// Receiving, final order (docs/forward-secrecy-spec.md) up to and including the app events;
    /// the caller answers (and, for a relay copy, acknowledges first). Under the contact's lock:
    /// (1) is the label known to the inbox, (2) decrypt on a copy, (3) classify, (4) by kind: a text
    /// is saved with its label in the inbox, a receipt confirms the delivery, a receipt request or
    /// session ack is only committed, (5) commit the session (then the hello deletion), (6) re-encrypt
    /// orphans on promotion, (7) events. Any `Err` is a temporary failure: nothing was acknowledged
    /// and a redelivery starts over safely.
    async fn accept_secure_store(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
        link: Option<&LinkContext>,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<SecureOutcome> {
        self.accept_secure_transport_over(
            key,
            packet,
            payload,
            redelivery_id,
            Some(packet.remaining_hops == 0),
            link,
            arrival,
        )
        .await
    }

    #[cfg(test)]
    async fn accept_secure_transport(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
        endpoint: Option<bool>,
        link: Option<&LinkContext>,
    ) -> Result<SecureOutcome> {
        self.accept_secure_transport_over(key, packet, payload, redelivery_id, endpoint, link, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn accept_secure_transport_over(
        &self,
        key: PublicKey,
        packet: &Envelope,
        payload: &Payload,
        redelivery_id: Option<Uuid>,
        endpoint: Option<bool>,
        link: Option<&LinkContext>,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<SecureOutcome> {
        let contact = packet.source;
        // No membership read here: over the internet the answer is taken once, under
        // the session lock in `secure_step`, and carried out in the step.
        let Some(sessions) = &self.sessions else {
            // Peers only send Secure after they received a Hello from us, which a node with the
            // switch off never sends: a defensive path. Nothing stored, no receipt.
            self.counters.secure_ignored.fetch_add(1, Ordering::Relaxed);
            self.emit("secure_ignored", json!({"contact":contact}));
            return Ok(SecureOutcome::Ignored);
        };
        let (header, ciphertext) = payload.decode_secure()?;
        let step = self
            .secure_step_over(
                sessions,
                key,
                packet,
                &header,
                &ciphertext,
                endpoint,
                link,
                redelivery_id.is_some(),
                arrival,
            )
            .await?;
        if let Some(redelivery_id) = redelivery_id {
            let app_id = match &step {
                SecureStep::Committed {
                    body: Body::Text { id, .. },
                    ..
                } => *id,
                SecureStep::Duplicate {
                    answer: Some(id), ..
                } => *id,
                _ => packet.id,
            };
            self.emit(
                "redelivery_received",
                json!({"message_id":app_id,"envelope_id":packet.id,"redelivery_id":redelivery_id}),
            );
        }
        match step {
            SecureStep::Blocked => {
                self.record_blocked_dropped(contact);
                Ok(SecureOutcome::Ignored)
            }
            SecureStep::GroupReplacementRefused => {
                self.group_network.drop("replacement_key");
                Ok(SecureOutcome::Ignored)
            }
            // Counted where it was dropped.
            SecureStep::GroupNotHeld | SecureStep::GroupLimited | SecureStep::FormatMismatch => {
                Ok(SecureOutcome::Ignored)
            }
            SecureStep::IgnoredMailboxCopy => Ok(SecureOutcome::Done {
                answer: None,
                group: None,
                group_receipt: false,
                check_receipt: false,
                via: None,
                ack_due: None,
            }),
            SecureStep::Deferred { reason } => {
                self.note_restart_deferred(contact, reason);
                Ok(SecureOutcome::Deferred)
            }
            SecureStep::RestartRequested {
                duplicate,
                first_flight,
            } => {
                if !duplicate {
                    self.emit(
                        "restart_requested",
                        json!({"contact":contact,"first_flight":first_flight,"strict":true}),
                    );
                }
                Ok(SecureOutcome::RestartRequested)
            }
            SecureStep::Undecryptable(reason, verdict) => {
                self.counters.undecryptable.fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "undecryptable",
                    json!({"contact":contact,"reason":reason.name()}),
                );
                let ack = match verdict {
                    ResetVerdict::Reset => {
                        let outcome = self
                            .send_reset(key, contact, header.ratchet_pub, reason)
                            .await;
                        outcome != ResetOutcome::Suppressed
                    }
                    ResetVerdict::Straggler => {
                        self.counters
                            .stragglers_ignored
                            .fetch_add(1, Ordering::Relaxed);
                        self.emit("straggler_ignored", json!({"contact":contact}));
                        reason.permanent()
                    }
                    ResetVerdict::Stale => {
                        self.counters.stale_ignored.fetch_add(1, Ordering::Relaxed);
                        self.emit("stale_ignored", json!({"contact":contact}));
                        reason.permanent()
                    }
                    ResetVerdict::Ignored => reason.permanent(),
                };
                Ok(SecureOutcome::Undecryptable { ack })
            }
            SecureStep::Duplicate { answer, group, via } => {
                self.router.lock().unwrap().confirm_delivery(packet.id);
                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
                let check_receipt =
                    answer.is_some_and(|id| self.check_was_received(packet.source, id));
                Ok(SecureOutcome::Done {
                    answer,
                    group: None,
                    group_receipt: group,
                    check_receipt,
                    via,
                    ack_due: None,
                })
            }
            SecureStep::Committed {
                body,
                seen,
                via,
                started,
                pending_created,
                promoted,
                unconfirmed,
                ack_due_session,
                replacement,
            } => {
                self.router.lock().unwrap().confirm_delivery(packet.id);
                self.peer_silent_notified
                    .lock()
                    .unwrap()
                    .remove(&(contact, via));
                if replacement || started == Some(FirstFlight::Hello) {
                    self.hello_wake.notify_one();
                }
                if let Some(first_flight) = started {
                    self.emit(
                        "session_started",
                        json!({"contact":contact,"first_flight":first_flight,"role":"responder"}),
                    );
                }
                if let Some(pending) = pending_created {
                    self.counters
                        .restarts_pending
                        .fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "session_restart_pending",
                        json!({"contact":contact,"first_flight":pending.first_flight,
                            "replaced_pending":pending.replaced_pending}),
                    );
                }
                if let Some(ref entry) = promoted {
                    self.counters
                        .restarts_promoted
                        .fetch_add(1, Ordering::Relaxed);
                    self.emit(
                        "session_restarted",
                        json!({"contact":contact,"seq":entry.seq,"at_ms":entry.at_ms,
                            "first_flight":entry.first_flight,"how":"confirmed"}),
                    );
                    self.hello_wake.notify_one();
                }
                if started.is_some() || promoted.is_some() || ack_due_session.is_some() {
                    if internet_origin()
                        && self.internet_membership_answer(contact) != RouteAnswer::Refused
                    {
                        // A5 start 3: over the internet, each shared group starts paced.
                        self.group_network.session_reset(contact);
                        self.internet_session_started(contact);
                    } else {
                        self.group_network.session_established(contact);
                    }
                }
                // The session is committed and its guard dropped. Page asks answer with
                // their own claim exactly once; other traffic sends the usual claim once.
                let page_control = matches!(&body, Body::PageClaim { .. } | Body::PageAsk { .. });
                if !page_control {
                    self.send_page_claim_to(contact, true).await;
                }
                if !matches!(&body, Body::PageClaim { .. }) {
                    self.page_ask_retry_on_receive(contact, key).await;
                }
                if !matches!(&body, Body::PageClaim { .. }) {
                    // After any other sealed message from that contact, check pages to load ahead.
                    self.page_ahead_spawn_contact(contact);
                }
                let needs_pending_confirmation = unconfirmed
                    && match &body {
                        Body::Group { answer, .. } => answer.is_none(),
                        Body::GroupMessage { answer } => answer.is_none(),
                        Body::CatchUp { .. } => true,
                        Body::ContactMailbox(answer) => answer.is_none(),
                        Body::Receipt | Body::Ignored | Body::SessionAck => true,
                        Body::Reaction { receipt, .. } => receipt.is_none(),
                        Body::InternetOffer { send_answer } => !send_answer,
                        Body::ItemOffer { .. }
                        | Body::ItemWant { .. }
                        | Body::PageClaim { .. }
                        | Body::PageAsk { .. } => false,
                        Body::Text { .. } | Body::Request { .. } => false,
                    };
                if needs_pending_confirmation
                    && let Err(error) = self.send_pending_confirmation(key, contact, via).await
                {
                    self.emit(
                        "pending_confirmation_error",
                        json!({"contact":contact,"error":error.to_string()}),
                    );
                }
                let via = Some(via);
                match body {
                    Body::GroupMessage { answer } => Ok(SecureOutcome::GroupMessage {
                        answer,
                        via,
                        ack_due: ack_due_session,
                    }),
                    Body::CatchUp { reply } => Ok(SecureOutcome::CatchUp {
                        reply,
                        ack_due: ack_due_session,
                    }),
                    Body::InternetOffer { send_answer } => Ok(SecureOutcome::InternetOffer {
                        send_answer,
                        ack_due: ack_due_session,
                    }),
                    Body::ItemOffer { offer } => Ok(SecureOutcome::ItemOffer {
                        offer,
                        ack_due: ack_due_session,
                    }),
                    Body::ItemWant { want } => Ok(SecureOutcome::ItemWant {
                        want,
                        ack_due: ack_due_session,
                    }),
                    Body::PageClaim { claim, shelf } => Ok(SecureOutcome::PageClaim {
                        claim,
                        shelf,
                        ack_due: ack_due_session,
                    }),
                    Body::PageAsk {
                        label,
                        have,
                        ahead,
                        over_internet,
                    } => Ok(SecureOutcome::PageAsk {
                        label,
                        have,
                        ahead,
                        over_internet,
                        ack_due: ack_due_session,
                    }),
                    Body::Group { group, answer } => Ok(SecureOutcome::Done {
                        answer,
                        group: Some(group),
                        group_receipt: false,
                        check_receipt: false,
                        via,
                        ack_due: ack_due_session,
                    }),
                    Body::ContactMailbox(answer) => Ok(SecureOutcome::Done {
                        answer,
                        group: None,
                        group_receipt: false,
                        check_receipt: false,
                        via,
                        ack_due: ack_due_session,
                    }),
                    Body::Receipt => {
                        // The confirmation was applied before the commit. Never receipted.
                        self.counters
                            .secure_receipts_received
                            .fetch_add(1, Ordering::Relaxed);
                        self.pair_real_contact_traffic(key, "secure_receipt").await;
                        Ok(SecureOutcome::Done {
                            answer: None,
                            group: None,
                            group_receipt: false,
                            check_receipt: false,
                            via,
                            ack_due: ack_due_session,
                        })
                    }
                    Body::Ignored => Ok(SecureOutcome::Done {
                        answer: None,
                        group: None,
                        group_receipt: false,
                        check_receipt: false,
                        via,
                        ack_due: ack_due_session,
                    }),
                    Body::Reaction { receipt, changed } => {
                        // Step R5: the save already landed under the lock. The event never
                        // rings and never counts as unread (it is not a message arrival);
                        // the confirmation goes out only now.
                        if changed {
                            self.emit("chat_extras_changed", json!({"contact": contact}));
                        }
                        if let Some(receipt_id) = receipt {
                            self.send_reaction_receipt(key, contact, via, receipt_id)
                                .await;
                        }
                        Ok(SecureOutcome::Done {
                            answer: None,
                            group: None,
                            group_receipt: false,
                            check_receipt: false,
                            via,
                            ack_due: ack_due_session,
                        })
                    }
                    Body::SessionAck => {
                        // Payload-free confirmation: never stored, never receipted.
                        self.counters
                            .session_acks_received
                            .fetch_add(1, Ordering::Relaxed);
                        Ok(SecureOutcome::Done {
                            answer: None,
                            group: None,
                            group_receipt: false,
                            check_receipt: false,
                            via,
                            ack_due: ack_due_session,
                        })
                    }
                    Body::Request { message_id, group } => {
                        let known_group = group;
                        let known_check = self.check_was_received(contact, message_id);
                        let known = known_group
                            || known_check
                            || self
                                .drops
                                .lock()
                                .unwrap()
                                .receipt(contact, message_id)
                                .is_some()
                            || self
                                .inbox
                                .lock()
                                .unwrap()
                                .retained_from(message_id, contact)?;
                        self.emit(
                            "receipt_requested",
                            json!({"message_id":message_id,"requester":contact,"known":known,"secure":true}),
                        );
                        Ok(SecureOutcome::Done {
                            answer: known.then_some(message_id),
                            group: None,
                            group_receipt: known_group,
                            check_receipt: known_check,
                            via,
                            ack_due: ack_due_session,
                        })
                    }
                    Body::Text {
                        id,
                        text,
                        sent_at_ms,
                    } => {
                        match seen {
                            Seen::Forgotten => {
                                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
                                let check_receipt = self.check_was_received(packet.source, id);
                                return Ok(SecureOutcome::Done {
                                    answer: check_receipt.then_some(id),
                                    group: None,
                                    group_receipt: false,
                                    check_receipt,
                                    via,
                                    ack_due: ack_due_session,
                                });
                            }
                            // Another ciphertext of a message the inbox holds (a re-encryption):
                            // consumed and committed, but no second record and no second event;
                            // the stored receipt is sent again.
                            Seen::Duplicate => {
                                self.counters.duplicates.fetch_add(1, Ordering::Relaxed);
                                let check_receipt = self.check_was_received(packet.source, id);
                                return Ok(SecureOutcome::Done {
                                    answer: Some(id),
                                    group: None,
                                    group_receipt: false,
                                    check_receipt,
                                    via,
                                    ack_due: ack_due_session,
                                });
                            }
                            Seen::No => {}
                        }
                        self.pair_real_contact_traffic(key, "secure_text").await;
                        self.counters.delivered.fetch_add(1, Ordering::Relaxed);
                        self.counters
                            .secure_received
                            .fetch_add(1, Ordering::Relaxed);
                        let mut check_receipt = false;
                        if let Some((text, channel)) = text {
                            if channel.is_none() {
                                let mut details =
                                    json!({"message_id":id,"source":packet.source,"text":text});
                                if let Some(sent) = sent_at_ms.and_then(|sent| {
                                    storage::visible_sent_at_ms(sent, outbox::now_ms().unwrap_or(0))
                                }) {
                                    details["sent_at_ms"] = json!(sent);
                                }
                                if unconfirmed {
                                    details["unconfirmed"] = json!(true);
                                }
                                self.emit("text_received", details);
                            // delivery check (D-94): reserved-channel texts are consumed by the
                            // check module and forgotten right after their receipt is sent.
                            } else if self.check_intercept_keep(
                                packet.source,
                                id,
                                channel.as_ref(),
                                Some(&text),
                            ) {
                                check_receipt = true;
                            } else {
                                let mut details = json!({"message_id":id});
                                if let Some(sent) = sent_at_ms.and_then(|sent| {
                                    storage::visible_sent_at_ms(sent, outbox::now_ms().unwrap_or(0))
                                }) {
                                    details["sent_at_ms"] = json!(sent);
                                }
                                if unconfirmed {
                                    details["unconfirmed"] = json!(true);
                                }
                                self.emit("app_text_received", details);
                            }
                        }
                        Ok(SecureOutcome::Done {
                            answer: Some(id),
                            group: None,
                            group_receipt: false,
                            check_receipt,
                            via,
                            ack_due: ack_due_session,
                        })
                    }
                }
            }
        }
    }

    fn secure_group_refusal(&self, source: NodeId) -> SecureStep {
        if self.is_blocked(&source) {
            SecureStep::Blocked
        } else {
            SecureStep::GroupReplacementRefused
        }
    }

    /// The guarded part of a `Secure` receive. Holds the contact's lock; releases it on return, so
    /// the answer and the relay acknowledgement never wait on it.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    async fn secure_step(
        &self,
        sessions: &SessionStore,
        key: PublicKey,
        packet: &Envelope,
        header: &Header,
        ciphertext: &[u8],
        endpoint: Option<bool>,
        link: Option<&LinkContext>,
        redelivery: bool,
    ) -> Result<SecureStep> {
        self.secure_step_over(
            sessions, key, packet, header, ciphertext, endpoint, link, redelivery, None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn secure_step_over(
        &self,
        sessions: &SessionStore,
        key: PublicKey,
        packet: &Envelope,
        header: &Header,
        ciphertext: &[u8],
        endpoint: Option<bool>,
        link: Option<&LinkContext>,
        redelivery: bool,
        arrival: Option<network_view::MoveOver>,
    ) -> Result<SecureStep> {
        // 5B (A4): over the internet, a reachable pinned contact with bit 1 counts as direct for
        // membership traffic (batches, summaries and their receipts); copies keep their own gate.
        // The internet answer is taken ONCE, inside the filter below and under the session lock,
        // so this value and the filter can never disagree. A stale answer there is RoutesStale
        // for group payloads only, with nothing committed.
        let group_direct = AtomicBool::new(endpoint == Some(true));
        let label = Label {
            ratchet_pub: header.ratchet_pub,
            n: header.n,
        };
        let guard = sessions.lock(packet.source).await?;
        #[cfg(test)]
        let _membership_lock = {
            self.membership_locked.store(true, Ordering::Relaxed);
            struct Held<'a>(&'a AtomicBool);
            impl Drop for Held<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Relaxed);
                }
            }
            Held(&self.membership_locked)
        };
        // A blocked contact is still decrypted on a copy, but only the typed group-message
        // family may go on to commit the ratchet (D-42). Everything else, including a duplicate,
        // a restart, a failure to decrypt (which would send a reset) and a session ack, stops
        // here with nothing changed.
        let blocked = self.is_blocked(&packet.source);
        let now_ms = self.session_now_ms()?;
        let mailbox_duplicate = (!internet_origin())
            .then(|| self.drops.lock().unwrap().duplicate(packet.source, &label))
            .flatten();
        let label_known = mailbox_duplicate.is_some()
            || self
                .inbox
                .lock()
                .unwrap()
                .has_label(packet.source, &label)?;
        let restart_allowed = self.restart_allowed(packet.source);
        let check_group = !self
            .groups
            .allows_unscoped_group_receipt(packet.source, &self.contacts.read().unwrap());
        let group_refusal = AtomicBool::new(false);
        let routes_stale = AtomicBool::new(false);
        // Set by the filter when a receipt request names a stored group receipt and
        // the membership answer allowed it.
        let request_group = AtomicBool::new(false);
        // Set by the filter when a receipt names a membership log row and the
        // answer allowed it: the receipt arm confirms on this alone, with no
        // second membership read or outbox scan.
        let receipt_log = AtomicBool::new(false);
        // A blocked contact's group-family payload crosses the block only while a group joins the
        // two of us (D-42, D-45a): the same rule as for a capability probe. Without one it is
        // dropped with nothing saved, a first flight and a restart included. Asked once, before
        // the filter runs, and AFTER the contact's session lock was taken above: that order is
        // safe because `shares_group` reads memory only: it takes the `known` std mutex briefly,
        // with no await while it is held.
        let blocked_shares_group =
            blocked && self.groups.shares_group(self.identity.id(), packet.source);
        let format_dropped = AtomicBool::new(false);
        let filter_wanted = internet_origin() || blocked || endpoint.is_none() || check_group;
        let ignore = |bytes: &[u8]| {
            if Inner::format_of(bytes).is_ok_and(|version| {
                self.note_format(packet.source, version);
                version != FORMAT
            }) {
                format_dropped.store(true, Ordering::Relaxed);
                return true;
            }
            if !filter_wanted {
                return false;
            }
            let inner = Inner::from_authenticated_bytes(bytes);
            match inner {
                inner if internet_origin() => {
                    // One answer per group-family payload: take it, count a real refusal, or
                    // remember that the cache was unknown so the caller can delay it.
                    let filter = |answer: RouteAnswer| -> bool {
                        match answer {
                            RouteAnswer::Allowed => false,
                            RouteAnswer::Refused => {
                                self.group_network.drop("internet_unauthorized");
                                true
                            }
                            RouteAnswer::Unknown => {
                                routes_stale.store(true, Ordering::Relaxed);
                                true
                            }
                        }
                    };
                    if !blocked && let Ok(ref value) = inner {
                        match value {
                            Inner::GroupMsg(c) => {
                                return filter(
                                    self.internet_group_answer(c.group_id, packet.source),
                                );
                            }
                            Inner::GroupMsgReceipt(r) | Inner::GroupMsgReceiptRequest(r) => {
                                return filter(
                                    self.internet_group_answer(r.group_id, packet.source),
                                );
                            }
                            Inner::GroupEvents { .. } | Inner::GroupHave { .. } => {
                                let answer = self.internet_membership_answer(packet.source);
                                group_direct
                                    .store(answer == RouteAnswer::Allowed, Ordering::Relaxed);
                                return filter(answer);
                            }
                            Inner::Receipt { message_id } => {
                                // A receipt for a membership log row does group work:
                                // the three-way answer, here under the lock. Personal
                                // receipts keep their present behaviour below.
                                if self.internet_receipt_log_target(packet.source, *message_id) {
                                    let answer = self.internet_membership_answer(packet.source);
                                    #[cfg(test)]
                                    self.receipt_filter_ran.store(true, Ordering::Relaxed);
                                    receipt_log
                                        .store(answer == RouteAnswer::Allowed, Ordering::Relaxed);
                                    return filter(answer);
                                }
                                return false;
                            }
                            Inner::ReceiptRequest { message_id } => {
                                // Only a request naming a stored group receipt does group
                                // work and may go stale; any other request never waits.
                                if self.group_network.knows_receipt(packet.source, *message_id) {
                                    let answer = self.internet_membership_answer(packet.source);
                                    request_group
                                        .store(answer == RouteAnswer::Allowed, Ordering::Relaxed);
                                    return filter(answer);
                                }
                                return false;
                            }
                            _ => {}
                        }
                    }
                    // delivery check (D-94): hook 2 -- only the reserved channel's AppText, from a
                    // pinned, unblocked contact, joins the kinds this filter lets through.
                    blocked
                        || (!matches!(
                            inner,
                            Ok(Inner::Text { .. }
                                | Inner::Receipt { .. }
                                | Inner::ReceiptRequest { .. }
                                | Inner::Reaction { .. }
                                | Inner::SessionAck {}
                                | Inner::ItemOffer { .. }
                                | Inner::ItemWant { .. }
                                | Inner::PageClaim { .. }
                                | Inner::PageAsk { .. })
                        ) && !(self.check.hook2_allows()
                            && self.receive_contact(&packet.source).is_some()
                            && matches!(
                                inner,
                                Ok(Inner::AppText { channel, .. })
                                    if check::is_check_channel(&channel)
                            )))
                }
                Ok(inner) if blocked && !groupmsg::is_group_family_inner(&inner) => true,
                Ok(_) if blocked && !blocked_shares_group => true,
                Ok(
                    inner @ (Inner::GroupMsgHave(_)
                    | Inner::GroupMsgWant(_)
                    | Inner::GroupMsgSync(_)),
                ) if blocked => !self.blocked_catchup_request(
                    &inner,
                    key,
                    link,
                    redelivery || endpoint.is_none(),
                ),
                Err(_) if blocked => true,
                // Group messages never come by mailbox pickup (step 5).
                Ok(inner) if groupmsg::is_group_family_inner(&inner) => endpoint.is_none(),
                Ok(Inner::ContactMailbox(_)) => endpoint.is_none(),
                // An internet offer is a direct, established-session exchange
                // only: on mailbox pickup it is ignored and never answered.
                Ok(Inner::InternetOffer { .. }) => endpoint.is_none(),
                // Item offers/wants are direct-session exchanges: on mailbox pickup they are
                // ignored (key not used up).
                Ok(Inner::ItemOffer { .. } | Inner::ItemWant { .. }) => endpoint.is_none(),
                // A page claim or ask is direct-session only: never consumed from mailbox pickup.
                Ok(Inner::PageClaim { .. } | Inner::PageAsk { .. }) => endpoint.is_none(),
                // Reactions are direct-session exchanges only (a mailbox copy is never consumed).
                Ok(Inner::Reaction { .. } | Inner::GroupReaction { .. }) => endpoint.is_none(),
                Ok(Inner::GroupEvents { group_id, .. } | Inner::GroupHave { group_id, .. }) => {
                    if self
                        .group_exchange_contact(group_id, packet.source)
                        .is_err()
                    {
                        group_refusal.store(true, Ordering::Relaxed);
                        return true;
                    }
                    false
                }
                _ => false,
            }
        };
        let ignore_plaintext = Some(&ignore as &dyn Fn(&[u8]) -> bool);
        let pending = match sessions.try_receive_filtered_locked(
            &guard,
            &self.identity,
            key,
            header,
            ciphertext,
            label_known,
            *random_secret(),
            now_ms,
            restart_allowed,
            blocked,
            ignore_plaintext,
        )? {
            Received::Filtered if format_dropped.load(Ordering::Relaxed) => {
                return Ok(SecureStep::FormatMismatch);
            }
            Received::Filtered if group_refusal.load(Ordering::Relaxed) => {
                return Ok(self.secure_group_refusal(packet.source));
            }
            Received::Filtered if routes_stale.load(Ordering::Relaxed) => {
                return Err(internet::RoutesStale.into());
            }
            Received::Filtered if blocked => return Ok(SecureStep::Blocked),
            Received::Filtered => return Ok(SecureStep::IgnoredMailboxCopy),
            Received::Duplicate { .. }
            | Received::Deferred { .. }
            | Received::RestartRequested { .. }
            | Received::Undecryptable { .. }
                if blocked =>
            {
                return Ok(SecureStep::Blocked);
            }
            Received::Duplicate { via, .. } => {
                if endpoint.is_none() && mailbox_duplicate.is_some() {
                    return Ok(SecureStep::IgnoredMailboxCopy);
                }
                // Answer again only if the inbox still holds the message that carries this label
                // (a duplicate of a receipt or a request is never answered: it names no message
                // of ours). The label names the ratchet message and its inbox record names the
                // INNER id; the envelope that carried the duplicate may have any id.
                let answer = self
                    .inbox
                    .lock()
                    .unwrap()
                    .message_for_label(packet.source, &label)?;
                let answer = answer.or(mailbox_duplicate);
                // A duplicate is never decrypted, so the filter above did not run and
                // `group_direct` was never set from the membership answer. Over the
                // internet, look the stored group receipt up first and take the answer
                // only when there is one (still under the session lock): a duplicate
                // without one is never delayed as stale.
                // `group` carries the decision out: the caller must not ask again
                // after the lock, where a since-staled cache would swallow it.
                let (answer, group) = match (answer, internet_origin()) {
                    (Some(id), _) => (Some(id), false),
                    (None, false) => {
                        let receipt = group_direct
                            .load(Ordering::Relaxed)
                            .then(|| {
                                self.group_network
                                    .receipt_for_envelope(packet.source, packet.id)
                            })
                            .flatten();
                        let group = receipt.is_some();
                        (receipt, group)
                    }
                    (None, true) => {
                        match self
                            .group_network
                            .receipt_for_envelope(packet.source, packet.id)
                        {
                            None => (None, false),
                            Some(receipt) => match self.internet_membership_answer(packet.source) {
                                RouteAnswer::Allowed => (Some(receipt), true),
                                RouteAnswer::Refused => {
                                    self.group_network.drop("internet_unauthorized");
                                    (None, false)
                                }
                                RouteAnswer::Unknown => {
                                    return Err(internet::RoutesStale.into());
                                }
                            },
                        }
                    }
                };
                return Ok(SecureStep::Duplicate { answer, group, via });
            }
            Received::Deferred { reason } => {
                return Ok(SecureStep::Deferred {
                    reason: reason.name(),
                });
            }
            Received::RestartRequested {
                duplicate,
                first_flight,
            } => {
                if !duplicate {
                    self.record_restart_accepted(packet.source);
                }
                return Ok(SecureStep::RestartRequested {
                    duplicate,
                    first_flight,
                });
            }
            Received::Undecryptable {
                reason,
                live_chain,
                stale,
                first_flight,
                replayed,
                had_established,
                recent_initiator,
                ek_orphaned,
            } => {
                let verdict = reset_verdict(
                    reason,
                    live_chain,
                    stale,
                    first_flight,
                    replayed,
                    had_established,
                    recent_initiator,
                    ek_orphaned,
                );
                return Ok(SecureStep::Undecryptable(reason, verdict));
            }
            Received::Message(pending) => pending,
        };
        // The inner message must parse and carry a non-nil id; otherwise nothing is saved. Its id
        // is THE message id and is free of the envelope's id (a re-encryption of one message
        // travels under a new envelope id).
        let inner = match Inner::from_authenticated_bytes(&pending.plaintext)
            .and_then(|inner| check_inner_id(&inner).map(|()| inner))
        {
            Ok(inner) => inner,
            // A decrypted inner message that does not parse is the contact's bug, not a lost
            // session: never a reset.
            Err(_) => {
                return Ok(SecureStep::Undecryptable(
                    UndecryptableReason::Malformed,
                    ResetVerdict::Ignored,
                ));
            }
        };
        let via = pending.session_id;
        let started = pending.started;
        let pending_created = pending.pending_created;
        let promoted = pending.promoted.clone();
        let unconfirmed = pending.unconfirmed;
        let ack_due_session = pending.ack_due_session;
        let mut seen = Seen::No;
        let body = match inner {
            message @ (Inner::GroupMsg(_)
            | Inner::GroupMsgReceipt(_)
            | Inner::GroupMsgReceiptRequest(_)) => {
                // Content is committed (or a text-free stub kept) before the ratchet is
                // committed below and before any receipt is sent (GM-R13).
                let lane = if redelivery {
                    groupmsg::CatchupLane::Redelivery
                } else {
                    groupmsg::CatchupLane::NonDirect
                };
                let outcome = self.receive_group_inner(packet, via, lane, message).await?;
                match outcome {
                    groupmsg::GroupInnerOutcome::Receipt(answer) => Body::GroupMessage { answer },
                    groupmsg::GroupInnerOutcome::CatchUp(reply) => Body::CatchUp {
                        reply: reply.map(Box::new),
                    },
                }
            }
            catchup
            @ (Inner::GroupMsgHave(_) | Inner::GroupMsgWant(_) | Inner::GroupMsgSync(_)) => {
                let group = match &catchup {
                    Inner::GroupMsgHave(have) => have.group_id(),
                    Inner::GroupMsgWant(want) => want.group_id,
                    Inner::GroupMsgSync(sync) => sync.group_id,
                    _ => unreachable!("matched catch-up inner"),
                };
                let lane = if redelivery {
                    groupmsg::CatchupLane::Redelivery
                } else {
                    groupmsg::catchup_lane(link, &key, group)
                };
                let reply = self
                    .receive_catchup_inner(packet.source, Some(via), lane, catchup)
                    .await?;
                Body::CatchUp {
                    reply: reply.map(Box::new),
                }
            }
            Inner::ContactMailbox(update) => {
                let accepted = self.save_contact_mailbox(key, packet, &update, Some(label))?;
                #[cfg(test)]
                self.crash_at(CrashPoint::AfterInboxSave)?;
                Body::ContactMailbox(accepted.then(|| update.id()).transpose()?)
            }
            Inner::Receipt { message_id } => {
                // The delivery is confirmed (durably, idempotently) BEFORE the session commit: a
                // Secure receipt cannot be read again once consumed (its label is in the seen log
                // and its key is gone), so the confirmation must be durable first. A crash in
                // between leaves the session uncommitted and the redelivered receipt decrypts and
                // confirms again, harmlessly. Never stored in the inbox.
                // A log row confirmed here was allowed by the filter's answer,
                // carried out in `receipt_log`; the personal-row half below is
                // unchanged (and short-circuited away for a log row).
                // Step R5: a receipt naming a pending reaction of this chat confirms that send
                // (checked before the outbox; reaction ids are never outbox rows). The change
                // is in memory here and saved behind the debounce on a blocking thread.
                let reaction_chat = crate::chat_extras::ChatId::personal(packet.source);
                let reaction_receipt = self
                    .chat_extras
                    .pending(reaction_chat)
                    .iter()
                    .any(|row| row.id == message_id && row.awaiting.contains(&packet.source));
                if reaction_receipt {
                    self.chat_extras
                        .confirm_pending(reaction_chat, message_id, packet.source);
                    let _ = self.chat_extras.save(reaction_chat).await;
                } else if !internet_origin()
                    || receipt_log.load(Ordering::Relaxed)
                    || self.internet_receipt_target(packet.source, message_id)
                {
                    self.accept_receipt_over(message_id, packet.source, packet.id, arrival)?;
                }
                #[cfg(test)]
                self.crash_at(CrashPoint::AfterReceiptConfirm)?;
                Body::Receipt
            }
            Inner::ReceiptRequest { message_id } => Body::Request {
                message_id,
                group: if internet_origin() {
                    request_group.load(Ordering::Relaxed)
                } else {
                    endpoint == Some(true)
                        && self.group_network.knows_receipt(packet.source, message_id)
                },
            },
            Inner::SessionAck {} => Body::SessionAck,
            // Step R1: reactions are not handled yet (step R5); a `GroupReaction` waits for
            // groups. Committed with the session and ignored: no receipt, no event, nothing
            // saved. A `Text` with a `reply` needs no arm: its payload below drops the link, so
            // it is handled as an ordinary text for now (step R4 saves the link).
            Inner::GroupReaction { .. } => Body::Ignored,
            Inner::Reaction {
                id: reaction_id,
                to,
                mine,
                emoji,
                n,
            } => {
                // Step R5: only from exactly the pinned, unblocked contact on its authenticated
                // session (a blocked contact's non-group kinds are already filtered above).
                // Receiving a reaction proves version 3. Over the hourly limit the change is
                // dropped whole: no receipt, no store change.
                if self.is_blocked(&packet.source) || self.contact(&packet.source) != Some(key) {
                    return Ok(SecureStep::Blocked);
                }
                if !self.reaction_admit_in(packet.source) {
                    Body::Ignored
                } else {
                    let (receipt, changed) = self
                        .receive_reaction(packet.source, reaction_id, to, mine, emoji, n)
                        .await;
                    Body::Reaction { receipt, changed }
                }
            }
            // Item offers/wants (step P4): from the internet or a blocked sender they
            // are ignored here — committed with the session (the ratchet stays in
            // step), no receipt, nothing saved, no answer. Otherwise the message is
            // carried out and handled after the commit, sender-fit and all.
            Inner::ItemOffer {
                item_id,
                item_kind,
                group_id,
                total_len,
                piece_size,
                piece_count,
                hash,
                expiry_ms,
                sent_at_ms,
                key: piece_key,
                photo,
                voice,
                duration_ms,
                codec,
                store,
                page,
            } if self.is_blocked(&packet.source) => {
                let _ = (
                    item_id,
                    item_kind,
                    group_id,
                    total_len,
                    piece_size,
                    piece_count,
                    hash,
                    expiry_ms,
                    sent_at_ms,
                    piece_key,
                    photo,
                    voice,
                    duration_ms,
                    codec,
                    store,
                    page,
                );
                Body::Ignored
            }
            Inner::ItemOffer {
                item_id,
                item_kind,
                group_id,
                total_len,
                piece_size,
                piece_count,
                hash,
                expiry_ms,
                sent_at_ms,
                key: piece_key,
                photo,
                voice,
                duration_ms,
                codec,
                store,
                page,
            } => Body::ItemOffer {
                offer: Box::new(items::ItemOfferMsg {
                    item_id,
                    kind: item_kind,
                    group_id,
                    total_len,
                    piece_size,
                    piece_count,
                    hash,
                    expiry_ms,
                    sent_at_ms,
                    key: piece_key,
                    photo,
                    voice,
                    duration_ms,
                    codec,
                    store,
                    page,
                }),
            },
            Inner::ItemWant {
                item_id,
                status,
                ranges,
                reason,
            } if self.is_blocked(&packet.source) => {
                let _ = (item_id, status, ranges, reason);
                Body::Ignored
            }
            Inner::ItemWant {
                item_id,
                status,
                ranges,
                reason,
            } => Body::ItemWant {
                want: items::ItemWantMsg {
                    item_id,
                    status,
                    ranges,
                    reason,
                },
            },
            Inner::PageClaim {
                page_key,
                identity,
                signature,
                shelf,
            } if self.is_blocked(&packet.source) => {
                let _ = (page_key, identity, signature, shelf);
                Body::Ignored
            }
            Inner::PageClaim {
                page_key,
                identity,
                signature,
                shelf,
            } => Body::PageClaim {
                claim: Box::new(pathweft_core::PageClaim {
                    page_key,
                    identity,
                    signature,
                }),
                shelf,
            },
            Inner::PageAsk { label, have, ahead } => {
                if self.is_blocked(&packet.source) {
                    Body::Ignored
                } else {
                    Body::PageAsk {
                        label,
                        have,
                        ahead,
                        over_internet: internet_origin(),
                    }
                }
            }
            Inner::InternetOffer { record, answer, .. } => {
                // D-95: only from exactly the pinned, unblocked contact on
                // its authenticated session (the key the session accepted).
                if self.is_blocked(&packet.source) || self.contact(&packet.source) != Some(key) {
                    return Ok(SecureStep::Blocked);
                }
                let send_answer = self.internet_offer_receive(key, &record, answer).await?;
                Body::InternetOffer { send_answer }
            }
            event @ Inner::GroupEvents { .. } => {
                let (id, payload) = event
                    .into_payload()
                    .context("group events have no payload form")?;
                let group = groupnet::group_id(&payload).context("group payload required")?;
                if self.group_exchange_contact(group, packet.source).is_err() {
                    return Ok(self.secure_group_refusal(packet.source));
                }
                if group_direct.load(Ordering::Relaxed) && !self.groups.knows_group(group) {
                    // E-64: a batch for a group this node does not hold yet (an invitee whose
                    // join is still being saved) is dropped as on the plain path, but its message
                    // key is not used up. The sender resends this same sealed copy until it is
                    // receipted (E-43), so a resend that comes once the group is held is taken in
                    // and receipted. Used up, the key would leave every resend unreadable.
                    self.group_network.received.fetch_add(1, Ordering::Relaxed);
                    self.group_network.drop("unknown_group");
                    return Ok(SecureStep::GroupNotHeld);
                }
                let taken = self
                    .receive_group(
                        packet.source,
                        packet,
                        id,
                        payload,
                        group_direct.load(Ordering::Relaxed),
                    )
                    .await?;
                if self.group_exchange_contact(group, packet.source).is_err() {
                    return Ok(self.secure_group_refusal(packet.source));
                }
                if taken == groupnet::Taken::Later {
                    // E-65: refused by an hourly limit (a long catch-up). As in E-64, nothing is
                    // committed, so a resend of this same sealed copy is read once the limit
                    // allows it; used up, the key would leave every resend unreadable.
                    return Ok(SecureStep::GroupLimited);
                }
                Body::Group {
                    group,
                    answer: taken.receipt().then_some(id),
                }
            }
            Inner::GroupHave {
                group_id,
                tips,
                count,
                digest,
                version_hint,
                after,
            } => {
                let payload = Payload::GroupHave {
                    group_id,
                    tips,
                    count,
                    digest,
                    version_hint,
                    after,
                };
                if self
                    .group_exchange_contact(group_id, packet.source)
                    .is_err()
                {
                    return Ok(self.secure_group_refusal(packet.source));
                }
                self.receive_group(
                    packet.source,
                    packet,
                    packet.id,
                    payload,
                    group_direct.load(Ordering::Relaxed),
                )
                .await?;
                if self
                    .group_exchange_contact(group_id, packet.source)
                    .is_err()
                {
                    return Ok(self.secure_group_refusal(packet.source));
                }
                Body::Group {
                    group: group_id,
                    answer: None,
                }
            }
            text_inner => {
                // Step R4: take the reply link out before `into_payload` drops it, so the
                // stored text stays the ordinary form.
                let received_reply = match &text_inner {
                    Inner::Text { reply, .. } => *reply,
                    _ => None,
                };
                let sent_at_ms = text_inner.sent_at_ms();
                let (id, inner_payload) = text_inner
                    .into_payload()
                    .context("a text inner message has a payload")?;
                let text = inner_payload.clone().into_text();
                #[cfg(test)]
                self.crash_at(CrashPoint::BeforeInboxSave)?;
                seen = if pending.kind == ReceiveKind::New {
                    // Durable BEFORE the session is committed: a crash in between leaves the
                    // message and the old session, and the redelivery finds its label in the
                    // inbox (`Interrupted`).
                    self.expire_app_messages();
                    let now = outbox::now_ms()?;
                    // Released before a refusal is reported (the event sink may call back).
                    let result = self.inbox.lock().unwrap().accept_inner_unconfirmed(
                        &self.identity,
                        key,
                        packet,
                        id,
                        inner_payload,
                        now,
                        Some(label),
                        unconfirmed,
                    );
                    let accepted = result.inspect_err(|error| self.note_inbox_refusal(error))?;
                    // Step R4: the link is saved only for a text the inbox took as new, so a
                    // contact cannot add a quote to a message already held.
                    if let (Acceptance::New { .. }, Some(reply)) = (&accepted, received_reply) {
                        self.save_received_reply_link(packet.source, id, reply)
                            .await;
                    }
                    match accepted {
                        Acceptance::New { .. } => Seen::No,
                        Acceptance::Forgotten => Seen::Forgotten,
                        Acceptance::Duplicate => Seen::Duplicate,
                    }
                } else {
                    // Interrupted (label already in inbox): if a receipt was already stored, this
                    // message was committed and shown earlier (e.g. a replayed fallback first
                    // flight after its ek aged out of `seen_eks`), so treat as Duplicate and do
                    // not emit a second `text_received`. If unminted, the earlier receive crashed
                    // after inbox save and before commit, so finish showing and receipting it.
                    match self.inbox.lock().unwrap().receipt_slot(packet.source, id)? {
                        ReceiptSlot::Stored(_) => Seen::Duplicate,
                        ReceiptSlot::Unminted | ReceiptSlot::Plain => Seen::No,
                        ReceiptSlot::Absent => Seen::Forgotten,
                    }
                };
                #[cfg(test)]
                self.crash_at(CrashPoint::AfterInboxSave)?;
                Body::Text {
                    id,
                    text,
                    sent_at_ms,
                }
            }
        };
        #[cfg(test)]
        if *self.crash.lock().unwrap() == Some(CrashPoint::BeforeHelloDeletion) {
            sessions.commit_receive_without_hello_deletion(&guard, pending)?;
            self.crash_at(CrashPoint::BeforeHelloDeletion)?;
            unreachable!("the crash point was armed");
        }
        if matches!(body, Body::Group { .. } | Body::ContactMailbox(_))
            && self.is_blocked(&packet.source)
        {
            return Ok(SecureStep::Blocked);
        }
        #[cfg(test)]
        self.crash_at(CrashPoint::BeforeSessionCommit)?;
        let committed =
            sessions.commit_receive_locked(&guard, pending, now_ms, std::time::Instant::now())?;
        self.catchup_receive_committed(packet.source, None);
        if pending_created.is_some() {
            self.record_restart_accepted(packet.source);
        }
        if promoted.is_some() {
            #[cfg(test)]
            self.crash_at(CrashPoint::AfterPromotionBeforeReencrypt)?;
            // Old active session was just retired: move its orphaned outbox entries onto the
            // newly promoted session under the same contact lock.
            if self
                .reencrypt_locked(sessions, &guard, packet.source, key)
                .is_err()
            {
                self.emit("reencrypt_error", json!({"contact":packet.source}));
            }
            #[cfg(test)]
            self.crash_at(CrashPoint::AfterPromotionBeforeEvent)?;
        }
        Ok(SecureStep::Committed {
            body,
            seen,
            via,
            started,
            pending_created,
            promoted,
            unconfirmed,
            ack_due_session,
            replacement: committed.replacement.is_some(),
        })
    }

    fn note_active_send(&self, contact: NodeId, sealed: &crate::sessions::Sealed) {
        if sealed.is_active
            && sealed.sends_since_last_receive >= PEER_SILENT_AFTER
            && self
                .peer_silent_notified
                .lock()
                .unwrap()
                .insert((contact, sealed.record_id))
        {
            self.emit(
                "peer_silent",
                json!({"contact":contact,"unanswered":sealed.sends_since_last_receive}),
            );
        }
    }

    /// Confirm a pending responder record right after we accepted the peer's new first flight.
    /// A payload-free `SessionAck` on that record lets the peer's new initiator become
    /// established and answer with its own ack, which promotes the pending record and lets the
    /// re-encryption pass move waiting copies off the lost session. Used when the received
    /// message itself has no receipt to carry that confirmation.
    async fn send_pending_confirmation(
        &self,
        key: PublicKey,
        contact: NodeId,
        record_id: u32,
    ) -> Result<()> {
        let Some(sessions) = &self.sessions else {
            return Ok(());
        };
        if self.is_blocked(&contact) {
            return Ok(());
        }
        let plaintext = Inner::SessionAck {}.to_bytes()?;
        let sealed = {
            let guard = sessions.lock(contact).await?;
            if self.is_blocked(&contact) || !sessions.pending_responder_locked(&guard, record_id)? {
                return Ok(());
            }
            let now = self.reset_now();
            let mut recent = self.pending_confirmations.lock().unwrap();
            recent.retain(|_, at| now.saturating_duration_since(*at) < PENDING_CONFIRM_INTERVAL);
            if recent.contains_key(&contact) {
                return Ok(());
            }
            recent.insert(contact, now);
            drop(recent);
            self.mint_on_locked(sessions, &guard, contact, record_id, &plaintext)?
        };
        let Some(sealed) = sealed else {
            return Ok(());
        };
        self.note_active_send(contact, &sealed);
        let packet = self
            .identity
            .seal(key, Payload::secure(&sealed.header, &sealed.ciphertext))?;
        self.counters
            .session_acks_sent
            .fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        let dropped = self.drop_next_session_ack.swap(false, Ordering::Relaxed);
        #[cfg(not(test))]
        let dropped = false;
        if !dropped {
            let _ = self.endpoint_reply(packet, None).await;
        }
        Ok(())
    }

    /// Mint `Inner::SessionAck` once on an initiator record that has `ack_due == true` (the same
    /// save clears `ack_due`) and send it directly: best effort, no retry and no outbox entry, like
    /// a first-transmission receipt (docs/forward-secrecy-spec.md, Slice 4b section 8). A lost ack
    /// costs nothing durable: the initiator's next message proves the session anyway. Only a
    /// failure to mint (a store error) is an error; a failed transmit is not.
    async fn send_session_ack(
        &self,
        key: PublicKey,
        contact: NodeId,
        record_id: u32,
    ) -> Result<()> {
        let Some(sessions) = &self.sessions else {
            return Ok(());
        };
        #[cfg(test)]
        self.crash_at(CrashPoint::BeforeSessionAckMint)?;
        let plaintext = Inner::SessionAck {}.to_bytes()?;
        let sealed = {
            let guard = sessions.lock(contact).await?;
            // E-34 (owner, 4 Dec 2026): no ack to a blocked contact, even one made due by a
            // message that arrived before the block, so no ratchet key advances for them.
            // `ack_due` stays set: after an unblock, the hello pass sends the ack then.
            if self.is_blocked(&contact) {
                return Ok(());
            }
            sessions.mint_session_ack_locked(&guard, record_id, &plaintext)?
        };
        let Some(sealed) = sealed else {
            return Ok(());
        };
        self.note_active_send(contact, &sealed);
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterSessionAckMint)?;
        let packet = self
            .identity
            .seal(key, Payload::secure(&sealed.header, &sealed.ciphertext))?;
        self.counters
            .session_acks_sent
            .fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        let dropped = self.drop_next_session_ack.swap(false, Ordering::Relaxed);
        #[cfg(not(test))]
        let dropped = false;
        if !dropped {
            // Best effort: the message that made the ack due is already handled and answered.
            let _ = self.endpoint_reply(packet, None).await;
        }
        Ok(())
    }

    async fn issue_receipt(&self, key: PublicKey, message_id: Uuid) -> Result<()> {
        // E-35 (owner, 4 Dec 2026): no receipt to a blocked contact, even for a message that
        // arrived just before the block.
        if self.is_blocked(&key.node_id()) {
            return Ok(());
        }
        let receipt = self.identity.seal(key, Payload::Receipt { message_id })?;
        self.endpoint_reply(receipt, Some(message_id))
            .await
            .map(|_| ())
    }

    /// Answer a message that is due a receipt (a delivered text, a duplicate of one, or a receipt
    /// request that names one). A `Secure` message is answered on the **answer record** for `via`
    /// (the pending record if the message arrived on it, else the active record; when `via` is
    /// `None` from a plain `ReceiptRequest`, resolved from the message's stored labels). The stored
    /// receipt is reused only if its ratchet key belongs to the answer record's own sending keys;
    /// otherwise a fresh receipt is minted on the answer record and replaces it.
    async fn answer_receipt(
        &self,
        key: PublicKey,
        source: NodeId,
        message_id: Uuid,
        via: Option<u32>,
    ) -> Result<()> {
        let secure = match &self.sessions {
            Some(_) => matches!(
                self.inbox
                    .lock()
                    .unwrap()
                    .receipt_slot(source, message_id)?,
                ReceiptSlot::Unminted | ReceiptSlot::Stored(_)
            ),
            None => false,
        };
        let is_check = self.check_was_received(source, message_id);
        let reply = match (&self.sessions, secure) {
            (Some(sessions), true) => {
                let guard = match sessions.lock(source).await {
                    Ok(guard) => guard,
                    Err(err) => {
                        if is_check {
                            self.check_forget(source, message_id);
                        }
                        return Err(err);
                    }
                };
                // E-35 (owner, 4 Dec 2026): a block can land while this waits for the contact's
                // lock (blocking does not take it). Check under the lock, before a receipt is
                // minted, so no ratchet key advances for a blocked contact.
                if self.is_blocked(&source) {
                    if is_check {
                        self.check_forget(source, message_id);
                    }
                    return Ok(());
                }
                match self.reply_locked(sessions, &guard, key, source, message_id, via) {
                    Ok(reply) => reply,
                    Err(err) => {
                        if is_check {
                            self.check_forget(source, message_id);
                        }
                        return Err(err);
                    }
                }
            }
            _ => Reply::Plain,
        };
        if is_check {
            self.check_forget(source, message_id);
        }
        self.send_reply(key, message_id, reply).await
    }

    /// Decide the answer under the contact's lock (only `_locked` calls inside). A stored receipt
    /// is returned as it is ONLY when its ratchet key is one of the answer record's own recent
    /// sending keys: no ratchet step. Otherwise, if the answer record exists and has fewer than
    /// 800 sends since its last receive, the receipt is minted on the answer record (session
    /// saved), stored in the inbox record, and only then handed back for sending.
    fn reply_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        key: PublicKey,
        source: NodeId,
        message_id: Uuid,
        via: Option<u32>,
    ) -> Result<Reply> {
        let effective_via = match via {
            Some(id) => Some(id),
            None => {
                let labels = self.inbox.lock().unwrap().labels_for(source, message_id)?;
                if labels.is_empty() {
                    None
                } else {
                    sessions.label_owner_locked(guard, &labels)?
                }
            }
        };
        let target = sessions.reply_record_locked(guard, effective_via)?;
        let mut stale = false;
        let slot = self
            .inbox
            .lock()
            .unwrap()
            .receipt_slot(source, message_id)?;
        match slot {
            ReceiptSlot::Absent => return Ok(Reply::Nothing),
            ReceiptSlot::Plain => return Ok(Reply::Plain),
            ReceiptSlot::Stored(envelope) => {
                // Reusable only if sealed under one of the answer record's own recent sending
                // keys (slice 4b C2: e.g. a receipt minted on a pending record is replaced once a
                // late race loser re-encrypts onto the active record).
                if let Some(target_id) = target
                    && self.sealed_by_record(sessions, guard, key, target_id, &envelope)?
                {
                    return Ok(Reply::Stored(envelope));
                }
                stale = true;
            }
            ReceiptSlot::Unminted => {}
        }
        let Some(target_id) = target else {
            return Ok(Reply::Plain);
        };
        let plaintext = Inner::Receipt { message_id }.to_bytes()?;
        let Some(sealed) = self.mint_on_locked(sessions, guard, source, target_id, &plaintext)?
        else {
            return Ok(Reply::Plain);
        };
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterReceiptMint)?;
        let envelope = self
            .identity
            .seal(key, Payload::secure(&sealed.header, &sealed.ciphertext))?;
        if stale {
            self.inbox
                .lock()
                .unwrap()
                .replace_receipt(source, message_id, envelope.clone())?;
        } else {
            self.inbox
                .lock()
                .unwrap()
                .store_receipt(source, message_id, envelope.clone())?;
        }
        self.counters
            .secure_receipts_sent
            .fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterReceiptStore)?;
        Ok(Reply::Fresh(Box::new(envelope)))
    }

    /// True when `envelope` (one we sealed to `key`) is a `Secure` message whose ratchet key is
    /// one of the recent sending keys of specific non-retired `record_id`.
    fn sealed_by_record(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        key: PublicKey,
        record_id: u32,
        envelope: &Envelope,
    ) -> Result<bool> {
        let Ok(payload) = self.identity.open_sent(key, envelope) else {
            return Ok(false);
        };
        let Ok((header, _)) = payload.decode_secure() else {
            return Ok(false);
        };
        Ok(sessions
            .record_sending_keys_locked(guard, record_id)?
            .contains(&header.ratchet_pub))
    }

    /// True when `payload` is a `Secure` message whose ratchet key is one of the active record's
    /// recent sending keys (used to check whether a minted `ReceiptRequest` is still readable).
    fn payload_key_is_active(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        payload: &Payload,
    ) -> Result<bool> {
        let Ok((header, _)) = payload.decode_secure() else {
            return Ok(false);
        };
        let Some(active) = sessions.active_summary_locked(guard)? else {
            return Ok(false);
        };
        Ok(sessions
            .record_sending_keys_locked(guard, active.id)?
            .contains(&header.ratchet_pub))
    }

    /// Encrypt a receipt or a receipt request on a specific non-retired record (`record_id`), or
    /// `None` when it must go plain (missing/retired, 800 or more sends since its last receive, or
    /// full). The plain fallback is reported once per record.
    fn mint_on_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        contact: NodeId,
        record_id: u32,
        plaintext: &[u8],
    ) -> Result<Option<crate::sessions::Sealed>> {
        let Some(info) = sessions.record_send_info_locked(guard, record_id)? else {
            return Ok(None);
        };
        if info.sends_since_last_receive >= RECEIPT_SEND_LIMIT {
            self.note_receipts_plain(contact, info.id);
            return Ok(None);
        }
        match sessions.encrypt_on_locked(guard, record_id, plaintext) {
            Ok(sealed) => {
                self.note_active_send(contact, &sealed);
                Ok(Some(sealed))
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::SessionFull)
                ) =>
            {
                self.note_receipts_plain(contact, info.id);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Encrypt a receipt request on the active session, or `None` when it must go plain.
    fn mint_locked(
        &self,
        sessions: &SessionStore,
        guard: &ContactGuard,
        contact: NodeId,
        plaintext: &[u8],
    ) -> Result<Option<crate::sessions::Sealed>> {
        let Some(active) = sessions.active_summary_locked(guard)? else {
            return Ok(None);
        };
        self.mint_on_locked(sessions, guard, contact, active.id, plaintext)
    }

    fn note_receipts_plain(&self, contact: NodeId, session: u32) {
        self.counters.receipts_plain.fetch_add(1, Ordering::Relaxed);
        if self
            .plain_notified
            .lock()
            .unwrap()
            .insert((contact, session))
        {
            self.emit("receipts_plain", json!({"contact":contact}));
        }
    }

    async fn send_reply(&self, key: PublicKey, message_id: Uuid, reply: Reply) -> Result<()> {
        #[cfg(test)]
        {
            let delay = self.reply_delay_ms.swap(0, Ordering::Relaxed);
            if delay > 0 && !matches!(reply, Reply::Nothing) {
                sleep(Duration::from_millis(delay)).await;
            }
        }
        match reply {
            Reply::Nothing => Ok(()),
            Reply::Plain => self.issue_receipt(key, message_id).await,
            Reply::Fresh(envelope) => self
                .endpoint_reply(*envelope, Some(message_id))
                .await
                .map(|_| ()),
            Reply::Stored(envelope) => {
                let receipt_id = envelope.id;
                let wrapper = self
                    .identity
                    .seal(key, Payload::Redelivery { packet: *envelope })?;
                self.counters
                    .receipts_resent
                    .fetch_add(1, Ordering::Relaxed);
                self.emit(
                    "receipt_resent",
                    json!({"message_id":message_id,"receipt_id":receipt_id,"redelivery_id":wrapper.id}),
                );
                self.endpoint_reply(wrapper, Some(message_id))
                    .await
                    .map(|_| ())
            }
        }
    }

    /// A direct send. A `Secure` send spends a message number when the text is encrypted, before
    /// anything is on the wire. If the send then fails at a point where NO byte of the envelope was
    /// written to any connection (see [`State::originate_tracked`]: routing failed, no route, route
    /// discovery failed, the connect failed or timed out, the pending-send limit was reached since
    /// the pre-check), the number is given back (`rollback_unsent_locked`): the session returns to
    /// exactly its state before this send, but only if no other operation saved that contact's
    /// session file since. After a write was started, or when the rollback is refused, the number
    /// stays spent: a harmless gap that the receiver skips.
    async fn send_text(&self, to: NodeId, payload: Payload, timeout_ms: u64) -> Result<Value> {
        ensure!(
            (100..=10_000).contains(&timeout_ms),
            "timeout_ms must be 100..10000"
        );
        // The owner's own text over one ordinary message goes as several ordinary messages,
        // each sent and confirmed in order (0.3.23). An app text never splits.
        if let Payload::Text {
            text,
            reply,
            sent_at_ms,
        } = &payload
            && text.len() > pathweft_core::MAX_TEXT_BYTES
        {
            let parts = crate::text_split::split_text(text)?;
            let count = parts.len();
            let sent_at_ms = *sent_at_ms;
            // A split reply carries its link on the first part only (merge with 0.3.23).
            let first_reply = *reply;
            let mut summaries = Vec::with_capacity(count);
            for (index, part) in parts.into_iter().enumerate() {
                let part_reply = if index == 0 { first_reply } else { None };
                match Box::pin(self.send_text(
                    to,
                    Payload::Text {
                        text: part,
                        reply: part_reply,
                        sent_at_ms,
                    },
                    timeout_ms,
                ))
                .await
                {
                    Ok(summary) => summaries.push(summary),
                    Err(error) if summaries.is_empty() => return Err(error),
                    Err(error) => {
                        // The first part was confirmed, so its link is saved too (split reply).
                        if let (Some(first), Some(reply)) = (summaries.first(), &first_reply)
                            && let Some(first_id) = first["message_id"]
                                .as_str()
                                .and_then(|id| Uuid::parse_str(id).ok())
                        {
                            self.save_own_reply_link(to, first_id, *reply, false).await;
                        }
                        let delivered: Vec<String> = summaries
                            .iter()
                            .map(|summary| {
                                summary["message_id"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned()
                            })
                            .collect();
                        return Err(anyhow!(
                            "sent {} of {count} parts ({}); part {} failed: {error}",
                            delivered.len(),
                            delivered.join(", "),
                            delivered.len() + 1
                        ));
                    }
                }
            }
            // The sender's own link is keyed by the first part, which carries it (split reply).
            if let (Some(first), Some(reply)) = (summaries.first(), &first_reply)
                && let Some(first_id) = first["message_id"]
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
            {
                self.save_own_reply_link(to, first_id, *reply, false).await;
            }
            let mut returned = summaries.pop().unwrap_or(Value::Null);
            returned["parts"] = json!(count);
            returned["part_ids"] = json!(
                summaries
                    .iter()
                    .chain(std::iter::once(&returned))
                    .map(|summary| summary["message_id"].clone())
                    .collect::<Vec<_>>()
            );
            return Ok(returned);
        }
        self.refuse_blocked(&to)?;
        let key = self
            .contact(&to)
            .context("recipient has no pinned contact key")?;
        // Checked before the ratchet advances, so a full pool costs no message number. It is
        // checked again at insert time (another send may have filled the pool meanwhile).
        ensure!(
            self.pending.lock().unwrap().len() < MAX_PENDING,
            "pending-send limit reached"
        );
        let own_text = matches!(payload, Payload::Text { .. });
        let candidate = reply_candidate_of(&payload);
        let PreparedText {
            packet,
            started,
            unsent,
            ..
        } = self
            .prepare_text(to, key, payload, &Destination::Direct)
            .await?;
        let message_id = packet.id;
        let written = AtomicBool::new(false);
        let result = self
            .send_prepared(to, packet, started, timeout_ms, &written, own_text)
            .await;
        if result.is_err() && !written.load(Ordering::SeqCst) {
            self.rollback_unsent(to, unsent).await;
        }
        // Review nit: save the sender's own link also when the send timed out after writing
        // (the text may already be with the peer; a resend is deduped there by inner id).
        if (result.is_ok() || written.load(Ordering::SeqCst))
            && let Some(reply) = candidate
        {
            self.save_own_reply_link(to, message_id, reply, false).await;
        }
        result
    }

    /// Give back the message number of a send that failed before any byte was written.
    async fn rollback_unsent(&self, to: NodeId, unsent: Option<UnsentToken>) {
        self.rollback_unsent_counted(to, unsent, true).await;
    }

    /// [`State::rollback_unsent`]. `counted` says whether the send was counted in `secure_sent`
    /// (a prepared text is; a receipt is not).
    async fn rollback_unsent_counted(
        &self,
        to: NodeId,
        unsent: Option<UnsentToken>,
        counted: bool,
    ) {
        let (Some(sessions), Some(token)) = (&self.sessions, unsent) else {
            return;
        };
        let started = token.started_session();
        let outcome = async {
            let guard = sessions.lock(to).await?;
            sessions.rollback_unsent_locked(&guard, token)
        }
        .await;
        // Something else saved the contact's session since (`Ok(false)`), or the store failed: the
        // gap stays (harmless).
        if let Ok(true) = outcome {
            self.peer_silent_notified
                .lock()
                .unwrap()
                .retain(|(contact, _)| *contact != to);
            if counted {
                self.counters.secure_sent.fetch_sub(1, Ordering::Relaxed);
            }
            self.counters
                .sends_rolled_back
                .fetch_add(1, Ordering::Relaxed);
            self.emit(
                "send_rolled_back",
                json!({"contact":to,"session_removed":started}),
            );
        }
    }

    /// Everything after the envelope exists: the pending entry, the transmission and the wait for
    /// the receipt. `written` is set just before the first write can start.
    async fn send_prepared(
        &self,
        to: NodeId,
        packet: Envelope,
        started: Option<FirstFlight>,
        timeout_ms: u64,
        written: &AtomicBool,
        own_text: bool,
    ) -> Result<Value> {
        let id = packet.id;
        let (reply, receive) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            ensure!(pending.len() < MAX_PENDING, "pending-send limit reached");
            pending.insert(
                id,
                Pending {
                    recipient: to,
                    own_text,
                    reply,
                },
            );
        }
        let _pending = PendingSend {
            id,
            pending: &self.pending,
        };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let discovered = AtomicBool::new(false);
        let result = timeout_at(deadline, async {
            let used = self
                .originate_tracked_move(packet, Some(deadline), Some(written), own_text)
                .await?;
            discovered.store(used, Ordering::Relaxed);
            receive.await.context("delivery confirmation was cancelled")
        })
        .await;
        if !matches!(result, Ok(Ok(_))) && discovered.load(Ordering::Relaxed) {
            // No receipt on a discovered path: forget it so the next attempt rediscovers.
            self.discover(Input::Invalidate { destination: to }).await;
        }
        let receipt_id = result.context("delivery not confirmed before timeout")??;
        let mut delivered =
            json!({"status":"delivered", "message_id":id,"recipient":to,"receipt_id":receipt_id});
        if let Some(first_flight) = started {
            delivered["first_flight"] = json!(first_flight);
        }
        Ok(delivered)
    }

    fn apps(&self) -> Result<&Arc<Mutex<Registry>>> {
        self.apps.as_ref().context("desktop app access is disabled")
    }

    fn authenticate_app(&self, pass: AppPass) -> Result<(AppChannel, Vec<NodeId>)> {
        let apps = self.apps()?.lock().unwrap();
        let grant = apps.authenticate(&pass)?;
        // delivery check (D-94): no app pass may ever use the reserved channel.
        self.refuse_check_channel(grant.channel)?;
        Ok((grant.channel.clone(), grant.contacts.to_vec()))
    }

    /// The channel of an approved app that holds the groups permission. A desktop permission is
    /// read from the registry on every request, so clearing it or revoking the app stops the
    /// replies at once.
    fn authenticate_groups(&self, caller: &GroupCaller) -> Result<AppChannel> {
        let channel = self.with_groups_grant(caller, |grant| Ok(grant.channel.clone()))?;
        // delivery check (D-94): no app pass may ever use the reserved channel.
        self.refuse_check_channel(&channel)?;
        Ok(channel)
    }

    /// No awaits inside `authorized`. A desktop grant change and a local app commit are
    /// ordered with respect to each other, including when either one fails to save.
    fn with_groups_grant<T>(
        &self,
        caller: &GroupCaller,
        authorized: impl FnOnce(Grant<'_>) -> Result<T>,
    ) -> Result<T> {
        match caller {
            GroupCaller::Pass(pass) => {
                let apps = self.apps()?.lock().unwrap();
                authorized(apps.groups_grant(pass)?)
            }
            GroupCaller::Host {
                channel, contacts, ..
            } => authorized(Grant {
                channel,
                contacts,
                groups: true,
            }),
        }
    }

    async fn app_group_create(&self, caller: GroupCaller, name: String) -> Result<Value> {
        let operation = match caller {
            GroupCaller::Pass(pass) => crate::groups::Operation::AppCreate {
                name,
                pass,
                apps: Arc::clone(self.apps()?),
            },
            GroupCaller::Host { channel, .. } => crate::groups::Operation::Create { name, channel },
        };
        let created = self.group_request(None, operation).await?;
        Ok(json!({"group":created["group"]}))
    }

    /// D-39: the groups of the app's own channel. The reply is built from checked membership and
    /// the owner's key decisions alone, so it is the same whether or not the owner has blocked
    /// anyone; nothing here reads the block list, a route or an invitation.
    async fn app_group_status(&self, caller: GroupCaller, start: usize) -> Result<Value> {
        let channel = self.authenticate_groups(&caller)?;
        let reply = self
            .group_operation_raw(None, crate::groups::Operation::AppStatus { channel, start })
            .await?;
        // The permission can be cleared, or the app revoked, while the reply is being built. Ask
        // again just before answering, so a revoke stops the replies at once (D-39).
        self.authenticate_groups(&caller)?;
        Ok(reply)
    }

    async fn app_group_read(
        &self,
        caller: GroupCaller,
        group: NodeId,
        query: groupmsg::ChatRead,
    ) -> Result<Value> {
        let channel = self.authenticate_groups(&caller)?;
        let own_chat = matches!(caller, GroupCaller::Host { own_chat: true, .. });
        let reply = self.app_chat_read(&channel, group, query, own_chat).await;
        // A read may have waited for a group transaction or blocking disk work.
        // Recheck the pass even for a failed lookup before returning its result.
        self.authenticate_groups(&caller)?;
        reply
    }

    async fn app_send(&self, pass: AppPass, to: NodeId, message: String) -> Result<Value> {
        let (channel, contacts) = self.authenticate_app(pass)?;
        // A blocked contact answers exactly like one outside the grant, so an app cannot tell.
        ensure!(
            contacts.contains(&to) && !self.is_blocked(&to),
            "recipient is outside the app grant"
        );
        Self::hide_block_from_app(
            self.send_text(
                to,
                Payload::AppText {
                    channel,
                    text: message,
                    sent_at_ms: outbox::now_ms()?,
                },
                3000,
            )
            .await,
        )
    }

    async fn app_queue(
        &self,
        pass: AppPass,
        to: NodeId,
        message: String,
        lifetime_ms: Option<u64>,
        hops: Option<u8>,
    ) -> Result<Value> {
        let _ordering = self.app_queue_lock.lock().await;
        let (channel, contacts) = self.authenticate_app(pass)?;
        ensure!(
            contacts.contains(&to) && !self.is_blocked(&to),
            "recipient is outside the app grant"
        );
        Self::hide_block_from_app(
            self.queue_app_text(channel, to, message, lifetime_ms, hops)
                .await,
        )
    }

    fn app_outbox(&self, pass: AppPass) -> Result<Value> {
        let (channel, contacts) = self.authenticate_app(pass)?;
        Ok(self.outbox.lock().unwrap().app_list(&channel, &contacts))
    }

    /// D-16: an app cancels one of its own unsent queued sends. The outbox answers an id that is
    /// not this app's exactly like an unknown id.
    fn app_outbox_cancel(&self, channel: &AppChannel, message_id: Uuid) -> Result<Value> {
        let result = self.outbox.lock().unwrap().cancel_app(
            channel,
            message_id,
            outbox::now_ms().unwrap_or(0),
        );
        if result.is_ok() {
            self.outbox_wake.notify_one();
        }
        result
    }

    /// D-16: an app forgets one of its own finished sends, which gives its outbox place back.
    fn app_outbox_forget(&self, channel: &AppChannel, message_id: Uuid) -> Result<Value> {
        let result = self.outbox.lock().unwrap().forget_app(channel, message_id);
        if result.is_ok() {
            self.outbox_wake.notify_one();
        }
        result
    }

    /// D-16: an app was revoked or uninstalled: cancel its waiting outbox entries (queued, in
    /// flight, unconfirmed). They finish as `cancelled` and are removed 24 hours later.
    fn cancel_app_outbox(&self, channel: &AppChannel) -> Result<usize> {
        let cancelled = self
            .outbox
            .lock()
            .unwrap()
            .cancel_waiting_for_app(channel, outbox::now_ms().unwrap_or(0))?;
        if cancelled > 0 {
            self.emit(
                "app_outbox_cancelled",
                json!({"channel":channel,"count":cancelled}),
            );
        }
        Ok(cancelled)
    }

    /// D-16: remove app outbox entries 24 hours after they finished (checked every minute, and
    /// once at start inside `Outbox::open`). Only with a set clock.
    fn expire_app_outbox(&self) {
        let Ok(now) = outbox::now_ms() else {
            return;
        };
        let mut outbox = self.outbox.lock().unwrap();
        let _ = outbox.sweep_app_entries(now);
        // Group copies that expired or were cancelled (owner confirmed, D-23).
        let _ = outbox.sweep_group_entries(now);
    }

    fn app_inbox(
        &self,
        pass: AppPass,
        operation: impl FnOnce(&mut Inbox, Scope<'_>) -> Result<Value>,
    ) -> Result<Value> {
        let (channel, contacts) = self.authenticate_app(pass)?;
        self.scoped_inbox(&channel, &contacts, operation)
    }

    fn scoped_inbox(
        &self,
        channel: &AppChannel,
        contacts: &[NodeId],
        operation: impl FnOnce(&mut Inbox, Scope<'_>) -> Result<Value>,
    ) -> Result<Value> {
        // A blocked contact's messages are hidden from apps while the block lasts (E-14 follow-up,
        // 4 Dec 2026): the app's scope leaves them out, so `inbox` does not list them and
        // `inbox_read` and `inbox_forget` answer exactly as for an unknown id. Nothing is deleted;
        // unblocking shows them again. The owner's inbox is not scoped this way.
        let contacts: Vec<_> = contacts
            .iter()
            .copied()
            .filter(|id| self.receive_contact(id).is_some())
            .collect();
        let scope = Scope::App {
            channel,
            contacts: &contacts,
        };
        operation(&mut self.inbox.lock().unwrap(), scope)
    }

    async fn app_request(self: &Arc<Self>, request: AppRequest) -> Response {
        // delivery check (D-94): the reserved channel cannot be requested by an app.
        if let AppRequest::RequestAccess { channel } = &request
            && check::is_check_channel(channel)
        {
            return Response::failure("the delivery check channel is reserved");
        }
        let result = match request {
            AppRequest::RequestAccess { channel } => self
                .ensure_not_personal("take app access requests")
                .and_then(|()| self.apps())
                .and_then(|apps| apps.lock().unwrap().request(channel)),
            AppRequest::AccessStatus { pass } => self
                .apps()
                .and_then(|apps| apps.lock().unwrap().access_status(pass.as_ref())),
            AppRequest::Send { pass, to, message } => self.app_send(pass, to, message).await,
            AppRequest::Queue {
                pass,
                to,
                message,
                lifetime_ms,
                hops,
            } => self.app_queue(pass, to, message, lifetime_ms, hops).await,
            AppRequest::Outbox { pass } => self.app_outbox(pass),
            AppRequest::GroupStatus { pass, start } => {
                self.app_group_status(GroupCaller::Pass(pass), start).await
            }
            AppRequest::GroupCreate { pass, name } => {
                self.app_group_create(GroupCaller::Pass(pass), name).await
            }
            AppRequest::GroupAdd {
                pass,
                group,
                contact,
            } => {
                self.app_group_add(GroupCaller::Pass(pass), group, contact)
                    .await
            }
            AppRequest::GroupSend {
                pass,
                group,
                text,
                lifetime_ms,
                hops,
            } => {
                self.app_group_post(
                    GroupCaller::Pass(pass),
                    group,
                    groupmsg::ChatPost::Text(text),
                    lifetime_ms,
                    hops,
                )
                .await
            }
            AppRequest::GroupRetract {
                pass,
                group,
                target_msg_id,
                lifetime_ms,
                hops,
            } => {
                self.app_group_post(
                    GroupCaller::Pass(pass),
                    group,
                    groupmsg::ChatPost::Retract(target_msg_id),
                    lifetime_ms,
                    hops,
                )
                .await
            }
            AppRequest::GroupMessages { pass, group, start } => {
                self.app_group_read(
                    GroupCaller::Pass(pass),
                    group,
                    groupmsg::ChatRead::Page {
                        start,
                        limit: groupmsg::APP_MESSAGE_PAGE,
                        since: None,
                    },
                )
                .await
            }
            AppRequest::GroupMessageRead {
                pass,
                group,
                message_id,
            } => {
                self.app_group_read(
                    GroupCaller::Pass(pass),
                    group,
                    groupmsg::ChatRead::Message(message_id),
                )
                .await
            }
            AppRequest::GroupMessageForget {
                pass,
                group,
                message_id,
            } => {
                self.group_forget_text(Some(GroupCaller::Pass(pass)), group, &message_id)
                    .await
            }
            AppRequest::GroupOutbox { pass, group, start } => {
                self.app_group_read(
                    GroupCaller::Pass(pass),
                    group,
                    groupmsg::ChatRead::Outbox(start),
                )
                .await
            }
            AppRequest::GroupOutboxCancel {
                pass,
                group,
                message_id,
            } => {
                self.app_group_outbox_edit(
                    GroupCaller::Pass(pass),
                    group,
                    &message_id,
                    groupmsg::OutboxEdit::Cancel,
                )
                .await
            }
            AppRequest::GroupOutboxForget {
                pass,
                group,
                message_id,
            } => {
                self.app_group_outbox_edit(
                    GroupCaller::Pass(pass),
                    group,
                    &message_id,
                    groupmsg::OutboxEdit::Forget,
                )
                .await
            }
            AppRequest::OutboxCancel { pass, message_id } => self
                .authenticate_app(pass)
                .and_then(|(channel, _)| self.app_outbox_cancel(&channel, message_id)),
            AppRequest::OutboxForget { pass, message_id } => self
                .authenticate_app(pass)
                .and_then(|(channel, _)| self.app_outbox_forget(&channel, message_id)),
            AppRequest::Inbox { pass } => {
                self.app_inbox(pass, |inbox, scope| Ok(app_inbox_reply(inbox, scope)))
            }
            AppRequest::InboxRead {
                pass,
                message_id,
                source,
            } => self.app_inbox(pass, |inbox, scope| {
                inbox.read(message_id, source, &self.identity, scope)
            }),
            AppRequest::InboxForget {
                pass,
                message_id,
                source,
            } => {
                let result =
                    self.app_inbox(pass, |inbox, scope| inbox.forget(message_id, source, scope));
                self.share_full_reported.lock().unwrap().clear();
                result
            }
        };
        match result {
            Ok(value) => Response::success(value),
            Err(error) => Response::failure(error),
        }
    }

    async fn group_request(
        &self,
        group: Option<NodeId>,
        operation: crate::groups::Operation,
    ) -> Result<Value> {
        let mut value = self.group_operation_raw(group, operation).await?;
        if let Some(publication) = value
            .as_object_mut()
            .and_then(|fields| fields.remove("publish"))
        {
            self.publish_group(publication).await;
        }
        Ok(value)
    }

    pub(super) async fn group_operation_raw(
        &self,
        group: Option<NodeId>,
        operation: crate::groups::Operation,
    ) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let name = self.name.clone();
        let sink = Arc::clone(&self.events);
        // A change to the log or to a key decision can end a group-only peer's authorisation.
        let publishes = matches!(
            operation,
            crate::groups::Operation::Write(_)
                | crate::groups::Operation::Replace { .. }
                | crate::groups::Operation::InvitePublish { .. }
                | crate::groups::Operation::InviteRevoke { .. }
                | crate::groups::Operation::InviteLeave { .. }
        );
        let key_decision = matches!(operation, crate::groups::Operation::KeyDecision { .. });
        let membership_may_change = publishes
            || matches!(
                operation,
                crate::groups::Operation::Ingest { .. }
                    | crate::groups::Operation::InviteJoin { .. }
                    | crate::groups::Operation::RepairImport { .. }
                    | crate::groups::Operation::KeyDecision { .. }
                    | crate::groups::Operation::NetworkEvents { .. }
            );
        let may_end_scope = membership_may_change;
        // Intake must not hold this lock while it waits for the group. For example, a
        // contact block has to finish its sweep before that intake takes its final gate.
        let removal_guard = if publishes {
            Some(self.scoped_live.removal_sweep.lock().await)
        } else {
            None
        };
        let result = self
            .groups
            .request(
                Arc::clone(&self.identity),
                Arc::clone(&self.contacts),
                group,
                operation,
                |contact| self.is_blocked(contact),
                move |event, details| {
                    sink(json!({"node":name,"event":event,"details":details}));
                },
            )
            .await;
        // Wake before removal notices and scope cleanup can wait on network I/O.
        // Invite confirmation, summary deltas and imports all publish here.
        if membership_may_change
            && result.is_ok()
            && let Some(group) = group
            && self
                .groups
                .unchecked_rejoin(group, self.identity.id())
                .is_some()
        {
            self.groupmsg.catchup_wake.notify_one();
        }
        if may_end_scope && let Ok(value) = &result {
            // Members this change removes lose their routes in the sweep below. Keep what the one
            // removal notice of a group-only member needs first (D-32).
            if let Some((group, removed, payload)) = groupnet::removed_by(value) {
                let mut notices = self.removal_notice_routes(group, &removed);
                for peer in removed {
                    if self.contact(&peer).is_none() {
                        self.send_removal_notice(group, peer, &payload, notices.remove(&peer))
                            .await;
                    }
                }
            }
            drop(removal_guard);
            self.sweep_scopes().await;
            // A removal or a key decision may end the copies waiting for a member.
            self.groupmsg.wake.notify_one();
            if let Some(group) = group {
                if key_decision {
                    // A newly approved key can make a held citation eligible
                    // without changing the signed membership revision.
                    self.catchup_evidence_changed(group);
                } else if membership_may_change {
                    self.groupmsg.catchup_wake.notify_one();
                }
            }
        }
        result
    }

    /// Owner command `group forget`. Allowed on a public relay (no `ensure_not_personal`): it only
    /// removes group state. When no group file is left, the saved receipts go too, because they are
    /// not kept per group and would keep a former group node from starting as a relay.
    /// Leave `group`. The invitations this node sent for it close with the leave, as expired, as
    /// a forget closes them: an inviter who is no member can never publish their adds, and each
    /// would hold one of the group's places and one of the node's eight for up to its lifetime
    /// (E-74 review L2). They close only once the leave is saved and this node is no member; a
    /// refused leave keeps them.
    async fn group_leave(&self, group: NodeId) -> Result<Value> {
        let value = self
            .group_request(
                Some(group),
                crate::groups::Operation::Write(pathweft_core::group::EventBody::Leave),
            )
            .await?;
        let _invitations = self.invitations.operations.lock().await;
        let owner = self.identity.id();
        if !self
            .groups
            .group_members(group)
            .is_some_and(|members| members.contains(&owner))
        {
            self.close_own_invitations_locked(group)?;
        }
        Ok(value)
    }

    async fn group_forget(&self, group: NodeId) -> Result<Value> {
        let _invitations = self.invitations.operations.lock().await;
        // The invitations this node sent for the group go with it; one sent to this node stays
        // and still refuses the forget (E-66: after leaving, the person can forget the group).
        self.close_own_invitations_locked(group)?;
        // Do not let a send or restart repair carry an old item across forget
        // between the history save and its outbox enqueue.
        let commit = self.groupmsg.send_commit.lock().await;
        let owner = self.identity.id();
        let routes = self.scoped_routes.clone();
        let (value, cleared) = self
            .groups
            .forget(owner, group, move || {
                routes.remove(|saved_group, _| saved_group == group)
            })
            .await?;
        self.groupmsg.reconciled_remove(group);
        drop(commit);
        // The group's extras go only now that the forget itself succeeded: deleting them
        // first would lose reactions and links for a group that stays when the forget is
        // refused (an operation running, an invitation held). A crash between the group
        // forget and this line leaves the extras file behind, which startup `reconcile`
        // removes because the group is then unknown.
        let _ = self
            .chat_extras
            .forget(crate::chat_extras::ChatId::group(group))
            .await;
        for (group, peer) in cleared {
            self.scoped_scope_ended(peer, group).await;
        }
        self.group_network.forget_group(group);
        // The group's items leave with it (step P4).
        self.item_group_removed(group).await;
        self.sweep_scopes().await;
        if value["files"] == 0 {
            self.group_network.clear_receipts().await?;
        }
        self.emit("group_forgotten", json!({"group":group}));
        if value["message_number_note_skipped"] == true {
            // The store could not be read, so the D-43 note of the last message number was not
            // kept: a later re-join of this group may number from 1 again.
            self.emit("group_message_number_note_skipped", json!({"group":group}));
        }
        Ok(value)
    }

    fn group_contact(&self, contact: NodeId) -> Result<PublicKey> {
        ensure!(!self.is_blocked(&contact), "contact is blocked");
        self.contacts
            .read()
            .unwrap()
            .get(&contact)
            .copied()
            .context("unknown contact")
    }

    async fn request(self: &Arc<Self>, request: Request) -> Response {
        use crate::groups::Operation;
        use pathweft_core::group::EventBody;
        // delivery check (D-94): no ordinary owner operation may send or read on the reserved
        // channel (sends, queues, inbox reads/forgets, app clears, group creation on it, and
        // cancelling or forgetting a check entry by id), nor approve an app for it.
        {
            let reserved = |channel: &Option<AppChannel>| {
                channel.as_ref().is_some_and(check::is_check_channel)
            };
            let bad = match &request {
                Request::Send { channel, .. }
                | Request::Queue { channel, .. }
                | Request::QueueMailbox { channel, .. }
                | Request::Inbox { channel }
                | Request::InboxRead { channel, .. }
                | Request::InboxForget { channel, .. } => reserved(channel),
                Request::GroupCreate { channel, .. } => check::is_check_channel(channel),
                Request::InboxForgetApp { channel }
                | Request::OutboxCancelApp { channel }
                | Request::GroupForgetApp { channel } => check::is_check_channel(channel),
                Request::Cancel { message_id } | Request::Forget { message_id } => {
                    self.refuse_check_entry(*message_id).is_err()
                }
                Request::AppApprove { request_id, .. } => self.apps().is_ok_and(|apps| {
                    apps.lock()
                        .unwrap()
                        .approved_channel(*request_id)
                        .is_some_and(|channel| check::is_check_channel(&channel))
                }),
                _ => false,
            };
            if bad {
                return Response::failure("the delivery check channel is reserved");
            }
        }
        let result = match request {
            Request::GroupCreate { name, channel } => {
                self.group_request(None, Operation::Create { name, channel })
                    .await
            }
            Request::GroupList { start } => {
                self.group_request(None, Operation::List { start }).await
            }
            Request::GroupShow { group, start } => {
                let contacts = self.contacts.read().unwrap().clone();
                let view = self.exchange_view(&contacts, self.invitations.phases(group));
                self.group_request(
                    Some(group),
                    Operation::ShowNetwork {
                        start,
                        view: Box::new(view),
                    },
                )
                .await
            }
            Request::GroupExport { group, start } => {
                self.group_request(Some(group), Operation::Export { start })
                    .await
            }
            Request::GroupKeys { group, start } => {
                self.group_request(None, Operation::Keys { group, start })
                    .await
            }
            Request::GroupForget { group } => self.group_forget(group).await,
            Request::GroupMessageSend {
                group,
                text,
                lifetime_ms,
                hops,
            } => {
                self.group_message_send(group, text, lifetime_ms, hops)
                    .await
            }
            Request::GroupMessageRetract {
                group,
                target,
                lifetime_ms,
                hops,
            } => {
                self.group_message_retract(group, &target, lifetime_ms, hops, false)
                    .await
            }
            Request::GroupMessages { group, start } => self.group_message_list(group, start).await,
            Request::GroupMessageOutbox { group, start } => self.group_message_outbox(group, start),
            Request::GroupMessageCancel { group, message } => {
                self.group_message_cancel(group, &message)
            }
            Request::GroupMessageForget { group, message } => {
                self.group_outbox_forget(group, &message)
            }
            Request::GroupMessageForgetText { group, message } => {
                self.group_forget_text(None, group, &message).await
            }
            Request::GroupForgetApp { channel } => self.group_forget_app(&channel).await,
            Request::GroupRoute { group, peer, via } => self
                .ensure_not_personal("keep personal groups")
                .and_then(|()| self.set_scoped_route(group, peer, via)),
            Request::GroupRouteStatus { group, peer } => {
                self.scoped_route_status(group, peer).await
            }
            Request::GroupRouteClear { group, peer } => self.clear_scoped_route(group, peer),
            Request::GroupKeyApprove {
                group,
                old,
                new,
                event,
            } => {
                self.group_request(
                    Some(group),
                    Operation::KeyDecision {
                        old,
                        new,
                        event,
                        approve: true,
                    },
                )
                .await
            }
            Request::GroupKeyReject {
                group,
                old,
                new,
                event,
            } => {
                self.group_request(
                    Some(group),
                    Operation::KeyDecision {
                        old,
                        new,
                        event,
                        approve: false,
                    },
                )
                .await
            }
            Request::GroupInvite {
                group,
                contact,
                card,
                label,
                via,
                lifetime_ms,
            } => {
                self.invite_create(group, contact, card, label, via, lifetime_ms)
                    .await
            }
            Request::GroupInviteImport { reference, via } => {
                self.invite_import(&reference, via).await
            }
            Request::GroupInvitations => self.invite_list().await,
            Request::GroupInviteAccept {
                group,
                offer,
                add_event_id,
            } => self.invite_decide(group, offer, true, add_event_id).await,
            Request::GroupInviteDecline { group, offer } => {
                self.invite_decide(group, offer, false, None).await
            }
            Request::GroupAdd {
                group,
                contact,
                label,
            } => match self
                .ensure_not_personal("keep personal groups")
                .and_then(|()| self.group_contact(contact))
            {
                Ok(identity) => {
                    self.group_request(
                        Some(group),
                        Operation::Write(EventBody::Add {
                            identity,
                            replaces: None,
                            label,
                        }),
                    )
                    .await
                }
                Err(error) => Err(error),
            },
            Request::GroupRemove { group, member } => {
                self.group_request(Some(group), Operation::Write(EventBody::Remove(member)))
                    .await
            }
            Request::GroupReplace {
                group,
                old,
                new_card,
            } => match self
                .ensure_not_personal("keep personal groups")
                .and_then(|()| Ok(pathweft_core::ContactCard::parse(&new_card)?.key))
            {
                Ok(new) => {
                    self.group_request(Some(group), Operation::Replace { old, new })
                        .await
                }
                Err(error) => Err(error),
            },
            Request::GroupPromote { group, member } => {
                self.group_request(Some(group), Operation::Write(EventBody::Promote(member)))
                    .await
            }
            Request::GroupDemote { group, member } => {
                self.group_request(Some(group), Operation::Write(EventBody::Demote(member)))
                    .await
            }
            Request::GroupLeave { group } => self.group_leave(group).await,
            Request::GroupRepairImport { group, events } => {
                self.group_request(Some(group), Operation::RepairImport { events })
                    .await
            }
            Request::GroupIngest {
                group,
                contact,
                events,
            } => match self
                .ensure_not_personal("keep personal groups")
                .and_then(|()| self.group_contact(contact))
            {
                Ok(_) => {
                    self.group_request(
                        Some(group),
                        Operation::Ingest {
                            sender: contact,
                            events,
                        },
                    )
                    .await
                }
                Err(error) => Err(error),
            },
            Request::ItemCanSend {
                contact,
                group,
                kind,
            } => self.item_can_send(contact, group, &kind).await,
            Request::ItemList {
                contact,
                group,
                start,
                limit,
            } => self.item_list(contact, group, start, limit).await,
            Request::ItemRecipients { id } => self.item_recipients(id).await,
            Request::ItemRead {
                id,
                part,
                offset,
                max,
            } => self.item_read(id, &part, offset, max).await,
            Request::ItemRetry { id } => self.item_retry(id).await,
            Request::ItemDelete { id } => self.item_delete(id).await,
            Request::ItemDeleteAll { kind } => self.item_delete_all(kind.as_deref()).await,
            Request::ItemSpace => self.item_space().await,
            Request::ItemRevision => self.item_revision().await,
            Request::PagePublish {
                label,
                title,
                name,
                end_ms,
                html,
                contact,
                group,
                share,
            } => {
                self.page_publish(label, title, name, end_ms, html, contact, group, share)
                    .await
            }
            Request::PageShare { label, on } => self.page_share(label, on).await,
            Request::PageShelf { contact } => self.page_shelf(contact).await,
            Request::PageVisit { contact, label } => self.page_visit(contact, label).await,
            Request::PageNetwork { unmetered } => Ok(self.page_network(unmetered)),
            Request::PageTakeDown { label } => self.page_take_down(label).await,
            Request::PageSend {
                page_key,
                label,
                contact,
                group,
            } => self.page_send(page_key, label, contact, group).await,
            Request::PageRead { page_key, label } => self.page_read(&page_key, &label).await,
            Request::PageList { start, limit } => self.page_list(start, limit).await,
            Request::PageDelete { page_key, label } => self.page_delete(&page_key, &label).await,
            Request::PageBlock { page_key } => self.page_block(&page_key).await,
            Request::PageUnblock { page_key } => self.page_unblock(&page_key).await,
            Request::PageBlocks {} => self.page_blocks(),
            Request::PageSpace {} => Ok(self.page_space()),
            Request::PageRevision {} => Ok(self.page_revision()),
            Request::PageReportText { page_key, label } => {
                self.page_report_text(&page_key, &label).await
            }
            Request::NearbyStatus => self.nearby_status(),
            Request::NearbyRead { after, limit } => self.nearby_read(after, limit),
            Request::NearbyMarkRead { seq } => self.nearby_mark_read(seq),
            Request::NearbySetName { name } => self.nearby_set_name(&name),
            Request::NearbySetUtcOffset { utc_offset_secs } => {
                self.nearby_set_utc_offset(utc_offset_secs)
            }
            Request::NearbySeenNewDay => self.nearby_seen_new_day(),
            Request::NearbySend { text } => self.nearby_send(&text),
            Request::NearbyBlock { author } => self.nearby_block_saved(&author, true).await,
            Request::NearbyUnblock { author } => self.nearby_block_saved(&author, false).await,
            Request::NearbyBlocked => self.nearby_blocked(),
            Request::NearbyReportText { id } => self.nearby_report_text(&id),
            Request::PairSetOwnName { name } => self.pair_set_own_name(&name),
            Request::PairQrCreate { internet_invite } => {
                self.pair_qr_create(internet_invite.as_deref()).await
            }
            Request::PairScan {
                text,
                source,
                also_internet,
            } => self.pair_scan(&text, source, also_internet).await,
            Request::PairStatus { qr_visible } => self.pair_status(qr_visible).await,
            Request::PairDecide {
                session_id,
                digits,
                also_internet,
                name,
            } => {
                self.pair_decide(&session_id, &digits, also_internet, name.as_deref())
                    .await
            }
            Request::PairCancel {
                session_id,
                invite_id,
                qr,
            } => self.pair_cancel(session_id.as_deref(), invite_id.as_deref(), qr),
            Request::PairSaved { public_key } => self.pair_saved(public_key),
            Request::PairShareLinkCreate { note } => {
                self.pair_share_link_create(note.as_deref()).await
            }
            Request::InternetPendingOutgoing => self.internet_pending_outgoing().await,
            Request::InternetPendingFinish { public_key } => {
                self.internet_pending_finish(public_key).await
            }
            Request::InternetPendingCancel { public_key } => {
                self.internet_pending_cancel(public_key).await
            }
            Request::NearbyAsk { author } => self.nearby_ask(&author).await,
            Request::NearbyAsks => self.nearby_asks(),
            Request::NearbyAskAnswer { id, answer } => self.nearby_ask_answer(&id, answer).await,
            Request::NearbyAskSaved { id } => self.nearby_ask_saved(&id).await,
            Request::NearbyAskDismiss { id } => self.nearby_ask_dismiss(&id).await,
            Request::NearbyAskReportText { id } => self.nearby_ask_report_text(&id),
            Request::NearbySetAsksAllowed { on } => self.nearby_set_asks_allowed(on).await,
            Request::Status => Ok(self.status()),
            Request::Network {
                after,
                contact,
                watching,
                start,
            } => Ok(self.network_view(contact, watching, start, after)),
            Request::GroupReach { group } => self.group_reach(group),
            Request::Relay { enabled } => {
                self.router.lock().unwrap().set_relay(enabled);
                if let Some(rt) = &self.discovery {
                    rt.engine.lock().unwrap().set_relay(enabled);
                }
                Ok(json!({"relay":enabled}))
            }
            Request::Send {
                to,
                message,
                timeout_ms,
                channel,
                reply,
            } => {
                async {
                    let payload = self.owner_text_payload(to, message, channel, reply)?;
                    self.send_text(to, payload, timeout_ms).await
                }
                .await
            }
            Request::Queue {
                to,
                message,
                ttl_ms,
                channel,
                reply,
            } => {
                async {
                    let payload = self.owner_text_payload(to, message, channel, reply)?;
                    self.queue_text(to, payload, ttl_ms, None).await
                }
                .await
            }
            Request::QueueMailbox {
                to,
                message,
                relay,
                label,
                ttl_ms,
                channel,
                reply,
            } => {
                async {
                    let payload = self.owner_text_payload(to, message, channel, reply)?;
                    self.queue_text(to, payload, ttl_ms, Some((relay, label)))
                        .await
                }
                .await
            }
            Request::RegisterMailbox { label, public_key } => (|| -> Result<Value> {
                self.mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?
                    .lock()
                    .unwrap()
                    .register(label, public_key)?;
                self.register_mailbox_route_contact(public_key);
                Ok(json!({"registered": true}))
            })(),
            Request::Outbox => Ok(self.outbox.lock().unwrap().list()),
            Request::Sessions => Ok(self.sessions_list().await),
            Request::SetStrictRestart { contact, strict } => {
                self.set_strict_restart(contact, strict).await
            }
            Request::ApproveRestart {
                contact,
                received_ms,
            } => self.approve_restart(contact, received_ms).await,
            Request::RejectRestart {
                contact,
                received_ms,
            } => self.reject_restart(contact, received_ms).await,
            Request::GroupRestartDecision {
                group,
                peer,
                received_ms,
                approve,
            } => {
                self.decide_group_restart(group, peer, received_ms, approve)
                    .await
            }
            Request::Inbox { channel } => Ok(self.inbox.lock().unwrap().list(channel.as_ref())),
            Request::InboxRead {
                message_id,
                source,
                channel,
            } => self.inbox.lock().unwrap().read(
                message_id,
                source,
                &self.identity,
                Scope::Owner(channel.as_ref()),
            ),
            Request::InboxForget {
                message_id,
                source,
                channel,
            } => {
                let result = self.inbox.lock().unwrap().forget(
                    message_id,
                    source,
                    Scope::Owner(channel.as_ref()),
                );
                self.share_full_reported.lock().unwrap().clear();
                result
            }
            Request::InboxForgetApp { channel } => {
                let result = self.inbox.lock().unwrap().delete_channel(&channel);
                self.share_full_reported.lock().unwrap().clear();
                result.map(|deleted| json!({"channel":channel,"deleted":deleted}))
            }
            Request::AppList { start, revision } => self.apps().and_then(|apps| {
                apps.lock()
                    .unwrap()
                    .list(start.unwrap_or_default(), revision)
            }),
            Request::AppApprove {
                request_id,
                contacts,
            } => (|| -> Result<Value> {
                self.ensure_not_personal("approve app access")?;
                let apps = self.apps()?;
                ensure!(
                    contacts.iter().all(|id| self.contact(id).is_some()),
                    "app grant requires pinned contacts"
                );
                apps.lock().unwrap().approve(request_id, contacts)
            })(),
            Request::AppGroups {
                request_id,
                enabled,
            } => self
                .apps()
                .and_then(|apps| apps.lock().unwrap().set_groups(request_id, enabled)),
            Request::AppRevoke { request_id } => {
                async {
                    let _ordering = self.app_queue_lock.lock().await;
                    // D-16: revoking an approved app cancels its waiting outbox entries. A pending
                    // request being denied has none. Decided under the registry lock, so another
                    // approved request is never mistaken for this one.
                    let (revoked, channel) = {
                        let mut apps = self.apps()?.lock().unwrap();
                        let channel = apps.approved_channel(request_id);
                        (apps.revoke(request_id)?, channel)
                    };
                    if let Some(channel) = channel {
                        self.cancel_app_outbox(&channel).map_err(|error| {
                        anyhow!(
                            "app access was revoked, but its waiting sends could not be cancelled \
                             now ({error:#}); they are cancelled when Pathweft starts again"
                        )
                    })?;
                    }
                    Ok(revoked)
                }
                .await
            }
            Request::OutboxCancelApp { channel } => self
                .cancel_app_outbox(&channel)
                .map(|cancelled| json!({"channel":channel,"cancelled":cancelled})),
            Request::Cancel { message_id } => self.outbox.lock().unwrap().cancel(message_id),
            Request::Forget { message_id } => {
                let result = self.outbox.lock().unwrap().forget(message_id);
                self.outbox_wake.notify_one();
                result
            }
            Request::AddContact { public_key } => self.add_contact(public_key),
            Request::ContactBlock { contact } => self.contact_block(contact).await,
            Request::ContactUnblock { contact } => self
                .internet_revoke(contact, None)
                .await
                .and_then(|()| self.contact_unblock(contact)),
            Request::ContactBlocks => Ok(self.contact_blocks()),
            Request::ContactForget { contact } => self.contact_forget(contact).await,
            Request::LinkUp {
                address,
                kind,
                expected_peer,
            } => self.link_up(address, kind, expected_peer).await,
            Request::LinkDown { address } => self.link_down(address).await,
            Request::Lan { interface, port } => self.lan_request(interface, port),
            Request::FeedNew { name } => self
                .feed_runtime()
                .and_then(|feeds| feeds.create_feed(name)),
            Request::FeedCard => self.feed_runtime().and_then(|feeds| feeds.card()),
            Request::FeedFollow { card } => {
                self.feed_runtime().and_then(|feeds| feeds.follow(&card))
            }
            Request::FeedUnfollow { key } => {
                self.feed_runtime().and_then(|feeds| feeds.unfollow(&key))
            }
            Request::FeedPublish {
                kind,
                target,
                text,
                hops,
                lifetime_ms,
            } => self
                .feed_runtime()
                .and_then(|feeds| feeds.publish(kind, target, &text, hops, lifetime_ms)),
            Request::FeedIngest { hex } => {
                self.feed_runtime().and_then(|feeds| feeds.ingest_hex(&hex))
            }
            Request::FeedList => self.feed_runtime().map(|feeds| feeds.list()),
            Request::FeedRead { key } => self.feed_runtime().and_then(|feeds| feeds.read(&key)),
            Request::MailboxInviteNew {
                max_labels,
                ttl_ms,
                no_expiry,
                max_wait_ms,
                address,
                note,
            } => (|| -> Result<Value> {
                ensure!(
                    !(no_expiry && ttl_ms.is_some()),
                    "cannot combine no_expiry with ttl_ms"
                );
                if let Some(addr) = address {
                    pathweft_core::validate_canonical_socket_addr(addr)?;
                }
                let (created, secret) = self
                    .mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?
                    .lock()
                    .unwrap()
                    .create_invite(max_labels, ttl_ms, no_expiry, max_wait_ms, note)?;
                let card =
                    pathweft_core::InviteCard::new(self.identity.public_key(), secret, address)?
                        .to_string();
                self.emit(
                    "mailbox_invite_created",
                    json!({
                        "id": created.id,
                        "max_labels": created.max_labels,
                        "no_expiry": created.no_expiry,
                    }),
                );
                Ok(json!({
                    "card": card,
                    "id": created.id,
                    "max_labels": created.max_labels,
                    "max_wait_ms": created.max_wait_ms,
                    "expires_at_ms": created.expires_at_ms,
                    "no_expiry": created.no_expiry,
                    "address": address,
                    "note": created.note,
                }))
            })(),
            Request::MailboxInviteList => (|| -> Result<Value> {
                let invites = self
                    .mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?
                    .lock()
                    .unwrap()
                    .list_invites()?;
                Ok(json!({"invites": invites}))
            })(),
            Request::MailboxInviteRevoke { id, all } => (|| -> Result<Value> {
                ensure!(id.is_some() != all, "specify either id or all");
                let store = self
                    .mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?;
                let mut guard = store.lock().unwrap();
                if all {
                    let revoked = guard.revoke_all_invites()?;
                    Ok(json!({"revoked": revoked}))
                } else {
                    let id = id.unwrap();
                    let revoked = guard.revoke_invite(&id)?;
                    Ok(json!({"id": id, "revoked": revoked}))
                }
            })(),
            Request::MailboxAccountsList => (|| -> Result<Value> {
                let accounts = self
                    .mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?
                    .lock()
                    .unwrap()
                    .list_accounts()?;
                Ok(json!({"accounts": accounts}))
            })(),
            Request::MailboxAccountsRevoke {
                public_key,
                invite_id,
            } => (|| -> Result<Value> {
                ensure!(
                    public_key.is_some() != invite_id.is_some(),
                    "specify either public_key or invite_id"
                );
                let selector = match (public_key, invite_id) {
                    (Some(key), None) => mailbox::store::AccountSelector::PublicKey(key),
                    (None, Some(id)) => mailbox::store::AccountSelector::InviteId(id),
                    _ => unreachable!(),
                };
                let revoked = self
                    .mailbox
                    .as_ref()
                    .context("mailbox storage is disabled")?
                    .lock()
                    .unwrap()
                    .revoke_account(selector)?;
                self.unregister_mailbox_route_contact(revoked.public_key);
                self.emit(
                    "mailbox_account_revoked",
                    json!({
                        "node_id": revoked.node_id,
                        "labels_removed": revoked.labels_removed,
                        "records_removed": revoked.records_removed,
                    }),
                );
                serde_json::to_value(revoked).map_err(Into::into)
            })(),
            Request::MailboxRedeem {
                card,
                labels,
                contact_labels,
                identity,
            } => {
                self.mailbox_redeem(card, labels, contact_labels, identity)
                    .await
            }
            Request::MailboxAddLabel { label, contact } => {
                self.mailbox_add_label(label, contact).await
            }
            Request::MailboxContactLabels => Ok(self.mailbox_contact_labels()),
            Request::MailboxDropSet {
                contact,
                relay,
                label,
            } => self.mailbox_drop_set(contact, relay, label),
            Request::MailboxDropClear { contact } => self.mailbox_drop_clear(contact),
            Request::MailboxDropAutomatic { contact } => (|| {
                ensure!(
                    self.contact(&contact).is_some(),
                    "that contact is not pinned"
                );
                {
                    let mut drops = self.drops.lock().unwrap();
                    ensure!(
                        !drops.ordering_lost()
                            && !self
                                .advertisements
                                .lock()
                                .unwrap()
                                .contact_manual_only(contact),
                        "this identity pin is manual-only after ordering-state loss"
                    );
                    drops.automatic(contact)?;
                }
                self.outbox_wake.notify_one();
                Ok(self.mailbox_drop_status(contact))
            })(),
            Request::MailboxDropManualOnly { contact } => (|| {
                ensure!(
                    self.contact(&contact).is_some(),
                    "that contact is not pinned"
                );
                self.advertisements
                    .lock()
                    .unwrap()
                    .require_manual(contact)?;
                self.outbox_wake.notify_one();
                Ok(self.mailbox_drop_status(contact))
            })(),
            Request::MailboxDropStatus { contact } => Ok(self.mailbox_drop_status(contact)),
            Request::MailboxDropRetry { contact } => (|| {
                self.refuse_blocked(&contact)?;
                ensure!(
                    self.contact(&contact).is_some(),
                    "that contact is not pinned"
                );
                {
                    let mut advertisements = self.advertisements.lock().unwrap();
                    let record = advertisements
                        .get(contact)
                        .filter(|record| matches!(record.status, AdvertisementStatus::Unconfirmed))
                        .context("no unconfirmed contact mailbox update to retry")?;
                    advertisements.status(contact, record.id, AdvertisementStatus::Waiting)?;
                }
                self.outbox_wake.notify_one();
                Ok(self.mailbox_drop_status(contact))
            })(),
            Request::MailboxDrops { start } => Ok(self.mailbox_drops(start)),
            Request::MailboxImportContactLabels { labels } => {
                self.mailbox_import_contact_labels(labels)
            }
            Request::MailboxRemoveLabel { label } => self.mailbox_remove_label(label).await,
            Request::MailboxListLabels => self.mailbox_list_labels().await,
            Request::MailboxLeave => self.mailbox_leave().await,
            Request::Route {
                to,
                via,
                expected_peer,
            } => {
                if via.port() == 0 {
                    return Response::failure("next-hop port must not be zero");
                }
                if expected_peer.is_some() && expected_peer == Some(self.identity.public_key()) {
                    return Response::failure(
                        "expected_peer must not match this node's own identity",
                    );
                }
                let next = RouteHop {
                    via,
                    expected_peer,
                    adapter_id: None,
                };
                let (before, result) = {
                    let mut router = self.router.lock().unwrap();
                    let before = router.next_hop(&to);
                    (before, router.set_route(to, next))
                };
                if result.is_ok() && before != Some(next) && self.contact(&to).is_some() {
                    if next.expected_peer.is_none_or(|key| key.node_id() == to) {
                        self.contact_reconnected(to, None, true);
                    }
                    // Switching to a relay also matters: release any outstanding
                    // direct request, then wake recovery when a direct route returns.
                    self.catchup_link_changed(to);
                    // E-115: waiting messages leave on the new route now instead of
                    // waiting out their pause (or receipt wait) on the old one.
                    self.route_changed(to);
                    if self.sessions.is_some() {
                        self.hello_wake.notify_one();
                    }
                }
                result
                    .map(|_| json!({"destination":to,"via":via,"expected_peer":expected_peer}))
                    .map_err(Into::into)
            }
        };
        match result {
            Ok(value) => Response::success(value),
            Err(error) => Response::failure(error),
        }
    }

    /// Per-contact hello state for the `Sessions` request. Empty with the switch off. No secrets.
    async fn sessions_list(&self) -> Value {
        let contacts: Vec<PublicKey> = self.contacts.read().unwrap().values().copied().collect();
        let sessions = match &self.sessions {
            Some(sessions) => sessions.sessions(&contacts).await,
            None => json!([]),
        };
        json!({"forward_secrecy":self.sessions.is_some(),"sessions":sessions})
    }

    async fn set_strict_restart(&self, contact: NodeId, strict: bool) -> Result<Value> {
        let sessions = self
            .sessions
            .as_ref()
            .context("forward secrecy is not enabled")?;
        if strict {
            ensure!(
                self.contact(&contact).is_some(),
                "strict restart requires a pinned contact"
            );
        }
        let guard = sessions.lock(contact).await?;
        sessions.set_strict_restart_locked(&guard, strict)?;
        Ok(json!({"contact":contact,"strict":strict}))
    }

    async fn approve_restart(&self, contact: NodeId, received_ms: u64) -> Result<Value> {
        let sessions = self
            .sessions
            .as_ref()
            .context("forward secrecy is not enabled")?;
        ensure!(
            self.contact(&contact).is_some(),
            "approve restart requires a pinned contact"
        );
        let guard = sessions.lock(contact).await?;
        let first_flight = sessions.approve_restart_locked(&guard, received_ms)?;
        drop(guard);
        self.emit(
            "restart_approved",
            json!({"contact":contact,"first_flight":first_flight}),
        );
        Ok(json!({"contact":contact,"approved":true}))
    }

    async fn reject_restart(&self, contact: NodeId, received_ms: u64) -> Result<Value> {
        let sessions = self
            .sessions
            .as_ref()
            .context("forward secrecy is not enabled")?;
        ensure!(
            self.contact(&contact).is_some(),
            "reject restart requires a pinned contact"
        );
        let guard = sessions.lock(contact).await?;
        sessions.reject_restart_locked(&guard, received_ms)?;
        drop(guard);
        self.emit("restart_rejected", json!({"contact":contact}));
        Ok(json!({"contact":contact,"rejected":true}))
    }

    fn contact_ids(&self) -> Vec<NodeId> {
        self.contacts.read().unwrap().keys().copied().collect()
    }

    fn session_peer_ids(&self, store: &SessionStore) -> Vec<NodeId> {
        let mut peers = self.contact_ids();
        peers.extend(store.scoped_peers());
        peers.sort_unstable();
        peers.dedup();
        peers
    }

    /// A one-way route can leave a Hello unconfirmed even after the peer used it.
    /// Check the actual queued offer, including after a restart between the two saves.
    /// A missing receipt or missing envelope note alone never retires a live offer.
    async fn retire_stale_hello(
        &self,
        sessions: &SessionStore,
        packet: &Envelope,
        now_ms: u64,
    ) -> Result<bool> {
        let peer = packet.destination;
        let Some(key) = self.contact(&peer) else {
            return Ok(false);
        };
        let Payload::Hello { id, hk_public } = self.identity.open_sent(key, packet)? else {
            bail!("expected a queued Hello");
        };
        let guard = sessions.lock(peer).await?;
        if sessions.list_locked(&guard)?.is_some_and(|snapshot| {
            snapshot
                .keys
                .iter()
                .any(|offer| offer.id == id && offer.hk_public == hk_public)
        }) {
            return Ok(false);
        }
        self.outbox
            .lock()
            .unwrap()
            .preempt_hello(packet.id, now_ms)?;
        Ok(true)
    }

    /// One pass of the hello driver (only runs when the switch is on): clear finished Hello
    /// entries, then queue at most a few Hellos, oldest-queued contact first. `now_ms` is the
    /// wall clock and `now` the monotonic clock; both are parameters so tests can move time.
    /// Never holds a std lock across an await.
    async fn hello_pass(&self, now_ms: u64, now: std::time::Instant) -> Result<()> {
        let Some(sessions) = &self.sessions else {
            return Ok(());
        };
        let mut first_error = None;
        let mut freed = false;
        let entries = self.outbox.lock().unwrap().hello_entries(now_ms);
        for entry in entries {
            // Acknowledge before forgetting, so a failure leaves the entry for the next pass.
            if entry.delivered {
                if let Err(error) = sessions.mark_hello_acked(entry.recipient, entry.id).await {
                    first_error.get_or_insert(error);
                    continue;
                }
                self.hello_preempted
                    .lock()
                    .unwrap()
                    .remove(&entry.recipient);
                self.hello_reached_bypass
                    .lock()
                    .unwrap()
                    .remove(&entry.recipient);
            } else if entry.live {
                let packet = self.outbox.lock().unwrap().hello_packet(entry.id).cloned();
                if let Some(packet) = packet {
                    match self.retire_stale_hello(sessions, &packet, now_ms).await {
                        Ok(retired) => {
                            if retired {
                                self.hello_preempted
                                    .lock()
                                    .unwrap()
                                    .remove(&entry.recipient);
                                self.hello_reached_bypass
                                    .lock()
                                    .unwrap()
                                    .remove(&entry.recipient);
                            }
                            freed |= retired;
                        }
                        Err(error) => {
                            first_error.get_or_insert(error);
                        }
                    }
                }
                continue;
            }
            if self.outbox.lock().unwrap().forget(entry.id).is_ok() {
                freed = true;
            }
        }
        // Finished reset entries are cleared exactly as finished hellos are.
        let finished: Vec<Uuid> = self
            .outbox
            .lock()
            .unwrap()
            .reset_entries(now_ms)
            .iter()
            .filter(|entry| !entry.live)
            .map(|entry| entry.id)
            .collect();
        for id in finished {
            if self.outbox.lock().unwrap().forget(id).is_ok() {
                freed = true;
            }
        }
        if freed {
            self.outbox_wake.notify_one();
        }
        // Expire old hello keys, retired records, 7-day unconfirmed pending restart records and
        // 7-day strict restart requests. Writes nothing when nothing changed.
        for contact in self.session_peer_ids(sessions) {
            let expired = async {
                let guard = sessions.lock(contact).await?;
                sessions.expire_locked(&guard, now_ms)
            }
            .await;
            match expired {
                Ok(outcome) => {
                    if outcome.pending_expired {
                        self.counters
                            .restarts_expired
                            .fetch_add(1, Ordering::Relaxed);
                        self.emit("session_restart_expired", json!({"contact":contact}));
                    }
                    if outcome.request_expired {
                        self.emit("restart_request_expired", json!({"contact":contact}));
                    }
                    if outcome.skipped_expired > 0 {
                        self.note_skipped_expired(contact, outcome.skipped_expired);
                    }
                    for group in outcome.scoped_pending_expired {
                        self.counters
                            .restarts_expired
                            .fetch_add(1, Ordering::Relaxed);
                        self.emit(
                            "session_restart_expired",
                            json!({"contact":contact,"group":group}),
                        );
                    }
                    for group in outcome.scoped_request_expired {
                        self.emit(
                            "restart_request_expired",
                            json!({"contact":contact,"group":group}),
                        );
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        // Heal any initiator record whose `SessionAck` was owed across a crash before minting.
        for contact in self.contact_ids() {
            let Some(key) = self.receive_contact(&contact) else {
                continue;
            };
            let due = async {
                let guard = sessions.lock(contact).await?;
                sessions.ack_due_record_locked(&guard)
            }
            .await;
            match due {
                Ok(Some(record_id)) => {
                    if let Err(error) = self.send_session_ack(key, contact, record_id).await {
                        first_error.get_or_insert(error);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        // Heal orphaned outbox entries (sealed under a session that is gone or retired): at
        // startup and on every pass, so an entry sealed just before a reset or promotion still
        // heals. Writes nothing when there is none.
        for contact in self.contact_ids() {
            let (Some(key), true) = (
                self.receive_contact(&contact),
                !self
                    .outbox
                    .lock()
                    .unwrap()
                    .secure_entries(contact, outbox::now_ms().unwrap_or(now_ms))
                    .is_empty(),
            ) else {
                continue;
            };
            let healed = async {
                let guard = sessions.lock(contact).await?;
                self.reencrypt_locked(sessions, &guard, contact, key)
            }
            .await;
            if let Err(error) = healed {
                first_error.get_or_insert(error);
            }
        }
        let (mut live, mut free) = {
            let outbox = self.outbox.lock().unwrap();
            let live = outbox
                .hello_entries(now_ms)
                .iter()
                .filter(|entry| entry.live)
                .count();
            (live, outbox.free_slots())
        };
        // Contacts queued during this pass are never preempted by a later contact of the same pass.
        let mut queued_now = HashSet::new();
        for contact in sessions.driver_order(&self.contact_ids()) {
            // The next Hello must leave at least HELLO_RESERVE_SLOTS slots free and keep at most
            // HELLO_MAX_LIVE live.
            let blocked = live >= HELLO_MAX_LIVE || free <= HELLO_RESERVE_SLOTS;
            if blocked && !self.hello_can_preempt(sessions, contact) {
                continue;
            }
            match self
                .drive_hello(sessions, contact, now_ms, now, &queued_now)
                .await
            {
                Ok(Some(preempted)) => {
                    queued_now.insert(contact);
                    if !preempted {
                        live += 1;
                        free -= 1;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        self.drive_scoped_hellos(now_ms).await;
        first_error.map_or(Ok(()), Err)
    }

    /// Live nearby evidence that `contact` is actually reachable right now: an active discovered
    /// path or an open direct authenticated link. Offline internet bindings and hand-set static
    /// routes do not qualify on their own, so dead or offline entries never pin offer slots (E-123).
    fn hello_live_nearby_reach(&self, contact: NodeId) -> bool {
        self.discovery
            .as_ref()
            .is_some_and(|rt| rt.engine.lock().unwrap().has_route(contact))
            || self.links.has_direct_contact(contact)
    }

    /// True when an existing live Hello slot is still protected from preemption by another contact:
    /// the contact has live nearby reach AND the Hello has not sat unconfirmed past `hello_stale_ms`.
    fn hello_slot_protected(&self, entry: &outbox::HelloEntry, now_ms: u64) -> bool {
        now_ms.saturating_sub(entry.created_at_ms) < self.hello_stale_ms.load(Ordering::Relaxed)
            && self.hello_live_nearby_reach(entry.recipient)
    }

    /// True when `contact` may preempt a non-protected Hello slot when offer slots are full:
    /// never-offered contacts, contacts with a nearby route or live nearby link, or contacts who
    /// just sent us their first hello (`reoffer_hello`). Offline internet bindings alone never
    /// preempt (E-123).
    fn hello_can_preempt(&self, sessions: &SessionStore, contact: NodeId) -> bool {
        let view = sessions.view(contact);
        view.never_offered()
            || view.reoffer_hello
            || self.nearby_route(&contact)
            || self.hello_live_nearby_reach(contact)
    }

    /// Decide for one contact: issue its first key, or queue its newest unacknowledged key again.
    /// A contact who never answered with the protocol is offered the newest key once per start,
    /// also if they confirmed it, and once more when their first hello arrives (E-123).
    /// Returns `Some(preempted)` when a Hello was queued. When the caps block it (`blocked`), an
    /// eligible contact (`hello_can_preempt`) may preempt the oldest live Hello that is not
    /// protected (never one queued earlier in this pass, never one to a never-offered contact,
    /// never one younger than `hello_preempt_min_age_ms`, never one protected by live nearby reach
    /// within `hello_stale_ms` unless the requester itself was never offered, never a message): a
    /// reachable contact must not wait a day behind absent, offline, or stale ones (E-123).
    async fn drive_hello(
        &self,
        sessions: &SessionStore,
        contact: NodeId,
        now_ms: u64,
        now: std::time::Instant,
        queued_now: &HashSet<NodeId>,
    ) -> Result<Option<bool>> {
        let Some(key) = self.receive_contact(&contact) else {
            return Ok(None);
        };
        let view = sessions.view(contact);
        let never_offered = view.never_offered();
        let can_preempt = self.hello_can_preempt(sessions, contact);
        // Caps: at most HELLO_MAX_LIVE live Hellos and HELLO_RESERVE_SLOTS slots left free.
        // Decided before any key is issued, so a blocked contact costs nothing.
        let entries = self.outbox.lock().unwrap().hello_entries(now_ms);
        let free = self.outbox.lock().unwrap().free_slots();
        let live_count = entries.iter().filter(|entry| entry.live).count();
        let mut victim = None;
        if live_count >= HELLO_MAX_LIVE || free <= HELLO_RESERVE_SLOTS {
            // Removing one entry must make room (a full outbox of messages cannot be fixed).
            if !can_preempt
                || live_count.saturating_sub(1) >= HELLO_MAX_LIVE
                || free < HELLO_RESERVE_SLOTS
            {
                return Ok(None);
            }
            victim = entries
                .iter()
                .filter(|entry| {
                    entry.live
                        && entry.recipient != contact
                        && !queued_now.contains(&entry.recipient)
                        && now_ms.saturating_sub(entry.created_at_ms)
                            >= self.hello_preempt_min_age_ms.load(Ordering::Relaxed)
                        && !sessions.view(entry.recipient).never_offered()
                        && (never_offered || !self.hello_slot_protected(entry, now_ms))
                })
                .min_by_key(|entry| {
                    (
                        self.hello_slot_protected(entry, now_ms),
                        entry.created_at_ms,
                        entry.id,
                    )
                })
                .map(|entry| (entry.id, entry.recipient, entry.created_at_ms));
            if victim.is_none() {
                return Ok(None);
            }
        }
        let snapshot = sessions.list(contact).await?;
        let reoffer = snapshot.as_ref().is_some_and(|s| s.reoffer_hello);
        let newest = snapshot.and_then(|s| s.keys.last().cloned());
        let newest = match newest {
            Some(newest) => newest,
            None => {
                if !sessions.replacement_allowed(contact, now) {
                    return Ok(None);
                }
                let Some(issue) = sessions.issue_hello(contact, now_ms).await? else {
                    if sessions.report_cap_once(contact) {
                        self.emit("hello_cap_reached", json!({"contact":contact}));
                    }
                    return Ok(None);
                };
                crate::sessions::KeyInfo::new_unqueued(issue, now_ms)
            }
        };
        // A contact with the switch off confirms an offer and throws it away, and this node drops
        // its own waiting offers when it starts with the switch off. So a contact who has never
        // shown that they know the protocol gets the newest key once more after each start: the
        // same key, which changes nothing for a contact who has it (E-119). And if their first
        // hello arrives after we already got a receipt for our newest key, offer that same key
        // once more so their texts can start changing keys immediately (E-123).
        let again = newest.last_queued_ms.is_some()
            && ((!sessions.view(contact).peer_speaks_protocol
                && !self.hello_offered.lock().unwrap().contains(&contact))
                || reoffer);
        if newest.acked && !again {
            return Ok(None);
        }
        let live_to_contact = entries
            .iter()
            .any(|entry| entry.live && entry.recipient == contact);
        let live: HashSet<Uuid> = entries
            .iter()
            .filter(|entry| entry.live)
            .map(|entry| entry.id)
            .collect();
        // Any live Hello to this contact counts, even one whose envelope id was not recorded
        // (a crash between queueing and noting it): never two at once.
        if live_to_contact || newest.envelopes.iter().any(|id| live.contains(id)) {
            // The one that waits is the offer of this start.
            self.hello_offered.lock().unwrap().insert(contact);
            self.hello_preempted.lock().unwrap().remove(&contact);
            self.hello_reached_bypass.lock().unwrap().remove(&contact);
            if reoffer {
                sessions.clear_reoffer_hello(contact).await?;
            }
            return Ok(None);
        }
        let preempted_return = self.hello_reached_bypass.lock().unwrap().contains(&contact);
        if !again
            && !preempted_return
            && newest
                .last_queued_ms
                .is_some_and(|last| now_ms.saturating_sub(last) < HELLO_REQUEUE_MS)
        {
            return Ok(None);
        }
        let packet = self.identity.seal(
            key,
            Payload::Hello {
                id: newest.id,
                hk_public: newest.hk_public,
            },
        )?;
        let envelope_id = packet.id;
        let summary = {
            let mut outbox = self.outbox.lock().unwrap();
            let mut preempted = false;
            if let Some((id, _, _)) = victim {
                preempted = outbox.preempt_hello(id, now_ms)?;
            }
            let queued =
                outbox.enqueue_hello(packet, HELLO_TTL_MS, outbox::now_ms()?, HELLO_RESERVE_SLOTS);
            if preempted {
                drop(outbox);
                if let Some((_, victim_contact, victim_created_ms)) = victim
                    && now_ms.saturating_sub(victim_created_ms)
                        < self.hello_stale_ms.load(Ordering::Relaxed)
                {
                    self.hello_preempted.lock().unwrap().insert(victim_contact);
                }
                self.emit(
                    "hello_preempted",
                    json!({"contact":victim.map(|(_, contact, _)| contact),"message_id":victim.map(|(id, _, _)| id),
                        "for":contact}),
                );
            }
            queued?
        };
        // Enqueue first, note second: a crash between them can only cause one more Hello for the
        // same key (harmless), never a key that was never offered.
        sessions
            .note_hello_queued(contact, newest.id, envelope_id, now_ms)
            .await?;
        self.hello_offered.lock().unwrap().insert(contact);
        self.hello_preempted.lock().unwrap().remove(&contact);
        self.hello_reached_bypass.lock().unwrap().remove(&contact);
        self.emit("queued", summary);
        self.outbox_wake.notify_one();
        Ok(Some(victim.is_some()))
    }

    async fn queue_text(
        &self,
        to: NodeId,
        payload: Payload,
        ttl_ms: u64,
        target: Option<(MailboxRelay, Uuid)>,
    ) -> Result<Value> {
        let (owner_summary, _) = self
            .queue_text_inner(
                to,
                payload,
                ttl_ms,
                pathweft_core::DEFAULT_HOPS,
                target,
                None,
            )
            .await?;
        Ok(owner_summary)
    }

    async fn queue_app_text(
        &self,
        channel: AppChannel,
        to: NodeId,
        message: String,
        lifetime_ms: Option<u64>,
        hops: Option<u8>,
    ) -> Result<Value> {
        let ttl_ms = lifetime_ms.unwrap_or(mailbox::DEFAULT_WAIT_MS);
        let hops = hops.unwrap_or(pathweft_core::DEFAULT_HOPS);
        ensure!(
            (outbox::MIN_TTL_MS..=mailbox::MAX_WAIT_MS).contains(&ttl_ms),
            "lifetime_ms must be {}..{}",
            outbox::MIN_TTL_MS,
            mailbox::MAX_WAIT_MS
        );
        ensure!(
            (1..=pathweft_core::DEFAULT_HOPS).contains(&hops),
            "hops must be 1..{}",
            pathweft_core::DEFAULT_HOPS
        );
        let payload = Payload::AppText {
            channel: channel.clone(),
            text: message,
            sent_at_ms: outbox::now_ms()?,
        };
        payload.validate()?;
        let (_, app_summary) = self
            .queue_text_inner(to, payload, ttl_ms, hops, None, Some(channel))
            .await
            .map_err(|error| {
                if error.chain().any(|e| e.is::<outbox::AppsFull>()) {
                    anyhow::anyhow!("outbox full; forget terminal entries first")
                } else {
                    error
                }
            })?;
        Ok(app_summary.expect("app queue produces an app summary"))
    }

    async fn queue_text_inner(
        &self,
        to: NodeId,
        payload: Payload,
        ttl_ms: u64,
        hops: u8,
        target: Option<(MailboxRelay, Uuid)>,
        app_channel: Option<AppChannel>,
    ) -> Result<(Value, Option<Value>)> {
        // The owner's own text over one ordinary message goes as several ordinary messages
        // (0.3.23); an app's text never splits and keeps the 512-byte limit.
        if app_channel.is_none()
            && let Payload::Text {
                text,
                reply,
                sent_at_ms,
            } = &payload
            && text.len() > pathweft_core::MAX_TEXT_BYTES
        {
            let text = text.clone();
            let reply = *reply;
            let sent_at_ms = *sent_at_ms;
            let (summary, _) = self
                .queue_long_text(to, text, ttl_ms, hops, target, reply, sent_at_ms)
                .await?;
            return Ok((summary, None));
        }
        self.refuse_blocked(&to)?;
        let key = self
            .contact(&to)
            .context("recipient has no pinned contact key")?;
        if let Some((relay, _)) = &target {
            ensure!(
                relay.address.is_some() || self.mailbox_route_key == Some(relay.public_key),
                "pin a mailbox discovery route and its separate identity first"
            );
        }
        // Includes the D-16 per-app and all-apps caps for an app's send: a refusal here (and in
        // `precheck_secure`) comes before any encryption, so a forward-secrecy ratchet is not advanced.
        // When the history cannot be saved, the message still gets any place that is left.
        let moved = self.move_finished_texts();
        {
            let outbox = self.outbox.lock().unwrap();
            if app_channel.is_none() {
                outbox.check_waiting(to, outbox::now_ms()?)?;
            }
            outbox
                .check_room(ttl_ms, None, app_channel.as_ref())
                .or_else(|full| moved.and(Err(full)))?;
        }
        let destination = match &app_channel {
            Some(channel) => Destination::AppOutbox {
                ttl_ms,
                channel: channel.clone(),
            },
            None => Destination::Outbox { ttl_ms, target },
        };
        // `guard` (the contact's lock, for a `Secure` envelope) is held until the entry is saved:
        // a reset or promotion for this contact re-encrypts only entries already in the outbox, so
        // it must not run between the encryption and the save (E-26). Nothing below awaits (but the
        // test-only pause).
        let candidate = reply_candidate_of(&payload);
        let PreparedText {
            mut packet,
            inner,
            linked,
            started,
            guard,
            ..
        } = self.prepare_text(to, key, payload, &destination).await?;
        let message_id = packet.id;
        packet.remaining_hops = hops;
        let now = outbox::now_ms()?;
        // The pre-check made a refusal here unlikely, and one is a clean error plus a harmless gap
        // (nothing half-written).
        let deposit = match destination {
            Destination::Outbox { target, .. } => target
                .map(|(relay, label)| Deposit::new(relay, label, key, &packet))
                .transpose()?,
            Destination::AppOutbox { .. } => None,
            Destination::Direct => unreachable!("built as an outbox destination"),
        };
        #[cfg(test)]
        self.pause_before_outbox_save().await;
        let (mut owner_summary, app_summary) = {
            // Blocks before outbox, as in contact_block: either the save sees the block
            // and refuses, or the block sees this entry and cancels it (D-18).
            let blocks = self.blocks.lock().unwrap();
            if blocks.contains(&to) {
                return Err(anyhow::Error::new(ContactBlocked));
            }
            let mut outbox = self.outbox.lock().unwrap();
            if app_channel.is_none() {
                // Others may have been saved since the first check.
                outbox.check_waiting(to, now)?;
            }
            match (app_channel, &inner, deposit) {
                (Some(channel), Some(inner), None) => {
                    let (owner, app) = outbox.enqueue_app_inner(
                        &self.identity,
                        packet,
                        inner,
                        channel,
                        ttl_ms,
                        now,
                    )?;
                    (owner, Some(app))
                }
                (Some(channel), None, None) => {
                    let (owner, app) = outbox.enqueue_app(packet, channel, ttl_ms, now)?;
                    (owner, Some(app))
                }
                (Some(_), _, Some(_)) => unreachable!("app queues never take a mailbox target"),
                (None, Some(inner), deposit) => (
                    outbox.enqueue_inner(&self.identity, packet, inner, ttl_ms, now, deposit)?,
                    None,
                ),
                (None, None, Some(deposit)) => {
                    (outbox.enqueue_mailbox(packet, ttl_ms, now, deposit)?, None)
                }
                (None, None, None) => (outbox.enqueue(packet, ttl_ms, now)?, None),
            }
        };
        drop(guard);
        // Step R4: this phone always keeps its own reply link, whatever the gate sealed.
        if let Some(reply) = candidate {
            self.save_own_reply_link(to, message_id, reply, linked)
                .await;
        }
        if let Some(first_flight) = started {
            owner_summary["first_flight"] = json!(first_flight);
        }
        self.emit("queued", owner_summary.clone());
        // testing telemetry (D-118): count DM sends (excludes CHECK_CHANNEL).
        if owner_summary
            .get("channel")
            .and_then(Value::as_str)
            .is_none_or(|c| c != check::CHECK_CHANNEL)
        {
            self.check.telemetry.record_dm_sent();
        }
        self.outbox_wake.notify_one();
        Ok((owner_summary, app_summary))
    }

    fn register_mailbox_route_contact(&self, key: PublicKey) {
        self.mailbox_route_contacts
            .write()
            .unwrap()
            .insert(key.node_id());
        if let Some(rt) = &self.discovery {
            rt.engine.lock().unwrap().add_contact(key);
        }
    }

    fn unregister_mailbox_route_contact(&self, key: PublicKey) {
        self.mailbox_route_contacts
            .write()
            .unwrap()
            .remove(&key.node_id());
        let is_pinned = self.receive_contact(&key.node_id()).is_some();
        if !is_pinned && let Some(rt) = &self.discovery {
            rt.engine.lock().unwrap().remove_contact(key);
        }
    }

    fn pickup_target(&self) -> Result<(MailboxRelay, Arc<Identity>)> {
        let guard = self.pickup.lock().unwrap();
        let rt = guard.as_ref().context("no mailbox account configured")?;
        Ok((rt.relay, rt.identity.clone()))
    }

    fn update_pickup_labels<F>(&self, update: F) -> Result<Vec<Uuid>>
    where
        F: FnOnce(&mut Vec<Uuid>),
    {
        let labels = {
            let mut guard = self.pickup.lock().unwrap();
            let rt = guard.as_mut().context("no mailbox account configured")?;
            update(&mut rt.labels);
            rt.labels.clone()
        };
        let mut client = self.mailbox_client.lock().unwrap();
        if client.get().is_some_and(|doc| doc.redeemed) {
            client.update_labels(labels.clone())?;
        }
        self.pickup_wake.notify_one();
        Ok(labels)
    }

    async fn mailbox_redeem(
        &self,
        card: String,
        labels: Vec<Uuid>,
        contact_labels: Vec<mailbox::ContactLabel>,
        identity: Option<PathBuf>,
    ) -> Result<Value> {
        let _one_at_a_time = self.mailbox_ops.lock().await;
        let parsed = pathweft_core::InviteCard::parse(&card)?;
        let relay = MailboxRelay {
            address: parsed.address,
            public_key: parsed.relay_key,
        };
        relay.validate(self.identity.id())?;
        ensure!(labels.len() <= 16, "at most 16 initial labels are allowed");
        let mut seen_labels = HashSet::new();
        ensure!(
            labels
                .iter()
                .all(|label| !label.is_nil() && seen_labels.insert(*label)),
            "initial mailbox labels must be distinct and non-nil"
        );
        ensure!(
            contact_labels
                .iter()
                .all(|entry| labels.contains(&entry.label) && entry.contact != self.identity.id()),
            "every contact label must be one of the initial labels"
        );
        if self.pickup.lock().unwrap().is_some() {
            bail!("mailbox pickup is already configured");
        }
        let identity_path = {
            let guard = self.mailbox_client.lock().unwrap();
            if guard.get().is_some_and(|doc| doc.redeemed) {
                bail!("mailbox account is already redeemed on this node");
            }
            let pending = guard
                .get()
                .filter(|doc| !doc.redeemed && doc.relay.public_key == relay.public_key)
                .map(|doc| doc.identity.clone());
            match (identity, pending) {
                (Some(path), _) => path,
                (None, Some(path)) => path,
                (None, None) => {
                    storage::state_path(&self.control_socket, ".mailbox-identity.json")?
                }
            }
        };
        let pickup_identity = if identity_path.try_exists()? {
            storage::load_identity(&identity_path)?
        } else {
            let generated = Identity::generate()?;
            storage::save_identity(&identity_path, &generated)?;
            generated
        };
        ensure!(
            pickup_identity.id() != self.identity.id()
                && pickup_identity.public_key() != relay.public_key,
            "pickup requires a separate mailbox identity"
        );
        self.mailbox_client
            .lock()
            .unwrap()
            .save_pending_redemption(
                self.identity.id(),
                relay,
                identity_path.clone(),
                labels.clone(),
            )?;

        {
            let mut advertisements = self.advertisements.lock().unwrap();
            for entry in &contact_labels {
                if self.contact(&entry.contact).is_some()
                    && entry.contact != relay.public_key.node_id()
                {
                    advertisements.begin_issue(entry.contact, relay, entry.label)?;
                }
            }
        }
        let outcome = mailbox::account::redeem_with_recovery(
            || self.mailbox_transport(relay),
            relay,
            &pickup_identity,
            &parsed.secret,
            &labels,
        )
        .await?;

        self.mailbox_client.lock().unwrap().save_active(
            self.identity.id(),
            relay,
            identity_path.clone(),
            &outcome.info,
        )?;
        {
            // Remember who got which label (mapping M1). A blocked contact gets none.
            let mut client = self.mailbox_client.lock().unwrap();
            self.confirm_pending_mailbox_labels(&mut client, relay, &outcome.info.labels)?;
            for entry in &contact_labels {
                if !self.is_blocked(&entry.contact) && outcome.info.labels.contains(&entry.label) {
                    let _ = client.set_contact_label(entry.contact, entry.label);
                }
            }
        }
        self.record_confirmed_mailbox_labels(&outcome.info.labels)?;
        let pickup_key = pickup_identity.public_key();
        *self.pickup.lock().unwrap() = Some(PickupRuntime {
            relay,
            identity: Arc::new(pickup_identity),
            labels: outcome.info.labels.clone(),
        });
        self.pickup_wake.notify_one();
        self.emit(
            "mailbox_redeemed",
            json!({
                "relay_id": relay.public_key.node_id(),
                "mailbox_key": pickup_key,
                "labels": outcome.info.labels.len(),
                "recovered": outcome.recovered,
            }),
        );
        Ok(json!({
            "relay_key": relay.public_key,
            "relay_address": relay.address,
            "mailbox_key": pickup_key,
            "identity_path": identity_path,
            "max_labels": outcome.info.max_labels,
            "max_wait_ms": outcome.info.max_wait_ms,
            "labels": outcome.info.labels,
            "recovered": outcome.recovered,
        }))
    }

    async fn mailbox_add_label(
        &self,
        label: Option<Uuid>,
        contact: Option<NodeId>,
    ) -> Result<Value> {
        let _one_at_a_time = self.mailbox_ops.lock().await;
        let (relay, identity_arc) = self.pickup_target()?;
        let pending = contact.and_then(|contact| {
            self.advertisements
                .lock()
                .unwrap()
                .pending()
                .get(&contact)
                .copied()
                .filter(|pending| pending.0 == relay)
        });
        let label = label
            .or_else(|| pending.map(|(_, label)| label))
            .unwrap_or_else(Uuid::new_v4);
        ensure!(!label.is_nil(), "mailbox label must be non-nil");
        {
            // Refused before the relay is asked: a revoked label is never reused (D-9), a blocked
            // contact gets no label, and a contact has one label.
            let client = self.mailbox_client.lock().unwrap();
            if let Some(doc) = client.get() {
                ensure!(
                    !doc.pending_removals.contains(&label),
                    "that label was revoked and is never reused"
                );
            }
            if let Some(contact) = contact {
                // The map must be able to hold the label once the relay has issued it.
                client.check_contact_label(contact, label)?;
            }
        }
        if let Some(contact) = contact {
            ensure!(
                contact != self.identity.id() && !self.is_blocked(&contact),
                "a blocked contact, or yourself, cannot be given a label"
            );
        }
        let advertised_contact = contact.filter(|contact| self.contact(contact).is_some());
        if let Some(contact) = advertised_contact {
            self.advertisements
                .lock()
                .unwrap()
                .begin_issue(contact, relay, label)?;
        }
        let wire = self.mailbox_transport(relay).await?;
        let info = match mailbox::account::add_label(wire, relay, &identity_arc, label).await {
            Ok(info) => info,
            Err(error) => {
                let wire = self.mailbox_transport(relay).await?;
                let confirmed = mailbox::account::list_labels(wire, relay, &identity_arc).await?;
                if !confirmed.labels.contains(&label) {
                    if let Some(contact) = advertised_contact {
                        self.advertisements
                            .lock()
                            .unwrap()
                            .finish_issue(contact, label)?;
                    }
                    return Err(error.into());
                }
                mailbox::store::LabelAddedInfo {
                    label,
                    count: confirmed.labels.len(),
                    max_labels: confirmed.max_labels,
                }
            }
        };
        #[cfg(test)]
        self.pause_before_mailbox_deposit().await;
        let labels = self.update_pickup_labels(|list| {
            if !list.contains(&label) {
                list.push(label);
                list.sort();
            }
        })?;
        if let Some(contact) = contact {
            // The block is checked again under the lock that saves the mapping: a block that
            // landed while the relay was answering sees either the saved mapping (its sweep takes
            // this lock after us) or is seen here, and the label is then revoked at once.
            let mut client = self.mailbox_client.lock().unwrap();
            client.set_contact_label(contact, label)?;
            if self.is_blocked(&contact) {
                client.queue_label_removal(contact).context(
                    "the contact was blocked while their label was issued, but the label could not be queued for removal",
                )?;
                drop(client);
                self.label_removal_wake.notify_one();
                if advertised_contact.is_some() {
                    self.advertisements
                        .lock()
                        .unwrap()
                        .finish_issue(contact, label)?;
                }
                bail!(
                    "the contact was blocked while their label was being issued; the label is being removed"
                );
            }
        }
        self.record_confirmed_mailbox_labels(&[label])?;
        if let Some(contact) = advertised_contact {
            self.advertisements
                .lock()
                .unwrap()
                .finish_issue(contact, label)?;
        }
        Ok(json!({
            "label": info.label,
            "count": info.count,
            "max_labels": info.max_labels,
            "labels": labels,
        }))
    }

    fn record_confirmed_mailbox_labels(&self, labels: &[Uuid]) -> Result<()> {
        let client = self.mailbox_client.lock().unwrap();
        if let Some(doc) = client.get().filter(|doc| doc.redeemed) {
            let mut advertisements = self.advertisements.lock().unwrap();
            for entry in &doc.contact_labels {
                if labels.contains(&entry.label)
                    && self.contact(&entry.contact).is_some()
                    && doc.relay.public_key.node_id() != entry.contact
                {
                    advertisements.set(entry.contact, Some((doc.relay, entry.label)))?;
                }
            }
        }
        self.outbox_wake.notify_one();
        Ok(())
    }

    async fn drive_mailbox_updates(&self, now: u64) {
        let contacts = self.advertisements.lock().unwrap().contacts();
        for contact in contacts {
            if self.drive_mailbox_update(contact, now).await.is_err() {
                self.emit("contact_mailbox_queue_error", json!({"contact": contact}));
            }
        }
    }

    async fn drive_mailbox_update(&self, contact: NodeId, now: u64) -> Result<()> {
        let record = {
            let client = self.mailbox_client.lock().unwrap();
            let mut advertisements = self.advertisements.lock().unwrap();
            let Some(current) = advertisements.get(contact) else {
                return Ok(());
            };
            if current.target.is_some_and(|(relay, label)| {
                !client.get().is_some_and(|doc| {
                    doc.redeemed
                        && doc.relay == relay
                        && doc
                            .contact_labels
                            .iter()
                            .any(|entry| entry.contact == contact && entry.label == label)
                })
            }) {
                advertisements.set(contact, None)?;
            }
            advertisements.get(contact).expect("advertisement retained")
        };
        let blocked =
            self.is_blocked(&contact) || self.advertisements.lock().unwrap().manual_only(contact);
        {
            let mut outbox = self.outbox.lock().unwrap();
            if let Some(entry) = outbox.contact_mailbox_entry(contact) {
                if blocked || entry.message_id() != record.id {
                    outbox.remove_contact_mailbox(contact)?;
                } else if entry.is_done(now) || now >= entry.lifetime().0 {
                    let status = if entry.state == DeliveryState::Delivered {
                        AdvertisementStatus::Confirmed
                    } else {
                        AdvertisementStatus::Unconfirmed
                    };
                    self.advertisements
                        .lock()
                        .unwrap()
                        .status(contact, record.id, status)?;
                    #[cfg(test)]
                    self.crash_at(CrashPoint::AfterMailboxStatus)?;
                    outbox.remove_contact_mailbox(contact)?;
                    return Ok(());
                } else {
                    return Ok(());
                }
            }
            if outbox.free_slots() <= GROUP_RESERVE_SLOTS {
                return Ok(());
            }
        }
        if blocked || !matches!(record.status, AdvertisementStatus::Waiting) {
            return Ok(());
        }
        let Some(key) = self.contact(&contact) else {
            return Ok(());
        };
        let payload = Payload::ContactMailbox(ContactMailbox::signed(
            &self.identity,
            contact,
            record.id,
            record.seq,
            record
                .target
                .map(|(relay, label)| (relay.public_key, relay.address, label)),
        )?);
        let destination = Destination::Outbox {
            ttl_ms: outbox::MAX_TTL_MS,
            target: None,
        };
        let prepared = if let Some(sessions) = &self.sessions {
            let guard = sessions.lock(contact).await?;
            if self.is_blocked(&contact) {
                return Ok(());
            }
            if sessions.peer_speaks_locked(&guard)? || sessions.peer_secure_seen_locked(&guard)? {
                self.prepare_secure(sessions, guard, contact, key, payload, &destination)?
            } else {
                let packet = self.identity.seal_with_id(key, payload, record.id)?;
                PreparedText {
                    packet,
                    inner: None,
                    linked: false,
                    started: None,
                    unsent: None,
                    guard: Some(guard),
                }
            }
        } else {
            if self.mailbox_secure_required(contact).await? {
                return Ok(());
            }
            let packet = self.identity.seal_with_id(key, payload, record.id)?;
            PreparedText {
                packet,
                inner: None,
                linked: false,
                started: None,
                unsent: None,
                guard: None,
            }
        };
        let blocks = self.blocks.lock().unwrap();
        if blocks.contains(&contact) {
            return Ok(());
        }
        let mut outbox = self.outbox.lock().unwrap();
        if outbox.free_slots() > GROUP_RESERVE_SLOTS
            && self
                .advertisements
                .lock()
                .unwrap()
                .get(contact)
                .is_some_and(|current| current.id == record.id)
        {
            outbox.enqueue_contact_mailbox(
                &self.identity,
                prepared.packet,
                prepared.inner.as_ref(),
                now,
                GROUP_RESERVE_SLOTS,
            )?;
        }
        Ok(())
    }

    /// The label issued to each contact on this node's own mailbox (M1), and the labels waiting
    /// to be removed at the relay.
    /// True when `relay` can be reached from here: it has an address, or it is the relay of this
    /// node's own discovery route. The rule `queue_mailbox` applies to the relay it is given.
    fn mailbox_relay_usable(&self, relay: &MailboxRelay) -> bool {
        relay.address.is_some() || self.mailbox_route_key == Some(relay.public_key)
    }

    /// Resolve the effective target and, when it is missing or unusable, the owner-only reason.
    /// The drop store lock is always taken before the advertisements lock (the existing order);
    /// fields are copied while the needed locks are held, both are released, and the shared
    /// decision runs on the copies. The send path (`DropQuery::Target`) keeps the old early exits:
    /// blocked or unpinned contacts, no target and manual targets never take the advertisements
    /// lock, and the outbound result is read only for the owner status reply.
    fn resolve_drop(&self, contact: NodeId, query: DropQuery) -> DropResolution {
        let blocked = self.is_blocked(&contact);
        let pinned = self.contact(&contact).is_some();
        if query == DropQuery::Target && (blocked || !pinned) {
            return DropResolution::target_only(None);
        }
        let mut inputs = DropInputs {
            blocked,
            pinned,
            source: "unset",
            saved_target: None,
            receive_ordering_lost: false,
            has_learned_target: false,
            send_ordering_lost: false,
            contact_manual_only: false,
            outbound: None,
        };
        {
            let drops = self.drops.lock().unwrap();
            match query {
                DropQuery::Target => {
                    let Some(saved_target) = drops.get(&contact) else {
                        return DropResolution::target_only(None);
                    };
                    inputs.source = drops.source(&contact);
                    inputs.saved_target = Some(saved_target);
                    if inputs.source == "learned" {
                        let advertisements = self.advertisements.lock().unwrap();
                        inputs.contact_manual_only = advertisements.contact_manual_only(contact);
                    }
                }
                DropQuery::Status => {
                    let advertisements = self.advertisements.lock().unwrap();
                    inputs.source = drops.source(&contact);
                    inputs.saved_target = drops.get(&contact);
                    inputs.receive_ordering_lost = drops.ordering_lost();
                    inputs.has_learned_target = drops.has_learned_target(&contact);
                    inputs.send_ordering_lost = advertisements.ordering_lost();
                    inputs.contact_manual_only = advertisements.contact_manual_only(contact);
                    inputs.outbound = advertisements.get(contact).map(|record| record.status);
                }
            }
        }
        let decision = decide_drop(&inputs, self.mailbox_route_key, query == DropQuery::Status);
        DropResolution {
            source: inputs.source,
            state: decision.state,
            target: decision.target,
            saved_target: inputs.saved_target,
            reason: decision.reason,
            outbound: inputs.outbound,
            receive_ordering_lost: inputs.receive_ordering_lost,
            send_ordering_lost: inputs.send_ordering_lost,
        }
    }

    fn mailbox_drop_status(&self, contact: NodeId) -> Value {
        let resolved = self.resolve_drop(contact, DropQuery::Status);
        json!({
            "contact": contact, "source": resolved.source, "state": resolved.state,
            "reason": resolved.reason.map(DropUnavailableReason::as_str),
            "target": resolved.target, "saved_target": resolved.saved_target,
            "outbound": resolved.outbound,
            "receive_ordering_lost": resolved.receive_ordering_lost,
            "send_ordering_lost": resolved.send_ordering_lost,
        })
    }

    fn effective_drop(&self, contact: NodeId) -> Option<DropTarget> {
        self.resolve_drop(contact, DropQuery::Target).target
    }

    fn mailbox_drop_set(&self, contact: NodeId, relay: MailboxRelay, label: Uuid) -> Result<Value> {
        ensure!(
            self.contact(&contact).is_some(),
            "that contact is not pinned"
        );
        ensure!(
            self.mailbox_relay_usable(&relay),
            "pin a mailbox discovery route and its separate identity first"
        );
        let replaced = self.drops.lock().unwrap().set(DropTarget {
            contact,
            relay,
            label,
        })?;
        self.outbox_wake.notify_one();
        self.emit("mailbox_drop_set", json!({"contact": contact}));
        Ok(json!({"contact": contact, "replaced": replaced}))
    }

    fn mailbox_drop_clear(&self, contact: NodeId) -> Result<Value> {
        ensure!(
            self.contact(&contact).is_some(),
            "that contact is not pinned"
        );
        let cleared = self.drops.lock().unwrap().clear(&contact)?;
        self.outbox_wake.notify_one();
        Ok(json!({"contact": contact, "cleared": cleared}))
    }

    /// One page of the drop-off list: the entries from contact `start` on (all of them from the
    /// beginning when `None`), in contact order, `DROPS_PAGE` at a time. `next` is the contact the
    /// following page starts with, or null on the last page. 256 entries do not fit the 32 KiB reply
    /// frame, 64 fit with room to spare.
    fn mailbox_drops(&self, start: Option<NodeId>) -> Value {
        let (contacts, mut targets) = {
            let drops = self.drops.lock().unwrap();
            (drops.contacts(), drops.list())
        };
        for contact in contacts {
            if !targets.iter().any(|target| target.contact == contact)
                && let Some(target) = self.effective_drop(contact)
            {
                targets.push(target);
            }
        }
        targets.sort_by_key(|target| target.contact);
        let mut targets: Vec<_> = targets
            .into_iter()
            .filter(|target| start.is_none_or(|first| target.contact >= first))
            .collect();
        let next = (targets.len() > DROPS_PAGE).then(|| targets[DROPS_PAGE].contact);
        targets.truncate(DROPS_PAGE);
        let drops: Vec<Value> = targets
            .into_iter()
            .map(|target| json!({"contact": target.contact, "relay": target.relay, "label": target.label}))
            .collect();
        json!({"drops": drops, "next": next})
    }

    /// Automatic drop-off (E-16 follow-up): `entry` cannot be delivered directly, so leave it at the
    /// mailbox its contact gave us, if we hold one. Returns true when the deposit was attached (the
    /// worker then deposits it); false leaves the entry on direct delivery. Apps never see the relay
    /// or the label, and a blocked contact gets nothing.
    fn try_drop_off(&self, entry: &outbox::Entry, now: u64) -> bool {
        // delivery check (D-94): hook 3 -- check rows are never left at a mailbox.
        if entry.channel_ref().is_some_and(check::is_check_channel) {
            return false;
        }
        let to = entry.packet.destination;
        if self.is_blocked(&to) || entry.packet.remaining_hops < 2 {
            return false;
        }
        let Some(target) = self.effective_drop(to) else {
            return false;
        };
        let Some(key) = self.contact(&to) else {
            return false;
        };
        if !self.mailbox_relay_usable(&target.relay) {
            return false;
        }
        let Ok(deposit) = Deposit::new(target.relay, target.label, key, &entry.packet) else {
            return false;
        };
        let attached = self
            .outbox
            .lock()
            .unwrap()
            .attach_deposit(entry.packet.id, deposit, now)
            .unwrap_or(false);
        if attached {
            self.emit(
                "mailbox_drop_off",
                json!({"contact": to, "message_id": entry.message_id()}),
            );
            self.outbox_wake.notify_one();
        }
        attached
    }

    fn mailbox_contact_labels(&self) -> Value {
        let client = self.mailbox_client.lock().unwrap();
        let (contact_labels, pending) = client
            .get()
            .map(|doc| (doc.contact_labels.clone(), doc.pending_removals.clone()))
            .unwrap_or_default();
        json!({"contact_labels": contact_labels, "pending_removals": pending})
    }

    /// One-off move of a map Android kept itself (E-14 follow-up). Idempotent. Blocked contacts'
    /// labels are queued for removal straight away.
    fn mailbox_import_contact_labels(&self, labels: Vec<mailbox::ContactLabel>) -> Result<Value> {
        ensure!(labels.len() <= 16, "at most 16 contact labels are allowed");
        let mut client = self.mailbox_client.lock().unwrap();
        ensure!(
            client.get().is_some_and(|doc| doc.redeemed),
            "no redeemed mailbox account configured"
        );
        let (mut imported, mut skipped) = (0, 0);
        for entry in labels {
            let known = client
                .get()
                .is_some_and(|doc| doc.labels.contains(&entry.label));
            // An entry the map cannot take (unknown, revoked, a second label for a contact, or a
            // label of another contact) is skipped. A failure to WRITE the map fails the whole
            // import instead, so the caller keeps its entries and hands them over again (D-18
            // review): nothing is counted as imported that was not saved.
            if known
                && client
                    .check_contact_label(entry.contact, entry.label)
                    .is_ok()
            {
                client
                    .set_contact_label(entry.contact, entry.label)
                    .context("the contact label map could not be saved")?;
                imported += 1;
            } else {
                skipped += 1;
            }
        }
        let blocked = self.blocks.lock().unwrap().list();
        let queued = client.queue_removals_for(&blocked)?;
        drop(client);
        if queued > 0 {
            self.label_removal_wake.notify_one();
        }
        Ok(json!({"imported": imported, "skipped": skipped, "queued_removals": queued}))
    }

    /// Leave the mailbox account (PENDING S-25). Local first, in an order that keeps the node able to
    /// start: the client state is deleted durably, pickup stops, then the default mailbox key is
    /// deleted. Only then are the labels removed at the relay, best effort and within one overall
    /// deadline, so a slow or hostile relay cannot hold the leave. The relay keeps an empty account
    /// until its owner revokes it: the account protocol has no delete.
    async fn mailbox_leave(&self) -> Result<Value> {
        ensure!(
            !self.pickup_from_settings,
            "this mailbox is set in the node's settings (pickup); remove it there to leave it"
        );
        let _one_at_a_time = self.mailbox_ops.lock().await;
        let doc = self
            .mailbox_client
            .lock()
            .unwrap()
            .get()
            .cloned()
            .context("no mailbox account to leave")?;
        let at_relay = self
            .pickup
            .lock()
            .unwrap()
            .as_ref()
            .filter(|_| doc.redeemed)
            .map(|rt| (rt.relay, rt.identity.clone(), rt.labels.clone()));
        self.advertisements.lock().unwrap().forget_pending()?;
        self.mailbox_client
            .lock()
            .unwrap()
            .clear(self.identity.id())?;
        *self.pickup.lock().unwrap() = None;
        self.outbox_wake.notify_one();
        self.pickup_wake.notify_one();
        let default_key = storage::state_path(&self.control_socket, ".mailbox-identity.json")?;
        let key_deleted = doc.identity == default_key
            && self.mailbox_route_identity.as_ref() != Some(&default_key)
            && match fs::remove_file(&default_key) {
                Ok(()) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            };
        let mut removed = 0_usize;
        let mut not_removed = 0_usize;
        if let Some((relay, identity, labels)) = at_relay {
            not_removed = labels.len();
            let attempts = async {
                for label in labels {
                    let wire = self.mailbox_transport(relay).await?;
                    mailbox::account::remove_label(wire, relay, &identity, label).await?;
                    removed += 1;
                    not_removed -= 1;
                }
                anyhow::Ok(())
            };
            let _ = timeout(MAILBOX_LEAVE_DEADLINE, attempts).await;
        }
        self.emit(
            "mailbox_left",
            json!({"relay_id": doc.relay.public_key.node_id(),
                "labels_removed": removed, "labels_not_removed": not_removed,
                "key_deleted": key_deleted}),
        );
        Ok(json!({
            "left": true,
            "relay_id": doc.relay.public_key.node_id(),
            "was_redeemed": doc.redeemed,
            "labels_removed": removed,
            "labels_not_removed": not_removed,
            "key_deleted": key_deleted,
        }))
    }

    async fn mailbox_remove_label(&self, label: Uuid) -> Result<Value> {
        ensure!(!label.is_nil(), "mailbox label must be non-nil");
        let _one_at_a_time = self.mailbox_ops.lock().await;
        let (relay, identity_arc) = self.pickup_target()?;
        {
            let mut client = self.mailbox_client.lock().unwrap();
            if let Some(contact) = client
                .get()
                .and_then(|doc| doc.contact_labels.iter().find(|entry| entry.label == label))
                .map(|entry| entry.contact)
            {
                client.queue_label_removal(contact)?;
                self.outbox_wake.notify_one();
                self.label_removal_wake.notify_one();
            }
        }
        let wire = self.mailbox_transport(relay).await?;
        mailbox::account::remove_label(wire, relay, &identity_arc, label).await?;
        let labels = self.update_pickup_labels(|list| list.retain(|&item| item != label))?;
        self.outbox_wake.notify_one();
        Ok(json!({
            "label": label,
            "removed": true,
            "labels": labels,
        }))
    }

    fn confirm_pending_mailbox_labels(
        &self,
        client: &mut mailbox::client::ClientStore,
        relay: MailboxRelay,
        labels: &[Uuid],
    ) -> Result<()> {
        let pending = self.advertisements.lock().unwrap().pending();
        for (contact, (expected, label)) in pending {
            if expected == relay && labels.contains(&label) {
                client.set_contact_label(contact, label)?;
                if self.is_blocked(&contact) {
                    client.queue_label_removal(contact)?;
                    self.label_removal_wake.notify_one();
                } else if self.contact(&contact).is_some() {
                    self.advertisements
                        .lock()
                        .unwrap()
                        .set(contact, Some((relay, label)))?;
                }
            }
            self.advertisements
                .lock()
                .unwrap()
                .finish_issue(contact, label)?;
        }
        Ok(())
    }

    async fn mailbox_list_labels(&self) -> Result<Value> {
        let _one_at_a_time = self.mailbox_ops.lock().await;
        let (relay, identity_arc) = self.pickup_target()?;
        let wire = self.mailbox_transport(relay).await?;
        let info = mailbox::account::list_labels(wire, relay, &identity_arc).await?;
        {
            let mut guard = self.pickup.lock().unwrap();
            if let Some(rt) = guard.as_mut() {
                rt.labels = info.labels.clone();
            }
        }
        {
            let mut client = self.mailbox_client.lock().unwrap();
            if let Some(doc) = client.get().cloned()
                && doc.redeemed
            {
                client.save_active(self.identity.id(), relay, doc.identity, &info)?;
                self.confirm_pending_mailbox_labels(&mut client, relay, &info.labels)?;
            }
        }
        self.record_confirmed_mailbox_labels(&info.labels)?;
        self.pickup_wake.notify_one();
        Ok(json!({
            "labels": info.labels,
            "max_labels": info.max_labels,
            "max_wait_ms": info.max_wait_ms,
        }))
    }

    async fn pickup_mailbox_page(
        &self,
        pickup: &PickupRuntime,
        label: Uuid,
        cursor: &mut Option<Uuid>,
    ) -> Result<bool> {
        let Some(page) = mailbox::protocol::pickup(
            self.mailbox_transport(pickup.relay).await?,
            pickup.relay,
            label,
            &pickup.identity,
            *cursor,
        )
        .await?
        else {
            *cursor = None;
            return Ok(false);
        };
        // Advance even if a page cannot be saved, so it does not block the next copy.
        *cursor = Some(page.copy.id);
        let packet = page
            .copy
            .open(&self.identity, label, page.deposit_hops, page.pickup_hops)?;
        if self.is_blocked(&packet.source) {
            // As in `received`: authenticate before counting, acknowledging and reporting.
            let key = self
                .contact(&packet.source)
                .context("mailbox sender has no pinned contact key")?;
            self.identity.open(key, &packet)?;
            self.record_blocked_dropped(packet.source);
            page.acknowledge().await?;
            return Ok(true);
        }
        let key = self
            .receive_contact(&packet.source)
            .context("mailbox sender has no pinned contact key")?;
        let Some(opened) = self.open_incoming(key, &packet)? else {
            page.acknowledge().await?;
            return Ok(true);
        };
        if matches!(
            opened,
            Payload::ScopedGroup(_) | Payload::GroupInvitation(_)
        ) || opened.is_group_log()
            || groupmsg::is_group_family(&opened)
        {
            // Group messages never come by pickup (step 5).
            self.group_network.drop("non_direct");
            page.acknowledge().await?;
            return Ok(true);
        }
        if matches!(opened, Payload::Secure { .. }) {
            match self
                .accept_secure_transport_over(
                    key,
                    &packet,
                    &opened,
                    None,
                    None,
                    None,
                    Some(network_view::MoveOver::Mailbox),
                )
                .await?
            {
                // Committed, or already known: release the relay's copy, then answer and send any
                // owed SessionAck.
                SecureOutcome::Done {
                    answer,
                    check_receipt,
                    via,
                    ack_due,
                    ..
                } => {
                    let released = page.acknowledge().await;
                    if let Some(id) = answer {
                        let _ = self.answer_receipt(key, packet.source, id, via).await;
                        if check_receipt {
                            self.check_forget(packet.source, id);
                        }
                    }
                    if let Some(record_id) = ack_due {
                        let _ = self.send_session_ack(key, packet.source, record_id).await;
                    }
                    released?;
                }
                // A copy that can never decrypt is released so the relay stops serving it, unless
                // the reset it called for could not be queued. Deferred restarts, strict restart
                // requests awaiting approval, and a switch-off node leave the copy on the relay.
                SecureOutcome::Undecryptable { ack: true, .. } => {
                    page.acknowledge().await?;
                }
                SecureOutcome::InternetOffer { ack_due, .. }
                | SecureOutcome::ItemOffer { ack_due, .. }
                | SecureOutcome::ItemWant { ack_due, .. }
                | SecureOutcome::PageClaim { ack_due, .. }
                | SecureOutcome::PageAsk { ack_due, .. } => {
                    // Offers never travel by mailbox pickup and are never
                    // answered from it (the receive filter already drops
                    // them there); release the copy and send only an owed
                    // session ack.
                    let released = page.acknowledge().await;
                    if let Some(record_id) = ack_due {
                        let _ = self.send_session_ack(key, packet.source, record_id).await;
                    }
                    released?;
                }
                SecureOutcome::Undecryptable { .. }
                | SecureOutcome::Deferred
                | SecureOutcome::RestartRequested
                | SecureOutcome::GroupMessage { .. }
                | SecureOutcome::CatchUp { .. }
                | SecureOutcome::Ignored => {}
            }
            return Ok(true);
        }
        if matches!(opened, Payload::ContactMailbox(_)) {
            page.acknowledge().await?;
            return Ok(true);
        }
        let flagged = self.plain_after_secure(packet.source).await?;
        if self.save_text(key, &packet, None, flagged)?.0 {
            let released = page.acknowledge().await;
            let _ = self.issue_receipt(key, packet.id).await;
            released?;
        }
        Ok(true)
    }

    async fn run_pickup(&self) {
        let mut cursors: HashMap<Uuid, Option<Uuid>> = HashMap::new();
        let mut failures = 0_u32;
        loop {
            let wake = self.pickup_wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            let Some(current) = self.pickup.lock().unwrap().clone() else {
                cursors.clear();
                failures = 0;
                wake.await;
                continue;
            };
            if current.labels.is_empty() {
                cursors.clear();
                failures = 0;
                wake.await;
                continue;
            }
            cursors.retain(|label, _| current.labels.contains(label));
            for &label in &current.labels {
                let cursor = cursors.entry(label).or_insert(None);
                let got_page = match self.pickup_mailbox_page(&current, label, cursor).await {
                    Ok(got_page) => {
                        failures = 0;
                        got_page
                    }
                    Err(_) => {
                        if failures == 0 {
                            self.emit("mailbox_pickup_failed", json!({}));
                        }
                        failures = failures.saturating_add(1);
                        false
                    }
                };
                tokio::select! {
                    _ = sleep(mailbox::pickup_delay(failures, got_page)) => {},
                    _ = self.pickup_wake.notified() => break,
                }
            }
        }
    }

    /// The envelope of this recovery's receipt request, or `None` when nothing is to be sent (a
    /// `Secure` entry that is not eligible for a query now). For an ordinary entry, and for a
    /// `Secure` one when the session cannot send, it is the plain `ReceiptRequest`, sealed anew
    /// each time as before. For a `Secure` entry the request is a `Secure` message minted ONCE per
    /// outbox entry: minted on the active session under the contact's lock (session saved), stored
    /// in the entry, and only then sent. The first recovery pass that follows the mint (the entry's
    /// `receipt_queries` is still 0) sends that payload in a fresh outer envelope, also after a
    /// crash between the mint and the send. A later pass (`receipt_queries` above 0, which counts
    /// every attempt, also one that found no route or whose send failed, so the minted query may
    /// never have reached the peer) sends the PLAIN request, because the receiver answers a
    /// `Secure` query only once and a mailbox entry, which never redelivers, repeats the query
    /// until it expires. Recovery never spends a second ratchet position for one entry.
    async fn receipt_query(
        &self,
        recipient: NodeId,
        key: PublicKey,
        message_id: Uuid,
        now: u64,
        group: Option<NodeId>,
    ) -> Result<Option<Envelope>> {
        self.build_query(recipient, key, message_id, now, group, false)
            .await
    }

    async fn build_query(
        &self,
        recipient: NodeId,
        key: PublicKey,
        message_id: Uuid,
        now: u64,
        group: Option<NodeId>,
        internet: bool,
    ) -> Result<Option<Envelope>> {
        let secure_control = self
            .outbox
            .lock()
            .unwrap()
            .contact_mailbox_entry(recipient)
            .is_some_and(|entry| entry.message_id() == message_id && entry.has_secure_inner());
        let plain = || {
            if secure_control {
                return Ok(None);
            }
            self.identity
                .seal(key, Payload::ReceiptRequest { message_id })
                .map(Some)
                .map_err(anyhow::Error::from)
        };
        let Some(plan) = self.outbox.lock().unwrap().query_plan(message_id, now) else {
            return plain();
        };
        if !plan.secure {
            return plain();
        }
        if !plan.eligible && !internet {
            return Ok(None);
        }
        let mut plan = plan;
        if plan.minted.is_some()
            && plan.queries_sent == 0
            && let Some(sessions) = &self.sessions
        {
            // A query minted on a session that is no longer active (lost or retired) cannot be
            // read on the live session: drop it and mint a fresh one below.
            let current = {
                let guard = sessions.lock(recipient).await?;
                let minted = plan.minted.as_ref().expect("checked above");
                self.payload_key_is_active(sessions, &guard, minted)?
            };
            if !current {
                self.outbox.lock().unwrap().clear_query(message_id)?;
                plan.minted = None;
            }
        }
        if let Some(minted) = plan.minted {
            // The Secure query is minted once and its ratchet message can be consumed once: the
            // receiver answers it the first time only. The FIRST send of the minted payload (also
            // after a crash between minting and sending) goes as it is; every repeat (a mailbox
            // entry never redelivers, so its worker repeats the query until expiry) is the plain
            // request, which the receiver answers every time from its stored receipt.
            if plan.queries_sent > 0 {
                return plain();
            }
            return Ok(Some(self.identity.seal(key, minted)?));
        }
        let Some(sessions) = &self.sessions else {
            // The switch was turned off after this entry was queued: a plain request still works
            // (the peer answers it from its inbox).
            return plain();
        };
        let guard = sessions.lock(recipient).await?;
        if let Some(group) = group {
            self.group_exchange_contact(group, recipient)?;
        }
        // Re-read under the lock: the entry may have been given its query meanwhile.
        if let Some(minted) = self
            .outbox
            .lock()
            .unwrap()
            .query_plan(message_id, now)
            .and_then(|plan| plan.minted)
        {
            return Ok(Some(self.identity.seal(key, minted)?));
        }
        let plaintext = Inner::ReceiptRequest { message_id }.to_bytes()?;
        let Some(sealed) = self.mint_locked(sessions, &guard, recipient, &plaintext)? else {
            return plain();
        };
        #[cfg(test)]
        self.crash_at(CrashPoint::AfterQueryMint)?;
        let payload = Payload::secure(&sealed.header, &sealed.ciphertext);
        self.outbox
            .lock()
            .unwrap()
            .store_query(message_id, payload.clone())?;
        self.counters
            .secure_requests_sent
            .fetch_add(1, Ordering::Relaxed);
        Ok(Some(self.identity.seal(key, payload)?))
    }

    async fn recover_receipt(
        &self,
        recipient: NodeId,
        message_id: Uuid,
        hops: u8,
        now: u64,
        group: Option<NodeId>,
    ) -> Result<()> {
        let Some(key) = self.contact(&recipient) else {
            self.outbox.lock().unwrap().query_attempt(
                message_id,
                now,
                Some(Failure::RecipientNotPinned),
            )?;
            return Ok(());
        };
        if let Some(group) = group {
            self.group_exchange_contact(group, recipient)?;
        }
        let Some(mut query) = self
            .receipt_query(recipient, key, message_id, now, group)
            .await?
        else {
            let mut outbox = self.outbox.lock().unwrap();
            if outbox
                .contact_mailbox_entry(recipient)
                .is_some_and(|entry| entry.message_id() == message_id)
            {
                outbox.query_attempt(message_id, now, Some(Failure::NoRoute))?;
            }
            return Ok(());
        };
        query.remaining_hops = hops;
        let action = if group.is_some() {
            self.group_hop(&mut query)?
                .map_or(Action::Drop(DropReason::NoRoute), Action::Forward)
        } else {
            self.router
                .lock()
                .unwrap()
                .route(&mut query, Origin::Local)?
        };
        if group.is_none() && self.discovery_applies(&action, &recipient) {
            let opened = self.open_discovered(&query).await?;
            if matches!(opened, Opened::NoRoute) {
                self.discover(Input::Want {
                    destination: recipient,
                })
                .await;
                self.outbox.lock().unwrap().query_attempt(
                    message_id,
                    now,
                    Some(Failure::NoRoute),
                )?;
                return Ok(());
            }
            let (ble_pause, route_info) = match &opened {
                Opened::Ready(prepared) => (
                    if self.is_live_ble_prepared(prepared).is_some() {
                        self.outbox.lock().unwrap().receipt_wait_ms() / 2
                    } else {
                        0
                    },
                    self.current_route_info(recipient),
                ),
                _ => (0, None),
            };
            if !self
                .outbox
                .lock()
                .unwrap()
                .query_attempt_with_min_pause(message_id, now, None, ble_pause)?
            {
                return Ok(());
            }
            let sent = match opened {
                Opened::Ready(prepared) => self.finish_discovered(&query, prepared).await.is_ok(),
                _ => false,
            };
            if sent {
                if let Some((label, link)) = route_info {
                    self.ble_flights.lock().unwrap().queried_routes.insert(
                        message_id,
                        QueriedRoute {
                            destination: recipient,
                            label,
                            link,
                        },
                    );
                    if group.is_none() && self.route_link_quiet(link) {
                        self.discover(Input::Look {
                            destination: recipient,
                        })
                        .await;
                    }
                }
                self.emit(
                    "receipt_request_sent",
                    json!({"message_id":message_id,"recipient":recipient}),
                );
            } else {
                self.outbox.lock().unwrap().query_failed(message_id)?;
            }
            return Ok(());
        }
        let Action::Forward(hop) = action else {
            self.outbox
                .lock()
                .unwrap()
                .query_attempt(message_id, now, Some(Failure::NoRoute))?;
            return Ok(());
        };
        if !self
            .outbox
            .lock()
            .unwrap()
            .query_attempt(message_id, now, None)?
        {
            return Ok(());
        }
        let sent = if let Some(group) = group {
            self.transmit_group(&query, hop, None, Some(group)).await
        } else {
            self.transmit(&query, hop, false).await
        };
        if sent.is_err() {
            self.outbox.lock().unwrap().query_failed(message_id)?;
        } else {
            self.emit(
                "receipt_request_sent",
                json!({"message_id":message_id,"recipient":recipient}),
            );
        }
        Ok(())
    }

    async fn redeliver(
        &self,
        recipient: NodeId,
        message_id: Uuid,
        original: Envelope,
        now: u64,
        group: Option<NodeId>,
    ) -> Result<()> {
        let id = original.id;
        let hops = original.remaining_hops;
        let Some(key) = self.contact(&recipient) else {
            self.outbox.lock().unwrap().redelivery_attempt(
                id,
                now,
                Some(Failure::RecipientNotPinned),
            )?;
            return Ok(());
        };
        let Some(mut retry) = redelivery_packet(&self.identity, key, original, group.is_some())
        else {
            self.outbox.lock().unwrap().redelivery_attempt(
                id,
                now,
                Some(Failure::RedeliverySendFailed),
            )?;
            return Ok(());
        };
        retry.remaining_hops = hops;
        let redelivery_id = retry.id;
        let action = if group.is_some() {
            self.group_hop(&mut retry)?
                .map_or(Action::Drop(DropReason::NoRoute), Action::Forward)
        } else {
            self.router
                .lock()
                .unwrap()
                .route(&mut retry, Origin::Local)?
        };
        if group.is_none() && self.discovery_applies(&action, &recipient) {
            let opened = self.open_discovered(&retry).await?;
            if matches!(opened, Opened::NoRoute) {
                self.discover(Input::Want {
                    destination: recipient,
                })
                .await;
                self.outbox
                    .lock()
                    .unwrap()
                    .redelivery_attempt(id, now, Some(Failure::NoRoute))?;
                return Ok(());
            }
            let (left, move_over, move_at) = match &opened {
                Opened::Ready(prepared) => {
                    let at_ms = outbox::now_ms()?;
                    (
                        self.left_on_path(recipient, prepared.link, at_ms),
                        self.discovery_link_kind(prepared.link)
                            .map(network_view::MoveOver::from_link_kind),
                        Some(at_ms),
                    )
                }
                _ => (None, None, None),
            };
            let (started, left_move) = self
                .outbox
                .lock()
                .unwrap()
                .redelivery_attempt_moving(id, now, None, left)?;
            if !started {
                return Ok(());
            }
            if let Some(at_ms) = move_at {
                self.note_left_move(left_move, at_ms, move_over);
            }
            let sent = match opened {
                Opened::Ready(prepared) => self.finish_discovered(&retry, prepared).await.is_ok(),
                _ => false,
            };
            if sent {
                self.emit(
                    "redelivery_sent",
                    json!({"message_id":message_id,"envelope_id":id,"redelivery_id":redelivery_id,"recipient":recipient}),
                );
            } else {
                self.outbox.lock().unwrap().redelivery_failed(id)?;
            }
            return Ok(());
        }
        let Action::Forward(hop) = action else {
            self.outbox
                .lock()
                .unwrap()
                .redelivery_attempt(id, now, Some(Failure::NoRoute))?;
            return Ok(());
        };
        // A route set by hand (D-56): only a text of the person gets it, see `Entry::leaves`.
        let left = group.is_none().then(|| outbox::Left::fixed(now));
        let (started, left_move) = self
            .outbox
            .lock()
            .unwrap()
            .redelivery_attempt_moving(id, now, None, left)?;
        if !started {
            return Ok(());
        }
        let sent = if let Some(group) = group {
            self.transmit_group(&retry, hop, None, Some(group)).await
        } else {
            self.transmit(&retry, hop, false).await
        };
        if sent.is_err() {
            self.outbox.lock().unwrap().redelivery_failed(id)?;
        } else {
            self.note_left_move(
                left_move,
                outbox::now_ms().unwrap_or(now),
                Some(network_view::MoveOver::Fixed),
            );
            if group.is_some() {
                self.group_network.sent.fetch_add(1, Ordering::Relaxed);
            }
            self.emit(
                "redelivery_sent",
                json!({"message_id":message_id,"envelope_id":id,"redelivery_id":redelivery_id,"recipient":recipient}),
            );
        }
        Ok(())
    }

    /// A queued message with no manual route: use a discovered path, or start discovery
    /// and let the outbox's normal retry schedule come back.
    async fn process_discovered(
        &self,
        id: Uuid,
        message_id: Uuid,
        now: u64,
        packet: &Envelope,
    ) -> Result<()> {
        match self.open_discovered(packet).await? {
            Opened::NoRoute => {
                // The pause starts first, because a path that is found ends it (E-56).
                self.outbox
                    .lock()
                    .unwrap()
                    .attempt(id, now, Some(Failure::NoRoute))?;
                self.discover(Input::Want {
                    destination: packet.destination,
                })
                .await;
                Ok(())
            }
            Opened::ConnectFailed => {
                let mut outbox = self.outbox.lock().unwrap();
                outbox.attempt(id, now, None)?;
                outbox.note_failure(id, Failure::ConnectFailed)
            }
            Opened::Ready(prepared) => {
                self.outbox.lock().unwrap().attempt(id, now, None)?;
                let at_ms = outbox::now_ms()?;
                let left = self.left_on_path(packet.destination, prepared.link, at_ms);
                let move_over = self
                    .discovery_link_kind(prepared.link)
                    .map(network_view::MoveOver::from_link_kind);
                let ble_link_id = self.is_live_ble_prepared(&prepared);
                let (started, left_move) = self
                    .outbox
                    .lock()
                    .unwrap()
                    .begin_transmission_moving(id, at_ms, left)?;
                if !started {
                    return Ok(());
                }
                if let Some(link_id) = ble_link_id {
                    let mut tracker = self.ble_flights.lock().unwrap();
                    let seq = tracker.next_seq;
                    tracker.next_seq += 1;
                    tracker.flights.push(BleFlight {
                        envelope_id: id,
                        message_id,
                        destination: packet.destination,
                        link_id,
                        seq,
                        wait_start_ms: at_ms,
                    });
                }
                self.note_left_move(left_move, at_ms, move_over);
                if self.finish_discovered(packet, prepared).await.is_err() {
                    if ble_link_id.is_some() {
                        self.ble_flights
                            .lock()
                            .unwrap()
                            .flights
                            .retain(|f| f.envelope_id != id);
                        self.outbox_wake.notify_one();
                    }
                    self.outbox
                        .lock()
                        .unwrap()
                        .unconfirmed(id, Failure::WriteFailed)?;
                } else if ble_link_id.is_some() {
                    let done_ms = outbox::now_ms().unwrap_or(at_ms);
                    let mut tracker = self.ble_flights.lock().unwrap();
                    if let Some(flight) = tracker.flights.iter_mut().find(|f| f.envelope_id == id) {
                        flight.wait_start_ms = flight.wait_start_ms.max(done_ms);
                    }
                }
                Ok(())
            }
        }
    }

    async fn process_outbox(&self) -> Result<()> {
        let now = outbox::now_ms()?;
        self.drive_mailbox_updates(now).await;
        // A deposit the relay has not accepted within 24 hours of the automatic drop-off is given
        // up, and the entry goes back to direct delivery (D-18).
        let abandoned = self.outbox.lock().unwrap().abandon_stale_deposits(now)?;
        for (message_id, contact) in abandoned {
            self.emit(
                "mailbox_drop_off_abandoned",
                json!({"contact": contact, "message_id": message_id}),
            );
        }
        let ble_sched = self.ble_outbox_schedule(now);
        let ready =
            self.outbox
                .lock()
                .unwrap()
                .ready_with(now, &|e| ble_sched.hold_queued(e), &|e| {
                    ble_sched.receipt_wait_start(e)
                })?;
        let Some(mut entry) = ready else {
            return Ok(());
        };
        let id = entry.packet.id;
        // The worker can start before the Hello driver's recovery pass.
        if entry.kind == outbox::EntryKind::Hello
            && let Some(sessions) = &self.sessions
            && self
                .retire_stale_hello(sessions, &entry.packet, now)
                .await?
        {
            self.hello_wake.notify_one();
            return Ok(());
        }
        // Fallback for a missed sweep (D-18). Keep the block check valid through cancellation
        // so an unblock and a fresh send cannot slip between them.
        if entry.kind.carries_message() {
            let blocks = self.blocks.lock().unwrap();
            if blocks.contains(&entry.packet.destination) {
                self.outbox
                    .lock()
                    .unwrap()
                    .cancel_waiting_for_contact(entry.packet.destination, now)?;
                return Ok(());
            }
        }
        if entry.group_scope.is_some() {
            // Group-only rows are sent only over a proven direct link; a personal route or a
            // mailbox can never carry them.
            return self.process_scoped_entry(entry, now).await;
        }
        // Also check before a retry in case the membership sweep has not run yet.
        if entry.removal_notice && matches!(self.removal_holds(&entry), Ok(false)) {
            return self.outbox.lock().unwrap().cancel_removal(id);
        }
        let group = if entry.kind == outbox::EntryKind::GroupLog {
            let peer = entry.packet.destination;
            let allowed = self.group_contact(peer).and_then(|key| {
                let group = entry.group_id(&self.identity, key)?;
                self.group_exchange_contact(group, peer)?;
                Ok(group)
            });
            let Ok(group) = allowed else {
                let mut outbox = self.outbox.lock().unwrap();
                if entry.state == DeliveryState::Unconfirmed {
                    outbox.redelivery_attempt(id, now, Some(Failure::RecipientNotPinned))?;
                    return Ok(());
                }
                return outbox.attempt(id, now, Some(Failure::RecipientNotPinned));
            };
            self.seek_group_adapter(peer).await;
            Some(group)
        } else {
            None
        };
        if entry.kind == outbox::EntryKind::ContactMailbox
            && self
                .advertisements
                .lock()
                .unwrap()
                .manual_only(entry.packet.destination)
        {
            self.outbox
                .lock()
                .unwrap()
                .remove_contact_mailbox(entry.packet.destination)?;
            return Ok(());
        }
        if entry.kind == outbox::EntryKind::ContactMailbox
            && !entry.has_secure_inner()
            && self
                .mailbox_secure_required(entry.packet.destination)
                .await?
        {
            let contact = entry.packet.destination;
            let mut outbox = self.outbox.lock().unwrap();
            self.advertisements.lock().unwrap().status(
                contact,
                entry.message_id(),
                AdvertisementStatus::Waiting,
            )?;
            outbox.remove_contact_mailbox(contact)?;
            self.outbox_wake.notify_one();
            return Ok(());
        }
        let gave_up = self.outbox.lock().unwrap().drop_off_due(id, now);
        if gave_up && self.try_drop_off(&entry, now) {
            return Ok(());
        }
        // E-71: the newer texts behind this one wait for it on the direct path, but each one that
        // cannot be delivered directly still goes to the mailbox at its own time, also when this
        // one cannot (it was there once, or it has a single hop).
        let behind = self.outbox.lock().unwrap().given_up_behind(id, now);
        let mut dropped = false;
        for newer in &behind {
            dropped |= self.try_drop_off(newer, now);
        }
        // E-73: then the pass ends. `try_drop_off` woke the worker, and the next pass decides
        // about this one without the texts that left the direct path, so this one is not tried
        // on their account and keeps its own count and time. Those texts are not offered again.
        if dropped {
            return Ok(());
        }
        if let Some(deposit) = &entry.mailbox {
            let target_current = || {
                entry.drop_off_ms.is_none()
                    || self
                        .effective_drop(entry.packet.destination)
                        .is_some_and(|target| {
                            target.relay == deposit.relay && target.label == deposit.label
                        })
            };
            if deposit.result.is_none() && !target_current() {
                self.outbox
                    .lock()
                    .unwrap()
                    .abandon_changed_deposit(id, now)?;
                self.outbox_wake.notify_one();
                return Ok(());
            }
            if deposit.result.is_some() {
                return self
                    .recover_receipt(
                        entry.packet.destination,
                        entry.message_id(),
                        entry.packet.remaining_hops,
                        now,
                        group,
                    )
                    .await;
            }
            if !self.outbox.lock().unwrap().begin_mailbox_attempt(id, now)? {
                return Ok(());
            }
            let (expires_at, lifetime) = entry.lifetime();
            #[cfg(test)]
            self.pause_before_mailbox_deposit().await;
            let still_wanted = || {
                target_current()
                    && !self.is_blocked(&entry.packet.destination)
                    && self.outbox.lock().unwrap().deposit_still_wanted(id)
            };
            let result = match self.mailbox_transport(deposit.relay).await {
                Ok(transport) => mailbox::protocol::deposit(
                    transport,
                    deposit,
                    expires_at,
                    lifetime,
                    &still_wanted,
                )
                .await
                .ok(),
                Err(_) => None,
            };
            let left_move = self
                .outbox
                .lock()
                .unwrap()
                .finish_mailbox_attempt_moving(id, result)?;
            self.note_left_move(
                left_move,
                outbox::now_ms().unwrap_or(now),
                Some(network_view::MoveOver::Mailbox),
            );
            return Ok(());
        }
        if entry.state == DeliveryState::Unconfirmed {
            if entry.needs_receipt_query() {
                return self
                    .recover_receipt(
                        entry.packet.destination,
                        entry.message_id(),
                        entry.packet.remaining_hops,
                        now,
                        group,
                    )
                    .await;
            }
            // Review H1b: the first receipt query went unanswered (we would not be redelivering
            // otherwise). An older phone that dropped the first flight as malformed never
            // answers it either. Reseal this entry once in its plain stored form, same inner
            // id, before redelivering: the text then reaches that phone (deduped by inner id
            // where the first flight did arrive). Only a text whose first seal carried a link is
            // touched; every other one is redelivered as it was. The first flight is recognizable because a
            // secure envelope's id is the inner id; a resealed entry's envelope id is new.
            // Personal entries only; group copies never carried a link.
            if group.is_none()
                && entry.receipt_query_count() >= 1
                && entry.has_secure_inner()
                && entry.packet.id == entry.message_id()
                && self.chat_extras.own_link_sealed(
                    crate::chat_extras::ChatId::personal(entry.packet.destination),
                    crate::chat_extras::TargetId::personal(entry.message_id()),
                )
                && self
                    .reseal_entry_plain(entry.packet.destination, entry.message_id())
                    .await
                    .unwrap_or(false)
            {
                // The replacement turned the entry into a fresh queued transmission (and woke
                // the worker); the next pass sends the plain reseal. Done for this pass.
                return Ok(());
            }
            let message_id = entry.message_id();
            if group.is_none() && self.discovery.is_some() && entry.redelivery_count() == 0 {
                let queried = self
                    .ble_flights
                    .lock()
                    .unwrap()
                    .queried_routes
                    .remove(&message_id);
                if let Some(queried) = queried
                    && queried.destination == entry.packet.destination
                    && self.current_route_label(queried.destination) == Some(queried.label)
                {
                    self.discover(Input::Invalidate {
                        destination: queried.destination,
                    })
                    .await;
                }
            }
            return self
                .redeliver(
                    entry.packet.destination,
                    message_id,
                    entry.packet,
                    now,
                    group,
                )
                .await;
        }
        if self.contact(&entry.packet.destination).is_none() {
            return self
                .outbox
                .lock()
                .unwrap()
                .attempt(id, now, Some(Failure::RecipientNotPinned));
        }
        let action = if group.is_some() {
            self.group_hop(&mut entry.packet)?
                .map_or(Action::Drop(DropReason::NoRoute), Action::Forward)
        } else {
            self.router
                .lock()
                .unwrap()
                .resume_local(&mut entry.packet)?
        };
        if group.is_none() && self.discovery_applies(&action, &entry.packet.destination) {
            return self
                .process_discovered(id, entry.message_id(), now, &entry.packet)
                .await;
        }
        let Action::Forward(hop) = action else {
            return self
                .outbox
                .lock()
                .unwrap()
                .attempt(id, now, Some(Failure::NoRoute));
        };
        self.outbox.lock().unwrap().attempt(id, now, None)?;
        let handle = match timeout(IO_TIMEOUT, self.open_pinned_hop(hop)).await {
            Ok(Ok(handle)) => handle,
            _ => {
                return self
                    .outbox
                    .lock()
                    .unwrap()
                    .note_failure(id, Failure::ConnectFailed);
            }
        };
        if let Some(group) = group
            && self
                .group_exchange_contact(group, entry.packet.destination)
                .is_err()
        {
            return self
                .outbox
                .lock()
                .unwrap()
                .note_failure(id, Failure::RecipientNotPinned);
        }
        // D-56: a text of the person takes the route that was set by hand.
        let at_ms = outbox::now_ms()?;
        let left = Some(outbox::Left::fixed(at_ms));
        let (started, left_move) = self
            .outbox
            .lock()
            .unwrap()
            .begin_transmission_moving(id, at_ms, left)?;
        if !started {
            return Ok(());
        }
        self.note_left_move(left_move, at_ms, Some(network_view::MoveOver::Fixed));
        if self
            .transmit_protected_handle(&entry.packet, hop.via, false, handle)
            .await
            .is_err()
        {
            self.outbox
                .lock()
                .unwrap()
                .unconfirmed(id, Failure::WriteFailed)?;
        } else if group.is_some() {
            self.group_network.sent.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// The packet that asks a recipient again about `original`: a `Redelivery` wrapper around it. A
/// group batch that does not fit the wrapper (a `Secure` first flight can be too large) goes out
/// again as it is, sealed the same way: the receiver recognises a repeat by its envelope ID and
/// answers it with its receipt again. Anything else that does not fit gets `None`.
fn redelivery_packet(
    identity: &Identity,
    key: PublicKey,
    mut original: Envelope,
    group: bool,
) -> Option<Envelope> {
    original.remaining_hops = pathweft_core::DEFAULT_HOPS;
    match identity.seal(
        key,
        Payload::Redelivery {
            packet: original.clone(),
        },
    ) {
        Ok(packet) => Some(packet),
        Err(_) if group => Some(original),
        Err(_) => None,
    }
}

struct SocketGuard {
    path: PathBuf,
    inode: u64,
    device: u64,
    _state_lock: Arc<fs::File>,
}
impl SocketGuard {
    fn new(path: PathBuf, state_lock: fs::File) -> Result<Self> {
        let m = fs::symlink_metadata(&path)?;
        Ok(Self {
            path,
            inode: m.ino(),
            device: m.dev(),
            _state_lock: Arc::new(state_lock),
        })
    }
}

fn lock_node_state(control: &Path) -> Result<fs::File> {
    let mut name = control
        .file_name()
        .context("control socket needs a file name")?
        .to_os_string();
    name.push(".lock");
    let path = control.with_file_name(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => ensure!(
            metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.permissions().mode() & 0o077 == 0,
            "node lock must be a private regular file"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)?;
    let metadata = fs::symlink_metadata(&path)?;
    let opened = file.metadata()?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o077 == 0
            && metadata.ino() == opened.ino()
            && metadata.dev() == opened.dev(),
        "node lock must be a private regular file"
    );
    file.try_lock().map_err(|_| {
        anyhow::anyhow!("node state is already locked or file locking is unavailable")
    })?;
    Ok(file)
}

/// The config decides whom the node trusts (pinned contacts, routes and relay settings). Like
/// SSH's StrictModes, refuse one that another user owns or that the group or others
/// can change (state-at-rest review R-1, PENDING S-14). Checked on the opened file, so it cannot be
/// swapped between the check and the read. Others may still read it; 0600 is recommended.
fn check_config_permissions(metadata: &fs::Metadata, path: &Path) -> Result<()> {
    // SAFETY: geteuid takes no arguments, cannot fail and touches no memory.
    let user = unsafe { libc::geteuid() };
    ensure!(
        metadata.uid() == user,
        "config {} belongs to another user; use a config file you own",
        path.display()
    );
    let mode = metadata.permissions().mode() & 0o777;
    // Group write is harmless only for a user private group (Debian-family systems, including
    // the Pi, give each user one and a umask of 002, so new files are 0664). This is the rule of
    // Debian OpenSSH's user-group-modes patch.
    let group_ok = mode & 0o020 == 0 || user_private_group(user, metadata.gid());
    ensure!(
        mode & 0o002 == 0 && group_ok,
        "config {} can be changed by other users (mode {mode:o}); run `chmod 600 {}`",
        path.display(),
        path.display()
    );
    Ok(())
}

/// True when `gid` is `uid`'s private group: the user's primary group, named like the user, with
/// no other members. Any lookup failure counts as "no".
fn user_private_group(uid: libc::uid_t, gid: libc::gid_t) -> bool {
    use std::ffi::CStr;
    let mut user_buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed passwd/group structs are valid out-parameters; each buffer is passed with its
    // length; the returned pointers point into those buffers, which outlive every use below; the
    // member list is a NULL-terminated array of NUL-terminated strings.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(
            uid,
            &mut pwd,
            user_buf.as_mut_ptr(),
            user_buf.len(),
            &mut found,
        ) != 0
            || found.is_null()
            || pwd.pw_gid != gid
        {
            return false;
        }
        let user = CStr::from_ptr(pwd.pw_name).to_bytes();
        let mut group_buf = vec![0 as libc::c_char; 64 * 1024];
        let mut grp: libc::group = std::mem::zeroed();
        let mut found_group: *mut libc::group = std::ptr::null_mut();
        if libc::getgrgid_r(
            gid,
            &mut grp,
            group_buf.as_mut_ptr(),
            group_buf.len(),
            &mut found_group,
        ) != 0
            || found_group.is_null()
            || CStr::from_ptr(grp.gr_name).to_bytes() != user
        {
            return false;
        }
        let mut member = grp.gr_mem;
        while !member.is_null() && !(*member).is_null() {
            if CStr::from_ptr(*member).to_bytes() != user {
                return false;
            }
            member = member.add(1);
        }
        true
    }
}

async fn bind_control(control: &Path) -> Result<UnixListener> {
    match UnixListener::bind(control) {
        Ok(listener) => Ok(listener),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            let metadata = fs::symlink_metadata(control)?;
            ensure!(
                metadata.file_type().is_socket() && metadata.permissions().mode() & 0o077 == 0,
                "existing control path must be a private socket"
            );
            match timeout(IO_TIMEOUT, UnixStream::connect(control)).await {
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}
                _ => bail!("existing control socket is live or could not be checked"),
            }
            let current = fs::symlink_metadata(control)?;
            ensure!(
                current.ino() == metadata.ino() && current.dev() == metadata.dev(),
                "control socket changed during recovery"
            );
            fs::remove_file(control)?;
            UnixListener::bind(control).context("rebind stale control socket")
        }
        Err(error) => Err(error.into()),
    }
}

async fn bind_private_socket(path: &Path) -> Result<(UnixListener, SocketGuard)> {
    let state_lock = lock_node_state(path)?;
    let socket = bind_control(path).await.context("bind local socket")?;
    let guard = SocketGuard::new(path.to_path_buf(), state_lock)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok((socket, guard))
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Ok(m) = fs::symlink_metadata(&self.path)
            && m.file_type().is_socket()
            && m.ino() == self.inode
            && m.dev() == self.device
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A running instance of the same service hosted by desktop or Android.
pub struct Node {
    state: Arc<State>,
    stop: Option<oneshot::Sender<()>>,
    job: Option<tokio::task::JoinHandle<Result<()>>>,
    /// The item transfer tick task; stopped with the node before the store work ends.
    items_tick: Option<tokio::task::JoinHandle<()>>,
}

impl Config {
    /// Validate settings without opening listeners or interrupting a running node.
    pub fn validate(&self, id: NodeId) -> Result<()> {
        ensure!(
            self.adapter_socket.as_deref() != Some(self.control_socket.as_path()),
            "adapter_socket must differ from control_socket"
        );
        if let Some(mailbox) = self.mailbox {
            mailbox.validate()?;
        }
        if let Some(pickup) = &self.pickup {
            pickup.validate(id)?;
            ensure!(
                pickup.relay.address.is_some()
                    || self
                        .mailbox_route
                        .as_ref()
                        .is_some_and(|route| route.relay_key == pickup.relay.public_key),
                "discovered pickup requires a matching mailbox route identity"
            );
        }
        let discovered_mailbox =
            self.mailbox_route.is_some() || !self.mailbox_route_contacts.is_empty();
        ensure!(
            !discovered_mailbox || self.discovery || !self.links.is_empty(),
            "mailbox routes require discovery"
        );
        ensure!(
            self.mailbox_route
                .as_ref()
                .is_none_or(|route| route.relay_key.node_id() != id),
            "mailbox relay must be another node"
        );
        let aliases: HashSet<_> = self.mailbox_route_contacts.iter().collect();
        ensure!(
            aliases.len() <= 128
                && aliases.len() == self.mailbox_route_contacts.len()
                && aliases.iter().all(|key| key.node_id() != id)
                && (aliases.is_empty() || self.mailbox.is_some()),
            "invalid mailbox discovery contacts"
        );
        if let Some(feeds) = &self.feeds {
            feeds.validate()?;
        }
        let strict: HashSet<_> = self.strict_contacts.iter().collect();
        ensure!(
            strict.len() <= MAX_CONTACTS
                && strict.len() == self.strict_contacts.len()
                && strict.iter().all(|&&contact| contact != id),
            "invalid strict contacts"
        );
        for link in &self.links {
            if let Some(expected) = link.expected_peer {
                ensure!(
                    expected.node_id() != id,
                    "expected_peer must not match this node's own identity"
                );
            }
        }
        for route in &self.routes {
            if let Some(expected) = route.expected_peer {
                ensure!(
                    expected.node_id() != id,
                    "expected_peer must not match this node's own identity"
                );
            }
        }
        self.routing(id).map(|_| ())
    }

    fn routing(&self, id: NodeId) -> Result<(HashMap<NodeId, PublicKey>, Router<RouteHop>)> {
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 32
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "node name must be 1..32 ASCII letters, digits, underscores or hyphens"
        );
        ensure!(self.contacts.len() <= MAX_CONTACTS, "too many contacts");
        let mut contacts = HashMap::new();
        for &key in &self.contacts {
            ensure!(
                contacts.insert(key.node_id(), key).is_none(),
                "duplicate contact"
            );
        }
        ensure!(
            self.links.len() <= MAX_DISCOVERY_LINKS,
            "too many discovery links"
        );
        let mut addresses = HashSet::new();
        for link in &self.links {
            ensure!(
                link.address.port() != 0,
                "discovery link port must not be zero"
            );
            ensure!(addresses.insert(link.address), "duplicate discovery link");
        }
        let mut router = Router::new(id, self.relay);
        for route in &self.routes {
            ensure!(route.via.port() != 0, "next-hop port must not be zero");
            router.set_route(
                route.destination,
                RouteHop {
                    via: route.via,
                    expected_peer: route.expected_peer,
                    adapter_id: None,
                },
            )?;
        }
        Ok((contacts, router))
    }

    pub fn read(path: &Path) -> Result<Self> {
        use std::io::Read;
        let mut bytes = Vec::new();
        let file = fs::File::open(path).context("open config")?;
        check_config_permissions(&file.metadata()?, path)?;
        file.take(128 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 128 * 1024, "config exceeds size limit");
        let mut config: Self = serde_json::from_slice(&bytes).context("read node config")?;
        let base = path.parent().unwrap_or(Path::new("."));
        if config.identity.is_relative() {
            config.identity = base.join(&config.identity);
        }
        if config.control_socket.is_relative() {
            config.control_socket = base.join(&config.control_socket);
        }
        if let Some(adapter) = &mut config.adapter_socket
            && adapter.is_relative()
        {
            *adapter = base.join(&*adapter);
        }
        if let Some(pickup) = &mut config.pickup
            && pickup.identity.is_relative()
        {
            pickup.identity = base.join(&pickup.identity);
        }
        if let Some(route) = &mut config.mailbox_route
            && route.identity.is_relative()
        {
            route.identity = base.join(&route.identity);
        }
        if let Some(feeds) = &mut config.feeds {
            feeds.validate()?;
            if feeds.dir.is_relative() {
                feeds.dir = base.join(&feeds.dir);
            }
        }
        Ok(config)
    }
}

impl Node {
    /// Tests only: the node's protected-link pool.
    #[cfg(test)]
    pub(crate) fn link_pool(&self) -> Arc<LinkPool> {
        self.state.links.clone()
    }

    pub async fn start(config: Config, events: EventSink) -> Result<Self> {
        Self::start_inner(config, events, false).await
    }

    /// [`Node::start`] for a host that shows the person's chats ([`Node::personal_messages`]). Older
    /// messages move out of the saved inbox and outbox, so these never fill up with them (E-49).
    /// Other hosts keep every message in `inbox` and `outbox` until it is forgotten.
    pub async fn start_with_history(config: Config, events: EventSink) -> Result<Self> {
        Self::start_inner_with(config, events, false, false, true, None, None).await
    }

    /// delivery check (D-94): as `start_with_history`, with an injected delivery-check owner
    /// public key for tests and the Android host. Production passes the built-in key (`None`).
    pub async fn start_with_history_and_check_key(
        config: Config,
        events: EventSink,
        check_key: Option<PublicKey>,
    ) -> Result<Self> {
        Self::start_inner_with(config, events, false, false, true, check_key, None).await
    }

    /// The same, with the phone values of this start for the delivery check (D-94): they are
    /// stored before anything is sent or reported.
    pub async fn start_with_history_and_check_device(
        config: Config,
        events: EventSink,
        check_key: Option<PublicKey>,
        device: Option<check::DeviceValues>,
        // The host's UTC offset in seconds, needed before restored Nearby notes are read.
        utc_offset_secs: Option<i32>,
    ) -> Result<Self> {
        Self::start_inner_full(
            config,
            events,
            false,
            false,
            true,
            check_key,
            device,
            utc_offset_secs,
            #[cfg(test)]
            None,
        )
        .await
    }

    async fn start_inner(config: Config, events: EventSink, app_access: bool) -> Result<Self> {
        Self::start_inner_with(config, events, app_access, false, false, None, None).await
    }

    async fn start_inner_with(
        config: Config,
        events: EventSink,
        app_access: bool,
        quiet_catchup: bool,
        keep_history: bool,
        // delivery check (D-94)
        check_key: Option<PublicKey>,
        check_device: Option<check::DeviceValues>,
    ) -> Result<Self> {
        Self::start_inner_full(
            config,
            events,
            app_access,
            quiet_catchup,
            keep_history,
            check_key,
            check_device,
            None,
            #[cfg(test)]
            None,
        )
        .await
    }

    #[cfg(test)]
    async fn start_with_nearby_clock(
        config: Config,
        events: EventSink,
        nearby_clock: Arc<AtomicU64>,
        utc_offset_secs: Option<i32>,
    ) -> Result<Self> {
        Self::start_inner_full(
            config,
            events,
            false,
            false,
            false,
            None,
            None,
            utc_offset_secs,
            Some(nearby_clock),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_inner_full(
        config: Config,
        events: EventSink,
        app_access: bool,
        quiet_catchup: bool,
        keep_history: bool,
        // delivery check (D-94)
        check_key: Option<PublicKey>,
        check_device: Option<check::DeviceValues>,
        utc_offset_secs: Option<i32>,
        #[cfg(test)] nearby_clock: Option<Arc<AtomicU64>>,
    ) -> Result<Self> {
        let identity = storage::load_identity(&config.identity)?;
        config.validate(identity.id())?;
        let parent = config
            .control_socket
            .parent()
            .context("control socket needs a parent directory")?;
        storage::private_directory(parent)?;
        ensure_dedicated_public_relay(&config, identity.id())?;
        let (control, guard) = bind_private_socket(&config.control_socket).await?;
        // Clean break (E-132): one marker beside the stores; when it is missing or different,
        // every node store is deleted together, the folder synced and the marker written last.
        if storage::start_fresh_node_stores(&config.control_socket, identity.id())? {
            events(json!({
                "node": config.name,
                "event": "saved_state_started_fresh",
                "details": {},
            }));
        }
        let app_socket = if app_access {
            let path = storage::state_path(&config.control_socket, ".app")?;
            Some(
                bind_private_socket(&path)
                    .await
                    .context("open desktop app socket")?,
            )
        } else {
            None
        };
        let adapter_socket = if let Some(path) = &config.adapter_socket {
            let adapter_parent = path
                .parent()
                .context("adapter socket needs a parent directory")?;
            storage::private_directory(adapter_parent)?;
            Some(
                bind_private_socket(path)
                    .await
                    .context("open protected link adapter socket")?,
            )
        } else {
            None
        };
        let tcp = TcpListener::bind(config.listen)
            .await
            .context("bind node TCP listener")?;
        let inbox = Inbox::open(Inbox::path_for(&config.control_socket)?, &identity)?;
        let outbox = Outbox::open(
            Outbox::path_for(&config.control_socket)?,
            identity.id(),
            outbox::now_ms()?,
        )?;
        let mut outbox = outbox;
        if !config.forward_secrecy {
            // Switched off after Hellos were queued: they must never be sent now.
            outbox.drop_hellos()?;
            outbox.drop_resets()?;
        }
        let (mailbox_network, mailbox_starts) = mailbox::routed::Network::new();
        let control_path = config.control_socket.clone();
        let listen = tcp.local_addr()?;
        let state_lock = guard._state_lock.clone();
        let mut state = tokio::task::spawn_blocking(move || {
            let _state_lock = state_lock;
            State::new_with_clock(
                &config,
                identity,
                listen,
                events,
                outbox,
                inbox,
                mailbox_network,
                #[cfg(test)]
                nearby_clock,
            )
        })
        .await??;
        state.groups.bind_state_lock(&guard._state_lock);
        // A crash between a group forget and its item deletion leaves item rows behind.
        state.reconcile_item_groups().await;
        // A crash between a saved block, take-down or stop publishing and its cleanup leaves
        // rows, copies and stored-copy deletes behind.
        state.reconcile_pages_and_items().await;
        // Before the first packet: a repeat of an older message must be recognised.
        if keep_history {
            state.keep_history(&control_path)?;
        }
        // A crash between a group's reservation and its first save leaves a mark in the store.
        let reconciled = state.groups.reconcile()?;
        state.open_invitations()?;
        if app_access {
            let registry = Registry::open(&control_path, state.identity.id())?;
            // D-16: a revoke whose cancel failed, or a crash between the two saves, leaves the
            // app's sends waiting. No grant, no sending: cancel them before the outbox runs.
            let cancelled = state
                .outbox
                .lock()
                .unwrap()
                .cancel_waiting_for_apps_except(
                    |channel| registry.is_approved(channel),
                    outbox::now_ms().unwrap_or(0),
                )?;
            if cancelled > 0 {
                state.emit(
                    "app_outbox_cancelled",
                    json!({"count":cancelled,"at_start":true}),
                );
            }
            state.apps = Some(Arc::new(Mutex::new(registry)));
        }
        #[cfg(test)]
        if quiet_catchup {
            state.groupmsg.quiet_catchup.store(true, Ordering::Relaxed);
            state.group_network.suppress_catchup_announce_test(true);
        }
        #[cfg(not(test))]
        let _ = quiet_catchup;
        let state = Arc::new(state);
        let _ = state.pages_self.set(Arc::downgrade(&state));
        if let Some(offset) = utc_offset_secs {
            state
                .utc_offset
                .store(offset.clamp(-86_400, 86_400), Ordering::Relaxed);
        }
        if let Some(runtime) = state.nearby.as_ref() {
            runtime.bind_state(Arc::downgrade(&state));
            state.nearby_note_restored();
            state.nearby_ask_pin_unsaved_contacts(true);
        }
        // delivery check (D-94): install any injected owner key, then clean up check messages
        // a crash left in the inbox before the first packet is served.
        if let Some(key) = check_key {
            state.check.set_key(key);
        }
        if let Some(values) = check_device {
            state.check_renew_device(values).await;
        }
        state.check_startup_cleanup();
        state.links.bind_state(Arc::downgrade(&state));
        if let Err(error) = state.open_pair().await {
            state.emit("pair_state_error", json!({"error":format!("{error:#}")}));
        }
        #[cfg(not(test))]
        state.spawn_pair_worker();
        // Resolve kept group logs on a blocking worker before the receive and outbox tasks
        // start. Their authorization checks need the current introductions on the first packet.
        state.groups.warm(state.identity.id()).await?;
        let restoring = state.clone();
        let state_lock = guard._state_lock.clone();
        tokio::task::spawn_blocking(move || {
            let _state_lock = state_lock;
            restoring.restore_scoped_routes()
        })
        .await??;
        // Item transfers (step P4): one task ticks offers, wants and pieces;
        // every pass goes through the store's async or blocking calls.
        let items_tick = {
            let items_state = state.clone();
            let mut shutdown = state.links.shutdown_receiver();
            tokio::spawn(async move {
                // `None`: nothing to do until woken.
                let mut wait = Some(Duration::from_millis(250));
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown.changed() => break,
                        _ = items_state.items_wake.notified() => {}
                        _ = tokio::time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
                    }
                    if *shutdown.borrow() {
                        break;
                    }
                    wait = items_state.items_tick().await;
                }
            })
        };
        let (stop, receive) = oneshot::channel();
        let served = state.clone();
        let job = tokio::spawn(async move {
            serve(
                tcp,
                control,
                guard,
                app_socket,
                adapter_socket,
                served,
                receive,
                mailbox_starts,
            )
            .await
        });
        if reconciled != crate::groups::Reconciled::default() {
            // Counts only: how many interrupted group reservations were cleared.
            state.emit(
                "group_reservations_reconciled",
                json!({"completed":reconciled.completed,"abandoned":reconciled.abandoned}),
            );
        }
        state.emit("ready", state.status());
        Ok(Self {
            state,
            stop: Some(stop),
            job: Some(job),
            items_tick: Some(items_tick),
        })
    }

    /// Tests only: see [`State::pass_discovery_time`].
    #[cfg(test)]
    pub(crate) async fn pass_discovery_time(&self, ms: u64) {
        self.state.pass_discovery_time(ms).await;
    }

    /// Tests only: see [`State::skew_discovery_clock`].
    #[cfg(test)]
    pub(crate) fn skew_discovery_clock(&self, ms: u64) {
        self.state.skew_discovery_clock(ms);
    }

    /// Tests only: see [`State::tick_discovery_clock`].
    #[cfg(test)]
    pub(crate) fn tick_discovery_clock(&self, ms: u64) -> bool {
        self.state.tick_discovery_clock(ms)
    }

    /// Record the host's UTC offset (seconds) for Nearby day keys, independent of the
    /// delivery check (B9).
    pub fn set_utc_offset_secs(&self, offset: i32) {
        self.state
            .utc_offset
            .store(offset.clamp(-86_400, 86_400), Ordering::Relaxed);
    }

    /// Tests (Android bridge): how many loading-ahead passes over all contacts were started.
    #[cfg(any(test, feature = "test-support"))]
    pub fn page_ahead_all_spawns_for_test(&self) -> usize {
        self.state.page_ahead_all_spawns.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> Value {
        self.state.status()
    }

    pub async fn request(&self, request: Request) -> Response {
        self.state.request(request).await
    }

    /// Trusted in-process entry point. The platform host verifies the caller and grant.
    pub async fn request_for_app(
        &self,
        channel: AppChannel,
        contacts: &[NodeId],
        request: AppOperation,
    ) -> Response {
        self.request_for_app_grant(channel, contacts, false, request)
            .await
    }

    /// As above, with the groups permission supplied separately by the trusted host. No
    /// operation can supply a grant, choose its channel or make an owner consent decision.
    /// The host must check approval and, for a group operation, the permission again after this
    /// returns, so a change the owner made meanwhile withholds the answer.
    pub async fn request_for_app_grant(
        &self,
        channel: AppChannel,
        contacts: &[NodeId],
        groups: bool,
        request: AppOperation,
    ) -> Response {
        self.request_for_host(channel, contacts, groups, false, request)
            .await
    }

    /// One page of the owner's own group chat, up to 512 rows: the owner's own search reads a
    /// whole group in one or two calls instead of one call per screen page (0.3.23). Owner only:
    /// the caller is the built-in chat itself, never another app, whose pages stay at four rows.
    pub async fn own_group_page(&self, group: NodeId, start: usize, limit: usize) -> Result<Value> {
        let caller = GroupCaller::Host {
            // The built-in chat's channel, as AppAccessProtocol.CHAT_CHANNEL in Kotlin.
            channel: "com.pathweft.app".parse()?,
            contacts: Vec::new(),
            own_chat: true,
        };
        self.state
            .app_group_read(
                caller,
                group,
                groupmsg::ChatRead::Page {
                    start,
                    limit: limit.clamp(1, groupmsg::TEXTS_PAGE),
                    since: None,
                },
            )
            .await
    }

    /// As [`Node::request_for_app_grant`], for the host's own chat (Android's built-in chat):
    /// the same answers, and its group reads also say when and over what each copy of the
    /// person's own messages first left this device and when it was confirmed (D-56). That is
    /// about the person's own network, so the host calls this only for its own chat, never for
    /// another app.
    pub async fn request_for_own_chat(
        &self,
        channel: AppChannel,
        contacts: &[NodeId],
        groups: bool,
        request: AppOperation,
    ) -> Response {
        self.request_for_host(channel, contacts, groups, true, request)
            .await
    }

    async fn request_for_host(
        &self,
        channel: AppChannel,
        contacts: &[NodeId],
        groups: bool,
        own_chat: bool,
        request: AppOperation,
    ) -> Response {
        let state = &self.state;
        // delivery check (D-94): no host caller (including an external Android app whose
        // package name is the reserved channel) may use the reserved channel.
        if check::is_check_channel(&channel) {
            return Response::failure("the delivery check channel is reserved");
        }
        if request.needs_groups() && !groups {
            return Response::failure(APP_NO_GROUPS_PERMISSION);
        }
        let caller = || GroupCaller::Host {
            channel: channel.clone(),
            contacts: contacts.to_vec(),
            own_chat,
        };
        let result = match request {
            AppOperation::Send { to, message }
                if contacts.contains(&to) && !state.is_blocked(&to) =>
            {
                // A block that lands after the grant check above answers as for an ungranted
                // contact, never "blocked" (D-18 review).
                State::hide_block_from_app(
                    state
                        .send_text(
                            to,
                            Payload::AppText {
                                channel,
                                text: message,
                                sent_at_ms: outbox::now_ms().unwrap_or(0),
                            },
                            3000,
                        )
                        .await,
                )
            }
            AppOperation::Send { .. } => {
                return Response::failure("recipient is outside the app grant");
            }
            AppOperation::Queue {
                to,
                message,
                lifetime_ms,
                hops,
            } if contacts.contains(&to) && !state.is_blocked(&to) => State::hide_block_from_app(
                state
                    .queue_app_text(channel, to, message, lifetime_ms, hops)
                    .await,
            ),
            AppOperation::Queue { .. } => {
                return Response::failure("recipient is outside the app grant");
            }
            AppOperation::Outbox {} => {
                Ok(state.outbox.lock().unwrap().app_list(&channel, contacts))
            }
            AppOperation::OutboxCancel { message_id } => {
                state.app_outbox_cancel(&channel, message_id)
            }
            AppOperation::OutboxForget { message_id } => {
                state.app_outbox_forget(&channel, message_id)
            }
            AppOperation::GroupStatus { start } => state.app_group_status(caller(), start).await,
            AppOperation::GroupCreate { name } => state.app_group_create(caller(), name).await,
            AppOperation::GroupAdd { group, contact } => {
                state.app_group_add(caller(), group, contact).await
            }
            AppOperation::GroupSend {
                group,
                text,
                lifetime_ms,
                hops,
            } => {
                let post = groupmsg::ChatPost::Text(text);
                state
                    .app_group_post(caller(), group, post, lifetime_ms, hops)
                    .await
            }
            AppOperation::GroupRetract {
                group,
                target_msg_id,
                lifetime_ms,
                hops,
            } => {
                let post = groupmsg::ChatPost::Retract(target_msg_id);
                state
                    .app_group_post(caller(), group, post, lifetime_ms, hops)
                    .await
            }
            AppOperation::GroupMessages {
                group,
                start,
                since,
            } => {
                let limit = groupmsg::MESSAGE_PAGE;
                let page = groupmsg::ChatRead::Page {
                    start,
                    limit,
                    since,
                };
                state.app_group_read(caller(), group, page).await
            }
            AppOperation::GroupMessageRead { group, message_id } => {
                let one = groupmsg::ChatRead::Message(message_id);
                state.app_group_read(caller(), group, one).await
            }
            AppOperation::GroupMessageForget { group, message_id } => {
                state
                    .group_forget_text(Some(caller()), group, &message_id)
                    .await
            }
            AppOperation::GroupOutbox { group, start } => {
                let page = groupmsg::ChatRead::Outbox(start);
                state.app_group_read(caller(), group, page).await
            }
            AppOperation::GroupOutboxCancel { group, message_id } => {
                let edit = groupmsg::OutboxEdit::Cancel;
                state
                    .app_group_outbox_edit(caller(), group, &message_id, edit)
                    .await
            }
            AppOperation::GroupOutboxForget { group, message_id } => {
                let edit = groupmsg::OutboxEdit::Forget;
                state
                    .app_group_outbox_edit(caller(), group, &message_id, edit)
                    .await
            }
            AppOperation::GroupActivity { group } => {
                state.app_group_activity(&channel, group, own_chat).await
            }
            AppOperation::Inbox => state.scoped_inbox(&channel, contacts, |inbox, scope| {
                Ok(app_inbox_reply(inbox, scope))
            }),
            AppOperation::InboxRead { message_id, source } => {
                state.scoped_inbox(&channel, contacts, |inbox, scope| {
                    inbox.read(message_id, source, &state.identity, scope)
                })
            }
            AppOperation::InboxForget { message_id, source } => {
                let result = state.scoped_inbox(&channel, contacts, |inbox, scope| {
                    inbox.forget(message_id, source, scope)
                });
                state.share_full_reported.lock().unwrap().clear();
                result
            }
        };
        match result {
            Ok(value) => Response::success(value),
            Err(error) => Response::failure(error),
        }
    }

    pub async fn shutdown(mut self) -> Result<()> {
        // Stop the item tick first so it cannot start new store work, then stop
        // every spawned store transfer (fetch, upload, delete) before the node ends.
        if let Some(items_tick) = self.items_tick.take() {
            items_tick.abort();
            let _ = items_tick.await;
        }
        self.state.item_store_in_stop().await;
        self.state.item_store_out_stop().await;
        self.state.direct_stop_all(); // iroh trial (D-97): stop a runner call (M10)
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(job) = self.job.take() {
            job.await.context("node task failed")??;
        }
        // iroh trial (D-97): again after the node task ends, so a pass that
        // was in progress during the first stop cannot leave a runner call
        // running past shutdown (Low).
        self.state.direct_stop_all();
        self.state.flush_telemetry_pending(); // testing telemetry (D-118, E-131)
        self.state.save_reached();
        self.state.nearby_save_at_stop().await;
        Ok(())
    }
}

/// What an app hears when it asks for the group status without the owner's groups permission.
/// It names no group, so it cannot be used to learn that one exists (D-39).
pub const APP_NO_GROUPS_PERMISSION: &str = "app has no groups permission";

/// The reason a public relay is refused when it is not a dedicated device (E-19, D-8).
pub(crate) const PUBLIC_RELAY_DEDICATED_ONLY: &str =
    "public_relay is for dedicated relay devices only";

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A node with `public_relay` on may not start if it already has a pinned contact or an app
/// grant (approved or waiting), because its public key is then someone's contact identity and
/// the setting would announce it to every neighbour. The error gives counts only, never names or
/// keys. A fresh node with nothing pinned starts, and a node with `public_relay` off is unchanged.
fn ensure_dedicated_public_relay(config: &Config, owner: NodeId) -> Result<()> {
    if !config.public_relay {
        return Ok(());
    }
    let contacts = config.contacts.len();
    let grants = Registry::saved_grant_count(&config.control_socket, owner)?;
    // Group state is personal too: every group file (active, pending, left, removed or
    // unreadable), and the store of key decisions and group reservations. Counted, never opened.
    let mut groups = crate::groups::saved_state(
        &config.control_socket,
        &storage::state_path(&config.control_socket, ".groups")?,
    )?;
    // The recent-receipts cache of group traffic is group state too.
    groups.receipts = groupnet::saved_receipts(&config.control_socket)?;
    // So are private message stores and outboxes, counted once per group ID.
    groups.messages = crate::groups::saved_stores(&config.control_socket)?;
    ensure!(
        contacts == 0 && grants == 0 && groups.is_empty(),
        "{PUBLIC_RELAY_DEDICATED_ONLY}; this node has {}. Remove them, or turn public_relay \
         off, or run a separate relay node with its own identity",
        if groups.is_empty() {
            format!(
                "{} and {}",
                plural(contacts, "pinned contact", "pinned contacts"),
                plural(grants, "app grant", "app grants")
            )
        } else {
            // The store of group messages is named only when the node keeps one, so the
            // refusal reads as before for every other kind of saved group state.
            let mut parts = vec![
                plural(contacts, "pinned contact", "pinned contacts"),
                plural(grants, "app grant", "app grants"),
                plural(groups.files, "group file", "group files"),
                plural(
                    groups.decisions,
                    "group key decision",
                    "group key decisions",
                ),
                plural(
                    groups.reservations,
                    "group reservation",
                    "group reservations",
                ),
                plural(groups.receipts, "group receipt", "group receipts"),
            ];
            if groups.messages > 0 {
                parts.push(plural(
                    groups.messages,
                    "group message store",
                    "group message stores",
                ));
            }
            let last = parts.pop().unwrap_or_default();
            format!("{} and {last}", parts.join(", "))
        },
    );
    Ok(())
}

pub async fn run(path: &Path) -> Result<()> {
    run_with_app_access(path, false).await
}

pub async fn run_with_app_access(path: &Path, app_access: bool) -> Result<()> {
    let node = Node::start_inner(
        Config::read(path)?,
        Arc::new(|value| println!("{value}")),
        app_access,
    )
    .await?;
    tokio::signal::ctrl_c()
        .await
        .context("wait for shutdown signal")?;
    node.shutdown().await
}

/// What the accept loop does after a listener's `accept()` fails (security review N-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptFailure {
    /// The failed connection is gone; accept the next one at once.
    Skip,
    /// The process or system is short of resources; pause, then accept again.
    Backoff,
    /// The listener itself is unusable; stop the node.
    Fatal,
}

fn classify_accept_error(error: &std::io::Error) -> AcceptFailure {
    use std::io::ErrorKind;
    // errno values that mean the listening socket is broken, not that one connection failed.
    #[cfg(target_os = "linux")]
    const ENOTSOCK: i32 = 88;
    #[cfg(not(target_os = "linux"))]
    const ENOTSOCK: i32 = 38;
    const EBADF: i32 = 9;
    const EFAULT: i32 = 14;
    const EINVAL: i32 = 22;
    if matches!(
        error.raw_os_error(),
        Some(EBADF | EFAULT | EINVAL | ENOTSOCK)
    ) {
        return AcceptFailure::Fatal;
    }
    match error.kind() {
        ErrorKind::ConnectionAborted
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionRefused
        | ErrorKind::Interrupted
        | ErrorKind::WouldBlock
        | ErrorKind::TimedOut => AcceptFailure::Skip,
        // EMFILE, ENFILE, ENOBUFS, ENOMEM, and per-connection network errors that Linux
        // reports from accept() (ENETDOWN, EPROTO, EHOSTUNREACH and others): all transient.
        _ => AcceptFailure::Backoff,
    }
}

#[cfg(test)]
#[test]
fn accept_errors_are_fatal_only_for_a_broken_listener() {
    use std::io::{Error, ErrorKind};
    let os = Error::from_raw_os_error;
    // EMFILE and ENFILE (24 and 23 on Linux and macOS), ENOMEM: pause and retry.
    for errno in [24, 23, 12] {
        assert_eq!(
            classify_accept_error(&os(errno)),
            AcceptFailure::Backoff,
            "errno {errno}"
        );
    }
    assert_eq!(
        classify_accept_error(&Error::from(ErrorKind::ConnectionAborted)),
        AcceptFailure::Skip
    );
    assert_eq!(
        classify_accept_error(&Error::from(ErrorKind::Interrupted)),
        AcceptFailure::Skip
    );
    // EBADF, EINVAL: the listening socket itself is unusable.
    for errno in [9, 22] {
        assert_eq!(
            classify_accept_error(&os(errno)),
            AcceptFailure::Fatal,
            "errno {errno}"
        );
    }
}

/// Turns one `accept()` result into the accepted connection, or `None` after a transient
/// error. Emits one `accept_error` event per run of failures on a listener, not one per
/// attempt, and returns an error only when the listener itself is broken.
async fn accepted<T>(
    state: &State,
    listener: &'static str,
    result: std::io::Result<T>,
    failing: &mut bool,
) -> Result<Option<T>> {
    let error = match result {
        Ok(connection) => {
            *failing = false;
            return Ok(Some(connection));
        }
        Err(error) => error,
    };
    let failure = classify_accept_error(&error);
    if failure == AcceptFailure::Fatal {
        return Err(error).with_context(|| format!("{listener} listener failed"));
    }
    if !*failing {
        *failing = true;
        state.emit(
            "accept_error",
            json!({"listener":listener,"error":error.to_string()}),
        );
    }
    if failure == AcceptFailure::Backoff {
        sleep(ACCEPT_ERROR_BACKOFF).await;
    }
    Ok(None)
}

async fn handle_protected_tcp(
    state: Arc<State>,
    stream: TcpStream,
    peer_ip: Option<std::net::IpAddr>,
    hs_permit: tokio::sync::OwnedSemaphorePermit,
    lifetime: Option<lan::Lifetime>,
) {
    let mut link = match timeout(
        TCP_HANDSHAKE_TIMEOUT,
        ProtectedStream::accept_responder(stream, state.links.auth_config_inbound(None)),
    )
    .await
    {
        Ok(Ok(link)) => link,
        Ok(Err(err)) => {
            drop(hs_permit);
            if err.is_auth_failure() {
                state.links.record_auth_failure("tcp_inbound", &err);
            } else {
                state.record_rejected(&anyhow::Error::new(err));
            }
            return;
        }
        Err(_) => {
            drop(hs_permit);
            state.record_rejected(&anyhow::anyhow!("protected link handshake timed out"));
            return;
        }
    };
    drop(hs_permit);

    let first = match timeout(IO_TIMEOUT, link.recv_data()).await {
        Ok(Ok(Some(bytes))) => bytes,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            state.links.record_aborted("tcp_inbound", &err);
            return;
        }
        Err(_) => {
            state.record_rejected(&anyhow::anyhow!("incoming protected frame timed out"));
            return;
        }
    };

    if lifetime.is_some()
        && !first.starts_with(PWP1_MAGIC)
        && !matches!(parse_network_frame(&first), Ok(NetworkFrame::Discovery(_)))
    {
        return;
    }
    if let Some(body) = first.strip_prefix(invitations::PREFIX) {
        let result = async {
            ensure!(!state.public_relay, "a public relay keeps no invitations");
            let _ip = peer_ip
                .map(|ip| state.links.try_acquire_inbound_ip(ip))
                .transpose()?;
            let _permit = state.links.try_acquire_established(LinkClass::InboundTcp)?;
            timeout(IO_TIMEOUT, state.serve_invitation(&mut link, body)).await?
        }
        .await;
        if let Err(error) = result {
            state.record_rejected(&error);
        }
        return;
    }
    if let Some(body) = first.strip_prefix(feednet::PREFIX) {
        let result = match state.feed_runtime() {
            Ok(feeds) => feeds.serve_protected_frame(&mut link, body).await,
            Err(err) => {
                link.close_gracefully().await;
                Err(err)
            }
        };
        if let Err(error) = result {
            state.record_rejected(&error);
        }
        return;
    }
    if let Some(hello) = first.strip_prefix(mailbox::protocol::PREFIX) {
        let result: Result<()> = async {
            let store = state
                .mailbox
                .as_ref()
                .context("mailbox storage is disabled")?;
            timeout(
                mailbox::protocol::EXCHANGE_TIMEOUT,
                mailbox::protocol::serve(
                    mailbox::protocol::Transport::Protected(Box::new(link)),
                    &state.identity,
                    store,
                    hello,
                ),
            )
            .await
            .context("mailbox exchange timed out")?
            .map_err(|_| anyhow::anyhow!("mailbox exchange rejected"))
        }
        .await;
        if let Err(error) = result {
            state.record_rejected(&error);
        }
        return;
    }
    if let Some(hello) = first.strip_prefix(mailbox::account::PREFIX) {
        let result: Result<()> = async {
            let store = state
                .mailbox
                .as_ref()
                .context("mailbox storage is disabled")?;
            let redeemed = timeout(
                mailbox::protocol::EXCHANGE_TIMEOUT,
                mailbox::account::serve(
                    mailbox::protocol::Transport::Protected(Box::new(link)),
                    &state.identity,
                    store,
                    hello,
                ),
            )
            .await
            .context("mailbox account exchange timed out")?
            .map_err(|_| anyhow::anyhow!("mailbox account exchange rejected"))?;
            if let Some(client_key) = redeemed {
                state.register_mailbox_route_contact(client_key);
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            state.record_rejected(&error);
        }
        return;
    }

    // LOW: bytes that only start with PWP1 magic but do not parse get no held slot.
    if first.starts_with(PWP1_MAGIC) && Pwp1Frame::decode(&first).is_err() {
        let context = link.context();
        state.register_link(&context);
        let _ = state
            .dispatch_network_frame_from(
                &first,
                Some(&context),
                peer_ip.map(DiscoveryTcpArrival::Accepted),
            )
            .await;
        return;
    }
    let first_is_pwp1 = first.starts_with(PWP1_MAGIC);
    // A stranger's link earns a held slot only with a valid Pathweft frame (security review,
    // inbound gap after SR-2/SR-3): anything else is closed at once and holds nothing.
    // PWP1 pairing frames are binary and handled before JSON parsing; malformed ones are
    // dropped by the pairing handler and never close the link.
    if !first_is_pwp1 && let Err(error) = parse_network_frame(&first) {
        link.close_gracefully().await;
        state.record_rejected(&anyhow::Error::new(error).context("invalid first protected frame"));
        return;
    }
    let context = link.context();
    state.register_link(&context);
    if !first_is_pwp1 {
        // A valid first frame is always processed, so a one-shot sender (for example a contact's
        // receipt) gets through even when no slot is free; the link is then closed.
        if let Err(error) = state
            .dispatch_network_frame_from(
                &first,
                Some(&context),
                peer_ip.map(DiscoveryTcpArrival::Accepted),
            )
            .await
        {
            state.record_rejected(&error);
        }
    }
    let held = peer_ip
        .map_or(Ok(None), |ip| state.links.try_acquire_inbound_ip(ip))
        .and_then(|ip_slot| {
            state
                .links
                .try_acquire_established(LinkClass::InboundTcp)
                .map(|permit| (permit, ip_slot))
        });
    let (est_permit, ip_slot) = match held {
        Ok(held) => held,
        Err(err) => {
            link.close_gracefully().await;
            state.record_rejected(&err);
            return;
        }
    };
    let (stream, session) = link.into_parts();
    let (tx, rx) = mpsc::channel(LINK_SEND_QUEUE);
    let (bulk_tx, bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
    let (low_tx, low_rx) = mpsc::channel(LINK_LOW_SEND_QUEUE);
    let handle = OutboundHandle::new_with_all_lanes(
        state.links.next_link_id(),
        None,
        tx,
        bulk_tx,
        low_tx,
        TCP_HANDSHAKE_TIMEOUT,
        context.clone(),
    );
    state.links.register_pair_handle(handle.clone());
    if state.nearby.is_some()
        && let Some(ip) = peer_ip
    {
        state.links.register_inbound(ip, handle.clone());
    }
    let inbound_handle = Some(handle);
    let state_for_task = state.clone();
    let task_context = context.clone();
    let low_rx = Some(low_rx);
    let task = tokio::spawn(async move {
        let _permit = est_permit;
        let _ip_slot = ip_slot;
        let inbound_id = inbound_handle.as_ref().map(OutboundHandle::id);
        // Holds the queue open for as long as the link lasts.
        let _inbound_handle = inbound_handle;
        let state_reader = state_for_task.clone();
        let lan_only = lifetime.is_some();
        let session_task = run_duplex_link(
            stream,
            session,
            rx,
            LaneReceivers {
                bulk: Some(bulk_rx),
                low: low_rx,
            },
            TCP_HANDSHAKE_TIMEOUT,
            state_for_task.links.shutdown_receiver(),
            move |frame| {
                let s = state_reader.clone();
                let context = task_context.clone();
                Box::pin(async move {
                    if lan_only
                        && !frame.starts_with(PWP1_MAGIC)
                        && !matches!(parse_network_frame(&frame), Ok(NetworkFrame::Discovery(_)))
                    {
                        return;
                    }
                    if let Err(err) = s
                        .dispatch_network_frame_from(
                            &frame,
                            Some(&context),
                            peer_ip.map(DiscoveryTcpArrival::Accepted),
                        )
                        .await
                    {
                        s.record_rejected(&err);
                    }
                })
            },
        );
        let outcome = tokio::select! {
            biased;
            _ = lan::ended(lifetime) => {
                if let Some(id) = inbound_id {
                    state_for_task.links.unregister_inbound(id);
                }
                return;
            }
            result = session_task => result,
        };
        if let Some(id) = inbound_id {
            state_for_task.links.unregister_inbound(id);
        }
        if let DuplexOutcome::Aborted(err) = outcome
            && !state_for_task.links.is_shutting_down()
        {
            state_for_task.links.record_aborted("tcp_inbound", &err);
        }
    });
    state.links.track_task(task);
    if first_is_pwp1 {
        // The writer task is already running, so B's first reply does not wait 2 s.
        if let Err(error) = state
            .dispatch_network_frame_from(
                &first,
                Some(&context),
                peer_ip.map(DiscoveryTcpArrival::Accepted),
            )
            .await
        {
            state.record_rejected(&error);
        }
    }
}

async fn handle_adapter_conn(
    state: Arc<State>,
    mut stream: UnixStream,
    hs_permit: tokio::sync::OwnedSemaphorePermit,
) {
    let own_id = state.identity.id();
    let attach = match timeout(IO_TIMEOUT, AdapterHello::read_from(&mut stream, own_id)).await {
        Ok(Ok(AdapterHello::Attach(attach))) => attach,
        Ok(Ok(AdapterHello::Ended(AdapterEnded { ended, .. }))) => {
            // This is a status query. A slow reply must not occupy a handshake slot.
            drop(hs_permit);
            let also_on = state.discovery.as_ref().and_then(|rt| rt.also_on(&ended));
            let answer = AdapterNeighbour { also_on };
            let _ = timeout(IO_TIMEOUT, answer.write_to(&mut stream)).await;
            return;
        }
        Ok(Err(err)) => {
            drop(hs_permit);
            state.record_rejected(&err);
            return;
        }
        Err(_) => {
            drop(hs_permit);
            state.record_rejected(&anyhow::anyhow!("adapter attach header timed out"));
            return;
        }
    };
    if state.links.has_live_adapter(&attach.slot) {
        drop(hs_permit);
        state.record_rejected(&anyhow::anyhow!(
            "adapter slot `{}` is already active",
            attach.slot
        ));
        return;
    }
    // A new advertiser can reuse the dialler's slot and fail its handshake. An
    // ended query must never attribute the previous neighbour to that advertiser.
    if let Some(rt) = &state.discovery {
        rt.same_neighbour.lock().unwrap().remove(&attach.slot);
    }
    let auth_cfg = match attach.role {
        crate::protected::AdapterRole::Initiator => {
            state.links.auth_config_outbound(attach.expected_peer)
        }
        crate::protected::AdapterRole::Responder => {
            state.links.auth_config_inbound(attach.expected_peer)
        }
    };
    let protected = match timeout(
        BLE_HANDSHAKE_TIMEOUT,
        ProtectedStream::handshake_as(stream, attach.role, auth_cfg),
    )
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(err)) => {
            drop(hs_permit);
            if err.is_auth_failure() {
                state.links.record_auth_failure(&attach.slot, &err);
            } else {
                state.record_rejected(&anyhow::Error::new(err));
            }
            return;
        }
        Err(_) => {
            drop(hs_permit);
            state.record_rejected(&anyhow::anyhow!("adapter handshake timed out"));
            return;
        }
    };
    drop(hs_permit);

    let est_permit = match state.links.try_acquire_established(LinkClass::Adapter) {
        Ok(permit) => permit,
        Err(err) => {
            let mut protected = protected;
            protected.close_gracefully().await;
            state.record_rejected(&err);
            return;
        }
    };

    let peer_identity = protected.peer_identity();
    let context = protected.context();
    state.register_link(&context);
    let (stream, session) = protected.into_parts();
    let (tx, rx) = mpsc::channel(LINK_SEND_QUEUE);
    let (bulk_tx, bulk_rx) = mpsc::channel(LINK_BULK_SEND_QUEUE);
    let (low_tx, low_rx) = mpsc::channel(LINK_LOW_SEND_QUEUE);
    let id = state.links.next_link_id();
    let handle = OutboundHandle::new_with_all_lanes(
        id,
        peer_identity,
        tx,
        bulk_tx,
        low_tx,
        BLE_HANDSHAKE_TIMEOUT,
        context.clone(),
    );
    if let Err(err) = state
        .links
        .bind_adapter(attach.slot.clone(), handle.clone())
    {
        state.record_rejected(&err);
        return;
    }
    state.item_route_found();

    let disc_entry =
        state.register_adapter_discovery_link(&attach.slot, attach.kind, attach.transport, id);
    if let Some((link, _)) = disc_entry {
        context.set_discovery_link(link);
        let kind = LinkKind::from(attach.kind);
        let handshake = matches!(kind, LinkKind::Ble | LinkKind::DirectWifi).then(|| Handshake {
            binding: *context.binding(),
            dialled: attach.role == AdapterRole::Initiator,
        });
        // Discovery knows the link before the first frame from it is read.
        let stepped = state.step(Input::LinkUp {
            link,
            kind,
            handshake,
        });
        let state_up = state.clone();
        // Spawned, so that run_duplex_link is already polling rx when Hello #1 is queued.
        tokio::spawn(async move {
            let (mut queue, mut summary) = (VecDeque::new(), Summary::default());
            state_up
                .carry_out(stepped, false, &mut queue, &mut summary)
                .await;
            state_up.discover_queue(&mut queue, &mut summary).await;
        });
    }
    let mut link_event = json!({
        "slot": attach.slot,
        "kind": attach.kind,
        "role": attach.role,
        "peer_identity": peer_identity,
    });
    if let Some(transport) = attach.transport {
        link_event["transport"] = json!(transport);
    }
    state.emit("adapter_link_up", link_event);
    let state_reader = state.clone();
    let greeting_handle = handle.clone();
    let listed = disc_entry.map(|(link, _)| link);
    let link = run_duplex_link(
        stream,
        session,
        rx,
        LaneReceivers {
            bulk: Some(bulk_rx),
            low: Some(low_rx),
        },
        BLE_HANDSHAKE_TIMEOUT,
        state.links.shutdown_receiver(),
        move |frame| {
            let s = state_reader.clone();
            let handle = handle.clone();
            Box::pin(async move {
                if let Some(link) = listed {
                    s.discovery_arrived(link);
                }
                if let Err(err) = s.dispatch_adapter_frame(&frame, &handle).await {
                    s.record_rejected(&err);
                }
                // Nothing else is read while a frame is handled: that time is no silence.
                if let Some(link) = listed {
                    s.discovery_arrived(link);
                }
            })
        },
    );
    // Poll the greeting alongside the writer it uses. A link may predate the group,
    // so it listens for membership changes until confirmed or the connection ends.
    tokio::pin!(link);
    let outcome = tokio::select! {
        outcome = &mut link => outcome,
        () = state.greet_group_contacts(&greeting_handle) => link.await,
    };
    drop(est_permit);

    state.links.unbind_adapter(&attach.slot, id);
    if let Some(contact) = context.direct_contact() {
        state.catchup_link_changed(contact.node_id());
    }
    if let Some((disc_link, dynamic)) = disc_entry {
        state.adapter_link_down(disc_link, dynamic, id).await;
    }
    if let DuplexOutcome::Aborted(err) = outcome
        && !state.links.is_shutting_down()
    {
        state.links.record_aborted(&attach.slot, &err);
    }
    state.emit("adapter_link_down", json!({"slot": attach.slot}));
}

/// The links the background discovery job brings up itself: the TCP ones. This runs
/// some time after the node started, so an adapter link may be attached by then. That
/// attach brings its link up with the handshake; doing it again here, without one,
/// would give the link a new code and lose the handshake.
fn links_to_bring_up_at_start(links: &[DiscoveryLinkEntry]) -> Vec<(LinkId, LinkKind)> {
    links
        .iter()
        .filter(|entry| matches!(entry.target, DiscoveryTarget::Tcp { .. }))
        .map(|entry| (entry.id, LinkKind::from(entry.kind)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    tcp: TcpListener,
    control: UnixListener,
    _guard: SocketGuard,
    app_socket: Option<(UnixListener, SocketGuard)>,
    adapter_socket: Option<(UnixListener, SocketGuard)>,
    state: Arc<State>,
    mut stop: oneshot::Receiver<()>,
    mut mailbox_starts: mpsc::Receiver<mailbox::routed::Start>,
) -> Result<()> {
    // Sends hold control handlers while waiting for network receipts. Give the
    // two interfaces independent capacity so control load cannot exclude ACKs.
    let (lan_tx, mut lan_rx) = mpsc::channel(4);
    let mut network_jobs = JoinSet::new();
    let mut control_jobs = JoinSet::new();
    let mut app_jobs = JoinSet::new();
    let mut background_jobs = JoinSet::new();
    let mut mailbox_jobs = JoinSet::new();
    let mailbox_recovery = state.clone();
    mailbox_jobs.spawn(async move {
        let mut failures = 0_u32;
        loop {
            let pending = !mailbox_recovery
                .advertisements
                .lock()
                .unwrap()
                .pending()
                .is_empty();
            let needs_reconciliation = mailbox_recovery
                .mailbox_client
                .lock()
                .unwrap()
                .get()
                .is_some_and(|doc| doc.redeemed && (pending || !doc.contact_labels.is_empty()));
            if !needs_reconciliation || mailbox_recovery.mailbox_list_labels().await.is_ok() {
                break;
            }
            failures = failures.saturating_add(1);
            sleep(mailbox::pickup_delay(failures, false)).await;
        }
    });
    background_jobs.spawn(state.clone().group_worker());
    background_jobs.spawn(state.clone().group_owed_worker());
    background_jobs.spawn(state.clone().group_message_worker());
    background_jobs.spawn(state.clone().catchup_worker());
    background_jobs.spawn(state.clone().invitation_worker());
    let worker = state.clone();
    background_jobs.spawn(async move {
        let mut reported_error = false;
        loop {
            #[cfg(test)]
            worker.pause_outbox_worker().await;
            let wake = worker.outbox_wake.notified();
            match worker.process_outbox().await {
                Ok(()) => reported_error = false,
                Err(_) if !reported_error => {
                    worker.emit("outbox_error", json!({"error":"outbox processing failed; inspect outbox status and persisted state"}));
                    reported_error = true;
                }
                Err(_) => {}
            }
            let now = outbox::now_ms().unwrap_or(0);
            let ble_sched = worker.ble_outbox_schedule(now);
            let wait_ms = worker.outbox.lock().unwrap().wait_ms_with(
                now,
                &|e| ble_sched.hold_queued(e),
                &|e| ble_sched.receipt_wait_start(e),
            );
            if let Some(wait_ms) = wait_ms {
                tokio::select! { _ = sleep(Duration::from_millis(wait_ms)) => {}, _ = wake => {} }
            } else {
                wake.await;
            }
        }
    });
    if let Some(rt) = &state.discovery {
        let node = state.clone();
        let links = links_to_bring_up_at_start(&rt.links.lock().unwrap());
        background_jobs.spawn(async move {
            for (link, kind) in links {
                node.bring_up_at_start(link, kind).await;
            }
            let mut ticks = interval(DISCOVERY_TICK);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                node.discover(Input::Tick).await;
                node.nearby_tick().await;
                if let Some(destination) = node.next_to_look_for() {
                    node.discover(Input::Look { destination }).await;
                }
                if let Some(destination) = node.next_direct_look() {
                    node.discover(Input::Look { destination }).await;
                }
            }
        });
        // E-18: neighbours on the local network, once the host names it.
        background_jobs.spawn(state.clone().run_lan(lan_tx));
    } else if state.nearby.is_some() {
        // Without discovery Nearby has no neighbours and sends nothing, but what is too old
        // still has to go, from memory and from its file: once now, then slowly.
        state.nearby_tick().await;
        let node = state.clone();
        background_jobs.spawn(async move {
            loop {
                sleep(NEARBY_ALONE_TICK).await;
                node.nearby_tick().await;
            }
        });
    }
    if state.mailbox.is_some() {
        let node = state.clone();
        background_jobs.spawn(async move {
            let mut ticks = interval(Duration::from_secs(5));
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut reported_error = false;
            loop {
                // The first tick is immediate, so mailboxes left idle while the relay was off
                // are removed right after start.
                ticks.tick().await;
                let result = {
                    let mut store = node.mailbox.as_ref().unwrap().lock().unwrap();
                    store.reap().and_then(|()| store.remove_idle())
                };
                for removed in result.as_deref().unwrap_or_default() {
                    let account = &removed.account;
                    node.unregister_mailbox_route_contact(account.public_key);
                    node.emit(
                        "mailbox_account_idle_removed",
                        json!({
                            "node_id": account.node_id,
                            "labels_removed": account.labels_removed,
                            "records_removed": account.records_removed,
                            "idle_ms": removed.idle_ms,
                        }),
                    );
                }
                if result.is_err() && !reported_error {
                    node.emit("mailbox_storage_error", json!({}));
                }
                reported_error = result.is_err();
            }
        });
    }
    {
        // E-15: app messages expire 7 days after they arrived (checked every minute).
        let node = state.clone();
        background_jobs.spawn(async move {
            let mut ticks = interval(APP_EXPIRY_TICK);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                node.expire_app_messages();
                node.expire_app_outbox();
                node.save_reached();
                node.outbox_wake.notify_one();
            }
        });
    }
    // delivery check (D-94): the check pass (paced sends, reports), woken by arrivals.
    {
        let node = state.clone();
        background_jobs.spawn(async move {
            let mut ticks = interval(Duration::from_secs(5));
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ticks.tick() => {},
                    _ = node.check.wake.notified() => {},
                }
                node.check_loop_pass().await;
            }
        });
    }
    // iroh trial (D-97): the direct pass (run timers, schedule). No ticker (H1):
    // it waits only on wake-ups (arrivals, runner online/finish, the 5 s check
    // loop after its pass, block/removal, shutdown). Remove with direct_check.rs.
    {
        let node = state.clone();
        background_jobs.spawn(async move {
            loop {
                node.direct.wake.notified().await;
                node.direct_pass().await;
            }
        });
    }
    if let Some(feeds) = &state.feeds {
        feeds.spawn_into(&mut background_jobs);
    }
    if state.sessions.is_some() {
        let node = state.clone();
        background_jobs.spawn(async move {
            // Expire old hello keys, retired records, pending restart records and strict restart
            // requests at startup, then keep every contact offered a key.
            let startup = node.session_now_ms().unwrap_or(0);
            let (expired, result) = node
                .sessions
                .as_ref()
                .unwrap()
                .expire_all(
                    node.session_peer_ids(node.sessions.as_ref().unwrap()),
                    startup,
                )
                .await;
            for contact in expired.pending_expired {
                node.counters
                    .restarts_expired
                    .fetch_add(1, Ordering::Relaxed);
                node.emit("session_restart_expired", json!({"contact":contact}));
            }
            for contact in expired.request_expired {
                node.emit("restart_request_expired", json!({"contact":contact}));
            }
            for (contact, count) in expired.skipped_expired {
                node.note_skipped_expired(contact, count);
            }
            for (contact, group) in expired.scoped_pending_expired {
                node.counters
                    .restarts_expired
                    .fetch_add(1, Ordering::Relaxed);
                node.emit(
                    "session_restart_expired",
                    json!({"contact":contact,"group":group}),
                );
            }
            for (contact, group) in expired.scoped_request_expired {
                node.emit(
                    "restart_request_expired",
                    json!({"contact":contact,"group":group}),
                );
            }
            if result.is_err() {
                node.emit("sessions_error", json!({}));
            }
            let mut reported_error = false;
            loop {
                let result = match node.session_now_ms() {
                    Ok(now_ms) => node.hello_pass(now_ms, std::time::Instant::now()).await,
                    Err(error) => Err(error),
                };
                if result.is_err() && !reported_error {
                    node.emit("sessions_error", json!({}));
                }
                reported_error = result.is_err();
                // Step R5: resend due reactions. Best effort: a failure here is retried on the
                // next tick and never stops the hello pass.
                let _ = node.reactions_tick().await;
                tokio::select! {
                    _ = async {
                        match node.next_scoped_hello() {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    } => {},
                    _ = sleep(HELLO_TICK) => {},
                    _ = node.hello_wake.notified() => {},
                }
            }
        });
    }
    {
        let node = state.clone();
        background_jobs.spawn(async move {
            node.run_pickup().await;
        });
    }
    {
        let node = state.clone();
        background_jobs.spawn(async move {
            node.run_label_removals().await;
        });
    }
    // One flag per listener: is it in a run of accept() failures (see `accepted`)?
    let (mut tcp_failing, mut control_failing, mut app_failing, mut adapter_failing) =
        (false, false, false, false);
    loop {
        // Completed tasks still occupy JoinSet entries. Reap them on every
        // iteration and count all remaining entries against each fixed bound.
        while network_jobs.try_join_next().is_some() {}
        while control_jobs.try_join_next().is_some() {}
        while app_jobs.try_join_next().is_some() {}
        while mailbox_jobs.try_join_next().is_some() {}
        tokio::select! {
            result = async {
                tokio::select! {
                    result = tcp.accept() => result.map(|(stream, addr)| (stream, addr, None)),
                    Some((stream, addr, lifetime)) = lan_rx.recv() => Ok((stream, addr, Some(lifetime))),
                }
            } => {
                let Some((stream, addr, lifetime)) = accepted(&state, "network", result, &mut tcp_failing).await? else {
                    continue;
                };
                let peer_ip = Some(addr.ip());
                // The handshake permit is released after the handshake, so it alone does not
                // bound these tasks. While the node is announced on a local network, new
                // connections from one address are also limited (E-18).
                if network_jobs.len() < MAX_NETWORK_HANDLERS
                    && state.lan_allows_inbound(peer_ip)
                    && let Ok(hs_permit) = state.links.try_acquire_handshake(LinkClass::InboundTcp)
                {
                    let state = state.clone();
                    network_jobs.spawn(async move {
                        tokio::select! {
                            biased;
                            _ = lan::ended(lifetime.clone()) => {},
                            _ = handle_protected_tcp(state, stream, peer_ip, hs_permit, lifetime) => {},
                        }
                    });
                }
            },
            Some(start) = mailbox_starts.recv(), if mailbox_jobs.len() < MAX_NETWORK_HANDLERS => {
                let state = state.clone();
                mailbox_jobs.spawn(async move {
                    let result = async {
                        let store = state.mailbox.as_ref().context("mailbox storage is disabled")?;
                        let circuit = mailbox::routed::Circuit::relay(&state, &start)?;
                        if let Some(hello) = start.hello.strip_prefix(mailbox::account::PREFIX) {
                            let redeemed = mailbox::account::serve(
                                mailbox::protocol::Transport::Discovered(circuit),
                                &state.identity,
                                store,
                                hello,
                            )
                            .await?;
                            if let Some(client_key) = redeemed {
                                state.register_mailbox_route_contact(client_key);
                            }
                            return Ok(());
                        }
                        mailbox::protocol::serve(
                            mailbox::protocol::Transport::Discovered(circuit),
                            &state.identity,
                            store,
                            &start.hello,
                        )
                        .await
                    };
                    if !matches!(timeout(mailbox::protocol::EXCHANGE_TIMEOUT, result).await, Ok(Ok(()))) {
                        state.counters.rejected.fetch_add(1, Ordering::Relaxed);
                        state.emit("rejected", json!({"error":"discovered mailbox exchange failed"}));
                    }
                });
            },
            result = control.accept() => {
                let Some((mut stream, _)) = accepted(&state, "control", result, &mut control_failing).await? else {
                    continue;
                };
                if control_jobs.len() < MAX_CONTROL_HANDLERS {
                    let state = state.clone();
                    control_jobs.spawn(async move {
                        let reply = match timeout(IO_TIMEOUT, wire::read::<Request, _>(&mut stream)).await {
                            Ok(Ok(request)) => state.request(request).await,
                            Ok(Err(error)) => Response::failure(error),
                            Err(_) => Response::failure("control frame timed out"),
                        };
                        let _ = timeout(IO_TIMEOUT, wire::write(&mut stream, &reply)).await;
                    });
                }
            },
            result = async {
                match &app_socket {
                    Some((listener, _)) => listener.accept().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some((mut stream, _)) = accepted(&state, "app", result, &mut app_failing).await? else {
                    continue;
                };
                if app_jobs.len() < MAX_APP_HANDLERS {
                    let state = state.clone();
                    app_jobs.spawn(async move {
                        let reply = match timeout(IO_TIMEOUT, wire::read::<AppRequest, _>(&mut stream)).await {
                            Ok(Ok(request)) => state.app_request(request).await,
                            _ => Response::failure("invalid or incomplete app request"),
                        };
                        let _ = timeout(IO_TIMEOUT, wire::write(&mut stream, &reply)).await;
                    });
                }
            },
            result = async {
                match &adapter_socket {
                    Some((listener, _)) => listener.accept().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some((stream, _)) = accepted(&state, "adapter", result, &mut adapter_failing).await? else {
                    continue;
                };
                if let Ok(hs_permit) = state.links.try_acquire_handshake(LinkClass::Adapter) {
                    let state_for_task = state.clone();
                    let task = tokio::spawn(handle_adapter_conn(state_for_task, stream, hs_permit));
                    state.links.track_task(task);
                }
            },
            _ = network_jobs.join_next(), if !network_jobs.is_empty() => {},
            _ = control_jobs.join_next(), if !control_jobs.is_empty() => {},
            _ = app_jobs.join_next(), if !app_jobs.is_empty() => {},
            _ = mailbox_jobs.join_next(), if !mailbox_jobs.is_empty() => {},
            result = background_jobs.join_next() => {
                result.context("background worker disappeared")?.context("background worker failed")?;
                bail!("background worker stopped unexpectedly");
            },
            _ = &mut stop => break,
        }
    }
    state.links.shutdown().await;
    network_jobs.abort_all();
    control_jobs.abort_all();
    app_jobs.abort_all();
    background_jobs.abort_all();
    mailbox_jobs.abort_all();
    while network_jobs.join_next().await.is_some() {}
    while control_jobs.join_next().await.is_some() {}
    while app_jobs.join_next().await.is_some() {}
    while background_jobs.join_next().await.is_some() {}
    while mailbox_jobs.join_next().await.is_some() {}
    // The last handlers may have opened links after the first call. Nothing may outlive the stop.
    state.links.shutdown().await;
    state.groups.drain_operations().await;
    state.group_network.drain_receipt_writes().await;
    if let Some(feeds) = &state.feeds {
        feeds.flush();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod contact_mailbox_reasons;
    mod contact_mailbox_review;
    mod internet_chat;
    mod internet_group_invitations;
    mod internet_group_membership;
    mod internet_group_pacing;
    mod mailbox_ordering_start;
    mod pair;
    mod slow_link_repro;
    use super::*;
    use pathweft_core::link::LinkAuthConfig;
    use tokio::net::UnixStream;

    /// A test peer dials a node's listener with an anonymous Protected Link.
    async fn test_protected_connect(addr: SocketAddr) -> ProtectedStream<TcpStream> {
        let tcp = TcpStream::connect(addr).await.unwrap();
        ProtectedStream::connect_initiator(tcp, LinkAuthConfig::anonymous(None))
            .await
            .unwrap()
    }

    async fn test_protected_accept_timeout(
        listener: &TcpListener,
        limit: Duration,
    ) -> ProtectedStream<TcpStream> {
        let (tcp, _) = timeout(limit, listener.accept()).await.unwrap().unwrap();
        ProtectedStream::accept_responder(tcp, LinkAuthConfig::anonymous(None))
            .await
            .unwrap()
    }

    async fn test_send_json<T: serde::Serialize>(link: &mut ProtectedStream<TcpStream>, value: &T) {
        link.send_data(&serde_json::to_vec(value).unwrap())
            .await
            .unwrap();
    }

    async fn test_recv_json<T: serde::de::DeserializeOwned>(
        link: &mut ProtectedStream<TcpStream>,
    ) -> T {
        let bytes = timeout(IO_TIMEOUT, link.recv_data())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn test_recv_json_timeout<T: serde::de::DeserializeOwned>(
        link: &mut ProtectedStream<TcpStream>,
        limit: Duration,
    ) -> T {
        let bytes = timeout(limit, link.recv_data())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn ended_query_releases_handshake_permit_before_blocked_reply() {
        use tokio::io::AsyncWriteExt;
        let mut peer = Peer::new("local");
        peer.start(&[], &[]).await;
        let (server, mut client) = UnixStream::pair().unwrap();
        // Fill the reply direction so the handler cannot finish its write.
        server.writable().await.unwrap();
        while let Ok(n) = server.try_write(&[0; 4096]) {
            assert_ne!(n, 0);
        }
        let ask = br#"{"adapter":1,"ended":"dial"}"#;
        client.write_u32(ask.len() as u32).await.unwrap();
        client.write_all(ask).await.unwrap();
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = permits.clone().acquire_owned().await.unwrap();
        let handler = handle_adapter_conn(peer.node().state.clone(), server, permit);
        tokio::select! {
            biased;
            _ = handler => panic!("query finished before releasing its permit"),
            _ = permits.acquire() => {}
        }
        peer.stop().await;
    }

    pub(super) struct TestDirectory(pub(super) PathBuf);
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn contact_mailbox_endpoint_delivery_and_override() {
        for forward_secrecy in [false, true] {
            let (mut issuer, mut recipient) = (Peer::new("issuer"), Peer::new("recipient"));
            let from = (issuer.id, issuer.key, issuer.addr);
            let to = (recipient.id, recipient.key, recipient.addr);
            start_peer_config(&mut recipient, |config| {
                config.contacts = vec![from.1];
                config.routes = vec![Route {
                    destination: from.0,
                    via: from.2,
                    expected_peer: None,
                }];
                config.forward_secrecy = forward_secrecy;
            })
            .await;
            start_peer_config(&mut issuer, |config| {
                config.contacts = vec![to.1];
                config.routes = vec![Route {
                    destination: to.0,
                    via: to.2,
                    expected_peer: None,
                }];
                config.forward_secrecy = forward_secrecy;
            })
            .await;
            if forward_secrecy {
                timeout(Duration::from_secs(8), async {
                    let sessions = issuer.node().state.sessions.as_ref().unwrap();
                    loop {
                        let guard = sessions.lock(to.0).await.unwrap();
                        if sessions.peer_speaks_locked(&guard).unwrap() {
                            break;
                        }
                        drop(guard);
                        sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap();
            }
            let relay = MailboxRelay {
                public_key: Identity::generate().unwrap().public_key(),
                address: Some(crate::test_ports::free_loopback_addr()),
            };
            let label = Uuid::new_v4();
            let issuer_state = &issuer.node().state;
            let control = issuer_state.control_socket.clone();
            let pickup_identity = storage::state_path(&control, ".test-pickup").unwrap();
            let info = mailbox::store::RedeemedInfo {
                labels: vec![label],
                max_labels: 16,
                max_wait_ms: mailbox::DEFAULT_WAIT_MS,
            };
            {
                let mut client = issuer_state.mailbox_client.lock().unwrap();
                client
                    .save_active(from.0, relay, pickup_identity, &info)
                    .unwrap();
                client.set_contact_label(to.0, label).unwrap();
            }
            issuer_state
                .record_confirmed_mailbox_labels(&[label])
                .unwrap();
            timeout(Duration::from_secs(8), async {
                loop {
                    let status = issuer_state.mailbox_drop_status(to.0);
                    if status["outbound"] == "confirmed" {
                        break;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the contact confirmed the update");
            let receiver = &recipient.node().state;
            assert_eq!(receiver.mailbox_drop_status(from.0)["source"], "learned");
            assert_eq!(
                receiver.mailbox_drop_status(from.0)["state"],
                "route_or_approval_needed"
            );
            assert!(receiver.effective_drop(from.0).is_none());
            receiver.mailbox_drop_set(from.0, relay, label).unwrap();
            assert_eq!(receiver.mailbox_drop_status(from.0)["state"], "manual");
            receiver.mailbox_drop_clear(from.0).unwrap();
            assert_eq!(receiver.mailbox_drop_status(from.0)["state"], "suppressed");
            receiver.drops.lock().unwrap().automatic(from.0).unwrap();
            assert_eq!(receiver.mailbox_drop_status(from.0)["source"], "learned");
            issuer_state
                .mailbox_client
                .lock()
                .unwrap()
                .queue_label_removal(to.0)
                .unwrap();
            issuer_state.outbox_wake.notify_one();
            timeout(Duration::from_secs(8), async {
                while receiver.mailbox_drop_status(from.0)["state"] != "withdrawn" {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert!(recipient.events_named("text_received").is_empty());
            issuer.stop().await;
            recipient.stop().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn contact_mailbox_secure_receive_resumes_after_m2_save() {
        let issuer = Identity::generate().unwrap();
        let mut recipient = Peer::new("recipient");
        let start = |config: &mut Config| {
            config.contacts = vec![issuer.public_key()];
            config.forward_secrecy = true;
        };
        start_peer_config(&mut recipient, start).await;
        let id = Uuid::new_v4();
        let update = ContactMailbox::signed(&issuer, recipient.id, id, 1, None).unwrap();
        let session = ratchet::start_session(
            &issuer,
            recipient.key,
            None,
            *random_secret(),
            *random_secret(),
        )
        .unwrap();
        let (_, header, ciphertext) = session
            .encrypt(&Inner::ContactMailbox(update).to_bytes().unwrap())
            .unwrap();
        let packet = issuer
            .seal_with_id(recipient.key, Payload::secure(&header, &ciphertext), id)
            .unwrap();
        let state = &recipient.node().state;
        *state.crash.lock().unwrap() = Some(CrashPoint::AfterInboxSave);
        assert!(state.received(packet.clone()).await.is_err());
        assert_eq!(
            state.drops.lock().unwrap().receipt(issuer.id(), id),
            Some(true)
        );
        assert!(!state.mailbox_secure_required(issuer.id()).await.unwrap());
        recipient.stop().await;

        start_peer_config(&mut recipient, start).await;
        let state = &recipient.node().state;
        state.received(packet.clone()).await.unwrap();
        assert!(state.mailbox_secure_required(issuer.id()).await.unwrap());
        state.received(packet).await.unwrap();
        assert_eq!(state.mailbox_drop_status(issuer.id())["state"], "withdrawn");
        assert!(recipient.events_named("text_received").is_empty());

        state.contact_block(issuer.id()).await.unwrap();
        let clear = ContactMailbox::signed(&issuer, recipient.id, Uuid::new_v4(), 2, None).unwrap();
        let rejected = issuer
            .seal_with_id(
                recipient.key,
                Payload::ContactMailbox(clear.clone()),
                clear.id().unwrap(),
            )
            .unwrap();
        state.received(rejected).await.unwrap();
        assert_eq!(state.mailbox_drop_status(issuer.id())["state"], "blocked");
        assert_eq!(
            state.drops.lock().unwrap().receipt(issuer.id(), id),
            Some(true)
        );
        recipient.stop().await;
    }

    async fn test_node(peer: PublicKey, via: SocketAddr) -> (TestDirectory, Node) {
        let directory = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
        storage::private_directory(&directory.0).unwrap();
        let identity = directory.0.join("identity.json");
        storage::save_identity(&identity, &Identity::generate().unwrap()).unwrap();
        let config = Config {
            name: "test".into(),
            identity,
            control_socket: directory.0.join("control.sock"),
            listen: default_listen(),
            relay: true,
            contacts: vec![peer],
            routes: vec![Route {
                destination: peer.node_id(),
                via,
                expected_peer: None,
            }],
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        fs::write(
            directory.0.join("config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let node = Node::start(config, Arc::new(|_| {})).await.unwrap();
        (directory, node)
    }

    /// Wait until a status counter reaches `at_least`. A node raises its counters just after the
    /// effect a test waits for (the outbox entry, the send's reply, the written frame), so on one
    /// CPU a test that reads a counter at once can see the old value (E-25: seen on the Pi Zero).
    async fn wait_counter(node: &Node, name: &str, at_least: u64) {
        timeout(Duration::from_secs(10), async {
            while node.status()[name].as_u64().unwrap() < at_least {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "timed out waiting for {name} >= {at_least}: {}",
                node.status()
            )
        });
    }

    async fn wait_for_outbox_within(node: &Node, id: Uuid, state: &str, limit: Duration) {
        timeout(limit, async {
            loop {
                let list = node.state.outbox.lock().unwrap().list();
                if list["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["message_id"] == id.to_string() && e["state"] == state)
                {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "outbox did not become {state}: {}",
                node.state.outbox.lock().unwrap().list()
            )
        });
    }

    async fn wait_for_outbox(node: &Node, id: Uuid, state: &str) {
        wait_for_outbox_within(node, id, state, Duration::from_secs(5)).await;
    }

    /// Tests only (E-32, owner decision D-51): 30 s for tests classified as measuring scheduling
    /// only. The product's own receipt recovery waits 10 s before the first query, so a 5 s test
    /// wait ends while a recovery is still under way on a loaded machine. The events and states
    /// waited for are the same.
    async fn wait_for_outbox_30(node: &Node, id: Uuid, state: &str) {
        wait_for_outbox_within(node, id, state, Duration::from_secs(30)).await;
    }

    async fn queue_text(node: &Node, to: NodeId) -> Uuid {
        let response = node
            .request(Request::Queue {
                reply: None,
                channel: None,
                to,
                message: "durable private 🌍".into(),
                ttl_ms: 60_000,
            })
            .await;
        assert!(response.ok, "{:?}", response.error);
        response.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[tokio::test]
    async fn contact_limit_explains_temporary_internet_slots() {
        let peer = Identity::generate().unwrap().public_key();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) = test_node(peer, reservation.local_addr().unwrap()).await;
        let state = &node.state;
        let pin = Identity::generate().unwrap().public_key();
        state.replace_internet_pins(vec![pin]);
        for _ in 2..MAX_CONTACTS {
            state
                .add_contact(Identity::generate().unwrap().public_key())
                .unwrap();
        }
        let extra = Identity::generate().unwrap().public_key();
        let error = state.add_contact(extra).unwrap_err();
        assert!(error.to_string().contains("temporary internet contacts"));
        state.add_contact(pin).unwrap();
        assert_eq!(
            state.add_contact(extra).unwrap_err().to_string(),
            "too many contacts"
        );
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn internet_pins_reject_split_keys_and_preserve_local_ownership() {
        let peer = Identity::generate().unwrap().public_key();
        let newcomer = Identity::generate().unwrap().public_key();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) = test_node(peer, reservation.local_addr().unwrap()).await;
        let state = &node.state;
        for half in [0..32, 32..64] {
            let mut bytes = peer.to_bytes();
            bytes[half.clone()].copy_from_slice(&newcomer.to_bytes()[half]);
            let mixed = PublicKey::from_bytes(&bytes).unwrap();
            assert!(!state.permits_internet(mixed));
            state.replace_internet_pins(vec![mixed]);
            assert!(state.contact(&mixed.node_id()).is_none());
        }
        state.replace_internet_pins(vec![peer, newcomer]);
        assert_eq!(state.contact(&newcomer.node_id()), Some(newcomer));
        state.replace_internet_pins(vec![]);
        assert_eq!(state.contact(&peer.node_id()), Some(peer));
        assert!(state.contact(&newcomer.node_id()).is_none());
        state.replace_internet_pins(vec![newcomer]);
        state.add_contact(newcomer).unwrap();
        state.replace_internet_pins(vec![]);
        assert_eq!(state.contact(&newcomer.node_id()), Some(newcomer));
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn contacts_can_be_added_live_without_replacing_or_self_pinning() {
        let peer = Identity::generate().unwrap();
        let newcomer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) =
            test_node(peer.public_key(), reservation.local_addr().unwrap()).await;
        let queue = |to| Request::Queue {
            reply: None,
            channel: None,
            to,
            message: "hello".into(),
            ttl_ms: 60_000,
        };
        assert!(
            !node.request(queue(newcomer.id())).await.ok,
            "unknown recipient is refused"
        );
        let own = node.state.identity.public_key();
        assert!(
            !node
                .request(Request::AddContact { public_key: own })
                .await
                .ok
        );
        let added = node
            .request(Request::AddContact {
                public_key: newcomer.public_key(),
            })
            .await;
        assert_eq!(added.result.unwrap()["added"], true);
        let again = node
            .request(Request::AddContact {
                public_key: newcomer.public_key(),
            })
            .await;
        assert_eq!(
            again.result.unwrap()["added"],
            false,
            "adding twice is harmless"
        );
        assert_eq!(
            node.state.contact(&peer.id()),
            Some(peer.public_key()),
            "existing contact untouched"
        );
        assert!(
            node.request(queue(newcomer.id())).await.ok,
            "new contact usable without a restart"
        );
        node.shutdown().await.unwrap();
    }

    async fn start_peer_config(peer: &mut Peer, configure: impl FnOnce(&mut Config)) {
        let mut config = Config {
            name: peer.name.clone(),
            identity: peer.dir.0.join("identity.json"),
            control_socket: peer.dir.0.join("control.sock"),
            listen: peer.addr,
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        configure(&mut config);
        let events = peer.events.clone();
        peer.node = Some(
            Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
                .await
                .unwrap(),
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_blocking_drops_texts_across_channels_and_restart_keeps_inbox_and_unblocks() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let a_ref = (a.id, a.key, a.addr);
        let b_ref = (b.id, b.key, b.addr);
        start_peer_config(&mut a, |cfg| {
            cfg.contacts = vec![b_ref.1];
            cfg.routes = vec![Route {
                destination: b_ref.0,
                via: b_ref.2,
                expected_peer: None,
            }];
        })
        .await;
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
        })
        .await;

        let chat_channel: AppChannel = "org.example.chat".parse().unwrap();
        let m0 = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "plain before block".into(),
                timeout_ms: 3000,
                channel: None,
            })
            .await;
        assert!(m0.ok, "{:?}", m0.error);
        let m0_id: Uuid = m0.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();

        let m1 = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "app before block".into(),
                timeout_ms: 3000,
                channel: Some(chat_channel.clone()),
            })
            .await;
        assert!(m1.ok, "{:?}", m1.error);

        // Blocking own ID is refused.
        assert!(
            !b.node()
                .request(Request::ContactBlock { contact: b.id })
                .await
                .ok
        );

        let blocked = b
            .node()
            .request(Request::ContactBlock { contact: a.id })
            .await;
        assert!(blocked.ok, "{:?}", blocked.error);
        assert_eq!(
            blocked.result.unwrap(),
            json!({"contact": a.id, "blocked": true, "added": true, "cancelled_messages": 0})
        );
        let blocked_again = b
            .node()
            .request(Request::ContactBlock { contact: a.id })
            .await;
        assert_eq!(
            blocked_again.result.unwrap(),
            json!({"contact": a.id, "blocked": true, "added": false, "cancelled_messages": 0})
        );
        let list = b.node().request(Request::ContactBlocks).await;
        assert_eq!(list.result.unwrap(), json!({"blocked": [a.id]}));

        // Pre-block messages stay in the inbox.
        let own_inbox = b
            .node()
            .request(Request::Inbox { channel: None })
            .await
            .result
            .unwrap();
        assert_eq!(own_inbox["entries"].as_array().unwrap().len(), 1);
        let app_inbox = b
            .node()
            .request(Request::Inbox {
                channel: Some(chat_channel.clone()),
            })
            .await
            .result
            .unwrap();
        assert_eq!(app_inbox["entries"].as_array().unwrap().len(), 1);

        // Plain, app-channel, Redelivery, and ReceiptRequest from blocked sender are all dropped with no receipt.
        let dropped_plain = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "plain while blocked".into(),
                timeout_ms: 400,
                channel: None,
            })
            .await;
        assert!(!dropped_plain.ok, "blocked sender must receive no receipt");

        let dropped_app = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "app while blocked".into(),
                timeout_ms: 400,
                channel: Some(chat_channel.clone()),
            })
            .await;
        assert!(!dropped_app.ok, "blocked app message must get no receipt");

        let a_id_identity = storage::load_identity(&a.dir.0.join("identity.json")).unwrap();
        let inner_packet = a_id_identity
            .seal(
                b.key,
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "redelivery while blocked".into(),
                },
            )
            .unwrap();
        let redelivery = a_id_identity
            .seal(
                b.key,
                Payload::Redelivery {
                    packet: inner_packet,
                },
            )
            .unwrap();
        b.node().state.received(redelivery).await.unwrap();
        let query = a_id_identity
            .seal(b.key, Payload::ReceiptRequest { message_id: m0_id })
            .unwrap();
        b.node().state.received(query).await.unwrap();
        // A stranger's box that claims to come from A fails authentication and is not counted.
        let stranger = Identity::generate().unwrap();
        let mut forged = stranger
            .seal(
                b.key,
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "forged".into(),
                },
            )
            .unwrap();
        forged.source = a.id;
        assert!(b.node().state.received(forged).await.is_err());

        wait_counter(b.node(), "blocked_dropped", 4).await;
        assert_eq!(b.node().status()["blocked_dropped"], 4);
        let drop_events = b.events_named("blocked_text_dropped");
        assert_eq!(drop_events.len(), 4);
        assert!(
            drop_events
                .iter()
                .all(|e| e["details"]["source"] == json!(a.id))
        );
        assert!(b.events_named("receipt_requested").is_empty());
        assert_eq!(b.events_named("text_received").len(), 1);
        assert_eq!(b.events_named("app_text_received").len(), 1);

        // Restart B with A still in config.contacts: block list persists across restart.
        b.stop().await;
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
        })
        .await;
        assert_eq!(
            b.node()
                .request(Request::ContactBlocks)
                .await
                .result
                .unwrap(),
            json!({"blocked": [a.id]})
        );
        let while_restarted = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "still blocked after restart".into(),
                timeout_ms: 400,
                channel: None,
            })
            .await;
        assert!(!while_restarted.ok);
        wait_counter(b.node(), "blocked_dropped", 1).await;
        assert_eq!(
            b.node()
                .request(Request::Inbox { channel: None })
                .await
                .result
                .unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Unblock A and verify messages flow again.
        assert!(
            !b.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        let unblocked = b
            .node()
            .request(Request::ContactUnblock { contact: a.id })
            .await;
        assert_eq!(
            unblocked.result.unwrap(),
            json!({"contact": a.id, "blocked": false, "removed": true})
        );
        let unblocked_again = b
            .node()
            .request(Request::ContactUnblock { contact: a.id })
            .await;
        assert_eq!(
            unblocked_again.result.unwrap(),
            json!({"contact": a.id, "blocked": false, "removed": false})
        );
        assert_eq!(
            b.node()
                .request(Request::ContactBlocks)
                .await
                .result
                .unwrap(),
            json!({"blocked": []})
        );

        let after_plain = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "after unblock".into(),
                timeout_ms: 3000,
                channel: None,
            })
            .await;
        assert!(after_plain.ok, "{:?}", after_plain.error);
        let after_app = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "app after unblock".into(),
                timeout_ms: 3000,
                channel: Some(chat_channel.clone()),
            })
            .await;
        assert!(after_app.ok, "{:?}", after_app.error);

        assert_eq!(
            b.node()
                .request(Request::Inbox { channel: None })
                .await
                .result
                .unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            b.node()
                .request(Request::Inbox {
                    channel: Some(chat_channel),
                })
                .await
                .result
                .unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        a.stop().await;
        b.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_blocking_drops_forward_secret_messages_without_receipt_or_session_change() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let a_ref = (a.id, a.key, a.addr);
        let b_ref = (b.id, b.key, b.addr);
        start_peer_config(&mut a, |cfg| {
            cfg.contacts = vec![b_ref.1];
            cfg.routes = vec![Route {
                destination: b_ref.0,
                via: b_ref.2,
                expected_peer: None,
            }];
            cfg.forward_secrecy = true;
        })
        .await;
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
            cfg.forward_secrecy = true;
        })
        .await;

        // E-32 (7 Dec 2026): A also needs B's hello. Until A records it, A treats B as a peer that
        // does not speak the secure protocol and sends plain, so under load the first text could
        // arrive plain and `secure_received` stayed 0.
        timeout(Duration::from_secs(10), async {
            while b.node().status()["hello_received"] == 0
                || a.node().status()["hello_received"] == 0
                || !a
                    .node()
                    .state
                    .sessions
                    .as_ref()
                    .unwrap()
                    .view(b.id)
                    .newest_acked
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let first = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "secure before block".into(),
                timeout_ms: 3000,
                channel: None,
            })
            .await;
        assert!(first.ok, "{:?}", first.error);
        assert_eq!(b.node().status()["secure_received"], 1);

        let sessions_before = b.node().request(Request::Sessions).await.result.unwrap();
        assert!(
            b.node()
                .request(Request::ContactBlock { contact: a.id })
                .await
                .ok
        );

        let blocked_send = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "secure while blocked".into(),
                timeout_ms: 400,
                channel: None,
            })
            .await;
        assert!(!blocked_send.ok);

        wait_counter(b.node(), "blocked_dropped", 1).await;
        let status = b.node().status();
        assert_eq!(status["secure_received"], 1);
        assert_eq!(status["inbox"]["stored"], 1);
        assert_eq!(
            b.events_named("blocked_text_dropped")[0]["details"]["source"],
            json!(a.id)
        );
        let sessions_after = b.node().request(Request::Sessions).await.result.unwrap();
        assert_eq!(sessions_after, sessions_before);

        a.stop().await;
        b.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_owners_queue_accepts_seven_days_and_refuses_more() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) =
            test_node(peer.public_key(), reservation.local_addr().unwrap()).await;
        let queue = |ttl_ms| Request::Queue {
            reply: None,
            to: peer.id(),
            message: "long".into(),
            ttl_ms,
            channel: None,
        };
        let seven_days = crate::MAX_WAIT_MS;
        assert_eq!(seven_days, 604_800_000);
        let ok = node.request(queue(seven_days)).await;
        assert!(ok.ok, "{:?}", ok.error);
        let summary = ok.result.unwrap();
        assert_eq!(
            summary["expires_at_ms"].as_u64().unwrap() - summary["created_at_ms"].as_u64().unwrap(),
            seven_days
        );
        let too_long = node.request(queue(seven_days + 1)).await;
        assert!(!too_long.ok);
        assert!(too_long.error.unwrap().contains("ttl_ms must be"));
        assert!(!node.request(queue(999)).await.ok);
        // The entry survives a restart (the file is version 11 while it exists).
        assert_eq!(
            node.request(Request::Outbox).await.result.unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        node.shutdown().await.unwrap();
    }

    /// Every file under a node's session folder, in name order (to compare before and after).
    fn sessions_snapshot(peer: &Peer) -> Vec<(String, Vec<u8>)> {
        let dir = SessionStore::dir_for(&peer.dir.0.join("control.sock")).unwrap();
        let mut files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    fs::read(&path).unwrap_or_default(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_followup_every_one_to_one_send_to_a_blocked_contact_is_refused_and_saves_nothing()
    {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let a_ref = (a.id, a.key, a.addr);
        let b_ref = (b.id, b.key, b.addr);
        for (peer, other) in [(&mut a, b_ref), (&mut b, a_ref)] {
            start_peer_config(peer, |cfg| {
                cfg.contacts = vec![other.1];
                cfg.routes = vec![Route {
                    destination: other.0,
                    via: other.2,
                    expected_peer: None,
                }];
                cfg.forward_secrecy = true;
            })
            .await;
        }
        // E-32: A also needs B's hello, or its first text can go plain (see the test above).
        timeout(Duration::from_secs(10), async {
            while b.node().status()["hello_received"] == 0
                || a.node().status()["hello_received"] == 0
                || !a
                    .node()
                    .state
                    .sessions
                    .as_ref()
                    .unwrap()
                    .view(b.id)
                    .newest_acked
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let first = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "before the block".into(),
                timeout_ms: 3000,
                channel: None,
            })
            .await;
        assert!(first.ok, "{:?}", first.error);
        assert_eq!(a.node().status()["secure_sent"], 1);
        // B's answer makes A owe B a `SessionAck`, which A mints and saves a moment later. Wait
        // until it has been sent and nothing more is due, so that the snapshot below does not race
        // that save (E-34; whether a blocked contact should still get the ack is a separate open
        // question there).
        timeout(Duration::from_secs(10), async {
            let sessions = a.node().state.sessions.as_ref().unwrap();
            loop {
                let due = {
                    let guard = sessions.lock(b.id).await.unwrap();
                    sessions.ack_due_record_locked(&guard).unwrap()
                };
                if due.is_none() && a.node().status()["session_acks_sent"].as_u64() >= Some(1) {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let chat: AppChannel = "org.example.chat".parse().unwrap();
        assert!(
            a.node()
                .request(Request::ContactBlock { contact: b.id })
                .await
                .ok
        );
        let sessions_before = sessions_snapshot(&a);
        let outbox_before = a.node().request(Request::Outbox).await.result.unwrap();
        let relay = MailboxRelay {
            address: Some("127.0.0.1:9".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let replies = vec![
            a.node()
                .request(Request::Send {
                    reply: None,
                    to: b.id,
                    message: "blocked send".into(),
                    timeout_ms: 3000,
                    channel: None,
                })
                .await,
            a.node()
                .request(Request::Queue {
                    reply: None,
                    to: b.id,
                    message: "blocked queue".into(),
                    ttl_ms: 60_000,
                    channel: None,
                })
                .await,
            a.node()
                .request(Request::QueueMailbox {
                    reply: None,
                    to: b.id,
                    message: "blocked mailbox".into(),
                    relay,
                    label: Uuid::new_v4(),
                    ttl_ms: 60_000,
                    channel: None,
                })
                .await,
        ];
        for operation in [
            AppOperation::Send {
                to: b.id,
                message: "blocked app send".into(),
            },
            AppOperation::Queue {
                to: b.id,
                message: "blocked app queue".into(),
                lifetime_ms: None,
                hops: None,
            },
        ] {
            // An app is answered exactly as for a contact outside its grant (D-18), so it cannot
            // tell that the contact is blocked.
            let ungranted = a
                .node()
                .request_for_app(
                    chat.clone(),
                    &[],
                    match &operation {
                        AppOperation::Send { to, message } => AppOperation::Send {
                            to: *to,
                            message: message.clone(),
                        },
                        AppOperation::Queue { to, message, .. } => AppOperation::Queue {
                            to: *to,
                            message: message.clone(),
                            lifetime_ms: None,
                            hops: None,
                        },
                        _ => unreachable!(),
                    },
                )
                .await;
            let blocked = a
                .node()
                .request_for_app(chat.clone(), &[b.id], operation)
                .await;
            assert!(!blocked.ok);
            assert_eq!(blocked.error, ungranted.error);
            assert_eq!(
                blocked.error.as_deref(),
                Some("recipient is outside the app grant")
            );
        }
        for reply in &replies {
            assert!(!reply.ok);
            assert!(
                reply.error.as_deref().unwrap().contains("blocked"),
                "{:?}",
                reply.error
            );
        }
        // Nothing was saved, and no ratchet moved: the session files are byte-identical.
        assert_eq!(
            a.node().request(Request::Outbox).await.result.unwrap(),
            outbox_before
        );
        assert_eq!(sessions_snapshot(&a), sessions_before);
        assert_eq!(a.node().status()["secure_sent"], 1);

        // Unblocking allows sends again.
        assert!(
            a.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        let after = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "after the block".into(),
                timeout_ms: 3000,
                channel: None,
            })
            .await;
        assert!(after.ok, "{:?}", after.error);
        assert!(
            a.node()
                .request(Request::Queue {
                    reply: None,
                    to: b.id,
                    message: "queued after".into(),
                    ttl_ms: 60_000,
                    channel: None,
                })
                .await
                .ok
        );
        a.stop().await;
        b.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_followup_apps_cannot_see_a_blocked_contacts_messages_until_unblock() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let a_ref = (a.id, a.key, a.addr);
        let b_ref = (b.id, b.key, b.addr);
        for (peer, other) in [(&mut a, b_ref), (&mut b, a_ref)] {
            start_peer_config(peer, |cfg| {
                cfg.contacts = vec![other.1];
                cfg.routes = vec![Route {
                    destination: other.0,
                    via: other.2,
                    expected_peer: None,
                }];
            })
            .await;
        }
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let sent = a
            .node()
            .request(Request::Send {
                reply: None,
                to: b.id,
                message: "app hello".into(),
                timeout_ms: 3000,
                channel: Some(chat.clone()),
            })
            .await;
        assert!(sent.ok, "{:?}", sent.error);
        let id = sent.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_string();
        let id: Uuid = id.parse().unwrap();
        async fn app_inbox(node: &Node, chat: &AppChannel, from: NodeId) -> Response {
            node.request_for_app(chat.clone(), &[from], AppOperation::Inbox)
                .await
        }
        async fn read(node: &Node, chat: &AppChannel, from: NodeId, message_id: Uuid) -> Response {
            node.request_for_app(
                chat.clone(),
                &[from],
                AppOperation::InboxRead {
                    message_id,
                    source: None,
                },
            )
            .await
        }
        let listed = app_inbox(b.node(), &chat, a.id).await.result.unwrap();
        assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
        assert!(
            b.node()
                .request_for_app(
                    chat.clone(),
                    &[a.id],
                    AppOperation::InboxRead {
                        message_id: id,
                        source: None
                    }
                )
                .await
                .ok
        );

        assert!(
            b.node()
                .request(Request::ContactBlock { contact: a.id })
                .await
                .ok
        );
        // The app's list is empty, and a read of the hidden id answers like a random id.
        let hidden = app_inbox(b.node(), &chat, a.id).await.result.unwrap();
        assert!(hidden["entries"].as_array().unwrap().is_empty());
        let hidden_read = read(b.node(), &chat, a.id, id).await;
        let unknown_read = read(b.node(), &chat, a.id, Uuid::new_v4()).await;
        assert!(!hidden_read.ok && !unknown_read.ok);
        assert_eq!(hidden_read.error, unknown_read.error);
        // The owner's own view (scoped to this channel) and the stored message are untouched.
        let owner = b
            .node()
            .request(Request::Inbox {
                channel: Some(chat.clone()),
            })
            .await
            .result
            .unwrap();
        assert_eq!(owner["entries"].as_array().unwrap().len(), 1);
        assert_eq!(b.node().status()["inbox"]["stored"], 1);

        // Unblocking shows it again.
        assert!(
            b.node()
                .request(Request::ContactUnblock { contact: a.id })
                .await
                .ok
        );
        assert_eq!(
            app_inbox(b.node(), &chat, a.id).await.result.unwrap()["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(read(b.node(), &chat, a.id, id).await.ok);
        a.stop().await;
        b.stop().await;
    }

    fn relay_mailbox_config() -> MailboxConfig {
        MailboxConfig {
            max_wait_ms: crate::DEFAULT_WAIT_MS,
            trusted_wall_clock: true,
            idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
        }
    }

    async fn contact_label_map(node: &Node) -> Value {
        node.request(Request::MailboxContactLabels)
            .await
            .result
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_followup_blocking_removes_the_issued_label_and_retries_until_the_relay_answers() {
        let (mut relay, a, mut b) = (Peer::new("R"), Peer::new("A"), Peer::new("B"));
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let a_key = a.key;
        let b_start = |cfg: &mut Config| cfg.contacts = vec![a_key];
        start_peer_config(&mut b, b_start).await;
        let invite = relay
            .node()
            .request(Request::MailboxInviteNew {
                max_labels: Some(8),
                ttl_ms: None,
                no_expiry: false,
                max_wait_ms: None,
                address: Some(relay_addr),
                note: None,
            })
            .await;
        assert!(invite.ok, "{:?}", invite.error);
        let card = invite.result.unwrap()["card"].as_str().unwrap().to_owned();
        let label_a = Uuid::new_v4();
        let redeem = b
            .node()
            .request(Request::MailboxRedeem {
                card,
                labels: vec![label_a],
                contact_labels: vec![crate::ContactLabel {
                    contact: a.id,
                    label: label_a,
                }],
                identity: None,
            })
            .await;
        assert!(redeem.ok, "{:?}", redeem.error);
        let map = contact_label_map(b.node()).await;
        assert_eq!(map["contact_labels"][0]["label"], json!(label_a));
        assert_eq!(map["contact_labels"][0]["contact"], json!(a.id));
        assert_eq!(b.node().status()["mailbox_client"]["contact_labels"], 1);

        // A sync (`mailbox_list_labels`) rewrites the account document: the map must survive it,
        // and so must a restart.
        assert!(b.node().request(Request::MailboxListLabels).await.ok);
        assert_eq!(contact_label_map(b.node()).await, map);
        b.stop().await;
        start_peer_config(&mut b, b_start).await;
        assert_eq!(contact_label_map(b.node()).await, map);

        // The relay is down when A is blocked: the label is revoked locally at once and stays
        // pending; it is never reused.
        relay.stop().await;
        let blocked = b
            .node()
            .request(Request::ContactBlock { contact: a.id })
            .await;
        assert!(blocked.ok, "{:?}", blocked.error);
        let blocked = blocked.result.unwrap();
        assert_eq!(blocked["mailbox_label"], json!(label_a));
        assert_eq!(blocked["mailbox_label_removed"], false);
        assert_eq!(blocked["mailbox_label_pending"], true);
        let during = contact_label_map(b.node()).await;
        assert_eq!(during["contact_labels"], json!([]));
        assert_eq!(during["pending_removals"], json!([label_a]));
        let reuse = b
            .node()
            .request(Request::MailboxAddLabel {
                label: Some(label_a),
                contact: None,
            })
            .await;
        assert!(!reuse.ok);
        assert!(reuse.error.unwrap().contains("never reused"));
        // Unblocking does not cancel the removal.
        assert!(
            b.node()
                .request(Request::ContactUnblock { contact: a.id })
                .await
                .ok
        );
        assert_eq!(
            contact_label_map(b.node()).await["pending_removals"],
            json!([label_a])
        );
        assert!(
            b.node()
                .request(Request::ContactBlock { contact: a.id })
                .await
                .ok
        );
        // A restart keeps the pending removal, and the worker keeps trying.
        b.stop().await;
        start_peer_config(&mut b, b_start).await;
        assert_eq!(
            contact_label_map(b.node()).await["pending_removals"],
            json!([label_a])
        );
        sleep(Duration::from_millis(300)).await;
        assert_eq!(
            contact_label_map(b.node()).await["pending_removals"],
            json!([label_a]),
            "still waiting while the relay is down"
        );

        // The relay comes back: the background retry removes the label, with no further request.
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        timeout(Duration::from_secs(40), async {
            while contact_label_map(b.node()).await["pending_removals"] != json!([]) {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the pending label removal finished");
        assert_eq!(b.node().status()["mailbox_client"]["labels"], json!([]));
        let at_relay = b.node().request(Request::MailboxListLabels).await;
        assert_eq!(at_relay.result.unwrap()["labels"], json!([]));
        assert_eq!(b.events_named("mailbox_label_removed").len(), 1);
        b.stop().await;
        relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_followup_a_block_made_while_stopped_is_repaired_at_start_and_a_label_needs_a_free_contact()
     {
        let (mut relay, a, mut b) = (Peer::new("R"), Peer::new("A"), Peer::new("B"));
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let a_key = a.key;
        let b_start = |cfg: &mut Config| cfg.contacts = vec![a_key];
        start_peer_config(&mut b, b_start).await;
        let invite = relay
            .node()
            .request(Request::MailboxInviteNew {
                max_labels: Some(8),
                ttl_ms: None,
                no_expiry: false,
                max_wait_ms: None,
                address: Some(relay_addr),
                note: None,
            })
            .await;
        assert!(invite.ok, "{:?}", invite.error);
        let card = invite.result.unwrap()["card"].as_str().unwrap().to_owned();
        let first = Uuid::new_v4();
        assert!(
            b.node()
                .request(Request::MailboxRedeem {
                    card,
                    labels: vec![first],
                    contact_labels: vec![crate::ContactLabel {
                        contact: a.id,
                        label: first,
                    }],
                    identity: None,
                })
                .await
                .ok
        );
        // One label per contact, and none for a blocked contact.
        let second = b
            .node()
            .request(Request::MailboxAddLabel {
                label: None,
                contact: Some(a.id),
            })
            .await;
        assert!(!second.ok && second.error.unwrap().contains("already has a label"));
        b.stop().await;
        // Blocked while stopped: only the block list is written.
        let mut blocks = crate::BlockList::open(&b.dir.0.join("control.sock"), b.id).unwrap();
        assert!(blocks.block(a.id).unwrap());
        drop(blocks);
        start_peer_config(&mut b, b_start).await;
        timeout(Duration::from_secs(20), async {
            while contact_label_map(b.node()).await["pending_removals"] != json!([])
                || b.node().status()["mailbox_client"]["labels"] != json!([])
            {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the start-up repair removed the blocked contact's label");
        let refused = b
            .node()
            .request(Request::MailboxAddLabel {
                label: None,
                contact: Some(a.id),
            })
            .await;
        assert!(!refused.ok && refused.error.unwrap().contains("blocked"));
        // After an unblock a fresh label (a different one) is issued.
        assert!(
            b.node()
                .request(Request::ContactUnblock { contact: a.id })
                .await
                .ok
        );
        let fresh = b
            .node()
            .request(Request::MailboxAddLabel {
                label: None,
                contact: Some(a.id),
            })
            .await;
        assert!(fresh.ok, "{:?}", fresh.error);
        let map = contact_label_map(b.node()).await;
        assert_ne!(map["contact_labels"][0]["label"], json!(first));
        // Leaving the mailbox drops the map and the pending list with the account.
        assert!(b.node().request(Request::MailboxLeave).await.ok);
        assert_eq!(
            contact_label_map(b.node()).await,
            json!({"contact_labels": [], "pending_removals": []})
        );
        b.stop().await;
        relay.stop().await;
    }

    /// D-18 review 6: the label checks that can fail run before the relay issues the label, and a
    /// block that lands while the relay is answering revokes the label at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_a_label_is_checked_before_the_relay_and_a_late_block_revokes_it() {
        let (mut relay, a, c, mut b) = (
            Peer::new("R"),
            Peer::new("A"),
            Peer::new("C"),
            Peer::new("B"),
        );
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let keys = vec![a.key, c.key];
        start_peer_config(&mut b, |cfg| cfg.contacts = keys.clone()).await;
        let invite = relay
            .node()
            .request(Request::MailboxInviteNew {
                max_labels: Some(8),
                ttl_ms: None,
                no_expiry: false,
                max_wait_ms: None,
                address: Some(relay_addr),
                note: None,
            })
            .await;
        let card = invite.result.unwrap()["card"].as_str().unwrap().to_owned();
        let first = Uuid::new_v4();
        assert!(
            b.node()
                .request(Request::MailboxRedeem {
                    card,
                    labels: vec![first],
                    contact_labels: vec![crate::ContactLabel {
                        contact: a.id,
                        label: first,
                    }],
                    identity: None,
                })
                .await
                .ok
        );
        // A label that already belongs to another contact is refused with the relay unreachable:
        // the refusal does not depend on the relay having answered.
        relay.stop().await;
        let other = b
            .node()
            .request(Request::MailboxAddLabel {
                label: Some(first),
                contact: Some(c.id),
            })
            .await;
        let error = other.error.unwrap_or_default();
        assert!(error.contains("belongs to another contact"), "{error}");
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        // The relay answers, then C is blocked before the map is written.
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *b.node().state.mailbox_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let late = Uuid::new_v4();
        let state = b.node().state.clone();
        let issuing = {
            let contact = c.id;
            tokio::spawn(async move { state.mailbox_add_label(Some(late), Some(contact)).await })
        };
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the relay issued the label");
        let blocked = b
            .node()
            .request(Request::ContactBlock { contact: c.id })
            .await;
        assert!(blocked.ok, "{:?}", blocked.error);
        assert!(blocked.result.unwrap().get("mailbox_label").is_none());
        release.notify_one();
        let error = issuing.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("blocked while their label"), "{error}");
        timeout(Duration::from_secs(20), async {
            loop {
                let map = contact_label_map(b.node()).await;
                let at_relay = b.node().request(Request::MailboxListLabels).await;
                if map["contact_labels"] == json!([{"contact": a.id, "label": first}])
                    && map["pending_removals"] == json!([])
                    && at_relay
                        .result
                        .is_some_and(|r| r["labels"] == json!([first]))
                {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the late label was revoked and removed at the relay");
        b.stop().await;
        relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_followup_an_android_map_is_imported_once_and_a_blocked_contacts_label_is_queued() {
        let (mut relay, a, c, mut b) = (
            Peer::new("R"),
            Peer::new("A"),
            Peer::new("C"),
            Peer::new("B"),
        );
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let keys = vec![a.key, c.key];
        let b_start = |cfg: &mut Config| cfg.contacts = keys.clone();
        start_peer_config(&mut b, b_start).await;
        let invite = relay
            .node()
            .request(Request::MailboxInviteNew {
                max_labels: Some(8),
                ttl_ms: None,
                no_expiry: false,
                max_wait_ms: None,
                address: Some(relay_addr),
                note: None,
            })
            .await;
        assert!(invite.ok, "{:?}", invite.error);
        let card = invite.result.unwrap()["card"].as_str().unwrap().to_owned();
        let (la, lc, stray) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        // The account has labels for A and C, but no map yet (as after an upgrade from Android's own map).
        assert!(
            b.node()
                .request(Request::MailboxRedeem {
                    card,
                    labels: vec![la, lc],
                    contact_labels: vec![],
                    identity: None,
                })
                .await
                .ok
        );
        assert_eq!(
            contact_label_map(b.node()).await["contact_labels"],
            json!([])
        );
        // C is blocked before the map arrives.
        assert!(
            b.node()
                .request(Request::ContactBlock { contact: c.id })
                .await
                .ok
        );
        let import = |labels: Vec<crate::ContactLabel>| {
            b.node()
                .request(Request::MailboxImportContactLabels { labels })
        };
        let first = import(vec![
            crate::ContactLabel {
                contact: a.id,
                label: la,
            },
            crate::ContactLabel {
                contact: c.id,
                label: lc,
            },
            // A label the relay account does not hold is skipped.
            crate::ContactLabel {
                contact: a.id,
                label: stray,
            },
        ])
        .await;
        assert!(first.ok, "{:?}", first.error);
        let first = first.result.unwrap();
        assert_eq!(first["imported"], 2);
        assert_eq!(first["skipped"], 1);
        assert_eq!(first["queued_removals"], 1);
        // The blocked contact's label is removed in the background.
        timeout(Duration::from_secs(20), async {
            while contact_label_map(b.node()).await["pending_removals"] != json!([]) {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        let map = contact_label_map(b.node()).await;
        assert_eq!(map["contact_labels"].as_array().unwrap().len(), 1);
        assert_eq!(map["contact_labels"][0]["contact"], json!(a.id));
        // Handing the same map again changes nothing for A (a second hand-over is harmless).
        let again = import(vec![crate::ContactLabel {
            contact: a.id,
            label: la,
        }])
        .await;
        assert!(again.ok);
        assert_eq!(contact_label_map(b.node()).await, map);
        b.stop().await;
        relay.stop().await;
    }

    /// D-18 review 9: a map that cannot be saved fails the import (so Android keeps its entries
    /// and tries again), and the same hand-over works once the store can be written.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_an_import_that_cannot_save_the_map_fails_and_can_be_repeated() {
        use std::os::unix::fs::PermissionsExt;
        let (mut relay, a, mut b) = (Peer::new("R"), Peer::new("A"), Peer::new("B"));
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let a_key = a.key;
        start_peer_config(&mut b, |cfg| cfg.contacts = vec![a_key]).await;
        let invite = relay
            .node()
            .request(Request::MailboxInviteNew {
                max_labels: Some(8),
                ttl_ms: None,
                no_expiry: false,
                max_wait_ms: None,
                address: Some(relay_addr),
                note: None,
            })
            .await;
        let card = invite.result.unwrap()["card"].as_str().unwrap().to_owned();
        let label = Uuid::new_v4();
        assert!(
            b.node()
                .request(Request::MailboxRedeem {
                    card,
                    labels: vec![label],
                    contact_labels: vec![],
                    identity: None,
                })
                .await
                .ok
        );
        let entries = vec![crate::ContactLabel {
            contact: a.id,
            label,
        }];
        // The state directory cannot be written: the map file cannot be replaced.
        let directory = b.dir.0.clone();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = b
            .node()
            .request(Request::MailboxImportContactLabels {
                labels: entries.clone(),
            })
            .await;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!failed.ok, "{:?}", failed.result);
        assert!(
            failed.error.unwrap().contains("could not be saved"),
            "the storage error is reported"
        );
        assert_eq!(
            contact_label_map(b.node()).await["contact_labels"],
            json!([])
        );
        // The same hand-over now works.
        let retried = b
            .node()
            .request(Request::MailboxImportContactLabels { labels: entries })
            .await;
        assert!(retried.ok, "{:?}", retried.error);
        assert_eq!(retried.result.unwrap()["imported"], 1);
        assert_eq!(
            contact_label_map(b.node()).await["contact_labels"][0]["label"],
            json!(label)
        );
        b.stop().await;
        relay.stop().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn e14_blocking_drops_mailbox_pickup_copies_without_receipt() {
        let (mut relay, mut a, mut b) = (Peer::new("R"), Peer::new("A"), Peer::new("B"));
        let relay_key = relay.key;
        let relay_addr = relay.addr;
        start_peer_config(&mut relay, |cfg| {
            cfg.public_relay = true;
            cfg.mailbox = Some(MailboxConfig {
                max_wait_ms: crate::DEFAULT_WAIT_MS,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            });
        })
        .await;

        let pickup_key_path = b.dir.0.join("pickup.key");
        let pickup_id = Identity::generate().unwrap();
        storage::save_identity(&pickup_key_path, &pickup_id).unwrap();
        let label = Uuid::new_v4();
        assert!(
            relay
                .node()
                .request(Request::RegisterMailbox {
                    label,
                    public_key: pickup_id.public_key(),
                })
                .await
                .ok
        );

        let a_ref = (a.id, a.key, a.addr);
        let b_ref = (b.id, b.key);
        // A has no direct route to B so delivery only goes via the mailbox; B has a route to A so
        // any receipt B issued would reach A.
        start_peer_config(&mut a, |cfg| {
            cfg.contacts = vec![b_ref.1];
        })
        .await;

        // Block A on B before enabling pickup, then restart B with pickup configured.
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
        })
        .await;
        assert!(
            b.node()
                .request(Request::ContactBlock { contact: a.id })
                .await
                .ok
        );
        b.stop().await;

        let relay_ref = MailboxRelay {
            address: Some(relay_addr),
            public_key: relay_key,
        };
        let m_plain = a
            .node()
            .request(Request::QueueMailbox {
                reply: None,
                to: b.id,
                message: "mailbox plain while blocked".into(),
                relay: relay_ref,
                label,
                ttl_ms: 120_000,
                channel: None,
            })
            .await;
        assert!(m_plain.ok, "{:?}", m_plain.error);
        let m_app = a
            .node()
            .request(Request::QueueMailbox {
                reply: None,
                to: b.id,
                message: "mailbox app while blocked".into(),
                relay: relay_ref,
                label,
                ttl_ms: 120_000,
                channel: Some("org.example.chat".parse().unwrap()),
            })
            .await;
        assert!(m_app.ok, "{:?}", m_app.error);

        wait_until_stored(&relay, 2).await;

        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
            cfg.pickup = Some(PickupConfig {
                relay: relay_ref,
                identity: pickup_key_path,
                labels: vec![label],
            });
        })
        .await;

        wait_counter(b.node(), "blocked_dropped", 2).await;
        timeout(Duration::from_secs(10), async {
            while relay.node().status()["mailbox"]["stored"] != 0 {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        // Give any spurious receipt or duplicate pickup a moment; counts must stay unchanged.
        sleep(Duration::from_millis(250)).await;
        let b_status = b.node().status();
        assert_eq!(b_status["blocked_dropped"], 2);
        assert_eq!(b_status["delivered_texts"], 0);
        assert_eq!(b_status["inbox"]["stored"], 0);
        let drop_events = b.events_named("blocked_text_dropped");
        assert_eq!(drop_events.len(), 2);
        assert!(
            drop_events
                .iter()
                .all(|e| e["details"]["source"] == json!(a.id))
        );
        assert_eq!(a.node().status()["receipts"], 0);
        let outbox = a.node().request(Request::Outbox).await.result.unwrap();
        assert!(
            outbox["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["state"] != "delivered"),
            "{outbox}"
        );

        b.stop().await;
        a.stop().await;
        relay.stop().await;
    }

    /// D-18: blocking cancels the contact's waiting messages, owner and app alike; other contacts'
    /// entries are untouched; unblocking does not bring them back; and a block made while the node
    /// was stopped is repaired at the next start.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_blocking_cancels_the_contacts_waiting_messages_and_unblock_does_not_revive_them() {
        let (mut a, b, c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
        let (b_key, c_key) = (b.key, c.key);
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key, c_key]).await;
        // The command must cancel the rows itself even when the worker cannot run.
        let release = a.pause_outbox_worker().await;
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let owner_b = queue_text(a.node(), b.id).await;
        let owner_c = queue_text(a.node(), c.id).await;
        let app_reply = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id, c.id],
                AppOperation::Queue {
                    to: b.id,
                    message: "app to b".into(),
                    lifetime_ms: Some(60_000),
                    hops: None,
                },
            )
            .await;
        assert!(app_reply.ok, "{:?}", app_reply.error);
        let app_b = app_reply.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_string();
        let state_of = |list: &Value, id: &str| outbox_entry(list, id)["state"].clone();

        let blocked = a
            .node()
            .request(Request::ContactBlock { contact: b.id })
            .await;
        assert!(blocked.ok, "{:?}", blocked.error);
        assert_eq!(blocked.result.unwrap()["cancelled_messages"], 2);
        assert_eq!(a.events_named("contact_outbox_cancelled").len(), 1);
        release.notify_one();
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(state_of(&list, &owner_b.to_string()), "cancelled");
        assert_eq!(state_of(&list, &app_b), "cancelled");
        assert_ne!(state_of(&list, &owner_c.to_string()), "cancelled");
        // Blocking again changes nothing.
        let again = a
            .node()
            .request(Request::ContactBlock { contact: b.id })
            .await;
        assert_eq!(again.result.unwrap()["cancelled_messages"], 0);

        // Unblocking does not bring them back.
        assert!(
            a.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        sleep(Duration::from_millis(1500)).await;
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(state_of(&list, &owner_b.to_string()), "cancelled");
        assert_eq!(state_of(&list, &app_b), "cancelled");

        // A block made while the node was stopped is repaired at the next start.
        a.stop().await;
        let mut blocks = crate::BlockList::open(&a.dir.0.join("control.sock"), a.id).unwrap();
        blocks.block(c.id).unwrap();
        drop(blocks);
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key, c_key]).await;
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(state_of(&list, &owner_c.to_string()), "cancelled");
        a.stop().await;
    }

    /// E-47: only the command that adds the block counts the cancellations, even when the
    /// worker and a second block command compete for the same rows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn d18_blocking_with_the_outbox_worker_running_still_cancels_and_never_revives() {
        let (mut a, b, c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
        let (b_key, c_key) = (b.key, c.key);
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key, c_key]).await;
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let owner_b = queue_text(a.node(), b.id).await;
        let owner_c = queue_text(a.node(), c.id).await;
        let app_reply = a
            .node()
            .request_for_app(
                chat,
                &[b.id, c.id],
                AppOperation::Queue {
                    to: b.id,
                    message: "app to b".into(),
                    lifetime_ms: Some(60_000),
                    hops: None,
                },
            )
            .await;
        assert!(app_reply.ok, "{:?}", app_reply.error);
        let app_b = app_reply.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_string();
        let state_of = |list: &Value, id: &str| outbox_entry(list, id)["state"].clone();

        // Stall route cleanup. Previously both commands published the block before this
        // lookup and the worker cancelled both rows while they waited, leaving neither
        // command able to count them. Leave a third runtime thread free for the worker.
        let state = a.node().state.clone();
        let (ready, held) = oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let route = tokio::task::spawn_blocking(move || {
            let _routes = state.mailbox_route_contacts.write().unwrap();
            ready.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(10)).unwrap();
        });
        held.await.unwrap();
        let block = || {
            let state = a.node().state.clone();
            let contact = b.id;
            tokio::spawn(async move { state.request(Request::ContactBlock { contact }).await })
        };
        let (one, two) = (block(), block());
        wait_for_outbox(a.node(), owner_b, "cancelled").await;
        release.send(()).unwrap();
        route.await.unwrap();
        let mut results = [one.await.unwrap(), two.await.unwrap()].map(|response| {
            assert!(response.ok, "{:?}", response.error);
            let reply = response.result.unwrap();
            (
                reply["added"].as_bool().unwrap(),
                reply["cancelled_messages"].as_u64().unwrap(),
            )
        });
        results.sort_unstable();
        assert_eq!(results, [(false, 0), (true, 2)]);
        let events = a.events_named("contact_outbox_cancelled");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["details"], json!({"contact": b.id, "count": 2}));
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(state_of(&list, &owner_b.to_string()), "cancelled");
        assert_eq!(state_of(&list, &app_b), "cancelled");
        assert_ne!(state_of(&list, &owner_c.to_string()), "cancelled");

        assert!(
            a.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        sleep(Duration::from_millis(1500)).await;
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(state_of(&list, &owner_b.to_string()), "cancelled");
        assert_eq!(state_of(&list, &app_b), "cancelled");
        assert_eq!(a.events_named("contact_outbox_cancelled").len(), 1);
        a.stop().await;
    }

    /// D-18: if the relay has not accepted the deposit the node attached within the fallback time,
    /// the deposit is dropped and direct delivery resumes; the entry is not dropped off again.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_an_unaccepted_deposit_is_given_up_and_direct_delivery_resumes() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let (a_ref, b_ref) = ((a.id, a.key, a.addr), (b.id, b.key, b.addr));
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_ref.1]).await;
        // A relay address nothing listens on: the deposit is never accepted.
        let dead = {
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            MailboxRelay {
                address: Some(port),
                public_key: Identity::generate().unwrap().public_key(),
            }
        };
        assert!(
            a.node()
                .request(Request::MailboxDropSet {
                    contact: b.id,
                    relay: dead,
                    label: Uuid::new_v4(),
                })
                .await
                .ok
        );
        {
            let mut outbox = a.node().state.outbox.lock().unwrap();
            outbox.set_give_up_tries(1);
            outbox.set_drop_off_fallback_ms(1500);
        }
        let id = queue_text(a.node(), b.id).await;
        timeout(Duration::from_secs(10), async {
            while a.events_named("mailbox_drop_off").is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the deposit was attached");
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert!(
            outbox_entry(&list, &id.to_string())
                .get("mailbox")
                .is_some()
        );
        timeout(Duration::from_secs(15), async {
            while a.events_named("mailbox_drop_off_abandoned").is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the unaccepted deposit was given up");
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert!(
            outbox_entry(&list, &id.to_string())
                .get("mailbox")
                .is_none()
        );
        assert_eq!(a.events_named("mailbox_drop_off").len(), 1);

        // B comes online and A learns the route: the message arrives directly.
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
        })
        .await;
        assert!(
            a.node()
                .request(Request::Route {
                    to: b.id,
                    via: b_ref.2,
                    expected_peer: None,
                })
                .await
                .ok
        );
        wait_for_outbox(a.node(), id, "delivered").await;
        assert_eq!(b.node().status()["delivered_texts"], 1);
        // Never dropped off a second time.
        assert_eq!(a.events_named("mailbox_drop_off").len(), 1);
        a.stop().await;
        b.stop().await;
    }

    /// D-18 review 1: a block that lands while a queued send waits to be saved must stop that
    /// send. The pause hook holds the send after its envelope was built and before the outbox save.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_a_block_that_lands_while_a_queued_send_is_waiting_to_be_saved_wins() {
        let (mut a, b) = (Peer::new("A"), Peer::new("B"));
        let b_key = b.key;
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key]).await;
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *a.node().state.queue_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let state = a.node().state.clone();
        let to = b.id;
        let queued = tokio::spawn(async move {
            state
                .queue_text(to, Payload::text("raced".into(), None, 0), 60_000, None)
                .await
        });
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the queued send reached the pause");
        // The block finishes its sweep (nothing to cancel yet) while the send waits.
        let blocked = a
            .node()
            .request(Request::ContactBlock { contact: b.id })
            .await;
        assert_eq!(blocked.result.unwrap()["cancelled_messages"], 0);
        release.notify_one();
        let error = queued.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("blocked"), "{error}");
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_eq!(list["entries"], json!([]), "nothing was saved: {list}");
        a.stop().await;
    }

    /// D-18 review 1: the worker never sends a message to a blocked contact; it cancels it.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_the_worker_cancels_instead_of_sending_to_a_blocked_contact() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let (a_ref, b_ref) = ((a.id, a.key, a.addr), (b.id, b.key, b.addr));
        start_peer_config(&mut b, |cfg| cfg.contacts = vec![a_ref.1]).await;
        start_peer_config(&mut a, |cfg| {
            cfg.contacts = vec![b_ref.1];
            cfg.routes = vec![Route {
                destination: b_ref.0,
                via: b_ref.2,
                expected_peer: None,
            }];
        })
        .await;
        // An entry that skipped the block's sweep: the block is set first, the entry saved after.
        a.node().state.blocks.lock().unwrap().block(b.id).unwrap();
        let state = a.node().state.clone();
        let packet = state
            .identity
            .seal(b.key, Payload::text("must not be sent".into(), None, 0))
            .unwrap();
        let id = packet.id;
        state
            .outbox
            .lock()
            .unwrap()
            .enqueue(packet, 60_000, outbox::now_ms().unwrap())
            .unwrap();
        state.outbox_wake.notify_one();
        wait_for_outbox(a.node(), id, "cancelled").await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(b.node().status()["delivered_texts"], 0);
        a.stop().await;
        b.stop().await;
    }

    /// D-18 review 5: a block that lands between an app's first grant check and its save answers
    /// as for a contact outside the grant, never "blocked".
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_an_app_is_never_told_a_contact_is_blocked() {
        let (mut a, b) = (Peer::new("A"), Peer::new("B"));
        start_manual_peer(&mut a, &[&b], Vec::new(), false, true).await;
        let state = a.node().state.clone();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let mut requested = state
            .apps()
            .unwrap()
            .lock()
            .unwrap()
            .request(chat.clone())
            .unwrap();
        let request_id: Uuid = serde_json::from_value(requested["request_id"].take()).unwrap();
        let pass: AppPass = serde_json::from_value(requested["pass"].take()).unwrap();
        let approved = a
            .node()
            .request(Request::AppApprove {
                request_id,
                contacts: vec![b.id],
            })
            .await;
        assert!(approved.ok, "{:?}", approved.error);
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *state.queue_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let queued = {
            let (state, to) = (state.clone(), b.id);
            tokio::spawn(async move { state.app_queue(pass, to, "raced".into(), None, None).await })
        };
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the app send passed its grant check");
        let blocked = a
            .node()
            .request(Request::ContactBlock { contact: b.id })
            .await;
        assert!(blocked.ok, "{:?}", blocked.error);
        release.notify_one();
        let error = queued.await.unwrap().unwrap_err().to_string();
        assert_eq!(error, "recipient is outside the app grant");
        // The owner still hears the real reason, and an app's immediate send maps the same way.
        let owner = state
            .queue_text(b.id, Payload::text("owner".into(), None, 0), 60_000, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(owner.contains("blocked"), "{owner}");
        let direct = State::hide_block_from_app(
            state
                .send_text(b.id, Payload::text("x".into(), None, 0), 3000)
                .await,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(direct, "recipient is outside the app grant");
        let other = State::hide_block_from_app(Err(anyhow!("timeout_ms must be 100..10000")))
            .unwrap_err()
            .to_string();
        assert_eq!(other, "timeout_ms must be 100..10000");

        // The in-process path (Android's provider reaches the node through it) maps the same way
        // when the block lands after its own grant check.
        assert!(
            a.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        *state.queue_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let granted = [b.id];
        let in_process = a.node().request_for_app(
            chat.clone(),
            &granted,
            AppOperation::Queue {
                to: b.id,
                message: "raced in process".into(),
                lifetime_ms: None,
                hops: None,
            },
        );
        let (response, ()) = tokio::join!(in_process, async {
            timeout(Duration::from_secs(10), arrived.notified())
                .await
                .expect("the in-process app send passed its grant check");
            let blocked = a
                .node()
                .request(Request::ContactBlock { contact: b.id })
                .await;
            assert!(blocked.ok, "{:?}", blocked.error);
            release.notify_one();
        });
        assert!(!response.ok);
        assert_eq!(
            response.error.as_deref(),
            Some("recipient is outside the app grant")
        );
        a.stop().await;
    }

    /// D-18 review 3: a block (or revoke) that cancels an entry while its mailbox deposit is being
    /// connected must stop the copy from being deposited.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_a_cancel_during_the_deposit_connection_drops_the_copy() {
        let (mut relay, mut a, b) = (Peer::new("R"), Peer::new("A"), Peer::new("B"));
        let relay_ref = MailboxRelay {
            address: Some(relay.addr),
            public_key: relay.key,
        };
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let b_key = b.key;
        let label = Uuid::new_v4();
        let pickup = Identity::generate().unwrap();
        assert!(
            relay
                .node()
                .request(Request::RegisterMailbox {
                    label,
                    public_key: pickup.public_key(),
                })
                .await
                .ok
        );
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key]).await;
        let (arrived, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *a.node().state.mailbox_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let queued = a
            .node()
            .request(Request::QueueMailbox {
                reply: None,
                to: b.id,
                message: "cancelled in the window".into(),
                relay: relay_ref,
                label,
                ttl_ms: 60_000,
                channel: None,
            })
            .await;
        assert!(queued.ok, "{:?}", queued.error);
        timeout(Duration::from_secs(10), arrived.notified())
            .await
            .expect("the deposit reached the pause (the entry is in flight)");
        let blocked = a
            .node()
            .request(Request::ContactBlock { contact: b.id })
            .await;
        assert_eq!(blocked.result.unwrap()["cancelled_messages"], 1);
        release.notify_one();
        sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            relay.node().status()["mailbox"]["stored"],
            0,
            "the cancelled copy was not deposited"
        );
        a.stop().await;
        relay.stop().await;
    }

    fn outbox_entry(list: &Value, id: &str) -> Value {
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == id)
            .unwrap_or_else(|| panic!("no outbox entry {id}: {list}"))
            .clone()
    }

    /// E-16 follow-up: a waiting owner or app message that cannot be delivered directly is left at
    /// the mailbox the contact gave us, by the node itself. Nothing happens for a blocked contact,
    /// a contact with no mailbox set, or a message with a single hop. Apps never see the relay or
    /// the label.
    #[tokio::test(flavor = "multi_thread")]
    async fn e16_followup_a_message_that_cannot_be_delivered_directly_is_left_at_the_contacts_mailbox()
     {
        let (mut relay, mut a, mut b, c) = (
            Peer::new("R"),
            Peer::new("A"),
            Peer::new("B"),
            Peer::new("C"),
        );
        let relay_ref = MailboxRelay {
            address: Some(relay.addr),
            public_key: relay.key,
        };
        start_peer_config(&mut relay, |cfg| {
            cfg.mailbox = Some(relay_mailbox_config());
            cfg.public_relay = true;
        })
        .await;
        let pickup_key_path = b.dir.0.join("pickup.key");
        let pickup_id = Identity::generate().unwrap();
        storage::save_identity(&pickup_key_path, &pickup_id).unwrap();
        let label = Uuid::new_v4();
        assert!(
            relay
                .node()
                .request(Request::RegisterMailbox {
                    label,
                    public_key: pickup_id.public_key(),
                })
                .await
                .ok
        );
        let (a_ref, b_ref, c_ref) = ((a.id, a.key, a.addr), (b.id, b.key), (c.id, c.key));
        // A knows B and C but has no route to either: direct delivery cannot work.
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_ref.1, c_ref.1]).await;
        let chat: AppChannel = "org.example.chat".parse().unwrap();

        // The mailbox is set per contact; a stranger, an unusable relay and a nil label are refused.
        let stranger = Identity::generate().unwrap().id();
        for bad in [
            Request::MailboxDropSet {
                contact: stranger,
                relay: relay_ref,
                label,
            },
            Request::MailboxDropSet {
                contact: b.id,
                relay: MailboxRelay {
                    address: None,
                    public_key: relay.key,
                },
                label,
            },
            Request::MailboxDropSet {
                contact: b.id,
                relay: relay_ref,
                label: Uuid::nil(),
            },
        ] {
            assert!(!a.node().request(bad).await.ok);
        }
        let set = a
            .node()
            .request(Request::MailboxDropSet {
                contact: b.id,
                relay: relay_ref,
                label,
            })
            .await;
        assert!(set.ok, "{:?}", set.error);
        assert_eq!(set.result.unwrap()["replaced"], false);

        // A message waiting for a contact who is then blocked is cancelled (D-18), never dropped
        // off, even once direct delivery counts as given up.
        let sentinel = queue_text(a.node(), b.id).await;
        // Wait for one failed direct try BEFORE the block: the worker now cancels an entry for a
        // blocked contact without trying it, so a block made right after the save could otherwise
        // cancel an entry that was never tried and make the give-up check below vacuous.
        timeout(Duration::from_secs(5), async {
            loop {
                let list = a.node().request(Request::Outbox).await.result.unwrap();
                if outbox_entry(&list, &sentinel.to_string())["attempts"]
                    .as_u64()
                    .unwrap()
                    >= 1
                {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            a.node()
                .request(Request::ContactBlock { contact: b.id })
                .await
                .ok
        );
        a.node().state.outbox.lock().unwrap().set_give_up_tries(1);
        sleep(Duration::from_millis(2500)).await;
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert!(
            list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e.get("mailbox").is_none()),
            "{list}"
        );
        assert_eq!(relay.node().status()["mailbox"]["stored"], 0);
        assert_eq!(
            outbox_entry(&list, &sentinel.to_string())["state"],
            "cancelled"
        );

        // Unblocked, new messages work again. The node leaves the owner message and the app
        // messages at B's mailbox. The one-hop message cannot use a mailbox, and C has no mailbox
        // set: both stay direct.
        assert!(
            a.node()
                .request(Request::ContactUnblock { contact: b.id })
                .await
                .ok
        );
        let owner_id = queue_text(a.node(), b.id).await;
        let to_c = queue_text(a.node(), c.id).await;
        let app = |hops: Option<u8>, message: &str| AppOperation::Queue {
            to: b.id,
            message: message.into(),
            lifetime_ms: Some(60_000),
            hops,
        };
        let app_reply = a
            .node()
            .request_for_app(chat.clone(), &[b.id], app(None, "app message"))
            .await;
        assert!(app_reply.ok, "{:?}", app_reply.error);
        let app_id = app_reply.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_string();
        let mut few_hops = Vec::new();
        for hops in [2, 3] {
            let reply = a
                .node()
                .request_for_app(chat.clone(), &[b.id], app(Some(hops), "fewer hops"))
                .await;
            assert!(reply.ok, "{:?}", reply.error);
            few_hops.push(
                reply.result.unwrap()["message_id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        }
        let one_hop = a
            .node()
            .request_for_app(chat.clone(), &[b.id], app(Some(1), "one hop only"))
            .await;
        assert!(one_hop.ok, "{:?}", one_hop.error);
        let one_hop_id = one_hop.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_string();

        // These are four serial deposits after direct delivery gives up.
        // Keep the ten-second no-progress check for each, with a thirty-second
        // ceiling for the whole batch on a loaded test host (D-51).
        timeout(Duration::from_secs(30), async {
            for count in 1..=4 {
                wait_until_stored(&relay, count).await;
            }
        })
        .await
        .expect("the relay should store all four copies");
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        for id in &few_hops {
            assert_eq!(outbox_entry(&list, id)["dropped_off"], true);
        }
        assert!(
            outbox_entry(&list, &owner_id.to_string())
                .get("mailbox")
                .is_some()
        );
        assert_eq!(outbox_entry(&list, &app_id)["dropped_off"], true);
        assert!(outbox_entry(&list, &one_hop_id).get("mailbox").is_none());
        assert!(
            outbox_entry(&list, &to_c.to_string())
                .get("mailbox")
                .is_none()
        );
        assert!(!a.events_named("mailbox_drop_off").is_empty());
        // The app sees neither the relay nor the label.
        let app_outbox = a
            .node()
            .request_for_app(chat.clone(), &[b.id], AppOperation::Outbox {})
            .await
            .result
            .unwrap()
            .to_string();
        assert!(app_outbox.contains(&app_id));
        for secret in [
            label.to_string(),
            relay.addr.to_string(),
            serde_json::to_string(&relay.key).unwrap().replace('"', ""),
            "mailbox".to_string(),
            "dropped_off".to_string(),
        ] {
            assert!(!app_outbox.contains(&secret), "{app_outbox}");
        }

        // B comes online, picks both up and answers with receipts.
        start_peer_config(&mut b, |cfg| {
            cfg.contacts = vec![a_ref.1];
            cfg.routes = vec![Route {
                destination: a_ref.0,
                via: a_ref.2,
                expected_peer: None,
            }];
            cfg.pickup = Some(PickupConfig {
                relay: relay_ref,
                identity: pickup_key_path,
                labels: vec![label],
            });
        })
        .await;
        wait_for_outbox(a.node(), owner_id, "delivered").await;
        wait_for_outbox(a.node(), app_id.parse().unwrap(), "delivered").await;
        // A mailbox copy with a smaller hop budget (2 and 3) is accepted, picked up and receipted.
        for id in &few_hops {
            wait_for_outbox(a.node(), id.parse().unwrap(), "delivered").await;
        }
        let inbox = b
            .node()
            .request(Request::Inbox {
                channel: Some(chat.clone()),
            })
            .await
            .result
            .unwrap();
        assert_eq!(inbox["entries"].as_array().unwrap().len(), 3, "{inbox}");
        assert_eq!(b.node().status()["delivered_texts"], 4);
        // Still waiting, never delivered: the entries that had no way to use a mailbox.
        let list = a.node().request(Request::Outbox).await.result.unwrap();
        assert_ne!(outbox_entry(&list, &one_hop_id)["state"], "delivered");
        assert_ne!(outbox_entry(&list, &to_c.to_string())["state"], "delivered");

        a.stop().await;
        b.stop().await;
        relay.stop().await;
    }

    /// The drop-off list is kept in the node's own file: it survives a restart, a second set
    /// replaces the first, and clearing forgets it.
    #[tokio::test(flavor = "multi_thread")]
    async fn e16_followup_the_drop_off_list_is_kept_replaced_and_cleared() {
        let (mut a, b) = (Peer::new("A"), Peer::new("B"));
        let b_key = b.key;
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key]).await;
        let relay = |port: u16| MailboxRelay {
            address: Some(format!("127.0.0.1:{port}").parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let set = |relay: MailboxRelay, label: Uuid| Request::MailboxDropSet {
            contact: b.id,
            relay,
            label,
        };
        assert_eq!(
            a.node()
                .request(set(relay(39001), first))
                .await
                .result
                .unwrap()["replaced"],
            false
        );
        let kept = relay(39002);
        assert_eq!(
            a.node().request(set(kept, second)).await.result.unwrap()["replaced"],
            true
        );
        a.stop().await;
        start_peer_config(&mut a, |cfg| cfg.contacts = vec![b_key]).await;
        let list = a
            .node()
            .request(Request::MailboxDrops { start: None })
            .await
            .result
            .unwrap();
        assert_eq!(list["drops"].as_array().unwrap().len(), 1);
        assert_eq!(list["drops"][0]["contact"], json!(b.id));
        assert_eq!(list["drops"][0]["label"], json!(second));
        assert_eq!(list["drops"][0]["relay"], json!(kept));
        let cleared = a
            .node()
            .request(Request::MailboxDropClear { contact: b.id })
            .await;
        assert_eq!(cleared.result.unwrap()["cleared"], true);
        let again = a
            .node()
            .request(Request::MailboxDropClear { contact: b.id })
            .await;
        assert_eq!(again.result.unwrap()["cleared"], false);
        assert_eq!(
            a.node()
                .request(Request::MailboxDrops { start: None })
                .await
                .result
                .unwrap()["drops"],
            json!([])
        );
        a.stop().await;
    }

    /// D-18 review 7: a full drop-off store (256 entries) does not fit one reply frame, so the list
    /// comes a page at a time and the pages together hold every entry once, in contact order.
    #[tokio::test(flavor = "multi_thread")]
    async fn d18_review_the_drop_list_is_paged_to_fit_the_reply_frame() {
        let mut a = Peer::new("A");
        start_peer_config(&mut a, |_| {}).await;
        // An entry is about 330 bytes, so 256 are about 84 KB against the 32 KiB frame. A page of
        // 64 is about 21 KB; a longest-possible IPv6 address would add about 32 bytes to each
        // entry (about 2 KB per page), still far below the frame.
        let address: std::net::SocketAddr = "127.0.0.1:65535".parse().unwrap();
        let mut expected = Vec::new();
        {
            let mut drops = a.node().state.drops.lock().unwrap();
            for _ in 0..MAX_CONTACTS {
                let target = mailbox::drops::DropTarget {
                    contact: Identity::generate().unwrap().id(),
                    relay: MailboxRelay {
                        address: Some(address),
                        public_key: Identity::generate().unwrap().public_key(),
                    },
                    label: Uuid::new_v4(),
                };
                drops.set(target).unwrap();
                expected.push(target.contact);
            }
        }
        expected.sort();
        // Unpaged, the list would not fit a frame: the failure the paging prevents.
        let everything: Vec<_> = a
            .node()
            .state
            .drops
            .lock()
            .unwrap()
            .list()
            .into_iter()
            .map(|t| json!({"contact": t.contact, "relay": t.relay, "label": t.label}))
            .collect();
        let unpaged = serde_json::to_vec(&Response::success(json!({"drops": everything}))).unwrap();
        assert!(
            unpaged.len() > crate::wire::MAX_FRAME_BYTES,
            "{}",
            unpaged.len()
        );
        let (mut seen, mut start, mut pages) = (Vec::new(), None, 0);
        loop {
            let reply = a.node().request(Request::MailboxDrops { start }).await;
            assert!(reply.ok, "{:?}", reply.error);
            let frame = serde_json::to_vec(&reply).unwrap();
            assert!(
                frame.len() <= crate::wire::MAX_FRAME_BYTES,
                "{}",
                frame.len()
            );
            let result = reply.result.unwrap();
            for entry in result["drops"].as_array().unwrap() {
                seen.push(
                    entry["contact"]
                        .as_str()
                        .unwrap()
                        .parse::<NodeId>()
                        .unwrap(),
                );
            }
            pages += 1;
            match result["next"].as_str() {
                Some(next) => start = Some(next.parse::<NodeId>().unwrap()),
                None => break,
            }
        }
        assert_eq!(pages, MAX_CONTACTS / DROPS_PAGE);
        assert_eq!(seen, expected);
        // A start in the middle begins there.
        let middle = a
            .node()
            .request(Request::MailboxDrops {
                start: Some(expected[200]),
            })
            .await
            .result
            .unwrap();
        assert_eq!(middle["drops"].as_array().unwrap().len(), 56);
        assert_eq!(middle["drops"][0]["contact"], json!(expected[200]));
        assert!(middle["next"].is_null());
        a.stop().await;
    }

    async fn wait_until_stored(relay: &Peer, count: u64) {
        timeout(Duration::from_secs(10), async {
            while relay.node().status()["mailbox"]["stored"].as_u64().unwrap() < count {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "waiting for {count} mailbox copies; relay stored {}",
                relay.node().status()["mailbox"]["stored"]
            )
        });
    }

    /// E-22 and D-14: a mailbox left unused past the idle period while the relay was off is kept
    /// for the 7-day grace after the relay starts, so its owner can check in; once the grace ends,
    /// the timer removes it, reports and counts the removal and drops its route contact, and a
    /// mailbox used recently is kept.
    #[tokio::test]
    async fn a_relay_keeps_a_mailbox_idle_while_it_was_off_until_the_start_grace_ends() {
        let directory = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
        storage::private_directory(&directory.0).unwrap();
        let identity = directory.0.join("identity.json");
        storage::save_identity(&identity, &Identity::generate().unwrap()).unwrap();
        let config = || Config {
            name: "relay".into(),
            identity: identity.clone(),
            control_socket: directory.0.join("control.sock"),
            listen: default_listen(),
            relay: true,
            contacts: Vec::new(),
            routes: Vec::new(),
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: Some(MailboxConfig {
                max_wait_ms: crate::DEFAULT_WAIT_MS,
                trusted_wall_clock: true,
                idle_removal_ms: crate::DEFAULT_IDLE_REMOVAL_MS,
            }),
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let idle = Identity::generate().unwrap().public_key();
        let kept = Identity::generate().unwrap().public_key();
        let node = Node::start(config(), Arc::new(|_| {})).await.unwrap();
        for key in [idle, kept] {
            let response = node
                .request(Request::RegisterMailbox {
                    label: Uuid::new_v4(),
                    public_key: key,
                })
                .await;
            assert!(response.ok, "{:?}", response.error);
        }
        node.shutdown().await.unwrap();

        // While the relay is off, its file is changed so the first mailbox was last used just
        // over the idle period ago.
        let path = directory.0.join("control.sock.mailbox.json");
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let aged = outbox::now_ms().unwrap() - crate::DEFAULT_IDLE_REMOVAL_MS - 60_000;
        let idle_name = serde_json::to_value(idle).unwrap();
        raw["mailboxes"][idle_name.as_str().unwrap()]["last_use_ms"] = json!(aged);
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let node = Node::start(config(), Arc::new(move |v| sink.lock().unwrap().push(v)))
            .await
            .unwrap();
        let removed = |events: &Arc<Mutex<Vec<Value>>>| -> Vec<Value> {
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e["event"] == "mailbox_account_idle_removed")
                .cloned()
                .collect()
        };
        // More than one reap tick inside the grace: nothing is removed.
        sleep(Duration::from_millis(5_500)).await;
        assert!(removed(&events).is_empty(), "{:?}", removed(&events));
        let grace = crate::IDLE_REMOVAL_START_GRACE_MS;
        let starts_in = node.status()["mailbox"]["idle_removal_starts_in_ms"]
            .as_u64()
            .unwrap();
        assert!((grace - 60_000..=grace).contains(&starts_in), "{starts_in}");
        let listed = node.request(Request::MailboxAccountsList).await;
        let accounts = listed.result.unwrap()["accounts"].clone();
        assert_eq!(accounts.as_array().unwrap().len(), 2);
        let waiting = accounts
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["public_key"] == json!(idle))
            .unwrap();
        assert!(waiting["idle_ms"].as_u64().unwrap() > crate::DEFAULT_IDLE_REMOVAL_MS);
        let removes_in = waiting["removes_in_ms"].as_u64().unwrap();
        assert!(
            (grace - 60_000..=grace).contains(&removes_in),
            "{removes_in}"
        );
        let routes = node.state.mailbox_route_contacts.read().unwrap().clone();
        assert!(routes.contains(&idle.node_id()) && routes.contains(&kept.node_id()));

        // As if the relay had now run 7 days: the next tick removes the idle mailbox.
        node.state
            .mailbox
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .end_idle_grace_for_test();
        timeout(Duration::from_secs(20), async {
            while removed(&events).is_empty() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no idle removal: {}", node.status()));
        let details = &removed(&events)[0]["details"];
        assert_eq!(details["node_id"], json!(idle.node_id()));
        assert_eq!(details["labels_removed"], 1);
        assert_eq!(details["records_removed"], 0);
        assert!(details["idle_ms"].as_u64().unwrap() >= crate::DEFAULT_IDLE_REMOVAL_MS + 60_000);
        assert_eq!(node.status()["mailbox"]["idle_removed"], 1);

        let listed = node.request(Request::MailboxAccountsList).await;
        let accounts = listed.result.unwrap()["accounts"].clone();
        assert_eq!(accounts.as_array().unwrap().len(), 1);
        assert_eq!(accounts[0]["public_key"], json!(kept));
        assert!(accounts[0]["idle_ms"].as_u64().unwrap() < 60 * 60 * 1000);
        assert!(accounts[0]["removes_in_ms"].as_u64().is_some());
        let routes = node.state.mailbox_route_contacts.read().unwrap().clone();
        assert!(!routes.contains(&idle.node_id()) && routes.contains(&kept.node_id()));
        sleep(Duration::from_millis(5_500)).await;
        assert_eq!(removed(&events).len(), 1);
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn queued_message_survives_restart_and_a_changed_manual_route() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let id = queue_text(&node, peer.id()).await;
        let owner_key = node.state.identity.public_key();
        let persisted = Outbox::path_for(&directory.0.join("control.sock")).unwrap();
        assert!(
            !fs::read_to_string(&persisted)
                .unwrap()
                .contains("durable private")
        );
        node.shutdown().await.unwrap();
        let stale =
            std::os::unix::net::UnixListener::bind(directory.0.join("control.sock")).unwrap();
        fs::set_permissions(
            directory.0.join("control.sock"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        drop(stale);
        let restarted = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        let recipient = TestDirectory(PathBuf::from(format!(
            "/tmp/pw-recipient-{}",
            Uuid::new_v4()
        )));
        storage::private_directory(&recipient.0).unwrap();
        storage::save_identity(&recipient.0.join("identity.json"), &peer).unwrap();
        let receiving = Node::start(
            Config {
                name: "recipient".into(),
                identity: recipient.0.join("identity.json"),
                control_socket: recipient.0.join("control.sock"),
                listen: default_listen(),
                relay: false,
                contacts: vec![owner_key],
                routes: vec![Route {
                    destination: owner_key.node_id(),
                    via: restarted.state.listen,
                    expected_peer: None,
                }],
                links: Vec::new(),
                discovery: false,
                powered: true,
                mailbox: None,
                pickup: None,
                mailbox_route: None,
                mailbox_route_contacts: Vec::new(),
                feeds: None,
                forward_secrecy: false,
                strict_contacts: Vec::new(),

                public_relay: false,
                adapter_socket: None,
                nearby: false,
            },
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        assert!(
            restarted
                .request(Request::Route {
                    to: peer.id(),
                    via: receiving.state.listen,
                    expected_peer: None,
                })
                .await
                .ok
        );
        // 30 s, as in `wait_for_outbox_30`: this test measures restart and
        // persistence, not scheduling, and must not end while a recovery is
        // still under way on a loaded machine (E-115). The state waited for
        // is the same. (If a stranger has taken the freed old port, the
        // changed route above wakes the message instead of letting it wait
        // out the receipt pause on the old route.)
        wait_for_outbox_30(&restarted, id, "delivered").await;
        assert_eq!(receiving.status()["delivered_texts"], 1);
        wait_counter(&restarted, "receipts", 1).await;
        assert_eq!(restarted.status()["receipts"], 1);
        restarted.shutdown().await.unwrap();
        let again = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        wait_for_outbox(&again, id, "delivered").await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!(receiving.status()["delivered_texts"], 1);
        again.shutdown().await.unwrap();
        receiving.shutdown().await.unwrap();
    }

    // E-115: hold the old route's port with a stranger after the first node's
    // refused try, restart (the try now reaches the stranger and stays
    // `in_flight`), then change the route. The changed route must wake the
    // message at once: a receipt query on the new route, then a redelivery
    // after the usual 1 s recovery pause — not the full 10 s receipt wait
    // for a route that has just been abandoned.
    async fn stranger_holding_old_route(rubbish: bool) {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let id = queue_text(&node, peer.id()).await;
        timeout(Duration::from_secs(10), async {
            loop {
                let list = node.state.outbox.lock().unwrap().list();
                let entry = &list["entries"][0];
                if entry["attempts"].as_u64().unwrap_or(0) >= 1 && entry["state"] == "queued" {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        node.shutdown().await.unwrap();
        let listener = TcpListener::bind(via).await.unwrap();
        let stranger = tokio::spawn(async move {
            let _ = rubbish;
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(link) =
                    ProtectedStream::accept_responder(stream, LinkAuthConfig::anonymous(None)).await
                {
                    held.push(link);
                }
            }
        });
        let restarted = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        wait_for_outbox(&restarted, id, "in_flight").await;
        let owner_key = restarted.state.identity.public_key();
        let recipient = TestDirectory(PathBuf::from(format!(
            "/tmp/pw-recipient-{}",
            Uuid::new_v4()
        )));
        storage::private_directory(&recipient.0).unwrap();
        storage::save_identity(&recipient.0.join("identity.json"), &peer).unwrap();
        let receiving = Node::start(
            Config {
                name: "recipient".into(),
                identity: recipient.0.join("identity.json"),
                control_socket: recipient.0.join("control.sock"),
                listen: default_listen(),
                relay: false,
                contacts: vec![owner_key],
                routes: vec![Route {
                    destination: owner_key.node_id(),
                    via: restarted.state.listen,
                    expected_peer: None,
                }],
                links: Vec::new(),
                discovery: false,
                powered: true,
                mailbox: None,
                pickup: None,
                mailbox_route: None,
                mailbox_route_contacts: Vec::new(),
                feeds: None,
                nearby: false,
                forward_secrecy: false,
                strict_contacts: Vec::new(),

                public_relay: false,
                adapter_socket: None,
            },
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        assert_eq!(
            restarted.state.outbox.lock().unwrap().list()["entries"][0]["state"],
            "in_flight",
            "the try to the stranger must still be waiting for its receipt"
        );
        assert!(
            restarted
                .request(Request::Route {
                    to: peer.id(),
                    via: receiving.state.listen,
                    expected_peer: None,
                })
                .await
                .ok
        );
        // Without the wake this takes ~11 s (the 10 s receipt wait from the
        // try, then the 1 s recovery pause), past the bound below.
        wait_for_outbox_within(&restarted, id, "delivered", Duration::from_secs(5)).await;
        assert_eq!(receiving.status()["delivered_texts"], 1);
        restarted.shutdown().await.unwrap();
        receiving.shutdown().await.unwrap();
        stranger.abort();
    }

    #[tokio::test]
    async fn a_silent_stranger_on_the_old_route_does_not_delay_a_changed_route() {
        stranger_holding_old_route(false).await;
    }

    #[tokio::test]
    async fn a_rubbish_answering_stranger_on_the_old_route_does_not_delay_a_changed_route() {
        stranger_holding_old_route(true).await;
    }

    #[tokio::test]
    async fn cancelled_queue_entry_never_reaches_a_later_listener() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (_directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let id = queue_text(&node, peer.id()).await;
        assert!(node.request(Request::Cancel { message_id: id }).await.ok);
        let listener = TcpListener::bind(via).await.unwrap();
        assert!(
            timeout(Duration::from_millis(1200), listener.accept())
                .await
                .is_err()
        );
        wait_for_outbox(&node, id, "cancelled").await;
        assert!(node.request(Request::Forget { message_id: id }).await.ok);
        assert!(
            node.state.outbox.lock().unwrap().list()["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn late_receipt_after_restart_prevents_redelivery_and_is_persisted() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let id = queue_text(&node, peer.id()).await;
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let packet: Envelope = test_recv_json_timeout(&mut stream, IO_TIMEOUT).await;
        assert_eq!(packet.id, id);
        assert!(peer.open(node.state.identity.public_key(), &packet).is_ok());
        wait_for_outbox(&node, id, "in_flight").await;
        let owner_key = node.state.identity.public_key();
        node.shutdown().await.unwrap();
        let restarted = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        wait_for_outbox(&restarted, id, "unconfirmed").await;
        let mut query_stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let query: Envelope = test_recv_json_timeout(&mut query_stream, IO_TIMEOUT).await;
        assert_ne!(query.id, id);
        assert_eq!(
            peer.open(owner_key, &query).unwrap(),
            Payload::ReceiptRequest { message_id: id }
        );
        let receipt = peer
            .seal(owner_key, Payload::Receipt { message_id: id })
            .unwrap();
        let mut incoming = test_protected_connect(restarted.state.listen).await;
        test_send_json(&mut incoming, &receipt).await;
        wait_for_outbox(&restarted, id, "delivered").await;
        wait_counter(&restarted, "receipts", 1).await;
        assert_eq!(restarted.status()["receipts"], 1);
        assert_eq!(
            restarted.state.outbox.lock().unwrap().list()["entries"][0]["redeliveries"],
            0
        );
        restarted.shutdown().await.unwrap();
        let history = Outbox::open(
            Outbox::path_for(&directory.0.join("control.sock")).unwrap(),
            owner_key.node_id(),
            outbox::now_ms().unwrap(),
        )
        .unwrap();
        assert_eq!(history.list()["entries"][0]["state"], "delivered");
    }

    #[tokio::test]
    async fn unanswered_receipt_query_leads_to_a_fresh_redelivery_envelope() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let id = queue_text(&node, peer.id()).await;
        let mut original_stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let original: Envelope = test_recv_json_timeout(&mut original_stream, IO_TIMEOUT).await;
        assert_eq!(original.id, id);
        wait_for_outbox(&node, id, "in_flight").await;
        let owner_key = node.state.identity.public_key();
        node.shutdown().await.unwrap();
        let restarted = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        wait_for_outbox(&restarted, id, "unconfirmed").await;
        let mut query_stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let query: Envelope = test_recv_json_timeout(&mut query_stream, IO_TIMEOUT).await;
        assert_eq!(
            peer.open(owner_key, &query).unwrap(),
            Payload::ReceiptRequest { message_id: id }
        );
        let retry: Envelope = test_recv_json_timeout(&mut query_stream, IO_TIMEOUT).await;
        assert_ne!(retry.id, id);
        let Payload::Redelivery { packet } = peer.open(owner_key, &retry).unwrap() else {
            panic!("wrong payload")
        };
        assert_eq!(packet.id, original.id);
        assert_eq!(packet.source, original.source);
        assert_eq!(packet.destination, original.destination);
        assert_eq!(packet.nonce, original.nonce);
        assert_eq!(packet.ciphertext, original.ciphertext);
        assert_eq!(packet.remaining_hops, pathweft_core::DEFAULT_HOPS);
        let receipt = peer
            .seal(owner_key, Payload::Receipt { message_id: id })
            .unwrap();
        let mut incoming = test_protected_connect(restarted.state.listen).await;
        test_send_json(&mut incoming, &receipt).await;
        wait_for_outbox(&restarted, id, "delivered").await;
        let entry = restarted.state.outbox.lock().unwrap().list()["entries"][0].clone();
        assert_eq!(entry["receipt_queries"], 1);
        assert_eq!(entry["redeliveries"], 1);
        assert_eq!(entry["attempts"], 1);
        restarted.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn redelivery_requires_matching_endpoints_and_authenticated_text() {
        let peer = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) =
            test_node(peer.public_key(), reservation.local_addr().unwrap()).await;
        drop(reservation);
        let wrong_recipient = peer
            .seal(
                other.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "must not enter the inbox".into(),
                },
            )
            .unwrap();
        let outer = peer
            .seal(
                node.state.identity.public_key(),
                Payload::Redelivery {
                    packet: wrong_recipient,
                },
            )
            .unwrap();
        assert!(node.state.received(outer).await.is_err());
        let receipt = peer
            .seal(
                node.state.identity.public_key(),
                Payload::Receipt {
                    message_id: Uuid::new_v4(),
                },
            )
            .unwrap();
        let outer = peer
            .seal(
                node.state.identity.public_key(),
                Payload::Redelivery { packet: receipt },
            )
            .unwrap();
        assert!(node.state.received(outer).await.is_err());
        assert_eq!(node.state.inbox.lock().unwrap().summary()["stored"], 0);
        assert_eq!(node.state.status()["delivered_texts"], 0);
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn second_node_cannot_touch_the_active_socket_or_outbox() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) =
            test_node(peer.public_key(), reservation.local_addr().unwrap()).await;
        drop(reservation);
        let id = queue_text(&node, peer.id()).await;
        assert!(node.request(Request::Cancel { message_id: id }).await.ok);
        let control = directory.0.join("control.sock");
        let inode = fs::symlink_metadata(&control).unwrap().ino();
        let persisted = Outbox::path_for(&control).unwrap();
        let bytes = fs::read(&persisted).unwrap();
        assert!(
            Node::start(
                Config::read(&directory.0.join("config.json")).unwrap(),
                Arc::new(|_| {})
            )
            .await
            .is_err()
        );
        assert_eq!(fs::symlink_metadata(&control).unwrap().ino(), inode);
        assert_eq!(fs::read(&persisted).unwrap(), bytes);
        assert!(node.request(Request::Status).await.ok);
        node.shutdown().await.unwrap();
    }

    async fn wait_for_connect_retry(node: &Node) {
        timeout(IO_TIMEOUT, async {
            while node.state.counters.connect_retries.load(Ordering::Relaxed) == 0 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("an unavailable next hop should be retried");
    }

    #[tokio::test]
    async fn send_recovers_when_next_hop_returns_and_requires_authenticated_receipt() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (_directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let state = node.state.clone();
        let to = peer.id();
        let message = "🌍".repeat(128); // Maximum 512 UTF-8 bytes.
        let expected = message.clone();
        let sending = tokio::spawn(async move {
            state
                .send_text(
                    to,
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: message,
                    },
                    2000,
                )
                .await
        });
        wait_for_connect_retry(&node).await;
        let listener = TcpListener::bind(via).await.unwrap();
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let packet: Envelope = test_recv_json_timeout(&mut stream, IO_TIMEOUT).await;
        assert_eq!(
            peer.open(node.state.identity.public_key(), &packet)
                .unwrap(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: expected
            }
        );
        assert!(!sending.is_finished(), "a successful write is not delivery");
        let receipt = peer
            .seal(
                node.state.identity.public_key(),
                Payload::Receipt {
                    message_id: packet.id,
                },
            )
            .unwrap();
        let mut incoming = test_protected_connect(node.state.listen).await;
        test_send_json(&mut incoming, &receipt).await;
        let result = sending.await.unwrap().unwrap();
        assert_eq!(result["status"], "delivered");
        assert_eq!(result["message_id"], packet.id.to_string());
        assert_eq!(result["receipt_id"], receipt.id.to_string());
        assert_eq!(node.status()["pending"], 0);
        wait_counter(&node, "receipts", 1).await;
        assert_eq!(node.status()["receipts"], 1);
        assert!(
            timeout(CONNECT_RETRY_DELAY * 2, listener.accept())
                .await
                .is_err()
        );
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn connection_retry_expires_with_the_send_and_never_sends_later() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (_directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let started = Instant::now();
        assert!(
            node.state
                .send_text(
                    peer.id(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "expire".into()
                    },
                    350
                )
                .await
                .is_err()
        );
        assert!(started.elapsed() >= CONNECT_RETRY_DELAY);
        assert!(started.elapsed() < IO_TIMEOUT);
        assert_eq!(node.status()["pending"], 0);
        let retries = node.status()["connect_retries"].clone();
        assert!(retries.as_u64().unwrap() > 0);
        let listener = TcpListener::bind(via).await.unwrap();
        assert!(
            timeout(CONNECT_RETRY_DELAY * 2, listener.accept())
                .await
                .is_err()
        );
        assert_eq!(node.status()["connect_retries"], retries);
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_while_connecting_releases_pending_and_stops_retries() {
        let peer = Identity::generate().unwrap();
        let reservation = TcpListener::bind(default_listen()).await.unwrap();
        let via = reservation.local_addr().unwrap();
        let (_directory, node) = test_node(peer.public_key(), via).await;
        drop(reservation);
        let state = node.state.clone();
        let sending = tokio::spawn(async move {
            state
                .send_text(
                    peer.id(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "cancel".into(),
                    },
                    2000,
                )
                .await
        });
        wait_for_connect_retry(&node).await;
        sending.abort();
        assert!(sending.await.unwrap_err().is_cancelled());
        assert_eq!(node.status()["pending"], 0);
        let retries = node.status()["connect_retries"].clone();
        let listener = TcpListener::bind(via).await.unwrap();
        assert!(
            timeout(CONNECT_RETRY_DELAY * 2, listener.accept())
                .await
                .is_err()
        );
        assert_eq!(node.status()["connect_retries"], retries);
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn missing_receipt_does_not_resend_after_a_successful_write() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let state = node.state.clone();
        let sending = tokio::spawn(async move {
            state
                .send_text(
                    peer.id(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "once".into(),
                    },
                    350,
                )
                .await
        });
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let _: Envelope = test_recv_json_timeout(&mut stream, IO_TIMEOUT).await;
        assert!(sending.await.unwrap().is_err());
        assert_eq!(node.status()["pending"], 0);
        assert_eq!(node.status()["receipts"], 0);
        assert_eq!(node.status()["connect_retries"], 0);
        assert!(
            timeout(CONNECT_RETRY_DELAY * 2, listener.accept())
                .await
                .is_err()
        );
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_send_releases_its_pending_entry() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (_directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let state = node.state.clone();
        let sending = tokio::spawn(async move {
            state
                .send_text(
                    peer.id(),
                    Payload::Text {
                        sent_at_ms: 0,
                        reply: None,
                        text: "cancel me".into(),
                    },
                    10_000,
                )
                .await
        });
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let _: Envelope = test_recv_json_timeout(&mut stream, IO_TIMEOUT).await;
        assert_eq!(node.status()["pending"], 1);
        sending.abort();
        assert!(sending.await.unwrap_err().is_cancelled());
        assert_eq!(node.status()["pending"], 0);
        node.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn full_control_send_pool_still_accepts_network_receipts() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let mut clients = JoinSet::new();
        for _ in 0..MAX_CONTROL_HANDLERS {
            let socket = directory.0.join("control.sock");
            let to = peer.id();
            clients.spawn(async move {
                let mut stream = UnixStream::connect(socket).await.unwrap();
                wire::write(
                    &mut stream,
                    &Request::Send {
                        reply: None,
                        channel: None,
                        to,
                        message: "concurrent delivery".into(),
                        timeout_ms: 10_000,
                    },
                )
                .await
                .unwrap();
                wire::read::<Response, _>(&mut stream).await.unwrap()
            });
        }
        // Hold every receipt until all control sends are waiting for delivery.
        // One persistent Protected Link to the same next hop carries every send.
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let mut packets = Vec::new();
        for _ in 0..MAX_CONTROL_HANDLERS {
            packets.push(test_recv_json_timeout::<Envelope>(&mut stream, IO_TIMEOUT).await);
        }
        assert_eq!(node.status()["pending"], MAX_CONTROL_HANDLERS);
        for packet in packets {
            let receipt = peer
                .seal(
                    node.state.identity.public_key(),
                    Payload::Receipt {
                        message_id: packet.id,
                    },
                )
                .unwrap();
            let mut stream = test_protected_connect(node.state.listen).await;
            test_send_json(&mut stream, &receipt).await;
        }
        timeout(Duration::from_secs(4), async {
            while let Some(reply) = clients.join_next().await {
                let reply = reply.unwrap();
                assert!(reply.ok, "{:?}", reply.error);
            }
        })
        .await
        .expect("receipts must complete even when every control slot is busy");
        assert_eq!(node.status()["pending"], 0);
        wait_counter(&node, "receipts", MAX_CONTROL_HANDLERS as u64).await;
        assert_eq!(node.status()["receipts"], MAX_CONTROL_HANDLERS);
        node.shutdown().await.unwrap();
        assert!(!directory.0.join("control.sock").exists());
    }

    #[tokio::test]
    async fn shutdown_cancels_in_flight_sends_and_removes_control_socket() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let mut control = UnixStream::connect(directory.0.join("control.sock"))
            .await
            .unwrap();
        wire::write(
            &mut control,
            &Request::Send {
                reply: None,
                channel: None,
                to: peer.id(),
                message: "stop while pending".into(),
                timeout_ms: 10_000,
            },
        )
        .await
        .unwrap();
        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let _: Envelope = test_recv_json(&mut stream).await;
        let state = node.state.clone();
        timeout(IO_TIMEOUT, node.shutdown()).await.unwrap().unwrap();
        assert!(wire::read::<Response, _>(&mut control).await.is_err());
        assert!(state.pending.lock().unwrap().is_empty());
        assert!(!directory.0.join("control.sock").exists());
    }

    /// S-21 through the node's receive path: contact B delivers its own text under the envelope
    /// id of contact A's message first; A's message is still stored, and the owner names the
    /// sender to read either.
    #[tokio::test]
    async fn one_contact_reusing_another_contacts_message_id_does_not_block_it() {
        let victim = Identity::generate().unwrap();
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let directory =
            TestDirectory(std::env::temp_dir().join(format!("pw-shared-id-{}", Uuid::new_v4())));
        // The node saves its state beside the control socket while it starts.
        storage::private_directory(&directory.0).unwrap();
        let config = Config {
            name: "V".into(),
            identity: "v".into(),
            control_socket: directory.0.join("v.sock"),
            listen: default_listen(),
            relay: false,
            contacts: vec![a.public_key(), b.public_key()],
            routes: vec![],
            links: vec![],
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let outbox = Outbox::open(
            directory.0.join("outbox.json"),
            victim.id(),
            outbox::now_ms().unwrap(),
        )
        .unwrap();
        let inbox = Inbox::open(directory.0.join("inbox.json"), &victim).unwrap();
        let victim_key = victim.public_key();
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let seen = events.clone();
        let state = State::new(
            &config,
            victim,
            default_listen(),
            Arc::new(move |event| seen.lock().unwrap().push(event)),
            outbox,
            inbox,
            mailbox::routed::Network::new().0,
        )
        .unwrap();
        let text = |text: &str| Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: text.into(),
        };
        let genuine = a.seal(victim_key, text("from A")).unwrap();
        let decoy = b
            .seal_with_id(victim_key, text("from B"), genuine.id)
            .unwrap();
        // The receipts have no route here; only what was stored matters.
        let _ = state.received(decoy).await;
        let _ = state.received(genuine.clone()).await;
        let received = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == "text_received")
            .count();
        assert_eq!(received, 2, "both texts were accepted");
        let read = |source: Option<NodeId>| {
            state.inbox.lock().unwrap().read(
                genuine.id,
                source,
                &state.identity,
                Scope::Owner(None),
            )
        };
        assert!(read(None).is_err(), "the id alone is ambiguous");
        assert_eq!(read(Some(a.id())).unwrap()["text"], "from A");
        assert_eq!(read(Some(b.id())).unwrap()["text"], "from B");
    }

    /// S-21: every request form that reads or forgets an inbox message takes an optional `source`
    /// and still refuses unknown fields.
    #[test]
    fn inbox_requests_take_an_optional_source() {
        let (id, source) = (Uuid::new_v4(), Identity::generate().unwrap().id());
        let pass = "ab".repeat(32);
        for command in ["inbox_read", "inbox_forget"] {
            let named = json!({"command": command, "message_id": id, "source": source});
            let bare = json!({"command": command, "message_id": id});
            let owner = |value: Value| serde_json::from_value::<Request>(value).unwrap();
            let request_source = |request: Request| match request {
                Request::InboxRead { source, .. } | Request::InboxForget { source, .. } => source,
                _ => panic!("not an inbox request"),
            };
            assert_eq!(request_source(owner(named.clone())), Some(source));
            assert_eq!(request_source(owner(bare.clone())), None);
            let app_source = |request: AppRequest| match request {
                AppRequest::InboxRead { source, .. } | AppRequest::InboxForget { source, .. } => {
                    source
                }
                _ => panic!("not an inbox request"),
            };
            let with_pass = |mut value: Value| {
                value["pass"] = json!(pass);
                serde_json::from_value::<AppRequest>(value).unwrap()
            };
            assert_eq!(app_source(with_pass(named.clone())), Some(source));
            assert_eq!(app_source(with_pass(bare.clone())), None);
            let hosted_source = |request: AppOperation| match request {
                AppOperation::InboxRead { source, .. }
                | AppOperation::InboxForget { source, .. } => source,
                _ => panic!("not an inbox request"),
            };
            let hosted = |value: Value| serde_json::from_value::<AppOperation>(value).unwrap();
            assert_eq!(hosted_source(hosted(named.clone())), Some(source));
            assert_eq!(hosted_source(hosted(bare.clone())), None);
            let mut unknown = named.clone();
            unknown["sender"] = json!(source);
            assert!(serde_json::from_value::<Request>(unknown.clone()).is_err());
            assert!(serde_json::from_value::<AppOperation>(unknown).is_err());
        }
    }

    #[test]
    fn receipt_must_come_from_the_intended_pinned_recipient() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let c = Identity::generate().unwrap();
        let directory =
            TestDirectory(std::env::temp_dir().join(format!("pw-receipt-{}", Uuid::new_v4())));
        // The node saves its state beside the control socket while it starts.
        storage::private_directory(&directory.0).unwrap();
        let config = Config {
            name: "A".into(),
            identity: "a".into(),
            control_socket: directory.0.join("a.sock"),
            listen: default_listen(),
            relay: true,
            contacts: vec![b.public_key(), c.public_key()],
            routes: vec![],
            links: vec![],
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let outbox = Outbox::open(
            directory.0.join("outbox.json"),
            a.id(),
            outbox::now_ms().unwrap(),
        )
        .unwrap();
        let inbox = Inbox::open(directory.0.join("inbox.json"), &a).unwrap();
        let state = State::new(
            &config,
            a,
            default_listen(),
            Arc::new(|_| {}),
            outbox,
            inbox,
            mailbox::routed::Network::new().0,
        )
        .unwrap();
        let message_id = Uuid::new_v4();
        let receipt_id = Uuid::new_v4();
        let (reply, mut receive) = oneshot::channel();
        state.pending.lock().unwrap().insert(
            message_id,
            Pending {
                recipient: c.id(),
                own_text: false,
                reply,
            },
        );
        state
            .accept_receipt(message_id, b.id(), Uuid::new_v4())
            .unwrap();
        assert!(matches!(
            receive.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        state
            .accept_receipt(message_id, c.id(), receipt_id)
            .unwrap();
        assert_eq!(receive.try_recv().unwrap(), receipt_id);
    }

    // ----- discovery integration -----

    type Events = Arc<Mutex<Vec<Value>>>;

    pub(super) struct Peer {
        dir: TestDirectory,
        name: String,
        pub(super) addr: SocketAddr,
        pub(super) key: PublicKey,
        pub(super) id: NodeId,
        events: Events,
        node: Option<Node>,
    }

    /// Stop a still-running node before its folder is removed (E-24): fields drop in order and
    /// `dir` comes first, so without this the folder goes while the node can still write, and the
    /// state store recreates it. `shutdown` waits for the node's tasks; a single-threaded test
    /// runtime cannot block here, but it also runs no task after the test body ends.
    impl Drop for Peer {
        fn drop(&mut self) {
            let Some(node) = self.node.take() else {
                return;
            };
            if let Ok(handle) = tokio::runtime::Handle::try_current()
                && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
            {
                let _ = tokio::task::block_in_place(|| handle.block_on(node.shutdown()));
            }
        }
    }

    impl Peer {
        pub(super) fn new(name: &str) -> Self {
            let dir = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
            storage::private_directory(&dir.0).unwrap();
            let identity = Identity::generate().unwrap();
            storage::save_identity(&dir.0.join("identity.json"), &identity).unwrap();
            // Test folders start with the current saved-state marker, as a folder after the
            // first product start does; the clean-break tests remove it to test a first start.
            storage::start_fresh_node_stores(&dir.0.join("control.sock"), identity.id()).unwrap();
            // A loopback port that was free and not handed out recently (E-28), for the node to bind.
            let addr = crate::test_ports::free_loopback_addr();
            Self {
                dir,
                name: name.into(),
                addr,
                key: identity.public_key(),
                id: identity.id(),
                events: Arc::default(),
                node: None,
            }
        }

        fn counters_path(&self) -> PathBuf {
            self.dir.0.join("control.sock.discovery.json")
        }

        async fn start(&mut self, contacts: &[&Peer], links: &[&Peer]) {
            self.start_with(contacts, links, false).await;
        }

        async fn start_with(&mut self, contacts: &[&Peer], links: &[&Peer], discovery: bool) {
            let config = Config {
                name: self.name.clone(),
                identity: self.dir.0.join("identity.json"),
                control_socket: self.dir.0.join("control.sock"),
                listen: self.addr,
                relay: true,
                contacts: contacts.iter().map(|p| p.key).collect(),
                routes: Vec::new(),
                links: links
                    .iter()
                    .map(|p| DiscoveryLink {
                        address: p.addr,
                        kind: DiscoveryLinkKind::Lan,
                        expected_peer: None,
                    })
                    .collect(),
                discovery,
                powered: true,
                mailbox: None,
                pickup: None,
                mailbox_route: None,
                mailbox_route_contacts: Vec::new(),
                feeds: None,
                forward_secrecy: false,
                strict_contacts: Vec::new(),

                public_relay: false,
                adapter_socket: None,
                nearby: false,
            };
            let events = self.events.clone();
            self.node = Some(
                Node::start(config, Arc::new(move |v| events.lock().unwrap().push(v)))
                    .await
                    .unwrap(),
            );
        }

        async fn stop(&mut self) {
            self.node.take().unwrap().shutdown().await.unwrap();
        }

        pub(super) fn node(&self) -> &Node {
            self.node.as_ref().unwrap()
        }

        /// Pause the outbox worker before its next pass; notify the result to release it.
        async fn pause_outbox_worker(&self) -> Arc<Notify> {
            let state = &self.node().state;
            let (arrived, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            *state.outbox_worker_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
            state.outbox_wake.notify_one();
            timeout(Duration::from_secs(10), arrived.notified())
                .await
                .expect("the outbox worker paused");
            release
        }

        pub(super) async fn wait_bound(&self, neighbours: usize) {
            let node = self.node();
            timeout(Duration::from_secs(8), async {
                while node.status()["discovery"]["neighbours"].as_u64().unwrap() < neighbours as u64
                {
                    sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{} never bound {neighbours} neighbours", self.name));
            // Let the other side finish its half of the hello exchange.
            sleep(Duration::from_millis(250)).await;
        }

        async fn send(&self, to: &Peer, text: &str, timeout_ms: u64) -> Response {
            self.node()
                .request(Request::Send {
                    reply: None,
                    channel: None,
                    to: to.id,
                    message: text.into(),
                    timeout_ms,
                })
                .await
        }

        fn events_named(&self, name: &str) -> Vec<Value> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e["event"] == name)
                .cloned()
                .collect()
        }

        fn counters(&self) -> CounterState {
            let rt = self.node().state.discovery.as_ref().unwrap();
            rt.engine.lock().unwrap().counters()
        }
    }

    /// A -- B -- C with zero routes. A and C pin each other; B is a pure relay.
    /// B starts with A, then waits so that its per-link hello reply limit (1 s)
    /// never delays C's introduction.
    async fn line() -> (Peer, Peer, Peer) {
        let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
        a.start(&[&c], &[&b]).await;
        b.start(&[], &[&a, &c]).await;
        sleep(Duration::from_millis(1100)).await;
        c.start(&[&a], &[&b]).await;
        a.wait_bound(1).await;
        b.wait_bound(2).await;
        c.wait_bound(1).await;
        (a, b, c)
    }

    fn texts(peer: &Peer) -> Vec<String> {
        peer.events_named("text_received")
            .iter()
            .map(|e| e["details"]["text"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn discovery_delivers_both_ways_through_a_relay_without_routes() {
        let (a, b, c) = line().await;
        let secret = "discovered text 🌍 for C only";
        let reply = a.send(&c, secret, 8000).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(reply.result.as_ref().unwrap()["status"], "delivered");
        assert_eq!(texts(&c), vec![secret.to_string()], "C receives it once");
        assert_eq!(a.node().status()["routes"], 0, "no manual routes anywhere");

        let back = "reply from C to A";
        let reply = c.send(&a, back, 8000).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(texts(&a), vec![back.to_string()]);
        assert_eq!(texts(&c).len(), 1);

        // B relayed hop frames (text and receipt each way) but never saw plaintext.
        wait_counter(b.node(), "forwarded", 4).await;
        let status = b.node().status();
        assert!(status["forwarded"].as_u64().unwrap() >= 4, "{status}");
        assert_eq!(status["delivered_texts"], 0);
        let log = serde_json::to_string(&*b.events.lock().unwrap()).unwrap();
        assert!(!log.contains("discovered text") && !log.contains("reply from C"));
        assert!(b.events_named("text_received").is_empty());
        assert_eq!(status["discovery"]["enabled"], true);
        assert_eq!(a.node().status()["discovery"]["routes"], 1);
        assert!(!a.events_named("route_found").is_empty());

        // The relay learns neither who is talking nor which messages they sent.
        let mut secrets: Vec<String> = Vec::new();
        for peer in [&a, &c] {
            secrets.push(
                serde_json::to_string(&peer.id)
                    .unwrap()
                    .trim_matches('"')
                    .into(),
            );
            secrets.push(
                serde_json::to_string(&peer.key)
                    .unwrap()
                    .trim_matches('"')
                    .into(),
            );
            for event in peer.events.lock().unwrap().iter() {
                collect_uuids(event, &mut secrets);
            }
        }
        assert!(
            secrets.len() >= 4 + 4,
            "expected message and receipt ids from the endpoints: {secrets:?}"
        );
        let relay_view = format!(
            "{log}{}",
            serde_json::to_string(&b.node().status()).unwrap()
        );
        for secret in &secrets {
            assert!(!relay_view.contains(secret), "relay saw {secret}");
        }
        assert!(
            !b.events_named("forwarded").is_empty(),
            "relay must still record forwarding"
        );
    }

    /// Drive futures that borrow the test peers concurrently (no extra crate).
    async fn join_all<F: std::future::Future>(futures: Vec<F>) -> Vec<F::Output> {
        let mut futures: Vec<_> = futures.into_iter().map(|f| Some(Box::pin(f))).collect();
        let mut out: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
        std::future::poll_fn(|cx| {
            let mut pending = false;
            for (slot, result) in futures.iter_mut().zip(out.iter_mut()) {
                if let Some(future) = slot {
                    match future.as_mut().poll(cx) {
                        std::task::Poll::Ready(value) => {
                            *result = Some(value);
                            *slot = None;
                        }
                        std::task::Poll::Pending => pending = true,
                    }
                }
            }
            if pending {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(())
            }
        })
        .await;
        out.into_iter().map(Option::unwrap).collect()
    }

    /// Tests only: the same direct send path as `Request::Send`, with a 30 s receipt deadline,
    /// used only by the 80-worker relay rate-limit coverage test. It does not claim how the
    /// product behaves on its production-sized runtime under E-45; the ignored test below uses
    /// the public `Request::Send` path and its normal deadline for that. `send_text` keeps the
    /// public 100..=10000 ms limit unchanged.
    async fn send_test_deadline(
        from: &Peer,
        to: &Peer,
        text: &str,
    ) -> std::result::Result<Value, String> {
        let state = &from.node().state;
        let key = state
            .contact(&to.id)
            .ok_or_else(|| "recipient has no pinned contact key".to_string())?;
        state
            .refuse_blocked(&to.id)
            .map_err(|error| error.to_string())?;
        let PreparedText {
            packet,
            started,
            unsent,
            ..
        } = state
            .prepare_text(
                to.id,
                key,
                Payload::text(text.into(), None, 0),
                &Destination::Direct,
            )
            .await
            .map_err(|error| error.to_string())?;
        let written = AtomicBool::new(false);
        let result = state
            .send_prepared(to.id, packet, started, 30_000, &written, true)
            .await;
        if result.is_err() && !written.load(Ordering::SeqCst) {
            state.rollback_unsent(to.id, unsent).await;
        }
        result.map_err(|error| error.to_string())
    }

    #[tokio::test]
    async fn idle_connections_filling_a_relay_delay_but_do_not_lose_a_send() {
        // E-11: 32 idle connections occupy every network handler at B. A's next frame waits in
        // the kernel queue until they hit the read limit, instead of being closed unread.
        // E-32: public `Request::Send` path with its maximum 10 s product deadline
        // (`send_text`); a 30 s helper version would only claim eventual delivery.
        let (a, b, c) = line().await;
        let warm = a.send(&c, "warm up", 10_000).await;
        assert!(warm.ok, "warm up failed: {:?}", warm.error);
        let mut idle = Vec::new();
        for _ in 0..MAX_NETWORK_HANDLERS {
            idle.push(tokio::net::TcpStream::connect(b.addr).await.unwrap());
        }
        sleep(Duration::from_millis(100)).await;
        let reply = a.send(&c, "behind the idle connections", 10_000).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(texts(&c).last().unwrap(), "behind the idle connections");
        drop(idle);
    }

    /// E-45 (ignored regression): the production-sized two-worker runtime used by Android
    /// (`crates/pathweft-android/src/lib.rs:357`) and the public `Request::Send` path with its
    /// normal 10 s deadline. With 40 sends each way the synchronous inbox saves hold the workers
    /// and some receipts miss the deadline; run by hand to record the product problem, not in
    /// the normal suite.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "E-45: synchronous inbox/outbox saves can starve a 2-worker runtime and miss send confirmations"]
    async fn concurrent_sends_public_path_on_two_workers_misses_confirmations() {
        let (a, b, c) = line().await;
        let warm = a.send(&c, "warm up", 10_000).await;
        assert!(warm.ok, "warm up failed: {:?}", warm.error);
        const EACH_WAY: usize = 40;
        let texts_a: Vec<String> = (0..EACH_WAY).map(|i| format!("a to c {i}")).collect();
        let texts_c: Vec<String> = (0..EACH_WAY).map(|i| format!("c to a {i}")).collect();
        let mut sends = Vec::new();
        for (from, to, text) in texts_a
            .iter()
            .map(|t| (&a, &c, t))
            .chain(texts_c.iter().map(|t| (&c, &a, t)))
        {
            sends.push(from.send(to, text, 10_000));
        }
        let started = std::time::Instant::now();
        let replies = join_all(sends).await;
        let failed: Vec<(usize, Option<String>)> = replies
            .iter()
            .enumerate()
            .filter(|(_, reply)| !reply.ok)
            .map(|(i, reply)| (i, reply.error.clone()))
            .collect();
        assert!(
            failed.is_empty(),
            "E-45: {} of {} sends failed on a 2-worker runtime after {:?}: {:?}; \
             C has {} texts, A has {}; B forwarded {}",
            failed.len(),
            replies.len(),
            started.elapsed(),
            failed,
            texts(&c).len(),
            texts(&a).len(),
            b.node().status()["forwarded"],
        );
        assert_eq!(texts(&c).len(), EACH_WAY + 1);
        assert_eq!(texts(&a).len(), EACH_WAY);
    }

    /// Relay rate-limit coverage only: the 80-worker runtime and the 30 s test-only deadline keep
    /// the synchronous inbox-save load (E-45) out of this E-5 hop-rate assertion. The product's
    /// production-sized runtime is covered by the ignored E-45 test above.
    #[tokio::test(flavor = "multi_thread", worker_threads = 80)]
    async fn concurrent_sends_both_ways_through_a_relay_are_not_rate_limited() {
        // E-5: the per-label hop limit must sit well above honest bursts. E-11: legacy discovery
        // opens a TCP connection per frame, so this many at once also needs the relay to queue
        // connections while its handlers are busy, rather than drop them (20 each way lost 8).
        // E-45 (and E-32): A and C each hold up to MAX_NETWORK_HANDLERS = 32 handlers blocked in
        // synchronous inbox writes, so the 80 test workers leave workers free for accepts, sends
        // and timers; the 30 s helper only claims relay rate-limit coverage, not product behavior.
        let (a, b, c) = line().await;
        let warm = send_test_deadline(&a, &c, "warm up").await;
        assert!(warm.is_ok(), "warm up failed: {:?}", warm.err());
        const EACH_WAY: usize = 40;
        let texts_a: Vec<String> = (0..EACH_WAY).map(|i| format!("a to c {i}")).collect();
        let texts_c: Vec<String> = (0..EACH_WAY).map(|i| format!("c to a {i}")).collect();
        let mut sends = Vec::new();
        for (from, to, text) in texts_a
            .iter()
            .map(|t| (&a, &c, t))
            .chain(texts_c.iter().map(|t| (&c, &a, t)))
        {
            sends.push(send_test_deadline(from, to, text));
        }
        let started = std::time::Instant::now();
        let replies = join_all(sends).await;
        // E-32: this failed once with one "delivery not confirmed". Say which sends, how long the
        // batch took, what arrived and what discovery counted, to tell a slow send from a lost frame.
        let failed: Vec<(usize, Option<String>)> = replies
            .iter()
            .enumerate()
            .filter(|(_, reply)| reply.is_err())
            .map(|(i, reply)| (i, reply.as_ref().err().cloned()))
            .collect();
        let notable = |peer: &Peer| -> Vec<Value> {
            peer.events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| {
                    matches!(
                        e["event"].as_str(),
                        Some(
                            "rejected"
                                | "dropped"
                                | "ignored_receipt"
                                | "discovery_error"
                                | "route_invalidated"
                                | "route_failed"
                        )
                    )
                })
                .rev()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect()
        };
        let counters = |peer: &Peer| {
            let status = peer.node().status();
            serde_json::json!({
                "rejected": status["rejected"],
                "duplicates": status["duplicates"],
                "ignored_receipts": status["ignored_receipts"],
                "receipts": status["receipts"],
            })
        };
        assert!(
            failed.is_empty(),
            "{} of {} sends failed after {:?} (index < {EACH_WAY} is A to C): {:?}; C has {} texts, \
             A has {}; discovery A {} B {} C {}; B forwarded {}; counters A {} B {} C {}; \
             notable A {:?} B {:?} C {:?}",
            failed.len(),
            replies.len(),
            started.elapsed(),
            failed,
            texts(&c).len(),
            texts(&a).len(),
            a.node().status()["discovery"],
            b.node().status()["discovery"],
            c.node().status()["discovery"],
            b.node().status()["forwarded"],
            counters(&a),
            counters(&b),
            counters(&c),
            notable(&a),
            notable(&b),
            notable(&c),
        );
        assert_eq!(texts(&c).len(), EACH_WAY + 1);
        assert_eq!(texts(&a).len(), EACH_WAY);
        for peer in [&a, &b, &c] {
            assert_eq!(
                peer.node().status()["discovery"]["hops_rate_limited"],
                0,
                "{} dropped hop frames",
                peer.name
            );
        }
        wait_counter(b.node(), "forwarded", 4 * EACH_WAY as u64).await;
    }

    fn collect_uuids(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) if Uuid::parse_str(text).is_ok() => out.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|v| collect_uuids(v, out)),
            Value::Object(map) => map.values().for_each(|v| collect_uuids(v, out)),
            _ => {}
        }
    }

    #[tokio::test]
    async fn discovery_counters_persist_across_restart_and_stale_counters_get_silence() {
        const STEP: u64 = pathweft_core::discovery::COUNTER_STEP;
        let (mut a, b, mut c) = line().await;
        assert!(a.send(&c, "first", 8000).await.ok);
        let file: Value = serde_json::from_slice(&fs::read(a.counters_path()).unwrap()).unwrap();
        assert_eq!(file["owner"], a.id.to_string());
        // The file holds a counter some steps ahead of the one used (E-61).
        assert_eq!(file["counters"]["outgoing"][c.id.to_string()], STEP);
        assert_eq!(
            fs::metadata(a.counters_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(c.counters().highest_seen[&a.id], 1);

        // Restart A and C (B stays). Counters come back from disk.
        a.stop().await;
        c.stop().await;
        // B limits hello replies to one per second per link; a newcomer inside that
        // window would wait for B's next 30 s hello (see the final report).
        sleep(Duration::from_millis(1100)).await;
        a.start(&[&c], &[&b]).await;
        a.wait_bound(1).await;
        sleep(Duration::from_millis(1100)).await;
        c.start(&[&a], &[&b]).await;
        c.wait_bound(1).await;
        assert_eq!(a.counters().outgoing[&c.id], STEP, "A reloaded its counter");
        assert_eq!(c.counters().highest_seen[&a.id], 1, "C reloaded its record");
        let reply = a.send(&c, "after restart", 8000).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(a.counters().outgoing[&c.id], 2 * STEP);
        assert_eq!(c.counters().highest_seen[&a.id], STEP + 1);

        // An A that lost its counter would reuse an old value; C answers with silence.
        a.stop().await;
        fs::remove_file(a.counters_path()).unwrap();
        sleep(Duration::from_millis(1100)).await;
        a.start(&[&c], &[&b]).await;
        a.wait_bound(1).await;
        let reply = a.send(&c, "stale counter", 5000).await;
        assert!(!reply.ok, "a replayed counter must get no route");
        assert_eq!(a.counters().outgoing[&c.id], STEP);
        assert_eq!(c.counters().highest_seen[&a.id], STEP + 1);
        assert_eq!(texts(&c).len(), 2, "the stale request delivered nothing");
    }

    #[tokio::test]
    async fn queued_message_uses_the_discovered_path() {
        let (a, _b, c) = line().await;
        let id = queue_text(a.node(), c.id).await;
        wait_for_outbox(a.node(), id, "delivered").await;
        assert_eq!(texts(&c), vec!["durable private 🌍".to_string()]);
        let entry = a.node().state.outbox.lock().unwrap().list();
        let attempts = entry["entries"][0]["attempts"].as_u64().unwrap();
        assert!(
            (1..=3).contains(&attempts),
            "discovering is a retry, not a flood: {entry}"
        );
    }

    /// E-53: while a phone's processor sleeps, its running timers stand still, and the clock goes
    /// on. A message that is overdue by the clock goes out as soon as a neighbour appears.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_new_neighbour_wakes_the_outbox_although_its_timer_stood_still() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        a.start_with(&[&b], &[], true).await;
        b.start_with(&[&a], &[], true).await;
        let id = queue_text(a.node(), b.id).await;
        let pause = |ms: u64| {
            let at = outbox::now_ms().unwrap() + ms;
            let outbox = &a.node().state.outbox;
            outbox.lock().unwrap().set_next_attempt_ms(id, at);
        };
        // The worker falls into a pause of an hour. Then the hour is over by the clock only.
        pause(60 * 60 * 1000);
        a.node().state.outbox_wake.notify_one();
        sleep(Duration::from_millis(500)).await;
        pause(0);
        for (node, peer) in [(&a, &b), (&b, &a)] {
            let up = Request::LinkUp {
                address: peer.addr,
                kind: DiscoveryLinkKind::Ble,
                expected_peer: None,
            };
            assert!(node.node().request(up).await.ok);
        }
        wait_for_outbox_30(a.node(), id, "delivered").await;
        a.stop().await;
        b.stop().await;
    }

    #[tokio::test]
    async fn live_links_enable_discovery_without_static_links() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        a.start_with(&[&b], &[], true).await;
        b.start_with(&[&a], &[], true).await;
        let status = a.node().status();
        assert_eq!(status["discovery"]["enabled"], true);
        assert_eq!(status["discovery"]["links"], 0);

        let up = |peer: &Peer| Request::LinkUp {
            address: peer.addr,
            kind: DiscoveryLinkKind::Lan,
            expected_peer: None,
        };
        assert!(a.node().request(up(&b)).await.ok);
        assert!(b.node().request(up(&a)).await.ok);
        // Repeating an address reuses its link instead of adding another.
        assert!(a.node().request(up(&b)).await.ok);
        assert_eq!(a.node().status()["discovery"]["links"], 1);
        a.wait_bound(1).await;
        b.wait_bound(1).await;

        let reply = a.send(&b, "found it live", 8000).await;
        assert!(reply.ok, "{:?}", reply.error);
        assert_eq!(texts(&b), vec!["found it live".to_string()]);

        let reply = a
            .node()
            .request(Request::LinkDown { address: b.addr })
            .await;
        assert!(reply.ok);
        assert_eq!(a.node().status()["discovery"]["links"], 0);
        assert_eq!(a.node().status()["discovery"]["neighbours"], 0);
        // Removing an unknown address is harmless.
        assert!(
            a.node()
                .request(Request::LinkDown { address: b.addr })
                .await
                .ok
        );

        // Validation: no port zero and at most 16 links.
        let zero = SocketAddr::from(([127, 0, 0, 1], 0));
        let reply = a
            .node()
            .request(Request::LinkUp {
                address: zero,
                kind: DiscoveryLinkKind::Ble,
                expected_peer: None,
            })
            .await;
        assert!(!reply.ok && reply.error.unwrap().contains("port"));
        for port in 1..=16u16 {
            let reply = a
                .node()
                .request(Request::LinkUp {
                    address: SocketAddr::from(([127, 0, 0, 1], 40000 + port)),
                    kind: DiscoveryLinkKind::Other,
                    expected_peer: None,
                })
                .await;
            assert!(reply.ok);
        }
        let reply = a
            .node()
            .request(Request::LinkUp {
                address: SocketAddr::from(([127, 0, 0, 1], 41000)),
                kind: DiscoveryLinkKind::Other,
                expected_peer: None,
            })
            .await;
        assert!(!reply.ok && reply.error.unwrap().contains("too many"));
        a.stop().await;
        b.stop().await;
    }

    #[tokio::test]
    async fn live_link_requests_are_refused_when_discovery_is_off() {
        let mut a = Peer::new("A");
        a.start(&[], &[]).await;
        let reply = a
            .node()
            .request(Request::LinkUp {
                address: SocketAddr::from(([127, 0, 0, 1], 9)),
                kind: DiscoveryLinkKind::Lan,
                expected_peer: None,
            })
            .await;
        assert!(!reply.ok && reply.error.unwrap().contains("not enabled"));
        let reply = a
            .node()
            .request(Request::LinkDown {
                address: SocketAddr::from(([127, 0, 0, 1], 9)),
            })
            .await;
        assert!(!reply.ok);
        assert!(!a.counters_path().exists());
        a.stop().await;
    }

    #[tokio::test]
    async fn empty_links_means_no_discovery_traffic_or_state() {
        let peer = Identity::generate().unwrap();
        // A sink stands in for the only next hop; it must see exactly the one envelope.
        let sink = TcpListener::bind(default_listen()).await.unwrap();
        let via = sink.local_addr().unwrap();
        let (directory, node) = test_node(peer.public_key(), via).await;
        sleep(Duration::from_millis(700)).await;
        assert!(
            timeout(Duration::from_millis(50), sink.accept())
                .await
                .is_err(),
            "an idle node with no links connects nowhere"
        );
        let id = queue_text(&node, peer.id()).await;
        let mut stream = test_protected_accept_timeout(&sink, Duration::from_secs(5)).await;
        let bytes = timeout(IO_TIMEOUT, stream.recv_data())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(
            parse_network_frame(&bytes).unwrap(),
            NetworkFrame::Legacy(packet) if packet.id == id
        ));
        sleep(Duration::from_millis(700)).await;
        assert!(
            timeout(Duration::from_millis(50), sink.accept())
                .await
                .is_err(),
            "no further connections"
        );
        assert!(!directory.0.join("control.sock.discovery.json").exists());
        let status = node.status();
        assert_eq!(status["discovery"]["enabled"], false);

        // A discovery hello from an unlisted source on a protected link is dropped silently.
        let hello = Frame::Hello {
            link: pathweft_core::discovery::Code([7; 16]),
            heard: Vec::new(),
            powered: true,
        };
        let mut stream = test_protected_connect(node.state.listen).await;
        stream.send_data(&hello.to_bytes().unwrap()).await.unwrap();
        sleep(Duration::from_millis(200)).await;
        assert_eq!(node.status()["rejected"], 0);
        assert!(!directory.0.join("control.sock.discovery.json").exists());
    }

    #[test]
    fn discovery_counters_of_another_identity_or_version_are_refused_and_left_alone() {
        let directory = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
        storage::private_directory(&directory.0).unwrap();
        let config: Config = serde_json::from_value(serde_json::json!({
            "name": "n",
            "identity": directory.0.join("identity.key"),
            "control_socket": directory.0.join("control.sock"),
        }))
        .unwrap();
        let other_owner = Identity::generate().unwrap();
        let identity = Identity::generate().unwrap();
        let path = directory.0.join("control.sock.discovery.json");
        let bytes = serde_json::to_vec(&CounterFile {
            version: storage::version::DISCOVERY,
            owner: other_owner.id(),
            counters: CounterState::default(),
        })
        .unwrap();
        storage::write_private_state(&path, other_owner.id(), &bytes, DISCOVERY_STATE_LIMIT)
            .unwrap();
        let error = DiscoveryRuntime::open(&config, &identity, [])
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "never cleared");
        let wrong_version = serde_json::to_vec(&CounterFile {
            version: 99,
            owner: identity.id(),
            counters: CounterState::default(),
        })
        .unwrap();
        storage::write_private_state(&path, identity.id(), &wrong_version, DISCOVERY_STATE_LIMIT)
            .unwrap();
        let error = DiscoveryRuntime::open(&config, &identity, [])
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("unsupported discovery state version"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            wrong_version,
            "never cleared"
        );
    }

    /// S-14 regression (state-at-rest review R-1). The config file is the node's trust root (pinned
    /// contacts, routes and relay settings). Before the fix it was read without any
    /// check on who could write it (this test failed for mode 620). A config the group or others can
    /// write is now refused; one others can only read is still accepted.
    #[test]
    fn a_config_file_that_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::path::PathBuf::from(format!("/tmp/pw-config-{}", Uuid::new_v4().simple()));
        storage::private_directory(&dir).unwrap();
        let path = dir.join("node.json");
        std::fs::write(&path, r#"{"name":"n","identity":"i","control_socket":"c"}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Config::read(&path).is_ok(), "a private config is accepted");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            Config::read(&path).is_ok(),
            "a config others can only read is accepted"
        );
        for mode in [0o602, 0o606, 0o666] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let read = Config::read(&path);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(
                read.is_err(),
                "mode {mode:o}: a config others can write must be refused"
            );
        }
        // Group write: accepted only when the file's group is the user's private group (the
        // Debian-family default, umask 002); refused otherwise (for example macOS group staff).
        use std::os::unix::fs::MetadataExt;
        let private_group = user_private_group(
            unsafe { libc::geteuid() },
            std::fs::metadata(&path).unwrap().gid(),
        );
        for mode in [0o620, 0o664] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let read = Config::read(&path);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                read.is_ok(),
                private_group,
                "mode {mode:o}: group write is fine only for the user's private group"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_config_defaults_and_validation() {
        let minimal: Config =
            serde_json::from_str(r#"{"name":"n","identity":"i","control_socket":"c"}"#).unwrap();
        assert!(minimal.links.is_empty() && minimal.powered);
        let link = |port: u16| DiscoveryLink {
            address: SocketAddr::from(([127, 0, 0, 1], port)),
            kind: DiscoveryLinkKind::Ble,
            expected_peer: None,
        };
        let with = |links: Vec<DiscoveryLink>| {
            let mut config = minimal_config();
            config.links = links;
            config.validate(Identity::generate().unwrap().id())
        };
        assert!(with(vec![link(4000), link(4001)]).is_ok());
        assert!(with(vec![link(0)]).is_err());
        assert!(with(vec![link(4000), link(4000)]).is_err());
        assert!(with((1..=17).map(|p| link(4000 + p)).collect()).is_err());
        assert!(with((1..=16).map(|p| link(4000 + p)).collect()).is_ok());
        let parsed: Config = serde_json::from_str(
            r#"{"name":"n","identity":"i","control_socket":"c","powered":false,
                "links":[{"address":"127.0.0.1:9","kind":"lan"},{"address":"127.0.0.1:10","kind":"other"}]}"#,
        )
        .unwrap();
        assert!(!parsed.powered && parsed.links.len() == 2);
        assert!(
            serde_json::from_str::<Config>(
                r#"{"name":"n","identity":"i","control_socket":"c","links":[{"address":"127.0.0.1:9","kind":"wifi"}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn app_queue_and_outbox_requests_serde_and_defaults() {
        let to = Identity::generate().unwrap().id();
        let pass = "ab".repeat(32);

        let bare_req: AppRequest = serde_json::from_value(json!({
            "command": "queue",
            "pass": pass,
            "to": to,
            "message": "hi"
        }))
        .unwrap();
        assert!(matches!(
            bare_req,
            AppRequest::Queue {
                lifetime_ms: None,
                hops: None,
                ..
            }
        ));
        let full_req: AppRequest = serde_json::from_value(json!({
            "command": "queue",
            "pass": pass,
            "to": to,
            "message": "hi",
            "lifetime_ms": 60_000,
            "hops": 3
        }))
        .unwrap();
        assert!(matches!(
            full_req,
            AppRequest::Queue {
                lifetime_ms: Some(60_000),
                hops: Some(3),
                ..
            }
        ));
        let outbox_req: AppRequest =
            serde_json::from_value(json!({"command": "outbox", "pass": pass})).unwrap();
        assert!(matches!(outbox_req, AppRequest::Outbox { .. }));
        // D-16: `outbox_cancel` and `outbox_forget` name one message and refuse any other field.
        let id = Uuid::new_v4();
        let cancel_req: AppRequest = serde_json::from_value(
            json!({"command": "outbox_cancel", "pass": pass, "message_id": id}),
        )
        .unwrap();
        assert!(
            matches!(cancel_req, AppRequest::OutboxCancel { message_id, .. } if message_id == id)
        );
        let forget_req: AppRequest = serde_json::from_value(
            json!({"command": "outbox_forget", "pass": pass, "message_id": id}),
        )
        .unwrap();
        assert!(
            matches!(forget_req, AppRequest::OutboxForget { message_id, .. } if message_id == id)
        );
        let cancel_op: AppOperation =
            serde_json::from_value(json!({"command": "outbox_cancel", "message_id": id})).unwrap();
        assert!(matches!(cancel_op, AppOperation::OutboxCancel { message_id } if message_id == id));
        let forget_op: AppOperation =
            serde_json::from_value(json!({"command": "outbox_forget", "message_id": id})).unwrap();
        assert!(matches!(forget_op, AppOperation::OutboxForget { message_id } if message_id == id));
        for command in ["outbox_cancel", "outbox_forget"] {
            for bad in [
                json!({"command": command, "pass": pass}),
                json!({"command": command, "pass": pass, "message_id": id, "source": to}),
            ] {
                assert!(serde_json::from_value::<AppRequest>(bad).is_err());
            }
            for bad in [
                json!({"command": command}),
                json!({"command": command, "message_id": id, "channel": "org.example.chat"}),
            ] {
                assert!(serde_json::from_value::<AppOperation>(bad).is_err());
            }
        }
        assert!(
            serde_json::from_value::<AppRequest>(json!({
                "command": "queue",
                "pass": pass,
                "to": to,
                "message": "hi",
                "ttl_ms": 60_000
            }))
            .is_err()
        );

        let bare_op: AppOperation = serde_json::from_value(json!({
            "command": "queue",
            "to": to,
            "message": "hi"
        }))
        .unwrap();
        assert!(matches!(
            bare_op,
            AppOperation::Queue {
                lifetime_ms: None,
                hops: None,
                ..
            }
        ));
        let full_op: AppOperation = serde_json::from_value(json!({
            "command": "queue",
            "to": to,
            "message": "hi",
            "lifetime_ms": crate::MAX_WAIT_MS,
            "hops": 1
        }))
        .unwrap();
        assert!(matches!(
            full_op,
            AppOperation::Queue {
                lifetime_ms: Some(crate::MAX_WAIT_MS),
                hops: Some(1),
                ..
            }
        ));
        assert!(matches!(
            serde_json::from_value::<AppOperation>(json!({"command": "outbox"})).unwrap(),
            AppOperation::Outbox {}
        ));
        assert!(
            serde_json::from_value::<AppOperation>(json!({
                "command": "queue",
                "to": to,
                "message": "hi",
                "channel": "org.example.chat"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AppOperation>(json!({"command": "outbox", "extra": 1}))
                .is_err()
        );
    }

    async fn start_manual_peer(
        peer: &mut Peer,
        contacts: &[&Peer],
        routes: Vec<Route>,
        relay: bool,
        app_access: bool,
    ) {
        start_manual_peer_with_quiet(peer, contacts, routes, relay, app_access, false).await;
    }

    async fn start_manual_peer_quiet(
        peer: &mut Peer,
        contacts: &[&Peer],
        routes: Vec<Route>,
        relay: bool,
        app_access: bool,
    ) {
        start_manual_peer_with_quiet(peer, contacts, routes, relay, app_access, true).await;
    }

    async fn start_manual_peer_with_quiet(
        peer: &mut Peer,
        contacts: &[&Peer],
        routes: Vec<Route>,
        relay: bool,
        app_access: bool,
        quiet_catchup: bool,
    ) {
        let config = Config {
            name: peer.name.clone(),
            identity: peer.dir.0.join("identity.json"),
            control_socket: peer.dir.0.join("control.sock"),
            listen: peer.addr,
            relay,
            contacts: contacts.iter().map(|p| p.key).collect(),
            routes,
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: None,
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),

            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let events = peer.events.clone();
        peer.node = Some(
            Node::start_inner_with(
                config,
                Arc::new(move |v| events.lock().unwrap().push(v)),
                app_access,
                quiet_catchup,
                false,
                // delivery check (D-94)
                None,
                None,
            )
            .await
            .unwrap(),
        );
    }

    /// Start a node that proves its identity by serving a mailbox, for pinned direct routes.
    async fn start_identity_peer(
        peer: &mut Peer,
        contacts: &[&Peer],
        routes: Vec<Route>,
        relay: bool,
        app_access: bool,
    ) {
        let config = Config {
            name: peer.name.clone(),
            identity: peer.dir.0.join("identity.json"),
            control_socket: peer.dir.0.join("control.sock"),
            listen: peer.addr,
            relay,
            contacts: contacts.iter().map(|p| p.key).collect(),
            routes,
            links: Vec::new(),
            discovery: false,
            powered: true,
            mailbox: Some(crate::mailbox::MailboxConfig {
                max_wait_ms: 86_400_000,
                trusted_wall_clock: false,
                idle_removal_ms: 0,
            }),
            pickup: None,
            mailbox_route: None,
            mailbox_route_contacts: Vec::new(),
            feeds: None,
            forward_secrecy: false,
            strict_contacts: Vec::new(),
            public_relay: false,
            adapter_socket: None,
            nearby: false,
        };
        let events = peer.events.clone();
        peer.node = Some(
            Node::start_inner_with(
                config,
                Arc::new(move |v| events.lock().unwrap().push(v)),
                app_access,
                false,
                false,
                None,
                None,
            )
            .await
            .unwrap(),
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn app_queue_validates_defaults_bounds_and_enforces_hops_across_relay() {
        let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
        let route = |to: &Peer, via: &Peer| Route {
            destination: to.id,
            via: via.addr,
            expected_peer: None,
        };
        start_manual_peer(
            &mut b,
            &[&a, &c],
            vec![route(&a, &a), route(&c, &c)],
            true,
            false,
        )
        .await;
        start_manual_peer(
            &mut c,
            &[&a, &b],
            vec![route(&b, &b), route(&a, &b)],
            false,
            false,
        )
        .await;
        start_manual_peer(
            &mut a,
            &[&b, &c],
            vec![route(&b, &b), route(&c, &b)],
            false,
            false,
        )
        .await;

        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let ungranted = Identity::generate().unwrap().id();

        // Validation errors: bounds, empty/oversize text, outside grant.
        for bad in [
            AppOperation::Queue {
                to: ungranted,
                message: "nope".into(),
                lifetime_ms: None,
                hops: None,
            },
            AppOperation::Queue {
                to: c.id,
                message: "".into(),
                lifetime_ms: None,
                hops: None,
            },
            AppOperation::Queue {
                to: c.id,
                message: "x".repeat(pathweft_core::MAX_TEXT_BYTES + 1),
                lifetime_ms: None,
                hops: None,
            },
            AppOperation::Queue {
                to: c.id,
                message: "bad ttl".into(),
                lifetime_ms: Some(outbox::MIN_TTL_MS - 1),
                hops: None,
            },
            AppOperation::Queue {
                to: c.id,
                message: "bad ttl".into(),
                lifetime_ms: Some(crate::MAX_WAIT_MS + 1),
                hops: None,
            },
            AppOperation::Queue {
                to: c.id,
                message: "bad hops".into(),
                lifetime_ms: None,
                hops: Some(0),
            },
            AppOperation::Queue {
                to: c.id,
                message: "bad hops".into(),
                lifetime_ms: None,
                hops: Some(pathweft_core::DEFAULT_HOPS + 1),
            },
        ] {
            let reply = a
                .node()
                .request_for_app(chat.clone(), &[b.id, c.id], bad)
                .await;
            assert!(!reply.ok);
        }

        // 1 hop across relay B to C is dropped by B (`hops_exhausted`) and never reaches C.
        let one_hop_c = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id, c.id],
                AppOperation::Queue {
                    to: c.id,
                    message: "too far for 1 hop".into(),
                    lifetime_ms: Some(crate::MAX_WAIT_MS),
                    hops: Some(1),
                },
            )
            .await;
        assert!(one_hop_c.ok, "{:?}", one_hop_c.error);
        let one_hop_c = one_hop_c.result.unwrap();
        assert_eq!(one_hop_c["hops"], 1);
        assert_eq!(
            one_hop_c["expires_at_ms"].as_u64().unwrap()
                - one_hop_c["created_at_ms"].as_u64().unwrap(),
            crate::MAX_WAIT_MS
        );
        wait_counter(b.node(), "rejected", 1).await;
        sleep(Duration::from_millis(200)).await;
        let c_inbox = c
            .node()
            .request(Request::Inbox {
                channel: Some(chat.clone()),
            })
            .await
            .result
            .unwrap();
        assert!(c_inbox["entries"].as_array().unwrap().is_empty());

        // 1 hop directly to neighbour B succeeds.
        let one_hop_b = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id, c.id],
                AppOperation::Queue {
                    to: b.id,
                    message: "direct 1 hop".into(),
                    lifetime_ms: Some(outbox::MIN_TTL_MS),
                    hops: Some(1),
                },
            )
            .await;
        assert!(one_hop_b.ok, "{:?}", one_hop_b.error);
        let one_hop_b_id: Uuid = one_hop_b.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        wait_for_outbox(a.node(), one_hop_b_id, "delivered").await;
        let b_read = b
            .node()
            .request(Request::InboxRead {
                message_id: one_hop_b_id,
                source: None,
                channel: Some(chat.clone()),
            })
            .await;
        assert_eq!(b_read.result.unwrap()["text"], "direct 1 hop");

        // 2 hops through relay B to C succeeds.
        let two_hop_c = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id, c.id],
                AppOperation::Queue {
                    to: c.id,
                    message: "two hops via B".into(),
                    lifetime_ms: None,
                    hops: Some(2),
                },
            )
            .await;
        assert!(two_hop_c.ok, "{:?}", two_hop_c.error);
        let two_hop_c = two_hop_c.result.unwrap();
        assert_eq!(two_hop_c["hops"], 2);
        assert_eq!(
            two_hop_c["expires_at_ms"].as_u64().unwrap()
                - two_hop_c["created_at_ms"].as_u64().unwrap(),
            crate::DEFAULT_WAIT_MS
        );
        let two_hop_c_id: Uuid = two_hop_c["message_id"].as_str().unwrap().parse().unwrap();
        wait_for_outbox(a.node(), two_hop_c_id, "delivered").await;
        let c_read = c
            .node()
            .request(Request::InboxRead {
                message_id: two_hop_c_id,
                source: None,
                channel: Some(chat.clone()),
            })
            .await;
        assert_eq!(c_read.result.unwrap()["text"], "two hops via B");

        // Default hops (8) and persistence across sender restart.
        let default_c = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id, c.id],
                AppOperation::Queue {
                    to: c.id,
                    message: "default hops".into(),
                    lifetime_ms: None,
                    hops: None,
                },
            )
            .await
            .result
            .unwrap();
        assert_eq!(default_c["hops"], pathweft_core::DEFAULT_HOPS);
        let default_c_id: Uuid = default_c["message_id"].as_str().unwrap().parse().unwrap();
        wait_for_outbox(a.node(), default_c_id, "delivered").await;

        a.stop().await;
        start_manual_peer(
            &mut a,
            &[&b, &c],
            vec![route(&b, &b), route(&c, &b)],
            false,
            false,
        )
        .await;
        let app_outbox = a
            .node()
            .request_for_app(chat.clone(), &[b.id, c.id], AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        let rows = app_outbox["entries"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        let entry_of = |id: Uuid| {
            rows.iter()
                .find(|r| r["message_id"] == json!(id))
                .unwrap()
                .clone()
        };
        assert_eq!(entry_of(one_hop_b_id)["state"], "delivered");
        assert_eq!(entry_of(two_hop_c_id)["state"], "delivered");
        assert_eq!(entry_of(two_hop_c_id)["hops"], 2);
        assert_eq!(entry_of(default_c_id)["hops"], pathweft_core::DEFAULT_HOPS);
        assert_ne!(
            entry_of(one_hop_c["message_id"].as_str().unwrap().parse().unwrap())["state"],
            "delivered"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn app_queue_retries_when_route_returns_and_isolates_app_outbox() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        start_manual_peer(&mut a, &[&b], vec![], false, false).await;
        start_manual_peer(
            &mut b,
            &[&a],
            vec![Route {
                destination: a.id,
                via: a.addr,
                expected_peer: None,
            }],
            false,
            false,
        )
        .await;

        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let notes: AppChannel = "org.example.notes".parse().unwrap();

        // Owner queues a message too; neither app may see it.
        let owner_id = queue_text(a.node(), b.id).await;
        let notes_queued = a
            .node()
            .request_for_app(
                notes.clone(),
                &[b.id],
                AppOperation::Queue {
                    to: b.id,
                    message: "notes queued".into(),
                    lifetime_ms: Some(60_000),
                    hops: Some(4),
                },
            )
            .await
            .result
            .unwrap();
        let notes_id: Uuid = notes_queued["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();

        let chat_queued = a
            .node()
            .request_for_app(
                chat.clone(),
                &[b.id],
                AppOperation::Queue {
                    to: b.id,
                    message: "chat offline retry".into(),
                    lifetime_ms: Some(60_000),
                    hops: Some(2),
                },
            )
            .await
            .result
            .unwrap();
        let chat_id: Uuid = chat_queued["message_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(chat_queued["state"], "queued");

        // Isolation checks: each app sees only its own entries, and only for granted contacts.
        let chat_list = a
            .node()
            .request_for_app(chat.clone(), &[b.id], AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert_eq!(
            chat_list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["message_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            vec![chat_id.to_string()]
        );
        let notes_list = a
            .node()
            .request_for_app(notes.clone(), &[b.id], AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert_eq!(
            notes_list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["message_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            vec![notes_id.to_string()]
        );
        assert!(
            a.node()
                .request_for_app(chat.clone(), &[], AppOperation::Outbox {})
                .await
                .result
                .unwrap()["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_ne!(chat_id, owner_id);

        // Add the route dynamically: queued messages deliver and app outbox updates.
        assert!(
            a.node()
                .request(Request::Route {
                    to: b.id,
                    via: b.addr,
                    expected_peer: None,
                })
                .await
                .ok
        );
        wait_for_outbox(a.node(), chat_id, "delivered").await;
        wait_for_outbox(a.node(), notes_id, "delivered").await;
        wait_for_outbox(a.node(), owner_id, "delivered").await;

        let delivered = a
            .node()
            .request_for_app(chat.clone(), &[b.id], AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert_eq!(delivered["entries"][0]["state"], "delivered");
        assert!(delivered["entries"][0]["receipt_id"].is_string());
        let b_chat = b
            .node()
            .request(Request::InboxRead {
                message_id: chat_id,
                source: None,
                channel: Some(chat),
            })
            .await;
        assert_eq!(b_chat.result.unwrap()["text"], "chat offline retry");
    }

    #[tokio::test]
    async fn app_queue_redelivery_and_receipt_query_preserve_hop_limit() {
        let peer = Identity::generate().unwrap();
        let listener = TcpListener::bind(default_listen()).await.unwrap();
        let (directory, node) = test_node(peer.public_key(), listener.local_addr().unwrap()).await;
        let chat: AppChannel = "org.example.chat".parse().unwrap();

        let queued = node
            .request_for_app(
                chat.clone(),
                &[peer.id()],
                AppOperation::Queue {
                    to: peer.id(),
                    message: "redeliver with 2 hops".into(),
                    lifetime_ms: Some(120_000),
                    hops: Some(2),
                },
            )
            .await;
        assert!(queued.ok, "{:?}", queued.error);
        let id: Uuid = queued.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();

        let mut stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let original: Envelope = test_recv_json_timeout(&mut stream, IO_TIMEOUT).await;
        assert_eq!(original.id, id);
        assert_eq!(original.remaining_hops, 1, "originating decremented 2 -> 1");
        wait_for_outbox(&node, id, "in_flight").await;

        let owner_key = node.state.identity.public_key();
        let sent_at_ms = match peer.open(owner_key, &original).unwrap() {
            Payload::AppText { sent_at_ms, .. } => sent_at_ms,
            other => panic!("expected app text, got {other:?}"),
        };
        node.shutdown().await.unwrap();
        let restarted = Node::start(
            Config::read(&directory.0.join("config.json")).unwrap(),
            Arc::new(|_| {}),
        )
        .await
        .unwrap();
        wait_for_outbox(&restarted, id, "unconfirmed").await;

        // First recovery step: receipt query carries the same 2-hop budget (2 -> 1 on wire).
        let mut query_stream = test_protected_accept_timeout(&listener, IO_TIMEOUT).await;
        let query: Envelope = test_recv_json_timeout(&mut query_stream, IO_TIMEOUT).await;
        assert_eq!(query.remaining_hops, 1, "receipt query decremented 2 -> 1");
        assert_eq!(
            peer.open(owner_key, &query).unwrap(),
            Payload::ReceiptRequest { message_id: id }
        );

        // Second recovery step: redelivery outer envelope has 2 -> 1 on wire, inner keeps DEFAULT_HOPS.
        // It reuses the persistent link the receipt query opened.
        let retry: Envelope = test_recv_json_timeout(&mut query_stream, IO_TIMEOUT).await;
        assert_eq!(
            retry.remaining_hops, 1,
            "redelivery outer decremented 2 -> 1"
        );
        let Payload::Redelivery { packet } = peer.open(owner_key, &retry).unwrap() else {
            panic!("expected redelivery wrapper")
        };
        assert_eq!(packet.id, id);
        assert_eq!(packet.remaining_hops, pathweft_core::DEFAULT_HOPS);
        assert_eq!(
            peer.open(owner_key, &packet).unwrap(),
            Payload::AppText {
                sent_at_ms,
                channel: chat.clone(),
                text: "redeliver with 2 hops".into(),
            }
        );

        let receipt = peer
            .seal(owner_key, Payload::Receipt { message_id: id })
            .unwrap();
        let mut incoming = test_protected_connect(restarted.state.listen).await;
        test_send_json(&mut incoming, &receipt).await;
        wait_for_outbox(&restarted, id, "delivered").await;
        let outbox_reply = restarted
            .request_for_app(chat, &[peer.id()], AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert_eq!(outbox_reply["entries"][0]["state"], "delivered");
        assert_eq!(outbox_reply["entries"][0]["hops"], 2);
        assert_eq!(outbox_reply["entries"][0]["redeliveries"], 1);
        restarted.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn desktop_app_socket_supports_queue_outbox_and_blocks_after_revocation() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let route = |to: &Peer| Route {
            destination: to.id,
            via: to.addr,
            expected_peer: None,
        };
        start_manual_peer(&mut b, &[&a], vec![route(&a)], false, false).await;
        start_manual_peer(&mut a, &[&b], vec![route(&b)], false, true).await;

        let app_socket = a.dir.0.join("control.sock.app");
        async fn exchange_app(sock: &Path, req: &AppRequest) -> Response {
            let mut stream = UnixStream::connect(sock).await.unwrap();
            wire::write(&mut stream, req).await.unwrap();
            wire::read::<Response, _>(&mut stream).await.unwrap()
        }

        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let requested = exchange_app(
            &app_socket,
            &AppRequest::RequestAccess {
                channel: chat.clone(),
            },
        )
        .await;
        assert!(requested.ok, "{:?}", requested.error);
        let mut requested_result = requested.result.unwrap();
        let request_id: Uuid =
            serde_json::from_value(requested_result["request_id"].take()).unwrap();
        let pass: AppPass = serde_json::from_value(requested_result["pass"].take()).unwrap();
        let pass_file = a.dir.0.join("app.pass");
        {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&pass_file)
                .unwrap();
            pass.write(file).unwrap();
        }

        // Pending pass cannot queue or list outbox.
        assert!(
            !exchange_app(
                &app_socket,
                &AppRequest::Queue {
                    pass: AppPass::load(&pass_file).unwrap(),
                    to: b.id,
                    message: "before approval".into(),
                    lifetime_ms: None,
                    hops: None,
                },
            )
            .await
            .ok
        );
        assert!(
            !exchange_app(
                &app_socket,
                &AppRequest::Outbox {
                    pass: AppPass::load(&pass_file).unwrap(),
                },
            )
            .await
            .ok
        );

        let approved = a
            .node()
            .request(Request::AppApprove {
                request_id,
                contacts: vec![b.id],
            })
            .await;
        assert!(approved.ok, "{:?}", approved.error);

        // Approved `send` still works unchanged.
        let sent = exchange_app(
            &app_socket,
            &AppRequest::Send {
                pass: AppPass::load(&pass_file).unwrap(),
                to: b.id,
                message: "immediate send unchanged".into(),
            },
        )
        .await;
        assert!(sent.ok, "{:?}", sent.error);
        assert_eq!(sent.result.unwrap()["status"], "delivered");

        // Approved `queue` and `outbox` over the .app socket.
        let queued = exchange_app(
            &app_socket,
            &AppRequest::Queue {
                pass: AppPass::load(&pass_file).unwrap(),
                to: b.id,
                message: "desktop socket queued".into(),
                lifetime_ms: Some(120_000),
                hops: Some(3),
            },
        )
        .await;
        assert!(queued.ok, "{:?}", queued.error);
        let queued = queued.result.unwrap();
        assert_eq!(queued["hops"], 3);
        let queued_id: Uuid = queued["message_id"].as_str().unwrap().parse().unwrap();
        wait_for_outbox(a.node(), queued_id, "delivered").await;

        let app_outbox = exchange_app(
            &app_socket,
            &AppRequest::Outbox {
                pass: AppPass::load(&pass_file).unwrap(),
            },
        )
        .await;
        assert!(app_outbox.ok, "{:?}", app_outbox.error);
        let entries = app_outbox.result.unwrap()["entries"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["message_id"], json!(queued_id));
        assert_eq!(entries[0]["state"], "delivered");
        assert_eq!(entries[0]["hops"], 3);

        // Revocation blocks future queue and outbox calls.
        let revoked = a.node().request(Request::AppRevoke { request_id }).await;
        assert!(revoked.ok, "{:?}", revoked.error);
        assert!(
            !exchange_app(
                &app_socket,
                &AppRequest::Queue {
                    pass: AppPass::load(&pass_file).unwrap(),
                    to: b.id,
                    message: "after revoke".into(),
                    lifetime_ms: None,
                    hops: None,
                },
            )
            .await
            .ok
        );
        assert!(
            !exchange_app(
                &app_socket,
                &AppRequest::Outbox {
                    pass: AppPass::load(&pass_file).unwrap(),
                },
            )
            .await
            .ok
        );
    }

    /// E-17: `access_status` on the desktop app socket needs no pass and no approval, answers
    /// `none`, `pending` or `approved`, and always carries the protocol version, its status and the
    /// features. Nothing else in the answer changes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn desktop_app_socket_access_status_reports_protocol_version_and_features() {
        let (mut a, b) = (Peer::new("A"), Peer::new("B"));
        start_manual_peer(&mut a, &[&b], Vec::new(), false, true).await;
        let app_socket = a.dir.0.join("control.sock.app");
        async fn exchange_json(sock: &Path, request: &Value) -> Response {
            let mut stream = UnixStream::connect(sock).await.unwrap();
            wire::write(&mut stream, request).await.unwrap();
            wire::read::<Response, _>(&mut stream).await.unwrap()
        }
        let status_of = |reply: Response| {
            assert!(reply.ok, "{:?}", reply.error);
            let result = reply.result.unwrap();
            let mut keys: Vec<_> = result.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(
                keys,
                ["features", "protocol_status", "protocol_version", "status"]
            );
            assert_eq!(result["protocol_version"], 1);
            assert_eq!(result["protocol_status"], "preview");
            assert_eq!(result["features"], json!(crate::APP_FEATURES));
            assert_eq!(
                result["features"],
                json!([
                    "send",
                    "queue",
                    "outbox_cancel",
                    "outbox_forget",
                    "inbox",
                    "groups"
                ])
            );
            result["status"].as_str().unwrap().to_owned()
        };

        // No pass at all: `none`, and the version and features are still reported.
        let bare = exchange_json(&app_socket, &json!({"command": "access_status"})).await;
        assert_eq!(status_of(bare), "none");

        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let requested = exchange_json(
            &app_socket,
            &json!({"command": "request_access", "channel": chat}),
        )
        .await;
        let mut requested_result = requested.result.unwrap();
        let request_id: Uuid =
            serde_json::from_value(requested_result["request_id"].take()).unwrap();
        let pass = requested_result["pass"].take();
        let with_pass = json!({"command": "access_status", "pass": pass.clone()});

        assert_eq!(
            status_of(exchange_json(&app_socket, &with_pass).await),
            "pending"
        );
        let unknown = json!({"command": "access_status", "pass": "cd".repeat(32)});
        assert_eq!(
            status_of(exchange_json(&app_socket, &unknown).await),
            "none"
        );
        let approved = a
            .node()
            .request(Request::AppApprove {
                request_id,
                contacts: vec![b.id],
            })
            .await;
        assert!(approved.ok, "{:?}", approved.error);
        // E-37: an owner-only drop reason is never in a real app-socket reply or request.
        a.node()
            .state
            .advertisements
            .lock()
            .unwrap()
            .require_manual(b.id)
            .unwrap();
        let owner_status = a
            .node()
            .request(Request::MailboxDropStatus { contact: b.id })
            .await;
        assert_eq!(owner_status.result.unwrap()["reason"], "manual_only");
        let approved_reply = exchange_json(&app_socket, &with_pass).await;
        assert!(approved_reply.ok, "{:?}", approved_reply.error);
        let approved_text = serde_json::to_string(&approved_reply).unwrap();
        assert!(!approved_text.contains("\"reason\""), "{approved_text}");
        assert!(!approved_text.contains("mailbox"), "{approved_text}");
        assert!(!approved_text.contains("drop"), "{approved_text}");
        assert_eq!(status_of(approved_reply), "approved");
        // An approved app with no contacts is still approved.
        let emptied = a
            .node()
            .request(Request::AppApprove {
                request_id,
                contacts: Vec::new(),
            })
            .await;
        assert!(emptied.ok, "{:?}", emptied.error);
        assert_eq!(
            status_of(exchange_json(&app_socket, &with_pass).await),
            "approved"
        );
        let revoked = a.node().request(Request::AppRevoke { request_id }).await;
        assert!(revoked.ok, "{:?}", revoked.error);
        assert_eq!(
            status_of(exchange_json(&app_socket, &with_pass).await),
            "none"
        );

        // The request keeps the strict rules of every app request: no unknown field, and a pass
        // must be 64 hex characters.
        for bad in [
            json!({"command": "access_status", "channel": "org.example.chat"}),
            json!({"command": "access_status", "pass": "not-a-pass"}),
            json!({"command": "access_status", "pass": null, "extra": 1}),
            json!({"command": "mailbox_drop_status", "pass": pass, "contact": b.id}),
        ] {
            let reply = exchange_json(&app_socket, &bad).await;
            assert!(!reply.ok, "{bad}");
            assert_eq!(
                reply.error.as_deref(),
                Some("invalid or incomplete app request")
            );
        }
        // `pass: null` is the same as no pass.
        let null_pass = exchange_json(
            &app_socket,
            &json!({"command": "access_status", "pass": null}),
        )
        .await;
        assert_eq!(status_of(null_pass), "none");
    }

    async fn app_queue_id(node: &Node, channel: &AppChannel, to: NodeId, text: &str) -> Uuid {
        let queued = node
            .request_for_app(
                channel.clone(),
                &[to],
                AppOperation::Queue {
                    to,
                    message: text.into(),
                    lifetime_ms: Some(60_000),
                    hops: None,
                },
            )
            .await;
        assert!(queued.ok, "{:?}", queued.error);
        queued.result.unwrap()["message_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    /// The `state` of one outbox entry as the owner sees it.
    fn owner_state(node: &Node, id: Uuid) -> String {
        let list = node.state.outbox.lock().unwrap().list();
        list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == id.to_string())
            .map(|e| e["state"].as_str().unwrap().to_owned())
            .unwrap_or_else(|| "gone".into())
    }

    /// D-16: an app cancels and forgets only its own entries. Another app's entry and an unknown id
    /// get exactly the same answer, so an app learns nothing about entries that are not its own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn app_outbox_cancel_and_forget_act_only_on_the_apps_own_entries() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        start_manual_peer(&mut a, &[&b], vec![], false, false).await;
        start_manual_peer(&mut b, &[&a], vec![], false, false).await;
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let notes: AppChannel = "org.example.notes".parse().unwrap();
        let node = a.node();
        // No route: every entry stays queued.
        let mine = app_queue_id(node, &chat, b.id, "chat one").await;
        let theirs = app_queue_id(node, &notes, b.id, "notes one").await;
        let owner_entry = queue_text(node, b.id).await;
        let granted = [b.id];
        let app_call = |app: &AppChannel, operation: AppOperation| {
            node.request_for_app(app.clone(), &granted, operation)
        };

        let unknown_cancel = app_call(
            &chat,
            AppOperation::OutboxCancel {
                message_id: Uuid::new_v4(),
            },
        )
        .await;
        let unknown_forget = app_call(
            &chat,
            AppOperation::OutboxForget {
                message_id: Uuid::new_v4(),
            },
        )
        .await;
        assert!(!unknown_cancel.ok && !unknown_forget.ok);
        for other in [theirs, owner_entry] {
            let cancel = app_call(&chat, AppOperation::OutboxCancel { message_id: other }).await;
            let forget = app_call(&chat, AppOperation::OutboxForget { message_id: other }).await;
            assert!(!cancel.ok && !forget.ok);
            assert_eq!(cancel.error, unknown_cancel.error, "the same answer");
            assert_eq!(forget.error, unknown_forget.error, "the same answer");
            assert_eq!(owner_state(node, other), "queued", "untouched");
        }

        // The owner's rules: forget needs a finished entry, cancel an unsent one.
        let early = app_call(&chat, AppOperation::OutboxForget { message_id: mine }).await;
        assert!(!early.ok);
        let cancelled = app_call(&chat, AppOperation::OutboxCancel { message_id: mine }).await;
        assert!(cancelled.ok, "{:?}", cancelled.error);
        let cancelled = cancelled.result.unwrap();
        assert_eq!(cancelled["state"], "cancelled");
        assert!(cancelled.get("channel").is_none());
        assert!(
            !app_call(&chat, AppOperation::OutboxCancel { message_id: mine })
                .await
                .ok
        );
        let listed = app_call(&chat, AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert_eq!(listed["entries"][0]["state"], "cancelled");
        let forgotten = app_call(&chat, AppOperation::OutboxForget { message_id: mine }).await;
        assert!(forgotten.ok, "{:?}", forgotten.error);
        assert_eq!(forgotten.result.unwrap()["forgotten"], json!(mine));
        assert_eq!(owner_state(node, mine), "gone");
        let listed = app_call(&chat, AppOperation::Outbox {})
            .await
            .result
            .unwrap();
        assert!(listed["entries"].as_array().unwrap().is_empty());
        // Once forgotten, it looks like any unknown id.
        let again = app_call(&chat, AppOperation::OutboxForget { message_id: mine }).await;
        assert_eq!(again.error, unknown_forget.error);

        // The cap: eight places, finished entries included; forgetting gives one back.
        let mut ids = vec![];
        for index in 0..outbox::APP_OUTBOX_PER_APP {
            ids.push(app_queue_id(node, &chat, b.id, &format!("fill {index}")).await);
        }
        let full = app_call(
            &chat,
            AppOperation::Queue {
                to: b.id,
                message: "ninth".into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
        assert!(!full.ok);
        assert!(full.error.unwrap().contains("already has 8 saved sends"));
        assert!(
            app_call(&chat, AppOperation::OutboxCancel { message_id: ids[0] })
                .await
                .ok
        );
        let still_full = app_call(
            &chat,
            AppOperation::Queue {
                to: b.id,
                message: "cancelled still counts".into(),
                lifetime_ms: None,
                hops: None,
            },
        )
        .await;
        assert!(!still_full.ok);
        assert!(
            app_call(&chat, AppOperation::OutboxForget { message_id: ids[0] })
                .await
                .ok
        );
        app_queue_id(node, &chat, b.id, "room again").await;
        // The owner's own cancel and forget still reach any entry.
        assert!(
            node.request(Request::Cancel { message_id: theirs })
                .await
                .ok
        );
        assert!(
            node.request(Request::Forget { message_id: theirs })
                .await
                .ok
        );
    }

    /// D-16: revoking an approved app cancels its waiting outbox entries; denying a pending request
    /// does not. A new approval does not bring cancelled entries back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn revoking_an_app_cancels_its_waiting_entries_and_approval_does_not_restore_them() {
        let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
        let route = |to: &Peer| Route {
            destination: to.id,
            via: to.addr,
            expected_peer: None,
        };
        start_manual_peer(&mut b, &[&a], vec![route(&a)], false, false).await;
        start_manual_peer(&mut a, &[&b], vec![], false, true).await;
        let app_socket = a.dir.0.join("control.sock.app");
        async fn exchange_app(sock: &Path, req: &AppRequest) -> Response {
            let mut stream = UnixStream::connect(sock).await.unwrap();
            wire::write(&mut stream, req).await.unwrap();
            wire::read::<Response, _>(&mut stream).await.unwrap()
        }
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let notes: AppChannel = "org.example.notes".parse().unwrap();
        let node = a.node();
        async fn request_access(sock: &Path, channel: AppChannel) -> (Uuid, AppPass) {
            let result = exchange_app(sock, &AppRequest::RequestAccess { channel })
                .await
                .result
                .unwrap();
            let id: Uuid = serde_json::from_value(result["request_id"].clone()).unwrap();
            let pass: AppPass = serde_json::from_value(result["pass"].clone()).unwrap();
            (id, pass)
        }
        async fn approve(node: &Node, request_id: Uuid, contact: NodeId) {
            let approved = node
                .request(Request::AppApprove {
                    request_id,
                    contacts: vec![contact],
                })
                .await;
            assert!(approved.ok, "{:?}", approved.error);
        }
        // A pass is not `Clone`: copy it through its serialised form.
        fn copy_of(pass: &AppPass) -> AppPass {
            serde_json::from_value(serde_json::to_value(pass).unwrap()).unwrap()
        }
        async fn queue_with(sock: &Path, pass: &AppPass, to: NodeId, text: &str) -> Uuid {
            let queued = exchange_app(
                sock,
                &AppRequest::Queue {
                    pass: copy_of(pass),
                    to,
                    message: text.into(),
                    lifetime_ms: Some(60_000),
                    hops: None,
                },
            )
            .await;
            assert!(queued.ok, "{:?}", queued.error);
            queued.result.unwrap()["message_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        }

        let (chat_request, chat_pass) = request_access(&app_socket, chat.clone()).await;
        approve(node, chat_request, b.id).await;
        let (notes_request, notes_pass) = request_access(&app_socket, notes.clone()).await;
        approve(node, notes_request, b.id).await;
        // A second, pending request for the same channel as the approved chat app.
        let (pending_request, _) = request_access(&app_socket, chat.clone()).await;
        // No route: the entries wait.
        let first = queue_with(&app_socket, &chat_pass, b.id, "chat first").await;
        let second = queue_with(&app_socket, &chat_pass, b.id, "chat second").await;
        let other = queue_with(&app_socket, &notes_pass, b.id, "notes").await;
        let owner_entry = queue_text(node, b.id).await;
        // Entries in other waiting states are cancelled too (in flight and unconfirmed).
        {
            let mut outbox = node.state.outbox.lock().unwrap();
            let sent = |outbox: &mut Outbox, id: Uuid| {
                let now = outbox::now_ms().unwrap();
                outbox.attempt(id, now, None).unwrap();
                assert!(outbox.begin_transmission(id, now).unwrap());
            };
            sent(&mut outbox, second);
        }

        // Denying the pending request is not a revoke of the approved app.
        let denied = node
            .request(Request::AppRevoke {
                request_id: pending_request,
            })
            .await;
        assert!(denied.ok, "{:?}", denied.error);
        assert_eq!(owner_state(node, first), "queued");
        assert_eq!(owner_state(node, second), "in_flight");

        // Revoke while an authorised queue is paused immediately before its save.
        let arrived = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *node.state.queue_pause.lock().unwrap() = Some((arrived.clone(), release.clone()));
        let queue = queue_with(&app_socket, &chat_pass, b.id, "racing revoke");
        let revoke = async {
            arrived.notified().await;
            let revoke = node.request(Request::AppRevoke {
                request_id: chat_request,
            });
            tokio::pin!(revoke);
            tokio::select! {
                biased;
                _ = &mut revoke => panic!("revoke overtook the save"),
                _ = tokio::task::yield_now() => release.notify_one(),
            }
            revoke.await
        };
        let (racing, revoked) = tokio::join!(queue, revoke);
        assert_eq!(owner_state(node, racing), "cancelled");
        assert!(revoked.ok, "{:?}", revoked.error);
        assert_eq!(owner_state(node, first), "cancelled");
        assert_eq!(owner_state(node, second), "cancelled");
        assert_eq!(
            owner_state(node, other),
            "queued",
            "another app is untouched"
        );
        assert_eq!(owner_state(node, owner_entry), "queued", "so is the owner");

        // The owner request Android uses (a revoke made in its own screen, and an uninstall).
        let cancelled = node
            .request(Request::OutboxCancelApp {
                channel: notes.clone(),
            })
            .await;
        assert!(cancelled.ok, "{:?}", cancelled.error);
        assert_eq!(cancelled.result.unwrap()["cancelled"], 1);
        assert_eq!(owner_state(node, other), "cancelled");
        assert_eq!(
            owner_state(node, owner_entry),
            "queued",
            "the owner is untouched"
        );
        let nothing = node
            .request(Request::OutboxCancelApp { channel: notes })
            .await;
        assert_eq!(
            nothing.result.unwrap()["cancelled"],
            0,
            "nothing is left to cancel"
        );

        // A new approval of the same app does not bring them back: they stay cancelled, and only
        // what it queues now is delivered once a route exists.
        let (again_request, again_pass) = request_access(&app_socket, chat.clone()).await;
        approve(node, again_request, b.id).await;
        let fresh = queue_with(&app_socket, &again_pass, b.id, "chat after approval").await;
        assert!(
            node.request(Request::Route {
                to: b.id,
                via: b.addr,
                expected_peer: None,
            })
            .await
            .ok
        );
        wait_for_outbox(node, fresh, "delivered").await;
        assert_eq!(owner_state(node, first), "cancelled");
        assert_eq!(owner_state(node, second), "cancelled");
        let inbox = b
            .node()
            .request(Request::Inbox {
                channel: Some(chat.clone()),
            })
            .await
            .result
            .unwrap();
        assert_eq!(inbox["entries"].as_array().unwrap().len(), 1);

        // Force a failed outbox replacement after the grant file was successfully changed.
        let waiting = queue_with(&app_socket, &notes_pass, b.id, "storage failure").await;
        let file = a.dir.0.join("control.sock.outbox.json");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        let partial = node
            .request(Request::AppRevoke {
                request_id: notes_request,
            })
            .await;
        assert!(
            partial
                .error
                .unwrap()
                .contains("access was revoked, but its waiting sends could not be cancelled now")
        );
        assert!(node.state.authenticate_app(notes_pass).is_err());
        assert_eq!(owner_state(node, waiting), "queued");
    }

    fn minimal_config() -> Config {
        serde_json::from_str(r#"{"name":"n","identity":"i","control_socket":"c"}"#).unwrap()
    }

    // ----- forward secrecy slice 2: hello keys and sessions -----

    // E-19: public relays are dedicated devices only (`src/node/tests/public_relay.rs`).
    mod clean_break;
    mod format_version;
    mod group_catchup;
    mod group_chat_order;
    mod group_invite_receipt;
    mod group_live_retract;
    mod group_member_actions;
    mod group_messages;
    mod group_messages_scoped;
    mod group_network;
    mod group_removal_notice;
    mod group_repair;
    mod group_state;
    mod group_status;
    mod items;
    mod items_store_common;
    mod items_store_e2e;
    mod items_store_in;
    mod items_store_out;
    mod lan_neighbours;
    mod long_text;
    mod moves;
    mod nearby;
    mod nearby_ask;
    mod network_view;
    mod own_messages;
    mod page_ahead;
    mod page_visits;
    mod pages;
    mod personal_chat;
    mod public_relay;
    mod quick_return;
    mod reactions;
    mod replies;
    mod scoped_group;
    mod text_order;

    pub(super) mod invitation_test_support {
        pub(in crate::node) use super::Peer;
        use super::*;

        fn config(peer: &Peer, contacts: &[&Peer], relay: bool, _protected: bool) -> Config {
            Config {
                name: peer.name.clone(),
                identity: peer.dir.0.join("identity.json"),
                control_socket: peer.dir.0.join("control.sock"),
                listen: peer.addr,
                relay,
                contacts: contacts.iter().map(|peer| peer.key).collect(),
                routes: contacts
                    .iter()
                    .map(|peer| Route {
                        destination: peer.id,
                        via: peer.addr,
                        expected_peer: Some(peer.key),
                    })
                    .collect(),
                links: Vec::new(),
                discovery: false,
                powered: true,
                // A node serving a mailbox proves its identity, so a personal node can be a
                // pinned invitation endpoint without public_relay.
                mailbox: (!relay).then_some(crate::mailbox::MailboxConfig {
                    max_wait_ms: 86_400_000,
                    trusted_wall_clock: false,
                    idle_removal_ms: 0,
                }),
                pickup: None,
                mailbox_route: None,
                mailbox_route_contacts: Vec::new(),
                feeds: None,
                forward_secrecy: false,
                strict_contacts: Vec::new(),

                public_relay: relay,
                adapter_socket: None,
                nearby: false,
            }
        }

        pub(in crate::node) async fn start(peer: &mut Peer, contacts: &[&Peer], relay: bool) {
            start_with_transport(peer, contacts, relay, true).await;
        }

        pub(in crate::node) async fn start_with_transport(
            peer: &mut Peer,
            contacts: &[&Peer],
            relay: bool,
            _protected: bool,
        ) {
            let config = config(peer, contacts, relay, _protected);
            let events = peer.events.clone();
            peer.node = Some(
                Node::start(
                    config,
                    Arc::new(move |value| events.lock().unwrap().push(value)),
                )
                .await
                .unwrap(),
            );
        }
        pub(in crate::node) async fn start_adapter(
            peer: &mut Peer,
            contacts: &[&Peer],
            relay: bool,
        ) {
            let mut config = config(peer, contacts, relay, true);
            config.discovery = true;
            config.adapter_socket = Some(peer.dir.0.join("adapter.sock"));
            config.routes = Vec::new();
            config.mailbox = None;
            let events = peer.events.clone();
            peer.node = Some(
                Node::start(
                    config,
                    Arc::new(move |value| events.lock().unwrap().push(value)),
                )
                .await
                .unwrap(),
            );
        }

        pub(in crate::node) fn running(peer: &Peer) -> bool {
            peer.node.is_some()
        }

        /// Connect two peers over their private adapter sockets as a Bluetooth link.
        pub(in crate::node) async fn connect_adapters(a: &Peer, b: &Peer) {
            use tokio::io::AsyncWriteExt;
            let attach = async |peer: &Peer, role, slot: SocketAddr| {
                let mut stream = tokio::net::UnixStream::connect(peer.dir.0.join("adapter.sock"))
                    .await
                    .unwrap();
                let body = serde_json::to_vec(&crate::AdapterAttach {
                    adapter: 1,
                    role,
                    kind: DiscoveryLinkKind::Ble,
                    slot: slot.to_string(),
                    expected_peer: None,
                    transport: None,
                })
                .unwrap();
                stream.write_u32(body.len() as u32).await.unwrap();
                stream.write_all(&body).await.unwrap();
                stream
            };
            let mut left = attach(
                a,
                AdapterRole::Initiator,
                crate::test_ports::free_loopback_addr(),
            )
            .await;
            let mut right = attach(
                b,
                AdapterRole::Responder,
                crate::test_ports::free_loopback_addr(),
            )
            .await;
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut left, &mut right).await;
            });
        }

        pub(in crate::node) async fn start_as_public_relay_error(peer: &Peer) -> String {
            match Node::start(config(peer, &[], true, true), Arc::new(|_| {})).await {
                Ok(node) => {
                    node.shutdown().await.unwrap();
                    panic!("public relay started with pending group state");
                }
                Err(error) => error.to_string(),
            }
        }
        pub(in crate::node) async fn stop(peer: &mut Peer) {
            peer.stop().await;
        }
        pub(in crate::node) fn events_named(peer: &Peer, name: &str) -> Vec<Value> {
            peer.events_named(name)
        }
    }

    mod hello {
        use super::*;

        impl Peer {
            /// Start with manual routes to every given peer, so no discovery is needed.
            pub(super) async fn start_direct(&mut self, peers: &[&Peer], forward_secrecy: bool) {
                self.start_direct_with(peers, forward_secrecy, false).await;
            }

            pub(super) async fn start_direct_with(
                &mut self,
                peers: &[&Peer],
                forward_secrecy: bool,
                app_access: bool,
            ) {
                let routes = peers
                    .iter()
                    .map(|p| Route {
                        destination: p.id,
                        via: p.addr,
                        expected_peer: None,
                    })
                    .collect();
                self.start_custom_with(
                    peers.iter().map(|p| p.key).collect(),
                    routes,
                    forward_secrecy,
                    app_access,
                )
                .await;
            }

            pub(super) async fn start_custom(
                &mut self,
                contacts: Vec<PublicKey>,
                routes: Vec<Route>,
                forward_secrecy: bool,
            ) {
                self.start_custom_with(contacts, routes, forward_secrecy, false)
                    .await;
            }

            async fn start_custom_with(
                &mut self,
                contacts: Vec<PublicKey>,
                routes: Vec<Route>,
                forward_secrecy: bool,
                app_access: bool,
            ) {
                let config = Config {
                    name: self.name.clone(),
                    identity: self.dir.0.join("identity.json"),
                    control_socket: self.dir.0.join("control.sock"),
                    listen: self.addr,
                    relay: true,
                    contacts,
                    routes,
                    links: Vec::new(),
                    discovery: false,
                    powered: true,
                    mailbox: None,
                    pickup: None,
                    mailbox_route: None,
                    mailbox_route_contacts: Vec::new(),
                    feeds: None,
                    forward_secrecy,
                    strict_contacts: Vec::new(),
                    public_relay: false,
                    adapter_socket: None,
                    nearby: false,
                };
                let events = self.events.clone();
                self.node = Some(
                    Node::start_inner(
                        config,
                        Arc::new(move |v| events.lock().unwrap().push(v)),
                        app_access,
                    )
                    .await
                    .unwrap(),
                );
            }

            fn state(&self) -> &Arc<State> {
                &self.node().state
            }

            async fn sessions(&self) -> Value {
                let response = self.node().request(Request::Sessions).await;
                assert!(response.ok, "{:?}", response.error);
                response.result.unwrap()
            }

            fn session_of(sessions: &Value, id: NodeId) -> Option<Value> {
                sessions["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == json!(id))
                    .cloned()
            }

            fn queued_hellos(&self) -> Vec<Value> {
                self.events_named("queued")
                    .into_iter()
                    .filter(|e| e["details"]["kind"] == "hello")
                    .collect()
            }

            fn outbox_entries(&self) -> Vec<Value> {
                self.state().outbox.lock().unwrap().list()["entries"]
                    .as_array()
                    .unwrap()
                    .clone()
            }

            fn sessions_dir(&self) -> PathBuf {
                self.dir.0.join("control.sock.sessions")
            }

            fn session_file_text(&self, contact: NodeId) -> String {
                fs::read_to_string(self.sessions_dir().join(format!("{contact}.json"))).unwrap()
            }
        }

        async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
            timeout(Duration::from_secs(20), async {
                while !condition() {
                    sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
        }

        async fn pair(a_on: bool, b_on: bool) -> (Peer, Peer) {
            let (mut a, mut b) = (Peer::new("A"), Peer::new("B"));
            b.start_direct(&[&a], b_on).await;
            a.start_direct(&[&b], a_on).await;
            (a, b)
        }

        /// The secret of the first hello key A issued, read from its private session file.
        fn first_secret_hex(owner: &Peer, contact: NodeId) -> String {
            let file: Value = serde_json::from_str(&owner.session_file_text(contact)).unwrap();
            file["issued"][0]["secret"].as_str().unwrap().to_string()
        }

        fn everything_visible(peer: &Peer) -> String {
            let events = serde_json::to_string(&*peer.events.lock().unwrap()).unwrap();
            format!("{events}{}", peer.node().status())
        }

        #[tokio::test]
        async fn adding_a_contact_queues_exactly_one_hello_that_completes_by_receipt() {
            let (a, b) = pair(true, true).await;
            wait_until(
                "both sides to hold the other's hello and acknowledge",
                || {
                    [(&a, &b), (&b, &a)].iter().all(|(me, other)| {
                        let status = me.node().status();
                        let view = me.state().sessions.as_ref().unwrap().view(other.id);
                        status["hello_received"].as_u64().unwrap_or(0) >= 1
                            && me.outbox_entries().is_empty()
                            && !view.reoffer_hello
                            && view.newest_acked
                    })
                },
            )
            .await;
            for (me, other) in [(&a, &b), (&b, &a)] {
                // The peer's hello arrived and it speaks the protocol.
                let row = Peer::session_of(&me.sessions().await, other.id).unwrap();
                assert!(row["peer_hello_id"].as_u64().unwrap() >= 1, "{row}");
                assert_eq!(row["peer_speaks_protocol"], true);
                assert_eq!(row["hello_issued_unused"], 1);
                assert_eq!(row["hello_acked"], true);
                // One initial Hello (plus at most one E-123 re-offer of the same confirmed key
                // when the peer's first hello arrived after our receipt), visible as kind hello.
                let queued = me.queued_hellos();
                assert!((1..=2).contains(&queued.len()), "{queued:?}");
                assert_eq!(queued[0]["details"]["state"], "queued");
                assert_eq!(queued[0]["details"]["recipient"], json!(other.id));
                // The receipt completed it, then the driver cleared the finished entry.
                wait_until("the finished hello entry to be cleared", || {
                    me.outbox_entries().is_empty()
                })
                .await;
                let status = me.node().status();
                assert_eq!(status["forward_secrecy"], true);
                assert_eq!(status["receipts"], json!(queued.len() as u64));
                assert_eq!(status["delivered_texts"], 0);
                assert_eq!(status["inbox"]["stored"], 0);
                assert_eq!(status["hello_ignored"], 0);
                assert_eq!(status["sessions"]["live_hello_outbox_entries"], 0);
                assert_eq!(status["sessions"]["keys_unused"], 1);
                let received = me.events_named("hello_received");
                assert!((1..=2).contains(&received.len()), "{received:?}");
                assert_eq!(received[0]["details"]["changed"], true);
                if received.len() == 2 {
                    assert_eq!(received[1]["details"]["changed"], false);
                }
                assert!(me.events_named("text_received").is_empty());
                assert!(me.events_named("app_text_received").is_empty());
                assert_eq!(
                    me.state().inbox.lock().unwrap().list(None)["entries"],
                    json!([])
                );
            }
            // Secrets never reach events, status or the Sessions request.
            for (me, other) in [(&a, &b), (&b, &a)] {
                let secret = first_secret_hex(me, other.id);
                assert!(!everything_visible(me).contains(&secret));
                assert!(!me.sessions().await.to_string().contains(&secret));
            }
            // An acknowledged key is never queued again, however much time passes.
            let queued_before = a.queued_hellos().len();
            let later = outbox::now_ms().unwrap() + 3 * 60 * 60 * 1000;
            a.state()
                .hello_pass(later, std::time::Instant::now())
                .await
                .unwrap();
            assert!(a.outbox_entries().is_empty());
            assert_eq!(a.queued_hellos().len(), queued_before);
            let keys = a.state().sessions.as_ref().unwrap().list(b.id).await;
            assert_eq!(keys.unwrap().unwrap().keys.len(), 1);
        }

        #[tokio::test]
        async fn restarting_the_sender_does_not_create_a_second_hello() {
            let (mut a, b) = pair(true, true).await;
            wait_until("startup hellos to settle", || {
                [(&a, &b), (&b, &a)].iter().all(|(me, other)| {
                    let view = me.state().sessions.as_ref().unwrap().view(other.id);
                    me.node().status()["hello_received"].as_u64().unwrap_or(0) >= 1
                        && me.outbox_entries().is_empty()
                        && !view.reoffer_hello
                        && view.newest_acked
                })
            })
            .await;
            let before = a.session_file_text(b.id);
            let queued_before = a.queued_hellos().len();
            let received_before = b.events_named("hello_received").len();
            a.stop().await;
            a.start_direct(&[&b], true).await;
            sleep(Duration::from_millis(800)).await;
            assert_eq!(
                a.queued_hellos().len(),
                queued_before,
                "no new hello was queued on restart"
            );
            assert_eq!(b.events_named("hello_received").len(), received_before);
            let row = Peer::session_of(&a.sessions().await, b.id).unwrap();
            assert_eq!(row["hello_issued_unused"], 1);
            assert_eq!(
                a.session_file_text(b.id),
                before,
                "state untouched by restart"
            );
            assert!(a.outbox_entries().is_empty());
        }

        #[tokio::test]
        async fn restart_with_an_unacknowledged_hello_does_not_queue_another() {
            // The peer is never up: the first hello stays queued (and survives the restart).
            let (mut a, c) = (Peer::new("A"), Peer::new("C"));
            a.start_direct(&[&c], true).await;
            wait_until("the first hello", || a.queued_hellos().len() == 1).await;
            a.stop().await;
            a.start_direct(&[&c], true).await;
            sleep(Duration::from_millis(600)).await;
            assert_eq!(a.queued_hellos().len(), 1, "the restart queued nothing new");
            let entries = a.outbox_entries();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["kind"], "hello");
            let keys = a.state().sessions.as_ref().unwrap().list(c.id).await;
            assert_eq!(keys.unwrap().unwrap().keys.len(), 1);
        }

        #[tokio::test]
        async fn switch_on_sender_and_switch_off_receiver_complete_without_state() {
            let (a, b) = pair(true, false).await;
            wait_until("b to count the ignored hello", || {
                b.node().status()["hello_ignored"] == 1
            })
            .await;
            // b acknowledged it, so a's entry completes and is cleared and its key is acked.
            wait_until("a's key to be acknowledged", || {
                a.state().sessions.as_ref().unwrap().view(b.id).newest_acked
            })
            .await;
            wait_until("a's hello entry to be cleared", || {
                a.outbox_entries().is_empty()
            })
            .await;
            assert_eq!(b.events_named("hello_ignored").len(), 1);
            assert!(b.events_named("hello_received").is_empty());
            let status = b.node().status();
            assert_eq!(status["forward_secrecy"], false);
            assert_eq!(status["sessions"], json!({"enabled":false}));
            assert_eq!(status["inbox"]["stored"], 0);
            assert_eq!(status["delivered_texts"], 0);
            assert_eq!(status["receipts"], 0);
            // b stores nothing: no sessions directory exists and the request lists nothing.
            assert!(!b.sessions_dir().exists());
            assert_eq!(
                b.sessions().await,
                json!({"forward_secrecy":false,"sessions":[]})
            );
            // And it never sent a hello of its own.
            assert!(b.queued_hellos().is_empty());
            assert!(b.outbox_entries().is_empty());
            assert!(a.events_named("hello_received").is_empty());
            let row = Peer::session_of(&a.sessions().await, b.id).unwrap();
            assert_eq!(row["peer_hello_id"], Value::Null);
            assert_eq!(row["peer_speaks_protocol"], false);
        }

        #[tokio::test]
        async fn switch_off_sender_never_sends_a_hello_to_a_switch_on_receiver() {
            let (a, b) = pair(false, true).await;
            // b offers its key; a (off) ignores and acknowledges it. a never sends one.
            wait_until("a to ignore b's hello", || {
                a.node().status()["hello_ignored"] == 1
            })
            .await;
            sleep(Duration::from_millis(500)).await;
            assert!(a.queued_hellos().is_empty());
            assert!(a.outbox_entries().is_empty());
            assert!(b.events_named("hello_received").is_empty());
            let row = Peer::session_of(&b.sessions().await, a.id).unwrap();
            assert_eq!(row["peer_hello_id"], Value::Null);
            assert_eq!(row["peer_speaks_protocol"], false);
            assert!(!a.sessions_dir().exists());
        }

        fn view_of(me: &Peer, other: &Peer) -> crate::sessions::ContactView {
            me.state().sessions.as_ref().unwrap().view(other.id)
        }

        async fn say(from: &Peer, to: &Peer, message: &str) {
            let request = Request::Send {
                to: to.id,
                message: message.into(),
                timeout_ms: 5000,
                channel: None,
                reply: None,
            };
            let sent = from.node().request(request).await;
            assert!(sent.ok, "{:?}", sent.error);
        }

        /// The offered keys in the session file, without when and in which envelopes they went.
        fn offered_keys(me: &Peer, other: &Peer) -> Vec<Value> {
            let file: Value = serde_json::from_str(&me.session_file_text(other.id)).unwrap();
            let mut keys = file["issued"].as_array().unwrap().clone();
            for key in &mut keys {
                let key = key.as_object_mut().unwrap();
                key.remove("envelopes");
                key.remove("last_queued_ms");
                key.remove("acked");
            }
            keys
        }

        /// Both have the switch on now and start; the clock is not moved.
        async fn session_starts(a: &mut Peer, b: &mut Peer) {
            a.start_direct(&[&*b], true).await;
            b.start_direct(&[&*a], true).await;
            let (a, b) = (&*a, &*b);
            wait_until("one offer to arrive", || {
                view_of(a, b).peer_speaks_protocol || view_of(b, a).peer_speaks_protocol
            })
            .await;
            for (from, to) in [(a, b), (b, a), (a, b), (b, a)] {
                say(from, to, "hello").await;
            }
            for (me, other) in [(a, b), (b, a)] {
                let row = Peer::session_of(&me.sessions().await, other.id).unwrap();
                assert_eq!(row["session"], "established", "{row}");
            }
        }

        /// E-119: B's offer was confirmed and thrown away by A, which had the switch off; A's own
        /// offer waited and was dropped by a start with the switch off.
        #[tokio::test]
        async fn a_session_starts_after_one_offer_was_ignored_and_one_was_dropped() {
            let (mut a, mut b) = pair(false, true).await;
            wait_until("b's offer to be confirmed", || view_of(&b, &a).newest_acked).await;
            assert_eq!(a.node().status()["hello_ignored"], 1);
            b.stop().await;
            a.stop().await;
            a.start_direct(&[&b], true).await;
            wait_until("a's offer to wait", || a.queued_hellos().len() == 1).await;
            a.stop().await;
            a.start_direct(&[&b], false).await;
            assert!(a.outbox_entries().is_empty(), "dropped");
            a.stop().await;
            let keys = (offered_keys(&a, &b), offered_keys(&b, &a));
            assert_eq!((keys.0.len(), keys.1.len()), (1, 1));

            session_starts(&mut a, &mut b).await;
        }

        /// E-119: both offers were confirmed and thrown away, at different times.
        #[tokio::test]
        async fn a_session_starts_after_both_offers_were_confirmed_and_ignored() {
            let (mut a, mut b) = pair(false, true).await;
            wait_until("b's offer to be confirmed", || view_of(&b, &a).newest_acked).await;
            b.stop().await;
            a.stop().await;
            b.start_direct(&[&a], false).await;
            a.start_direct(&[&b], true).await;
            wait_until("a's offer to be confirmed", || view_of(&a, &b).newest_acked).await;
            assert_eq!(b.node().status()["hello_ignored"], 1);
            a.stop().await;
            b.stop().await;

            session_starts(&mut a, &mut b).await;
        }

        /// E-119: with the contact away, every start finds the offer that waits and adds none.
        #[tokio::test]
        async fn ten_starts_with_the_contact_away_leave_one_offer() {
            let (mut a, c) = (Peer::new("A"), Peer::new("C"));
            let mut first = None;
            for _ in 0..10 {
                a.start_direct(&[&c], true).await;
                wait_until("the offer of this start", || {
                    a.state().hello_offered.lock().unwrap().contains(&c.id)
                })
                .await;
                let now = outbox::now_ms().unwrap();
                a.state()
                    .hello_pass(now, std::time::Instant::now())
                    .await
                    .unwrap();
                let entries = a.outbox_entries();
                assert_eq!(entries.len(), 1, "{entries:?}");
                let this = (entries[0]["message_id"].clone(), offered_keys(&a, &c));
                assert_eq!(
                    *first.get_or_insert(this.clone()),
                    this,
                    "the same offer and key"
                );
                a.stop().await;
            }
            assert_eq!(a.queued_hellos().len(), 1);
        }

        /// E-119: a contact who keeps the switch off gets one offer per start, of the same key
        /// with the same age, and messages arrive all the same.
        #[tokio::test]
        async fn a_contact_who_ignores_the_offer_gets_one_per_start() {
            let (mut a, b) = pair(true, false).await;
            let mut first = None;
            for start in 1..=3 {
                wait_until("the offer of this start to be ignored", || {
                    b.node().status()["hello_ignored"] == start
                })
                .await;
                wait_until("the confirmed offer to be cleared", || {
                    view_of(&a, &b).newest_acked && a.outbox_entries().is_empty()
                })
                .await;
                // Also hours later, while it runs.
                for hours in [0, 2, 30] {
                    let now = outbox::now_ms().unwrap() + hours * 60 * 60 * 1000;
                    a.state()
                        .hello_pass(now, std::time::Instant::now())
                        .await
                        .unwrap();
                }
                assert!(a.outbox_entries().is_empty());
                assert_eq!(a.queued_hellos().len() as u64, start);
                say(&a, &b, "still arrives").await;
                assert_eq!(b.node().status()["inbox"]["stored"], start);
                let keys = offered_keys(&a, &b);
                assert_eq!(
                    *first.get_or_insert(keys.clone()),
                    keys,
                    "no new key, no new age"
                );
                a.stop().await;
                a.start_direct(&[&b], true).await;
            }
        }

        /// E-119: with a session running, a start offers nothing again and changes nothing.
        #[tokio::test]
        async fn a_restart_leaves_a_running_session_untouched() {
            let (mut a, b) = pair(true, true).await;
            wait_until("both offers to arrive", || {
                view_of(&a, &b).peer_speaks_protocol && view_of(&b, &a).peer_speaks_protocol
            })
            .await;
            for (from, to) in [(&a, &b), (&b, &a), (&a, &b)] {
                say(from, to, "hello").await;
            }
            wait_until("everything to be confirmed", || {
                view_of(&a, &b).newest_acked && a.outbox_entries().is_empty()
            })
            .await;
            let (file, offers) = (a.session_file_text(b.id), a.queued_hellos().len());
            a.stop().await;
            a.start_direct(&[&b], true).await;
            sleep(Duration::from_millis(800)).await;
            let now = outbox::now_ms().unwrap();
            a.state()
                .hello_pass(now, std::time::Instant::now())
                .await
                .unwrap();
            assert_eq!(a.session_file_text(b.id), file);
            assert_eq!(a.queued_hellos().len(), offers);
            say(&b, &a, "on the same session").await;
            let row = Peer::session_of(&a.sessions().await, b.id).unwrap();
            assert_eq!(row["session"], "established");
        }

        /// An offer goes behind a waiting message before the 2-minute anti-starvation threshold.
        #[tokio::test]
        async fn a_waiting_offer_goes_behind_waiting_messages() {
            let (mut a, c) = (Peer::new("A"), Peer::new("C"));
            a.start_direct(&[&c], true).await;
            wait_until("the offer", || a.outbox_entries().len() == 1).await;
            let queued = a
                .node()
                .request(Request::Queue {
                    to: c.id,
                    message: "first".into(),
                    ttl_ms: 60 * 60 * 1000,
                    channel: None,
                    reply: None,
                })
                .await;
            assert!(queued.ok, "{:?}", queued.error);
            a.stop().await;
            // Read as the next start does; nothing sends from it here. Past the 30 s retry pause,
            // well under HELLO_DEFER_MAX_MS (2 minutes).
            let path = a.dir.0.join("control.sock.outbox.json");
            let mut outbox = outbox::Outbox::open(path, a.id, outbox::now_ms().unwrap()).unwrap();
            let later = outbox::now_ms().unwrap() + 40_000;
            let next = outbox.ready(later).unwrap().unwrap();
            assert!(
                next.kind == outbox::EntryKind::Message,
                "the offer went first"
            );
        }

        /// E-123 (2): if A had changing keys off when B's offer arrived and later turns changing
        /// keys on while B keeps running, B re-offers its confirmed newest key once more when A's
        /// first hello arrives. A's very first text then starts a changing-keys session without
        /// waiting for B to write first, and no hello loop occurs.
        #[tokio::test]
        async fn first_hello_after_switch_off_triggers_one_reoffer_and_no_loop() {
            let (mut a, b) = pair(false, true).await;
            wait_until("b's offer to be confirmed and ignored by a", || {
                a.node().status()["hello_ignored"] == 1
                    && view_of(&b, &a).newest_acked
                    && b.outbox_entries().is_empty()
            })
            .await;
            assert_eq!(b.queued_hellos().len(), 1);
            let b_keys_before = offered_keys(&b, &a);
            // A turns changing keys on while B stays running (no restart on B).
            a.stop().await;
            a.start_direct(&[&b], true).await;
            // B receives A's first hello and offers its confirmed newest key once more to A.
            wait_until("both sides to hold the other's hello and settle", || {
                view_of(&a, &b).peer_speaks_protocol
                    && view_of(&b, &a).peer_speaks_protocol
                    && view_of(&a, &b).peer_hello_id.is_some()
                    && view_of(&b, &a).peer_hello_id.is_some()
                    && a.outbox_entries().is_empty()
                    && b.outbox_entries().is_empty()
                    && !view_of(&a, &b).reoffer_hello
                    && !view_of(&b, &a).reoffer_hello
            })
            .await;
            // B re-offered the exact same key (no new key issued) and stopped: no loop.
            assert_eq!(offered_keys(&b, &a), b_keys_before);
            assert_eq!(
                b.queued_hellos().len(),
                2,
                "initial offer plus one re-offer"
            );
            let a_queued = a.queued_hellos().len();
            assert!(
                (1..=2).contains(&a_queued),
                "bounded offers on a: {a_queued}"
            );
            // Further passes and duplicate hellos trigger nothing more.
            let later = outbox::now_ms().unwrap() + 2 * 60 * 60 * 1000;
            for peer in [&a, &b] {
                peer.state()
                    .hello_pass(later, std::time::Instant::now())
                    .await
                    .unwrap();
            }
            assert_eq!(b.queued_hellos().len(), 2);
            assert_eq!(a.queued_hellos().len(), a_queued);
            // A writes FIRST (before B writes anything): immediately uses changing keys.
            say(&a, &b, "first text from a").await;
            let row_a = Peer::session_of(&a.sessions().await, b.id).unwrap();
            let row_b = Peer::session_of(&b.sessions().await, a.id).unwrap();
            assert_eq!(row_a["conversation"], "secure", "{row_a}");
            assert_eq!(row_b["conversation"], "secure", "{row_b}");
            assert_eq!(row_b["session"], "established", "{row_b}");
        }

        /// E-123 (2): if the node restarts after recording a contact's first hello and before the
        /// hello driver queues the one-time re-offer, the durable `reoffer_hello` flag survives the
        /// restart, queues the confirmed key on startup, and clears itself from disk once queued.
        #[tokio::test]
        async fn pending_first_hello_reoffer_survives_restart_before_queueing() {
            let (mut a, mut b) = pair(false, true).await;
            wait_until("b's offer to be confirmed and ignored by a", || {
                a.node().status()["hello_ignored"] == 1
                    && view_of(&b, &a).newest_acked
                    && b.outbox_entries().is_empty()
            })
            .await;
            // Stop both before A turns changing keys on.
            a.stop().await;
            b.stop().await;
            // Simulate B recording A's first hello and crashing before the hello driver runs:
            // `peer_speaks_protocol` and `reoffer_hello` are saved atomically in the session file.
            let store = SessionStore::open(b.sessions_dir(), b.id, MAX_CONTACTS).unwrap();
            let a_hello_pub = [0x42; 32];
            assert!(
                store
                    .record_peer_hello(
                        a.id,
                        1,
                        a_hello_pub,
                        Uuid::new_v4(),
                        outbox::now_ms().unwrap()
                    )
                    .await
                    .unwrap()
            );
            assert!(store.view(a.id).reoffer_hello);
            assert!(b.session_file_text(a.id).contains("\"reoffer_hello\":true"));
            drop(store);

            // Start A with changing keys on and restart B: B's startup pass sees durable
            // `reoffer_hello`, queues its confirmed key once more, clears the flag, and A gets it.
            a.start_direct(&[&b], true).await;
            b.start_direct(&[&a], true).await;
            wait_until("b to deliver its survived re-offer to a", || {
                view_of(&a, &b).peer_hello_id.is_some()
                    && !view_of(&b, &a).reoffer_hello
                    && b.outbox_entries().is_empty()
            })
            .await;
            assert!(
                !b.session_file_text(a.id).contains("reoffer_hello"),
                "reoffer_hello is omitted from disk once cleared"
            );
            say(&a, &b, "after restart re-offer").await;
            let row_b = Peer::session_of(&b.sessions().await, a.id).unwrap();
            assert_eq!(row_b["conversation"], "secure", "{row_b}");
            assert_eq!(row_b["session"], "established", "{row_b}");
        }

        /// A Hello forged by `from` for `to` (nothing is sent: tests deliver it themselves).
        fn forged_hello(from: &Peer, to: &Peer, id: u64, fill: u8) -> Envelope {
            from.state()
                .identity
                .seal(
                    to.key,
                    Payload::Hello {
                        id,
                        hk_public: [fill; 32],
                    },
                )
                .unwrap()
        }

        #[tokio::test]
        async fn every_duplicate_form_of_an_accepted_hello_is_receipted_and_changes_nothing() {
            // a is switch-off, so only the forged envelopes reach b.
            let (a, b) = pair(false, true).await;
            // Also wait for b's own bookkeeping: once a receipts b's Hello, b's hello driver marks
            // that key acknowledged in b's session file, which the comparison below must not see.
            wait_until("startup traffic to settle", || {
                a.node().status()["hello_ignored"] == 1
                    && b.state().sessions.as_ref().unwrap().view(a.id).newest_acked
                    && b.outbox_entries().is_empty()
            })
            .await;
            let seal = |payload| a.state().identity.seal(b.key, payload).unwrap();
            let hello = forged_hello(&a, &b, 10, 0xaa);
            b.state().received(hello.clone()).await.unwrap();
            // E-123: a's first hello triggers one re-offer of b's confirmed newest key; wait for
            // it to be ignored and cleared before comparing duplicate-form bookkeeping.
            wait_until("b's first-hello re-offer to settle", || {
                a.node().status()["hello_ignored"] == 2
                    && b.outbox_entries().is_empty()
                    && !view_of(&b, &a).reoffer_hello
            })
            .await;
            let after_first = b.session_file_text(a.id);
            assert_eq!(
                Peer::session_of(&b.sessions().await, a.id).unwrap()["peer_hello_id"],
                10
            );
            let receipts = |peer: &Peer| {
                peer.events_named("originated")
                    .iter()
                    .filter(|e| e["details"]["destination"] == json!(a.id))
                    .count()
            };
            let mut expected = receipts(&b);
            assert!(expected >= 1, "the first hello was receipted");
            // The receipt was lost: the sender recovers in three forms, each answered again.
            // (a) the same envelope again.
            b.state().received(hello.clone()).await.unwrap();
            expected += 1;
            assert_eq!(receipts(&b), expected, "same envelope");
            // (b) a Redelivery wrapper around it: must not touch the inbox.
            let redelivery = seal(Payload::Redelivery {
                packet: hello.clone(),
            });
            b.state().received(redelivery).await.unwrap();
            expected += 1;
            assert_eq!(receipts(&b), expected, "redelivery");
            assert_eq!(b.events_named("redelivery_received").len(), 1);
            // (c) a receipt request naming the Hello.
            b.state()
                .received(seal(Payload::ReceiptRequest {
                    message_id: hello.id,
                }))
                .await
                .unwrap();
            expected += 1;
            assert_eq!(receipts(&b), expected, "receipt request");
            let requested = b.events_named("receipt_requested");
            assert_eq!(requested.last().unwrap()["details"]["known"], true);
            // A request for an unknown id is not answered.
            b.state()
                .received(seal(Payload::ReceiptRequest {
                    message_id: Uuid::new_v4(),
                }))
                .await
                .unwrap();
            assert_eq!(receipts(&b), expected, "unknown id");
            assert_eq!(
                b.events_named("receipt_requested").last().unwrap()["details"]["known"],
                false
            );
            // None of it changed anything, and nothing entered the inbox.
            assert_eq!(b.session_file_text(a.id), after_first);
            assert_eq!(b.node().status()["inbox"]["stored"], 0);
            assert_eq!(b.node().status()["delivered_texts"], 0);
            // An older hello id after a newer one changes nothing but is still receipted.
            let older = forged_hello(&a, &b, 3, 0xbb);
            b.state().received(older.clone()).await.unwrap();
            expected += 1;
            assert_eq!(receipts(&b), expected, "older id receipted");
            let changed: Vec<_> = b
                .events_named("hello_received")
                .iter()
                .map(|e| e["details"]["changed"].clone())
                .collect();
            assert_eq!(changed.last().unwrap(), &json!(false));
            let row = Peer::session_of(&b.sessions().await, a.id).unwrap();
            assert_eq!(row["peer_hello_id"], 10);
            // The older one is remembered too, so its own duplicates are answered.
            b.state()
                .received(seal(Payload::ReceiptRequest {
                    message_id: older.id,
                }))
                .await
                .unwrap();
            expected += 1;
            assert_eq!(receipts(&b), expected);
            // A newer id replaces the key.
            b.state()
                .received(forged_hello(&a, &b, 11, 0xcc))
                .await
                .unwrap();
            assert_eq!(
                Peer::session_of(&b.sessions().await, a.id).unwrap()["peer_hello_id"],
                11
            );
        }

        #[tokio::test]
        async fn a_redelivered_hello_is_receipted_and_ignored_by_a_switch_off_node() {
            let (a, b) = pair(true, false).await;
            // The counter moves before the receipt goes out: wait for the receipt as well.
            wait_until("b to count and receipt the first hello", || {
                b.node().status()["hello_ignored"] == 1 && !b.events_named("originated").is_empty()
            })
            .await;
            let hello = forged_hello(&a, &b, 77, 0xdd);
            let redelivery = a
                .state()
                .identity
                .seal(
                    b.key,
                    Payload::Redelivery {
                        packet: hello.clone(),
                    },
                )
                .unwrap();
            let before = b
                .events_named("originated")
                .iter()
                .filter(|e| e["details"]["destination"] == json!(a.id))
                .count();
            b.state().received(redelivery).await.unwrap();
            assert_eq!(b.node().status()["hello_ignored"], 2);
            assert_eq!(b.node().status()["inbox"]["stored"], 0);
            let after = b
                .events_named("originated")
                .iter()
                .filter(|e| e["details"]["destination"] == json!(a.id))
                .count();
            assert_eq!(after, before + 1, "a receipt for the original hello");
            assert!(!b.sessions_dir().exists());
        }

        #[tokio::test]
        async fn mailbox_pickup_never_saves_a_hello() {
            // Pickup uses `save_text`, which only accepts text: a Hello in a sealed mailbox copy
            // would be refused and never stored (no mailbox deposit of Hellos exists anyway).
            let (a, b) = pair(false, true).await;
            let hello = forged_hello(&a, &b, 5, 0xee);
            assert!(b.state().save_text(a.key, &hello, None, false).is_err());
            assert_eq!(b.node().status()["inbox"]["stored"], 0);
            assert!(
                Peer::session_of(&b.sessions().await, a.id)
                    .is_none_or(|row| row["peer_hello_id"].is_null())
            );
        }

        fn contact_keys(count: usize) -> Vec<PublicKey> {
            (0..count)
                .map(|_| Identity::generate().unwrap().public_key())
                .collect()
        }

        async fn many_contacts(dir: &TestDirectory, contacts: &[PublicKey]) -> Node {
            let identity = dir.0.join("identity.json");
            if !identity.exists() {
                storage::save_identity(&identity, &Identity::generate().unwrap()).unwrap();
            }
            let config = Config {
                name: "many".into(),
                identity,
                control_socket: dir.0.join("control.sock"),
                listen: default_listen(),
                relay: true,
                contacts: contacts.to_vec(),
                routes: Vec::new(),
                links: Vec::new(),
                discovery: false,
                powered: true,
                mailbox: None,
                pickup: None,
                mailbox_route: None,
                mailbox_route_contacts: Vec::new(),
                feeds: None,
                forward_secrecy: true,
                strict_contacts: Vec::new(),

                public_relay: false,
                adapter_socket: None,
                nearby: false,
            };
            Node::start(config, Arc::new(|_| {})).await.unwrap()
        }

        fn hello_count(node: &Node) -> usize {
            node.state
                .outbox
                .lock()
                .unwrap()
                .hello_entries(outbox::now_ms().unwrap())
                .iter()
                .filter(|entry| entry.live)
                .count()
        }

        #[tokio::test]
        async fn seventy_contacts_queue_at_most_eight_hellos_and_leave_sixteen_slots_free() {
            let dir = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
            storage::private_directory(&dir.0).unwrap();
            let contacts = contact_keys(70);
            let node = many_contacts(&dir, &contacts).await;
            wait_until("the startup pass", || hello_count(&node) == HELLO_MAX_LIVE).await;
            // Many more passes (a wake per contact, a restart) change nothing.
            for _ in 0..5 {
                node.state
                    .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                    .await
                    .unwrap();
            }
            assert_eq!(hello_count(&node), HELLO_MAX_LIVE);
            assert!(node.state.outbox.lock().unwrap().free_slots() >= HELLO_RESERVE_SLOTS);
            // User messages still fit: fill the outbox to its capacity minus nothing taken by us.
            let free = node.state.outbox.lock().unwrap().free_slots();
            assert_eq!(free, outbox::CAPACITY - HELLO_MAX_LIVE);
            // Restart: no duplicates, still 8.
            let status_before = node.status()["sessions"]["keys_unused"].clone();
            node.shutdown().await.unwrap();
            let node = many_contacts(&dir, &contacts).await;
            sleep(Duration::from_millis(600)).await;
            assert_eq!(hello_count(&node), HELLO_MAX_LIVE);
            assert_eq!(node.status()["sessions"]["keys_unused"], status_before);
            // Only contacts that were offered a key hold one.
            assert_eq!(
                node.state.sessions.as_ref().unwrap().summary()["contacts_with_keys"],
                HELLO_MAX_LIVE
            );
            node.shutdown().await.unwrap();
        }

        fn live_hello_recipients(peer: &Peer) -> HashSet<NodeId> {
            peer.state()
                .outbox
                .lock()
                .unwrap()
                .hello_entries(outbox::now_ms().unwrap())
                .iter()
                .filter(|entry| entry.live)
                .map(|entry| entry.recipient)
                .collect()
        }

        /// A node with eight contacts nobody can reach, each holding a live Hello.
        async fn eight_stuck(young_limit_ms: u64) -> (Peer, Vec<PublicKey>) {
            let mut a = Peer::new("A");
            let stuck = contact_keys(HELLO_MAX_LIVE);
            a.start_custom(stuck.clone(), Vec::new(), true).await;
            a.state()
                .hello_preempt_min_age_ms
                .store(young_limit_ms, Ordering::Relaxed);
            wait_until("eight live hellos", || {
                live_hello_recipients(&a).len() == HELLO_MAX_LIVE
            })
            .await;
            (a, stuck)
        }

        #[tokio::test]
        async fn a_reachable_new_contact_preempts_one_of_eight_stuck_hellos() {
            let (a, stuck) = eight_stuck(0).await;
            let before = live_hello_recipients(&a);
            let mut c = Peer::new("C");
            c.start_custom(
                vec![a.key],
                vec![Route {
                    destination: a.id,
                    via: a.addr,
                    expected_peer: None,
                }],
                false,
            )
            .await;
            // Route first, then add: the add wakes the driver at once (not the 60 s tick).
            let routed = a
                .node()
                .request(Request::Route {
                    to: c.id,
                    via: c.addr,
                    expected_peer: None,
                })
                .await;
            assert!(routed.ok, "{:?}", routed.error);
            let started = std::time::Instant::now();
            let added = a
                .node()
                .request(Request::AddContact { public_key: c.key })
                .await;
            assert!(added.ok, "{:?}", added.error);
            wait_until("c to receive its hello", || {
                c.node().status()["hello_ignored"] == 1
            })
            .await;
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "{:?}",
                started.elapsed()
            );
            wait_until("c's key to be acknowledged", || {
                a.state().sessions.as_ref().unwrap().view(c.id).newest_acked
            })
            .await;
            // Exactly one stuck contact lost its live entry; its key is still there, still
            // unacknowledged and not duplicated; nothing else changed.
            let preempted = a.events_named("hello_preempted");
            assert_eq!(preempted.len(), 1, "{preempted:?}");
            let lost = &preempted[0]["details"]["contact"];
            let after = live_hello_recipients(&a);
            assert_eq!(after.len(), HELLO_MAX_LIVE - 1);
            assert!(before.iter().filter(|id| !after.contains(id)).count() == 1);
            assert!(!after.contains(&c.id), "c's finished entry was cleared");
            let sessions = a.state().sessions.as_ref().unwrap();
            for key in &stuck {
                let id = key.node_id();
                let keys = sessions.list(id).await.unwrap().unwrap().keys;
                assert_eq!(keys.len(), 1, "no second key");
                assert!(!keys[0].acked);
                assert_eq!(keys[0].envelopes.len(), 1, "queued exactly once");
                if json!(id) == *lost {
                    assert!(!after.contains(&id));
                }
            }
            assert_eq!(a.queued_hellos().len(), HELLO_MAX_LIVE + 1);
            assert_eq!(a.events_named("outbox_error").len(), 0);
        }

        #[tokio::test]
        async fn nothing_is_preempted_without_a_never_offered_contact() {
            let (a, _stuck) = eight_stuck(0).await;
            let before = a.outbox_entries();
            assert_eq!(before.len(), HELLO_MAX_LIVE);
            for _ in 0..3 {
                a.state()
                    .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                    .await
                    .unwrap();
            }
            assert_eq!(a.outbox_entries().len(), HELLO_MAX_LIVE);
            let ids = |entries: &[Value]| -> HashSet<String> {
                entries
                    .iter()
                    .map(|e| e["message_id"].as_str().unwrap().to_string())
                    .collect()
            };
            assert_eq!(ids(&before), ids(&a.outbox_entries()));
            assert!(a.events_named("hello_preempted").is_empty());
            assert_eq!(a.queued_hellos().len(), HELLO_MAX_LIVE);
        }

        #[tokio::test]
        async fn a_young_hello_is_not_preempted_with_the_default_minimum_age() {
            let (a, _stuck) = eight_stuck(HELLO_PREEMPT_MIN_AGE_MS).await;
            let newcomer = Identity::generate().unwrap().public_key();
            let added = a
                .node()
                .request(Request::AddContact {
                    public_key: newcomer,
                })
                .await;
            assert!(added.ok);
            sleep(Duration::from_millis(500)).await;
            a.state()
                .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                .await
                .unwrap();
            assert!(a.events_named("hello_preempted").is_empty());
            assert_eq!(a.outbox_entries().len(), HELLO_MAX_LIVE);
            // The newcomer is not skipped for good: no key was issued, it simply waits its turn.
            assert_eq!(
                a.state()
                    .sessions
                    .as_ref()
                    .unwrap()
                    .view(newcomer.node_id())
                    .keys,
                0
            );
        }

        /// E-123 (3): eight absent contacts hold all offer places; an already-offered contact
        /// (`never_offered == false`) cannot preempt while absent, then comes in reach and takes
        /// the oldest absent contact's slot. In-reach contacts are never evicted by other contacts.
        #[tokio::test]
        async fn in_reach_contact_preempts_oldest_absent_hello_and_never_evicts_in_reach() {
            let (mut a, mut b, mut c) = (Peer::new("A"), Peer::new("B"), Peer::new("C"));
            c.start_custom(
                vec![a.key, b.key],
                vec![
                    Route {
                        destination: a.id,
                        via: a.addr,
                        expected_peer: None,
                    },
                    Route {
                        destination: b.id,
                        via: b.addr,
                        expected_peer: None,
                    },
                ],
                false,
            )
            .await;
            // First run: A offers its key to C (C has changing keys off, so it confirms and
            // ignores it). Now C has `never_offered() == false` and `peer_speaks_protocol == false`.
            a.start_direct(&[&c], true).await;
            wait_until("c's initial offer to be confirmed", || {
                c.node().status()["hello_ignored"] == 1
                    && view_of(&a, &c).newest_acked
                    && a.outbox_entries().is_empty()
            })
            .await;
            a.stop().await;

            // Restart A with 8 absent contacts + C, all without routes. The 8 absent contacts have
            // never been offered so driver_order visits them first and fills all 8 live offer slots.
            let stuck = contact_keys(HELLO_MAX_LIVE);
            let mut all_contacts = stuck.clone();
            all_contacts.push(c.key);
            a.start_custom(all_contacts, Vec::new(), true).await;
            a.state()
                .hello_preempt_min_age_ms
                .store(0, Ordering::Relaxed);
            wait_until("eight absent hellos fill the offer slots", || {
                live_hello_recipients(&a).len() == HELLO_MAX_LIVE
            })
            .await;
            assert!(!live_hello_recipients(&a).contains(&c.id));
            // While C is absent (`never_offered() == false`), another pass does NOT preempt.
            a.state()
                .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                .await
                .unwrap();
            assert!(a.events_named("hello_preempted").is_empty());

            // Record which absent contact holds the oldest live Hello.
            let oldest_absent = a
                .state()
                .outbox
                .lock()
                .unwrap()
                .hello_entries(outbox::now_ms().unwrap())
                .into_iter()
                .filter(|entry| entry.live)
                .min_by_key(|entry| (entry.created_at_ms, entry.id))
                .unwrap()
                .recipient;

            // Now bring C in reach via a route: A immediately wakes and evicts the oldest absent
            // contact's offer slot so C receives its startup re-offer without waiting 24 hours.
            let routed = a
                .node()
                .request(Request::Route {
                    to: c.id,
                    via: c.addr,
                    expected_peer: None,
                })
                .await;
            assert!(routed.ok, "{:?}", routed.error);
            wait_until("c to receive its offer after coming in reach", || {
                c.node().status()["hello_ignored"] == 2
            })
            .await;
            let preempted = a.events_named("hello_preempted");
            assert_eq!(preempted.len(), 1, "{preempted:?}");
            assert_eq!(preempted[0]["details"]["contact"], json!(oldest_absent));
            assert_eq!(preempted[0]["details"]["for"], json!(c.id));
            assert!(!live_hello_recipients(&a).contains(&oldest_absent));

            // Dead static routes (`127.0.0.1:1`) are NOT protected as live nearby reach: when 8
            // contacts with dead static routes hold all 8 slots, reachable C preempts the oldest
            // one and the evicted dead route does NOT thrash back in on subsequent passes.
            let dead_eight = contact_keys(HELLO_MAX_LIVE);
            let dead_addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
            let routes: Vec<Route> = dead_eight
                .iter()
                .map(|key| Route {
                    destination: key.node_id(),
                    via: dead_addr,
                    expected_peer: None,
                })
                .collect();
            let mut nine = dead_eight.clone();
            nine.push(c.key);
            // First give C an offered key on B so C has `never_offered() == false`.
            b.start_direct(&[&c], true).await;
            wait_until("b's initial offer to c confirmed", || {
                c.node().status()["hello_ignored"] == 3
                    && view_of(&b, &c).newest_acked
                    && b.outbox_entries().is_empty()
            })
            .await;
            b.stop().await;
            b.start_custom(nine, routes, true).await;
            b.state()
                .hello_preempt_min_age_ms
                .store(0, Ordering::Relaxed);
            wait_until("eight dead-route hellos fill the offer slots", || {
                live_hello_recipients(&b).len() == HELLO_MAX_LIVE
            })
            .await;
            let oldest_dead = b
                .state()
                .outbox
                .lock()
                .unwrap()
                .hello_entries(outbox::now_ms().unwrap())
                .into_iter()
                .filter(|entry| entry.live)
                .min_by_key(|entry| (entry.created_at_ms, entry.id))
                .unwrap()
                .recipient;
            // Bring C in reach on B: C evicts the oldest dead static route and delivers its offer.
            let routed = b
                .node()
                .request(Request::Route {
                    to: c.id,
                    via: c.addr,
                    expected_peer: None,
                })
                .await;
            assert!(routed.ok, "{:?}", routed.error);
            wait_until(
                "c to receive b's offer after preempting dead static route",
                || {
                    c.node().status()["hello_ignored"] == 4
                        && !live_hello_recipients(&b).contains(&c.id)
                        && !live_hello_recipients(&b).contains(&oldest_dead)
                },
            )
            .await;
            let preempted = b.events_named("hello_preempted");
            assert_eq!(preempted.len(), 1, "{preempted:?}");
            assert_eq!(preempted[0]["details"]["contact"], json!(oldest_dead));
            assert_eq!(preempted[0]["details"]["for"], json!(c.id));
            // Subsequent passes must NOT rotate the evicted dead static route back into the outbox.
            let queued_before = b.queued_hellos().len();
            for _ in 0..3 {
                b.state()
                    .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                    .await
                    .unwrap();
            }
            assert_eq!(b.queued_hellos().len(), queued_before);
            assert!(!live_hello_recipients(&b).contains(&oldest_dead));

            // A genuine live discovered link IS protected while fresh (< hello_stale_ms), and
            // becomes evictable once stale (>= hello_stale_ms).
            let (mut d, mut live_peer) = (Peer::new("D"), Peer::new("L"));
            live_peer.start_with(&[&d], &[&d], true).await;
            d.start_with(&[&live_peer], &[&live_peer], true).await;
            let _ = d
                .node()
                .request(Request::Network {
                    after: None,
                    contact: Some(live_peer.id),
                    watching: true,
                    start: 0,
                })
                .await;
            wait_until("d discovers live_peer over a live link", || {
                d.state().hello_live_nearby_reach(live_peer.id)
            })
            .await;
            let now_ms = outbox::now_ms().unwrap();
            let live_entry = outbox::HelloEntry {
                id: Uuid::new_v4(),
                recipient: live_peer.id,
                delivered: false,
                live: true,
                created_at_ms: now_ms,
            };
            assert!(
                d.state().hello_slot_protected(&live_entry, now_ms),
                "fresh live discovered peer is protected"
            );
            assert!(
                !d.state()
                    .hello_slot_protected(&live_entry, now_ms + HELLO_STALE_MS),
                "stale unconfirmed hello is evictable"
            );
            let absent_entry = outbox::HelloEntry {
                id: Uuid::new_v4(),
                recipient: Identity::generate().unwrap().id(),
                delivered: false,
                live: true,
                created_at_ms: now_ms,
            };
            assert!(
                !d.state().hello_slot_protected(&absent_entry, now_ms),
                "absent contact is never protected"
            );
        }

        /// E-112: when an accepted adapter peer sends 0 handshake bytes after the attach header,
        /// `handle_adapter_conn` times out after `BLE_HANDSHAKE_TIMEOUT`, logs `"adapter handshake
        /// timed out"`, releases its permit, and never activates the adapter slot.
        #[tokio::test(start_paused = true)]
        async fn adapter_handshake_times_out_when_accepted_peer_sends_nothing() {
            use tokio::io::AsyncWriteExt;
            let mut a = Peer::new("A");
            a.start_direct(&[], false).await;
            let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
            let attach = crate::protected::AdapterAttach {
                adapter: 1,
                role: crate::protected::AdapterRole::Responder,
                kind: DiscoveryLinkKind::Ble,
                slot: "127.0.0.1:47306".into(),
                expected_peer: None,
                transport: None,
            };
            let body = serde_json::to_vec(&attach).unwrap();
            client.write_u32(body.len() as u32).await.unwrap();
            client.write_all(&body).await.unwrap();
            let permit = a
                .state()
                .links
                .try_acquire_handshake(LinkClass::Adapter)
                .unwrap();
            handle_adapter_conn(Arc::clone(a.state()), server, permit).await;
            assert!(
                a.events_named("rejected").iter().any(|e| {
                    e["details"]["error"]
                        .as_str()
                        .is_some_and(|s| s.contains("adapter handshake timed out"))
                }),
                "{:?}",
                a.events_named("rejected")
            );
            assert!(!a.state().links.has_live_adapter(&attach.slot));
            a.stop().await;
        }

        #[tokio::test]
        async fn the_worker_tolerates_preemption_of_an_in_flight_hello() {
            // A listener that accepts and never answers keeps the hello in flight.
            let (mut a, c) = (Peer::new("A"), Peer::new("C"));
            let listener = TcpListener::bind(c.addr).await.unwrap();
            let held = tokio::spawn(async move {
                let mut links = Vec::new();
                while let Ok((stream, _)) = listener.accept().await {
                    let Ok(link) = ProtectedStream::accept_responder(
                        stream,
                        pathweft_core::link::LinkAuthConfig::anonymous(None),
                    )
                    .await
                    else {
                        continue;
                    };
                    links.push(link);
                }
            });
            a.start_direct(&[&c], true).await;
            wait_until("an in-flight hello", || {
                a.outbox_entries()
                    .iter()
                    .any(|entry| entry["state"] == "in_flight")
            })
            .await;
            let id: Uuid = a.outbox_entries()[0]["message_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let removed = a
                .state()
                .outbox
                .lock()
                .unwrap()
                .preempt_hello(id, outbox::now_ms().unwrap())
                .unwrap();
            assert!(removed);
            a.state().outbox_wake.notify_one();
            sleep(Duration::from_millis(1500)).await;
            assert!(a.outbox_entries().is_empty());
            assert!(a.events_named("outbox_error").is_empty());
            assert_eq!(a.node().status()["outbox"]["storage_error"], false);
            // Still alive and answering.
            assert!(a.node().request(Request::Outbox).await.ok);
            held.abort();
        }

        #[tokio::test]
        async fn a_cancelled_or_expired_hello_is_queued_again_for_the_same_key_after_an_hour() {
            let dir = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
            storage::private_directory(&dir.0).unwrap();
            let contact = Identity::generate().unwrap().public_key();
            let node = many_contacts(&dir, &[contact]).await;
            wait_until("the first hello", || hello_count(&node) == 1).await;
            let id = contact.node_id();
            let sessions = node.state.sessions.as_ref().unwrap();
            let first = sessions.list(id).await.unwrap().unwrap().keys;
            assert_eq!(first.len(), 1);
            let entry = |node: &Node| node.state.outbox.lock().unwrap().list()["entries"].clone();
            let first_envelope = entry(&node)[0]["message_id"].as_str().unwrap().to_string();
            // Cancel it: within the hour nothing new is queued, after an hour the same key is.
            let cancelled = node
                .request(Request::Cancel {
                    message_id: first_envelope.parse().unwrap(),
                })
                .await;
            assert!(cancelled.ok, "{:?}", cancelled.error);
            let now = outbox::now_ms().unwrap();
            node.state
                .hello_pass(now + 30 * 60 * 1000, std::time::Instant::now())
                .await
                .unwrap();
            assert_eq!(hello_count(&node), 0, "too early");
            assert!(
                entry(&node).as_array().unwrap().is_empty(),
                "the cancelled entry was cleared"
            );
            node.state
                .hello_pass(now + 61 * 60 * 1000, std::time::Instant::now())
                .await
                .unwrap();
            assert_eq!(hello_count(&node), 1, "queued again");
            let keys = sessions.list(id).await.unwrap().unwrap().keys;
            assert_eq!(keys.len(), 1, "no second key was created");
            assert_eq!(keys[0].id, first[0].id);
            assert_eq!(keys[0].hk_public, first[0].hk_public);
            assert_eq!(keys[0].envelopes.len(), 2);
            let second_envelope = entry(&node)[0]["message_id"].as_str().unwrap().to_string();
            assert_ne!(second_envelope, first_envelope, "a new envelope id");
            // Let it expire (24 hours): the entry is dead, so after another hour a third is queued.
            let real = outbox::now_ms().unwrap();
            node.state
                .outbox
                .lock()
                .unwrap()
                .ready(real + 25 * 60 * 60 * 1000)
                .unwrap();
            assert_eq!(entry(&node)[0]["state"], "expired");
            node.state
                .hello_pass(real + 25 * 60 * 60 * 1000, std::time::Instant::now())
                .await
                .unwrap();
            assert_eq!(hello_count(&node), 1, "queued again after expiry");
            let keys = sessions.list(id).await.unwrap().unwrap().keys;
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].id, first[0].id);
            assert_eq!(
                entry(&node).as_array().unwrap().len(),
                1,
                "the expired entry was cleared"
            );
            node.shutdown().await.unwrap();
        }

        #[tokio::test]
        async fn turning_the_switch_off_drops_queued_hellos_so_none_is_ever_sent() {
            // The peer is down: the hello stays queued across a restart with the switch on.
            let (mut a, mut c) = (Peer::new("A"), Peer::new("C"));
            a.start_direct(&[&c], true).await;
            wait_until("the queued hello", || a.queued_hellos().len() == 1).await;
            a.stop().await;
            let file: Value = serde_json::from_slice(
                &fs::read(a.dir.0.join("control.sock.outbox.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(file["version"], storage::version::OUTBOX);
            // Restart with the switch off: the hello is dropped before anything can send it.
            a.start_direct(&[&c], false).await;
            assert!(a.outbox_entries().is_empty());
            let file: Value = serde_json::from_slice(
                &fs::read(a.dir.0.join("control.sock.outbox.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                file["version"],
                storage::version::OUTBOX,
                "still the one present format"
            );
            c.start_direct(&[&a], false).await;
            sleep(Duration::from_millis(2500)).await;
            let status = c.node().status();
            assert_eq!(status["hello_ignored"], 0, "nothing arrived");
            assert_eq!(status["rejected"], 0);
            assert!(a.outbox_entries().is_empty());
        }

        #[tokio::test]
        async fn a_live_add_contact_wakes_the_driver_and_queues_one_hello() {
            let (mut a, mut c) = (Peer::new("A"), Peer::new("C"));
            c.start_direct(&[&a], false).await;
            a.start_direct(&[], true).await;
            sleep(Duration::from_millis(300)).await;
            assert!(a.queued_hellos().is_empty(), "no contact, no hello");
            let added = a
                .node()
                .request(Request::AddContact { public_key: c.key })
                .await;
            assert!(added.ok, "{:?}", added.error);
            let routed = a
                .node()
                .request(Request::Route {
                    to: c.id,
                    via: c.addr,
                    expected_peer: None,
                })
                .await;
            assert!(routed.ok, "{:?}", routed.error);
            // Well inside the 60 second tick: the add itself woke the driver.
            wait_until("the hello to be received", || {
                c.node().status()["hello_ignored"] == 1
            })
            .await;
            assert_eq!(a.queued_hellos().len(), 1);
            wait_until("the hello to be acknowledged", || {
                a.state().sessions.as_ref().unwrap().view(c.id).newest_acked
            })
            .await;
            // Adding the same contact again queues nothing.
            let again = a
                .node()
                .request(Request::AddContact { public_key: c.key })
                .await;
            assert!(again.ok);
            sleep(Duration::from_millis(500)).await;
            assert_eq!(a.queued_hellos().len(), 1);
        }

        #[tokio::test]
        async fn a_live_hello_whose_envelope_was_never_noted_still_blocks_a_second_one() {
            // Crash between queueing and noting the envelope: the file has no record of it.
            let dir = TestDirectory(PathBuf::from(format!("/tmp/pw-test-{}", Uuid::new_v4())));
            storage::private_directory(&dir.0).unwrap();
            let contact = Identity::generate().unwrap().public_key();
            let node = many_contacts(&dir, &[contact]).await;
            wait_until("the first hello", || hello_count(&node) == 1).await;
            let path = dir
                .0
                .join(format!("control.sock.sessions/{}.json", contact.node_id()));
            let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            file["issued"][0]["envelopes"] = json!([]);
            file["issued"][0]["last_queued_ms"] = Value::Null;
            fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
            node.state
                .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                .await
                .unwrap();
            assert_eq!(
                hello_count(&node),
                1,
                "never two live hellos to one contact"
            );
            node.shutdown().await.unwrap();
        }

        #[tokio::test]
        async fn the_hello_driver_is_a_no_op_with_the_switch_off() {
            let (a, _b) = pair(false, false).await;
            a.state()
                .hello_pass(outbox::now_ms().unwrap(), std::time::Instant::now())
                .await
                .unwrap();
            sleep(Duration::from_millis(300)).await;
            assert!(a.outbox_entries().is_empty());
            assert!(!a.sessions_dir().exists());
            assert!(a.state().sessions.is_none());
            assert_eq!(a.node().status()["forward_secrecy"], false);
        }

        // E-41/E-42: forward secrecy is on when the field is absent and an explicit `false` is
        // kept across a write and a read.
        #[test]
        fn the_switches_default_on_and_an_explicit_false_survives_a_written_config() {
            let config = minimal_config();
            assert!(config.forward_secrecy);
            assert!(!config.discovery);
            let text = serde_json::to_string(&config).unwrap();
            assert!(text.contains(r#""forward_secrecy":true"#));

            let mut off = minimal_config();
            off.forward_secrecy = false;

            let text = serde_json::to_string(&off).unwrap();
            assert!(text.contains(r#""forward_secrecy":false"#));
            let back = serde_json::from_str::<Config>(&text).unwrap();
            assert!(!back.forward_secrecy);

            let old = |extra: &str| {
                serde_json::from_str::<Config>(&format!(
                    r#"{{"name":"n","identity":"i","control_socket":"c"{extra}}}"#
                ))
                .unwrap()
            };
            let absent = old("");
            assert!(absent.forward_secrecy);
            let explicit = old(r#","forward_secrecy":false"#);
            assert!(!explicit.forward_secrecy);
            let mixed = old(r#","forward_secrecy":false"#);
            assert!(!mixed.forward_secrecy);
        }

        // Forward secrecy slice 3a part 2: `Secure` text messages end to end.
        // (The file is `src/node/tests/hello/secure.rs`.)
        mod secure;
    }
}
