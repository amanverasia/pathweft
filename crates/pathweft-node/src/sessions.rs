//! Per-contact forward-secrecy state: the one-time hello keys we issued, the hello key we hold for
//! a contact, and up to four Double Ratchet sessions with that contact. One private file per
//! contact (`<control>.sessions/<node id>.json`), so a busy conversation never rewrites another
//! contact's state (docs/sessions.md, docs/forward-secrecy-spec.md).
//!
//! # Locking
//!
//! One async lock per contact is held across every load, change and save of that contact's file.
//! The tokio mutex is NOT re-entrant, and the node holds a contact's guard across a whole send or
//! receive sequence, so every operation exists twice: a `_locked` form that takes the
//! [`ContactGuard`] and a thin async wrapper that takes the lock itself. **While a `ContactGuard`
//! is held, call only the `_locked` methods for that contact** (the plain async forms would wait
//! for the guard you hold and hang forever). Nothing here holds a std lock across an await.
//!
//! # Purity
//!
//! The session operations are pure state transitions that load, change and save the contact's
//! file atomically. None reads the clock or draws randomness: callers pass `now_ms` and every fresh
//! secret in. Ratchet state is secret: it is redacted in `Debug` and never appears in status,
//! summaries or listings.
//!
//! # Receiving (two steps under one guard)
//!
//! `try_receive_locked` decrypts on a copy and writes nothing; it returns a [`Pending`] holding
//! the plaintext and the complete post-state. The node saves the message in its inbox, then calls
//! `commit_receive_locked`, which saves the session and only afterwards deletes a consumed hello
//! key (a half-finished deletion is completed by the next locked operation). Dropping a `Pending`
//! leaves the old state. A `Pending` borrows its guard, and commit refuses it when anything was
//! saved for the contact in between.
//!
//! A first flight that arrives while the active session is established (or after a reset removed an
//! active session for a contact we already spoke `Secure` with) is accepted as a **pending**
//! responder session next to the active one (slice 4b-1) and promoted only when a message
//! authenticates on it with `Session::confirmed()` (a DH step taken after we had sent on it).
// Some operations (plain async wrappers, `hello_secret_locked`, ...) are only called by tests.
#![cfg_attr(not(test), allow(dead_code))]
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{
    Identity, NodeId, PublicKey, random_secret,
    ratchet::{self, Header, RatchetError, Session, x25519_public_key},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Largest contact file. Measured worst case (docs/sessions.md, "Size of the file"): four sessions
/// with 2000 stored skipped keys each, full label logs, 128 first-flight keys and 64 hello keys.
pub(crate) const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Version 4 adds slice 4b fields (`pending`, `retired_ms`, `ack_due`, `restart_log`,
/// `next_restart_seq`, `refused_eks`, `strict_restart`, `restart_request`). Written as 4 only
/// while at least one 4b field is present, else as 3.
const VERSION_4B: u8 = 4;
/// Version 5 stores each record's ratchet session as a JSON object, no longer as an escaped JSON
/// string: un-escaping copied the secrets through serde_json's scratch buffer, freed unwiped
/// (review K-1, part 2, PENDING S-18). Written whenever the file holds a session; older files load
/// and are rewritten in the new form on the next save.
const VERSION_RATCHET_OBJECT: u8 = 5;
const VERSION_GROUP_SCOPES: u8 = 6;
/// Baseline version when no 4b field is present (slice 4a: `recent_send_pubs`).
const VERSION: u8 = 3;
/// Sessions without `recent_send_pubs` (slices 3a and 3b): accepted, upgraded on the next save.
const VERSION_SESSIONS: u8 = 2;
const VERSION_HELLO_ONLY: u8 = 1;
/// At most this many unused hello keys per contact; at the cap no further hello is issued.
pub(crate) const MAX_UNUSED_KEYS: usize = 64;
/// Envelope ids remembered per key (queueings) and per contact (accepted hellos).
pub(crate) const MAX_ENVELOPES: usize = 8;
/// Session records per contact.
pub(crate) const MAX_SESSIONS: usize = 4;
/// Ratchet labels `(ratchet_pub, n)` remembered per session; the oldest are dropped first.
pub(crate) const MAX_SEEN_LABELS: usize = 512;
/// First-flight ephemeral keys remembered per contact (the replay guard); oldest dropped first.
pub(crate) const MAX_SEEN_EKS: usize = 128;
/// Own sending ratchet public keys remembered per session record (slice 4a): what a future
/// `SessionReset` must name to be believed.
pub(crate) const MAX_RECENT_SEND_PUBS: usize = 8;
/// Durable restart history entries kept per contact (slice 4b); oldest dropped first.
pub(crate) const MAX_RESTART_LOG: usize = 8;
/// Rejected restart first-flight ephemeral keys remembered per contact (slice 4b); oldest dropped.
pub(crate) const MAX_REFUSED_EKS: usize = 16;
/// Secure sends allowed since the last receive on a session (docs/forward-secrecy-spec.md).
pub(crate) const MAX_SENDS_SINCE_RECEIVE: u32 = 950;
/// D-50(3) / group messages step 4: catch-up seals allowed on one session record between
/// committed receives. Three seals for an unanswered request plus one concurrent reply use all
/// four; the count is persisted only while non-zero and reset only by a committed receive.
pub(crate) const MAX_CATCHUP_SEALS: u8 = 4;
/// Separate from message catch-up: a silent group-only peer cannot use up a
/// session just by reconnecting and prompting a new membership summary (E-43).
const MAX_SUMMARY_SEALS: u8 = 4;

enum ControlSeal {
    CatchUp,
    ScopedSummary,
}

/// Receipts and receipt requests are sent as `Secure` messages only while fewer than this many
/// sends happened since the last receive on the session; above it they fall back to plain
/// payloads (below `MAX_SKIP`, so a silent peer never pushes the chain past what it can skip).
pub(crate) const RECEIPT_SEND_LIMIT: u32 = 800;
/// Active-record sends without a receive before `peer_silent` is flagged (slice 4b-2).
pub(crate) const PEER_SILENT_AFTER: u32 = 20;
/// Version and size bound of the separate fail-closed `strict_contacts.json` file (D14).
const STRICT_CONTACTS_VERSION: u8 = 1;
const MAX_STRICT_CONTACTS_BYTES: usize = 64 * 1024;
type PlaintextFilter<'a> = dyn Fn(&[u8]) -> bool + 'a;
/// Refusal when approve or reject names a restart request that a newer one has replaced.
const RESTART_REQUEST_CHANGED: &str =
    "the restart request changed since it was shown; review the new request";
/// An unconfirmed pending restart record expires this long after its creation (`started_ms`).
pub(crate) const PENDING_TTL_MS: u64 = 7 * DAY_MS;
/// A retired record is kept this long from `retired_ms` (falling back to `started_ms` for pre-4b
/// race losers), so a late message of that session, e.g. from a 7-day relay mailbox, still decrypts.
pub(crate) const RETIRED_KEEP_MS: u64 = 8 * DAY_MS;
/// Grace window from an initiator record's `started_ms` during which an unrecognised non-first-
/// flight message is treated as a straggler rather than triggering a reset (slice 4b).
pub(crate) const ESTABLISH_GRACE_MS: u64 = 120_000;
/// An unused key older than this is deleted on the next `expire`.
pub(crate) const MAX_KEY_AGE_MS: u64 = 30 * DAY_MS;
/// E-23 (owner decision D-11 K6): a stored skipped message key older than this is deleted on the
/// next `expire` (the 7-day longest message lifetime plus a day, so nothing legitimate can still
/// need it). Measured by the device's own clock; with an unset clock only the 2000-key count
/// limit of the ratchet applies.
pub(crate) const SKIPPED_KEY_MAX_AGE_MS: u64 = 8 * DAY_MS;
/// A key younger than this is never evicted (the longest message lifetime plus slack).
#[cfg(test)]
pub(crate) const MIN_KEEP_MS: u64 = 8 * DAY_MS;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// 2025-01-01 00:00:00 UTC in milliseconds: an earlier wall clock is treated as unset.
pub(crate) const CLOCK_SET_MS: u64 = 1_735_689_600_000;
/// At most one replacement hello per contact in this time (memory only, never persisted).
pub(crate) const REPLACEMENT_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Typed refusals. Returned inside `anyhow::Error`; use `downcast_ref::<SessionError>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionError {
    /// `encrypt_locked` with no active session.
    NoSession,
    /// 950 sends since the last receive on the active session: wait for the peer.
    SessionFull,
    /// D-50(3): the four catch-up seals on this session record are spent until a receive commits.
    CatchUpExhausted,
    /// Membership summaries wait for the next committed receive on this scoped record.
    SummaryExhausted,
    /// `begin_session_initiator_locked` while an active session exists (never replaced).
    ActiveSessionExists,
    /// The contact already holds four sessions and none is retired.
    TooManySessions,
    /// A `Pending` was committed under another guard or after the file changed.
    StalePending,
    /// `consume_hello_locked` for a key that does not exist (already used).
    UnknownHelloKey,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SessionError::NoSession => "no active session with this contact",
            SessionError::SessionFull => "session is full: wait for the peer to write back",
            SessionError::CatchUpExhausted => {
                "catch-up send allowance is spent until the peer writes back"
            }
            SessionError::SummaryExhausted => {
                "group summary allowance is spent until the peer writes back"
            }
            SessionError::ActiveSessionExists => "an active session already exists",
            SessionError::TooManySessions => "too many sessions with this contact",
            SessionError::StalePending => "the contact's state changed since the message was read",
            SessionError::UnknownHelloKey => "unknown or already used hello key",
        })
    }
}

impl std::error::Error for SessionError {}

/// A hello private key. Never printed, never put in an event or in status; zeroised on drop. Kept
/// in its own heap block, so the session file's `issued` list holds a pointer and growing or
/// shifting that list never frees a copy of the key unwiped (ratchet review K-3, S-23).
#[derive(Clone)]
pub(crate) struct HelloSecret(Box<Zeroizing<[u8; 32]>>);

impl HelloSecret {
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for HelloSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HelloSecret(<redacted>)")
    }
}

impl Serialize for HelloSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&Zeroizing::new(hex::encode(**self.0)))
    }
}

impl<'de> Deserialize<'de> for HelloSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Zeroizing::new(String::deserialize(deserializer)?);
        let bytes = decode_hex32(&text).map_err(de::Error::custom)?;
        if *bytes == [0; 32] {
            return Err(de::Error::custom("hello secret must not be all zero"));
        }
        Ok(Self(Box::new(bytes)))
    }
}

/// A record's ratchet session. Secret: redacted in `Debug`, zeroised on drop, never shown by any
/// summary. Written as the library's JSON object (version 5). A file from before version 5 holds
/// it as an escaped JSON string (`escaped`), which still loads. The session is boxed, so the
/// records list holds a pointer: growing or shifting that list never moves chain keys and frees
/// the old copy unwiped (S-22).
#[derive(Clone)]
struct RatchetBlob {
    session: Box<Session>,
    escaped: bool,
}

impl RatchetBlob {
    fn from_session(session: &Session) -> Self {
        Self {
            session: Box::new(session.clone()),
            escaped: false,
        }
    }

    fn session(&self) -> Result<Session> {
        Ok((*self.session).clone())
    }
}

impl fmt::Debug for RatchetBlob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RatchetBlob(<redacted>)")
    }
}

impl Serialize for RatchetBlob {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.session.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RatchetBlob {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (session, escaped) = pathweft_core::ratchet::deserialize_stored(deserializer)?;
        Ok(Self {
            session: Box::new(session),
            escaped,
        })
    }
}

/// Exactly 64 lowercase hex characters.
fn decode_hex32(text: &str) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("expected 64 lowercase hex characters");
    }
    let mut out = Zeroizing::new([0_u8; 32]);
    hex::decode_to_slice(text, &mut out[..]).map_err(|_| "expected 64 lowercase hex characters")?;
    Ok(out)
}

mod hex32 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        decode_hex32(&text)
            .map(|bytes| *bytes)
            .map_err(de::Error::custom)
    }
}

/// A public 32-byte value (an ephemeral or ratchet public key) written as 64 lowercase hex
/// characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
struct Key32(#[serde(with = "hex32")] [u8; 32]);

/// The label of a ratchet message: the sender's ratchet public key and the message number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Label {
    #[serde(with = "hex32")]
    pub ratchet_pub: [u8; 32],
    pub n: u32,
}

impl Label {
    fn of(header: &Header) -> Self {
        Self {
            ratchet_pub: header.ratchet_pub,
            n: header.n,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Initiator,
    Responder,
}

/// Whether the first flight of a session used a hello key or the weak fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FirstFlight {
    Hello,
    Fallback,
}

impl FirstFlight {
    fn of(hello_id: Option<u64>) -> Self {
        if hello_id.is_some() {
            FirstFlight::Hello
        } else {
            FirstFlight::Fallback
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestartHow {
    Confirmed,
    Lost,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartEntry {
    pub seq: u32,
    pub at_ms: u64,
    pub how: RestartHow,
    pub first_flight: Option<FirstFlight>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartRequest {
    #[serde(with = "hex32")]
    pub ek_pub: [u8; 32],
    pub hello_id: Option<u64>,
    pub first_flight: FirstFlight,
    pub received_ms: u64,
    pub approved: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionRecord {
    id: u32,
    role: Role,
    /// The ratchet session (secret).
    ratchet: RatchetBlob,
    first_flight: FirstFlight,
    /// The hello key named by the first flight: ours (responder) or the peer's (initiator).
    hello_id: Option<u64>,
    /// Initiator side: our ephemeral public key.
    our_ek_pub: Option<Key32>,
    /// Responder side: the initiator's ephemeral public key (names the session).
    peer_ek_pub: Option<Key32>,
    started_ms: u64,
    /// Kept only to decrypt what is already in flight (and what arrives late); never used for
    /// sending, dropped 8 days after `retired_ms` (or `started_ms` when absent) or when the
    /// four-record bound needs the room.
    retired: bool,
    /// Slice 4b: true for a pending restart responder record awaiting `confirmed()` proof.
    /// Never retired, never active, never used for sending texts (only its own receipts).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
    /// Slice 4b: when this record was retired (present only when `retired` is true). Retention
    /// counts from this timestamp, falling back to `started_ms` for pre-4b records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired_ms: Option<u64>,
    /// Slice 4b-2 schema placeholder: true on an initiator record that owes a `SessionAck`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ack_due: bool,
    /// Labels of the messages this session consumed (oldest first, at most 512).
    seen_labels: Vec<Label>,
    sends_since_last_receive: u32,
    /// D-50(3) catch-up seals spent between committed receives; absent in old files and omitted
    /// on disk while zero.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    catch_up_spent: u8,
    /// Group-only membership summaries since this record last received a message.
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    summary_spent: u8,
    /// The ratchet public keys this record sent with (its first sending key included), at most
    /// the last 8, newest last. Appended by `encrypt_on_locked` in the same durable write as the
    /// advanced session, whenever the key differs from the last entry. Public values only. Files
    /// written before slice 4a have none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_send_pubs: Vec<Key32>,
}

impl SessionRecord {
    fn validate(&self) -> Result<()> {
        match self.role {
            Role::Initiator => ensure!(
                self.our_ek_pub.is_some() && self.peer_ek_pub.is_none(),
                "invalid initiator session record"
            ),
            Role::Responder => ensure!(
                self.peer_ek_pub.is_some() && self.our_ek_pub.is_none(),
                "invalid responder session record"
            ),
        }
        ensure!(
            (self.first_flight == FirstFlight::Hello) == self.hello_id.is_some()
                && self.hello_id != Some(0),
            "invalid session first flight"
        );
        if self.pending {
            ensure!(
                self.role == Role::Responder && !self.retired && self.retired_ms.is_none(),
                "invalid pending session record"
            );
        }
        if self.retired_ms.is_some() {
            ensure!(self.retired, "retired_ms on non-retired session record");
        }
        if self.ack_due {
            ensure!(
                self.role == Role::Initiator,
                "ack_due on non-initiator session record"
            );
        }
        ensure!(
            self.seen_labels.len() <= MAX_SEEN_LABELS
                && self.sends_since_last_receive <= MAX_SENDS_SINCE_RECEIVE
                && self.catch_up_spent <= MAX_CATCHUP_SEALS
                && self.summary_spent <= MAX_SUMMARY_SEALS
                && self.recent_send_pubs.len() <= MAX_RECENT_SEND_PUBS,
            "invalid session record bounds"
        );
        Ok(())
    }

    fn uses_v4(&self) -> bool {
        self.pending || self.retired_ms.is_some() || self.ack_due
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Issued {
    id: u64,
    secret: HelloSecret,
    created_ms: u64,
    /// False when the wall clock was unset at issue time: such a key is never expired by age
    /// until a valid clock is seen, and is then re-stamped so its 30 days start then.
    age_known: bool,
    /// Envelope ids of the Hello queueings of this key, at most the last 8.
    envelopes: Vec<Uuid>,
    acked: bool,
    last_queued_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerHello {
    id: u64,
    #[serde(with = "hex32")]
    hk_public: [u8; 32],
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

fn first_session_id() -> u32 {
    1
}

fn first_restart_seq() -> u32 {
    1
}

fn is_first_restart_seq(seq: &u32) -> bool {
    *seq == 1
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// One group ID per retained entry, oldest first. Earlier files recorded only the
/// order within each scope. Give those entries a deterministic initial order by group ID.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupWindowOrder {
    hellos: Vec<NodeId>,
    seen: Vec<NodeId>,
    refused: Vec<NodeId>,
    restarts: Vec<NodeId>,
}

impl GroupWindowOrder {
    fn is_empty(&self) -> bool {
        self.hellos.is_empty()
            && self.seen.is_empty()
            && self.refused.is_empty()
            && self.restarts.is_empty()
    }
}

fn trim_group_window<T: PartialEq>(
    order: &mut Vec<NodeId>,
    scopes: &mut BTreeMap<NodeId, SessionFile>,
    window: impl Fn(&mut SessionFile) -> &mut Vec<T>,
    previous: Option<(NodeId, &mut SessionFile)>,
    personal_len: usize,
    limit: usize,
) {
    let (updated, added) = match previous {
        Some((group, old)) => {
            let old = window(old);
            let new = window(scopes.get_mut(&group).expect("updated scope"));
            // Each window appends new entries and drops from the front.
            let kept = (0..=old.len().min(new.len()))
                .rev()
                .find(|&count| old.ends_with(&new[..count]))
                .unwrap_or_default();
            (Some(group), new.len() - kept)
        }
        None => (None, 0),
    };

    let mut remaining: BTreeMap<_, _> = scopes
        .iter_mut()
        .map(|(&group, scope)| {
            let count = window(scope).len() - if updated == Some(group) { added } else { 0 };
            (group, count)
        })
        .collect();
    order.reverse();
    order.retain(|group| {
        let Some(count) = remaining.get_mut(group).filter(|count| **count > 0) else {
            return false;
        };
        *count -= 1;
        true
    });
    order.extend(
        remaining
            .into_iter()
            .rev()
            .flat_map(|(group, count)| std::iter::repeat_n(group, count)),
    );
    order.reverse();
    if let Some(group) = updated {
        order.extend(std::iter::repeat_n(group, added));
    }
    let excess = (personal_len + order.len()).saturating_sub(limit);
    for group in order.drain(..excess.min(order.len())) {
        window(scopes.get_mut(&group).expect("retained scope")).remove(0);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionFile {
    /// 4 when any slice 4b field is present, else 3; versions 1 to 3 load and upgrade on save.
    version: u8,
    owner: NodeId,
    contact: NodeId,
    /// Seeded from the wall clock in whole seconds (minimum 1) when the file is created, so a
    /// re-created file after lost state does not restart below the id the peer already holds
    /// under highest-id-wins. Slice 4's `SessionReset` also clears the peer's older `peer_hello`.
    next_hello_id: u64,
    issued: Vec<Issued>,
    peer_hello: Option<PeerHello>,
    /// The highest reset floor (E-27) or one past the last Hello we used (E-46).
    /// A late retry below this floor cannot become the next offer after a restart.
    #[serde(default, skip_serializing_if = "is_zero")]
    peer_hello_floor: u64,
    /// Envelope ids of the last 8 Hellos accepted from the contact.
    peer_hello_envelopes: Vec<Uuid>,
    peer_speaks_protocol: bool,
    /// E-123: set in the same durable save that flips `peer_speaks_protocol` from false to true
    /// when a contact's first hello arrives while we already hold a confirmed newest key. Cleared
    /// once that key is queued again (or already live in the outbox); omitted on disk when false.
    /// Note: older builds reject a session file while this is `true` due to `deny_unknown_fields`
    /// (only relevant on downgrade while a re-offer is still pending).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reoffer_hello: bool,
    /// True once a `Secure` message from this contact was accepted (not merely: a session
    /// exists).
    #[serde(default)]
    peer_secure_seen: bool,
    #[serde(default = "first_session_id")]
    next_session_id: u32,
    /// At most four, ordered by id.
    #[serde(default)]
    sessions: Vec<SessionRecord>,
    /// The record id used for sending; never a retired or pending record.
    #[serde(default)]
    active: Option<u32>,
    /// Ephemeral keys of first flights we accepted (the replay guard), oldest first, at most 128.
    #[serde(default)]
    seen_eks: Vec<Key32>,
    /// Slice 4b: durable history of active-session replacements (confirmed promotions and lost
    /// sessions from resets), at most 8, oldest dropped first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    restart_log: Vec<RestartEntry>,
    /// Slice 4b: next sequence number for `restart_log` (starts at 1).
    #[serde(
        default = "first_restart_seq",
        skip_serializing_if = "is_first_restart_seq"
    )]
    next_restart_seq: u32,
    /// Slice 4b: first-flight keys rejected by the owner (never trigger a reset), at most 16.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    refused_eks: Vec<Key32>,
    /// Slice 4b-2 schema placeholder: per-contact strict restart mode flag.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    strict_restart: bool,
    /// Slice 4b-2 schema placeholder: pending strict restart request awaiting approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restart_request: Option<RestartRequest>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    group_scopes: BTreeMap<NodeId, SessionFile>,
    #[serde(default, skip_serializing_if = "GroupWindowOrder::is_empty")]
    group_window_order: GroupWindowOrder,
    /// In memory only: the file was read with its ratchets in the escaped string form of
    /// versions 1 to 4, so the next locked load rewrites it as version 5 (S-18 part 2).
    #[serde(skip)]
    loaded_old_form: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictContactsFile {
    version: u8,
    owner: NodeId,
    contacts: Vec<NodeId>,
}

impl SessionFile {
    fn fresh(owner: NodeId, contact: NodeId, now_ms: u64) -> Self {
        Self {
            version: VERSION,
            owner,
            contact,
            next_hello_id: now_ms.max(1),
            issued: Vec::new(),
            peer_hello: None,
            peer_hello_floor: 0,
            peer_hello_envelopes: Vec::new(),
            peer_speaks_protocol: false,
            reoffer_hello: false,
            peer_secure_seen: false,
            next_session_id: 1,
            sessions: Vec::new(),
            active: None,
            seen_eks: Vec::new(),
            restart_log: Vec::new(),
            next_restart_seq: 1,
            refused_eks: Vec::new(),
            strict_restart: false,
            restart_request: None,
            group_scopes: BTreeMap::new(),
            group_window_order: GroupWindowOrder::default(),
            loaded_old_form: false,
        }
    }

    fn uses_v4(&self) -> bool {
        self.sessions.iter().any(SessionRecord::uses_v4)
            || !self.restart_log.is_empty()
            || self.next_restart_seq != 1
            || !self.refused_eks.is_empty()
            || self.strict_restart
            || self.restart_request.is_some()
            || self.peer_hello_floor != 0
    }

    /// The version this file is written as: 5 while it holds a session, else 4 while a slice 4b
    /// field is present, else 3.
    fn current_version(&self) -> u8 {
        if !self.group_scopes.is_empty() {
            VERSION_GROUP_SCOPES
        } else if !self.sessions.is_empty() {
            VERSION_RATCHET_OBJECT
        } else if self.uses_v4() {
            VERSION_4B
        } else {
            VERSION
        }
    }

    fn validate(&self, owner: NodeId, contact: NodeId) -> Result<()> {
        self.validate_partition(owner, contact, true)
    }

    fn validate_partition(&self, owner: NodeId, contact: NodeId, personal: bool) -> Result<()> {
        ensure!(
            matches!(
                self.version,
                VERSION_GROUP_SCOPES
                    | VERSION_RATCHET_OBJECT
                    | VERSION_4B
                    | VERSION
                    | VERSION_SESSIONS
                    | VERSION_HELLO_ONLY
            ),
            "unsupported session file version"
        );
        ensure!(self.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(
            self.contact == contact,
            "session file belongs to a different contact"
        );
        ensure!(
            (self.version == VERSION_GROUP_SCOPES) == !self.group_scopes.is_empty(),
            "group session scopes do not match session file version"
        );
        if self.version != VERSION_GROUP_SCOPES {
            ensure!(
                self.group_window_order.is_empty(),
                "unscoped group window order"
            );
        }
        if self.version == VERSION_GROUP_SCOPES {
            self.validate_group_scopes(owner, contact)?;
        }
        ensure!(self.next_hello_id >= 1, "invalid session hello counter");
        ensure!(self.issued.len() <= MAX_UNUSED_KEYS, "too many hello keys");
        let mut previous = 0_u64;
        for key in &self.issued {
            ensure!(
                key.id > previous && key.id < self.next_hello_id,
                "invalid session hello key id"
            );
            previous = key.id;
            ensure!(
                key.envelopes.len() <= MAX_ENVELOPES && key.envelopes.iter().all(|id| !id.is_nil()),
                "invalid session hello envelopes"
            );
        }
        ensure!(
            self.peer_hello_envelopes.len() <= MAX_ENVELOPES
                && self.peer_hello_envelopes.iter().all(|id| !id.is_nil()),
            "invalid accepted hello envelopes"
        );
        if let Some(peer) = &self.peer_hello {
            ensure!(
                peer.id >= 1 && peer.hk_public != [0; 32],
                "invalid peer hello"
            );
        }
        if self.version == VERSION_HELLO_ONLY {
            ensure!(
                self.sessions.is_empty()
                    && self.active.is_none()
                    && self.seen_eks.is_empty()
                    && !self.peer_secure_seen
                    && self.next_session_id == 1,
                "session state in a version 1 file"
            );
        }
        if self.version < VERSION {
            ensure!(
                self.sessions
                    .iter()
                    .all(|record| record.recent_send_pubs.is_empty()),
                "sending keys in a version {} file",
                self.version
            );
        }
        ensure!(
            self.sessions
                .iter()
                .all(|record| record.ratchet.escaped == (self.version < VERSION_RATCHET_OBJECT)),
            "ratchet form does not match session file version {}",
            self.version
        );
        if self.version < VERSION_4B {
            ensure!(
                !self.uses_v4(),
                "slice 4b fields in a version {} file",
                self.version
            );
        }
        ensure!(self.next_session_id >= 1, "invalid session counter");
        ensure!(self.sessions.len() <= MAX_SESSIONS, "too many sessions");
        ensure!(
            self.seen_eks.len() <= MAX_SEEN_EKS,
            "too many first-flight keys"
        );
        let mut previous = 0_u32;
        let mut pending_count = 0_usize;
        for record in &self.sessions {
            ensure!(
                record.id > previous && record.id < self.next_session_id,
                "invalid session record id"
            );
            previous = record.id;
            if record.pending {
                pending_count += 1;
            }
            record.validate()?;
            if personal {
                ensure!(
                    record.summary_spent == 0,
                    "scoped summary count on a personal session"
                );
                ensure!(
                    !ratchet::is_group_session_ad(record.ratchet.session()?.associated_data()),
                    "personal session record belongs to a group scope"
                );
            }
        }
        ensure!(pending_count <= 1, "more than one pending session record");
        if let Some(active) = self.active {
            ensure!(
                self.sessions
                    .iter()
                    .any(|record| record.id == active && !record.retired && !record.pending),
                "active session is missing, retired, or pending"
            );
        }
        ensure!(self.next_restart_seq >= 1, "invalid restart log counter");
        ensure!(
            self.restart_log.len() <= MAX_RESTART_LOG,
            "too many restart log entries"
        );
        let mut prev_seq = 0_u32;
        for entry in &self.restart_log {
            ensure!(
                entry.seq > prev_seq && entry.seq < self.next_restart_seq,
                "invalid restart log sequence"
            );
            prev_seq = entry.seq;
            ensure!(
                (entry.how == RestartHow::Confirmed) == entry.first_flight.is_some(),
                "invalid restart log entry"
            );
        }
        ensure!(
            self.refused_eks.len() <= MAX_REFUSED_EKS,
            "too many refused first-flight keys"
        );
        if let Some(request) = &self.restart_request {
            ensure!(
                (request.first_flight == FirstFlight::Hello) == request.hello_id.is_some()
                    && request.hello_id != Some(0),
                "invalid restart request"
            );
        }
        Ok(())
    }

    fn validate_group_scopes(&self, owner: NodeId, contact: NodeId) -> Result<()> {
        ensure!(
            self.group_scopes.len() <= crate::groups::MAX_GROUP_FILES,
            "too many group scopes in peer file"
        );
        for (group, scope) in &self.group_scopes {
            // An empty scope has never started an exchange and takes no space in the file.
            // A scope that lost its last session can still retain hello or replay state.
            ensure!(
                scope.group_scopes.is_empty()
                    && (VERSION..=VERSION_RATCHET_OBJECT).contains(&scope.version)
                    && scope.has_scope_state(),
                "invalid nested group session scope"
            );
            scope.validate_partition(owner, contact, false)?;
            for record in &scope.sessions {
                let (initiator, responder) = match record.role {
                    Role::Initiator => (owner, contact),
                    Role::Responder => (contact, owner),
                };
                ensure!(
                    record.ratchet.session()?.associated_data()
                        == &ratchet::group_session_ad_for_ids(*group, initiator, responder),
                    "group session record belongs to a different scope"
                );
            }
        }
        let sum = |count: fn(&SessionFile) -> usize| {
            count(self) + self.group_scopes.values().map(count).sum::<usize>()
        };
        ensure!(
            sum(|scope| scope.peer_hello_envelopes.len()) <= MAX_ENVELOPES,
            "too many accepted hello envelopes for peer"
        );
        ensure!(
            sum(|scope| scope.seen_eks.len()) <= MAX_SEEN_EKS,
            "too many first-flight keys for peer"
        );
        ensure!(
            sum(|scope| scope.refused_eks.len()) <= MAX_REFUSED_EKS,
            "too many refused first-flight keys for peer"
        );
        ensure!(
            sum(|scope| scope.restart_log.len()) <= MAX_RESTART_LOG,
            "too many restart log entries for peer"
        );
        self.check_shared_group_budget()
    }

    fn has_scope_state(&self) -> bool {
        !self.sessions.is_empty()
            || !self.issued.is_empty()
            || self.peer_hello.is_some()
            || self.peer_secure_seen
            || self.peer_speaks_protocol
            || !self.seen_eks.is_empty()
            || self.uses_v4()
    }

    fn maintain_group_scopes(
        &mut self,
        mut maintain: impl FnMut(NodeId, &mut Self) -> bool,
    ) -> bool {
        let mut changed = false;
        self.group_scopes.retain(|group, scope| {
            changed |= maintain(*group, scope);
            let version = scope.current_version();
            changed |= scope.version != version;
            scope.version = version;
            let keep = scope.has_scope_state();
            changed |= !keep;
            keep
        });
        changed
    }

    fn trim_group_windows(&mut self, mut previous: Option<(NodeId, SessionFile)>) {
        if self.group_scopes.is_empty() {
            self.group_window_order = GroupWindowOrder::default();
            return;
        }
        macro_rules! trim {
            ($order:ident, $window:ident, $limit:ident) => {
                trim_group_window(
                    &mut self.group_window_order.$order,
                    &mut self.group_scopes,
                    |scope| &mut scope.$window,
                    previous.as_mut().map(|(group, scope)| (*group, scope)),
                    self.$window.len(),
                    $limit,
                );
            };
        }
        trim!(hellos, peer_hello_envelopes, MAX_ENVELOPES);
        trim!(seen, seen_eks, MAX_SEEN_EKS);
        trim!(refused, refused_eks, MAX_REFUSED_EKS);
        trim!(restarts, restart_log, MAX_RESTART_LOG);
        self.group_scopes.retain(|_, scope| scope.has_scope_state());
    }

    fn check_shared_group_budget(&self) -> Result<()> {
        let sum = |count: fn(&SessionFile) -> usize| {
            count(self) + self.group_scopes.values().map(count).sum::<usize>()
        };
        ensure!(
            sum(|scope| scope.sessions.len()) <= MAX_SESSIONS,
            "too many sessions for peer"
        );
        ensure!(
            sum(|scope| scope.issued.len()) <= MAX_UNUSED_KEYS,
            "too many hello keys for peer"
        );
        ensure!(
            sum(|scope| usize::from(scope.restart_request.is_some())) <= 1,
            "more than one strict restart request for peer"
        );
        ensure!(
            sum(|scope| scope
                .sessions
                .iter()
                .filter(|record| record.pending)
                .count())
                <= 1,
            "more than one pending session record for peer"
        );
        Ok(())
    }

    /// Delete keys older than 30 days (protecting any key named by a live strict `restart_request`),
    /// prune retired records past 8 days from `retired_ms` (or `started_ms`), expire unconfirmed
    /// pending records and strict restart requests past 7 days, and re-stamp keys issued under an
    /// unset clock. An unset clock now changes nothing.
    fn expire(&mut self, now_ms: u64) -> ExpireOutcome {
        if now_ms < CLOCK_SET_MS {
            return ExpireOutcome::default();
        }
        let mut outcome = self.expire_scope(now_ms);
        // The personal fields above stay the top-level answer. A scope reports its own groups.
        let (mut pending, mut request) = (Vec::new(), Vec::new());
        outcome.changed |= self.maintain_group_scopes(|group, scope| {
            let scoped = scope.expire_scope(now_ms);
            if scoped.pending_expired {
                pending.push(group);
            }
            if scoped.request_expired {
                request.push(group);
            }
            scoped.changed
        });
        outcome.scoped_pending_expired = pending;
        outcome.scoped_request_expired = request;
        outcome
    }

    fn expire_scope(&mut self, now_ms: u64) -> ExpireOutcome {
        let retired_changed = self.prune_retired_scope(now_ms);
        let pending_expired = self.prune_pending_scope(now_ms);
        let mut request_expired = false;
        if let Some(req) = &self.restart_request
            && req.received_ms >= CLOCK_SET_MS
            && now_ms.saturating_sub(req.received_ms) > PENDING_TTL_MS
        {
            self.restart_request = None;
            request_expired = true;
        }
        let protected_hello = self.restart_request.as_ref().and_then(|req| req.hello_id);
        let mut keys_changed = false;
        for key in &mut self.issued {
            if !key.age_known {
                key.created_ms = now_ms;
                key.age_known = true;
                keys_changed = true;
            }
        }
        let before = self.issued.len();
        self.issued.retain(|key| {
            Some(key.id) == protected_hello
                || now_ms.saturating_sub(key.created_ms) <= MAX_KEY_AGE_MS
        });
        keys_changed |= self.issued.len() != before;
        // E-23: skipped message keys. One made while the clock was unset (or by an older build)
        // is stamped now, so it is deleted at most 8 days from now.
        let cutoff = now_ms.saturating_sub(SKIPPED_KEY_MAX_AGE_MS);
        let (mut skipped_stamped, mut skipped_expired) = (0, 0);
        for record in &mut self.sessions {
            let session = &mut *record.ratchet.session;
            skipped_stamped += session.stamp_skipped(now_ms);
            skipped_expired += session.drop_skipped_made_before(cutoff);
        }
        ExpireOutcome {
            changed: retired_changed
                || pending_expired
                || request_expired
                || keys_changed
                || skipped_stamped > 0
                || skipped_expired > 0,
            pending_expired,
            request_expired,
            skipped_expired,
            ..ExpireOutcome::default()
        }
    }

    /// Drop retired records that are older than [`RETIRED_KEEP_MS`] from `retired_ms` (falling
    /// back to `started_ms` for pre-4b race losers). With an unset wall clock (now or at
    /// retirement) nothing can be aged, so the record is kept until the four-record bound drops
    /// the oldest retired one. Returns true when the file changed.
    fn prune_retired(&mut self, now_ms: u64) -> bool {
        let personal_changed = self.prune_retired_scope(now_ms);
        let scoped_changed =
            self.maintain_group_scopes(|_, scope| scope.prune_retired_scope(now_ms));
        personal_changed || scoped_changed
    }

    fn prune_retired_scope(&mut self, now_ms: u64) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|record| {
            if !record.retired {
                return true;
            }
            let since = record.retired_ms.unwrap_or(record.started_ms);
            now_ms < CLOCK_SET_MS
                || since < CLOCK_SET_MS
                || now_ms.saturating_sub(since) <= RETIRED_KEEP_MS
        });
        self.sessions.len() != before
    }

    /// Drop an unconfirmed pending restart record older than [`PENDING_TTL_MS`] from `started_ms`.
    /// With an unset wall clock (now or at creation) nothing is aged out. `seen_eks` keeps its ek,
    /// and any consumed hello key stays deleted. Returns true if a pending record expired.
    fn prune_pending_scope(&mut self, now_ms: u64) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|record| {
            !record.pending
                || now_ms < CLOCK_SET_MS
                || record.started_ms < CLOCK_SET_MS
                || now_ms.saturating_sub(record.started_ms) <= PENDING_TTL_MS
        });
        self.sessions.len() != before
    }

    /// Finish a half-done hello deletion: a responder session (active, pending, or retired) whose
    /// first flight named hello key N means key N was consumed, so a copy still in `issued` (a
    /// crash between saving the session and deleting the key) is deleted. Idempotent. Returns true
    /// when the file changed.
    fn finish_hello_deletions(&mut self) -> bool {
        let personal_changed = self.finish_scope_hello_deletions();
        let scoped_changed =
            self.maintain_group_scopes(|_, scope| scope.finish_scope_hello_deletions());
        personal_changed || scoped_changed
    }

    fn finish_scope_hello_deletions(&mut self) -> bool {
        let used: HashSet<u64> = self
            .sessions
            .iter()
            .filter(|record| record.role == Role::Responder)
            .filter_map(|record| record.hello_id)
            .collect();
        let before = self.issued.len();
        self.issued.retain(|key| !used.contains(&key.id));
        self.issued.len() != before
    }

    fn new_key(&mut self, now_ms: u64) -> Result<HelloIssue> {
        let secret = random_secret();
        let hk_public = x25519_public_key(&secret);
        let id = self.next_hello_id;
        self.next_hello_id = id.checked_add(1).context("hello id counter overflow")?;
        self.issued.push(Issued {
            id,
            secret: HelloSecret(Box::new(secret)),
            created_ms: now_ms,
            age_known: now_ms >= CLOCK_SET_MS,
            envelopes: Vec::new(),
            acked: false,
            last_queued_ms: None,
        });
        Ok(HelloIssue { id, hk_public })
    }

    fn view(&self) -> ContactView {
        let newest = self.issued.last();
        ContactView {
            keys: self.issued.len(),
            newest_acked: newest.is_some_and(|key| key.acked),
            last_queued_ms: newest.and_then(|key| key.last_queued_ms),
            peer_hello_id: self.peer_hello.as_ref().map(|peer| peer.id),
            peer_speaks_protocol: self.peer_speaks_protocol,
            reoffer_hello: self.reoffer_hello,
            has_pending: self.sessions.iter().any(|record| record.pending),
        }
    }

    fn record(&self, id: u32) -> Option<&SessionRecord> {
        self.sessions.iter().find(|record| record.id == id)
    }

    fn active_record(&self) -> Option<&SessionRecord> {
        self.active.and_then(|id| self.record(id))
    }

    fn pending_record(&self) -> Option<&SessionRecord> {
        self.sessions.iter().find(|record| record.pending)
    }

    /// Room for one more record: drops the oldest retired one when four are held. Never drops the
    /// active record or a pending record. A full file with nothing retired is a typed refusal.
    fn make_room(&mut self) -> Result<()> {
        if self.sessions.len() < MAX_SESSIONS {
            return Ok(());
        }
        let Some(at) = self.sessions.iter().position(|record| record.retired) else {
            return Err(SessionError::TooManySessions.into());
        };
        self.sessions.remove(at);
        Ok(())
    }

    fn allocate_session_id(&mut self) -> Result<u32> {
        let id = self.next_session_id;
        self.next_session_id = id.checked_add(1).context("session id counter overflow")?;
        Ok(id)
    }

    fn push_restart_log(
        &mut self,
        at_ms: u64,
        how: RestartHow,
        first_flight: Option<FirstFlight>,
    ) -> Result<RestartEntry> {
        let seq = self.next_restart_seq;
        self.next_restart_seq = seq
            .checked_add(1)
            .context("restart log sequence overflow")?;
        let entry = RestartEntry {
            seq,
            at_ms,
            how,
            first_flight,
        };
        self.restart_log.push(entry.clone());
        if self.restart_log.len() > MAX_RESTART_LOG {
            self.restart_log.remove(0);
        }
        Ok(entry)
    }
}

fn remember(list: &mut Vec<Uuid>, id: Uuid) {
    if !list.contains(&id) {
        list.push(id);
        if list.len() > MAX_ENVELOPES {
            list.remove(0);
        }
    }
}

fn push_label(labels: &mut Vec<Label>, label: Label) {
    if !labels.contains(&label) {
        labels.push(label);
        if labels.len() > MAX_SEEN_LABELS {
            labels.remove(0);
        }
    }
}

/// A hello key issued to a contact: the id and the public half (the secret stays in the file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HelloIssue {
    pub id: u64,
    pub hk_public: [u8; 32],
}

/// The deleted key and, if allowed, one replacement.
#[derive(Debug)]
pub(crate) struct Consumed {
    pub secret: HelloSecret,
    pub replacement: Option<HelloIssue>,
}

/// What `list` shows about one issued key. Never the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeyInfo {
    pub id: u64,
    pub hk_public: [u8; 32],
    pub created_ms: u64,
    pub age_known: bool,
    pub acked: bool,
    pub envelopes: Vec<Uuid>,
    pub last_queued_ms: Option<u64>,
}

impl KeyInfo {
    /// A key just issued by `issue_hello`: never queued, not acknowledged.
    pub fn new_unqueued(issue: HelloIssue, now_ms: u64) -> Self {
        Self {
            id: issue.id,
            hk_public: issue.hk_public,
            created_ms: now_ms,
            age_known: now_ms >= CLOCK_SET_MS,
            acked: false,
            envelopes: Vec::new(),
            last_queued_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContactSnapshot {
    pub keys: Vec<KeyInfo>,
    pub peer_hello_id: Option<u64>,
    pub peer_speaks_protocol: bool,
    pub reoffer_hello: bool,
}

/// What the app may be told about the active session. No secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveSummary {
    /// The record id (a new id for every session, so "once per session" can be keyed on it).
    pub id: u32,
    pub role: Role,
    pub first_flight: FirstFlight,
    /// A message has been decrypted on the active session.
    pub established: bool,
    pub sends_since_last_receive: u32,
    /// All records, and how many of them are retired.
    pub sessions: usize,
    pub retired: usize,
}

/// Counts only, kept in memory after every save so status stays cheap and synchronous.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ContactView {
    pub keys: usize,
    pub newest_acked: bool,
    pub last_queued_ms: Option<u64>,
    pub peer_hello_id: Option<u64>,
    pub peer_speaks_protocol: bool,
    pub reoffer_hello: bool,
    pub has_pending: bool,
}

impl ContactView {
    /// No Hello has ever been queued for this contact (no key yet, or its newest key never was).
    pub fn never_offered(&self) -> bool {
        self.keys == 0 || self.last_queued_ms.is_none()
    }
}

/// What `expire_locked` changed for one contact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExpireOutcome {
    pub changed: bool,
    pub pending_expired: bool,
    pub request_expired: bool,
    /// E-23: stored skipped message keys deleted for age.
    pub skipped_expired: usize,
    /// D-31: a restart decision names its exact group. These are the groups whose own scope lost
    /// a pending restart record or a restart request to age.
    pub scoped_pending_expired: Vec<NodeId>,
    pub scoped_request_expired: Vec<NodeId>,
}

/// What `expire_all` expired across contacts at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExpireAllOutcome {
    pub pending_expired: Vec<NodeId>,
    pub request_expired: Vec<NodeId>,
    /// E-23: per contact, how many stored skipped message keys were deleted for age.
    pub skipped_expired: Vec<(NodeId, usize)>,
    /// D-31: the same two events inside a group scope, as (peer, group).
    pub scoped_pending_expired: Vec<(NodeId, NodeId)>,
    pub scoped_request_expired: Vec<(NodeId, NodeId)>,
}

/// What `mint_on_locked` needs to know about a target send record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordSendInfo {
    pub id: u32,
    pub sends_since_last_receive: u32,
}

/// What `encrypt_locked` / `encrypt_on_locked` returns: what the caller needs to build
/// `Payload::Secure` (`Payload::secure(&header, &ciphertext)`), and the token that lets the
/// caller give the message number back if the message provably never left
/// (`rollback_unsent_locked`).
#[derive(Debug)]
pub(crate) struct Sealed {
    pub header: Header,
    pub ciphertext: Vec<u8>,
    pub label: Label,
    pub record_id: u32,
    pub is_active: bool,
    pub sends_since_last_receive: u32,
    pub unsent: UnsentToken,
}

/// The state of a contact's file before a send (the session start, if the send made one, and the
/// encrypt), kept in memory only so an unsent message can give its number back. It is secret
/// (it holds the ratchet state of that moment): never logged, redacted in `Debug`, zeroised on
/// drop through its fields, never written anywhere. `rollback_unsent_locked` uses it only while
/// the contact's file is still exactly as the encrypt left it.
pub(crate) struct UnsentToken {
    group: Option<NodeId>,
    store: u64,
    contact: NodeId,
    before: Box<SessionFile>,
    /// The file revision right after the encrypt's save.
    revision_after: u64,
    /// The send started the session (the token also undoes that and restores `peer_hello`).
    started: bool,
}

impl UnsentToken {
    /// True when the send also started the session.
    pub fn started_session(&self) -> bool {
        self.started
    }
}

impl fmt::Debug for UnsentToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnsentToken")
            .field("contact", &self.contact)
            .field("started", &self.started)
            .field("state", &"<redacted>")
            .finish()
    }
}

/// What `apply_reset_locked` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetApplied {
    /// The reset names none of our sending keys: nothing changed.
    NoMatch,
    /// The active session was removed (the next send starts a new one); a pending record, if any,
    /// was left alone, and a durable `lost` entry was added to `restart_log`.
    ActiveLost { hello_cleared: bool },
    /// Only the pending restart record matched and was removed; active session is untouched.
    PendingDropped,
    /// A retired record was removed; active and pending sessions are untouched.
    RetiredDropped,
}

/// Why a message could not be decrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UndecryptableReason {
    NoSession,
    UnknownHello,
    Auth,
    SkipLimit,
    Malformed,
}

impl UndecryptableReason {
    /// The name shown to the app (`undecryptable {contact, reason}`).
    pub fn name(self) -> &'static str {
        match self {
            UndecryptableReason::NoSession => "no_session",
            UndecryptableReason::UnknownHello => "unknown_hello",
            UndecryptableReason::Auth => "auth",
            UndecryptableReason::SkipLimit => "skip_limit",
            UndecryptableReason::Malformed => "malformed",
        }
    }

    /// A relay copy that fails this way will never decrypt: acknowledge it so the relay stops
    /// serving it. (Deferred restarts use `Received::Deferred`, never `Undecryptable`.)
    pub fn permanent(self) -> bool {
        true
    }

    fn of(error: RatchetError) -> Self {
        match error {
            RatchetError::Auth => UndecryptableReason::Auth,
            RatchetError::SkipLimit => UndecryptableReason::SkipLimit,
            RatchetError::Malformed | RatchetError::NoChain => UndecryptableReason::Malformed,
        }
    }
}

/// Why a valid restart first flight was deferred without storing anything or acknowledging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferReason {
    RateLimit,
    Capacity,
}

impl DeferReason {
    pub fn name(self) -> &'static str {
        match self {
            DeferReason::RateLimit => "rate_limit",
            DeferReason::Capacity => "capacity",
        }
    }
}

/// Details when a restart first flight creates (or replaces) a pending responder record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingCreated {
    pub first_flight: FirstFlight,
    pub replaced_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiveKind {
    /// The label was not known: save the message, then commit.
    New,
    /// The label was already known (the message is in the inbox) and the message decrypts: the
    /// earlier receive was interrupted before the session was saved. Do not store it twice;
    /// commit.
    Interrupted,
}

/// The result of `try_receive_locked`. Nothing has been written for any variant.
pub(crate) enum Received<'g> {
    /// The caller ignored an authenticated payload before any receive state was saved.
    Filtered,
    /// Decrypted: write the inbox record, then call `commit_receive_locked`.
    Message(Pending<'g>),
    /// The label was known and decryption failed: an ordinary duplicate. Resend any stored
    /// receipt on the answer record for `via`; never a reset, never a state change.
    Duplicate { label: Label, via: Option<u32> },
    /// A valid restart first flight could not be admitted right now (rate limit or capacity):
    /// nothing stored, no receipt, relay copy is NOT acknowledged.
    Deferred { reason: DeferReason },
    /// A valid restart first flight for a strict contact was held awaiting owner approval
    /// (Row 2 duplicate or Row 11 newly recorded request): no pending record, no inbox write,
    /// no receipt, hello key not consumed, relay copy is NOT acknowledged.
    RestartRequested {
        duplicate: bool,
        first_flight: FirstFlight,
    },
    Undecryptable {
        reason: UndecryptableReason,
        /// The message's ratchet key equals a stored session's current remote key (the live
        /// chain) AND its number is at or above that session's receive counter `nr()`: a message
        /// that could still have been decrypted. An `auth` or `skip_limit` failure here is a lost
        /// session.
        live_chain: bool,
        /// The ratchet key is a stored session's current remote key but the number is BELOW
        /// `nr()` (and its key is not stored): a late message whose skipped key was evicted, or an
        /// old envelope replayed by a relay. That is a lost message, not a lost session.
        stale: bool,
        /// The header carries a first-flight block.
        first_flight: bool,
        /// The first-flight key was seen before (or was explicitly refused).
        replayed: bool,
        /// Any stored session record has received at least one message (`is_established()`).
        had_established: bool,
        /// An unretired initiator record was started less than `ESTABLISH_GRACE_MS` ago under a
        /// set wall clock (withholds the `!had_established` reset during the grace window).
        recent_initiator: bool,
        /// The first-flight key is in `seen_eks`, no stored responder record names it, and it is
        /// not in `refused_eks` (an expired/replaced pending or dropped loser): sends a reset.
        ek_orphaned: bool,
    },
}

/// What a node does about an undecryptable `Secure` message (slice 4a / 4b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetVerdict {
    /// Ask the sender to start over (rate limited by the caller).
    Reset,
    /// An `auth`/`skip_limit` failure for an older chain, or one that is not on the live chain
    /// (including within the 2-minute initiator grace): counted, never a reset.
    Straggler,
    /// A live-chain message whose number is below `nr()`: a lost message, never a reset.
    Stale,
    /// A replayed first flight (with an existing record), a refused key, or any other case no
    /// reset rule covers.
    Ignored,
}

/// The one place that decides whether an undecryptable message causes a reset:
/// (a) an orphaned first-flight key (in `seen_eks`, no record, not refused);
/// (b) an unseen first flight that cannot be accepted (unknown hello, auth, malformed, skip_limit);
/// (c) a failure on the live chain at or above `nr()` that is `auth` or `skip_limit`;
/// (d) a non-first-flight message (`NoSession`/`Auth`/`SkipLimit`) when no stored session is
/// established (`!had_established`) and no initiator record is within the 2-minute grace.
/// Never for a refused key, a non-orphaned replayed first flight, a straggler of an established
/// contact, or a stale live-chain message (a duplicate never gets here at all).
#[allow(clippy::too_many_arguments)]
pub(crate) fn reset_verdict(
    reason: UndecryptableReason,
    live_chain: bool,
    stale: bool,
    first_flight: bool,
    replayed: bool,
    had_established: bool,
    recent_initiator: bool,
    ek_orphaned: bool,
) -> ResetVerdict {
    if ek_orphaned {
        return ResetVerdict::Reset;
    }
    if replayed {
        return ResetVerdict::Ignored;
    }
    if first_flight {
        return ResetVerdict::Reset;
    }
    if live_chain
        && matches!(
            reason,
            UndecryptableReason::Auth | UndecryptableReason::SkipLimit
        )
    {
        return ResetVerdict::Reset;
    }
    if stale {
        return ResetVerdict::Stale;
    }
    if !had_established
        && matches!(
            reason,
            UndecryptableReason::NoSession
                | UndecryptableReason::Auth
                | UndecryptableReason::SkipLimit
        )
    {
        return if recent_initiator {
            ResetVerdict::Straggler
        } else {
            ResetVerdict::Reset
        };
    }
    ResetVerdict::Straggler
}

/// A decrypted message whose session update is not yet saved. Holds the plaintext (secret) and
/// the complete post-state; dropping it leaves the stored state untouched. It borrows the
/// contact's guard, so it cannot outlive the lock it was made under.
pub(crate) struct Pending<'g> {
    pub plaintext: Zeroizing<Vec<u8>>,
    pub label: Label,
    pub kind: ReceiveKind,
    /// The session record that decrypted (`via` for the answer-record rule).
    pub session_id: u32,
    /// Set when this message started a normal/race session (not a pending restart): how it was keyed.
    pub started: Option<FirstFlight>,
    /// Set when this message created (or replaced) a pending restart record.
    pub pending_created: Option<PendingCreated>,
    /// Set when this message confirmed and promoted a pending restart record to active.
    pub promoted: Option<RestartEntry>,
    /// True when the decrypting record is still `pending` (unconfirmed) after this receive.
    pub unconfirmed: bool,
    /// Set when an initiator record just became established on its first receive and owes a
    /// `SessionAck` (slice 4b-2).
    pub ack_due_session: Option<u32>,
    guard: &'g ContactGuard,
    revision: u64,
    next: Box<SessionFile>,
    consume_hello: Option<u64>,
}

impl fmt::Debug for Pending<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("label", &self.label)
            .field("kind", &self.kind)
            .field("session_id", &self.session_id)
            .field("started", &self.started)
            .field("pending_created", &self.pending_created)
            .field("promoted", &self.promoted)
            .field("unconfirmed", &self.unconfirmed)
            .field("ack_due_session", &self.ack_due_session)
            .field("secrets", &"<redacted>")
            .finish()
    }
}

/// The result of a commit.
#[derive(Debug, Default)]
pub(crate) struct Committed {
    /// The one replacement hello issued when a hello key was consumed (the caller queues it).
    pub replacement: Option<HelloIssue>,
    /// The session is saved but deleting the consumed hello key failed; the next locked
    /// operation completes it.
    pub hello_deletion_pending: bool,
}

/// Proof that the contact's lock is held. Pass it to every `_locked` method; drop it to release.
pub(crate) struct ContactGuard {
    store: u64,
    contact: NodeId,
    group: Option<NodeId>,
    scoped_in_progress: Option<Arc<Mutex<HashMap<NodeId, usize>>>>,
    _held: tokio::sync::OwnedMutexGuard<()>,
}

impl ContactGuard {
    pub fn contact(&self) -> NodeId {
        self.contact
    }
}

impl Drop for ContactGuard {
    fn drop(&mut self) {
        let Some(in_progress) = self.scoped_in_progress.take() else {
            return;
        };
        let mut peers = in_progress.lock().unwrap();
        if let Some(count) = peers.get_mut(&self.contact) {
            *count -= 1;
            if *count == 0 {
                peers.remove(&self.contact);
            }
        }
    }
}

static NEXT_STORE_ID: AtomicU64 = AtomicU64::new(1);

type ScopeEvicted = dyn Fn(NodeId, NodeId) + Send + Sync;

pub(crate) struct SessionStore {
    id: u64,
    dir: PathBuf,
    owner: NodeId,
    max_file_bytes: usize,
    locks: Mutex<HashMap<NodeId, Arc<tokio::sync::Mutex<()>>>>,
    views: Mutex<HashMap<NodeId, ContactView>>,
    group_views: Mutex<HashMap<NodeId, BTreeMap<NodeId, bool>>>,
    /// Peers with a scoped conversation guard held (including a first save under way), so a sweep
    /// sees a scope before its save has refreshed `group_views`.
    scoped_in_progress: Arc<Mutex<HashMap<NodeId, usize>>>,
    /// Peers whose scoped save failed ambiguously and whose file could not be read back yet; they
    /// stay in `scoped_peers` until a successful save or sweep clears them.
    scopes_need_check: Mutex<HashSet<NodeId>>,
    /// Bumped at every rename attempt; a `Pending` is only committed at the revision it
    /// was made at.
    revisions: Mutex<HashMap<NodeId, u64>>,
    replaced: Mutex<HashMap<NodeId, Instant>>,
    cap_reported: Mutex<HashSet<NodeId>>,
    /// The file as it was before `begin_session_initiator_locked`, and the revision that call's
    /// save produced: the next encrypt takes it into its token when nothing was saved in between.
    starts: Mutex<HashMap<NodeId, (u64, Box<SessionFile>)>>,
    /// Per-contact strict-restart flags stored outside `<contact>.json` (`strict_contacts.json`,
    /// D14 fail-closed) unioned with startup config `strict_contacts`.
    strict_contacts: Mutex<HashSet<NodeId>>,
    max_contacts: usize,
    scope_evicted: Option<Box<ScopeEvicted>>,
}

impl SessionStore {
    pub fn on_scope_evicted(&mut self, emit: impl Fn(NodeId, NodeId) + Send + Sync + 'static) {
        self.scope_evicted = Some(Box::new(emit));
    }

    pub fn dir_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".sessions")
    }

    pub fn open(dir: PathBuf, owner: NodeId, max_contacts: usize) -> Result<Self> {
        storage::private_directory(&dir)?;
        let strict_path = dir.join("strict_contacts.json");
        storage::discard_private_temporary(&strict_path, owner, MAX_STRICT_CONTACTS_BYTES)?;
        let mut strict = HashSet::new();
        if let Some(file) = storage::read_private_json::<StrictContactsFile>(
            &strict_path,
            MAX_STRICT_CONTACTS_BYTES,
        )? {
            ensure!(
                file.version == STRICT_CONTACTS_VERSION,
                "unsupported strict contacts file version"
            );
            ensure!(file.owner == owner, "{}", storage::OLDER_IDENTITY);
            ensure!(
                file.contacts.len() <= max_contacts,
                "too many strict contacts"
            );
            for contact in file.contacts {
                ensure!(contact != owner, "own id in strict contacts");
                ensure!(strict.insert(contact), "duplicate strict contact");
            }
        }
        let store = Self {
            id: NEXT_STORE_ID.fetch_add(1, Ordering::Relaxed),
            dir,
            owner,
            max_file_bytes: MAX_FILE_BYTES,
            locks: Mutex::new(HashMap::new()),
            views: Mutex::new(HashMap::new()),
            group_views: Mutex::new(HashMap::new()),
            scoped_in_progress: Arc::new(Mutex::new(HashMap::new())),
            scopes_need_check: Mutex::new(HashSet::new()),
            revisions: Mutex::new(HashMap::new()),
            replaced: Mutex::new(HashMap::new()),
            cap_reported: Mutex::new(HashSet::new()),
            starts: Mutex::new(HashMap::new()),
            strict_contacts: Mutex::new(strict),
            max_contacts,
            scope_evicted: None,
        };
        for entry in std::fs::read_dir(&store.dir)? {
            let entry = entry?;
            if let Some(peer) = entry
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.parse::<NodeId>().ok())
                && entry.file_name() == format!("{peer}.json").as_str()
            {
                // A damaged peer file stays in place and fails its own operations.
                let _ = store.load_raw(peer);
                store.views.lock().unwrap().remove(&peer);
            }
        }
        Ok(store)
    }

    fn strict_contacts_path(&self) -> PathBuf {
        self.dir.join("strict_contacts.json")
    }

    /// Merge startup-configured strict contacts into memory (fail-closed from the first packet
    /// even if the sessions directory was wiped).
    pub fn merge_strict_contacts(&self, contacts: &[NodeId]) -> Result<()> {
        let mut set = self.strict_contacts.lock().unwrap();
        for &contact in contacts {
            ensure!(contact != self.owner, "own id in strict contacts");
            if !set.contains(&contact) {
                ensure!(set.len() < self.max_contacts, "too many strict contacts");
                set.insert(contact);
            }
        }
        Ok(())
    }

    pub fn is_strict(&self, contact: NodeId) -> bool {
        self.strict_contacts.lock().unwrap().contains(&contact)
    }

    /// Persist a contact's strict-restart setting in the separate fail-closed
    /// `strict_contacts.json` file (outside `<contact>.json`). Turning strict mode off also clears
    /// any outstanding `restart_request` for that contact.
    pub fn set_strict_restart_locked(&self, guard: &ContactGuard, strict: bool) -> Result<()> {
        let contact = self.held(guard)?;
        ensure!(contact != self.owner, "cannot set strict restart for self");
        {
            let mut set = self.strict_contacts.lock().unwrap();
            let mut next = set.clone();
            if strict {
                if !next.contains(&contact) {
                    ensure!(next.len() < self.max_contacts, "too many strict contacts");
                    next.insert(contact);
                }
            } else {
                next.remove(&contact);
            }
            let mut contacts: Vec<NodeId> = next.iter().copied().collect();
            contacts.sort();
            let doc = StrictContactsFile {
                version: STRICT_CONTACTS_VERSION,
                owner: self.owner,
                contacts,
            };
            let bytes = serde_json::to_vec(&doc)?;
            storage::write_private_state(
                &self.strict_contacts_path(),
                self.owner,
                &bytes,
                MAX_STRICT_CONTACTS_BYTES,
            )?;
            *set = next;
        }
        if !strict && let Some(mut file) = self.load(contact)? {
            let clear = |file: &mut SessionFile| {
                let changed = file.restart_request.take().is_some() || file.strict_restart;
                file.strict_restart = false;
                changed
            };
            let changed = clear(&mut file);
            if file.maintain_group_scopes(|_, scope| clear(scope)) || changed {
                self.save(&file)?;
            }
        }
        Ok(())
    }

    /// Mark an outstanding strict restart request approved. The next delivery of that chain is
    /// classified by row 9 (creating a pending record; promotion still requires proof).
    /// `received_ms` must name the stored request: if a newer request replaced the one the owner
    /// was shown, nothing changes (security review N-3).
    pub fn approve_restart_locked(
        &self,
        guard: &ContactGuard,
        received_ms: u64,
    ) -> Result<FirstFlight> {
        let mut file = self
            .load_scope(guard, true)?
            .context("no pending restart request for contact")?;
        let req = file
            .restart_request
            .as_mut()
            .context("no pending restart request for contact")?;
        ensure!(req.received_ms == received_ms, RESTART_REQUEST_CHANGED);
        let first_flight = req.first_flight;
        req.approved = true;
        self.save_scope(guard, &file)?;
        Ok(first_flight)
    }

    /// Silently reject an outstanding strict restart request: moves its ephemeral key into
    /// `refused_eks` (capped at `MAX_REFUSED_EKS`) and clears the request.
    /// `received_ms` as for [`Self::approve_restart_locked`].
    pub fn reject_restart_locked(&self, guard: &ContactGuard, received_ms: u64) -> Result<()> {
        let mut file = self
            .load_scope(guard, true)?
            .context("no pending restart request for contact")?;
        ensure!(
            file.restart_request
                .as_ref()
                .context("no pending restart request for contact")?
                .received_ms
                == received_ms,
            RESTART_REQUEST_CHANGED
        );
        let req = file
            .restart_request
            .take()
            .context("no pending restart request for contact")?;
        let ek = Key32(req.ek_pub);
        if !file.refused_eks.contains(&ek) {
            file.refused_eks.push(ek);
            if file.refused_eks.len() > MAX_REFUSED_EKS {
                file.refused_eks.remove(0);
            }
        }
        self.save_scope(guard, &file)?;
        Ok(())
    }

    /// A store with a smaller file bound (tests of the refusal path).
    #[cfg(test)]
    fn with_max_file_bytes(mut self, bytes: usize) -> Self {
        self.max_file_bytes = bytes;
        self
    }

    fn path(&self, contact: NodeId) -> PathBuf {
        self.dir.join(format!("{contact}.json"))
    }

    /// The one lock for a contact, held across load, change and save. The map is bounded by the
    /// contact limit, so a hostile sender cannot grow it. See the module docs: while the guard is
    /// held, call only `_locked` methods for this contact.
    pub async fn lock(&self, contact: NodeId) -> Result<ContactGuard> {
        let lock = {
            let mut locks = self.locks.lock().unwrap();
            if let Some(lock) = locks.get(&contact) {
                lock.clone()
            } else {
                ensure!(
                    locks.len() < self.max_contacts,
                    "too many contacts for the session store"
                );
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(contact, lock.clone());
                lock
            }
        };
        Ok(ContactGuard {
            store: self.id,
            contact,
            group: None,
            scoped_in_progress: None,
            _held: lock.lock_owned().await,
        })
    }

    pub async fn lock_group(&self, contact: NodeId, group: NodeId) -> Result<ContactGuard> {
        let mut guard = self.lock(contact).await?;
        guard.group = Some(group);
        *self
            .scoped_in_progress
            .lock()
            .unwrap()
            .entry(contact)
            .or_insert(0) += 1;
        guard.scoped_in_progress = Some(Arc::clone(&self.scoped_in_progress));
        Ok(guard)
    }

    #[cfg(test)]
    pub(crate) fn receiving_position_locked(
        &self,
        guard: &ContactGuard,
    ) -> Result<Option<([u8; 32], u32, usize)>> {
        self.load_scope(guard, false)?
            .and_then(|scope| {
                scope.active_record().map(|record| {
                    let session = record.ratchet.session()?;
                    Ok((
                        session.ratchet_public(),
                        session.nr(),
                        session.skipped_len(),
                    ))
                })
            })
            .transpose()
    }

    /// Read a group partition without opening a second peer file or taking another lock.
    fn load_scope(&self, guard: &ContactGuard, repair: bool) -> Result<Option<SessionFile>> {
        let contact = self.held(guard)?;
        let file = if repair {
            self.load(contact)?
        } else {
            self.load_raw(contact)?
        };
        Ok(match guard.group {
            Some(group) => file.and_then(|mut file| file.group_scopes.remove(&group)),
            None => file,
        })
    }

    fn save_scope(&self, guard: &ContactGuard, scope: &SessionFile) -> Result<()> {
        let contact = self.held(guard)?;
        let Some(group) = guard.group else {
            return self.write_file(scope.clone(), true);
        };
        let mut file = self
            .load_raw(contact)?
            .unwrap_or_else(|| SessionFile::fresh(self.owner, contact, scope.next_hello_id));
        if scope.has_scope_state() {
            let old = file
                .group_scopes
                .insert(group, scope.clone())
                .unwrap_or_else(|| SessionFile::fresh(self.owner, contact, scope.next_hello_id));
            file.trim_group_windows(Some((group, old)));
        } else {
            file.group_scopes.remove(&group);
        }
        file.check_shared_group_budget()
            .map_err(|_| SessionError::TooManySessions)?;
        self.write_file(file, false)
    }

    fn has_combined_room(&self, guard: &ContactGuard, next: &SessionFile) -> Result<bool> {
        let Some(group) = guard.group else {
            return Ok(true);
        };
        let contact = self.held(guard)?;
        let mut combined = self.load_raw(contact)?.context("scope has no peer file")?;
        combined.group_scopes.insert(group, next.clone());
        Ok(combined.check_shared_group_budget().is_ok())
    }

    pub fn scoped_peers(&self) -> Vec<NodeId> {
        // Read in-progress first, then the check set, then the published views: a save publishes
        // its view before clearing the check and dropping its guard, so a snapshot cannot miss
        // the peer between any two of these reads.
        let mut peers: HashSet<NodeId> = self
            .scoped_in_progress
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        peers.extend(self.scopes_need_check.lock().unwrap().iter().copied());
        peers.extend(self.group_views.lock().unwrap().keys().copied());
        peers.into_iter().collect()
    }

    pub fn group_established(&self, contact: NodeId, group: NodeId) -> bool {
        self.group_views
            .lock()
            .unwrap()
            .get(&contact)
            .and_then(|scopes| scopes.get(&group))
            .copied()
            .unwrap_or(false)
    }

    fn refresh_group_views(&self, file: &SessionFile) {
        let mut views = self.group_views.lock().unwrap();
        if file.group_scopes.is_empty() {
            views.remove(&file.contact);
        } else {
            views.insert(
                file.contact,
                file.group_scopes
                    .iter()
                    .map(|(&group, scope)| {
                        let established = scope
                            .active_record()
                            .and_then(|record| record.ratchet.session().ok())
                            .is_some_and(|session| session.is_established());
                        (group, established)
                    })
                    .collect(),
            );
        }
    }

    pub fn restart_request_time_locked(&self, guard: &ContactGuard) -> Result<Option<u64>> {
        Ok(self
            .load_scope(guard, true)?
            .and_then(|scope| scope.restart_request.map(|request| request.received_ms)))
    }

    pub fn scope_exists_locked(&self, guard: &ContactGuard) -> Result<bool> {
        Ok(self.load_scope(guard, true)?.is_some())
    }

    pub fn retain_group_scopes_locked(
        &self,
        guard: &ContactGuard,
        mut keep: impl FnMut(NodeId) -> bool,
    ) -> Result<()> {
        let contact = self.held(guard)?;
        let Some(mut file) = self.load_raw(contact)? else {
            self.scopes_need_check.lock().unwrap().remove(&contact);
            return Ok(());
        };
        let count = file.group_scopes.len();
        file.group_scopes.retain(|group, _| keep(*group));
        if count != file.group_scopes.len() {
            self.write_file(file, false)?;
        }
        self.scopes_need_check.lock().unwrap().remove(&contact);
        Ok(())
    }

    /// The contact a guard is for; refuses a guard of another store.
    fn held(&self, guard: &ContactGuard) -> Result<NodeId> {
        ensure!(
            guard.store == self.id,
            "contact guard belongs to another session store"
        );
        Ok(guard.contact())
    }

    fn revision(&self, contact: NodeId) -> u64 {
        self.revisions
            .lock()
            .unwrap()
            .get(&contact)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn revision_for_test(&self, contact: NodeId) -> u64 {
        self.revision(contact)
    }

    /// Load a contact's file exactly as stored; `None` when it does not exist. Caller holds the
    /// contact lock. Version 1, 2, 3, and 4 files are validated against their on-disk version;
    /// normalized to 4 when 4b fields are present else 3 on the next save.
    fn load_raw(&self, contact: NodeId) -> Result<Option<SessionFile>> {
        let path = self.path(contact);
        storage::discard_private_temporary(&path, self.owner, self.max_file_bytes)?;
        let file = storage::read_private_json::<SessionFile>(&path, self.max_file_bytes)?;
        let Some(mut file) = file else {
            return Ok(None);
        };
        file.validate(self.owner, contact)?;
        // Every ratchet was checked as it was read. In memory the file is in the current form.
        file.loaded_old_form = file.sessions.iter().any(|record| record.ratchet.escaped);
        for record in &mut file.sessions {
            record.ratchet.escaped = false;
        }
        file.version = file.current_version();
        self.refresh_group_views(&file);
        self.views.lock().unwrap().insert(contact, file.view());
        Ok(Some(file))
    }

    /// `load_raw`, then finish a half-done hello deletion (durably) if one is found. Every
    /// operation except `consume_hello_locked` loads this way, so a crash between saving a session
    /// and deleting its hello key is repaired by the next locked operation.
    fn load(&self, contact: NodeId) -> Result<Option<SessionFile>> {
        let Some(mut file) = self.load_raw(contact)? else {
            return Ok(None);
        };
        // A file in the old ratchet form is rewritten at once, so its secrets do not pass through
        // the parser's un-escape buffer on every later load.
        if file.finish_hello_deletions() || file.loaded_old_form {
            self.save(&file)?;
            file.loaded_old_form = false;
        }
        Ok(Some(file))
    }

    /// Caller holds the contact lock. Writes version 4 only while at least one 4b field is
    /// present, otherwise version 3. Validated before anything is written, and a file over the
    /// size bound is refused before the old file is touched.
    fn save(&self, file: &SessionFile) -> Result<()> {
        self.write_file(file.clone(), false)
    }

    fn write_file(&self, mut out: SessionFile, personal_priority: bool) -> Result<()> {
        // E-23: a skipped message key made since the last save gets its time now, by the
        // device's clock; with an unset clock it stays unstamped (count limit only).
        if let Ok(now_ms) = crate::outbox::now_ms()
            && now_ms >= CLOCK_SET_MS
        {
            for record in out.sessions.iter_mut().chain(
                out.group_scopes
                    .values_mut()
                    .flat_map(|scope| &mut scope.sessions),
            ) {
                record.ratchet.session.stamp_skipped(now_ms);
            }
        }
        let mut evicted = Vec::new();
        let bytes = loop {
            out.trim_group_windows(None);
            for scope in out.group_scopes.values_mut() {
                scope.version = scope.current_version();
            }
            out.version = out.current_version();
            if personal_priority
                && out.check_shared_group_budget().is_err()
                && let Some((group, _)) = out.group_scopes.pop_last()
            {
                evicted.push(group);
                continue;
            }
            out.validate(self.owner, out.contact)?;
            let bytes = pathweft_core::to_zeroizing_json(&out)?;
            if bytes.len() > self.max_file_bytes
                && personal_priority
                && let Some((group, _)) = out.group_scopes.pop_last()
            {
                evicted.push(group);
                continue;
            }
            break bytes;
        };
        if let Err(error) = storage::write_private_state_if(
            &self.path(out.contact),
            self.owner,
            &bytes,
            self.max_file_bytes,
            || {
                // The contact lock excludes other saves. Invalidate snapshots before rename:
                // even an error syncing the directory can leave the new ratchet on disk.
                *self
                    .revisions
                    .lock()
                    .unwrap()
                    .entry(out.contact)
                    .or_default() += 1;
                Some(())
            },
        ) {
            // Don't publish uncertain views. Keep the peer visible to the next scope sweep.
            self.scopes_need_check.lock().unwrap().insert(out.contact);
            return Err(error);
        }
        self.refresh_group_views(&out);
        self.scopes_need_check.lock().unwrap().remove(&out.contact);
        self.views.lock().unwrap().insert(out.contact, out.view());
        if let Some(events) = &self.scope_evicted {
            for group in evicted {
                events(out.contact, group);
            }
        }
        Ok(())
    }

    /// Delete expired keys, retired records, pending records and strict restart requests (and
    /// re-stamp keys issued under an unset clock) for every given contact. Run at startup.
    pub async fn expire_all(
        &self,
        contacts: impl IntoIterator<Item = NodeId>,
        now_ms: u64,
    ) -> (ExpireAllOutcome, Result<()>) {
        let mut first_error = None;
        let mut expired = ExpireAllOutcome::default();
        for contact in contacts {
            let result: Result<ExpireOutcome> = async {
                let guard = self.lock(contact).await?;
                self.expire_locked(&guard, now_ms)
            }
            .await;
            match result {
                Ok(outcome) => {
                    if outcome.pending_expired {
                        expired.pending_expired.push(contact);
                    }
                    if outcome.request_expired {
                        expired.request_expired.push(contact);
                    }
                    if outcome.skipped_expired > 0 {
                        expired
                            .skipped_expired
                            .push((contact, outcome.skipped_expired));
                    }
                    expired.scoped_pending_expired.extend(
                        outcome
                            .scoped_pending_expired
                            .iter()
                            .map(|group| (contact, *group)),
                    );
                    expired.scoped_request_expired.extend(
                        outcome
                            .scoped_request_expired
                            .iter()
                            .map(|group| (contact, *group)),
                    );
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        (expired, first_error.map_or(Ok(()), Err))
    }

    // ---- hello keys -----------------------------------------------------------------------

    /// Delete expired keys, retired records and pending records of one contact.
    pub fn expire_locked(&self, guard: &ContactGuard, now_ms: u64) -> Result<ExpireOutcome> {
        let contact = self.held(guard)?;
        let Some(mut file) = self.load(contact)? else {
            return Ok(ExpireOutcome::default());
        };
        let outcome = file.expire(now_ms);
        if outcome.changed {
            self.save(&file)?;
        }
        Ok(outcome)
    }

    #[cfg(test)]
    pub async fn expire(&self, contact: NodeId, now_ms: u64) -> Result<bool> {
        let guard = self.lock(contact).await?;
        Ok(self.expire_locked(&guard, now_ms)?.changed)
    }

    #[cfg(test)]
    pub async fn expire_outcome(&self, contact: NodeId, now_ms: u64) -> Result<ExpireOutcome> {
        let guard = self.lock(contact).await?;
        self.expire_locked(&guard, now_ms)
    }

    /// Issue a new hello key to the guard's contact and save its secret BEFORE returning, so a
    /// Hello is never sent whose key was not saved. Queues nothing. `None` at the 64-key cap
    /// (nothing is ever evicted to make room). Also expires old keys first.
    pub fn issue_hello_locked(
        &self,
        guard: &ContactGuard,
        now_ms: u64,
    ) -> Result<Option<HelloIssue>> {
        let contact = self.held(guard)?;
        if let Some(group) = guard.group
            && let Some(file) = self.load_raw(contact)?
            && !file.group_scopes.contains_key(&group)
            && file.sessions.len()
                + file
                    .group_scopes
                    .values()
                    .map(|scope| scope.sessions.len())
                    .sum::<usize>()
                >= MAX_SESSIONS
        {
            return Ok(None);
        }
        let mut file = self
            .load_scope(guard, true)?
            .unwrap_or_else(|| SessionFile::fresh(self.owner, contact, now_ms));
        let expired = file.expire(now_ms).changed;
        if file.issued.len() >= MAX_UNUSED_KEYS {
            if expired {
                self.save_scope(guard, &file)?;
            }
            return Ok(None);
        }
        let issue = file.new_key(now_ms)?;
        self.save_scope(guard, &file)?;
        self.cap_reported.lock().unwrap().remove(&contact);
        Ok(Some(issue))
    }

    pub async fn issue_hello(&self, contact: NodeId, now_ms: u64) -> Result<Option<HelloIssue>> {
        let guard = self.lock(contact).await?;
        self.issue_hello_locked(&guard, now_ms)
    }

    /// True the first time the cap is reported for a contact (until a key is issued again).
    pub fn report_cap_once(&self, contact: NodeId) -> bool {
        self.cap_reported.lock().unwrap().insert(contact)
    }

    /// Whether a replacement hello may be issued to this contact now (memory only).
    pub fn replacement_allowed(&self, contact: NodeId, now: Instant) -> bool {
        self.replaced
            .lock()
            .unwrap()
            .get(&contact)
            .is_none_or(|last| now.saturating_duration_since(*last) >= REPLACEMENT_INTERVAL)
    }

    /// Keep the hello key a contact offers: highest id only (an equal or lower id changes
    /// nothing), and never one below the reset or consumed-offer floor (E-27, E-46: see
    /// `peer_hello_floor_locked`). Always remembers the envelope id, so a duplicate of an accepted
    /// hello can be recognised later. Returns whether the stored hello key changed.
    pub fn record_peer_hello_locked(
        &self,
        guard: &ContactGuard,
        id: u64,
        hk_public: [u8; 32],
        envelope_id: Uuid,
        now_ms: u64,
    ) -> Result<bool> {
        // Match new_key: after use, the saved floor must be strictly above this id.
        ensure!(
            (1..u64::MAX).contains(&id) && hk_public != [0; 32],
            "invalid hello"
        );
        let contact = self.held(guard)?;
        let stored = self.load_scope(guard, true)?;
        if stored.is_none() && guard.group.is_some() {
            return Ok(false);
        }
        let mut file = stored.unwrap_or_else(|| SessionFile::fresh(self.owner, contact, now_ms));
        let changed =
            id >= file.peer_hello_floor && file.peer_hello.as_ref().is_none_or(|peer| id > peer.id);
        let mut dirty = changed;
        if changed {
            file.peer_hello = Some(PeerHello { id, hk_public });
        }
        if !file.peer_hello_envelopes.contains(&envelope_id) {
            remember(&mut file.peer_hello_envelopes, envelope_id);
            dirty = true;
        }
        if !file.peer_speaks_protocol {
            file.peer_speaks_protocol = true;
            // E-123: if the contact's first hello arrives while our newest issued key is already
            // confirmed (possibly ignored while they had changing keys off), durably mark a
            // one-time re-offer in the same atomic save so a restart before queueing never loses it.
            if changed && guard.group.is_none() && file.issued.last().is_some_and(|key| key.acked) {
                file.reoffer_hello = true;
            }
            dirty = true;
        }
        if dirty {
            self.save_scope(guard, &file)?;
        }
        Ok(changed)
    }

    pub async fn record_peer_hello(
        &self,
        contact: NodeId,
        id: u64,
        hk_public: [u8; 32],
        envelope_id: Uuid,
        now_ms: u64,
    ) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.record_peer_hello_locked(&guard, id, hk_public, envelope_id, now_ms)
    }

    /// The lowest Hello id still usable after a reset or consuming a previous offer.
    pub fn peer_hello_floor_locked(&self, guard: &ContactGuard) -> Result<u64> {
        Ok(self
            .load_scope(guard, true)?
            .map_or(0, |file| file.peer_hello_floor))
    }

    /// True when `envelope_id` is one of the last 8 Hellos accepted from the contact.
    pub fn hello_accepted_envelope_locked(
        &self,
        guard: &ContactGuard,
        envelope_id: Uuid,
    ) -> Result<bool> {
        Ok(self
            .load_scope(guard, true)?
            .is_some_and(|file| file.peer_hello_envelopes.contains(&envelope_id)))
    }

    pub async fn hello_accepted_envelope(
        &self,
        contact: NodeId,
        envelope_id: Uuid,
    ) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.hello_accepted_envelope_locked(&guard, envelope_id)
    }

    /// Remember that a Hello for key `hello_id` was queued in the outbox as `envelope_id`.
    pub fn note_hello_queued_locked(
        &self,
        guard: &ContactGuard,
        hello_id: u64,
        envelope_id: Uuid,
        now_ms: u64,
    ) -> Result<bool> {
        let Some(mut file) = self.load_scope(guard, true)? else {
            return Ok(false);
        };
        let Some(key) = file.issued.iter_mut().find(|key| key.id == hello_id) else {
            return Ok(false);
        };
        remember(&mut key.envelopes, envelope_id);
        key.last_queued_ms = Some(now_ms);
        if guard.group.is_none() {
            file.reoffer_hello = false;
        }
        self.save_scope(guard, &file)?;
        Ok(true)
    }

    /// Clear a pending E-123 first-hello re-offer flag (called only when a live Hello to this
    /// contact is already waiting in the outbox).
    pub async fn clear_reoffer_hello(&self, contact: NodeId) -> Result<()> {
        let guard = self.lock(contact).await?;
        let Some(mut file) = self.load_scope(&guard, true)? else {
            return Ok(());
        };
        if !file.reoffer_hello {
            return Ok(());
        }
        file.reoffer_hello = false;
        self.save_scope(&guard, &file)?;
        Ok(())
    }

    pub async fn note_hello_queued(
        &self,
        contact: NodeId,
        hello_id: u64,
        envelope_id: Uuid,
        now_ms: u64,
    ) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.note_hello_queued_locked(&guard, hello_id, envelope_id, now_ms)
    }

    /// The Hello with this envelope id was confirmed by the peer. Returns whether a key was newly
    /// marked acknowledged.
    pub fn mark_hello_acked_locked(&self, guard: &ContactGuard, envelope_id: Uuid) -> Result<bool> {
        let Some(mut file) = self.load_scope(guard, true)? else {
            return Ok(false);
        };
        let Some(key) = file
            .issued
            .iter_mut()
            .find(|key| key.envelopes.contains(&envelope_id))
        else {
            return Ok(false);
        };
        if key.acked {
            return Ok(false);
        }
        key.acked = true;
        self.save_scope(guard, &file)?;
        Ok(true)
    }

    pub async fn mark_hello_acked(&self, contact: NodeId, envelope_id: Uuid) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.mark_hello_acked_locked(&guard, envelope_id)
    }

    /// Delete hello key `id` durably and return its secret. If at least 10 minutes passed since
    /// the last replacement for this contact (memory only), also issue one replacement in the
    /// same write. The receive path calls this only after the session started with the key is
    /// saved. This is the one operation that loads WITHOUT the half-done-deletion repair (it is
    /// the deletion). An unknown key is `SessionError::UnknownHelloKey`.
    pub fn consume_hello_locked(
        &self,
        guard: &ContactGuard,
        id: u64,
        now_ms: u64,
        now: Instant,
    ) -> Result<Consumed> {
        let contact = self.held(guard)?;
        let Some(mut file) = self.load_scope(guard, false)? else {
            bail!("no hello key for this contact");
        };
        let Some(at) = file.issued.iter().position(|key| key.id == id) else {
            return Err(SessionError::UnknownHelloKey.into());
        };
        let key = file.issued.remove(at);
        let replacement = if self.replacement_allowed(contact, now) {
            file.new_key(now_ms).map(Some)?
        } else {
            None
        };
        self.save_scope(guard, &file)?;
        if replacement.is_some() {
            self.replaced.lock().unwrap().insert(contact, now);
            self.cap_reported.lock().unwrap().remove(&contact);
        }
        Ok(Consumed {
            secret: key.secret,
            replacement,
        })
    }

    pub async fn consume_hello(
        &self,
        contact: NodeId,
        id: u64,
        now_ms: u64,
        now: Instant,
    ) -> Result<Consumed> {
        let guard = self.lock(contact).await?;
        self.consume_hello_locked(&guard, id, now_ms, now)
    }

    /// The secret of hello key `id`, WITHOUT consuming it (`None` when it is not held).
    pub fn hello_secret_locked(
        &self,
        guard: &ContactGuard,
        id: u64,
    ) -> Result<Option<HelloSecret>> {
        Ok(self.load_scope(guard, true)?.and_then(|file| {
            file.issued
                .iter()
                .find(|key| key.id == id)
                .map(|key| key.secret.clone())
        }))
    }

    /// Everything about one contact except secrets.
    pub fn list_locked(&self, guard: &ContactGuard) -> Result<Option<ContactSnapshot>> {
        Ok(self.load_scope(guard, true)?.map(|file| ContactSnapshot {
            keys: file
                .issued
                .iter()
                .map(|key| KeyInfo {
                    id: key.id,
                    hk_public: x25519_public_key(key.secret.expose()),
                    created_ms: key.created_ms,
                    age_known: key.age_known,
                    acked: key.acked,
                    envelopes: key.envelopes.clone(),
                    last_queued_ms: key.last_queued_ms,
                })
                .collect(),
            peer_hello_id: file.peer_hello.as_ref().map(|peer| peer.id),
            peer_speaks_protocol: file.peer_speaks_protocol,
            reoffer_hello: file.reoffer_hello,
        }))
    }

    pub async fn list(&self, contact: NodeId) -> Result<Option<ContactSnapshot>> {
        let guard = self.lock(contact).await?;
        self.list_locked(&guard)
    }

    /// The hello key a contact offered us (a session is started with it).
    pub fn peer_hello_locked(&self, guard: &ContactGuard) -> Result<Option<(u64, [u8; 32])>> {
        Ok(self
            .load_scope(guard, true)?
            .and_then(|file| file.peer_hello.map(|peer| (peer.id, peer.hk_public))))
    }

    #[cfg(test)]
    pub async fn peer_hello(&self, contact: NodeId) -> Result<Option<(u64, [u8; 32])>> {
        let guard = self.lock(contact).await?;
        self.peer_hello_locked(&guard)
    }

    // ---- sessions -------------------------------------------------------------------------

    /// True once a Hello or a `Secure` message from this contact was accepted: the contact speaks
    /// the protocol, so a first flight to it may be sent.
    pub fn peer_speaks_locked(&self, guard: &ContactGuard) -> Result<bool> {
        Ok(self
            .load_scope(guard, true)?
            .is_some_and(|file| file.peer_speaks_protocol))
    }

    /// True once a `Secure` message from this contact was accepted (not merely: a session
    /// exists).
    pub fn peer_secure_seen_locked(&self, guard: &ContactGuard) -> Result<bool> {
        Ok(self
            .load_scope(guard, true)?
            .is_some_and(|file| file.peer_secure_seen))
    }

    pub async fn peer_secure_seen(&self, contact: NodeId) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.peer_secure_seen_locked(&guard)
    }

    /// Any session record at all (active or retired).
    pub fn has_session_locked(&self, guard: &ContactGuard) -> Result<bool> {
        Ok(self
            .load_scope(guard, true)?
            .is_some_and(|file| !file.sessions.is_empty()))
    }

    pub async fn has_session(&self, contact: NodeId) -> Result<bool> {
        let guard = self.lock(contact).await?;
        self.has_session_locked(&guard)
    }

    /// About the active session, without secrets. `None` when there is none.
    pub fn active_summary_locked(&self, guard: &ContactGuard) -> Result<Option<ActiveSummary>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        let Some(record) = file.active_record() else {
            return Ok(None);
        };
        Ok(Some(ActiveSummary {
            id: record.id,
            role: record.role,
            first_flight: record.first_flight,
            established: record.ratchet.session()?.is_established(),
            sends_since_last_receive: record.sends_since_last_receive,
            sessions: file.sessions.len(),
            retired: file.sessions.iter().filter(|record| record.retired).count(),
        }))
    }

    pub async fn active_summary(&self, contact: NodeId) -> Result<Option<ActiveSummary>> {
        let guard = self.lock(contact).await?;
        self.active_summary_locked(&guard)
    }

    /// Record a session we started as the initiator (built with `ratchet::start_session`, nothing
    /// encrypted yet). It becomes the active session. An existing active session is never
    /// replaced: that is `SessionError::ActiveSessionExists` and nothing changes. If the first
    /// flight used the peer's hello key, the peer's stored one-time hello is cleared (when it is
    /// still that key). Four records is the bound; the oldest retired one is dropped to make room,
    /// and four with none retired is `SessionError::TooManySessions`. Returns the record id.
    pub fn begin_session_initiator_locked(
        &self,
        guard: &ContactGuard,
        session: &Session,
        first_flight: FirstFlight,
        our_ek_pub: [u8; 32],
        now_ms: u64,
    ) -> Result<u32> {
        let contact = self.held(guard)?;
        let init = session
            .init()
            .context("not a fresh initiator session (no first-flight block)")?;
        ensure!(
            init.ek_pub == our_ek_pub
                && FirstFlight::of(init.hello_id) == first_flight
                && session.ns() == 0
                && !session.is_established(),
            "session does not match the stated first flight"
        );
        let mut file = self
            .load_scope(guard, true)?
            .unwrap_or_else(|| SessionFile::fresh(self.owner, contact, now_ms));
        if file.active.is_some() {
            return Err(SessionError::ActiveSessionExists.into());
        }
        let mut before = Box::new(file.clone());
        file.make_room()?;
        let id = file.allocate_session_id()?;
        file.sessions.push(SessionRecord {
            id,
            role: Role::Initiator,
            ratchet: RatchetBlob::from_session(session),
            first_flight,
            hello_id: init.hello_id,
            our_ek_pub: Some(Key32(our_ek_pub)),
            peer_ek_pub: None,
            started_ms: now_ms,
            retired: false,
            pending: false,
            retired_ms: None,
            ack_due: false,
            seen_labels: Vec::new(),
            sends_since_last_receive: 0,
            catch_up_spent: 0,
            summary_spent: 0,
            recent_send_pubs: Vec::new(),
        });
        file.active = Some(id);
        if let Some(used) = init.hello_id
            && file.peer_hello.as_ref().is_some_and(|peer| peer.id == used)
        {
            file.peer_hello = None;
            // A receipt may never reach the peer on a one-way route. A delayed retry
            // must not restore this offer. A proven unsent rollback restores both fields.
            file.peer_hello_floor = file.peer_hello_floor.max(used.saturating_add(1));
        }
        self.save_scope(guard, &file)?;
        if guard.group.is_none() {
            if !before.group_scopes.is_empty()
                && let Some(saved) = self.load_raw(contact)?
            {
                before.group_scopes = saved.group_scopes;
                before.group_window_order = saved.group_window_order;
            }
            self.starts
                .lock()
                .unwrap()
                .insert(contact, (self.revision(contact), before));
        }
        Ok(id)
    }

    /// Encrypt on the ACTIVE session and save the advanced session durably BEFORE returning, so a
    /// message key is never used for two plaintexts (a crash afterwards loses one message number,
    /// a harmless gap). Counts the send; at 950 sends since the last receive it refuses with
    /// `SessionError::SessionFull` (no change). No active session is `SessionError::NoSession`.
    pub fn encrypt_locked(&self, guard: &ContactGuard, plaintext: &[u8]) -> Result<Sealed> {
        let file = self
            .load_scope(guard, true)?
            .ok_or(SessionError::NoSession)?;
        let active = file.active.ok_or(SessionError::NoSession)?;
        self.encrypt_on_locked(guard, active, plaintext)
    }

    /// Encrypt on a named non-retired record (active or pending) and save durably BEFORE
    /// returning. Only receipts use this for a pending record; texts always use `encrypt_locked`
    /// (active only). Refuses a missing or retired record with `SessionError::NoSession` and a
    /// record at 950 sends since its last receive with `SessionError::SessionFull`.
    pub fn encrypt_on_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
        plaintext: &[u8],
    ) -> Result<Sealed> {
        let contact = self.held(guard)?;
        let mut file = self
            .load_scope(guard, true)?
            .ok_or(SessionError::NoSession)?;
        let is_active = file.active == Some(record_id);
        // The state to give back if an active direct message never leaves: the file before the
        // session start when this send made the active session (nothing saved since), else now.
        let revision_before = self.revision(contact);
        let (before, started) = if is_active && guard.group.is_none() {
            match self.starts.lock().unwrap().remove(&contact) {
                Some((revision, snapshot)) if revision == revision_before => (snapshot, true),
                _ => (Box::new(file.clone()), false),
            }
        } else {
            (Box::new(file.clone()), false)
        };
        let record = file
            .sessions
            .iter_mut()
            .find(|record| record.id == record_id && !record.retired)
            .ok_or(SessionError::NoSession)?;
        if record.sends_since_last_receive >= MAX_SENDS_SINCE_RECEIVE {
            return Err(SessionError::SessionFull.into());
        }
        let session = record.ratchet.session()?;
        let (next, header, ciphertext) = session
            .encrypt(plaintext)
            .map_err(|error| anyhow::anyhow!("encrypt failed: {}", error.name()))?;
        record.ratchet = RatchetBlob::from_session(&next);
        record.sends_since_last_receive += 1;
        let sends_since_last_receive = record.sends_since_last_receive;
        if record.ack_due && session.is_established() {
            // Any message encrypted on an established initiator carries our new ratchet key and
            // proves the session, so no separate SessionAck is still owed.
            record.ack_due = false;
        }
        // The key this message was sent under (the record's current sending key). Kept in the
        // same write as the advanced session, so a reset or stored-receipt check can match it.
        if record.recent_send_pubs.last() != Some(&Key32(header.ratchet_pub)) {
            record.recent_send_pubs.push(Key32(header.ratchet_pub));
            if record.recent_send_pubs.len() > MAX_RECENT_SEND_PUBS {
                record.recent_send_pubs.remove(0);
            }
        }
        self.save_scope(guard, &file)?;
        Ok(Sealed {
            label: Label::of(&header),
            header,
            ciphertext,
            record_id,
            is_active,
            sends_since_last_receive,
            unsent: UnsentToken {
                store: self.id,
                contact,
                before,
                group: guard.group,
                revision_after: self.revision(contact),
                started,
            },
        })
    }

    /// Seal a catch-up frame on the active session and save the advanced session with the
    /// D-50(3) catch-up credit spent in the same durable write. At four seals since the last
    /// committed receive it refuses with `SessionError::CatchUpExhausted` and changes nothing.
    /// A seal that never reaches the wire still spends credit: callers never roll this back.
    pub fn encrypt_catchup_locked(&self, guard: &ContactGuard, plaintext: &[u8]) -> Result<Sealed> {
        let file = self
            .load_scope(guard, true)?
            .ok_or(SessionError::NoSession)?;
        let active = file.active.ok_or(SessionError::NoSession)?;
        self.encrypt_control_locked(guard, active, plaintext, ControlSeal::CatchUp)
    }

    /// Charge only ratchet-sealed GroupHave announcements, never ordinary receipts
    /// or queued control rows. No refund on a failed write after sealing.
    pub fn encrypt_scoped_summary_locked(
        &self,
        guard: &ContactGuard,
        plaintext: &[u8],
    ) -> Result<Sealed> {
        ensure!(
            guard.group.is_some(),
            "a group summary needs a scoped session"
        );
        let active = self
            .load_scope(guard, true)?
            .and_then(|file| file.active)
            .ok_or(SessionError::NoSession)?;
        self.encrypt_control_locked(guard, active, plaintext, ControlSeal::ScopedSummary)
    }

    /// Seal a catch-up reply on the exact non-retired receive record it answers. A missing or
    /// retired record is `SessionError::NoSession`, never a fallback to another record, so a
    /// reply job cannot spend a credit on an unrelated session.
    pub fn encrypt_catchup_on_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
        plaintext: &[u8],
    ) -> Result<Sealed> {
        self.encrypt_control_locked(guard, record_id, plaintext, ControlSeal::CatchUp)
    }

    fn encrypt_control_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
        plaintext: &[u8],
        kind: ControlSeal,
    ) -> Result<Sealed> {
        let contact = self.held(guard)?;
        let mut file = self
            .load_scope(guard, true)?
            .ok_or(SessionError::NoSession)?;
        let is_active = file.active == Some(record_id);
        let before = Box::new(file.clone());
        let record = file
            .sessions
            .iter_mut()
            .find(|record| record.id == record_id && !record.retired)
            .ok_or(SessionError::NoSession)?;
        if record.sends_since_last_receive >= MAX_SENDS_SINCE_RECEIVE {
            return Err(SessionError::SessionFull.into());
        }
        let (spent, limit, exhausted) = match kind {
            ControlSeal::CatchUp => (
                &mut record.catch_up_spent,
                MAX_CATCHUP_SEALS,
                SessionError::CatchUpExhausted,
            ),
            ControlSeal::ScopedSummary => (
                &mut record.summary_spent,
                MAX_SUMMARY_SEALS,
                SessionError::SummaryExhausted,
            ),
        };
        if *spent >= limit {
            return Err(exhausted.into());
        }
        *spent += 1;
        let session = record.ratchet.session()?;
        let (next, header, ciphertext) = session
            .encrypt(plaintext)
            .map_err(|error| anyhow::anyhow!("encrypt failed: {}", error.name()))?;
        record.ratchet = RatchetBlob::from_session(&next);
        record.sends_since_last_receive += 1;
        let sends_since_last_receive = record.sends_since_last_receive;
        if record.ack_due && session.is_established() {
            record.ack_due = false;
        }
        if record.recent_send_pubs.last() != Some(&Key32(header.ratchet_pub)) {
            record.recent_send_pubs.push(Key32(header.ratchet_pub));
            if record.recent_send_pubs.len() > MAX_RECENT_SEND_PUBS {
                record.recent_send_pubs.remove(0);
            }
        }
        self.save_scope(guard, &file)?;
        Ok(Sealed {
            label: Label::of(&header),
            header,
            ciphertext,
            record_id,
            is_active,
            sends_since_last_receive,
            unsent: UnsentToken {
                store: self.id,
                contact,
                before,
                group: guard.group,
                revision_after: self.revision(contact),
                started: false,
            },
        })
    }

    /// The persisted D-50(3) catch-up seal count of a non-retired record (read only).
    #[cfg(test)]
    pub fn catch_up_spent_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
    ) -> Result<Option<u8>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        Ok(file
            .record(record_id)
            .filter(|record| !record.retired)
            .map(|record| record.catch_up_spent))
    }

    /// Return the id of a non-retired initiator record that still owes a `SessionAck` (used by
    /// `hello_pass` to heal a crash between establishing commit and ack minting).
    pub fn ack_due_record_locked(&self, guard: &ContactGuard) -> Result<Option<u32>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        Ok(file
            .sessions
            .iter()
            .find(|record| !record.retired && record.role == Role::Initiator && record.ack_due)
            .map(|record| record.id))
    }

    /// Mint a `SessionAck` on a named initiator record that has `ack_due == true`, clearing
    /// `ack_due` in the same durable save BEFORE returning. Returns `None` if the record is gone,
    /// retired, no longer owes an ack, or is already at `MAX_SENDS_SINCE_RECEIVE`.
    pub fn mint_session_ack_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
        plaintext: &[u8],
    ) -> Result<Option<Sealed>> {
        let contact = self.held(guard)?;
        let Some(mut file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        let is_active = file.active == Some(record_id);
        let before = Box::new(file.clone());
        let Some(record) = file.sessions.iter_mut().find(|record| {
            record.id == record_id && !record.retired && record.role == Role::Initiator
        }) else {
            return Ok(None);
        };
        if !record.ack_due {
            return Ok(None);
        }
        if record.sends_since_last_receive >= MAX_SENDS_SINCE_RECEIVE {
            record.ack_due = false;
            self.save_scope(guard, &file)?;
            return Ok(None);
        }
        let session = record.ratchet.session()?;
        let (next, header, ciphertext) = session
            .encrypt(plaintext)
            .map_err(|error| anyhow::anyhow!("session ack encrypt failed: {}", error.name()))?;
        record.ratchet = RatchetBlob::from_session(&next);
        record.sends_since_last_receive += 1;
        let sends_since_last_receive = record.sends_since_last_receive;
        record.ack_due = false;
        if record.recent_send_pubs.last() != Some(&Key32(header.ratchet_pub)) {
            record.recent_send_pubs.push(Key32(header.ratchet_pub));
            if record.recent_send_pubs.len() > MAX_RECENT_SEND_PUBS {
                record.recent_send_pubs.remove(0);
            }
        }
        self.save_scope(guard, &file)?;
        Ok(Some(Sealed {
            label: Label::of(&header),
            header,
            ciphertext,
            record_id,
            is_active,
            sends_since_last_receive,
            unsent: UnsentToken {
                store: self.id,
                contact,
                before,
                group: guard.group,
                revision_after: self.revision(contact),
                started: false,
            },
        }))
    }

    /// Answer-record rule (slice 4b): if the message arrived on (or its label is owned by) the
    /// pending record, answer on the pending record so our fresh ratchet key reaches the peer and
    /// `Ns` advances past 0; otherwise answer on the active record (including for messages from a
    /// retired record or an already-promoted pending record).
    pub fn reply_record_locked(
        &self,
        guard: &ContactGuard,
        via: Option<u32>,
    ) -> Result<Option<u32>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        if let Some(id) = via
            && file.record(id).is_some_and(|record| record.pending)
        {
            return Ok(Some(id));
        }
        Ok(file.active)
    }

    /// Resolve which live record owns any of `labels` (for a plain `ReceiptRequest` that carries
    /// no ratchet header): prefers the active record if it holds any label, else the pending
    /// record if it holds one, else `None`.
    pub fn label_owner_locked(
        &self,
        guard: &ContactGuard,
        labels: &[Label],
    ) -> Result<Option<u32>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        if let Some(active) = file.active_record()
            && labels
                .iter()
                .any(|label| active.seen_labels.contains(label))
        {
            return Ok(Some(active.id));
        }
        if let Some(pending) = file.pending_record()
            && labels
                .iter()
                .any(|label| pending.seen_labels.contains(label))
        {
            return Ok(Some(pending.id));
        }
        Ok(None)
    }

    /// Send counter info for a specific non-retired record (active or pending).
    pub fn record_send_info_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
    ) -> Result<Option<RecordSendInfo>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(None);
        };
        Ok(file
            .record(record_id)
            .filter(|record| !record.retired)
            .map(|record| RecordSendInfo {
                id: record.id,
                sends_since_last_receive: record.sends_since_last_receive,
            }))
    }

    /// The own sending ratchet public keys of ONE specific non-retired record (stored-receipt
    /// reuse check for the answer record, slice 4b C2).
    pub fn record_sending_keys_locked(
        &self,
        guard: &ContactGuard,
        record_id: u32,
    ) -> Result<Vec<[u8; 32]>> {
        let Some(file) = self.load_scope(guard, true)? else {
            return Ok(Vec::new());
        };
        Ok(file
            .record(record_id)
            .filter(|record| !record.retired)
            .map(|record| record.recent_send_pubs.iter().map(|key| key.0).collect())
            .unwrap_or_default())
    }

    /// The own sending ratchet public keys of every NON-RETIRED record of this contact (orphan
    /// check for re-encryption, slice 4b C3: once an old session is retired at promotion, its
    /// outbox entries become orphans and move onto the promoted session).
    pub fn live_sending_keys_locked(&self, guard: &ContactGuard) -> Result<Vec<[u8; 32]>> {
        let mut keys: Vec<[u8; 32]> = Vec::new();
        if let Some(file) = self.load_scope(guard, true)? {
            for key in file
                .sessions
                .iter()
                .filter(|record| !record.retired)
                .flat_map(|record| &record.recent_send_pubs)
            {
                if !keys.contains(&key.0) {
                    keys.push(key.0);
                }
            }
        }
        Ok(keys)
    }

    /// The own sending ratchet public keys of every current session record of this contact (each
    /// record keeps its last 8; retired records count too, they may still be answered about): the
    /// keys a `SessionReset` may legitimately name. A pure read, in the order of the records and,
    /// inside one record, oldest first; a key shared by two records appears once.
    pub fn sending_keys_locked(&self, guard: &ContactGuard) -> Result<Vec<[u8; 32]>> {
        let mut keys: Vec<[u8; 32]> = Vec::new();
        if let Some(file) = self.load_scope(guard, true)? {
            for key in file
                .sessions
                .iter()
                .flat_map(|record| &record.recent_send_pubs)
            {
                if !keys.contains(&key.0) {
                    keys.push(key.0);
                }
            }
        }
        Ok(keys)
    }

    /// The lowest unused hello id this node still holds for the contact (its next id when it holds
    /// none; a clock-seeded id when there is no file). Sent in a `SessionReset` so the peer can
    /// tell a stored hello key that is now dead (lower id) from one issued after the state was lost.
    pub fn hello_floor_locked(&self, guard: &ContactGuard, now_ms: u64) -> Result<u64> {
        Ok(match self.load_scope(guard, true)? {
            Some(file) => file.issued.first().map_or(file.next_hello_id, |key| key.id),
            None => now_ms.max(1),
        })
    }

    /// Act on a `SessionReset` from the contact. Only a reset whose `failed_ratchet_pub` is one of
    /// OUR recent sending keys of a current record counts (a stale reset cannot match a newer
    /// session: new sessions have new keys). The matching record is removed in ONE save:
    /// - active match: `active` becomes `None`, a pending record (if any) is left alone (never
    ///   adopted without proof), a durable `lost` entry is appended to `restart_log`, and
    ///   `peer_hello` is dropped ONLY when its id is below `hello_floor`, and `hello_floor` is kept
    ///   as `peer_hello_floor` so a later Hello below it is refused too (E-27); `peer_secure_seen`
    ///   stays;
    /// - pending match: removes only the pending record (`PendingDropped`);
    /// - retired match: removes only the retired record (`RetiredDropped`).
    ///
    /// A reset that matches nothing changes nothing.
    pub fn apply_reset_locked(
        &self,
        guard: &ContactGuard,
        failed_ratchet_pub: [u8; 32],
        hello_floor: u64,
        now_ms: u64,
    ) -> Result<ResetApplied> {
        let Some(mut file) = self.load_scope(guard, true)? else {
            return Ok(ResetApplied::NoMatch);
        };
        let matching = |record: &SessionRecord| {
            record
                .recent_send_pubs
                .iter()
                .any(|key| key.0 == failed_ratchet_pub)
        };
        if !file.sessions.iter().any(matching) {
            return Ok(ResetApplied::NoMatch);
        }
        let active_lost = file
            .sessions
            .iter()
            .any(|record| matching(record) && Some(record.id) == file.active);
        let pending_dropped = file
            .sessions
            .iter()
            .any(|record| matching(record) && record.pending);
        file.sessions.retain(|record| !matching(record));
        let mut hello_cleared = false;
        if active_lost {
            file.active = None;
            // Remembered for Hellos that arrive later (E-27), not only the one held now.
            file.peer_hello_floor = file.peer_hello_floor.max(hello_floor);
            if file
                .peer_hello
                .as_ref()
                .is_some_and(|peer| peer.id < hello_floor)
            {
                file.peer_hello = None;
                hello_cleared = true;
            }
            file.push_restart_log(now_ms, RestartHow::Lost, None)?;
        }
        self.save_scope(guard, &file)?;
        Ok(if active_lost {
            ResetApplied::ActiveLost { hello_cleared }
        } else if pending_dropped {
            ResetApplied::PendingDropped
        } else {
            ResetApplied::RetiredDropped
        })
    }

    /// Give back the message number of a message that provably never left: restore the contact's
    /// file to exactly the state before the send (the counter of sends since the last receive
    /// included; a session the send started is removed and the peer's hello key it consumed is
    /// back). It is taken ONLY if the file is still the one this send's encrypt saved: any other
    /// save since (another send, a receive, a hello note) refuses the rollback and returns false,
    /// leaving the gap and the counter as they are (a gap is harmless; the 950 cap bounds it).
    /// Returns true when the state was restored. The caller must only call this when no byte of
    /// the envelope was written to any connection.
    pub fn rollback_unsent_locked(&self, guard: &ContactGuard, token: UnsentToken) -> Result<bool> {
        let contact = self.held(guard)?;
        ensure!(
            token.store == self.id && token.contact == contact && token.group == guard.group,
            "rollback token belongs to another contact or store"
        );
        if self.revision(contact) != token.revision_after {
            return Ok(false);
        }
        self.save_scope(guard, &token.before)?;
        Ok(true)
    }

    /// Step 1 of receiving a `Secure` message: decide which session it belongs to and decrypt on a
    /// COPY. Writes nothing (apart from completing a half-done hello deletion, if one is found).
    ///
    /// `label_known` is true when the caller's inbox already holds this message's label; together
    /// with this contact's per-session label logs it makes a message a duplicate. `fresh_secret`
    /// is used only if a DH step or a first flight happens. `restart_allowed` is whether the
    /// caller's per-contact restart accept budget has room. `blocked` is true for a blocked
    /// contact (D-42): its restart is dropped (`Filtered`) with nothing saved, so a blocked
    /// contact can neither store a strict restart request nor have an approved one cleared.
    ///
    /// Classification (docs/forward-secrecy-spec.md, Slice 4b section 4):
    /// 1. Stored sessions are always tried first (only the matching responder for a seen `ek_pub`;
    ///    otherwise active, then pending, then retired). If a pending record decrypts with
    ///    `Session::confirmed()`, promotion is planned inside `next` (one atomic save: pending
    ///    becomes active, previous established active is retired with `retired_ms` or an
    ///    unestablished initiator is dropped, and a `confirmed` entry is appended to `restart_log`).
    /// 2. If decrypt fails and the label was already known: `Received::Duplicate { label, via }`.
    /// 3. For a header with `init`: refused ek -> `Ignored`; seen ek with no responder record ->
    ///    orphaned ek (`Reset`); unknown hello or failed first-flight decrypt -> `Reset`;
    ///    decrypted with no active and `!peer_secure_seen` -> normal active session (row 7);
    ///    decrypted against an unestablished initiator -> race rule (row 8);
    ///    decrypted with `peer_secure_seen` and absent or established active -> restart (row 9
    ///    creates/replaces a pending responder record if `restart_allowed`, else row 10 `Deferred`).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn try_receive_locked<'g>(
        &self,
        guard: &'g ContactGuard,
        identity: &Identity,
        peer: PublicKey,
        header: &Header,
        ciphertext: &[u8],
        label_known: bool,
        fresh_secret: [u8; 32],
        now_ms: u64,
        restart_allowed: bool,
    ) -> Result<Received<'g>> {
        self.try_receive_filtered_locked(
            guard,
            identity,
            peer,
            header,
            ciphertext,
            label_known,
            fresh_secret,
            now_ms,
            restart_allowed,
            false,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn try_receive_filtered_locked<'g>(
        &self,
        guard: &'g ContactGuard,
        identity: &Identity,
        peer: PublicKey,
        header: &Header,
        ciphertext: &[u8],
        label_known: bool,
        fresh_secret: [u8; 32],
        now_ms: u64,
        restart_allowed: bool,
        blocked: bool,
        ignore_plaintext: Option<&PlaintextFilter<'_>>,
    ) -> Result<Received<'g>> {
        let contact = self.held(guard)?;
        ensure!(
            identity.id() == self.owner && peer.node_id() == contact,
            "receive with the wrong identity or contact"
        );
        let stored = self.load_scope(guard, true)?;
        let mut next = stored
            .clone()
            .unwrap_or_else(|| SessionFile::fresh(self.owner, contact, now_ms));
        let revision = self.revision(contact);
        let label = Label::of(header);
        let label_owner = next
            .sessions
            .iter()
            .find(|record| record.seen_labels.contains(&label))
            .map(|record| record.id);
        let seen = label_known || label_owner.is_some();
        let init = header.init;
        let ek_seen = init.is_some_and(|init| next.seen_eks.contains(&Key32(init.ek_pub)));
        let ek_refused = init.is_some_and(|init| next.refused_eks.contains(&Key32(init.ek_pub)));

        let mut had_established = false;
        let mut recent_initiator = false;
        for record in &next.sessions {
            if record.ratchet.session()?.is_established() {
                had_established = true;
            }
            if !record.retired
                && record.role == Role::Initiator
                && now_ms >= CLOCK_SET_MS
                && record.started_ms >= CLOCK_SET_MS
                && now_ms.saturating_sub(record.started_ms) < ESTABLISH_GRACE_MS
            {
                recent_initiator = true;
            }
        }

        // Candidate records: only the named responder session for a seen first-flight key (row 1),
        // else active first, then pending, then retired.
        let candidates: Vec<usize> = if ek_seen {
            let ek = init.map(|init| Key32(init.ek_pub));
            next.sessions
                .iter()
                .position(|record| record.role == Role::Responder && record.peer_ek_pub == ek)
                .into_iter()
                .collect()
        } else {
            let mut order: Vec<usize> = (0..next.sessions.len()).collect();
            order.sort_by_key(|index| {
                let record = &next.sessions[*index];
                (
                    Some(record.id) != next.active,
                    !record.pending,
                    record.retired,
                )
            });
            order
        };
        let mut first_error = None;
        let mut live_error = None;
        let mut live_chain = false;
        let mut stale = false;
        for index in candidates {
            let session = next.sessions[index].ratchet.session()?;
            let was_established = session.is_established();
            match session.decrypt(header, ciphertext, fresh_secret) {
                Ok((advanced, plaintext)) => {
                    if ignore_plaintext.is_some_and(|ignore| ignore(&plaintext)) {
                        return Ok(Received::Filtered);
                    }
                    let was_pending = next.sessions[index].pending;
                    let session_id = next.sessions[index].id;
                    let first_flight = next.sessions[index].first_flight;
                    let promote = was_pending && advanced.confirmed();
                    let ack_due_session = if !next.sessions[index].retired
                        && next.sessions[index].role == Role::Initiator
                        && !was_established
                        && advanced.is_established()
                    {
                        Some(session_id)
                    } else {
                        None
                    };
                    {
                        let record = &mut next.sessions[index];
                        record.ratchet = RatchetBlob::from_session(&advanced);
                        push_label(&mut record.seen_labels, label);
                        record.sends_since_last_receive = 0;
                        record.catch_up_spent = 0;
                        record.summary_spent = 0;
                        if promote {
                            record.pending = false;
                        }
                        if ack_due_session.is_some() {
                            record.ack_due = true;
                        }
                    }
                    let mut promoted = None;
                    if promote {
                        let prev_active = next.active;
                        next.active = Some(session_id);
                        if let Some(old_id) = prev_active
                            && old_id != session_id
                        {
                            let drop_old = match next.record(old_id) {
                                Some(old) => {
                                    old.role == Role::Initiator
                                        && !old.ratchet.session()?.is_established()
                                }
                                None => false,
                            };
                            if drop_old {
                                next.sessions.retain(|record| record.id != old_id);
                            } else if let Some(old) =
                                next.sessions.iter_mut().find(|record| record.id == old_id)
                            {
                                old.retired = true;
                                old.retired_ms = Some(now_ms);
                            }
                        }
                        promoted = Some(next.push_restart_log(
                            now_ms,
                            RestartHow::Confirmed,
                            Some(first_flight),
                        )?);
                    }
                    next.peer_secure_seen = true;
                    next.peer_speaks_protocol = true;
                    if next.active == Some(session_id) {
                        next.prune_retired(now_ms);
                    }
                    return Ok(Received::Message(Pending {
                        plaintext,
                        label,
                        kind: if seen {
                            ReceiveKind::Interrupted
                        } else {
                            ReceiveKind::New
                        },
                        session_id,
                        started: None,
                        pending_created: None,
                        promoted,
                        unconfirmed: was_pending && !promote,
                        ack_due_session,
                        guard,
                        revision,
                        next: Box::new(next),
                        consume_hello: None,
                    }));
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                    if session.remote_ratchet_public() == Some(header.ratchet_pub) {
                        // A past number on the live chain comes back as a plain `auth` error (the
                        // key of that number is gone): `nr()` is the only signal that it is stale.
                        if header.n >= session.nr() {
                            live_chain = true;
                            live_error.get_or_insert(error);
                        } else {
                            stale = true;
                        }
                    }
                }
            }
        }
        let stale = stale && !live_chain;
        // An ordinary repeat needs no I/O. Pickup must inspect its authenticated plaintext
        // before deciding whether the copy can be released.
        let unapproved_repeat = next
            .restart_request
            .as_ref()
            .filter(|req| !req.approved && init.is_some_and(|init| req.ek_pub == init.ek_pub))
            .map(|req| req.first_flight);
        let failure = |reason: UndecryptableReason, replayed: bool, ek_orphaned: bool| {
            if let Some(first_flight) = unapproved_repeat {
                Received::RestartRequested {
                    duplicate: true,
                    first_flight,
                }
            } else if seen {
                Received::Duplicate {
                    label,
                    via: label_owner,
                }
            } else {
                Received::Undecryptable {
                    reason,
                    live_chain,
                    stale,
                    first_flight: init.is_some(),
                    replayed,
                    had_established,
                    recent_initiator,
                    ek_orphaned,
                }
            }
        };
        let Some(init) = init else {
            return Ok(failure(
                live_error
                    .or(first_error)
                    .map_or(UndecryptableReason::NoSession, UndecryptableReason::of),
                false,
                false,
            ));
        };
        if let Some(first_flight) = unapproved_repeat.filter(|_| ignore_plaintext.is_none()) {
            return Ok(Received::RestartRequested {
                duplicate: true,
                first_flight,
            });
        }
        // Row 3: rejected first-flight key -> Ignored (never a reset).
        if ek_refused {
            return Ok(failure(
                live_error
                    .or(first_error)
                    .map_or(UndecryptableReason::NoSession, UndecryptableReason::of),
                true,
                false,
            ));
        }
        // Row 1 (failed decrypt on existing responder record) vs Row 4 (orphaned ek: in seen_eks,
        // no responder record names it, not refused -> Reset).
        if ek_seen {
            let has_responder = next.sessions.iter().any(|record| {
                record.role == Role::Responder && record.peer_ek_pub == Some(Key32(init.ek_pub))
            });
            return Ok(failure(
                live_error
                    .or(first_error)
                    .map_or(UndecryptableReason::NoSession, UndecryptableReason::of),
                true,
                !has_responder,
            ));
        }

        // Row 5 (unknown hello) and Row 6 (decrypt failure) happen BEFORE restart classification,
        // so an unknown hello or bad ciphertext always gets a reset and never burns the accept cap.
        let hello_secret = match init.hello_id {
            Some(id) => match next.issued.iter().find(|key| key.id == id) {
                Some(key) => Some(*key.secret.expose()),
                None => {
                    // If an approved strict request named a key that is now missing, clear the
                    // stale request so the contact's next attempt creates a fresh one.
                    if !blocked
                        && next
                            .restart_request
                            .as_ref()
                            .is_some_and(|req| req.approved && req.ek_pub == init.ek_pub)
                    {
                        next.restart_request = None;
                        self.save_scope(guard, &next)?;
                    }
                    return Ok(failure(UndecryptableReason::UnknownHello, false, false));
                }
            },
            None => None,
        };
        let accepted = match guard.group {
            Some(group) => ratchet::accept_group_first_flight(
                identity,
                peer,
                group,
                hello_secret,
                header,
                ciphertext,
                fresh_secret,
            ),
            None => ratchet::accept_first_flight_for(
                identity,
                peer,
                hello_secret,
                header,
                ciphertext,
                fresh_secret,
            ),
        };
        let (session, plaintext) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => return Ok(failure(UndecryptableReason::of(error), false, false)),
        };

        if ignore_plaintext.is_some_and(|ignore| ignore(&plaintext)) {
            return Ok(Received::Filtered);
        }
        if let Some(first_flight) = unapproved_repeat {
            return Ok(Received::RestartRequested {
                duplicate: true,
                first_flight,
            });
        }

        let active_established = match next.active_record() {
            Some(record) => record.ratchet.session()?.is_established(),
            None => false,
        };
        let race_active = next
            .active_record()
            .filter(|record| !active_established && record.role == Role::Initiator)
            .map(|record| record.id);
        let first_flight = FirstFlight::of(init.hello_id);
        let is_strict = self.is_strict(contact) || next.strict_restart;

        // Row 9 / Row 10 / Row 11: restart when peer_secure_seen (or fail-closed strict contact
        // whose session file was wiped) and active is absent or established (or non-race active).
        let is_restart = (next.active.is_none() && (next.peer_secure_seen || is_strict))
            || active_established
            || (next.active.is_some() && race_active.is_none());
        if is_restart && is_strict && blocked {
            // A restart from a blocked contact in strict mode would store a request for the
            // owner to review (or complete an approved one): dropped, nothing saved (D-42).
            return Ok(Received::Filtered);
        }
        if is_restart {
            let approved_match = next
                .restart_request
                .as_ref()
                .is_some_and(|req| req.approved && req.ek_pub == init.ek_pub);
            if is_strict && !approved_match {
                if !restart_allowed {
                    return Ok(Received::Deferred {
                        reason: DeferReason::RateLimit,
                    });
                }
                // `received_ms` is the handle approve and reject must name (security review N-3),
                // so a request that replaces another always gets a different one, even within
                // the same millisecond.
                let received_ms = match &next.restart_request {
                    Some(old) if old.received_ms >= now_ms => old.received_ms.saturating_add(1),
                    _ => now_ms,
                };
                next.restart_request = Some(RestartRequest {
                    ek_pub: init.ek_pub,
                    hello_id: init.hello_id,
                    first_flight,
                    received_ms,
                    approved: false,
                });
                if !self.has_combined_room(guard, &next)? {
                    return Ok(Received::Deferred {
                        reason: DeferReason::Capacity,
                    });
                }
                self.save_scope(guard, &next)?;
                return Ok(Received::RestartRequested {
                    duplicate: false,
                    first_flight,
                });
            }
            if !approved_match && !restart_allowed {
                return Ok(Received::Deferred {
                    reason: DeferReason::RateLimit,
                });
            }
            if approved_match {
                next.restart_request = None;
            }
            let replaced_pending = next.sessions.iter().any(|record| record.pending);
            if replaced_pending {
                next.sessions.retain(|record| !record.pending);
            }
            if let Err(error) = next.make_room() {
                if matches!(
                    error.downcast_ref::<SessionError>(),
                    Some(SessionError::TooManySessions)
                ) {
                    return Ok(Received::Deferred {
                        reason: DeferReason::Capacity,
                    });
                }
                return Err(error);
            }
            let session_id = next.allocate_session_id()?;
            next.sessions.push(SessionRecord {
                id: session_id,
                role: Role::Responder,
                ratchet: RatchetBlob::from_session(&session),
                first_flight,
                hello_id: init.hello_id,
                our_ek_pub: None,
                peer_ek_pub: Some(Key32(init.ek_pub)),
                started_ms: now_ms,
                retired: false,
                pending: true,
                retired_ms: None,
                ack_due: false,
                seen_labels: vec![label],
                sends_since_last_receive: 0,
                catch_up_spent: 0,
                summary_spent: 0,
                recent_send_pubs: Vec::new(),
            });
            next.seen_eks.push(Key32(init.ek_pub));
            if next.seen_eks.len() > MAX_SEEN_EKS {
                next.seen_eks.remove(0);
            }
            next.peer_secure_seen = true;
            next.peer_speaks_protocol = true;
            if !self.has_combined_room(guard, &next)? {
                return Ok(Received::Deferred {
                    reason: DeferReason::Capacity,
                });
            }
            return Ok(Received::Message(Pending {
                plaintext,
                label,
                kind: if seen {
                    ReceiveKind::Interrupted
                } else {
                    ReceiveKind::New
                },
                session_id,
                started: None,
                pending_created: Some(PendingCreated {
                    first_flight,
                    replaced_pending,
                }),
                promoted: None,
                unconfirmed: true,
                ack_due_session: None,
                guard,
                revision,
                next: Box::new(next),
                consume_hello: init.hello_id,
            }));
        }

        // Row 7 (first contact / lost own state) or Row 8 (race against unestablished initiator).
        next.make_room()?;
        let session_id = next.allocate_session_id()?;
        // Race rule: with our own unestablished initiator session active, the session started by
        // the sender with the smaller node ID is the active one. We are the initiator of the
        // stored session and the contact is the initiator of this one.
        let new_wins = match race_active {
            None => true,
            Some(_) => contact < self.owner,
        };
        if new_wins {
            if let Some(old) = race_active {
                for record in next.sessions.iter_mut().filter(|record| record.id == old) {
                    record.retired = true;
                }
            }
            next.active = Some(session_id);
        }
        next.sessions.push(SessionRecord {
            id: session_id,
            role: Role::Responder,
            ratchet: RatchetBlob::from_session(&session),
            first_flight,
            hello_id: init.hello_id,
            our_ek_pub: None,
            peer_ek_pub: Some(Key32(init.ek_pub)),
            started_ms: now_ms,
            retired: !new_wins,
            pending: false,
            retired_ms: (!new_wins).then_some(now_ms),
            ack_due: false,
            seen_labels: vec![label],
            sends_since_last_receive: 0,
            catch_up_spent: 0,
            summary_spent: 0,
            recent_send_pubs: Vec::new(),
        });
        next.seen_eks.push(Key32(init.ek_pub));
        if next.seen_eks.len() > MAX_SEEN_EKS {
            next.seen_eks.remove(0);
        }
        next.peer_secure_seen = true;
        next.peer_speaks_protocol = true;
        if new_wins {
            // The new active session has received its first message. Our own unestablished
            // initiator record that just lost never received anything and the peer does not use
            // it, so it goes now; older retired responder losers are kept by age.
            if let Some(old) = race_active {
                next.sessions.retain(|record| record.id != old);
            }
            next.prune_retired(now_ms);
        }
        if !self.has_combined_room(guard, &next)? {
            return Ok(Received::Deferred {
                reason: DeferReason::Capacity,
            });
        }
        Ok(Received::Message(Pending {
            plaintext,
            label,
            kind: if seen {
                ReceiveKind::Interrupted
            } else {
                ReceiveKind::New
            },
            session_id,
            started: Some(first_flight),
            pending_created: None,
            promoted: None,
            unconfirmed: false,
            ack_due_session: None,
            guard,
            revision,
            next: Box::new(next),
            consume_hello: init.hello_id,
        }))
    }

    /// Step 2 of receiving, after the caller saved the message in its inbox: saves the session
    /// update (advanced ratchet, label, first-flight key, `peer_secure_seen`, counters, the race
    /// outcome) durably, and only AFTERWARDS deletes the hello key a first flight consumed
    /// (`consume_hello_locked`, which may issue one replacement). A crash between the two leaves
    /// the key; the next locked operation deletes it. `SessionError::StalePending` when anything
    /// was saved for the contact since `try_receive_locked`, or the guard is not the one it
    /// borrowed.
    pub fn commit_receive_locked(
        &self,
        guard: &ContactGuard,
        pending: Pending<'_>,
        now_ms: u64,
        now: Instant,
    ) -> Result<Committed> {
        let committed = self.commit_session_only(guard, &pending)?;
        let mut committed = committed;
        if let Some(id) = pending.consume_hello {
            match self.consume_hello_locked(guard, id, now_ms, now) {
                Ok(consumed) => committed.replacement = consumed.replacement,
                Err(error) => {
                    // Already gone is as good as deleted; anything else is repaired later.
                    committed.hello_deletion_pending = !matches!(
                        error.downcast_ref::<SessionError>(),
                        Some(SessionError::UnknownHelloKey)
                    );
                }
            }
        }
        Ok(committed)
    }

    /// The session save of `commit_receive_locked` without the hello deletion (also what a crash
    /// between the two leaves behind; tests call it directly).
    fn commit_session_only(
        &self,
        guard: &ContactGuard,
        pending: &Pending<'_>,
    ) -> Result<Committed> {
        let contact = self.held(guard)?;
        ensure!(
            std::ptr::eq(guard, pending.guard)
                && pending.next.contact == contact
                && self.revision(contact) == pending.revision,
            SessionError::StalePending
        );
        self.save_scope(guard, &pending.next)?;
        Ok(Committed::default())
    }

    #[cfg(test)]
    pub(crate) fn commit_receive_without_hello_deletion(
        &self,
        guard: &ContactGuard,
        pending: Pending<'_>,
    ) -> Result<()> {
        self.commit_session_only(guard, &pending).map(|_| ())
    }

    pub fn view(&self, contact: NodeId) -> ContactView {
        self.views
            .lock()
            .unwrap()
            .get(&contact)
            .copied()
            .unwrap_or_default()
    }

    /// Pinned contacts ordered by the oldest newest-key queueing time (never queued first), the
    /// order the hello driver visits them in.
    pub fn driver_order(&self, contacts: &[NodeId]) -> Vec<NodeId> {
        let mut order: Vec<_> = contacts
            .iter()
            .map(|id| (self.view(*id).last_queued_ms.unwrap_or(0), *id))
            .collect();
        order.sort();
        order.into_iter().map(|(_, id)| id).collect()
    }

    /// Counts only; never a secret.
    pub fn summary(&self) -> Value {
        let views = self.views.lock().unwrap();
        json!({"contacts_with_keys":views.values().filter(|v| v.keys > 0).count(),
            "keys_unused":views.values().map(|v| v.keys).sum::<usize>(),
            "keys_acked":views.values().filter(|v| v.newest_acked).count(),
            "peers_speaking":views.values().filter(|v| v.peer_speaks_protocol).count()})
    }

    /// Per-contact rows for the `Sessions` request: no secrets, no keys. `conversation` is
    /// `secure` once a session is active or a `Secure` message from the contact was accepted,
    /// else `plain`; `session` is `none`, `started` (active, nothing received on it yet) or
    /// `established`; `first_flight` describes the active session. Takes each contact's lock
    /// briefly, so a send in progress delays its own row only.
    pub async fn sessions(&self, contacts: &[PublicKey]) -> Value {
        let mut ids: Vec<_> = contacts.iter().map(|key| key.node_id()).collect();
        ids.sort();
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let view = self.view(id);
            let strict = self.is_strict(id);
            let mut row = json!({"id":id,"hello_issued_unused":view.keys,"hello_acked":view.newest_acked,
                "peer_hello_id":view.peer_hello_id,"peer_speaks_protocol":view.peer_speaks_protocol,
                "conversation":"plain","session":"none","first_flight":null,"peer_secure_seen":false,
                "restart_pending":null,"restarts":[],
                "strict_restart":strict,"restart_request":null,"peer_silent":false});
            if let Ok(_guard) = self.lock(id).await
                && let Ok(Some(file)) = self.load(id)
            {
                let seen = file.peer_secure_seen;
                row["peer_secure_seen"] = json!(seen);
                if file.strict_restart {
                    row["strict_restart"] = json!(true);
                }
                if let Some(record) = file.active_record() {
                    let established = record
                        .ratchet
                        .session()
                        .map(|session| session.is_established())
                        .unwrap_or(false);
                    row["session"] = json!(if established {
                        "established"
                    } else {
                        "started"
                    });
                    row["first_flight"] = json!(record.first_flight);
                    row["conversation"] = json!("secure");
                    row["peer_silent"] =
                        json!(record.sends_since_last_receive >= PEER_SILENT_AFTER);
                } else if seen {
                    row["conversation"] = json!("secure");
                }
                if let Some(pending) = file.pending_record() {
                    row["restart_pending"] = json!({
                        "first_flight": pending.first_flight,
                        "since_ms": pending.started_ms,
                    });
                }
                if let Some(req) = &file.restart_request {
                    row["restart_request"] = json!({
                        "first_flight": req.first_flight,
                        "received_ms": req.received_ms,
                        "approved": req.approved,
                    });
                }
                row["restarts"] = json!(file.restart_log);
            }
            rows.push(row);
        }
        Value::Array(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Identity;
    use std::{
        fs,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            Self(PathBuf::from(format!(
                "/tmp/pw-sessions-{}",
                Uuid::new_v4().simple()
            )))
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn id(n: u8) -> NodeId {
        Identity::from_seed([n; 32]).unwrap().id()
    }

    const T0: u64 = CLOCK_SET_MS + 1_000_000;

    fn store(dir: &Dir, owner: NodeId) -> SessionStore {
        SessionStore::open(dir.0.join("sessions"), owner, 256).unwrap()
    }

    fn contact_file(dir: &Dir, contact: NodeId) -> PathBuf {
        dir.0.join("sessions").join(format!("{contact}.json"))
    }

    #[tokio::test]
    async fn persists_across_reopen_with_private_modes_and_no_temporary_left() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let issue = {
            let s = store(&dir, owner);
            s.issue_hello(contact, T0).await.unwrap().unwrap()
        };
        let path = contact_file(&dir, contact);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(dir.0.join("sessions"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let names: Vec<_> = fs::read_dir(dir.0.join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![format!("{contact}.json")],
            "no temporary file left"
        );
        let s = store(&dir, owner);
        let snapshot = s.list(contact).await.unwrap().unwrap();
        assert_eq!(snapshot.keys.len(), 1);
        assert_eq!(snapshot.keys[0].id, issue.id);
        assert_eq!(snapshot.keys[0].created_ms, T0);
        assert!(snapshot.keys[0].age_known);
        assert!(s.list(id(9)).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn first_id_is_seeded_from_the_clock_and_ids_increase() {
        let dir = Dir::new();
        let s = store(&dir, id(1));
        let a = s.issue_hello(id(2), 5_000_000).await.unwrap().unwrap();
        let b = s.issue_hello(id(2), 5_000_001).await.unwrap().unwrap();
        assert_eq!((a.id, b.id), (5_000_000, 5_000_001));
        // An unset clock at 0 still seeds at least 1.
        let c = s.issue_hello(id(3), 0).await.unwrap().unwrap();
        assert_eq!(c.id, 1);
    }

    #[tokio::test]
    async fn issued_secret_is_persisted_before_returning() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let issue = store(&dir, owner)
            .issue_hello(contact, T0)
            .await
            .unwrap()
            .unwrap();
        // A brand-new store (as after a crash right after the call) holds the same secret.
        let consumed = store(&dir, owner)
            .consume_hello(contact, issue.id, T0, Instant::now())
            .await
            .unwrap();
        assert_eq!(x25519_public_key(consumed.secret.expose()), issue.hk_public);
    }

    #[tokio::test]
    async fn wrong_owner_or_wrong_contact_is_refused_with_a_clear_message() {
        let dir = Dir::new();
        let (owner, contact, other) = (id(1), id(2), id(3));
        store(&dir, owner).issue_hello(contact, T0).await.unwrap();
        let foreign = store(&dir, other);
        let error = foreign.list(contact).await.unwrap_err().to_string();
        assert_eq!(error, storage::OLDER_IDENTITY);
        assert!(foreign.issue_hello(contact, T0).await.is_err());
        // The same file under another contact's name is refused.
        fs::copy(contact_file(&dir, contact), contact_file(&dir, other)).unwrap();
        let error = store(&dir, owner)
            .list(other)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "session file belongs to a different contact");
        // Nothing was rewritten by the refusals.
        assert!(store(&dir, owner).list(contact).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn damaged_unknown_version_symlink_and_open_permissions_are_refused() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        s.issue_hello(contact, T0).await.unwrap();
        let path = contact_file(&dir, contact);
        let good = fs::read_to_string(&path).unwrap();
        for bad in [
            good.replace("\"version\":3", "\"version\":6"),
            good.replace("\"acked\":false", "\"acked\":false,\"extra\":1"),
            "{".to_string(),
            good.replace("\"next_hello_id\"", "\"next_hello_ids\""),
        ] {
            fs::write(&path, bad).unwrap();
            assert!(s.list(contact).await.is_err());
        }
        fs::write(&path, &good).unwrap();
        assert!(s.list(contact).await.is_ok());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(s.list(contact).await.is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // Oversized file.
        fs::write(&path, vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
        assert!(s.list(contact).await.is_err());
        fs::remove_file(&path).unwrap();
        let target = dir.0.join("elsewhere");
        fs::write(&target, &good).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(s.list(contact).await.is_err());
    }

    #[tokio::test]
    async fn stale_temporary_file_is_discarded_and_does_not_block_writes() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        s.issue_hello(contact, T0).await.unwrap();
        let temporary = storage::temporary_path(&contact_file(&dir, contact), owner);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .unwrap();
        std::io::Write::write_all(&mut file, b"half written").unwrap();
        s.issue_hello(contact, T0).await.unwrap();
        assert!(!temporary.exists());
        assert_eq!(s.list(contact).await.unwrap().unwrap().keys.len(), 2);
    }

    #[tokio::test]
    async fn sixty_four_keys_cap_issuance_and_never_evict_young_keys() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let mut ids = Vec::new();
        for i in 0..MAX_UNUSED_KEYS as u64 {
            ids.push(s.issue_hello(contact, T0 + i).await.unwrap().unwrap().id);
        }
        // No 65th, and the cap is reported once.
        assert!(s.issue_hello(contact, T0 + 100).await.unwrap().is_none());
        assert!(s.report_cap_once(contact));
        assert!(!s.report_cap_once(contact));
        // Even 20 days later (older than 8, younger than 30) nothing is evicted to make room.
        let later = T0 + 20 * DAY_MS;
        assert!(s.issue_hello(contact, later).await.unwrap().is_none());
        let kept: Vec<_> = s
            .list(contact)
            .await
            .unwrap()
            .unwrap()
            .keys
            .iter()
            .map(|k| k.id)
            .collect();
        assert_eq!(kept, ids);
        // A key younger than 8 days survives expire even when 64 are held.
        assert!(!s.expire(contact, T0 + MIN_KEEP_MS - 1000).await.unwrap());
        assert_eq!(s.list(contact).await.unwrap().unwrap().keys.len(), 64);
        // A consumed key frees one slot, and the next issue works again.
        s.consume_hello(contact, ids[0], later, Instant::now())
            .await
            .unwrap();
        // consume itself issued the single allowed replacement: back to 64 and capped again.
        assert!(s.issue_hello(contact, later).await.unwrap().is_none());
        assert!(s.report_cap_once(contact), "issuing re-arms the report");
    }

    #[tokio::test]
    async fn keys_are_deleted_only_after_thirty_days() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let old = s.issue_hello(contact, T0).await.unwrap().unwrap();
        let young = s
            .issue_hello(contact, T0 + 25 * DAY_MS)
            .await
            .unwrap()
            .unwrap();
        // 29 days after the first key: nothing.
        assert!(!s.expire(contact, T0 + 29 * DAY_MS).await.unwrap());
        // Exactly 30 days: kept; older than 30 days: deleted.
        assert!(!s.expire(contact, T0 + MAX_KEY_AGE_MS).await.unwrap());
        assert!(s.expire(contact, T0 + 31 * DAY_MS).await.unwrap());
        let keys = s.list(contact).await.unwrap().unwrap().keys;
        assert_eq!(
            keys.iter().map(|k| k.id).collect::<Vec<_>>(),
            vec![young.id]
        );
        assert_ne!(old.id, young.id);
        // Issuing runs expire too: 31 days after `young` it is gone before the cap check.
        s.issue_hello(contact, T0 + 60 * DAY_MS)
            .await
            .unwrap()
            .unwrap();
        let keys = s.list(contact).await.unwrap().unwrap().keys;
        assert_eq!(keys.len(), 1);
        // And expire_all (startup) does the same for every contact.
        let (expired, result) = s.expire_all([contact, id(7)], T0 + 100 * DAY_MS).await;
        result.unwrap();
        assert!(expired.pending_expired.is_empty());
        assert!(expired.request_expired.is_empty());
        assert!(s.list(contact).await.unwrap().unwrap().keys.is_empty());
    }

    #[tokio::test]
    async fn an_unset_clock_never_expires_and_a_valid_clock_restamps() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        // Issued with the clock at 1970 + 100 s: age unknown.
        let unset = s.issue_hello(contact, 100_000).await.unwrap().unwrap();
        let keys = s.list(contact).await.unwrap().unwrap().keys;
        assert!(!keys[0].age_known);
        // Expiry with an unset clock deletes nothing (nor stamps anything).
        assert!(!s.expire(contact, 200_000).await.unwrap());
        assert!(!s.expire(contact, CLOCK_SET_MS - 1).await.unwrap());
        // The first valid clock re-stamps instead of treating the key as 55 years old.
        assert!(s.expire(contact, T0).await.unwrap());
        let keys = s.list(contact).await.unwrap().unwrap().keys;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].id, unset.id);
        assert!(keys[0].age_known);
        assert_eq!(keys[0].created_ms, T0, "its 30 days start now");
        // 29 days after the re-stamp it is still there; after 31 days it is gone.
        assert!(!s.expire(contact, T0 + 29 * DAY_MS).await.unwrap());
        assert!(s.expire(contact, T0 + 31 * DAY_MS).await.unwrap());
        assert!(s.list(contact).await.unwrap().unwrap().keys.is_empty());
        // The other direction: a key stamped with a valid clock is real, and a later unset clock
        // (clock reset) expires nothing.
        s.issue_hello(contact, T0).await.unwrap();
        assert!(!s.expire(contact, 5).await.unwrap());
        assert_eq!(s.list(contact).await.unwrap().unwrap().keys.len(), 1);
    }

    #[tokio::test]
    async fn peer_hello_keeps_the_highest_id_and_remembers_envelopes() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let (e1, e2, e3) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        assert!(
            s.record_peer_hello(contact, 10, [1; 32], e1, T0)
                .await
                .unwrap()
        );
        assert!(
            !s.record_peer_hello(contact, 10, [9; 32], e2, T0)
                .await
                .unwrap()
        );
        assert!(
            !s.record_peer_hello(contact, 4, [4; 32], e3, T0)
                .await
                .unwrap()
        );
        assert_eq!(s.peer_hello(contact).await.unwrap(), Some((10, [1; 32])));
        assert!(
            s.record_peer_hello(contact, 11, [2; 32], Uuid::new_v4(), T0)
                .await
                .unwrap()
        );
        assert_eq!(s.peer_hello(contact).await.unwrap(), Some((11, [2; 32])));
        for e in [e1, e2, e3] {
            assert!(s.hello_accepted_envelope(contact, e).await.unwrap());
        }
        assert!(
            !s.hello_accepted_envelope(contact, Uuid::new_v4())
                .await
                .unwrap()
        );
        assert!(!s.hello_accepted_envelope(id(9), e1).await.unwrap());
        let snapshot = s.list(contact).await.unwrap().unwrap();
        assert!(snapshot.peer_speaks_protocol);
        assert_eq!(snapshot.peer_hello_id, Some(11));
        // Only the last 8 envelope ids are kept, oldest dropped first.
        for _ in 0..10 {
            s.record_peer_hello(contact, 11, [2; 32], Uuid::new_v4(), T0)
                .await
                .unwrap();
        }
        assert!(!s.hello_accepted_envelope(contact, e1).await.unwrap());
        assert!(
            s.record_peer_hello(contact, 0, [2; 32], e1, T0)
                .await
                .is_err()
        );
        assert!(
            s.record_peer_hello(contact, 1, [0; 32], e1, T0)
                .await
                .is_err()
        );
        // The greatest issuable offer has a successor for the consumed-offer
        // floor. A larger id must not replace it or become a remembered retry.
        assert!(
            s.record_peer_hello(contact, u64::MAX - 1, [3; 32], Uuid::new_v4(), T0)
                .await
                .unwrap()
        );
        assert!(
            s.record_peer_hello(contact, u64::MAX, [4; 32], e1, T0)
                .await
                .is_err()
        );
        let reopened = store(&dir, owner);
        assert_eq!(
            reopened.peer_hello(contact).await.unwrap(),
            Some((u64::MAX - 1, [3; 32]))
        );
        assert!(!reopened.hello_accepted_envelope(contact, e1).await.unwrap());
    }

    #[tokio::test]
    async fn a_duplicate_accepted_hello_does_not_rewrite_the_file() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let e = Uuid::new_v4();
        s.record_peer_hello(contact, 5, [5; 32], e, T0)
            .await
            .unwrap();
        let path = contact_file(&dir, contact);
        let before = fs::read(&path).unwrap();
        let inode = std::os::unix::fs::MetadataExt::ino(&fs::metadata(&path).unwrap());
        assert!(
            !s.record_peer_hello(contact, 5, [5; 32], e, T0 + 1)
                .await
                .unwrap()
        );
        assert!(
            !s.record_peer_hello(contact, 3, [3; 32], e, T0 + 2)
                .await
                .unwrap()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            std::os::unix::fs::MetadataExt::ino(&fs::metadata(&path).unwrap()),
            inode
        );
    }

    #[tokio::test]
    async fn queued_and_acked_bookkeeping_keeps_the_last_eight_envelopes() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let key = s.issue_hello(contact, T0).await.unwrap().unwrap();
        let ids: Vec<_> = (0..10).map(|_| Uuid::new_v4()).collect();
        for (i, e) in ids.iter().enumerate() {
            assert!(
                s.note_hello_queued(contact, key.id, *e, T0 + i as u64)
                    .await
                    .unwrap()
            );
        }
        assert!(
            !s.note_hello_queued(contact, key.id + 1, Uuid::new_v4(), T0)
                .await
                .unwrap()
        );
        let info = s.list(contact).await.unwrap().unwrap().keys.remove(0);
        assert_eq!(info.envelopes, ids[2..].to_vec());
        assert_eq!(info.last_queued_ms, Some(T0 + 9));
        assert!(
            !s.mark_hello_acked(contact, ids[0]).await.unwrap(),
            "evicted id"
        );
        assert!(s.mark_hello_acked(contact, ids[9]).await.unwrap());
        assert!(
            !s.mark_hello_acked(contact, ids[9]).await.unwrap(),
            "already acked"
        );
        assert!(s.list(contact).await.unwrap().unwrap().keys[0].acked);
        assert!(s.view(contact).newest_acked);
    }

    #[tokio::test]
    async fn consume_deletes_durably_and_replaces_at_most_once_per_ten_minutes() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let keys: Vec<_> = {
            let mut keys = Vec::new();
            for i in 0..4 {
                keys.push(s.issue_hello(contact, T0 + i).await.unwrap().unwrap());
            }
            keys
        };
        let start = Instant::now();
        // First consume: replacement issued.
        let first = s
            .consume_hello(contact, keys[0].id, T0 + 10, start)
            .await
            .unwrap();
        assert_eq!(x25519_public_key(first.secret.expose()), keys[0].hk_public);
        let replacement = first.replacement.expect("first replacement");
        assert!(replacement.id > keys[3].id);
        // Durable: a reopened store has neither the consumed key nor lost the replacement.
        let reopened = store(&dir, owner);
        let ids: Vec<_> = reopened
            .list(contact)
            .await
            .unwrap()
            .unwrap()
            .keys
            .iter()
            .map(|k| k.id)
            .collect();
        assert_eq!(
            ids,
            vec![keys[1].id, keys[2].id, keys[3].id, replacement.id]
        );
        assert!(
            reopened
                .consume_hello(contact, keys[0].id, T0, start)
                .await
                .is_err()
        );
        // Within 10 minutes: deleted, no replacement.
        let second = s
            .consume_hello(
                contact,
                keys[1].id,
                T0 + 20,
                start + Duration::from_secs(599),
            )
            .await
            .unwrap();
        assert!(second.replacement.is_none());
        assert!(!s.replacement_allowed(contact, start + Duration::from_secs(599)));
        // At 10 minutes: one more.
        assert!(s.replacement_allowed(contact, start + Duration::from_secs(600)));
        let third = s
            .consume_hello(
                contact,
                keys[2].id,
                T0 + 30,
                start + Duration::from_secs(600),
            )
            .await
            .unwrap();
        assert!(third.replacement.is_some());
        // Another contact has its own limiter.
        s.issue_hello(id(3), T0).await.unwrap();
        assert!(s.replacement_allowed(id(3), start));
        // Unknown contact or key.
        assert!(s.consume_hello(id(9), 1, T0, start).await.is_err());
        assert!(s.consume_hello(contact, 1, T0, start).await.is_err());
    }

    #[tokio::test]
    async fn secrets_never_appear_in_debug_summary_sessions_or_snapshots() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = store(&dir, owner);
        let issue = s.issue_hello(contact, T0).await.unwrap().unwrap();
        s.record_peer_hello(contact, 3, [3; 32], Uuid::new_v4(), T0)
            .await
            .unwrap();
        let on_disk = fs::read_to_string(contact_file(&dir, contact)).unwrap();
        // The secret is in the (private) file as hex ...
        let consumed = store(&dir, owner)
            .consume_hello(contact, issue.id, T0, Instant::now())
            .await
            .unwrap();
        let secret_hex = hex::encode(consumed.secret.expose());
        assert!(on_disk.contains(&secret_hex));
        // ... and nowhere else.
        let key = Identity::from_seed([2; 32]).unwrap().public_key();
        s.issue_hello(contact, T0).await.unwrap();
        let mut outputs = vec![
            format!("{consumed:?}"),
            format!("{:?}", consumed.secret),
            s.summary().to_string(),
            s.sessions(&[key]).await.to_string(),
            format!("{:?}", s.list(contact).await.unwrap()),
            format!("{:?}", s.view(contact)),
        ];
        let file = fs::read_to_string(contact_file(&dir, contact)).unwrap();
        let parsed: SessionFile = serde_json::from_str(&file).unwrap();
        outputs.push(format!("{parsed:?}"));
        outputs.push(format!("{:?}", parsed.issued));
        for output in outputs {
            assert!(!output.contains(&secret_hex), "{output}");
            assert!(!output.contains("secret\":"), "{output}");
        }
        assert_eq!(format!("{:?}", consumed.secret), "HelloSecret(<redacted>)");
        // A secret of an issued key still on disk is not printed by Debug either.
        let live = &parsed.issued[0];
        assert!(!format!("{live:?}").contains(&hex::encode(live.secret.expose())));
    }

    #[tokio::test]
    async fn thirty_two_concurrent_issues_make_distinct_ids_and_a_consistent_file() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = Arc::new(store(&dir, owner));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let s = s.clone();
            tasks.spawn(async move { s.issue_hello(contact, T0).await.unwrap().unwrap().id });
        }
        let mut ids = Vec::new();
        while let Some(id) = tasks.join_next().await {
            ids.push(id.unwrap());
        }
        let distinct: HashSet<_> = ids.iter().copied().collect();
        assert_eq!(distinct.len(), 32);
        let on_disk: Vec<_> = store(&dir, owner)
            .list(contact)
            .await
            .unwrap()
            .unwrap()
            .keys
            .iter()
            .map(|k| k.id)
            .collect();
        assert_eq!(on_disk.len(), 32);
        assert_eq!(on_disk.iter().copied().collect::<HashSet<_>>(), distinct);
        assert!(on_disk.windows(2).all(|w| w[0] < w[1]));
    }

    #[tokio::test]
    async fn concurrent_peer_hellos_in_random_order_end_at_the_highest_id() {
        let dir = Dir::new();
        let (owner, contact) = (id(1), id(2));
        let s = Arc::new(store(&dir, owner));
        // A fixed shuffle of 1..=40 (a multiplicative permutation modulo a prime).
        let order: Vec<u64> = (1..=40_u64).map(|i| (i * 17) % 41).collect();
        let mut tasks = tokio::task::JoinSet::new();
        for hello_id in order {
            let s = s.clone();
            tasks.spawn(async move {
                s.record_peer_hello(contact, hello_id, [hello_id as u8; 32], Uuid::new_v4(), T0)
                    .await
                    .unwrap()
            });
        }
        while tasks.join_next().await.is_some() {}
        assert_eq!(s.peer_hello(contact).await.unwrap(), Some((40, [40; 32])));
        assert_eq!(
            s.list(contact).await.unwrap().unwrap().peer_hello_id,
            Some(40)
        );
    }

    #[tokio::test]
    async fn the_lock_map_is_bounded_by_the_contact_limit() {
        let dir = Dir::new();
        let s = SessionStore::open(dir.0.join("sessions"), id(1), 3).unwrap();
        for n in 10..13 {
            s.issue_hello(id(n), T0).await.unwrap();
        }
        let error = s.issue_hello(id(13), T0).await.unwrap_err().to_string();
        assert_eq!(error, "too many contacts for the session store");
        // Known contacts keep working.
        assert!(s.issue_hello(id(10), T0).await.is_ok());
    }

    #[tokio::test]
    async fn driver_order_visits_never_queued_and_oldest_contacts_first() {
        let dir = Dir::new();
        let owner = id(1);
        let s = store(&dir, owner);
        let (a, b, c) = (id(2), id(3), id(4));
        let ka = s.issue_hello(a, T0).await.unwrap().unwrap();
        let kb = s.issue_hello(b, T0).await.unwrap().unwrap();
        s.note_hello_queued(a, ka.id, Uuid::new_v4(), T0 + 500)
            .await
            .unwrap();
        s.note_hello_queued(b, kb.id, Uuid::new_v4(), T0 + 100)
            .await
            .unwrap();
        assert_eq!(s.driver_order(&[a, b, c]), vec![c, b, a]);
    }
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod flow_tests;
