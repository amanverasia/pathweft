use crate::groups::message_outbox::{MAX_RESEALS, RESEAL_PAUSES_MS};
use crate::history::{History, Row};
use crate::mailbox::{Deposit, DepositResult, MAX_WAIT_MS};
use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{AppChannel, DEFAULT_HOPS, Envelope, Identity, NodeId, Payload, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub(crate) const CAPACITY: usize = 64;
/// D-16: one app (one channel) may hold at most this many outbox entries, in any state. A finished
/// entry still takes its place until it is forgotten or removed (see `APP_FINISHED_KEEP_MS`).
pub(crate) const APP_OUTBOX_PER_APP: usize = 8;
/// The delivery-check channel's own cap (24 December 2026): its probes live 24 hours, so
/// at 8 rows two offline testers could hold every place for a day and nobody else got a
/// probe. 16 still sits inside `APP_OUTBOX_ALL_APPS`, so the person's 40 places
/// (`CAPACITY - APP_OUTBOX_ALL_APPS`) are untouched; other channels keep 8.
pub(crate) const CHECK_APP_OUTBOX_CAP: usize = 16;
/// The reserved delivery-check channel (kept in sync with `check::CHECK_CHANNEL`).
const CHECK_CHANNEL_NAME: &str = "com.pathweft.app.check";

/// The per-channel cap for `channel`: 16 for the delivery-check channel, 8 otherwise.
pub(crate) fn app_outbox_cap(channel: &AppChannel) -> usize {
    if channel.as_str() == CHECK_CHANNEL_NAME {
        CHECK_APP_OUTBOX_CAP
    } else {
        APP_OUTBOX_PER_APP
    }
}

/// D-16: all app entries together, in any state. Owner entries are not limited by the app caps,
/// so at least `CAPACITY - APP_OUTBOX_ALL_APPS` places stay for the person and the node itself.
pub(crate) const APP_OUTBOX_ALL_APPS: usize = 24;

#[derive(Debug)]
pub(crate) struct AppsFull;

impl std::fmt::Display for AppsFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "apps together already hold {APP_OUTBOX_ALL_APPS} saved sends in the outbox, the most they \
             may hold; try again after some are forgotten or removed"
        )
    }
}

impl std::error::Error for AppsFull {}
/// D-16: an app entry that finished (delivered, expired or cancelled) is removed this long after it
/// finished, when the wall clock is set. Owner entries are never removed automatically.
pub(crate) const APP_FINISHED_KEEP_MS: u64 = 24 * 60 * 60 * 1000;
/// D-54: at most this many of the person's own messages wait for one contact. They may wait 7 days
/// and share `CAPACITY` with everything else, so one absent contact must not take all the places.
pub(crate) const WAITING_PER_CONTACT: usize = 16;
pub(crate) const MIN_TTL_MS: u64 = 1000;
/// The lifetime of the node's own forward-secrecy messages (hellos and resets), and what the
/// owner's `queue` allowed before the 4 Dec 2026 follow-ups. A message's lifetime now goes up to
/// `MAX_WAIT_MS` (7 days); this stays the ceiling of a hello or a reset.
pub(crate) const MAX_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// E-123: an offer of a hello key waits behind other due entries for at most this long past its
/// due time, then sorts by its due time again so busy queues cannot starve it.
pub(crate) const HELLO_DEFER_MAX_MS: u64 = 2 * 60 * 1000;
/// Failed direct tries after which a waiting message may be left at the contact's mailbox by the
/// node itself (E-16 follow-up). Six is where the retry backoff reaches its 30 s cap.
pub(crate) const DIRECT_GIVE_UP_TRIES: u32 = 6;
/// Raised from 512 KiB in forward-secrecy slice 3a: a `Secure` first flight with a sealed inner
/// payload and a mailbox copy is larger than a plain entry.
const MAX_FILE_BYTES: usize = 1024 * 1024;
const RECEIPT_WAIT_MS: u64 = 10_000;
/// The first step of the recovery backoff: after a receipt query or a redelivery, the next one
/// follows after this long, then twice as long each time, up to 30 s.
const RECOVERY_STEP_MS: u64 = 1000;
/// E-43: a pinned contact's group control copy (an unscoped `group_log` row) keeps the ordinary
/// recovery backoff for this long after its first resend, then spaces its resends by
/// `CONTROL_RESEND_SLOW_MS` until expiry. Bound approved as D-51 (15 December 2026).
// D-51: owner approved this bound.
pub(crate) const CONTROL_RESEND_CAP_AFTER_MS: u64 = 3_600_000;
/// E-43: the slow resend spacing of a pinned contact's group control copy after
/// `CONTROL_RESEND_CAP_AFTER_MS` with no receipt. Bound approved as D-51 (15 December 2026).
// D-51: owner approved this bound.
pub(crate) const CONTROL_RESEND_SLOW_MS: u64 = 600_000;
/// Versions 1 to 3 predate mailbox deposits; version 4 added them.
const VERSION_MAILBOX: u8 = 4;
/// May also hold entries that carry `inner`, the payload sealed with the identity's at-rest key
/// (so a lost session can re-encrypt it). Written only when such an entry exists.
const VERSION_INNER: u8 = 5;
/// May also hold entries of kind `hello` (a forward-secrecy hello key offer, not a message).
/// Written only while such an entry exists.
const VERSION_HELLO: u8 = 6;
/// May also hold the `Secure` receipt request minted for a `Secure` entry's recovery (`query`).
/// Written only while such an entry exists.
const VERSION_QUERY: u8 = 7;
/// May also hold an entry with a `message_id` that differs from its envelope's id (forward
/// secrecy, slice 4a: the inner id is the message id; a re-encryption travels under a new envelope
/// id). Written only while such an entry exists.
const VERSION_MESSAGE_ID: u8 = 8;
/// May also hold entries of kind `reset` (a forward-secrecy `SessionReset`, not a message).
/// Written only while such an entry exists.
const VERSION_RESET: u8 = 9;
/// May also hold app-queued entries: `channel`, `remaining_hops` in `1..=DEFAULT_HOPS`, and
/// non-mailbox lifetimes up to `MAX_WAIT_MS` (E-16). Written only while such an entry exists.
const VERSION_APP: u8 = 10;
/// May also hold an owner message with a lifetime above 24 hours and no mailbox deposit (the
/// owner's `queue` takes up to 7 days since the 4 Dec 2026 follow-ups), and an app entry that
/// carries a mailbox deposit the node attached by itself (automatic drop-off). Written only while
/// such an entry exists, so an older binary refuses the file by its version.
///
/// Version 11 exists only on the development branch (it was never released), so there is no
/// migration for a version 11 file that holds an automatic deposit without `drop_off_ms`: such an
/// entry keeps its deposit until the relay answers and is not given up by the 24-hour fallback.
const VERSION_REACH: u8 = 11;
/// May also hold `drop_off_ms`: the time the node attached a mailbox deposit to the entry by
/// itself (automatic drop-off). It stays on the entry after the deposit was given up, so the node
/// never drops the same entry off twice. Written only while such an entry exists (D-18).
const VERSION_DROP: u8 = 12;
const VERSION_GROUP_LOG: u8 = 13;
const VERSION_CONTACT_MAILBOX: u8 = 14;
const VERSION_GROUP_SCOPES: u8 = 15;
pub(crate) const GROUP_LIVE_PER_PEER: usize = 4;
/// A deposit the relay has not accepted this long after it was attached is dropped from the entry
/// and direct retries resume until the entry's lifetime ends (D-18).
pub(crate) const DROP_OFF_FALLBACK_MS: u64 = 24 * 60 * 60 * 1000;
const STORE_KIND: &str = "outbox";
/// With a history (E-49), the person's finished messages move there when this many are here. The
/// newest few stay a while: a late receipt still turns an unconfirmed one into a delivered one.
const FINISHED_MOVE_AT: usize = 16;
const FINISHED_KEEP: usize = 8;

pub(crate) fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryState {
    Queued,
    InFlight,
    Unconfirmed,
    Delivered,
    Expired,
    Cancelled,
}

/// What an entry carries. Only `Hello` and `Reset` are written to disk; a missing field means a
/// message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryKind {
    #[default]
    Message,
    Hello,
    /// A `SessionReset` (forward secrecy, slice 4a): like a Hello it is delivered, receipted and
    /// recovered by the ordinary rules, carries no content and is never a message.
    Reset,
    GroupLog,
    ContactMailbox,
}

impl EntryKind {
    fn is_message(&self) -> bool {
        *self == Self::Message
    }
    pub(crate) fn carries_message(self) -> bool {
        matches!(self, Self::Message | Self::GroupLog | Self::ContactMailbox)
    }
}

/// D-56: how one of the person's own texts, or one copy of their group message, first left this
/// device. It stays on this device, is never sent and holds no text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Left {
    /// When the first write of it to a link began (the moment it counts as possibly sent).
    pub at_ms: u64,
    pub over: Over,
    /// For a path that was found: the fewest and the most links it can have, the estimate of the
    /// Network screen. A direct link to the contact is `[1, 1]`. None for a route set by hand and
    /// for a mailbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hops: Option<[u8; 2]>,
}

/// The first link a text left over (D-56).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Over {
    Bluetooth,
    Lan,
    Other,
    /// A route set by hand: the owner's `route`, or their group route to a group-only member.
    Fixed,
    /// Left at the contact's mailbox on a relay.
    Mailbox,
}

impl Left {
    /// Over a link of this kind, along a path of this length if it is known.
    pub(crate) fn found(
        at_ms: u64,
        kind: pathweft_core::discovery::LinkKind,
        hops: Option<(u8, u8)>,
    ) -> Self {
        use pathweft_core::discovery::LinkKind;
        let over = match kind {
            LinkKind::Ble => Over::Bluetooth,
            LinkKind::Lan | LinkKind::DirectWifi => Over::Lan,
            LinkKind::Other => Over::Other,
        };
        Self {
            at_ms,
            over,
            hops: hops.map(|(fewest, most)| [fewest, most]),
        }
    }

    pub(crate) fn fixed(at_ms: u64) -> Self {
        Self {
            at_ms,
            over: Over::Fixed,
            hops: None,
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        match (self.over, self.hops) {
            (Over::Fixed | Over::Mailbox, Some(_)) => {
                bail!("a route set by hand or a mailbox has no hops")
            }
            (_, Some([fewest, most])) => ensure!(
                fewest >= 1 && fewest <= most,
                "invalid length of the path a message left on"
            ),
            _ => {}
        }
        Ok(())
    }
}

#[derive(PartialEq, Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Failure {
    NoRoute,
    RecipientNotPinned,
    GroupLinkUnavailable,
    ConnectFailed,
    WriteFailed,
    ReceiptTimeout,
    Interrupted,
    QuerySendFailed,
    RedeliverySendFailed,
    MailboxUnavailable,
    MailboxFull,
    /// The message was re-encrypted onto a new session and its new mailbox copy could not be built
    /// (it no longer fits): the entry is finished (`expired`) with this reason and never sent.
    ReencryptionFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoveClass {
    OwnText,
    Check,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeftMove {
    pub message_id: Uuid,
    pub contact: NodeId,
    pub class: MoveClass,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub packet: Envelope,
    pub state: DeliveryState,
    created_at_ms: u64,
    expires_at_ms: u64,
    attempts: u32,
    last_attempt_ms: Option<u64>,
    next_attempt_ms: u64,
    last_error: Option<Failure>,
    receipt_id: Option<Uuid>,
    #[serde(default)]
    receipt_queries: u32,
    #[serde(default)]
    last_query_error: Option<Failure>,
    #[serde(default)]
    redeliveries: u32,
    #[serde(default)]
    last_redelivery_error: Option<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<Deposit>,
    /// The payload JSON sealed at rest (version 5); `packet` stays the sealed original.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "storage::optional_base64"
    )]
    inner: Option<Vec<u8>>,
    /// `hello` for a forward-secrecy key offer; absent for every message (version 6).
    #[serde(default, skip_serializing_if = "EntryKind::is_message")]
    pub kind: EntryKind,
    /// The `Secure` payload (ratchet header and ciphertext) of the receipt request minted for
    /// this entry's recovery (version 7). One ratchet position is spent per entry. The first
    /// recovery pass after it was stored sends this payload in a fresh outer envelope; once an
    /// attempt was counted (`receipt_queries` above 0) later queries are the plain request (the
    /// receiver answers a `Secure` query only the first time), and the stored payload is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    query: Option<Payload>,
    /// The message id when it is not the id of `packet` (version 8): the INNER id of a `Secure`
    /// message, which receipts, receipt queries and the app's listing use. Absent means "the same
    /// as `packet.id`" (every entry today). The envelope id is transport only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<Uuid>,
    /// App channel for entries queued by an app (`queue` operation, E-16, version 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<AppChannel>,
    /// When an app entry finished (state delivered, expired or cancelled), on the wall clock the
    /// outbox uses for expiry (version 10, app entries only). The cleanup pass removes the entry
    /// `APP_FINISHED_KEEP_MS` later. Absent until the transition itself or a pass saw a set clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at_ms: Option<u64>,
    /// When the node attached a mailbox deposit by itself (automatic drop-off, version 12). Kept
    /// after the deposit was given up so the entry is never dropped off a second time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) drop_off_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) group_scope: Option<NodeId>,
    /// A standalone owed removal. The IDs stay inside the sealed group payload.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) removal_notice: bool,
    /// This removal notice came from an answer to the removed peer's summary, so it counts
    /// against the internet cap: the peer can make the node answer again. Owed and published
    /// notices stay uncounted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) removal_answer: bool,
    /// E-38 (D-48), group-scoped rows only: how many recovery rounds went out, a round being the
    /// ratcheted receipt request plus the packet again (two ratchet steps). Counted by
    /// [`Outbox::scoped_round`] only when a round is about to spend steps, never for a wait for a
    /// route or a link. At [`MAX_RESEALS`] the row gets no more live retries. Written only once a
    /// round was counted, so the file version stays the same; a build that predates the field
    /// refuses such a file (`deny_unknown_fields`), and it is the development branch only.
    #[serde(default, skip_serializing_if = "is_zero")]
    scoped_rounds: u32,
    /// E-43: when the first recovery resend of this pinned-contact group control copy was
    /// attempted, on the outbox wall clock. Written only for an unscoped `group_log` row once its
    /// first resend is attempted, so old files and every other row keep the same JSON and the
    /// file version stays unchanged (D-50). From here the recovery backoff doubles up to 30 s
    /// and, after `CONTROL_RESEND_CAP_AFTER_MS`, resends use `CONTROL_RESEND_SLOW_MS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    control_resend_started_ms: Option<u64>,
    /// D-56, the person's own texts only: when and over what the text first left this device.
    /// Written only once it did, so older files and every other entry keep the same JSON and the
    /// file version stays unchanged (D-50). Never sent, never shown to an app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left: Option<Left>,
    /// D-56, the person's own texts only: when the receipt came. Written only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_ms: Option<u64>,
    /// delivery check (D-94): in-memory delivery times for check rows only; never serialized so
    /// the outbox file format stays 100% compatible with 0.3.14 and with feature removal.
    #[serde(skip)]
    check_left: Option<Left>,
    #[serde(skip)]
    check_confirmed_ms: Option<u64>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// One live-or-recoverable `message` entry that keeps a sealed inner payload (a `Secure` send):
/// what re-encryption needs to know before it opens the entry's envelope.
#[derive(Clone)]
pub(crate) struct SecureEntry {
    /// The envelope as stored (its id is the transport id and changes on re-encryption).
    pub packet: Envelope,
    pub message_id: Uuid,
    /// The relay and label of the entry's mailbox deposit, if it has one.
    pub deposit: Option<(crate::mailbox::MailboxRelay, Uuid)>,
    /// The node dropped this entry off by itself and the relay accepted the copy. A
    /// re-encryption then makes no new copy: the message is sent by direct recovery only (D-18
    /// review).
    pub accepted_automatic_deposit: bool,
}

impl Entry {
    pub(crate) fn group_id(&self, owner: &Identity, key: PublicKey) -> Result<NodeId> {
        Ok(self.group_events(owner, key)?.0)
    }

    pub(crate) fn group_events(
        &self,
        owner: &Identity,
        key: PublicKey,
    ) -> Result<(NodeId, Vec<String>)> {
        ensure!(
            self.kind == EntryKind::GroupLog && self.group_scope.is_none(),
            "legacy group outbox entry required"
        );
        let payload = match &self.inner {
            Some(inner) => storage::open_inner(owner, STORE_KIND, self.message_id(), inner)?,
            None => owner.open_sent(key, &self.packet)?,
        };
        match payload {
            Payload::GroupEvents { group_id, events } => Ok((group_id, events)),
            _ => bail!("group outbox entry contains a different payload"),
        }
    }

    /// The message id: the inner id of a `Secure` message, otherwise the envelope's id.
    pub(crate) fn message_id(&self) -> Uuid {
        self.message_id.unwrap_or(self.packet.id)
    }

    /// True when `id` names this entry: its envelope id or its message id. Receipts and receipt
    /// queries name the message id; the worker names the envelope.
    fn names(&self, id: Uuid) -> bool {
        self.packet.id == id || self.message_id == Some(id)
    }

    fn summary(&self) -> Value {
        let mut result = json!({"message_id":self.message_id(),"recipient":self.packet.destination,"state":self.state,
            "kind":self.kind,
            "created_at_ms":self.created_at_ms,"expires_at_ms":self.expires_at_ms,
            "attempts":self.attempts,"last_attempt_ms":self.last_attempt_ms,
            "last_error":self.last_error,"receipt_id":self.receipt_id,
            "receipt_queries":self.receipt_queries,"last_query_error":self.last_query_error,
            "redeliveries":self.redeliveries,"last_redelivery_error":self.last_redelivery_error});
        if let Some(channel) = &self.channel {
            result["channel"] = json!(channel);
            result["hops"] = json!(self.packet.remaining_hops);
        }
        if let (Some(mailbox), None) = (&self.mailbox, &self.channel) {
            result["mailbox"] = json!({"relay_result": mailbox.result});
        }
        if self.channel.is_some() && self.drop_off_ms.is_some() {
            // Only whether the node left the app's message at the contact's mailbox (E-16
            // follow-up; false once the deposit was given up and direct retries resumed): a short
            // flag keeps the owner's whole listing inside the 32 KiB control frame with 24 app
            // entries, and apps never see it (`app_summary`).
            result["dropped_off"] = json!(self.mailbox.is_some());
        }
        result
    }

    fn app_summary(&self) -> Value {
        json!({"message_id":self.message_id(),"recipient":self.packet.destination,"state":self.state,
            "created_at_ms":self.created_at_ms,"expires_at_ms":self.expires_at_ms,
            "hops":self.packet.remaining_hops,
            "attempts":self.attempts,"last_attempt_ms":self.last_attempt_ms,
            "last_error":self.last_error,"receipt_id":self.receipt_id,
            "receipt_queries":self.receipt_queries,"last_query_error":self.last_query_error,
            "redeliveries":self.redeliveries,"last_redelivery_error":self.last_redelivery_error})
    }

    /// True when only a version 11 file may hold this entry: an app entry with a mailbox deposit,
    /// or an owner message with no deposit whose lifetime is above 24 hours.
    fn needs_reach(&self) -> bool {
        if self.channel.is_some() {
            return self.mailbox.is_some();
        }
        self.kind == EntryKind::Message
            && self.mailbox.is_none()
            && self.expires_at_ms.saturating_sub(self.created_at_ms) > MAX_TTL_MS
    }

    /// True when the node attached a deposit to this entry by itself and the relay accepted it.
    fn accepted_automatic_deposit(&self) -> bool {
        self.drop_off_ms.is_some()
            && self
                .mailbox
                .as_ref()
                .is_some_and(|deposit| deposit.result.is_some())
    }

    /// True when only a version 12 file may hold this entry: the node attached a deposit to it.
    fn needs_drop_stamp(&self) -> bool {
        self.drop_off_ms.is_some()
    }

    /// True when direct delivery of this message has been tried to the end of the retry backoff
    /// (E-16 follow-up): the backoff (1, 2, 4, 8, 16, then 30 seconds) reaches its 30 s cap on the
    /// sixth try, so six failed tries is "cannot be delivered directly". A queued entry counts when
    /// its tries all failed for want of a route or a connection; an unconfirmed one counts when its
    /// receipt queries and redeliveries reached six. An entry that already has a mailbox deposit,
    /// is not a message, or is finished never counts.
    fn direct_gave_up(&self, now: u64, tries: u32) -> bool {
        if self.kind != EntryKind::Message
            || self.mailbox.is_some()
            || self.drop_off_ms.is_some()
            || now >= self.expires_at_ms
        {
            return false;
        }
        match self.state {
            DeliveryState::Queued => {
                self.attempts >= tries
                    && matches!(
                        self.last_error,
                        Some(Failure::NoRoute | Failure::ConnectFailed)
                    )
            }
            DeliveryState::Unconfirmed => {
                self.receipt_queries.saturating_add(self.redeliveries) >= tries
            }
            _ => false,
        }
    }

    /// Delivered, expired or cancelled: nothing more will happen to the entry. (An `unconfirmed`
    /// entry is not finished, even after its lifetime ended: it keeps its place until forgotten.)
    fn is_finished(&self) -> bool {
        matches!(
            self.state,
            DeliveryState::Delivered | DeliveryState::Expired | DeliveryState::Cancelled
        )
    }

    pub(crate) fn has_secure_inner(&self) -> bool {
        self.inner.is_some()
    }

    /// Waiting for a path to its recipient, or for an answer along it.
    fn waits_for_path(&self, now: u64) -> bool {
        matches!(
            self.state,
            DeliveryState::Queued | DeliveryState::Unconfirmed
        ) && now < self.expires_at_ms
            && self.group_scope.is_none()
    }

    /// E-115: a row a changed manual route wakes for `contact`: see
    /// [`Outbox::contact_route_changed`].
    fn route_changed_wakes(&self, contact: NodeId, now: u64) -> bool {
        if self.packet.destination != contact
            || self.group_scope.is_some()
            || self.is_contact_group_control()
            || now >= self.expires_at_ms
        {
            return false;
        }
        match self.state {
            DeliveryState::Queued | DeliveryState::Unconfirmed => self.next_attempt_ms > now,
            // A row whose mailbox deposit is still being made keeps its state, so the
            // deposit result that finishes it is not lost.
            DeliveryState::InFlight => self.mailbox.is_none(),
            _ => false,
        }
    }

    /// E-71: a text (the person's or an app's) that goes to its contact directly, not by a
    /// mailbox. These leave in the order in which they were written, per contact and app channel
    /// (see [`Outbox::turns`]).
    fn is_direct_text(&self) -> bool {
        self.kind == EntryKind::Message && self.group_scope.is_none() && self.mailbox.is_none()
    }

    /// E-71: the texts that keep their order among themselves: one contact, one app channel (or
    /// none, for the person's own texts).
    fn text_queue(&self) -> (NodeId, Option<&AppChannel>) {
        (self.packet.destination, self.channel.as_ref())
    }

    pub(crate) fn queue_key(&self) -> (NodeId, Option<AppChannel>) {
        (self.packet.destination, self.channel.clone())
    }

    /// A receipt finishes this entry.
    fn confirmed(&mut self, receipt_id: Uuid, now: u64) {
        // One that was encrypted again counts its attempts from the start. It was sent before.
        self.attempts = self.attempts.max(1);
        self.last_attempt_ms.get_or_insert(now);
        self.state = DeliveryState::Delivered;
        self.note_finished(now);
        self.receipt_id = Some(receipt_id);
        self.last_error = None;
        self.last_query_error = None;
        self.last_redelivery_error = None;
        // D-56: the one place where the person's text is known to have arrived.
        if self.is_own_text() {
            self.confirmed_ms = Some(now);
        } else if self
            .channel
            .as_ref()
            .is_some_and(|c| c.as_str() == "com.pathweft.app.check")
        {
            // delivery check (D-94): kept in memory only, never written to the outbox file.
            self.check_confirmed_ms = Some(now);
        }
    }

    /// Whether this entry is tracked in the full `network` view's `moves` list (owner 1-to-1 texts and reserved delivery-check messages only).
    pub(crate) fn move_class(&self) -> Option<MoveClass> {
        if self.kind != EntryKind::Message || self.group_scope.is_some() {
            return None;
        }
        if self.channel.is_none() {
            Some(MoveClass::OwnText)
        } else if self
            .channel
            .as_ref()
            .is_some_and(crate::node::check::is_check_channel)
        {
            Some(MoveClass::Check)
        } else {
            None
        }
    }

    /// D-56: the person's own text leaves this device for the first time now, over this way.
    fn leaves(&mut self, left: Option<Left>) -> Option<MoveClass> {
        if self.is_own_text() && self.group_scope.is_none() && self.left.is_none() {
            self.left = left;
            Some(MoveClass::OwnText)
        } else if self.kind == EntryKind::Message
            && self.group_scope.is_none()
            && self
                .channel
                .as_ref()
                .is_some_and(crate::node::check::is_check_channel)
            && self.check_left.is_none()
        {
            // delivery check (D-94): kept in memory only, never written to the outbox file.
            self.check_left = left;
            Some(MoveClass::Check)
        } else {
            None
        }
    }

    // delivery check (D-94): the channel of this entry, for the no-mailbox-drop-off hook.
    pub(crate) fn channel_ref(&self) -> Option<&AppChannel> {
        self.channel.as_ref()
    }

    /// Only owner texts and their session controls may use internet transport.
    /// delivery check (D-94): hook 1 -- check rows may use internet transport like a text.
    fn personal(&self) -> bool {
        self.group_scope.is_none()
            && (self.is_own_text()
                || matches!(self.kind, EntryKind::Hello | EntryKind::Reset)
                || (self.kind == EntryKind::Message
                    && self
                        .channel
                        .as_ref()
                        .is_some_and(|c| c.as_str() == "com.pathweft.app.check")))
    }
    pub(crate) fn internet_live(&self, now: u64) -> bool {
        self.personal() && self.is_waiting() && now < self.expires_at_ms && self.mailbox.is_none()
    }
    /// 5B (A3): a pinned contact's group control copy (an unscoped `group_log` row) that the
    /// internet may still carry. Its own guard (`State::internet_log_due_as`) decides each write.
    pub(crate) fn internet_log_live(&self, now: u64) -> bool {
        self.is_contact_group_control()
            && self.is_waiting()
            && now < self.expires_at_ms
            && self.mailbox.is_none()
    }
    /// A3 rule 4: the last local attempt could not reach the peer.
    pub(crate) fn local_attempt_failed(&self) -> bool {
        matches!(
            self.last_error,
            Some(Failure::ConnectFailed | Failure::WriteFailed)
        )
    }
    pub(crate) fn internet_attempted(&self) -> bool {
        self.last_error.is_some()
    }
    pub(crate) fn internet_due(&self, now: u64, route: bool) -> bool {
        self.internet_live(now)
            && self.state != DeliveryState::InFlight
            && (!route
                || matches!(
                    self.last_error,
                    Some(Failure::ConnectFailed | Failure::WriteFailed)
                ))
    }

    /// A text the person wrote to one contact, not an app's and not a control entry.
    fn is_own_text(&self) -> bool {
        self.kind == EntryKind::Message && self.channel.is_none()
    }

    /// Done for D-16 cleanup: finished, or `unconfirmed` past its lifetime (no retry, receipt
    /// query or redelivery happens to it any more; a late receipt may still mark it delivered).
    pub(crate) fn is_done(&self, now: u64) -> bool {
        self.is_finished()
            || (self.state == DeliveryState::Unconfirmed && now >= self.expires_at_ms)
    }

    /// Record the moment an app entry finished. Call it right after setting a finished state.
    /// Nothing is recorded for an owner entry or while the clock is not set; the cleanup pass
    /// stamps such an entry the first time it sees a set clock.
    fn note_finished(&mut self, now: u64) {
        if self.channel.is_some()
            && self.is_finished()
            && self.finished_at_ms.is_none()
            && now >= crate::sessions::CLOCK_SET_MS
        {
            self.finished_at_ms = Some(now);
        }
    }

    /// A message of the delivery check (D-94), not one the person or an app wrote.
    fn is_test_message(&self) -> bool {
        self.channel
            .as_ref()
            .is_some_and(crate::node::check::is_check_channel)
    }

    /// Waiting for something: queued, in flight or unconfirmed (an app's revoke or uninstall
    /// cancels these).
    fn is_waiting(&self) -> bool {
        matches!(
            self.state,
            DeliveryState::Queued | DeliveryState::InFlight | DeliveryState::Unconfirmed
        )
    }

    /// Still being delivered or recovered: it may yet be confirmed.
    fn is_live(&self, now: u64) -> bool {
        match self.state {
            DeliveryState::Queued | DeliveryState::InFlight => true,
            DeliveryState::Unconfirmed => now < self.expires_at_ms,
            DeliveryState::Delivered | DeliveryState::Expired | DeliveryState::Cancelled => false,
        }
    }

    pub fn lifetime(&self) -> (u64, u64) {
        (self.expires_at_ms, self.expires_at_ms - self.created_at_ms)
    }

    pub(crate) fn needs_receipt_query(&self) -> bool {
        self.receipt_queries == 0
    }

    /// How many receipt queries went out for this entry (review H1b: the first one going
    /// unanswered is the trigger to reseal the text in its plain form).
    pub(crate) fn receipt_query_count(&self) -> u32 {
        self.receipt_queries
    }

    pub(crate) fn redelivery_count(&self) -> u32 {
        self.redeliveries
    }

    pub(crate) fn last_attempt_ms(&self) -> Option<u64> {
        self.last_attempt_ms
    }

    /// E-38 (D-48): a group-scoped row that used up its recovery rounds. It stays `unconfirmed`
    /// until its lifetime ends: a late receipt still finishes it (`confirm_scoped`), the group
    /// sweep removes it at expiry, and it keeps its place in the peer's live limit meanwhile. It
    /// gets no packet, no receipt request and no worker wake-up (`ready`, `wait_ms`); a member who
    /// missed it gets it by catch-up.
    pub(crate) fn scoped_retries_exhausted(&self) -> bool {
        self.group_scope.is_some() && self.scoped_rounds >= MAX_RESEALS
    }

    /// True for a pinned contact's group control copy: an unscoped `group_log` row. Scoped
    /// rows follow E-38's own round schedule, and direct messages keep the ordinary recovery.
    fn is_contact_group_control(&self) -> bool {
        self.kind == EntryKind::GroupLog && self.group_scope.is_none()
    }

    /// True when this pinned-contact group control row is in its slow resend phase at `now`.
    /// A clock that went backwards (`now` below the resend start) is treated as the fast phase.
    fn slow_control_resend(&self, now: u64) -> bool {
        self.is_contact_group_control()
            && self.control_resend_started_ms.is_some_and(|started| {
                now >= started && now >= started.saturating_add(CONTROL_RESEND_CAP_AFTER_MS)
            })
    }

    fn needs_reconnect(&self, contact: NodeId, now: u64) -> bool {
        self.is_contact_group_control()
            && self.packet.destination == contact
            && matches!(
                self.state,
                DeliveryState::Queued | DeliveryState::Unconfirmed
            )
            && now < self.expires_at_ms
            && self.next_attempt_ms > now
    }

    /// Nothing left the device. A group control copy counts as sent here, because its long pause
    /// must survive a restart (E-43).
    fn was_tried_in_vain(&self, error: Option<Failure>) -> bool {
        error.is_some() && !self.is_contact_group_control()
    }

    fn schedule_recovery(&mut self, now: u64, step_ms: u64) {
        let attempts = self.receipt_queries.saturating_add(self.redeliveries);
        self.last_attempt_ms = Some(now);
        let mut pause = (step_ms << attempts.min(6).saturating_sub(1)).min(30_000);
        if self.slow_control_resend(now) {
            pause = pause.max(CONTROL_RESEND_SLOW_MS);
        }
        self.next_attempt_ms = now.saturating_add(pause);
    }
}

/// The pause after a direct try or a deposit attempt: 1, 2, 4, 8, 16, then 30 seconds.
fn retry_pause_ms(attempts: u32) -> u64 {
    (1000_u64 << attempts.min(6).saturating_sub(1)).min(30_000)
}

/// E-71: where an entry stands in the order of the texts to its contact ([`Outbox::turns`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    /// Not a waiting direct text: its own schedule decides.
    Own,
    /// The oldest direct text of its queue that has not left yet. It is due as soon as any text
    /// of its queue is due (`due_ms`): a text that is due takes the older ones along.
    First { due_ms: u64 },
    /// Waits until the older texts of its queue have left.
    Behind,
    /// Waits until an older text of its queue whose delivery is uncertain is confirmed or its
    /// next redelivery was tried.
    Held,
}

/// What the receipt query needs to know about one outbox entry (`Outbox::query_plan`).
pub(crate) struct QueryPlan {
    /// The original is a `Secure` message (it keeps its sealed inner payload), so the query is a
    /// `Secure` receipt request.
    pub secure: bool,
    /// The query may be sent now: the entry is unconfirmed and not expired.
    pub eligible: bool,
    /// The `Secure` query payload minted earlier, if any.
    pub minted: Option<Payload>,
    /// How many receipt queries were already sent for this entry (a repeat of a minted query is
    /// sent as the plain request: the receiver answers a `Secure` query only the first time).
    pub queries_sent: u32,
}

/// What the hello driver needs to know about one hello entry.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HelloEntry {
    pub id: Uuid,
    pub recipient: NodeId,
    pub delivered: bool,
    pub live: bool,
    pub created_at_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    entries: Vec<Entry>,
}

/// One of the person's own finished messages in the history (E-49). Nothing is sent for it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sent {
    message_id: Uuid,
    created_at_ms: u64,
    state: DeliveryState,
    #[serde(with = "storage::base64_bytes")]
    inner: Vec<u8>,
    /// D-56: as on the outbox entry, written only when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left: Option<Left>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_ms: Option<u64>,
}

impl Row for Sent {
    fn id(&self) -> Uuid {
        self.message_id
    }

    fn validate(&self, _owner: NodeId, _contact: NodeId) -> Result<()> {
        ensure!(
            !matches!(self.state, DeliveryState::Queued | DeliveryState::InFlight),
            "the saved outbox history holds an unsent message"
        );
        ensure!(
            self.confirmed_ms.is_none() || self.state == DeliveryState::Delivered,
            "a message in the history that was not delivered has a confirmation time"
        );
        if let Some(left) = &self.left {
            left.validate()?;
        }
        storage::check_inner_size(&self.inner)
    }
}

/// delivery check (D-94): the delivery facts of one check entry, for the check log.
pub(crate) struct CheckEntryInfo {
    pub state: DeliveryState,
    pub attempts: u32,
    pub last_error: Option<Failure>,
    pub expires_at_ms: u64,
    pub left: Option<Left>,
    pub confirmed_ms: Option<u64>,
    pub last_attempt_ms: Option<u64>,
}

/// One of the person's own texts, as the chat lists it (E-49, D-56).
pub(crate) struct OwnText {
    pub contact: NodeId,
    pub id: Uuid,
    pub created_at_ms: u64,
    pub state: DeliveryState,
    pub left: Option<Left>,
    pub confirmed_ms: Option<u64>,
    /// The end of its lifetime while it is in the outbox; the history does not keep it.
    pub expires_at_ms: Option<u64>,
}

impl OwnText {
    /// The text was sent and its lifetime ended without a receipt, so nothing sends it again; a
    /// late receipt can still confirm it. It stays `unconfirmed` (only a text that never left
    /// becomes `expired`), and a history row that is still `unconfirmed` was moved there only after
    /// its lifetime ended (`Entry::is_done`).
    pub fn gave_up(&self, now: u64) -> bool {
        self.state == DeliveryState::Unconfirmed && self.expires_at_ms.is_none_or(|end| now >= end)
    }
}

/// How far ahead of the wall clock a created time may lie and still be trusted to order
/// against. A stamp further ahead than this (the clock once ran far ahead) is ignored for
/// ordering, so new entries are stamped at `now` again: times and expiry (created + ttl)
/// are pushed at most this far, never without limit (third review, item 1).
const CREATED_SKEW_CAP_MS: u64 = 60_000;

/// The created time for a new entry: `now`, or one past the newest stamp for the same
/// contact when that stamp is at most [`CREATED_SKEW_CAP_MS`] ahead of `now`.
fn created_base(now: u64, newest: Option<u64>) -> u64 {
    match newest {
        Some(prev) if prev <= now.saturating_add(CREATED_SKEW_CAP_MS) => {
            now.max(prev.saturating_add(1))
        }
        _ => now,
    }
}

/// A fresh queued entry, as every `enqueue_*` builds it.
#[allow(clippy::too_many_arguments)]
fn new_entry(
    packet: Envelope,
    ttl_ms: u64,
    now: u64,
    mailbox: Option<Deposit>,
    inner: Option<Vec<u8>>,
    kind: EntryKind,
    message_id: Option<Uuid>,
    channel: Option<AppChannel>,
    group_scope: Option<NodeId>,
    removal_notice: bool,
    removal_answer: bool,
) -> Result<Entry> {
    Ok(Entry {
        packet,
        state: DeliveryState::Queued,
        created_at_ms: now,
        expires_at_ms: now.checked_add(ttl_ms).context("outbox expiry overflow")?,
        attempts: 0,
        last_attempt_ms: None,
        next_attempt_ms: now,
        last_error: None,
        receipt_id: None,
        receipt_queries: 0,
        last_query_error: None,
        redeliveries: 0,
        last_redelivery_error: None,
        mailbox,
        inner,
        kind,
        query: None,
        message_id,
        channel,
        finished_at_ms: None,
        drop_off_ms: None,
        group_scope,
        removal_notice,
        removal_answer,
        scoped_rounds: 0,
        control_resend_started_ms: None,
        left: None,
        confirmed_ms: None,
        check_left: None,
        check_confirmed_ms: None,
    })
}

/// Only opened after the node has exclusively bound its private control socket.
pub(crate) type BleQueueKey = (NodeId, Option<AppChannel>);

pub(crate) struct BleFlightSnapshot {
    pub in_flight: HashSet<Uuid>,
    pub waiting_msgs: HashSet<Uuid>,
    pub queued_dests: HashSet<NodeId>,
    pub broken_link_queues: HashSet<BleQueueKey>,
}

pub(crate) struct Outbox {
    path: PathBuf,
    document: Document,
    failed: bool,
    /// The person's older messages, when the host keeps them (E-49).
    history: Option<History<Sent>>,
    /// How long a sent entry waits for its receipt before it counts as unconfirmed. Tests shorten
    /// it (`set_receipt_wait_ms`) to drive the real timer-driven recovery quickly.
    receipt_wait_ms: u64,
    /// The first step of the backoff between receipt queries and redeliveries
    /// (`RECOVERY_STEP_MS`; a test raises it so a slow answer cannot cause a redelivery).
    recovery_step_ms: u64,
    /// Failed direct tries before the node may drop a message off at the contact's mailbox
    /// (`DIRECT_GIVE_UP_TRIES`; a test lowers it).
    give_up_tries: u32,
    /// How long an attached deposit may wait for the relay (`DROP_OFF_FALLBACK_MS`; a test lowers it).
    drop_off_fallback_ms: u64,
    internet: Option<tokio::sync::mpsc::Sender<Uuid>>,
    /// Whether group control rows wake the internet worker (internet groups on and a peer with
    /// bit 1); otherwise every local retry would cost an internet pass and a journal write.
    internet_group_hints: bool,
    /// testing telemetry (D-118): lock-free aggregate counters.
    telemetry: Option<std::sync::Arc<crate::node::check::TelemetryCounters>>,
}

impl Outbox {
    /// testing telemetry (D-118)
    pub(crate) fn set_telemetry(
        &mut self,
        telemetry: std::sync::Arc<crate::node::check::TelemetryCounters>,
    ) {
        self.telemetry = Some(telemetry);
    }
    pub(crate) fn subscribe_internet(
        &mut self,
        group_hints: bool,
    ) -> tokio::sync::mpsc::Receiver<Uuid> {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        self.internet = Some(tx);
        self.internet_group_hints = group_hints;
        rx
    }

    // Hints only. The service reconciles the entire bounded table on each wake.
    fn signal_internet(&self, next: &Document) {
        let Some(tx) = &self.internet else { return };
        if tx.is_closed() {
            return;
        }
        for row in &next.entries {
            if (row.personal() || (self.internet_group_hints && row.is_contact_group_control()))
                && self
                    .document
                    .entries
                    .iter()
                    .find(|e| e.packet.id == row.packet.id)
                    .is_none_or(|e| {
                        e.state != row.state
                            || e.last_attempt_ms != row.last_attempt_ms
                            || e.last_error != row.last_error
                    })
            {
                let _ = tx.try_send(row.message_id());
            }
        }
    }

    pub(crate) fn internet_rows(&self) -> impl Iterator<Item = &Entry> {
        self.document
            .entries
            .iter()
            .filter(|e| e.personal() && !self.failed)
    }

    /// 5B (A3): pinned-contact group control rows, kept apart from `internet_rows` so personal
    /// rules (`internet_eligible`, the bridge's message status) never see them.
    pub(crate) fn internet_log_rows(&self) -> impl Iterator<Item = &Entry> {
        self.document
            .entries
            .iter()
            .filter(|e| e.is_contact_group_control() && !self.failed)
    }

    /// E-95: what goes to the internet relays, the person's own messages before test messages.
    /// The order stays as it was otherwise.
    pub(crate) fn own_first(rows: &mut [Entry]) {
        rows.sort_by_key(|entry| (entry.is_test_message(), entry.kind == EntryKind::Hello));
    }

    /// E-95: whether `next` is a test message while `rows` hold one that is not and that the
    /// pass, which started with `seen`, does not know: the test message then waits for the next.
    pub(crate) fn test_waits(next: &Entry, rows: &[Entry], seen: &HashSet<Uuid>) -> bool {
        next.is_test_message()
            && rows
                .iter()
                .any(|row| !row.is_test_message() && !seen.contains(&row.packet.id))
    }

    pub fn path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".outbox.json")
    }

    #[cfg(test)]
    fn temporary(&self) -> PathBuf {
        storage::temporary_path(&self.path, self.document.owner)
    }

    /// E-43: drop a saved resend start that does not fit the row (wrong kind or scope, never
    /// attempted, or outside `[created_at_ms, expires_at_ms)` after a clock correction), so an
    /// old file always loads instead of being refused.
    fn normalise_control_resend_starts(document: &mut Document) -> bool {
        let mut changed = false;
        for entry in &mut document.entries {
            let Some(started) = entry.control_resend_started_ms else {
                continue;
            };
            let valid = entry.is_contact_group_control()
                && entry.attempts > 0
                && entry.last_attempt_ms.is_some()
                && entry.created_at_ms <= started
                && started < entry.expires_at_ms;
            if !valid {
                entry.control_resend_started_ms = None;
                changed = true;
            }
        }
        changed
    }

    pub fn open(path: PathBuf, owner: NodeId, now: u64) -> Result<Self> {
        let raw: Option<Value> = storage::read_private_json(&path, MAX_FILE_BYTES)?;
        let mut document = match raw {
            Some(raw) => {
                Self::check_field_names(&raw)?;
                storage::from_state_value(raw)?
            }
            None => Document {
                version: VERSION_MAILBOX,
                owner,
                entries: vec![],
            },
        };
        let normalised = Self::normalise_control_resend_starts(&mut document);
        Self::validate(&document, owner)?;
        storage::discard_private_temporary(&path, owner, MAX_FILE_BYTES)?;
        let mut outbox = Self {
            path,
            document,
            failed: false,
            history: None,
            receipt_wait_ms: RECEIPT_WAIT_MS,
            recovery_step_ms: RECOVERY_STEP_MS,
            give_up_tries: DIRECT_GIVE_UP_TRIES,
            drop_off_fallback_ms: DROP_OFF_FALLBACK_MS,
            internet: None,
            internet_group_hints: false,
            telemetry: None, // testing telemetry (D-118)
        };
        let mut next = outbox.document.clone();
        let mut changed = normalised;
        for entry in &mut next.entries {
            if entry.state == DeliveryState::InFlight {
                entry.state = DeliveryState::Unconfirmed;
                entry.last_error = Some(Failure::Interrupted);
                entry.next_attempt_ms = now;
                changed = true;
            } else if entry.state == DeliveryState::Queued {
                // A scoped row charged a round before any write keeps its pause (E-38).
                if entry.scoped_rounds == 0 {
                    entry.next_attempt_ms = now;
                }
                if now >= entry.expires_at_ms {
                    entry.state = DeliveryState::Expired;
                    entry.note_finished(now);
                }
                changed = true;
            } else if entry.state == DeliveryState::Unconfirmed {
                // A scoped row that already had a round keeps its pause: a restart must not cut
                // it short, or restarts could use up the rounds (E-38). A pinned-contact group
                // control row in its slow phase keeps its stored deadline too (E-43); a clock
                // that went backwards puts it back in the fast phase and makes it due at once.
                if entry.scoped_rounds == 0 && !entry.slow_control_resend(now) {
                    entry.next_attempt_ms = now;
                    changed = true;
                }
            }
        }
        if changed {
            outbox.commit(next)?;
        }
        // D-16: the startup pass of the app cleanup (stamps old finished entries, removes due ones).
        outbox.sweep_app_entries(now)?;
        Ok(outbox)
    }

    /// Where the person's older messages go when the host keeps them (E-49).
    pub fn history_path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".outbox-history")
    }

    /// From now on [`Outbox::move_finished`] keeps the person's finished messages in `directory`.
    pub fn keep_history(&mut self, directory: PathBuf) -> Result<()> {
        let mut history = History::<Sent>::open(directory, self.document.owner)?;
        // A crash between the two saves of a move leaves an entry in both places. It is still here.
        let here: HashSet<_> = self
            .document
            .entries
            .iter()
            .map(Entry::message_id)
            .collect();
        history.remove(|_, id| here.contains(&id))?;
        self.history = Some(history);
        Ok(())
    }

    /// Move the person's finished messages to the history, all but the newest few. They would take
    /// the places that new messages, group copies and new sessions need.
    pub fn move_finished(
        &mut self,
        owner: &Identity,
        contacts: &HashMap<NodeId, PublicKey>,
        now: u64,
    ) -> Result<()> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        let Some(history) = &mut self.history else {
            return Ok(());
        };
        let entries = self.document.entries.iter();
        let done: Vec<_> = entries
            .filter(|entry| entry.is_own_text() && entry.is_done(now))
            .collect();
        if done.len() < FINISHED_MOVE_AT {
            return Ok(());
        }
        let mut older = BTreeMap::<NodeId, Vec<Sent>>::new();
        for entry in &done[..done.len() - FINISHED_KEEP] {
            let contact = entry.packet.destination;
            let message_id = entry.message_id();
            let inner = match (&entry.inner, contacts.get(&contact)) {
                (Some(inner), _) => inner.clone(),
                (None, Some(key)) => {
                    let payload = owner.open_sent(*key, &entry.packet)?;
                    storage::seal_inner(owner, STORE_KIND, message_id, &payload)?
                }
                // Only the key of a contact opens this text, and they are no contact any more.
                (None, None) => continue,
            };
            older.entry(contact).or_default().push(Sent {
                message_id,
                created_at_ms: entry.created_at_ms,
                state: entry.state,
                inner,
                left: entry.left,
                confirmed_ms: entry.confirmed_ms,
            });
        }
        let (moved, result) = history.add(older, |_, _| Ok(()));
        if !moved.is_empty() {
            let mut next = self.document.clone();
            next.entries
                .retain(|e| !moved.contains(&(e.packet.destination, e.message_id())));
            self.commit(next)?;
        }
        result
    }

    /// Refuse a field name that only a newer version has, even when its value is empty (`null`):
    /// an older build rejects the unknown name, so a file of an older version that carries it is
    /// not a file that build wrote. Checked on the raw file, where `Option` and `serde(default)`
    /// cannot tell an absent field from a `null` one (D-18 review).
    fn check_field_names(raw: &Value) -> Result<()> {
        let version = raw.get("version").and_then(Value::as_u64).unwrap_or(0);
        let entries = raw.get("entries").and_then(Value::as_array);
        for entry in entries.into_iter().flatten() {
            ensure!(
                version >= u64::from(VERSION_APP) || entry.get("finished_at_ms").is_none(),
                "invalid outbox finish time"
            );
            ensure!(
                version >= u64::from(VERSION_DROP) || entry.get("drop_off_ms").is_none(),
                "invalid outbox drop-off time"
            );
        }
        Ok(())
    }

    /// D-16 cleanup of app entries. Does nothing while the clock is not set (`now` before
    /// `CLOCK_SET_MS`). A finished app entry without a finish time (finished before the field
    /// existed, or while the clock was not set) is stamped `now` the first time a pass sees it; one
    /// whose finish time is `APP_FINISHED_KEEP_MS` or more in the past is removed. Owner entries
    /// and entries still waiting are never touched. Returns how many entries were removed.
    pub fn sweep_app_entries(&mut self, now: u64) -> Result<usize> {
        if now < crate::sessions::CLOCK_SET_MS {
            return Ok(0);
        }
        let due = |e: &Entry| {
            e.channel.is_some()
                && e.is_done(now)
                && e.finished_at_ms.is_some_and(|at| {
                    at >= crate::sessions::CLOCK_SET_MS
                        && now.saturating_sub(at) >= APP_FINISHED_KEEP_MS
                })
        };
        // A finish time from before the clock was set is meaningless: treat it as missing.
        let needs_stamp = |e: &Entry| {
            e.channel.is_some()
                && e.is_done(now)
                && e.finished_at_ms
                    .is_none_or(|at| at < crate::sessions::CLOCK_SET_MS)
        };
        if !self
            .document
            .entries
            .iter()
            .any(|e| due(e) || needs_stamp(e))
        {
            return Ok(0);
        }
        let mut next = self.document.clone();
        let before = next.entries.len();
        next.entries.retain(|e| !due(e));
        let removed = before - next.entries.len();
        for entry in &mut next.entries {
            if needs_stamp(entry) {
                entry.finished_at_ms = Some(now);
            }
        }
        self.commit(next)?;
        Ok(removed)
    }

    fn validate(document: &Document, owner: NodeId) -> Result<()> {
        ensure!(
            (1..=VERSION_GROUP_SCOPES).contains(&document.version),
            "outbox version mismatch"
        );
        ensure!(document.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(
            document.entries.len() <= CAPACITY,
            "outbox entry limit exceeded"
        );
        let mut ids = HashSet::new();
        ensure!(
            (document.version == VERSION_GROUP_SCOPES)
                == document
                    .entries
                    .iter()
                    .any(|entry| entry.group_scope.is_some()),
            "outbox scope does not match file version"
        );
        for entry in &document.entries {
            entry.packet.validate()?;
            let hops_ok = if entry.channel.is_some() {
                (1..=DEFAULT_HOPS).contains(&entry.packet.remaining_hops)
            } else {
                entry.packet.remaining_hops == DEFAULT_HOPS
            };
            ensure!(
                entry.packet.source == owner && hops_ok,
                "invalid outgoing envelope owner/hops"
            );
            ensure!(ids.insert(entry.packet.id), "duplicate outbox message id");
            if entry.channel.is_some() {
                ensure!(
                    document.version >= VERSION_APP
                        && entry.kind == EntryKind::Message
                        && (entry.mailbox.is_none() || document.version >= VERSION_REACH),
                    "invalid outbox app entry"
                );
            }
            if entry.finished_at_ms.is_some() {
                // Only an app entry that is finished (or unconfirmed: its lifetime ended, see
                // `is_done`) carries a finish time, and only in version 10.
                ensure!(
                    document.version >= VERSION_APP
                        && entry.channel.is_some()
                        && (entry.is_finished() || entry.state == DeliveryState::Unconfirmed),
                    "invalid outbox finish time"
                );
            }
            if let Some(message_id) = entry.message_id {
                ensure!(
                    document.version >= VERSION_MESSAGE_ID
                        && entry.inner.is_some()
                        && entry.kind.carries_message()
                        && !message_id.is_nil()
                        && message_id != entry.packet.id
                        && ids.insert(message_id),
                    "invalid outbox message id"
                );
            }
            if let Some(inner) = &entry.inner {
                ensure!(
                    document.version >= VERSION_INNER,
                    "outbox version {} cannot hold saved inner payloads",
                    document.version
                );
                storage::check_inner_size(inner)?;
            }
            if let Some(query) = &entry.query {
                ensure!(
                    document.version >= VERSION_QUERY
                        && entry.inner.is_some()
                        && entry.kind.carries_message()
                        && matches!(query, Payload::Secure { .. }),
                    "invalid outbox receipt query"
                );
                query.validate()?;
            }
            if entry.kind == EntryKind::Hello {
                ensure!(
                    document.version >= VERSION_HELLO
                        && entry.mailbox.is_none()
                        && entry.inner.is_none(),
                    "invalid outbox hello entry"
                );
            }
            if entry.kind == EntryKind::Reset {
                ensure!(
                    document.version >= VERSION_RESET
                        && entry.mailbox.is_none()
                        && entry.inner.is_none()
                        && entry.query.is_none()
                        && entry.message_id.is_none(),
                    "invalid outbox reset entry"
                );
            }
            if entry.kind == EntryKind::GroupLog {
                ensure!(
                    document.version >= VERSION_GROUP_LOG
                        && entry.mailbox.is_none()
                        && entry.channel.is_none(),
                    "invalid group log entry"
                );
            }
            if entry.removal_notice {
                ensure!(entry.is_contact_group_control(), "invalid removal notice");
            }
            if entry.group_scope.is_some() {
                ensure!(
                    entry.kind == EntryKind::GroupLog
                        && entry.query.is_none()
                        && entry.channel.is_none(),
                    "invalid scoped outbox entry"
                );
            }
            if entry.kind == EntryKind::ContactMailbox {
                ensure!(
                    document.version >= VERSION_CONTACT_MAILBOX
                        && entry.mailbox.is_none()
                        && entry.channel.is_none(),
                    "invalid contact mailbox entry"
                );
            }
            if entry.drop_off_ms.is_some() {
                ensure!(
                    document.version >= VERSION_DROP && entry.kind == EntryKind::Message,
                    "invalid outbox drop-off time"
                );
            }
            let max_ttl = if let Some(mailbox) = &entry.mailbox {
                ensure!(
                    document.version >= VERSION_MAILBOX
                        && !mailbox.label.is_nil()
                        && entry.packet.remaining_hops.checked_sub(1)
                            == Some(mailbox.copy.hops_after_deposit)
                        && mailbox.result != Some(DepositResult::Full),
                    "invalid outbox mailbox deposit"
                );
                mailbox.copy.validate()?;
                mailbox.relay.validate(owner)?;
                MAX_WAIT_MS
            } else if entry.channel.is_some() || entry.kind == EntryKind::Message {
                MAX_WAIT_MS
            } else {
                MAX_TTL_MS
            };
            ensure!(
                entry.expires_at_ms > entry.created_at_ms
                    && entry.expires_at_ms - entry.created_at_ms <= max_ttl,
                "invalid outbox expiry"
            );
            ensure!(
                document.version >= VERSION_REACH
                    || entry.expires_at_ms - entry.created_at_ms <= MAX_TTL_MS
                    || entry.mailbox.is_some()
                    || entry.channel.is_some(),
                "an owner lifetime above 24 hours needs a version 11 file"
            );
            if let Some(left) = &entry.left {
                ensure!(
                    entry.is_own_text(),
                    "only the person's own text keeps when it left"
                );
                left.validate()?;
            }
            ensure!(
                entry.confirmed_ms.is_none()
                    || (entry.is_own_text() && entry.state == DeliveryState::Delivered),
                "invalid outbox confirmation time"
            );
            ensure!(entry.attempts <= 100_000, "invalid outbox attempts");
            ensure!(
                entry.receipt_queries <= 100_000 && entry.redeliveries <= 100_000,
                "invalid receipt recovery count"
            );
            ensure!(
                entry.receipt_id.is_some() == (entry.state == DeliveryState::Delivered),
                "invalid outbox receipt state"
            );
            ensure!(
                entry.receipt_id.is_none_or(|id| !id.is_nil()),
                "nil outbox receipt id"
            );
            ensure!(
                entry.last_attempt_ms.is_some() == (entry.attempts > 0),
                "invalid outbox attempt state"
            );
            ensure!(
                !matches!(
                    entry.state,
                    DeliveryState::InFlight | DeliveryState::Unconfirmed | DeliveryState::Delivered
                ) || entry.attempts > 0,
                "transmitted entry has no attempt"
            );
        }
        Ok(())
    }

    fn commit(&mut self, mut next: Document) -> Result<()> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        // Old binaries keep reading the file until an entry that needs a newer version exists.
        next.version = if next.entries.iter().any(|entry| entry.group_scope.is_some()) {
            VERSION_GROUP_SCOPES
        } else if next
            .entries
            .iter()
            .any(|entry| entry.kind == EntryKind::ContactMailbox)
        {
            VERSION_CONTACT_MAILBOX
        } else if next
            .entries
            .iter()
            .any(|entry| entry.kind == EntryKind::GroupLog)
        {
            VERSION_GROUP_LOG
        } else if next.entries.iter().any(Entry::needs_drop_stamp) {
            VERSION_DROP
        } else if next.entries.iter().any(Entry::needs_reach) {
            VERSION_REACH
        } else if next.entries.iter().any(|e| e.channel.is_some()) {
            VERSION_APP
        } else if next.entries.iter().any(|e| e.kind == EntryKind::Reset) {
            VERSION_RESET
        } else if next.entries.iter().any(|e| e.message_id.is_some()) {
            VERSION_MESSAGE_ID
        } else if next.entries.iter().any(|e| e.query.is_some()) {
            VERSION_QUERY
        } else if next.entries.iter().any(|e| e.kind == EntryKind::Hello) {
            VERSION_HELLO
        } else if next.entries.iter().any(|e| e.inner.is_some()) {
            VERSION_INNER
        } else {
            VERSION_MAILBOX
        };
        Self::validate(&next, self.document.owner)?;
        let bytes = serde_json::to_vec(&next)?;
        // Capacity rejection is not an I/O failure; callers may still forget history.
        ensure!(bytes.len() <= MAX_FILE_BYTES, "outbox exceeds size limit");
        let result =
            storage::write_private_state(&self.path, self.document.owner, &bytes, MAX_FILE_BYTES);
        if let Err(error) = result {
            // A failed directory sync may follow a successful rename. Stop all
            // further mutations rather than guessing which state survived.
            self.failed = true;
            return Err(error.context("outbox storage failed; restart to inspect persisted state"));
        }
        self.signal_internet(&next);
        self.document = next;
        if let Some(telemetry) = &self.telemetry {
            let non_check = self
                .document
                .entries
                .iter()
                .filter(|e| {
                    e.kind == EntryKind::Message
                        && e.group_scope.is_none()
                        && e.channel
                            .as_ref()
                            .is_none_or(|c| c.as_str() != crate::node::check::CHECK_CHANNEL)
                })
                .count();
            telemetry.record_outbox_len(non_check); // testing telemetry (D-118)
        }
        Ok(())
    }

    /// Take over a change that is not worth a save: that a message was tried, and when it is tried
    /// again. It may wait for days, and after a restart it is due at once anyway. The next save
    /// includes it, at the latest the one before its first byte leaves.
    fn note(&mut self, next: Document) -> Result<()> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        Self::validate(&next, self.document.owner)?;
        self.signal_internet(&next);
        self.document = next;
        if let Some(telemetry) = &self.telemetry {
            let non_check = self
                .document
                .entries
                .iter()
                .filter(|e| {
                    e.kind == EntryKind::Message
                        && e.group_scope.is_none()
                        && e.channel
                            .as_ref()
                            .is_none_or(|c| c.as_str() != crate::node::check::CHECK_CHANNEL)
                })
                .count();
            telemetry.record_outbox_len(non_check); // testing telemetry (D-118)
        }
        Ok(())
    }

    /// Tests only: raise the first backoff step between receipt queries and redeliveries. The real
    /// 1 s step is shorter than a slow machine needs to answer a query, and a redelivery that
    /// follows an answer still on its way makes the receiver resend its stored receipt.
    #[cfg(test)]
    pub(crate) fn set_recovery_step_ms(&mut self, ms: u64) {
        self.recovery_step_ms = ms;
    }

    /// Tests only: when the worker should try this entry next.
    #[cfg(test)]
    pub(crate) fn set_next_attempt_ms(&mut self, id: Uuid, at: u64) {
        let mut next = self.document.clone();
        let mut entries = next.entries.iter_mut();
        let entry = entries.find(|e| e.message_id() == id).expect("entry");
        entry.next_attempt_ms = at;
        self.commit(next).unwrap();
    }

    /// Tests only: put an unscoped group control row in the slow phase at `now`, unconfirmed
    /// and 10 minutes from its next resend. The row's own creation time is its resend start, so
    /// the timestamp stays within its lifetime; the row must be at least an hour old.
    #[cfg(test)]
    pub(crate) fn force_contact_control_slow(&mut self, id: Uuid, now: u64) {
        let mut next = self.document.clone();
        let entry = next
            .entries
            .iter_mut()
            .find(|entry| entry.packet.id == id)
            .expect("group control row");
        assert!(entry.is_contact_group_control());
        let started = entry.created_at_ms;
        assert!(
            now >= started.saturating_add(CONTROL_RESEND_CAP_AFTER_MS),
            "test row is not old enough for the slow phase"
        );
        entry.state = DeliveryState::Unconfirmed;
        entry.attempts = entry.attempts.max(1);
        entry.last_attempt_ms = Some(now);
        entry.last_error = Some(Failure::WriteFailed);
        entry.receipt_queries = 1;
        entry.redeliveries = 1;
        entry.control_resend_started_ms = Some(started);
        entry.next_attempt_ms = now.saturating_add(CONTROL_RESEND_SLOW_MS);
        self.commit(next).unwrap();
    }

    /// Tests only: shorten the wait for the relay to accept an attached deposit.
    #[cfg(test)]
    pub(crate) fn set_drop_off_fallback_ms(&mut self, ms: u64) {
        self.drop_off_fallback_ms = ms;
    }

    /// Tests only: lower the number of failed direct tries before an automatic drop-off.
    #[cfg(test)]
    pub(crate) fn set_give_up_tries(&mut self, tries: u32) {
        self.give_up_tries = tries;
    }

    /// Tests only: make the entry look like one the node dropped off by itself and the relay
    /// accepted (`deposit` with a stored result, `drop_off_ms` set).
    #[cfg(test)]
    pub(crate) fn force_accepted_drop_off(&mut self, id: Uuid, mut deposit: Deposit, now: u64) {
        let mut next = self.document.clone();
        let entry = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == id)
            .expect("entry");
        deposit.result = Some(DepositResult::Stored);
        entry.mailbox = Some(deposit);
        entry.drop_off_ms = Some(now);
        self.commit(next).unwrap();
    }

    /// True when the live entry with envelope id `id` cannot be delivered directly (see
    /// `Entry::direct_gave_up`). The worker asks [`Outbox::drop_off_due`], which also waits for
    /// the entry's own time (E-71).
    #[cfg(test)]
    pub(crate) fn direct_gave_up(&self, id: Uuid, now: u64) -> bool {
        self.document
            .entries
            .iter()
            .any(|e| e.packet.id == id && e.direct_gave_up(now, self.give_up_tries))
    }

    /// The worker's check for an automatic drop-off: the entry `id` cannot be delivered directly
    /// and its own next try is due. Every entry the worker takes is due, except the first text of
    /// a queue that a newer text takes along (E-71); that one goes to the mailbox at its own
    /// times, when it would alone.
    pub(crate) fn drop_off_due(&self, id: Uuid, now: u64) -> bool {
        self.document.entries.iter().any(|e| {
            e.packet.id == id
                && e.next_attempt_ms <= now
                && e.direct_gave_up(now, self.give_up_tries)
        })
    }

    /// E-71: the newer texts of the queue whose first text is `id` that cannot be delivered
    /// directly and whose own next try is due, oldest first. They do not leave before the first
    /// one by a direct path, but the worker may leave each at the contact's mailbox at its own
    /// times, as it would without the first one: also when the first one cannot go to the mailbox
    /// (it was there once, or it has a single hop). Empty when `id` is not the first of a queue.
    pub(crate) fn given_up_behind(&self, id: Uuid, now: u64) -> Vec<Entry> {
        let turns = self.turns(now);
        let entries = &self.document.entries;
        let Some(first) = entries.iter().position(|e| e.packet.id == id) else {
            return Vec::new();
        };
        if !matches!(turns[first], Turn::First { .. }) {
            return Vec::new();
        }
        let queue = entries[first].text_queue();
        entries
            .iter()
            .zip(turns)
            .filter(|(e, turn)| {
                matches!(turn, Turn::Behind | Turn::Held)
                    && e.text_queue() == queue
                    && e.next_attempt_ms <= now
                    && e.direct_gave_up(now, self.give_up_tries)
            })
            .map(|(e, _)| e.clone())
            .collect()
    }

    /// Tests only: shorten the receipt wait so the real recovery (receipt query, then redelivery)
    /// runs in a fraction of a second.
    #[cfg(test)]
    pub(crate) fn set_receipt_wait_ms(&mut self, ms: u64) {
        self.receipt_wait_ms = ms;
    }

    pub(crate) fn receipt_wait_ms(&self) -> u64 {
        self.receipt_wait_ms
    }

    #[cfg(test)]
    pub(crate) fn is_in_flight(&self, id: Uuid) -> bool {
        self.document
            .entries
            .iter()
            .any(|e| e.packet.id == id && e.state == DeliveryState::InFlight)
    }

    /// Snapshot of ids and queued direct-text destinations for scheduling without nested locks.
    pub(crate) fn ble_flight_snapshot(&self, now: u64) -> BleFlightSnapshot {
        let mut in_flight = HashSet::new();
        let mut waiting_msgs = HashSet::new();
        let mut queued_dests = HashSet::new();
        let mut broken_link_queues = HashSet::new();
        for entry in &self.document.entries {
            match entry.state {
                DeliveryState::InFlight => {
                    in_flight.insert(entry.packet.id);
                }
                DeliveryState::Unconfirmed if now < entry.expires_at_ms => {
                    waiting_msgs.insert(entry.message_id());
                    if entry.is_direct_text()
                        && entry.last_error == Some(Failure::WriteFailed)
                        && (entry.redeliveries == 0
                            || entry.last_redelivery_error == Some(Failure::NoRoute))
                    {
                        broken_link_queues.insert(entry.queue_key());
                    }
                }
                DeliveryState::Queued if entry.is_direct_text() && now < entry.expires_at_ms => {
                    queued_dests.insert(entry.packet.destination);
                }
                _ => {}
            }
        }
        BleFlightSnapshot {
            in_flight,
            waiting_msgs,
            queued_dests,
            broken_link_queues,
        }
    }

    pub fn list(&self) -> Value {
        json!({"storage_error":self.failed,"capacity":CAPACITY,
            "entries":self.document.entries.iter().map(Entry::summary).collect::<Vec<_>>()})
    }

    /// The person's own texts, the older ones first: recipient, ID, time and state, and when and
    /// how each left and was confirmed, where that is known (D-56).
    pub(crate) fn personal_index(&self) -> Result<impl Iterator<Item = OwnText> + '_> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before reading saved messages"
        );
        let older = self.history.iter().flat_map(|history| {
            history.iter().flat_map(|(contact, rows)| {
                rows.iter().map(move |row| OwnText {
                    contact,
                    id: row.message_id,
                    created_at_ms: row.created_at_ms,
                    state: row.state,
                    left: row.left,
                    confirmed_ms: row.confirmed_ms,
                    expires_at_ms: None,
                })
            })
        });
        let entries = self.document.entries.iter().filter(|e| e.is_own_text());
        Ok(older.chain(entries.map(|entry| OwnText {
            contact: entry.packet.destination,
            id: entry.message_id(),
            created_at_ms: entry.created_at_ms,
            state: entry.state,
            left: entry.left,
            confirmed_ms: entry.confirmed_ms,
            expires_at_ms: Some(entry.expires_at_ms),
        })))
    }

    /// Only the in-process owner UI can request sent text. A secure send keeps its
    /// sealed inner payload; for an ordinary send authenticate the original envelope.
    pub(crate) fn personal_text(
        &self,
        owner: &Identity,
        peer: PublicKey,
        id: Uuid,
    ) -> Result<String> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before reading saved messages"
        );
        let contact = peer.node_id();
        let entry = self.document.entries.iter().find(|entry| {
            entry.is_own_text() && entry.packet.destination == contact && entry.message_id() == id
        });
        let older = || self.history.as_ref()?.find(contact, id);
        let payload = match (entry, older()) {
            (Some(entry), _) => match &entry.inner {
                Some(inner) => storage::open_inner(owner, STORE_KIND, id, inner)?,
                None => owner.open_sent(peer, &entry.packet)?,
            },
            (None, Some(older)) => storage::open_inner(owner, STORE_KIND, id, &older.inner)?,
            (None, None) => bail!("unknown personal message"),
        };
        let Payload::Text { text, .. } = payload else {
            bail!("not a personal message");
        };
        Ok(text)
    }

    /// Test only: the payload saved in history for one message, so a test can check the exact
    /// stored bytes an older build would have to read after a downgrade (review H1).
    #[cfg(test)]
    pub(crate) fn history_inner_payload(
        &self,
        owner: &Identity,
        contact: NodeId,
        id: Uuid,
    ) -> Result<Option<Payload>> {
        let Some(sent) = self
            .history
            .as_ref()
            .and_then(|history| history.find(contact, id))
        else {
            return Ok(None);
        };
        Ok(Some(storage::open_inner(
            owner,
            STORE_KIND,
            id,
            &sent.inner,
        )?))
    }

    // delivery check (D-94): read accessors for the check module, and the channel of an entry.
    pub(crate) fn channel_of_entry(&self, id: Uuid) -> Option<Option<AppChannel>> {
        self.document
            .entries
            .iter()
            .find(|entry| entry.names(id))
            .map(|entry| entry.channel.clone())
    }

    /// delivery check (D-94): forget finished or cancelled check rows except those in `keep`,
    /// freeing the per-channel outbox cap as soon as the check module has recorded their results.
    pub(crate) fn forget_finished_check_rows_except(
        &mut self,
        keep: &std::collections::BTreeSet<Uuid>,
    ) -> Result<usize> {
        // Done rows include `Unconfirmed` rows past their lifetime by this clock;
        // without this they would hold channel places for a day past expiry. Rows
        // whose ids are in `keep` (result not yet saved by the caller) always stay.
        let now = now_ms().ok();
        let mut next = self.document.clone();
        let before = next.entries.len();
        next.entries.retain(|entry| {
            let is_check = entry
                .channel
                .as_ref()
                .is_some_and(|c| c.as_str() == "com.pathweft.app.check");
            let done = entry.is_finished() || now.is_some_and(|now| entry.is_done(now));
            !(is_check && done && !keep.contains(&entry.message_id()))
        });
        let removed = before - next.entries.len();
        if removed > 0 {
            self.commit(next)?;
        }
        Ok(removed)
    }

    /// The last receipt-confirmation time per destination, the history included
    /// (delivery check ordering: contacts heard from most recently go first).
    pub(crate) fn contact_last_confirmed_ms(&self) -> std::collections::BTreeMap<NodeId, u64> {
        let mut last: std::collections::BTreeMap<NodeId, u64> = std::collections::BTreeMap::new();
        let held = self.document.entries.iter();
        let held = held.map(|entry| (entry.packet.destination, entry.confirmed_ms));
        let older = self.history.iter().flat_map(|history| {
            history
                .iter()
                .flat_map(|(contact, rows)| rows.iter().map(move |r| (contact, r.confirmed_ms)))
        });
        for (contact, at) in held.chain(older) {
            if let Some(at) = at {
                let slot = last.entry(contact).or_insert(at);
                *slot = (*slot).max(at);
            }
        }
        last
    }

    /// The check rows by message id, with the delivery facts the check log records.
    pub(crate) fn check_entry_infos(&self) -> std::collections::BTreeMap<Uuid, CheckEntryInfo> {
        self.document
            .entries
            .iter()
            .filter(|entry| {
                entry
                    .channel
                    .as_ref()
                    .is_some_and(|c| c.as_str() == "com.pathweft.app.check")
            })
            .map(|entry| {
                (
                    entry.message_id(),
                    CheckEntryInfo {
                        state: entry.state,
                        attempts: entry.attempts,
                        last_error: entry.last_error,
                        expires_at_ms: entry.expires_at_ms,
                        left: entry.check_left,
                        confirmed_ms: entry.check_confirmed_ms.or(entry
                            .finished_at_ms
                            .filter(|_| entry.state == DeliveryState::Delivered)),
                        last_attempt_ms: entry.last_attempt_ms,
                    },
                )
            })
            .collect()
    }

    pub fn app_list(&self, channel: &AppChannel, contacts: &[NodeId]) -> Value {
        let entries: Vec<_> = self
            .document
            .entries
            .iter()
            .filter(|e| {
                e.kind == EntryKind::Message
                    && e.channel.as_ref() == Some(channel)
                    && contacts.contains(&e.packet.destination)
            })
            .map(Entry::app_summary)
            .collect();
        json!({"entries": entries})
    }

    pub fn summary(&self) -> Value {
        json!({"entries":self.document.entries.len(),"storage_error":self.failed,
            "queued":self.document.entries.iter().filter(|e|e.state==DeliveryState::Queued).count(),
            "in_flight":self.document.entries.iter().filter(|e|e.state==DeliveryState::InFlight).count(),
            "unconfirmed":self.document.entries.iter().filter(|e|e.state==DeliveryState::Unconfirmed).count(),
            "delivered":self.document.entries.iter().filter(|e|e.state==DeliveryState::Delivered).count()})
    }

    pub fn enqueue(&mut self, packet: Envelope, ttl_ms: u64, now: u64) -> Result<Value> {
        // Two texts written in the same few milliseconds must not show mixed up on the
        // sender's screen: this entry is stamped after the newest one for the same
        // contact (third review, item 1).
        let base = created_base(now, self.newest_created(packet.destination));
        self.enqueue_entry(packet, ttl_ms, base, None, None, EntryKind::Message, None)
    }

    /// The newest `created_at_ms` among the entries for `destination`, if any.
    fn newest_created(&self, destination: NodeId) -> Option<u64> {
        self.document
            .entries
            .iter()
            .filter(|entry| entry.packet.destination == destination)
            .map(|entry| entry.created_at_ms)
            .max()
    }

    /// How many more group copies may be queued for `recipient` now: the per-peer live limit, and
    /// never into the last `reserve_free` slots of the shared outbox. The reserve is the one the
    /// forward-secrecy hellos use, so group copies cannot crowd out the owner's own messages.
    pub fn group_room(&self, recipient: NodeId, now: u64, reserve_free: usize) -> usize {
        let live = self
            .document
            .entries
            .iter()
            .filter(|entry| {
                entry.kind == EntryKind::GroupLog
                    && entry.packet.destination == recipient
                    && !entry.is_done(now)
                    && now < entry.expires_at_ms
            })
            .count();
        GROUP_LIVE_PER_PEER
            .saturating_sub(live)
            .min(self.free_slots().saturating_sub(reserve_free))
    }

    pub fn enqueue_contact_mailbox(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        inner: Option<&Payload>,
        now: u64,
        reserve: usize,
    ) -> Result<()> {
        ensure!(self.free_slots() > reserve, "contact mailbox outbox full");
        let inner = inner
            .map(|payload| storage::seal_inner(owner, STORE_KIND, packet.id, payload))
            .transpose()?;
        self.enqueue_entry(
            packet,
            MAX_TTL_MS,
            now,
            None,
            inner,
            EntryKind::ContactMailbox,
            None,
        )?;
        Ok(())
    }

    pub fn contact_mailbox_entry(&self, contact: NodeId) -> Option<&Entry> {
        self.document.entries.iter().find(|entry| {
            entry.kind == EntryKind::ContactMailbox && entry.packet.destination == contact
        })
    }

    pub fn remove_contact_mailbox(&mut self, contact: NodeId) -> Result<()> {
        if self.contact_mailbox_entry(contact).is_none() {
            return Ok(());
        }
        let mut next = self.document.clone();
        next.entries.retain(|entry| {
            entry.kind != EntryKind::ContactMailbox || entry.packet.destination != contact
        });
        self.commit(next)
    }

    /// Queue a signed, sealed group-scoped copy for a group-only peer (E-7 part 2c, step 3). It
    /// takes a place under the same per-peer and reserve rules as a pinned contact's group copy.
    /// The row names its group, so it is retried only over a proven direct link, and a personal
    /// receipt never confirms it.
    pub fn enqueue_scoped_group(
        &mut self,
        packet: Envelope,
        group: NodeId,
        now: u64,
        reserve_free: usize,
    ) -> Result<Value> {
        ensure!(
            self.group_room(packet.destination, now, reserve_free) > 0,
            "group outbox full"
        );
        let (summary, _) = self.enqueue_entry_with_channel(
            packet,
            MAX_TTL_MS,
            now,
            None,
            None,
            EntryKind::GroupLog,
            None,
            None,
            Some(group),
            false,
            false,
        )?;
        Ok(summary)
    }

    #[cfg(test)]
    pub fn enqueue_group(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        inner: Option<&Payload>,
        now: u64,
        reserve_free: usize,
    ) -> Result<Value> {
        self.enqueue_group_copy(owner, packet, inner, now, reserve_free, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_group_copy(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        inner: Option<&Payload>,
        now: u64,
        reserve_free: usize,
        removal_notice: bool,
        removal_answer: bool,
    ) -> Result<Value> {
        ensure!(
            self.group_room(packet.destination, now, reserve_free) > 0,
            "group outbox full"
        );
        let inner = inner
            .map(|payload| storage::seal_inner(owner, STORE_KIND, packet.id, payload))
            .transpose()?;
        let (summary, _) = self.enqueue_entry_with_channel(
            packet,
            MAX_TTL_MS,
            now,
            None,
            inner,
            EntryKind::GroupLog,
            None,
            None,
            None,
            removal_notice,
            removal_answer,
        )?;
        Ok(summary)
    }

    pub fn removal_notices(&self) -> Vec<Entry> {
        self.document
            .entries
            .iter()
            .filter(|entry| entry.removal_notice && entry.is_waiting())
            .cloned()
            .collect()
    }

    pub fn cancel_removal(&mut self, envelope: Uuid) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|entry| entry.removal_notice && entry.packet.id == envelope && entry.is_waiting())
        {
            entry.state = DeliveryState::Cancelled;
            self.commit(next)?;
        }
        Ok(())
    }

    /// Is the group copy with envelope `id` still waiting or on its way, that is, in the outbox
    /// and neither finished nor past its lifetime?
    pub fn group_copy_live(&self, id: Uuid, now: u64) -> bool {
        self.document.entries.iter().any(|entry| {
            entry.kind == EntryKind::GroupLog
                && entry.packet.id == id
                && !entry.is_done(now)
                && now < entry.expires_at_ms
        })
    }

    /// Remove group copies that are done: delivered, expired, cancelled, or unconfirmed past their
    /// lifetime. Their signed events already live in the group log, so the entry has nothing left
    /// to keep.
    ///
    /// The owner confirmed on 5 December 2026 (D-23) that finished group copies disappear without
    /// being cleared by hand. Returns how many entries were removed.
    pub fn sweep_group_entries(&mut self, now: u64) -> Result<usize> {
        let due = |e: &Entry| e.kind == EntryKind::GroupLog && e.is_done(now);
        if !self.document.entries.iter().any(due) {
            return Ok(0);
        }
        let mut next = self.document.clone();
        let before = next.entries.len();
        next.entries.retain(|e| !due(e));
        let removed = before - next.entries.len();
        self.commit(next)?;
        Ok(removed)
    }

    /// Queue an app message, returning `(owner_summary, app_summary)`.
    pub fn enqueue_app(
        &mut self,
        packet: Envelope,
        channel: AppChannel,
        ttl_ms: u64,
        now: u64,
    ) -> Result<(Value, Value)> {
        self.enqueue_entry_with_channel(
            packet,
            ttl_ms,
            now,
            None,
            None,
            EntryKind::Message,
            None,
            Some(channel),
            None,
            false,
            false,
        )
    }

    /// Queue an app message and keep `payload` sealed at rest next to it, returning
    /// `(owner_summary, app_summary)`.
    pub fn enqueue_app_inner(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        payload: &Payload,
        channel: AppChannel,
        ttl_ms: u64,
        now: u64,
    ) -> Result<(Value, Value)> {
        ensure!(owner.id() == self.document.owner, "outbox owner mismatch");
        let inner = storage::seal_inner(owner, STORE_KIND, packet.id, payload)?;
        self.enqueue_entry_with_channel(
            packet,
            ttl_ms,
            now,
            None,
            Some(inner),
            EntryKind::Message,
            None,
            Some(channel),
            None,
            false,
            false,
        )
    }

    /// Queue `packet` and keep `payload` (the message it carries) sealed at rest next to it.
    pub fn enqueue_inner(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        payload: &Payload,
        ttl_ms: u64,
        now: u64,
        deposit: Option<Deposit>,
    ) -> Result<Value> {
        let message_id = packet.id;
        self.enqueue_inner_as(owner, packet, message_id, payload, ttl_ms, now, deposit)
    }

    /// [`Outbox::enqueue_inner`] for a message whose id (the INNER id) differs from the id of the
    /// envelope that carries it. Nothing in slice 4a part 1 queues such an entry outside tests;
    /// the re-encryption of part 2 does.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_inner_as(
        &mut self,
        owner: &Identity,
        packet: Envelope,
        message_id: Uuid,
        payload: &Payload,
        ttl_ms: u64,
        now: u64,
        deposit: Option<Deposit>,
    ) -> Result<Value> {
        ensure!(owner.id() == self.document.owner, "outbox owner mismatch");
        let inner = storage::seal_inner(owner, STORE_KIND, message_id, payload)?;
        let different = (message_id != packet.id).then_some(message_id);
        self.enqueue_entry(
            packet,
            ttl_ms,
            now,
            deposit,
            Some(inner),
            EntryKind::Message,
            different,
        )
    }

    /// Queue every part of one split text in a single save of the outbox file: either all parts
    /// are in the file or none is, so a crash cannot leave a lone part saved. Each item is a
    /// prepared envelope and, for a `Secure` envelope, the payload it carries kept sealed at
    /// rest (as `enqueue_inner` does; a plain envelope carries `None`, as `enqueue` does).
    /// `deposits` holds the mailbox copy per part, `None` where there is none. Entries keep
    /// the order of `items`, so the parts leave in the order they were written.
    pub fn enqueue_parts(
        &mut self,
        owner: &Identity,
        items: Vec<(Envelope, Option<Payload>)>,
        ttl_ms: u64,
        now: u64,
        deposits: Vec<Option<Deposit>>,
    ) -> Result<Vec<Value>> {
        ensure!(owner.id() == self.document.owner, "outbox owner mismatch");
        ensure!(
            (MIN_TTL_MS..=MAX_WAIT_MS).contains(&ttl_ms),
            "ttl_ms must be {MIN_TTL_MS}..{MAX_WAIT_MS}"
        );
        ensure!(
            !items.is_empty() && items.len() == deposits.len(),
            "the parts and their mailbox copies do not match"
        );
        ensure!(
            self.document.entries.len() + items.len() <= CAPACITY,
            "outbox full; forget terminal entries first"
        );
        let mut entries = Vec::with_capacity(items.len());
        let mut summaries = Vec::with_capacity(items.len());
        // After the newest entry for this contact, so a text written a few milliseconds
        // after the previous one can never be stamped before it (third review, item 1);
        // then one millisecond apart per part, in order: the parts keep their written
        // order on the sender's screen by time alone, with no new field in the file
        // (second review N2).
        let base = created_base(now, self.newest_created(items[0].0.destination));
        for (index, ((packet, payload), deposit)) in items.into_iter().zip(deposits).enumerate() {
            let inner = payload
                .map(|payload| storage::seal_inner(owner, STORE_KIND, packet.id, &payload))
                .transpose()?;
            let entry = new_entry(
                packet,
                ttl_ms,
                base.saturating_add(index as u64),
                deposit,
                inner,
                EntryKind::Message,
                None,
                None,
                None,
                false,
                false,
            )?;
            summaries.push(entry.summary());
            entries.push(entry);
        }
        let mut next = self.document.clone();
        next.entries.extend(entries);
        self.commit(next)?;
        Ok(summaries)
    }

    /// The room check for every part of a split text at once, before anything is encrypted:
    /// a free place per part, room in the file for all of them together (`extra_bytes` is their
    /// worst-case total), and the per-contact waiting limit counting every part. One refusal
    /// means no part is saved.
    pub fn check_room_parts(
        &self,
        ttl_ms: u64,
        extra_bytes: usize,
        contact: NodeId,
        now: u64,
        parts: usize,
    ) -> Result<()> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        ensure!(
            (MIN_TTL_MS..=MAX_WAIT_MS).contains(&ttl_ms),
            "ttl_ms must be {MIN_TTL_MS}..{MAX_WAIT_MS}"
        );
        let free = CAPACITY.saturating_sub(self.document.entries.len());
        ensure!(
            free >= parts,
            "outbox full; this message goes as {parts} parts and only {free} places are free"
        );
        ensure!(
            serde_json::to_vec(&self.document)?.len() + extra_bytes <= MAX_FILE_BYTES,
            "outbox exceeds size limit; this message goes as {parts} parts"
        );
        let waiting = self.waiting_texts(now).get(&contact).copied().unwrap_or(0);
        ensure!(
            waiting + parts <= WAITING_PER_CONTACT,
            "{waiting} messages already wait for this contact and this one goes as {parts} parts; \
             at most {WAITING_PER_CONTACT} may wait. Send more when some of them have arrived."
        );
        Ok(())
    }

    /// The saved payload of an entry that carries one; `None` for an ordinary entry, which keeps
    /// only the sealed original. Fails on an unknown ID, a modified blob or another identity.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn read_inner(&self, id: Uuid, owner: &Identity) -> Result<Option<Payload>> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before reading saved messages"
        );
        ensure!(owner.id() == self.document.owner, "outbox owner mismatch");
        let entry = self
            .document
            .entries
            .iter()
            .find(|e| e.names(id))
            .context("unknown outbox message")?;
        entry
            .inner
            .as_deref()
            .map(|inner| storage::open_inner(owner, STORE_KIND, entry.message_id(), inner))
            .transpose()
    }

    /// The checks `enqueue_entry` would fail on, done early and without changing anything: the
    /// lifetime, a free slot and (when `extra_bytes` is given) room in the state file for one more
    /// entry that big. A `Secure` send calls this BEFORE it advances the ratchet, so a message
    /// number is not lost to a refusal that could have been foreseen.
    ///
    /// For an app (`app` is its channel) it also checks the D-16 caps, so an app that is over a
    /// cap is refused before anything is encrypted.
    pub fn check_room(
        &self,
        ttl_ms: u64,
        extra_bytes: Option<usize>,
        app: Option<&AppChannel>,
    ) -> Result<()> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        ensure!(
            (MIN_TTL_MS..=MAX_WAIT_MS).contains(&ttl_ms),
            "ttl_ms must be {MIN_TTL_MS}..{MAX_WAIT_MS}"
        );
        ensure!(
            self.document.entries.len() < CAPACITY,
            "outbox full; forget terminal entries first"
        );
        if let Some(channel) = app {
            self.check_app_caps(channel)?;
        }
        if let Some(extra) = extra_bytes {
            ensure!(
                serde_json::to_vec(&self.document)?.len() + extra <= MAX_FILE_BYTES,
                "outbox exceeds size limit"
            );
        }
        Ok(())
    }

    /// D-16: refuse a new entry for `channel` when that app already holds its per-channel
    /// cap (`app_outbox_cap`: 8, or 16 for the delivery-check channel) or all apps together
    /// hold `APP_OUTBOX_ALL_APPS`. Every app entry counts, in any state, because a finished
    /// entry still takes its place. Owner entries are not counted.
    fn check_app_caps(&self, channel: &AppChannel) -> Result<()> {
        let all = self
            .document
            .entries
            .iter()
            .filter(|e| e.channel.is_some())
            .count();
        let own = self
            .document
            .entries
            .iter()
            .filter(|e| e.channel.as_ref() == Some(channel))
            .count();
        let cap = app_outbox_cap(channel);
        ensure!(
            own < cap,
            "this app already has {cap} saved sends in the outbox, the most one app may \
             hold; forget finished ones (outbox_forget) or wait until they are removed 24 hours after they finish"
        );
        ensure!(all < APP_OUTBOX_ALL_APPS, AppsFull);
        Ok(())
    }

    /// How many messages of the person wait for each contact.
    /// A text to this contact that has not been tried yet, or is being written now.
    pub(crate) fn text_leaving(&self, contact: NodeId) -> bool {
        self.document.entries.iter().any(|entry| {
            entry.packet.destination == contact
                && entry.is_own_text()
                && (entry.state == DeliveryState::InFlight
                    || (entry.attempts == 0 && entry.is_waiting()))
        })
    }

    pub fn waiting_texts(&self, now: u64) -> HashMap<NodeId, usize> {
        let mut waiting = HashMap::new();
        for entry in &self.document.entries {
            if entry.is_own_text() && entry.is_live(now) {
                *waiting.entry(entry.packet.destination).or_default() += 1;
            }
        }
        waiting
    }

    /// D-54: refuse one more message of the person while `WAITING_PER_CONTACT` wait for `contact`.
    pub fn check_waiting(&self, contact: NodeId, now: u64) -> Result<()> {
        let waiting = self.waiting_texts(now).get(&contact).copied();
        ensure!(
            waiting.unwrap_or(0) < WAITING_PER_CONTACT,
            "{WAITING_PER_CONTACT} messages already wait for this contact, the most that may. \
             Send more when some of them have arrived."
        );
        Ok(())
    }

    pub fn enqueue_mailbox(
        &mut self,
        packet: Envelope,
        ttl_ms: u64,
        now: u64,
        deposit: Deposit,
    ) -> Result<Value> {
        self.enqueue_entry(
            packet,
            ttl_ms,
            now,
            Some(deposit),
            None,
            EntryKind::Message,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_entry(
        &mut self,
        packet: Envelope,
        ttl_ms: u64,
        now: u64,
        mailbox: Option<Deposit>,
        inner: Option<Vec<u8>>,
        kind: EntryKind,
        message_id: Option<Uuid>,
    ) -> Result<Value> {
        let (summary, _) = self.enqueue_entry_with_channel(
            packet, ttl_ms, now, mailbox, inner, kind, message_id, None, None, false, false,
        )?;
        Ok(summary)
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_entry_with_channel(
        &mut self,
        packet: Envelope,
        ttl_ms: u64,
        now: u64,
        mailbox: Option<Deposit>,
        inner: Option<Vec<u8>>,
        kind: EntryKind,
        message_id: Option<Uuid>,
        channel: Option<AppChannel>,
        group_scope: Option<NodeId>,
        removal_notice: bool,
        removal_answer: bool,
    ) -> Result<(Value, Value)> {
        let max_ttl = if kind == EntryKind::Message {
            MAX_WAIT_MS
        } else {
            MAX_TTL_MS
        };
        ensure!(
            (MIN_TTL_MS..=max_ttl).contains(&ttl_ms),
            "ttl_ms must be {MIN_TTL_MS}..{max_ttl}"
        );
        ensure!(
            self.document.entries.len() < CAPACITY,
            "outbox full; forget terminal entries first"
        );
        if let Some(channel) = &channel {
            self.check_app_caps(channel)?;
        }
        let entry = new_entry(
            packet,
            ttl_ms,
            now,
            mailbox,
            inner,
            kind,
            message_id,
            channel,
            group_scope,
            removal_notice,
            removal_answer,
        )?;
        let summary = entry.summary();
        let app_summary = entry.app_summary();
        let mut next = self.document.clone();
        next.entries.push(entry);
        self.commit(next)?;
        Ok((summary, app_summary))
    }

    /// Queue a forward-secrecy hello. Like a message it is delivered, receipted and recovered by
    /// the ordinary outbox rules, but it is marked `kind: hello` so listings can tell it apart.
    /// `reserve_free` slots must remain free afterwards, so hellos can never fill the outbox.
    pub fn enqueue_hello(
        &mut self,
        packet: Envelope,
        ttl_ms: u64,
        now: u64,
        reserve_free: usize,
    ) -> Result<Value> {
        ensure!(
            self.document.entries.len() + 1 + reserve_free <= CAPACITY,
            "not enough free outbox slots for a hello"
        );
        self.enqueue_entry(packet, ttl_ms, now, None, None, EntryKind::Hello, None)
    }

    /// Hello entries as `(envelope id, recipient, state, live)` for the hello driver.
    pub fn hello_entries(&self, now: u64) -> Vec<HelloEntry> {
        self.document
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Hello)
            .map(|e| HelloEntry {
                id: e.packet.id,
                recipient: e.packet.destination,
                delivered: e.state == DeliveryState::Delivered,
                live: e.is_live(now),
                created_at_ms: e.created_at_ms,
            })
            .collect()
    }

    /// Inspect the offer itself: a crash can leave a queued Hello without an envelope
    /// id in the session file, so absence from that file's envelope list proves nothing.
    pub fn hello_packet(&self, id: Uuid) -> Option<&Envelope> {
        self.document
            .entries
            .iter()
            .find(|entry| entry.kind == EntryKind::Hello && entry.packet.id == id)
            .map(|entry| &entry.packet)
    }

    /// Queue a `SessionReset`. Like a hello it is delivered, receipted and recovered by the
    /// ordinary rules but marked `kind: reset`; `reserve_free` slots must remain free afterwards.
    pub fn enqueue_reset(
        &mut self,
        packet: Envelope,
        ttl_ms: u64,
        now: u64,
        reserve_free: usize,
    ) -> Result<Value> {
        ensure!(
            self.document.entries.len() + 1 + reserve_free <= CAPACITY,
            "not enough free outbox slots for a reset"
        );
        self.enqueue_entry(packet, ttl_ms, now, None, None, EntryKind::Reset, None)
    }

    /// Reset entries (same shape as hello entries) for the driver and the cap.
    pub fn reset_entries(&self, now: u64) -> Vec<HelloEntry> {
        self.document
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Reset)
            .map(|e| HelloEntry {
                id: e.packet.id,
                recipient: e.packet.destination,
                delivered: e.state == DeliveryState::Delivered,
                live: e.is_live(now),
                created_at_ms: e.created_at_ms,
            })
            .collect()
    }

    /// Remove every reset entry (startup with the switch off: a node with the switch off never
    /// sends a reset, even one queued before the switch was turned off).
    pub fn drop_resets(&mut self) -> Result<usize> {
        let mut next = self.document.clone();
        let before = next.entries.len();
        next.entries.retain(|e| e.kind != EntryKind::Reset);
        let dropped = before - next.entries.len();
        if dropped > 0 {
            self.commit(next)?;
        }
        Ok(dropped)
    }

    /// The `message` entries to `recipient` that keep a sealed inner payload and may still be
    /// delivered (queued, in flight, or unconfirmed and not expired), oldest first: in the order
    /// of the file, which is the order of writing (E-71; the creation time can be the same for
    /// two of them, and the envelope id is random).
    pub fn secure_entries(&self, recipient: NodeId, now: u64) -> Vec<SecureEntry> {
        self.document
            .entries
            .iter()
            .filter(|e| {
                e.kind.carries_message()
                    && e.inner.is_some()
                    && e.group_scope.is_none()
                    && e.packet.destination == recipient
                    && e.is_live(now)
                    && now < e.expires_at_ms
            })
            .map(|e| SecureEntry {
                packet: e.packet.clone(),
                message_id: e.message_id(),
                deposit: e.mailbox.as_ref().map(|d| (d.relay, d.label)),
                accepted_automatic_deposit: e.accepted_automatic_deposit(),
            })
            .collect()
    }

    /// Replace the sealed packet of a re-encrypted entry (found by its current envelope id) with a
    /// new envelope of the same message: the entry keeps its identity (its message id, creation and
    /// expiry), turns into a fresh transmission (`queued`, no attempts, no recovery counters, the
    /// stored `Secure` receipt query dropped because it was minted on the dead session; with
    /// `keep_attempts` the attempt count stays) and, if it
    /// had a mailbox deposit, gets `deposit` (a new copy of the new envelope, not yet deposited).
    /// An entry whose automatic drop-off the relay accepted gets no copy (`deposit` must be `None`):
    /// it loses its deposit record, keeps `drop_off_ms` and is sent directly only. Returns false when the entry is gone, finished or already carries another envelope.
    pub fn replace_envelope(
        &mut self,
        old_envelope: Uuid,
        packet: Envelope,
        deposit: Option<Deposit>,
        now: u64,
        keep_attempts: bool,
    ) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.packet.id == old_envelope
                && e.kind.carries_message()
                && e.inner.is_some()
                && e.is_live(now)
                && now < e.expires_at_ms
        }) else {
            return Ok(false);
        };
        ensure!(
            packet.destination == entry.packet.destination
                && packet.source == entry.packet.source
                && packet.remaining_hops == entry.packet.remaining_hops,
            "a re-encrypted entry keeps its recipient and hop budget"
        );
        // An automatic drop-off the relay already accepted is never repeated (D-18 review): the new
        // envelope is sent directly only, so it carries no copy. `drop_off_ms` stays, which keeps
        // the fallback and the next drop-off away from the entry.
        let accepted = entry.accepted_automatic_deposit();
        if accepted {
            if deposit.is_some() {
                // The relay accepted the copy after the caller read the entry: leave it for the
                // next pass, which sees the acceptance.
                return Ok(false);
            }
        } else if entry.mailbox.is_some() != deposit.is_some() {
            // The node attached a mailbox deposit (automatic drop-off) after the caller read the
            // entry: leave it for the next pass, which sees the deposit.
            return Ok(false);
        }
        let message_id = entry.message_id();
        entry.message_id = (message_id != packet.id).then_some(message_id);
        entry.packet = packet;
        entry.mailbox = deposit;
        entry.state = DeliveryState::Queued;
        // `keep_attempts`: the session is the same and the text is only sealed again, so the
        // direct tries made so far still count towards the mailbox drop-off.
        if !keep_attempts {
            entry.attempts = 0;
            entry.last_attempt_ms = None;
        }
        entry.next_attempt_ms = now;
        entry.last_error = None;
        entry.receipt_queries = 0;
        entry.last_query_error = None;
        entry.redeliveries = 0;
        entry.last_redelivery_error = None;
        entry.query = None;
        entry.control_resend_started_ms = None;
        self.commit(next)?;
        Ok(true)
    }

    /// Attach a mailbox deposit to a waiting message that cannot be delivered directly (automatic
    /// drop-off, E-16 follow-up). The entry keeps its identity and lifetime; the worker deposits the
    /// copy at once and then follows the ordinary mailbox rules (receipt by query, `unconfirmed`
    /// and so on). Returns false, changing nothing, when the entry is gone, was re-encrypted, has a
    /// deposit already or no longer counts as given up.
    pub fn attach_deposit(&mut self, envelope: Uuid, deposit: Deposit, now: u64) -> Result<bool> {
        let tries = self.give_up_tries;
        let mut next = self.document.clone();
        let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == envelope && e.direct_gave_up(now, tries))
        else {
            return Ok(false);
        };
        entry.mailbox = Some(deposit);
        entry.drop_off_ms = Some(now);
        entry.next_attempt_ms = now;
        self.commit(next)?;
        Ok(true)
    }

    /// Give up the deposits the node attached by itself that the relay has not accepted within
    /// `DROP_OFF_FALLBACK_MS` (D-18): the deposit is removed and the entry carries on with direct
    /// delivery until its lifetime ends. The entry keeps its state and counters and its
    /// `drop_off_ms`, so it is never dropped off again. The same wall clock as the entry's expiry is
    /// used, with no extra check for a clock that is not set. A deposit the relay accepted (stored
    /// or retired) is kept. Returns the message id and recipient of each entry changed.
    pub fn abandon_stale_deposits(&mut self, now: u64) -> Result<Vec<(Uuid, NodeId)>> {
        let wait = self.drop_off_fallback_ms;
        let mut next = self.document.clone();
        let mut changed = Vec::new();
        for entry in &mut next.entries {
            let stale = entry
                .drop_off_ms
                .is_some_and(|at| now >= at.saturating_add(wait))
                && entry.mailbox.as_ref().is_some_and(|d| d.result.is_none())
                && now < entry.expires_at_ms
                && matches!(
                    entry.state,
                    DeliveryState::Queued | DeliveryState::Unconfirmed
                );
            if stale {
                entry.mailbox = None;
                entry.next_attempt_ms = now;
                changed.push((entry.message_id(), entry.packet.destination));
            }
        }
        if !changed.is_empty() {
            self.commit(next)?;
        }
        Ok(changed)
    }

    pub fn abandon_changed_deposit(&mut self, id: Uuid, now: u64) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next.entries.iter_mut().find(|entry| {
            entry.packet.id == id
                && entry.drop_off_ms.is_some()
                && entry.is_waiting()
                && entry
                    .mailbox
                    .as_ref()
                    .is_some_and(|deposit| deposit.result.is_none())
        }) {
            entry.mailbox = None;
            entry.state = DeliveryState::Queued;
            entry.next_attempt_ms = now;
            self.commit(next)?;
        }
        Ok(())
    }

    /// Cancel every waiting message (queued, in flight or unconfirmed) to `contact`, owner and app
    /// alike, as revoking an app does for its entries (D-18, blocking). They finish as `cancelled`;
    /// an app entry is removed 24 hours later by the cleanup. A message already written may still
    /// arrive, and a receipt that comes later changes nothing. Unblocking does not bring them back.
    /// Forward-secrecy hello and reset entries are not messages and are left to their driver.
    /// Returns how many entries were cancelled.
    pub fn cancel_waiting_for_contact(&mut self, contact: NodeId, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.packet.destination == contact
                && entry.kind.carries_message()
                && entry.is_waiting()
            {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    /// Test only: cancel every waiting pinned-contact group control row (the copies of a group
    /// that a test handed to its members by hand).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn cancel_group_logs_for_test(&mut self, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.is_contact_group_control() && entry.is_waiting() {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    /// The owner deleted `contact` (D-62): cancel everything still waiting for them, of every kind
    /// (an app's messages, hellos, resets and mailbox updates too), as a block cancels their
    /// messages. The group's membership copies and group-only rows stay: the contact stays a
    /// member, and the group sends to its members on their own path. A message already written
    /// may still arrive. Returns how many entries were cancelled.
    pub fn cancel_all_for_contact(&mut self, contact: NodeId, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.packet.destination == contact
                && entry.kind != EntryKind::GroupLog
                && entry.group_scope.is_none()
                && entry.is_waiting()
            {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    /// Cancel every unfinished row of one group scope for one peer (E-7 part 2c, step 3). Called
    /// when the peer's authorisation in that group ends, so a later restart or unblock cannot send
    /// it. Rows of another scope for the same peer, and the peer's ordinary rows, stay.
    pub fn cancel_scope(&mut self, peer: NodeId, group: NodeId, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.group_scope == Some(group)
                && entry.packet.destination == peer
                && entry.is_waiting()
            {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    /// The (peer, group) pairs that have an unfinished scoped row, for the authorisation sweep.
    pub fn scoped_pairs(&self) -> Vec<(NodeId, NodeId)> {
        let mut pairs: Vec<(NodeId, NodeId)> = self
            .document
            .entries
            .iter()
            .filter(|entry| entry.is_waiting())
            .filter_map(|entry| Some((entry.packet.destination, entry.group_scope?)))
            .collect();
        pairs.sort();
        pairs.dedup();
        pairs
    }

    /// A receipt from `source` inside `group` finishes the scoped row it names. A personal
    /// receipt or a receipt of another scope never does (see `confirm_at`).
    pub fn confirm_scoped(
        &mut self,
        id: Uuid,
        source: NodeId,
        group: NodeId,
        receipt_id: Uuid,
        now: u64,
    ) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.names(id)
                && e.packet.destination == source
                && e.group_scope == Some(group)
                && e.is_waiting()
        }) else {
            return Ok(false);
        };
        entry.confirmed(receipt_id, now);
        // testing telemetry (D-118)
        let dm_tel = (entry.kind == EntryKind::Message
            && entry.group_scope.is_none()
            && entry
                .channel
                .as_ref()
                .is_none_or(|c| c.as_str() != crate::node::check::CHECK_CHANNEL))
        .then(|| {
            (
                entry.left.map(|l| l.over),
                (entry.created_at_ms > 0).then(|| now.saturating_sub(entry.created_at_ms)),
            )
        });
        self.commit(next)?;
        if let (Some(telemetry), Some((over, latency))) = (&self.telemetry, dm_tel) {
            telemetry.record_dm_delivered(over, latency);
        }
        Ok(true)
    }

    /// Finish an entry whose re-encryption cannot be carried out (its new mailbox copy no longer
    /// fits): `expired` with `last_error: reencryption_failed`, never sent again.
    pub fn fail_reencryption(&mut self, envelope: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == envelope && e.kind.carries_message() && e.is_live(now))
        else {
            return Ok(false);
        };
        entry.state = DeliveryState::Expired;
        entry.note_finished(now);
        entry.last_error = Some(Failure::ReencryptionFailed);
        self.commit(next)?;
        Ok(true)
    }

    /// Drop the stored `Secure` receipt query of an entry (it was minted on a session that no
    /// longer exists): the next recovery pass mints a fresh one.
    pub fn clear_query(&mut self, id: Uuid) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| e.names(id)) else {
            return Ok(false);
        };
        if entry.query.is_none() {
            return Ok(false);
        }
        entry.query = None;
        self.commit(next)?;
        Ok(true)
    }

    /// Remove a Hello entry that is still live (queued, in flight or unconfirmed) to make room
    /// for another contact's first Hello. A Hello is idempotent, so dropping it is harmless: its
    /// key stays unacknowledged and is queued again later by the normal rule. Never removes a
    /// message, a finished entry or an unknown id (returns false). The outbox worker tolerates a
    /// vanished entry on every path (see `attempt` and the `Ok(false)` returns of the others).
    pub fn preempt_hello(&mut self, id: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(index) = next
            .entries
            .iter()
            .position(|e| e.packet.id == id && e.kind == EntryKind::Hello && e.is_live(now))
        else {
            return Ok(false);
        };
        next.entries.remove(index);
        self.commit(next)?;
        Ok(true)
    }

    /// Remove every hello entry. Used at startup when forward secrecy is off: a node with the
    /// switch off never sends a Hello, even one queued before the switch was turned off.
    pub fn drop_hellos(&mut self) -> Result<usize> {
        let mut next = self.document.clone();
        let before = next.entries.len();
        next.entries.retain(|e| e.kind != EntryKind::Hello);
        let dropped = before - next.entries.len();
        if dropped > 0 {
            self.commit(next)?;
        }
        Ok(dropped)
    }

    pub fn free_slots(&self) -> usize {
        CAPACITY.saturating_sub(self.document.entries.len())
    }

    /// Persist the attempted transmission before the worker contacts the relay.
    pub fn begin_mailbox_attempt(&mut self, id: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|entry| {
            entry.packet.id == id
                && matches!(
                    entry.state,
                    DeliveryState::Queued | DeliveryState::Unconfirmed
                )
                && entry
                    .mailbox
                    .as_ref()
                    .is_some_and(|deposit| deposit.result.is_none())
                && now < entry.expires_at_ms
        }) else {
            return Ok(false);
        };
        entry.attempts = entry.attempts.saturating_add(1);
        entry.last_attempt_ms = Some(now);
        entry.next_attempt_ms = now.saturating_add(retry_pause_ms(entry.attempts));
        entry.state = DeliveryState::InFlight;
        entry.last_error = None;
        self.commit(next)?;
        Ok(true)
    }

    /// True while the entry named by `id` is still being deposited: in flight with a deposit that
    /// has no result yet. A cancelled, expired, forgotten or already deposited entry is not.
    pub fn deposit_still_wanted(&self, id: Uuid) -> bool {
        self.document.entries.iter().any(|entry| {
            entry.packet.id == id
                && entry.state == DeliveryState::InFlight
                && entry
                    .mailbox
                    .as_ref()
                    .is_some_and(|deposit| deposit.result.is_none())
        })
    }

    #[cfg(test)]
    pub fn finish_mailbox_attempt(
        &mut self,
        id: Uuid,
        result: Option<DepositResult>,
    ) -> Result<()> {
        self.finish_mailbox_attempt_moving(id, result).map(|_| ())
    }

    pub(crate) fn finish_mailbox_attempt_moving(
        &mut self,
        id: Uuid,
        result: Option<DepositResult>,
    ) -> Result<Option<LeftMove>> {
        let mut next = self.document.clone();
        let mut left_move = None;
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|entry| entry.packet.id == id && entry.state == DeliveryState::InFlight)
        {
            let deposit = entry
                .mailbox
                .as_mut()
                .context("outbox entry has no mailbox deposit")?;
            entry.state = DeliveryState::Unconfirmed;
            match result {
                Some(DepositResult::Full) => entry.last_error = Some(Failure::MailboxFull),
                None => entry.last_error = Some(Failure::MailboxUnavailable),
                Some(accepted) => {
                    deposit.result = Some(accepted);
                    // D-56: the relay holds the copy, so the text has left this device.
                    let at_ms = entry.last_attempt_ms.unwrap_or_default();
                    left_move = entry
                        .leaves(Some(Left {
                            at_ms,
                            over: Over::Mailbox,
                            hops: None,
                        }))
                        .map(|class| LeftMove {
                            message_id: entry.message_id(),
                            contact: entry.packet.destination,
                            class,
                        });
                }
            }
            self.commit(next)?;
        }
        Ok(left_move)
    }

    /// E-71: the texts to one contact leave in the order in which they were written, which is
    /// their order in the outbox (an entry is only ever added at the end). Their own pauses would
    /// let a newer text overtake an older one: one whose try found no path, or one that waits out a
    /// longer pause. And a lost text that is sent again arrives after the texts that went out
    /// meanwhile. So, per contact and app channel (the person's texts have none):
    ///
    /// - only the oldest direct text that has not left yet may go (`First`); the newer ones wait
    ///   (`Behind`);
    /// - the oldest is due as soon as any of them is due, so a text that is due takes the older
    ///   ones along instead of waiting for their pauses. Such a try does not count for the oldest
    ///   one, and a failed one counts for the newer ones that were due ([`Outbox::attempt`]), so
    ///   every text counts the tries and pauses it would count alone and nothing is tried again
    ///   at once;
    /// - while an older text whose delivery is uncertain (`unconfirmed`, no redelivery tried yet)
    ///   waits for its receipt query and its next redelivery attempt, the newer ones wait too
    ///   (`Held`). A text in flight holds nothing, so normal sending never waits for a receipt.
    ///
    /// The newer texts still go to the contact's mailbox at their own times when they cannot be
    /// delivered directly ([`Outbox::given_up_behind`]). Texts with a mailbox deposit, group
    /// copies, hellos and other control entries keep their own schedule: they take another way or
    /// carry no text.
    fn turns(&self, now: u64) -> Vec<Turn> {
        self.turns_with(now, &|_| false)
    }

    fn turns_with(&self, now: u64, hold_queued: &dyn Fn(&Entry) -> bool) -> Vec<Turn> {
        let entries = &self.document.entries;
        let mut turns = vec![Turn::Own; entries.len()];
        // Per queue: the index of its first waiting text, and whether an older text is uncertain.
        let mut queues = HashMap::<_, (Option<usize>, bool)>::new();
        for (index, entry) in entries.iter().enumerate() {
            if !entry.is_direct_text() || now >= entry.expires_at_ms {
                continue;
            }
            let (first, uncertain) = queues.entry(entry.text_queue()).or_default();
            match entry.state {
                DeliveryState::Queued if *uncertain => turns[index] = Turn::Held,
                DeliveryState::Queued => match *first {
                    Some(first) => {
                        turns[index] = Turn::Behind;
                        if let Turn::First { due_ms } = &mut turns[first] {
                            *due_ms = (*due_ms).min(entry.next_attempt_ms);
                        }
                    }
                    None if hold_queued(entry) => {
                        *uncertain = true;
                        turns[index] = Turn::Held;
                    }
                    None => {
                        *first = Some(index);
                        turns[index] = Turn::First {
                            due_ms: entry.next_attempt_ms,
                        };
                    }
                },
                DeliveryState::Unconfirmed if entry.redeliveries == 0 => *uncertain = true,
                _ => {}
            }
        }
        turns
    }

    /// E-71: a try of the first waiting text of a queue that failed before anything was written
    /// counts for the texts behind it that were due, as if each had been tried at its own time
    /// (they need the same path): one more attempt, the pause that follows it, the same error.
    /// Without this they would take the first one along again at once. Texts that were not due
    /// are not charged, and the first one counts only the tries of its own due times
    /// ([`Outbox::attempt`]), so every text counts the tries it would count alone.
    fn charge_behind(
        next: &mut Document,
        turns: &[Turn],
        first: usize,
        now: u64,
        error: Failure,
    ) -> Result<()> {
        let queue = next.entries[first].text_queue();
        let queue = (queue.0, queue.1.cloned());
        let behind = next.entries.iter_mut().zip(turns).filter(|(entry, turn)| {
            **turn == Turn::Behind
                && entry.text_queue() == (queue.0, queue.1.as_ref())
                && entry.next_attempt_ms <= now
        });
        for (entry, _) in behind {
            entry.attempts = entry
                .attempts
                .checked_add(1)
                .context("outbox attempt overflow")?;
            entry.last_attempt_ms = Some(now);
            entry.next_attempt_ms = now.saturating_add(retry_pause_ms(entry.attempts));
            entry.last_error = Some(error);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn ready(&mut self, now: u64) -> Result<Option<Entry>> {
        self.ready_with(now, &|_| false, &|e| e.last_attempt_ms.unwrap())
    }

    pub(crate) fn ready_with(
        &mut self,
        now: u64,
        hold_queued: &dyn Fn(&Entry) -> bool,
        receipt_wait_start: &dyn Fn(&Entry) -> u64,
    ) -> Result<Option<Entry>> {
        ensure!(
            !self.failed,
            "outbox storage failed; restart before further changes"
        );
        let mut next = self.document.clone();
        let mut changed = false;
        let mut expired_telemetry: Vec<Option<Failure>> = Vec::new(); // testing telemetry (D-118)
        for entry in &mut next.entries {
            if entry.state == DeliveryState::Queued && now >= entry.expires_at_ms {
                entry.state = DeliveryState::Expired;
                entry.note_finished(now);
                if entry.kind == EntryKind::Message
                    && entry.group_scope.is_none()
                    && entry
                        .channel
                        .as_ref()
                        .is_none_or(|c| c.as_str() != crate::node::check::CHECK_CHANNEL)
                {
                    expired_telemetry.push(entry.last_error);
                }
                changed = true;
            } else if entry.state == DeliveryState::InFlight
                && now.saturating_sub(receipt_wait_start(entry)) >= self.receipt_wait_ms
            {
                entry.state = DeliveryState::Unconfirmed;
                entry.last_error = Some(Failure::ReceiptTimeout);
                entry.next_attempt_ms = now;
                changed = true;
            }
        }
        if changed {
            self.commit(next)?;
            if let Some(telemetry) = &self.telemetry {
                for err in expired_telemetry {
                    telemetry.record_dm_expired(err.map(crate::node::check::failure_name)); // testing telemetry (D-118)
                }
            }
        }
        let turns = self.turns_with(now, hold_queued);
        // Ties go to the older entry, never to the random envelope id (E-71).
        Ok(self
            .document
            .entries
            .iter()
            .zip(turns)
            .enumerate()
            .filter_map(|(index, (e, turn))| {
                let due_ms = match turn {
                    Turn::Own => e.next_attempt_ms,
                    Turn::First { due_ms } => due_ms,
                    Turn::Behind | Turn::Held => return None,
                };
                let waiting = (e.state == DeliveryState::Queued && !e.scoped_retries_exhausted())
                    || (e.state == DeliveryState::Unconfirmed
                        && now < e.expires_at_ms
                        && !e.scoped_retries_exhausted());
                (waiting && due_ms <= now).then_some((due_ms, index, e))
            })
            // An offer of a hello key waits behind other due entries for up to HELLO_DEFER_MAX_MS,
            // then sorts by its due time again so failing retries cannot starve it (E-123).
            .min_by_key(|(due_ms, index, e)| {
                let defer =
                    e.kind == EntryKind::Hello && now.saturating_sub(*due_ms) < HELLO_DEFER_MAX_MS;
                (defer, *due_ms, *index)
            })
            .map(|(_, _, e)| e.clone()))
    }

    pub fn attempt(&mut self, id: Uuid, now: u64, error: Option<Failure>) -> Result<()> {
        let turns = self.turns(now);
        let mut next = self.document.clone();
        let Some(index) = next.entries.iter().position(|e| e.packet.id == id) else {
            // Removed while the worker held it (a preempted Hello): nothing to record.
            return Ok(());
        };
        let entry = &mut next.entries[index];
        if entry.state == DeliveryState::Delivered {
            // Its receipt arrived while the worker held it.
            return Ok(());
        }
        ensure!(
            entry.state == DeliveryState::Queued,
            "message is no longer queued"
        );
        // E-71: a first text that a newer one takes along (the newer one is due, its own pause is
        // not over) is tried, but the try is not counted: it keeps its own count and pause, as if
        // it waited alone. So the newer texts add no tries to it, and it reaches the six tries for
        // an automatic drop-off when it would alone. Only when and how it was tried is noted
        // (`note_failure` reads the time). An entry tried for the first time is always counted.
        let taken_along = matches!(turns[index], Turn::First { due_ms } if due_ms <= now)
            && entry.attempts > 0
            && entry.next_attempt_ms > now;
        if !taken_along {
            entry.attempts = entry
                .attempts
                .checked_add(1)
                .context("outbox attempt overflow")?;
            entry.next_attempt_ms = now.saturating_add(retry_pause_ms(entry.attempts));
        }
        entry.last_attempt_ms = Some(now);
        entry.last_error = error;
        if let (Some(error), Turn::First { .. }) = (error, turns[index]) {
            Self::charge_behind(&mut next, &turns, index, now, error)?;
        }
        self.note(next)
    }

    pub fn note_failure(&mut self, id: Uuid, reason: Failure) -> Result<()> {
        let Some(index) = self
            .document
            .entries
            .iter()
            .position(|e| e.packet.id == id && e.state == DeliveryState::Queued)
        else {
            return Ok(());
        };
        // The try was counted (`attempt`) just before; the texts behind it were due then.
        let tried = self.document.entries[index].last_attempt_ms.unwrap_or(0);
        let turns = self.turns(tried);
        let mut next = self.document.clone();
        next.entries[index].last_error = Some(reason);
        if let Turn::First { .. } = turns[index] {
            Self::charge_behind(&mut next, &turns, index, tried, reason)?;
        }
        self.note(next)
    }

    #[cfg(test)]
    pub fn wait_ms(&self, now: u64) -> Option<u64> {
        self.wait_ms_with(now, &|_| false, &|e| e.last_attempt_ms.unwrap())
    }

    pub(crate) fn wait_ms_with(
        &self,
        now: u64,
        hold_queued: &dyn Fn(&Entry) -> bool,
        receipt_wait_start: &dyn Fn(&Entry) -> u64,
    ) -> Option<u64> {
        if self.failed {
            return None;
        }
        let turns = self.turns_with(now, hold_queued);
        self.document
            .entries
            .iter()
            .zip(turns)
            .filter_map(|(entry, turn)| match entry.state {
                DeliveryState::Queued if !entry.scoped_retries_exhausted() => Some(match turn {
                    Turn::Own => entry.next_attempt_ms.min(entry.expires_at_ms),
                    Turn::First { due_ms } => due_ms.min(entry.expires_at_ms),
                    // The first of the queue stands for it; only the end of a lifetime matters.
                    Turn::Behind | Turn::Held => entry.expires_at_ms,
                }),
                DeliveryState::InFlight => {
                    Some(receipt_wait_start(entry).saturating_add(self.receipt_wait_ms))
                }
                DeliveryState::Unconfirmed
                    if now < entry.expires_at_ms && !entry.scoped_retries_exhausted() =>
                {
                    Some(entry.next_attempt_ms.min(entry.expires_at_ms))
                }
                _ => None,
            })
            .min()
            .map(|deadline| {
                deadline
                    .saturating_sub(now)
                    .clamp(50, CONTROL_RESEND_SLOW_MS)
            })
    }

    /// Commit this state before writing even one byte. Cancellation/expiry can
    /// win while the worker is awaiting its connection; in that case do not send.
    pub fn begin_transmission(&mut self, id: Uuid, now: u64) -> Result<bool> {
        self.begin_transmission_over(id, now, None)
    }

    /// [`Outbox::begin_transmission`], over the way `left` describes: for a text of the person
    /// that leaves for the first time it is kept with the same save (D-56).
    pub fn begin_transmission_over(
        &mut self,
        id: Uuid,
        now: u64,
        left: Option<Left>,
    ) -> Result<bool> {
        self.begin_transmission_moving(id, now, left)
            .map(|(started, _)| started)
    }

    pub(crate) fn begin_transmission_moving(
        &mut self,
        id: Uuid,
        now: u64,
        left: Option<Left>,
    ) -> Result<(bool, Option<LeftMove>)> {
        let mut next = self.document.clone();
        let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == id && e.state == DeliveryState::Queued)
        else {
            return Ok((false, None));
        };
        if now >= entry.expires_at_ms {
            entry.state = DeliveryState::Expired;
            entry.note_finished(now);
            self.commit(next)?;
            return Ok((false, None));
        }
        entry.state = DeliveryState::InFlight;
        entry.last_attempt_ms = Some(now);
        entry.last_error = None;
        let left_move = entry.leaves(left).map(|class| LeftMove {
            message_id: entry.message_id(),
            contact: entry.packet.destination,
            class,
        });
        self.commit(next)?;
        Ok((true, left_move))
    }

    /// A send that began (`begin_transmission`) but failed before a single byte was written goes
    /// back to the queue with the reason, so it is tried again as if it had not started. Use it
    /// only when nothing can have left the node; otherwise use [`Outbox::unconfirmed`].
    pub fn unwritten(&mut self, id: Uuid, reason: Failure) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == id && e.state == DeliveryState::InFlight)
        {
            entry.state = DeliveryState::Queued;
            entry.last_error = Some(reason);
            self.commit(next)?;
        }
        Ok(())
    }

    /// E-38 (D-48): a group-scoped row was sealed under its ratchet, but nothing left the node
    /// (the link closed or the route moved before the write). It goes back to the queue like
    /// [`Outbox::unwritten`], and the spent ratchet step is charged as one of its rounds, so
    /// repeated pre-write failures cannot spend steps outside the ten-round budget. A queued row
    /// that used up its rounds is not sent again (`ready`, `wait_ms`); catch-up delivers it.
    /// The next try waits the D-48 pause for the rounds charged so far, like a recovery round.
    pub fn unwritten_after_scoped_seal(
        &mut self,
        id: Uuid,
        reason: Failure,
        now: u64,
    ) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next.entries.iter_mut().find(|e| {
            e.packet.id == id && e.state == DeliveryState::InFlight && e.group_scope.is_some()
        }) {
            entry.state = DeliveryState::Queued;
            entry.last_error = Some(reason);
            entry.scoped_rounds = entry.scoped_rounds.saturating_add(1);
            entry.next_attempt_ms = match RESEAL_PAUSES_MS.get(entry.scoped_rounds as usize) {
                Some(pause) => now.saturating_add(*pause),
                None => entry.expires_at_ms,
            };
            self.commit(next)?;
            return Ok(());
        }
        drop(next);
        self.unwritten(id, reason)
    }

    pub fn unconfirmed(&mut self, id: Uuid, reason: Failure) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == id && e.state == DeliveryState::InFlight)
        {
            entry.state = DeliveryState::Unconfirmed;
            entry.last_error = Some(reason);
            self.commit(next)?;
        }
        Ok(())
    }

    pub fn confirm(&mut self, id: Uuid, source: NodeId, receipt_id: Uuid) -> Result<bool> {
        self.confirm_at(id, source, receipt_id, now_ms().unwrap_or(0))
    }

    /// Whether a receipt from `contact` is for a text of the person. Keys, group updates and the
    /// like are confirmed, too. What is only in the history is a text.
    pub(crate) fn is_for_own_text(&self, id: Uuid, contact: NodeId) -> bool {
        let mut entries = self.document.entries.iter();
        entries
            .find(|entry| entry.names(id) && entry.packet.destination == contact)
            .is_none_or(Entry::is_own_text)
    }

    pub(crate) fn move_class_for_receipt(&self, id: Uuid, contact: NodeId) -> Option<MoveClass> {
        if let Some(entry) = self
            .document
            .entries
            .iter()
            .find(|entry| entry.names(id) && entry.packet.destination == contact)
        {
            entry.move_class()
        } else {
            self.history
                .as_ref()
                .and_then(|history| history.find(contact, id))
                .map(|_| MoveClass::OwnText)
        }
    }

    pub(crate) fn group_entry_for_receipt(&self, id: Uuid, source: NodeId) -> Option<&Entry> {
        self.document.entries.iter().find(|entry| {
            entry.kind == EntryKind::GroupLog
                && entry.packet.destination == source
                && entry.names(id)
        })
    }

    /// [`Outbox::confirm`] with the time the receipt was seen (the finish time of an app entry).
    /// Also for a message that is waiting to be sent again: its random id is known only to those who
    /// have received it.
    fn confirm_at(&mut self, id: Uuid, source: NodeId, receipt_id: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.names(id)
                && e.packet.destination == source
                && e.group_scope.is_none()
                && e.is_waiting()
        }) else {
            return self.confirm_older(id, source);
        };
        entry.confirmed(receipt_id, now);
        // testing telemetry (D-118)
        let dm_tel = (entry.kind == EntryKind::Message
            && entry.group_scope.is_none()
            && entry
                .channel
                .as_ref()
                .is_none_or(|c| c.as_str() != crate::node::check::CHECK_CHANNEL))
        .then(|| {
            (
                entry.left.map(|l| l.over),
                (entry.created_at_ms > 0).then(|| now.saturating_sub(entry.created_at_ms)),
            )
        });
        self.commit(next)?;
        if let (Some(telemetry), Some((over, latency))) = (&self.telemetry, dm_tel) {
            telemetry.record_dm_delivered(over, latency);
        }
        Ok(true)
    }

    /// A receipt can come after the lifetime of its message, when the message is in the history.
    fn confirm_older(&mut self, id: Uuid, source: NodeId) -> Result<bool> {
        let Some(history) = &mut self.history else {
            return Ok(false);
        };
        let unconfirmed = |row: &Sent| row.state == DeliveryState::Unconfirmed;
        if !history.find(source, id).is_some_and(unconfirmed) {
            return Ok(false);
        }
        let now = now_ms().ok();
        history.change(source, |rows| {
            for row in rows.iter_mut().filter(|row| row.message_id == id) {
                row.state = DeliveryState::Delivered;
                row.confirmed_ms = now;
            }
            Ok(true)
        })
    }

    pub fn query_attempt(&mut self, id: Uuid, now: u64, error: Option<Failure>) -> Result<bool> {
        self.query_attempt_with_min_pause(id, now, error, 0)
    }

    pub(crate) fn query_attempt_with_min_pause(
        &mut self,
        id: Uuid,
        now: u64,
        error: Option<Failure>,
        min_pause_ms: u64,
    ) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.names(id) && e.state == DeliveryState::Unconfirmed && now < e.expires_at_ms
        }) else {
            return Ok(false);
        };
        entry.receipt_queries = entry
            .receipt_queries
            .checked_add(1)
            .context("receipt query count overflow")?;
        if entry.is_contact_group_control() && entry.control_resend_started_ms.is_none() {
            entry.control_resend_started_ms = Some(now.max(entry.created_at_ms));
        }
        entry.schedule_recovery(now, self.recovery_step_ms);
        if min_pause_ms > 0 && error.is_none() {
            entry.next_attempt_ms = entry.next_attempt_ms.max(now.saturating_add(min_pause_ms));
        }
        entry.last_query_error = error;
        if entry.was_tried_in_vain(error) {
            self.note(next)?;
        } else {
            self.commit(next)?;
        }
        Ok(true)
    }

    /// What the receipt query for entry `id` needs; `None` for an unknown entry.
    pub fn query_plan(&self, id: Uuid, now: u64) -> Option<QueryPlan> {
        let entry = self.document.entries.iter().find(|e| e.names(id))?;
        Some(QueryPlan {
            secure: entry.inner.is_some() && entry.kind.carries_message(),
            eligible: entry.state == DeliveryState::Unconfirmed && now < entry.expires_at_ms,
            minted: entry.query.clone(),
            queries_sent: entry.receipt_queries,
        })
    }

    /// Remember the `Secure` receipt request minted for this entry (before it is sent), so a
    /// retry or a restart sends the same ratchet message instead of spending another position.
    /// The first stored payload wins: a second call changes nothing and returns false.
    pub fn store_query(&mut self, id: Uuid, query: Payload) -> Result<bool> {
        ensure!(
            matches!(query, Payload::Secure { .. }),
            "a stored receipt request is a Secure payload"
        );
        let mut next = self.document.clone();
        let entry = next
            .entries
            .iter_mut()
            .find(|e| e.names(id))
            .context("unknown outbox message")?;
        ensure!(
            entry.inner.is_some() && entry.kind.carries_message(),
            "only a Secure entry keeps a Secure receipt request"
        );
        if entry.query.is_some() {
            return Ok(false);
        }
        entry.query = Some(query);
        self.commit(next)?;
        Ok(true)
    }

    pub fn query_failed(&mut self, id: Uuid) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.names(id) && e.state == DeliveryState::Unconfirmed)
        {
            entry.last_query_error = Some(Failure::QuerySendFailed);
            self.commit(next)?;
        }
        Ok(())
    }

    pub fn redelivery_attempt(
        &mut self,
        id: Uuid,
        now: u64,
        error: Option<Failure>,
    ) -> Result<bool> {
        self.redelivery_attempt_over(id, now, error, None)
    }

    /// [`Outbox::redelivery_attempt`] for a resend that starts now over this way. A text of the
    /// person whose first send is a resend (for example after a mailbox copy that never got
    /// through) gets its `left` here (D-56).
    pub fn redelivery_attempt_over(
        &mut self,
        id: Uuid,
        now: u64,
        error: Option<Failure>,
        left: Option<Left>,
    ) -> Result<bool> {
        self.redelivery_attempt_moving(id, now, error, left)
            .map(|(started, _)| started)
    }

    pub(crate) fn redelivery_attempt_moving(
        &mut self,
        id: Uuid,
        now: u64,
        error: Option<Failure>,
        left: Option<Left>,
    ) -> Result<(bool, Option<LeftMove>)> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.packet.id == id
                && e.state == DeliveryState::Unconfirmed
                && now < e.expires_at_ms
                && !e.scoped_retries_exhausted()
        }) else {
            return Ok((false, None));
        };
        entry.redeliveries = entry
            .redeliveries
            .checked_add(1)
            .context("redelivery count overflow")?;
        if entry.is_contact_group_control() && entry.control_resend_started_ms.is_none() {
            entry.control_resend_started_ms = Some(now.max(entry.created_at_ms));
        }
        entry.schedule_recovery(now, self.recovery_step_ms);
        entry.last_redelivery_error = error;
        let left_move = if error.is_none() {
            entry
                .leaves(left)
                .filter(|class| *class == MoveClass::OwnText)
                .map(|class| LeftMove {
                    message_id: entry.message_id(),
                    contact: entry.packet.destination,
                    class,
                })
        } else {
            None
        };
        if entry.was_tried_in_vain(error) {
            self.note(next)?;
        } else {
            self.commit(next)?;
        }
        Ok((true, left_move))
    }

    /// E-43: a new or reconnected link to `contact` (a pinned contact's group payload arrived or
    /// a secure session with the contact started) makes that contact's waiting group control
    /// copies due at once, so the slow 10-minute resend spacing never delays delivery when the
    /// contact returns. Only the next-attempt time changes: the resend start time, the backoff
    /// counters and the slow cap stay, so if the contact stays silent the next resend still
    /// waits the current spacing. Returns how many rows were made due.
    pub(crate) fn contact_reconnected(&mut self, contact: NodeId, now: u64) -> Result<usize> {
        if !self
            .document
            .entries
            .iter()
            .any(|entry| entry.needs_reconnect(contact, now))
        {
            return Ok(0);
        }
        let mut next = self.document.clone();
        let mut changed = 0;
        for entry in &mut next.entries {
            if entry.needs_reconnect(contact, now) {
                entry.next_attempt_ms = now;
                changed += 1;
            }
        }
        if changed > 0 {
            self.commit(next)?;
        }
        Ok(changed)
    }

    /// E-56: a path to `contact` was just found, so what waits for them is due now, oldest first.
    /// Group control copies keep the slower rules of [`Outbox::contact_reconnected`], and
    /// group-only rows need a link that is proven for their group. Returns how many became due.
    pub(crate) fn contact_reached(&mut self, contact: NodeId, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut changed = 0;
        for entry in &mut next.entries {
            if entry.waits_for_path(now)
                && entry.packet.destination == contact
                && entry.kind != EntryKind::GroupLog
                && entry.next_attempt_ms > now
            {
                entry.next_attempt_ms = now;
                changed += 1;
            }
        }
        if changed > 0 {
            self.note(next)?;
        }
        Ok(changed)
    }

    /// E-115: a route to `contact` was just set by hand to a different hop, so what waits for
    /// them must not keep waiting on the old route. Waiting rows become due at once. A row
    /// still `in_flight` on the old route becomes `unconfirmed` and due at once, so the worker
    /// asks for its receipt on the new route before any redelivery, exactly as it would after
    /// the receipt wait — only sooner, and without another copy being sent blind. Group-scoped
    /// rows and pinned-contact group control copies keep their own schedules (see
    /// [`Entry::route_changed_wakes`]). Returns how many rows changed.
    pub(crate) fn contact_route_changed(&mut self, contact: NodeId, now: u64) -> Result<usize> {
        if !self
            .document
            .entries
            .iter()
            .any(|entry| entry.route_changed_wakes(contact, now))
        {
            return Ok(0);
        }
        let mut next = self.document.clone();
        let mut changed = 0;
        for entry in &mut next.entries {
            if entry.route_changed_wakes(contact, now) {
                if entry.state == DeliveryState::InFlight {
                    entry.state = DeliveryState::Unconfirmed;
                    entry.last_error = Some(Failure::Interrupted);
                }
                entry.next_attempt_ms = now;
                changed += 1;
            }
        }
        if changed > 0 {
            self.note(next)?;
        }
        Ok(changed)
    }

    /// The contacts that something waits for, longest wait first.
    pub(crate) fn waiting_contacts(&self, now: u64) -> Vec<NodeId> {
        let mut waiting: Vec<_> = self
            .document
            .entries
            .iter()
            .filter(|entry| entry.waits_for_path(now))
            .map(|entry| (entry.created_at_ms, entry.packet.destination))
            .collect();
        waiting.sort();
        let mut contacts = Vec::new();
        for (_, contact) in waiting {
            if !contacts.contains(&contact) {
                contacts.push(contact);
            }
        }
        contacts
    }

    /// E-38 (D-48): count one recovery round of an unconfirmed group-scoped row and schedule the
    /// next one after the pause of the step 3a schedule ([`RESEAL_PAUSES_MS`]: 5 s, 15 s, 45 s,
    /// 2 min, 5 min, 15 min, 45 min, 2 h, 6 h, 12 h). Round 1 follows the receipt wait, which
    /// covers the first pause; the pause after round `n` is entry `n`. Call it just before the
    /// round spends ratchet steps, after the route and the link are known to work, so waiting for
    /// a route or a link costs no round. Returns false, changing nothing, for a row that is not
    /// an unconfirmed live scoped row or has had all its rounds; the caller then sends nothing.
    /// The 10th round is the last: the row stays `unconfirmed` and is exhausted
    /// ([`Entry::scoped_retries_exhausted`]).
    pub fn scoped_round(&mut self, id: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.packet.id == id
                && e.group_scope.is_some()
                && e.state == DeliveryState::Unconfirmed
                && now < e.expires_at_ms
                && !e.scoped_retries_exhausted()
        }) else {
            return Ok(false);
        };
        entry.scoped_rounds = entry.scoped_rounds.saturating_add(1);
        entry.last_attempt_ms = Some(now);
        entry.next_attempt_ms = match RESEAL_PAUSES_MS.get(entry.scoped_rounds as usize) {
            Some(pause) => now.saturating_add(*pause),
            None => entry.expires_at_ms,
        };
        self.commit(next)?;
        Ok(true)
    }

    /// A receipt query was sent on a link that is gone; once another way is found, make its
    /// entry due at once for the single immediate second copy.
    pub(crate) fn promote_after_route_change(&mut self, id: Uuid, now: u64) -> Result<bool> {
        let mut next = self.document.clone();
        let Some(entry) = next.entries.iter_mut().find(|e| {
            e.names(id)
                && e.state == DeliveryState::Unconfirmed
                && e.redeliveries == 0
                && now < e.expires_at_ms
        }) else {
            return Ok(false);
        };
        entry.next_attempt_ms = now;
        self.commit(next)?;
        Ok(true)
    }

    pub fn redelivery_failed(&mut self, id: Uuid) -> Result<()> {
        let mut next = self.document.clone();
        if let Some(entry) = next
            .entries
            .iter_mut()
            .find(|e| e.packet.id == id && e.state == DeliveryState::Unconfirmed)
        {
            entry.last_redelivery_error = Some(Failure::RedeliverySendFailed);
            self.commit(next)?;
        }
        Ok(())
    }

    pub fn cancel(&mut self, id: Uuid) -> Result<Value> {
        self.cancel_at(id, now_ms().unwrap_or(0))
    }

    fn cancel_at(&mut self, id: Uuid, now: u64) -> Result<Value> {
        self.cancel_entry(id, None, now).map(|(summary, _)| summary)
    }

    /// An app cancels one of its OWN entries (`channel` is the caller's), with the owner's rule:
    /// only an unsent queued entry. An entry of another app, an owner entry and an unknown id all
    /// fail with the same "unknown outbox message", so an app learns nothing about other entries.
    /// Returns the app's view of the entry.
    pub fn cancel_app(&mut self, channel: &AppChannel, id: Uuid, now: u64) -> Result<Value> {
        self.cancel_entry(id, Some(channel), now)
            .map(|(_, app_summary)| app_summary)
    }

    fn cancel_entry(
        &mut self,
        id: Uuid,
        channel: Option<&AppChannel>,
        now: u64,
    ) -> Result<(Value, Value)> {
        let mut next = self.document.clone();
        let entry = next
            .entries
            .iter_mut()
            .find(|e| e.names(id) && channel.is_none_or(|c| e.channel.as_ref() == Some(c)))
            .context("unknown outbox message")?;
        ensure!(
            entry.state == DeliveryState::Queued,
            "only unsent queued messages can be cancelled"
        );
        entry.state = DeliveryState::Cancelled;
        entry.note_finished(now);
        let summaries = (entry.summary(), entry.app_summary());
        self.commit(next)?;
        Ok(summaries)
    }

    /// D-16: an app was revoked or uninstalled. Cancel every entry of `channel` that is still
    /// waiting (queued, in flight or unconfirmed); each is then finished and removed 24 hours later
    /// by the cleanup pass. A message already written may still arrive, and a receipt that comes
    /// after the cancel changes nothing. Finished entries are left as they are. Returns how many
    /// entries were cancelled.
    pub fn cancel_waiting_for_app(&mut self, channel: &AppChannel, now: u64) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.channel.as_ref() == Some(channel) && entry.is_waiting() {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    /// D-16: cancel waiting entries of every app channel that `keep` does not accept. Used at
    /// start, so a revoke whose cancel failed or never ran (a crash) still takes effect.
    pub fn cancel_waiting_for_apps_except(
        &mut self,
        keep: impl Fn(&AppChannel) -> bool,
        now: u64,
    ) -> Result<usize> {
        let mut next = self.document.clone();
        let mut cancelled = 0;
        for entry in &mut next.entries {
            if entry.is_waiting() && entry.channel.as_ref().is_some_and(|c| !keep(c)) {
                entry.state = DeliveryState::Cancelled;
                entry.note_finished(now);
                cancelled += 1;
            }
        }
        if cancelled > 0 {
            self.commit(next)?;
        }
        Ok(cancelled)
    }

    pub fn forget(&mut self, id: Uuid) -> Result<Value> {
        if let Some(history) = &mut self.history
            && history.remove(|_, other| other == id)? > 0
        {
            return Ok(json!({"forgotten":id}));
        }
        self.forget_entry(id, None)
    }

    /// Delete these texts that the person wrote to `contact`, here and in the history, also one that
    /// is still waiting. One that is being written may still arrive. Returns how many were deleted.
    pub fn forget_texts(&mut self, contact: NodeId, ids: &HashSet<Uuid>) -> Result<usize> {
        let mut next = self.document.clone();
        next.entries.retain(|e| {
            !(e.is_own_text() && e.packet.destination == contact && ids.contains(&e.message_id()))
        });
        let mut deleted = self.document.entries.len() - next.entries.len();
        if deleted > 0 {
            self.commit(next)?;
        }
        if let Some(history) = &mut self.history {
            deleted += history.remove(|from, id| from == contact && ids.contains(&id))?;
        }
        Ok(deleted)
    }

    /// An app forgets one of its OWN entries, with the owner's rule (not while queued or in
    /// flight). Any other entry answers like an unknown id (see [`Outbox::cancel_app`]).
    pub fn forget_app(&mut self, channel: &AppChannel, id: Uuid) -> Result<Value> {
        self.forget_entry(id, Some(channel))
    }

    fn forget_entry(&mut self, id: Uuid, channel: Option<&AppChannel>) -> Result<Value> {
        let mut next = self.document.clone();
        let index = next
            .entries
            .iter()
            .position(|e| e.names(id) && channel.is_none_or(|c| e.channel.as_ref() == Some(c)))
            .context("unknown outbox message")?;
        ensure!(
            !matches!(
                next.entries[index].state,
                DeliveryState::Queued | DeliveryState::InFlight
            ),
            "cancel unsent messages before forgetting; in-flight messages must settle first"
        );
        next.entries.remove(index);
        self.commit(next)?;
        Ok(json!({"forgotten":id}))
    }
}

/// Cancel `contact`'s waiting messages in the outbox file while the node is stopped (a block made
/// by the Android screen with the network off). Done at block time, so a contact who is unblocked
/// before the next start still has no old message sent (D-18 review). Nothing runs beside it: the
/// node holds its state lock while running and the caller does not use this then. Returns how many
/// entries were cancelled.
pub fn stopped_cancel_waiting_for_contact(
    control: &Path,
    owner: NodeId,
    contact: NodeId,
) -> Result<usize> {
    let now = now_ms().unwrap_or(0);
    Outbox::open(Outbox::path_for(control)?, owner, now)?.cancel_waiting_for_contact(contact, now)
}

#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod journey_tests;

#[cfg(test)]
mod order_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MailboxRelay;
    use pathweft_core::{Identity, Payload};
    use std::{fs, os::unix::fs::PermissionsExt};
    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn fixture() -> (Directory, Identity, Identity, Outbox) {
        let directory =
            Directory(std::env::temp_dir().join(format!("pw-outbox-{}", Uuid::new_v4())));
        storage::private_directory(&directory.0).unwrap();
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        let outbox = Outbox::open(directory.0.join("outbox.json"), owner.id(), 1000).unwrap();
        (directory, owner, peer, outbox)
    }
    fn packet(owner: &Identity, peer: &Identity) -> Envelope {
        owner
            .seal(
                peer.public_key(),
                Payload::Text {
                    reply: None,
                    text: "private durable marker".into(),
                },
            )
            .unwrap()
    }
    #[test]
    fn group_copies_stop_at_the_peer_limit_and_the_reserve_and_finished_ones_are_swept() {
        let (_directory, owner, peer, mut outbox) = fixture();
        // Four live copies per peer, then no more for that peer.
        let mut ids = Vec::new();
        for _ in 0..GROUP_LIVE_PER_PEER {
            let queued = packet(&owner, &peer);
            ids.push(queued.id);
            outbox.enqueue_group(&owner, queued, None, 1000, 0).unwrap();
        }
        assert_eq!(outbox.group_room(peer.id(), 1000, 0), 0);
        assert!(
            outbox
                .enqueue_group(&owner, packet(&owner, &peer), None, 1000, 0)
                .is_err()
        );
        // Many peers cannot take the reserved slots, however many copies they want.
        let reserve = 10;
        for _ in 0..CAPACITY {
            let other = Identity::generate().unwrap();
            while outbox.group_room(other.id(), 1000, reserve) > 0 {
                outbox
                    .enqueue_group(&owner, packet(&owner, &other), None, 1000, reserve)
                    .unwrap();
            }
        }
        assert_eq!(outbox.free_slots(), reserve);
        let fresh = Identity::generate().unwrap();
        assert_eq!(outbox.group_room(fresh.id(), 1000, reserve), 0);
        assert!(
            outbox
                .enqueue_group(&owner, packet(&owner, &fresh), None, 1000, reserve)
                .is_err()
        );
        // The owner's own messages still use every reserved slot.
        for _ in 0..reserve {
            outbox
                .enqueue(packet(&owner, &fresh), 60_000, 1000)
                .unwrap();
        }
        assert_eq!(outbox.free_slots(), 0);
        // A cancelled group copy gives its slot back. A cancelled message of
        // the owner is not touched.
        outbox.cancel(ids[0]).unwrap();
        let message = outbox.list()["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "message")
            .unwrap()["message_id"]
            .clone();
        outbox
            .cancel(serde_json::from_value(message).unwrap())
            .unwrap();
        assert_eq!(outbox.sweep_group_entries(1000).unwrap(), 1);
        assert_eq!(outbox.free_slots(), 1);
        assert_eq!(outbox.sweep_group_entries(1000).unwrap(), 0);
    }

    #[test]
    fn restart_preserves_ciphertext_and_marks_possible_transmission_unconfirmed() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let packet = packet(&owner, &peer);
        let id = packet.id;
        outbox.enqueue(packet.clone(), 60_000, 1000).unwrap();
        let bytes = fs::read(&outbox.path).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("private durable marker"));
        assert_eq!(
            fs::metadata(&outbox.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(
            reopened.ready(2000).unwrap().unwrap().packet.ciphertext,
            packet.ciphertext
        );
        reopened.attempt(id, 2000, None).unwrap();
        assert!(reopened.begin_transmission(id, 2000).unwrap());
        let mut restarted = Outbox::open(outbox.path.clone(), owner.id(), 3000).unwrap();
        assert_eq!(
            restarted.ready(3000).unwrap().unwrap().state,
            DeliveryState::Unconfirmed
        );
        assert_eq!(restarted.list()["entries"][0]["state"], "unconfirmed");
        assert!(!restarted.confirm(id, owner.id(), Uuid::new_v4()).unwrap());
        assert!(restarted.confirm(id, peer.id(), Uuid::new_v4()).unwrap());
        let final_state = Outbox::open(outbox.path.clone(), owner.id(), 4000).unwrap();
        assert_eq!(final_state.list()["entries"][0]["state"], "delivered");
    }
    #[test]
    fn expiry_cancel_and_history_capacity_are_bounded() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let expired = packet(&owner, &peer);
        outbox.enqueue(expired.clone(), 1000, 1000).unwrap();
        assert!(outbox.ready(2000).unwrap().is_none());
        assert_eq!(outbox.list()["entries"][0]["state"], "expired");
        outbox.forget(expired.id).unwrap();
        for _ in 0..CAPACITY {
            let p = packet(&owner, &peer);
            let id = p.id;
            outbox.enqueue(p, 10_000, 1000).unwrap();
            assert!(outbox.forget(id).is_err());
            outbox.cancel(id).unwrap();
            assert!(!outbox.begin_transmission(id, 1100).unwrap());
        }
        assert!(outbox.enqueue(packet(&owner, &peer), 10_000, 1000).is_err());
        assert_eq!(outbox.list()["entries"].as_array().unwrap().len(), CAPACITY);
        assert!(serde_json::to_vec(&outbox.list()).unwrap().len() < crate::wire::MAX_FRAME_BYTES);
    }
    #[test]
    fn corrupt_foreign_oversized_and_symlink_state_are_preserved_and_rejected() {
        let (_directory, owner, peer, mut outbox) = fixture();
        outbox.enqueue(packet(&owner, &peer), 10_000, 1000).unwrap();
        let error = Outbox::open(outbox.path.clone(), peer.id(), 2000)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        let bytes = fs::read(&outbox.path).unwrap();
        fs::set_permissions(&outbox.path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::set_permissions(&outbox.path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&outbox.path, b"{").unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        assert_eq!(fs::read(&outbox.path).unwrap(), b"{");
        fs::write(&outbox.path, vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        let target = outbox.path.with_extension("preserved");
        fs::write(&target, &bytes).unwrap();
        fs::remove_file(&outbox.path).unwrap();
        std::os::unix::fs::symlink(&target, &outbox.path).unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        assert_eq!(fs::read(&target).unwrap(), bytes);
    }
    #[test]
    fn storage_failure_blocks_sending_and_further_mutation() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        outbox.enqueue(p, 10_000, 1000).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        fs::create_dir(outbox.temporary()).unwrap(); // Force create_new to fail.
        assert!(outbox.begin_transmission(id, 1100).is_err());
        assert_eq!(outbox.list()["storage_error"], true);
        assert!(outbox.ready(1200).is_err());
        assert!(outbox.cancel(id).is_err());
        assert_eq!(outbox.list()["entries"][0]["state"], "queued");
    }
    #[test]
    fn missing_receipt_never_requeues_and_late_receipt_can_confirm() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        outbox.enqueue(p, 60_000, 1000).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        outbox.begin_transmission(id, 1000).unwrap();
        assert!(outbox.cancel(id).is_err());
        assert!(outbox.forget(id).is_err());
        assert_eq!(
            outbox.ready(11_000).unwrap().unwrap().state,
            DeliveryState::Unconfirmed
        );
        assert_eq!(outbox.list()["entries"][0]["state"], "unconfirmed");
        assert!(outbox.confirm(id, peer.id(), Uuid::new_v4()).unwrap());
        outbox.forget(id).unwrap();
        assert!(outbox.list()["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn receipt_recovery_schedule_preserves_the_original_and_stops_at_expiry() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        let cipher = p.ciphertext.clone();
        outbox.enqueue(p, 60_000, 1000).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        outbox.begin_transmission(id, 1000).unwrap();
        assert_eq!(
            outbox.ready(11_000).unwrap().unwrap().state,
            DeliveryState::Unconfirmed
        );
        assert!(outbox.query_attempt(id, 11_000, None).unwrap());
        assert!(outbox.ready(11_500).unwrap().is_none());
        assert_eq!(
            outbox.ready(12_000).unwrap().unwrap().packet.ciphertext,
            cipher
        );
        assert_eq!(outbox.list()["entries"][0]["receipt_queries"], 1);
        assert_eq!(outbox.list()["entries"][0]["attempts"], 1);
        assert!(outbox.redelivery_attempt(id, 12_000, None).unwrap());
        assert!(outbox.ready(13_000).unwrap().is_none());
        assert_eq!(
            outbox.ready(14_000).unwrap().unwrap().packet.ciphertext,
            cipher
        );
        assert_eq!(outbox.list()["entries"][0]["redeliveries"], 1);
        assert_eq!(outbox.list()["entries"][0]["attempts"], 1);
        assert!(outbox.ready(61_000).unwrap().is_none());
        assert!(!outbox.query_attempt(id, 61_000, None).unwrap());
        assert!(outbox.wait_ms(61_000).is_none());
    }

    #[test]
    fn full_mailbox_preserves_the_original_deposit_and_waits_only_until_expiry() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let relay = MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let packet = packet(&owner, &peer);
        let id = packet.id;
        let label = Uuid::new_v4();
        let deposit = Deposit::new(relay, label, peer.public_key(), &packet).unwrap();
        let copy = deposit.copy.clone();
        outbox
            .enqueue_mailbox(packet, MAX_WAIT_MS, 1000, deposit)
            .unwrap();
        assert!(outbox.begin_mailbox_attempt(id, 1000).unwrap());
        outbox
            .finish_mailbox_attempt(id, Some(DepositResult::Full))
            .unwrap();
        assert_eq!(outbox.list()["entries"][0]["last_error"], "mailbox_full");
        assert!(outbox.ready(1999).unwrap().is_none());

        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        let entry = reopened.ready(2000).unwrap().unwrap();
        assert_eq!(entry.lifetime(), (1000 + MAX_WAIT_MS, MAX_WAIT_MS));
        let retry = entry.mailbox.unwrap();
        assert_eq!(retry.copy.id, copy.id);
        assert_eq!(retry.copy.sealed, copy.sealed);
        assert!(retry.result.is_none());
        assert!(reopened.ready(MAX_WAIT_MS + 1000).unwrap().is_none());
        assert!(
            !reopened
                .begin_mailbox_attempt(id, MAX_WAIT_MS + 1000)
                .unwrap()
        );
    }

    #[test]
    fn version_one_records_upgrade_without_losing_pending_text() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        outbox.enqueue(p, 60_000, 1000).unwrap();
        let mut old: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        old["version"] = json!(1);
        let row = old["entries"][0].as_object_mut().unwrap();
        row.remove("receipt_queries");
        row.remove("last_query_error");
        row.remove("redeliveries");
        row.remove("last_redelivery_error");
        fs::write(&outbox.path, serde_json::to_vec(&old).unwrap()).unwrap();
        let mut resumed = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(resumed.ready(2000).unwrap().unwrap().packet.id, id);
        assert_eq!(resumed.list()["entries"][0]["receipt_queries"], 0);
        assert_eq!(resumed.list()["entries"][0]["redeliveries"], 0);
        resumed.cancel(id).unwrap();
        let updated: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(updated["version"], 4);
    }

    fn inner_payload(text: &str) -> Payload {
        Payload::AppText {
            channel: "org.example.chat".parse().unwrap(),
            text: text.into(),
        }
    }

    fn rewrite(outbox: &Outbox, change: impl FnOnce(&mut Value)) {
        let mut document: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        change(&mut document);
        fs::write(&outbox.path, serde_json::to_vec(&document).unwrap()).unwrap();
    }

    fn b64(bytes: &[u8]) -> String {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        STANDARD.encode(bytes)
    }

    fn unb64(text: &str) -> Vec<u8> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        STANDARD.decode(text).unwrap()
    }

    #[test]
    fn inner_entries_persist_and_read_back_while_old_entries_keep_working() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let plain = packet(&owner, &peer);
        let plain_id = plain.id;
        outbox.enqueue(plain, 60_000, 1000).unwrap();
        let version = |outbox: &Outbox| -> u64 {
            serde_json::from_slice::<Value>(&fs::read(&outbox.path).unwrap()).unwrap()["version"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(version(&outbox), 4, "no inner entry: still the old format");

        // The sealed original carries a different payload than the saved inner one.
        let sealed_original = packet(&owner, &peer);
        let inner_id = sealed_original.id;
        let payload = inner_payload("inner outgoing 🌍");
        outbox
            .enqueue_inner(&owner, sealed_original, &payload, 60_000, 1000, None)
            .unwrap();
        assert_eq!(version(&outbox), 5);
        let raw = fs::read_to_string(&outbox.path).unwrap();
        assert!(!raw.contains("inner outgoing"));

        let reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(
            reopened.read_inner(inner_id, &owner).unwrap(),
            Some(payload)
        );
        assert_eq!(reopened.read_inner(plain_id, &owner).unwrap(), None);
        assert!(reopened.read_inner(Uuid::new_v4(), &owner).is_err());

        // Dropping the last inner entry returns the file to the old format.
        let mut reopened = reopened;
        reopened.cancel(inner_id).unwrap();
        reopened.forget(inner_id).unwrap();
        assert_eq!(version(&reopened), 4);
        let again = Outbox::open(reopened.path.clone(), owner.id(), 3000).unwrap();
        assert_eq!(again.list()["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn inner_entries_work_with_a_mailbox_deposit_in_a_version_five_file() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let relay = MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let p = packet(&owner, &peer);
        let id = p.id;
        let deposit = Deposit::new(relay, Uuid::new_v4(), peer.public_key(), &p).unwrap();
        let payload = inner_payload("deposited");
        outbox
            .enqueue_inner(&owner, p, &payload, MAX_WAIT_MS, 1000, Some(deposit))
            .unwrap();
        let reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(reopened.read_inner(id, &owner).unwrap(), Some(payload));
        assert_eq!(
            reopened.list()["entries"][0]["mailbox"]["relay_result"],
            Value::Null
        );
    }

    #[test]
    fn inner_entries_refuse_tampering_swaps_other_identities_and_bad_versions() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let (first, second) = (packet(&owner, &peer), packet(&owner, &peer));
        let (first_id, second_id) = (first.id, second.id);
        outbox
            .enqueue_inner(&owner, first, &inner_payload("one"), 60_000, 1000, None)
            .unwrap();
        outbox
            .enqueue_inner(&owner, second, &inner_payload("two"), 60_000, 1000, None)
            .unwrap();
        let blob = |outbox: &Outbox, index: usize| -> Vec<u8> {
            let document: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
            unb64(document["entries"][index]["inner"].as_str().unwrap())
        };
        let (blob_one, blob_two) = (blob(&outbox, 0), blob(&outbox, 1));
        let pristine = fs::read(&outbox.path).unwrap();

        // A flipped byte anywhere in the blob fails authentication when the entry is read.
        for index in [0, 1, 25, blob_one.len() - 1] {
            let mut bad = blob_one.clone();
            bad[index] ^= 1;
            rewrite(&outbox, |d| d["entries"][0]["inner"] = json!(b64(&bad)));
            let loaded = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
            assert!(loaded.read_inner(first_id, &owner).is_err(), "byte {index}");
            assert!(loaded.read_inner(second_id, &owner).is_ok());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // Truncated and oversized blobs are refused when the file loads.
        for bad in [
            blob_one[..blob_one.len() - 1].to_vec(),
            blob_one[..10].to_vec(),
            vec![1; 5000],
        ] {
            rewrite(&outbox, |d| d["entries"][0]["inner"] = json!(b64(&bad)));
            let result = Outbox::open(outbox.path.clone(), owner.id(), 2000);
            if bad.len() < crate::storage::MIN_INNER_SEALED_BYTES || bad.len() > 4137 {
                assert!(result.is_err());
            } else {
                assert!(result.unwrap().read_inner(first_id, &owner).is_err());
            }
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // A blob moved to another record (different message ID in the label) fails.
        rewrite(&outbox, |d| {
            d["entries"][0]["inner"] = json!(b64(&blob_two));
        });
        let swapped = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert!(swapped.read_inner(first_id, &owner).is_err());
        fs::write(&outbox.path, &pristine).unwrap();
        // A blob moved from the inbox (same ID, other store kind) fails.
        let from_inbox = owner
            .seal_at_rest(
                &storage::at_rest_label("inbox", first_id),
                &serde_json::to_vec(&inner_payload("one")).unwrap(),
            )
            .unwrap();
        rewrite(&outbox, |d| {
            d["entries"][0]["inner"] = json!(b64(&from_inbox))
        });
        let moved = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert!(moved.read_inner(first_id, &owner).is_err());
        fs::write(&outbox.path, &pristine).unwrap();

        // Unknown versions, and a version that predates the field, are refused.
        for version in [0, 15, 255] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        }
        rewrite(&outbox, |d| d["version"] = json!(4));
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::write(&outbox.path, &pristine).unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_ok());
    }

    #[test]
    fn a_blob_sealed_by_another_identity_fails_authentication_not_the_owner_check() {
        // `other` owns nothing here; its blob is placed into the store that `owner` owns.
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        outbox
            .enqueue_inner(&owner, p, &inner_payload("mine"), 60_000, 1000, None)
            .unwrap();
        let other = Identity::generate().unwrap();
        let foreign = other
            .seal_at_rest(
                &storage::at_rest_label(STORE_KIND, id),
                &serde_json::to_vec(&inner_payload("mine")).unwrap(),
            )
            .unwrap();
        rewrite(&outbox, |d| d["entries"][0]["inner"] = json!(b64(&foreign)));
        let loaded = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        let error = loaded.read_inner(id, &owner).unwrap_err().to_string();
        assert!(error.contains("failed authentication"), "{error}");
        // Asking with the wrong identity is a different, earlier refusal.
        let error = loaded.read_inner(id, &other).unwrap_err().to_string();
        assert!(error.contains("owner mismatch"), "{error}");
    }

    #[test]
    fn redelivery_wrappers_and_oversized_payloads_are_never_stored_as_inner() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let original = packet(&owner, &peer);
        let wrapper = Payload::Redelivery {
            packet: original.clone(),
        };
        assert!(
            outbox
                .enqueue_inner(&owner, packet(&owner, &peer), &wrapper, 60_000, 1000, None)
                .is_err()
        );
        assert!(outbox.list()["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn unknown_versions_are_rejected_even_without_inner_entries() {
        let (_directory, owner, peer, mut outbox) = fixture();
        outbox.enqueue(packet(&owner, &peer), 60_000, 1000).unwrap();
        for version in [0, 16, 255] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            let error = Outbox::open(outbox.path.clone(), owner.id(), 2000)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains("outbox version mismatch"), "{error}");
        }
        // Every known version loads a file whose entries predate the field.
        for version in 1..=VERSION_CONTACT_MAILBOX {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_ok());
        }
        rewrite(&outbox, |d| d["version"] = json!(VERSION_GROUP_SCOPES));
        let error = Outbox::open(outbox.path.clone(), owner.id(), 2000)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("outbox scope does not match file version"),
            "{error}"
        );
    }

    #[test]
    fn an_outbox_file_without_the_removal_answer_field_loads() {
        let (_directory, owner, peer, mut outbox) = fixture();
        outbox
            .enqueue_group_copy(&owner, packet(&owner, &peer), None, 1000, 0, true, true)
            .unwrap();
        rewrite(&outbox, |document| {
            let entry = &mut document["entries"][0];
            assert_eq!(entry["removal_answer"], json!(true));
            entry.as_object_mut().unwrap().remove("removal_answer");
        });
        let reopened = Outbox::open(outbox.path.clone(), owner.id(), 1000).unwrap();
        let notices = reopened.removal_notices();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].removal_notice);
        assert!(!notices[0].removal_answer);
    }

    fn file_version(outbox: &Outbox) -> u64 {
        serde_json::from_slice::<Value>(&fs::read(&outbox.path).unwrap()).unwrap()["version"]
            .as_u64()
            .unwrap()
    }

    #[test]
    fn scoped_outbox_rows_share_room_and_are_never_confirmed_by_personal_receipts() {
        use pathweft_core::{ScopedGroup, ScopedGroupKind};
        let (_directory, owner, peer, mut outbox) = fixture();
        let group = owner.id();
        let body = Payload::GroupEvents {
            group_id: group,
            events: vec!["AQ".into()],
        };
        let scoped = ScopedGroup::sign(
            &owner,
            peer.public_key(),
            group,
            ScopedGroupKind::Events,
            &serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let packet = owner
            .seal(peer.public_key(), Payload::ScopedGroup(scoped))
            .unwrap();
        let id = packet.id;
        outbox
            .enqueue_group(&owner, packet, Some(&body), 1000, 32)
            .unwrap();
        let mut next = outbox.document.clone();
        next.entries[0].group_scope = Some(group);
        assert!(Outbox::validate(&next, owner.id()).is_err());
        outbox.commit(next).unwrap();
        assert_eq!(file_version(&outbox), u64::from(VERSION_GROUP_SCOPES));
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 1001).unwrap();
        assert_eq!(reopened.document.entries[0].group_scope, Some(group));
        assert_eq!(
            reopened.group_room(peer.id(), 1001, 32),
            GROUP_LIVE_PER_PEER - 1
        );
        assert!(reopened.secure_entries(peer.id(), 1001).is_empty());
        reopened.attempt(id, 1001, None).unwrap();
        assert!(reopened.begin_transmission(id, 1001).unwrap());
        assert!(
            !reopened
                .confirm_at(id, peer.id(), Uuid::new_v4(), 1001)
                .unwrap()
        );
    }

    #[test]
    fn hello_entries_are_marked_and_only_they_raise_the_file_version() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let message = outbox.enqueue(packet(&owner, &peer), 60_000, 1000).unwrap();
        assert_eq!(message["kind"], "message");
        assert_eq!(file_version(&outbox), 4, "an ordinary file keeps version 4");
        let hello = packet(&owner, &peer);
        let id = hello.id;
        let queued = outbox.enqueue_hello(hello, MAX_TTL_MS, 1000, 16).unwrap();
        assert_eq!(queued["kind"], "hello");
        assert_eq!(file_version(&outbox), 6);
        let list = outbox.list();
        assert_eq!(list["entries"][0]["kind"], "message");
        assert_eq!(list["entries"][1]["kind"], "hello");
        // A message entry carries no kind field on disk, a hello entry does.
        let text = fs::read_to_string(&outbox.path).unwrap();
        assert_eq!(text.matches("\"kind\":\"hello\"").count(), 1);
        assert_eq!(text.matches("\"kind\"").count(), 1);
        // Survives a restart with its kind.
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(reopened.list()["entries"][1]["kind"], "hello");
        let entries = reopened.hello_entries(2000);
        assert_eq!(entries.len(), 1);
        assert!(entries[0].live && !entries[0].delivered);
        assert_eq!(entries[0].id, id);
        assert_eq!(entries[0].recipient, peer.id());
        // Cancelled: no longer live; forgetting it drops the file back to version 4.
        reopened.cancel(id).unwrap();
        assert!(!reopened.hello_entries(2000)[0].live);
        reopened.forget(id).unwrap();
        assert_eq!(file_version(&reopened), 4);
        assert!(reopened.hello_entries(2000).is_empty());
    }

    #[test]
    fn a_hello_entry_in_an_old_version_or_with_a_mailbox_or_inner_is_refused() {
        let (_directory, owner, peer, mut outbox) = fixture();
        outbox
            .enqueue_hello(packet(&owner, &peer), MAX_TTL_MS, 1000, 0)
            .unwrap();
        rewrite(&outbox, |d| d["version"] = json!(5));
        let error = Outbox::open(outbox.path.clone(), owner.id(), 2000)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("invalid outbox hello entry"), "{error}");
        rewrite(&outbox, |d| d["version"] = json!(6));
        rewrite(&outbox, |d| d["entries"][0]["kind"] = json!("other"));
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
    }

    #[test]
    fn a_starving_hello_offer_stops_deferring_after_two_minutes() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let start = 10_000;
        let hello = packet(&owner, &peer);
        let hello_id = hello.id;
        outbox.enqueue_hello(hello, MAX_TTL_MS, start, 16).unwrap();
        // 16 other contacts with waiting messages that keep failing and backing off.
        let mut msg_ids = Vec::new();
        for i in 0..16 {
            let other = Identity::generate().unwrap();
            let msg = packet(&owner, &other);
            msg_ids.push(msg.id);
            outbox.enqueue(msg, 60 * 60 * 1000, start + 10 + i).unwrap();
        }
        // Before HELLO_DEFER_MAX_MS, messages go ahead of the older due Hello.
        let mut now = start + 100;
        for _ in 0..16 {
            let next = outbox.ready(now).unwrap().unwrap();
            assert_eq!(next.kind, EntryKind::Message);
            outbox
                .attempt(next.packet.id, now, Some(Failure::NoRoute))
                .unwrap();
            now += 2_000;
        }
        // Just short of 2 minutes past the Hello's due time: still defers to a due message.
        let just_before = start + HELLO_DEFER_MAX_MS - 1;
        let next = outbox.ready(just_before).unwrap().unwrap();
        assert_eq!(next.kind, EntryKind::Message);
        // Keep a message freshly due right at the 2-minute mark too.
        outbox
            .attempt(next.packet.id, just_before, Some(Failure::NoRoute))
            .unwrap();
        // At HELLO_DEFER_MAX_MS past the Hello's due time, it sorts by due time again and wins.
        let at_limit = start + HELLO_DEFER_MAX_MS;
        let next = outbox.ready(at_limit).unwrap().unwrap();
        assert_eq!(next.kind, EntryKind::Hello);
        assert_eq!(next.packet.id, hello_id);
        // After a failed try moves its next_attempt_ms forward, it defers behind due messages again.
        outbox
            .attempt(hello_id, at_limit, Some(Failure::NoRoute))
            .unwrap();
        let after_retry = at_limit + 5_000;
        let next = outbox.ready(after_retry).unwrap().unwrap();
        assert_eq!(next.kind, EntryKind::Message);
    }

    #[test]
    fn hellos_never_take_the_last_reserved_slots_and_live_means_still_recoverable() {
        let (_directory, owner, peer, mut outbox) = fixture();
        for _ in 0..CAPACITY - 3 {
            outbox.enqueue(packet(&owner, &peer), 60_000, 1000).unwrap();
        }
        assert_eq!(outbox.free_slots(), 3);
        // 3 free slots, 2 must stay free: exactly one hello fits.
        outbox
            .enqueue_hello(packet(&owner, &peer), MAX_TTL_MS, 1000, 2)
            .unwrap();
        assert!(
            outbox
                .enqueue_hello(packet(&owner, &peer), MAX_TTL_MS, 1000, 2)
                .is_err()
        );
        assert_eq!(outbox.free_slots(), 2);
        // A hello that waited out its lifetime unconfirmed is no longer live.
        let id = outbox.hello_entries(1000)[0].id;
        let mut sent = Outbox::open(outbox.path.clone(), owner.id(), 1000).unwrap();
        sent.attempt(id, 1000, None).unwrap();
        assert!(sent.begin_transmission(id, 1000).unwrap());
        sent.unconfirmed(id, Failure::ReceiptTimeout).unwrap();
        assert!(sent.hello_entries(1000 + MAX_TTL_MS - 1)[0].live);
        assert!(!sent.hello_entries(1000 + MAX_TTL_MS)[0].live);
        // Delivered by receipt: reported as delivered, not live.
        sent.confirm(id, peer.id(), Uuid::new_v4()).unwrap();
        let entry = sent.hello_entries(2000)[0];
        assert!(entry.delivered && !entry.live);
    }

    #[test]
    fn preempting_removes_only_live_hellos_and_every_worker_path_tolerates_it() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let message = packet(&owner, &peer);
        let message_id = message.id;
        outbox.enqueue(message, 60_000, 1000).unwrap();
        // A message is never preempted, whatever its state.
        assert!(!outbox.preempt_hello(message_id, 1000).unwrap());
        // An unknown id and a finished hello are not removed either.
        assert!(!outbox.preempt_hello(Uuid::new_v4(), 1000).unwrap());
        let mut ids = Vec::new();
        for _ in 0..3 {
            let hello = packet(&owner, &peer);
            ids.push(hello.id);
            outbox.enqueue_hello(hello, MAX_TTL_MS, 1000, 0).unwrap();
        }
        // States: queued, in flight, unconfirmed: all preemptable.
        outbox.attempt(ids[1], 1000, None).unwrap();
        assert!(outbox.begin_transmission(ids[1], 1000).unwrap());
        outbox.attempt(ids[2], 1000, None).unwrap();
        assert!(outbox.begin_transmission(ids[2], 1000).unwrap());
        outbox.unconfirmed(ids[2], Failure::ReceiptTimeout).unwrap();
        for id in &ids {
            assert!(outbox.preempt_hello(*id, 1000).unwrap());
            assert!(!outbox.preempt_hello(*id, 1000).unwrap(), "already gone");
        }
        assert_eq!(outbox.list()["entries"].as_array().unwrap().len(), 1);
        assert_eq!(file_version(&outbox), 4);
        // The worker may still hold any of those ids: no call errors or changes anything.
        for id in &ids {
            outbox.attempt(*id, 2000, Some(Failure::NoRoute)).unwrap();
            assert!(!outbox.begin_transmission(*id, 2000).unwrap());
            outbox.unconfirmed(*id, Failure::WriteFailed).unwrap();
            outbox.note_failure(*id, Failure::ConnectFailed).unwrap();
            assert!(!outbox.query_attempt(*id, 2000, None).unwrap());
            outbox.query_failed(*id).unwrap();
            assert!(!outbox.redelivery_attempt(*id, 2000, None).unwrap());
            outbox.redelivery_failed(*id).unwrap();
            assert!(!outbox.confirm(*id, peer.id(), Uuid::new_v4()).unwrap());
        }
        assert_eq!(outbox.list()["entries"].as_array().unwrap().len(), 1);
        // An entry that exists but is not queued still reports the old error.
        outbox.attempt(message_id, 2000, None).unwrap();
        assert!(outbox.begin_transmission(message_id, 2000).unwrap());
        assert!(outbox.attempt(message_id, 3000, None).is_err());
        // A delivered hello is not live and is not preempted.
        let hello = packet(&owner, &peer);
        let hello_id = hello.id;
        outbox.enqueue_hello(hello, MAX_TTL_MS, 1000, 0).unwrap();
        outbox.attempt(hello_id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(hello_id, 1000).unwrap());
        outbox.confirm(hello_id, peer.id(), Uuid::new_v4()).unwrap();
        assert!(!outbox.preempt_hello(hello_id, 1000).unwrap());
    }

    fn secure_query() -> Payload {
        Payload::secure(
            &pathweft_core::ratchet::Header {
                ratchet_pub: [3; 32],
                pn: 0,
                n: 5,
                init: None,
            },
            &[7; 40],
        )
    }

    #[test]
    fn a_secure_receipt_request_is_stored_once_per_entry_and_makes_a_version_seven_file() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let plain = packet(&owner, &peer);
        let secure = packet(&owner, &peer);
        let (plain_id, secure_id) = (plain.id, secure.id);
        outbox.enqueue(plain, 60_000, 1000).unwrap();
        outbox
            .enqueue_inner(&owner, secure, &inner_payload("s"), 60_000, 1000, None)
            .unwrap();
        // Unknown ids have no plan; a plain entry never keeps a Secure query.
        assert!(outbox.query_plan(Uuid::new_v4(), 1000).is_none());
        let plan = outbox.query_plan(plain_id, 1000).unwrap();
        assert!(!plan.secure);
        assert!(outbox.store_query(plain_id, secure_query()).is_err());
        let plan = outbox.query_plan(secure_id, 1000).unwrap();
        assert!(
            plan.secure && !plan.eligible && plan.minted.is_none(),
            "queued, not unconfirmed"
        );
        assert!(
            outbox
                .store_query(
                    secure_id,
                    Payload::Receipt {
                        message_id: Uuid::new_v4()
                    }
                )
                .is_err(),
            "only a Secure payload is kept"
        );
        assert_eq!(file_version(&outbox), 5);
        // Unconfirmed makes it eligible; the first stored query wins.
        outbox.attempt(secure_id, 1000, None).unwrap();
        outbox.begin_transmission(secure_id, 1000).unwrap();
        outbox.unconfirmed(secure_id, Failure::WriteFailed).unwrap();
        let plan = outbox.query_plan(secure_id, 2000).unwrap();
        assert!(plan.eligible && plan.minted.is_none());
        assert!(outbox.store_query(secure_id, secure_query()).unwrap());
        assert_eq!(file_version(&outbox), 7);
        let bytes = fs::read(&outbox.path).unwrap();
        let other = Payload::secure(
            &pathweft_core::ratchet::Header {
                ratchet_pub: [4; 32],
                pn: 0,
                n: 6,
                init: None,
            },
            &[8; 40],
        );
        assert!(!outbox.store_query(secure_id, other).unwrap());
        assert_eq!(fs::read(&outbox.path).unwrap(), bytes);
        let restarted = Outbox::open(outbox.path.clone(), owner.id(), 3000).unwrap();
        let plan = restarted.query_plan(secure_id, 3000).unwrap();
        assert_eq!(
            serde_json::to_vec(&plan.minted.unwrap()).unwrap(),
            serde_json::to_vec(&secure_query()).unwrap()
        );
        // Expired entries are not eligible.
        assert!(
            !restarted
                .query_plan(secure_id, 10_000_000)
                .unwrap()
                .eligible
        );
        // An older version, or a query on an entry without an inner payload, is refused.
        for version in [1, 4, 5, 6] {
            rewrite(&restarted, |d| d["version"] = json!(version));
            assert!(Outbox::open(restarted.path.clone(), owner.id(), 3000).is_err());
            fs::write(&restarted.path, &bytes).unwrap();
        }
        rewrite(&restarted, |d| {
            d["entries"][1].as_object_mut().unwrap().remove("inner");
        });
        assert!(Outbox::open(restarted.path.clone(), owner.id(), 3000).is_err());
        fs::write(&restarted.path, &bytes).unwrap();
        assert!(Outbox::open(restarted.path.clone(), owner.id(), 3000).is_ok());
    }

    // ----- slice 4a part 1: an entry's message id (the inner id) -----------------------------------

    /// Queue an entry whose envelope id is `packet.id` and whose message id is a different one.
    fn enqueue_as(outbox: &mut Outbox, owner: &Identity, peer: &Identity) -> (Uuid, Uuid) {
        let p = packet(owner, peer);
        let (packet_id, message_id) = (p.id, Uuid::new_v4());
        outbox
            .enqueue_inner_as(
                owner,
                p,
                message_id,
                &inner_payload("by message id"),
                60_000,
                1000,
                None,
            )
            .unwrap();
        (packet_id, message_id)
    }

    #[test]
    fn an_entry_with_a_message_id_is_named_by_either_id_and_makes_a_version_eight_file() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let (packet_id, message_id) = enqueue_as(&mut outbox, &owner, &peer);
        assert_eq!(file_version(&outbox), 8);
        assert_eq!(outbox.list()["entries"][0]["message_id"], json!(message_id));
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(raw["entries"][0]["message_id"], json!(message_id));
        assert_eq!(raw["entries"][0]["packet"]["id"], json!(packet_id));
        // The saved payload is bound to the message id and readable by either id.
        for id in [message_id, packet_id] {
            assert_eq!(
                outbox.read_inner(id, &owner).unwrap(),
                Some(inner_payload("by message id"))
            );
        }
        assert!(outbox.read_inner(Uuid::new_v4(), &owner).is_err());
        // The worker names the envelope.
        outbox.attempt(packet_id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(packet_id, 1000).unwrap());
        outbox.unconfirmed(packet_id, Failure::WriteFailed).unwrap();
        // Receipt queries name the message id (and either works, for the bookkeeping).
        let plan = outbox.query_plan(message_id, 2000).unwrap();
        assert!(plan.secure && plan.eligible && plan.minted.is_none());
        assert_eq!(plan.queries_sent, 0);
        assert!(outbox.store_query(message_id, secure_query()).unwrap());
        assert_eq!(
            file_version(&outbox),
            8,
            "the message id wins over the query"
        );
        assert!(outbox.query_attempt(message_id, 2000, None).unwrap());
        assert!(outbox.query_attempt(packet_id, 3000, None).unwrap());
        let plan = outbox.query_plan(message_id, 3000).unwrap();
        assert_eq!(plan.queries_sent, 2);
        assert!(plan.minted.is_some());
        outbox.query_failed(message_id).unwrap();
        assert_eq!(
            outbox.list()["entries"][0]["last_query_error"],
            json!("query_send_failed")
        );
        // It survives a restart.
        let mut restarted = Outbox::open(outbox.path.clone(), owner.id(), 4000).unwrap();
        assert_eq!(
            restarted.list()["entries"][0]["message_id"],
            json!(message_id)
        );
        // A receipt names the message id; the wrong sender confirms nothing.
        assert!(
            !restarted
                .confirm(message_id, owner.id(), Uuid::new_v4())
                .unwrap()
        );
        let receipt_id = Uuid::new_v4();
        assert!(
            restarted
                .confirm(message_id, peer.id(), receipt_id)
                .unwrap()
        );
        assert_eq!(restarted.list()["entries"][0]["state"], "delivered");
        assert_eq!(
            restarted.list()["entries"][0]["receipt_id"],
            json!(receipt_id)
        );
        assert!(
            !restarted
                .confirm(message_id, peer.id(), Uuid::new_v4())
                .unwrap()
        );
        // Forgetting by the message id removes it, and the file goes back to an older version.
        restarted.forget(message_id).unwrap();
        assert_eq!(file_version(&restarted), 4);
    }

    #[test]
    fn confirm_cancel_and_forget_take_either_id() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let (packet_id, message_id) = enqueue_as(&mut outbox, &owner, &peer);
        outbox.attempt(packet_id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(packet_id, 1000).unwrap());
        // Cancel only applies to queued entries; a queued one is cancelled by the message id.
        assert!(outbox.cancel(message_id).is_err(), "in flight");
        assert!(
            outbox
                .confirm(message_id, peer.id(), Uuid::new_v4())
                .unwrap()
        );
        let (_d, owner2, peer2, mut other) = fixture();
        let (packet2, message2) = enqueue_as(&mut other, &owner2, &peer2);
        let summary = other.cancel(message2).unwrap();
        assert_eq!(summary["message_id"], json!(message2));
        assert_eq!(summary["state"], "cancelled");
        other.forget(packet2).unwrap();
        assert!(other.list()["entries"].as_array().unwrap().is_empty());
    }

    /// A new text holds a question back until it has been tried once (`features.rs`).
    #[test]
    fn a_text_is_leaving_until_it_was_tried() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let (id, to) = (p.id, p.destination);
        assert!(!outbox.text_leaving(to));
        outbox
            .enqueue_inner(&owner, p, &inner_payload("first"), 60_000, 1000, None)
            .unwrap();
        assert!(outbox.text_leaving(to));
        outbox.document.entries[0].attempts = 1;
        assert!(!outbox.text_leaving(to), "tried: entry {id} now only waits");
    }

    #[test]
    fn entries_without_a_message_id_behave_and_serialise_as_before() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let p = packet(&owner, &peer);
        let id = p.id;
        outbox
            .enqueue_inner(&owner, p, &inner_payload("same id"), 60_000, 1000, None)
            .unwrap();
        assert_eq!(file_version(&outbox), 5, "no message_id, no bump");
        let raw = fs::read_to_string(&outbox.path).unwrap();
        assert!(!raw.contains("message_id"));
        assert_eq!(outbox.list()["entries"][0]["message_id"], json!(id));
        // `enqueue_inner_as` with the packet's own id is the same entry.
        let q = packet(&owner, &peer);
        let qid = q.id;
        outbox
            .enqueue_inner_as(
                &owner,
                q,
                qid,
                &inner_payload("same id"),
                60_000,
                1000,
                None,
            )
            .unwrap();
        assert_eq!(file_version(&outbox), 5);
        assert!(
            !fs::read_to_string(&outbox.path)
                .unwrap()
                .contains("message_id")
        );
        assert!(outbox.query_plan(id, 1000).is_some());
    }

    #[test]
    fn a_message_id_needs_a_version_eight_file_an_inner_payload_and_a_unique_other_id() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let (packet_id, message_id) = enqueue_as(&mut outbox, &owner, &peer);
        let second = packet(&owner, &peer);
        let second_id = second.id;
        outbox.enqueue(second, 60_000, 1000).unwrap();
        let pristine = fs::read(&outbox.path).unwrap();
        for version in [1, 4, 5, 6, 7] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            let error = Outbox::open(outbox.path.clone(), owner.id(), 2000)
                .err()
                .unwrap();
            assert!(
                error.to_string().contains("invalid outbox message id"),
                "version {version}: {error}"
            );
            fs::write(&outbox.path, &pristine).unwrap();
        }
        for bad in [
            json!(Uuid::nil()),
            json!(packet_id),
            json!(second_id),
            json!("nope"),
        ] {
            rewrite(&outbox, |d| d["entries"][0]["message_id"] = bad.clone());
            assert!(
                Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err(),
                "{bad}"
            );
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // On an entry of the plain second one (no inner payload), or one carrying a Hello.
        rewrite(&outbox, |d| {
            d["entries"][1]["message_id"] = json!(message_id)
        });
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::write(&outbox.path, &pristine).unwrap();
        rewrite(&outbox, |d| d["entries"][0]["kind"] = json!("hello"));
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::write(&outbox.path, &pristine).unwrap();
        // The saved payload is bound to the message id: another id fails to open it.
        rewrite(&outbox, |d| {
            d["entries"][0]["message_id"] = json!(Uuid::new_v4())
        });
        let moved = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert!(moved.read_inner(packet_id, &owner).is_err());
        fs::write(&outbox.path, &pristine).unwrap();
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_ok());
    }

    #[test]
    fn app_entries_persist_in_version_ten_isolate_listings_and_enforce_bounds() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let other_peer = Identity::generate().unwrap();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let notes: AppChannel = "org.example.notes".parse().unwrap();

        let owner_pkt = packet(&owner, &peer);
        outbox.enqueue(owner_pkt.clone(), 60_000, 1000).unwrap();
        outbox
            .enqueue_hello(packet(&owner, &peer), MAX_TTL_MS, 1000, 0)
            .unwrap();
        assert_eq!(file_version(&outbox), 6);

        let mut app_pkt = owner
            .seal(
                peer.public_key(),
                Payload::AppText {
                    channel: chat.clone(),
                    text: "queued app text".into(),
                },
            )
            .unwrap();
        app_pkt.remaining_hops = 3;
        let app_id = app_pkt.id;
        let (owner_summary, app_summary) = outbox
            .enqueue_app(app_pkt.clone(), chat.clone(), MAX_WAIT_MS, 1000)
            .unwrap();
        assert_eq!(file_version(&outbox), 10);
        assert_eq!(owner_summary["channel"], json!(chat));
        assert_eq!(owner_summary["hops"], 3);
        assert_eq!(app_summary["message_id"], json!(app_id));
        assert_eq!(app_summary["hops"], 3);
        assert_eq!(
            app_summary["expires_at_ms"],
            json!(1000 + MAX_WAIT_MS),
            "app entry accepts 7-day lifetime"
        );
        assert!(app_summary.get("channel").is_none());
        assert!(app_summary.get("kind").is_none());

        let mut notes_pkt = owner
            .seal(
                peer.public_key(),
                Payload::AppText {
                    channel: notes.clone(),
                    text: "other app".into(),
                },
            )
            .unwrap();
        notes_pkt.remaining_hops = 2;
        outbox
            .enqueue_app(notes_pkt.clone(), notes.clone(), 60_000, 1000)
            .unwrap();

        let mut ungranted_pkt = owner
            .seal(
                other_peer.public_key(),
                Payload::AppText {
                    channel: chat.clone(),
                    text: "ungranted contact".into(),
                },
            )
            .unwrap();
        ungranted_pkt.remaining_hops = 4;
        outbox
            .enqueue_app(ungranted_pkt.clone(), chat.clone(), 60_000, 1000)
            .unwrap();

        // Reload and verify app_list shows only the app's own granted entries.
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        let chat_entries = reopened.app_list(&chat, &[peer.id()])["entries"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(chat_entries.len(), 1);
        assert_eq!(chat_entries[0]["message_id"], json!(app_id));
        assert_eq!(chat_entries[0]["hops"], 3);

        let notes_entries = reopened.app_list(&notes, &[peer.id()])["entries"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(notes_entries.len(), 1);
        assert_eq!(notes_entries[0]["message_id"], json!(notes_pkt.id));
        assert!(
            reopened.app_list(&chat, &[])["entries"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // Removing all app entries returns the file to its previous version.
        for id in [app_id, notes_pkt.id, ungranted_pkt.id] {
            reopened.cancel(id).unwrap();
            reopened.forget(id).unwrap();
        }
        assert_eq!(file_version(&reopened), 6);
        reopened.cancel(owner_pkt.id).unwrap();
        reopened.forget(owner_pkt.id).unwrap();
        assert_eq!(file_version(&reopened), 6);

        // Out-of-bounds lifetimes and hops are rejected.
        let mut zero_hops = packet(&owner, &peer);
        zero_hops.remaining_hops = 0;
        assert!(
            reopened
                .enqueue_app(zero_hops, chat.clone(), 60_000, 3000)
                .is_err()
        );
        let mut too_many_hops = packet(&owner, &peer);
        too_many_hops.remaining_hops = DEFAULT_HOPS + 1;
        assert!(
            reopened
                .enqueue_app(too_many_hops, chat.clone(), 60_000, 3000)
                .is_err()
        );
        assert!(
            reopened
                .enqueue_app(packet(&owner, &peer), chat.clone(), MIN_TTL_MS - 1, 3000)
                .is_err()
        );
        assert!(
            reopened
                .enqueue_app(packet(&owner, &peer), chat.clone(), MAX_WAIT_MS + 1, 3000)
                .is_err()
        );
        // The owner's own messages take up to 7 days since the 4 Dec 2026 follow-ups.
        assert!(
            reopened
                .enqueue(packet(&owner, &peer), MAX_WAIT_MS + 1, 3000)
                .is_err()
        );
    }

    #[test]
    fn an_owner_message_may_live_seven_days_and_a_hello_may_not() {
        let (_directory, owner, peer, mut outbox) = fixture();
        // A 24-hour owner message keeps the old file version.
        outbox
            .enqueue(packet(&owner, &peer), MAX_TTL_MS, 1000)
            .unwrap();
        assert_eq!(file_version(&outbox), 4);
        // Up to 7 days is accepted, one millisecond more is refused, and so is less than a second.
        let long = packet(&owner, &peer);
        let long_id = long.id;
        let summary = outbox.enqueue(long, MAX_WAIT_MS, 1000).unwrap();
        assert_eq!(
            summary["expires_at_ms"].as_u64().unwrap() - summary["created_at_ms"].as_u64().unwrap(),
            604_800_000
        );
        assert!(
            outbox
                .enqueue(packet(&owner, &peer), MAX_WAIT_MS + 1, 1000)
                .is_err()
        );
        assert!(
            outbox
                .enqueue(packet(&owner, &peer), MIN_TTL_MS - 1, 1000)
                .is_err()
        );
        assert!(outbox.check_room(MAX_WAIT_MS, None, None).is_ok());
        assert!(outbox.check_room(MAX_WAIT_MS + 1, None, None).is_err());
        // Only a version 11 file may hold it, so an older binary refuses the file instead of
        // failing on the expiry.
        assert_eq!(file_version(&outbox), 11);
        let reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        assert!(
            reopened
                .document
                .entries
                .iter()
                .any(|e| e.packet.id == long_id)
        );
        let pristine = fs::read(&outbox.path).unwrap();
        for version in [4, 10] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // Forgetting the long entry returns the file to version 4.
        let mut reopened = reopened;
        reopened.cancel(long_id).unwrap();
        reopened.forget(long_id).unwrap();
        assert_eq!(file_version(&reopened), 4);
        // A forward-secrecy hello is still limited to 24 hours.
        assert!(
            reopened
                .enqueue_hello(packet(&owner, &peer), MAX_TTL_MS + 1, 1000, 0)
                .is_err()
        );
    }

    #[test]
    fn contact_mailbox_outbox_version_and_shared_reserve() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let reserve = outbox.free_slots() / 2;
        let now = 1000;
        for _ in 0..outbox.free_slots() - reserve - 1 {
            outbox.enqueue(packet(&owner, &peer), 60_000, now).unwrap();
        }
        let update = packet(&owner, &peer);
        outbox
            .enqueue_contact_mailbox(&owner, update.clone(), None, now, reserve)
            .unwrap();
        assert_eq!(outbox.free_slots(), reserve);
        assert_eq!(file_version(&outbox), u64::from(VERSION_CONTACT_MAILBOX));
        assert!(
            outbox
                .enqueue_contact_mailbox(&owner, packet(&owner, &peer), None, now, reserve)
                .is_err()
        );
        assert!(!outbox.direct_gave_up(update.id, now));
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), now).unwrap();
        assert_eq!(
            reopened
                .contact_mailbox_entry(peer.id())
                .unwrap()
                .message_id(),
            update.id
        );
        reopened.remove_contact_mailbox(peer.id()).unwrap();
        assert_eq!(reopened.free_slots(), reserve + 1);
    }

    #[test]
    fn contact_mailbox_target_change_preserves_accepted_copy_and_drop_stamp() {
        let (_directory, owner, peer, mut outbox) = fixture();
        for (round, accepted) in [false, true].into_iter().enumerate() {
            let original = packet(&owner, &peer);
            let id = original.id;
            outbox.enqueue(original.clone(), 60_000, 1000).unwrap();
            for _ in 0..DIRECT_GIVE_UP_TRIES {
                outbox.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
            }
            let deposit = drop_off_deposit(&original, &peer);
            if accepted {
                outbox.force_accepted_drop_off(id, deposit, 2000);
            } else {
                assert!(outbox.attach_deposit(id, deposit, 2000).unwrap());
            }
            outbox.abandon_changed_deposit(id, 3000).unwrap();
            let entry = entry_of(&outbox, id).unwrap();
            assert_eq!(entry.mailbox.is_some(), accepted);
            assert_eq!(entry.drop_off_ms, Some(2000));
            // Round 2 is stamped 1001, one past round 1's 1000: a text written in the
            // same millisecond as the previous one for this contact never stamps before
            // it (third review item 1), so its expiry is one millisecond later too.
            assert_eq!(entry.lifetime(), (61_000 + round as u64, 60_000));
            assert!(!outbox.direct_gave_up(id, 3000));
        }
    }

    fn drop_off_deposit(owner_packet: &Envelope, peer: &Identity) -> Deposit {
        let relay = MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        Deposit::new(relay, Uuid::new_v4(), peer.public_key(), owner_packet).unwrap()
    }

    #[test]
    fn a_waiting_message_gets_a_deposit_only_once_direct_delivery_gave_up() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let owner_packet = packet(&owner, &peer);
        let owner_id = owner_packet.id;
        outbox.enqueue(owner_packet.clone(), 60_000, 1000).unwrap();
        let app_packet = packet(&owner, &peer);
        let app_id = app_packet.id;
        outbox
            .enqueue_app(app_packet.clone(), chat.clone(), MAX_WAIT_MS, 1000)
            .unwrap();
        let hello_packet = packet(&owner, &peer);
        let hello_id = hello_packet.id;
        outbox
            .enqueue_hello(hello_packet.clone(), 60_000, 1000, 0)
            .unwrap();

        // Five failed tries are not "given up"; the sixth is, but only for a missing route or a
        // failed connection.
        for _ in 0..5 {
            for id in [owner_id, app_id, hello_id] {
                outbox.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
            }
        }
        assert!(!outbox.direct_gave_up(owner_id, 2000));
        for id in [owner_id, app_id, hello_id] {
            outbox
                .attempt(id, 2000, Some(Failure::ConnectFailed))
                .unwrap();
        }
        assert!(outbox.direct_gave_up(owner_id, 2000));
        assert!(outbox.direct_gave_up(app_id, 2000));
        assert!(
            !outbox.direct_gave_up(hello_id, 2000),
            "a forward-secrecy hello is never left at a mailbox"
        );
        assert!(!outbox.direct_gave_up(owner_id, 1000 + 60_000), "expired");
        assert!(
            !outbox
                .attach_deposit(hello_id, drop_off_deposit(&hello_packet, &peer), 2000)
                .unwrap()
        );
        // A different failure is not "given up", however many tries.
        rewrite(&outbox, |_| {});
        let mut other = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        other
            .attempt(owner_id, 2000, Some(Failure::RecipientNotPinned))
            .unwrap();
        assert!(!other.direct_gave_up(owner_id, 2000));

        // The deposit is attached once, to the entry it was built for.
        assert!(
            !outbox
                .attach_deposit(Uuid::new_v4(), drop_off_deposit(&owner_packet, &peer), 2000)
                .unwrap()
        );
        assert!(
            outbox
                .attach_deposit(owner_id, drop_off_deposit(&owner_packet, &peer), 2000)
                .unwrap()
        );
        assert!(
            !outbox
                .attach_deposit(owner_id, drop_off_deposit(&owner_packet, &peer), 2000)
                .unwrap(),
            "a second deposit is refused"
        );
        assert!(
            outbox
                .attach_deposit(app_id, drop_off_deposit(&app_packet, &peer), 2000)
                .unwrap()
        );
        assert!(!outbox.direct_gave_up(owner_id, 2000), "has a deposit now");

        // Only a version 12 file may hold an entry the node dropped off (it carries the drop-off
        // time).
        assert_eq!(file_version(&outbox), 12);
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        let list = reopened.list();
        let app_row = list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == app_id.to_string())
            .unwrap();
        assert_eq!(app_row["dropped_off"], true);
        assert!(app_row.get("mailbox").is_none());
        let owner_row = list["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["message_id"] == owner_id.to_string())
            .unwrap();
        assert!(owner_row["mailbox"]["relay_result"].is_null());
        assert!(owner_row.get("dropped_off").is_none());
        let app_view = reopened.app_list(&chat, &[peer.id()]).to_string();
        assert!(app_view.contains(&app_id.to_string()));
        assert!(!app_view.contains("mailbox") && !app_view.contains("dropped_off"));
        let pristine = fs::read(&outbox.path).unwrap();
        for version in [4, 10, 11] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // The worker now takes the entry to the mailbox rather than retrying direct delivery.
        let ready = reopened.ready(2000 + 60_000_000).unwrap().unwrap();
        assert!(ready.mailbox.is_some());

        // An unconfirmed message counts after six receipt queries and redeliveries.
        let (_d2, owner2, peer2, mut second) = fixture();
        let p = packet(&owner2, &peer2);
        let id = p.id;
        second.enqueue(p, 60_000, 1000).unwrap();
        let set = |second: &mut Outbox, queries: u32, redeliveries: u32| {
            let entry = &mut second.document.entries[0];
            entry.state = DeliveryState::Unconfirmed;
            entry.receipt_queries = queries;
            entry.redeliveries = redeliveries;
        };
        set(&mut second, 1, 4);
        assert!(!second.direct_gave_up(id, 2000));
        set(&mut second, 1, 5);
        assert!(second.direct_gave_up(id, 2000));
        for finished in [
            DeliveryState::Delivered,
            DeliveryState::Cancelled,
            DeliveryState::Expired,
        ] {
            second.document.entries[0].state = finished;
            assert!(!second.direct_gave_up(id, 2000));
        }
    }

    #[test]
    fn a_deposit_the_relay_never_accepted_is_given_up_after_the_fallback_and_never_attached_again()
    {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let owner_packet = packet(&owner, &peer);
        let app_packet = packet(&owner, &peer);
        let accepted_packet = packet(&owner, &peer);
        let (owner_id, app_id, accepted_id) = (owner_packet.id, app_packet.id, accepted_packet.id);
        outbox
            .enqueue(owner_packet.clone(), MAX_WAIT_MS, 1000)
            .unwrap();
        outbox
            .enqueue_app(app_packet.clone(), chat.clone(), MAX_WAIT_MS, 1000)
            .unwrap();
        outbox
            .enqueue(accepted_packet.clone(), MAX_WAIT_MS, 1000)
            .unwrap();
        for id in [owner_id, app_id, accepted_id] {
            for _ in 0..6 {
                outbox.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
            }
        }
        // An older file has no drop-off stamp, so the file stays at its old version until one exists.
        let before = file_version(&outbox);
        assert!(before < 12);
        for (id, p) in [
            (owner_id, &owner_packet),
            (app_id, &app_packet),
            (accepted_id, &accepted_packet),
        ] {
            assert!(
                outbox
                    .attach_deposit(id, drop_off_deposit(p, &peer), 10_000)
                    .unwrap()
            );
        }
        assert_eq!(file_version(&outbox), 12);
        // The relay accepted one deposit: it is kept for good.
        outbox.begin_mailbox_attempt(accepted_id, 10_000).unwrap();
        outbox
            .finish_mailbox_attempt(accepted_id, Some(DepositResult::Stored))
            .unwrap();

        // Just under 24 hours: nothing changes. At 24 hours: only the unaccepted ones are given up.
        let day = DROP_OFF_FALLBACK_MS;
        assert!(
            outbox
                .abandon_stale_deposits(10_000 + day - 1)
                .unwrap()
                .is_empty()
        );
        let mut changed = outbox.abandon_stale_deposits(10_000 + day).unwrap();
        changed.sort();
        let mut expected = vec![
            (owner_id, owner_packet.destination),
            (app_id, app_packet.destination),
        ];
        expected.sort();
        assert_eq!(changed, expected);
        let list = outbox.list();
        let row = |id: Uuid| {
            list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["message_id"] == id.to_string())
                .unwrap()
                .clone()
        };
        assert!(row(owner_id).get("mailbox").is_none());
        assert_eq!(row(app_id)["dropped_off"], false);
        assert!(row(accepted_id).get("mailbox").is_some());
        // The state and counters stay; the entry is not "given up" again, so no second deposit.
        assert_eq!(row(owner_id)["attempts"], 6);
        assert!(!outbox.direct_gave_up(owner_id, 10_000 + day));
        assert!(
            !outbox
                .attach_deposit(
                    owner_id,
                    drop_off_deposit(&owner_packet, &peer),
                    10_000 + day
                )
                .unwrap()
        );
        // The stamp survives a restart; an older version number is refused.
        let reopened = Outbox::open(outbox.path.clone(), owner.id(), 10_000 + day).unwrap();
        assert!(!reopened.direct_gave_up(owner_id, 10_000 + day));
        let pristine = fs::read(&outbox.path).unwrap();
        for version in [4, 10, 11] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // Not once the entry has expired.
        let (_d2, owner2, peer2, mut second) = fixture();
        let p = packet(&owner2, &peer2);
        let id = p.id;
        second.enqueue(p.clone(), 60_000, 1000).unwrap();
        for _ in 0..6 {
            second.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
        }
        assert!(
            second
                .attach_deposit(id, drop_off_deposit(&p, &peer2), 2000)
                .unwrap()
        );
        second.set_drop_off_fallback_ms(1000);
        assert!(
            second
                .abandon_stale_deposits(1000 + 60_000)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cancelling_a_contacts_waiting_messages_leaves_other_contacts_and_finished_entries() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let other = Identity::generate().unwrap();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let to_peer = packet(&owner, &peer);
        let to_peer_app = packet(&owner, &peer);
        let delivered = packet(&owner, &peer);
        let to_other = packet(&owner, &other);
        let ids = (to_peer.id, to_peer_app.id, delivered.id, to_other.id);
        outbox.enqueue(to_peer, 60_000, 1000).unwrap();
        outbox.enqueue_app(to_peer_app, chat, 60_000, 1000).unwrap();
        outbox.enqueue(delivered, 60_000, 1000).unwrap();
        outbox.enqueue(to_other, 60_000, 1000).unwrap();
        outbox.attempt(ids.2, 1500, None).unwrap();
        outbox.begin_transmission(ids.2, 1500).unwrap();
        outbox.confirm(ids.2, peer.id(), Uuid::new_v4()).unwrap();
        assert_eq!(
            outbox.cancel_waiting_for_contact(peer.id(), 2000).unwrap(),
            2
        );
        let list = outbox.list();
        let state = |id: Uuid| {
            list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["message_id"] == id.to_string())
                .unwrap()["state"]
                .clone()
        };
        assert_eq!(state(ids.0), "cancelled");
        assert_eq!(state(ids.1), "cancelled");
        assert_eq!(state(ids.2), "delivered");
        assert_eq!(state(ids.3), "queued");
        assert_eq!(
            outbox.cancel_waiting_for_contact(peer.id(), 2000).unwrap(),
            0
        );
    }

    #[test]
    fn a_re_encryption_that_meets_a_newly_attached_deposit_leaves_the_entry_for_the_next_pass() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let original = packet(&owner, &peer);
        let id = original.id;
        outbox
            .enqueue_inner(
                &owner,
                original.clone(),
                &inner_payload("sealed"),
                60_000,
                1000,
                None,
            )
            .unwrap();
        for _ in 0..6 {
            outbox.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
        }
        // The caller read the entry before the node attached a deposit: no deposit in its copy.
        let stale = packet(&owner, &peer);
        let stale_id = stale.id;
        assert!(
            outbox
                .attach_deposit(id, drop_off_deposit(&original, &peer), 2000)
                .unwrap()
        );
        let before = fs::read(&outbox.path).unwrap();
        assert!(
            !outbox
                .replace_envelope(id, stale, None, 2000, false)
                .unwrap()
        );
        assert_eq!(fs::read(&outbox.path).unwrap(), before, "nothing changed");
        // The next pass sees the deposit and replaces the envelope and its copy together.
        let fresh = packet(&owner, &peer);
        let fresh_id = fresh.id;
        let deposit = drop_off_deposit(&fresh, &peer);
        assert!(
            outbox
                .replace_envelope(id, fresh, Some(deposit), 2000, false)
                .unwrap()
        );
        assert!(outbox.read_inner(fresh_id, &owner).unwrap().is_some());
        assert!(outbox.read_inner(stale_id, &owner).is_err());
        let ready = outbox.ready(2000).unwrap().unwrap();
        assert_eq!(ready.packet.id, fresh_id);
        assert!(ready.mailbox.is_some_and(|d| d.result.is_none()));
    }

    #[test]
    fn a_re_encryption_after_an_accepted_automatic_drop_off_makes_no_new_copy() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let original = packet(&owner, &peer);
        let id = original.id;
        outbox
            .enqueue_inner(
                &owner,
                original.clone(),
                &inner_payload("sealed"),
                60_000,
                1000,
                None,
            )
            .unwrap();
        for _ in 0..6 {
            outbox.attempt(id, 2000, Some(Failure::NoRoute)).unwrap();
        }
        assert!(
            outbox
                .attach_deposit(id, drop_off_deposit(&original, &peer), 2000)
                .unwrap()
        );
        assert!(outbox.begin_mailbox_attempt(id, 2000).unwrap());
        outbox
            .finish_mailbox_attempt(id, Some(DepositResult::Stored))
            .unwrap();
        assert!(outbox.secure_entries(peer.id(), 2000)[0].accepted_automatic_deposit);
        // The re-encryption pass that still carries a copy (it read the entry earlier) is refused.
        let fresh = packet(&owner, &peer);
        let fresh_id = fresh.id;
        assert!(
            !outbox
                .replace_envelope(
                    id,
                    fresh.clone(),
                    Some(drop_off_deposit(&fresh, &peer)),
                    3000,
                    false
                )
                .unwrap()
        );
        // The pass that knows about the acceptance replaces the envelope and makes no copy.
        assert!(
            outbox
                .replace_envelope(id, fresh, None, 3000, false)
                .unwrap()
        );
        let ready = outbox.ready(3000).unwrap().unwrap();
        assert_eq!(ready.packet.id, fresh_id);
        assert!(ready.mailbox.is_none(), "no second deposit");
        assert!(!ready.accepted_automatic_deposit());
        // Nothing drops the entry off again and the fallback has nothing to give up.
        assert!(!outbox.direct_gave_up(fresh_id, 4000));
        assert!(
            outbox
                .abandon_stale_deposits(1000 + DROP_OFF_FALLBACK_MS * 3)
                .unwrap()
                .is_empty()
        );
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(raw["version"], VERSION_DROP);
        assert_eq!(raw["entries"][0]["drop_off_ms"], 2000);
        assert!(raw["entries"][0].get("mailbox").is_none());
    }

    #[test]
    fn app_entry_validation_rejects_bad_versions_hops_lifetimes_and_reencryption_changes() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat: AppChannel = "org.example.chat".parse().unwrap();
        let mut p = packet(&owner, &peer);
        p.remaining_hops = 2;
        let id = p.id;
        outbox
            .enqueue_app_inner(
                &owner,
                p,
                &inner_payload("secure app"),
                chat.clone(),
                MAX_WAIT_MS,
                1000,
            )
            .unwrap();
        let pristine = fs::read(&outbox.path).unwrap();

        // Older versions cannot carry channel entries.
        for version in [1, 4, 5, 6, 7, 8, 9] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // Non-app entry cannot carry non-default hops or >24h lifetime without mailbox/channel.
        rewrite(&outbox, |d| {
            d["entries"][0].as_object_mut().unwrap().remove("channel");
        });
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::write(&outbox.path, &pristine).unwrap();

        // Invalid hops on an app entry (0 or > DEFAULT_HOPS) or hello kind are refused.
        for bad_hops in [0, DEFAULT_HOPS + 1] {
            rewrite(&outbox, |d| {
                d["entries"][0]["packet"]["remaining_hops"] = json!(bad_hops);
            });
            assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        rewrite(&outbox, |d| d["entries"][0]["kind"] = json!("hello"));
        assert!(Outbox::open(outbox.path.clone(), owner.id(), 2000).is_err());
        fs::write(&outbox.path, &pristine).unwrap();

        // Re-encryption keeps channel and hop count, and refuses hop mismatches.
        let mut loaded = Outbox::open(outbox.path.clone(), owner.id(), 2000).unwrap();
        let wrong_hops = packet(&owner, &peer); // remaining_hops == DEFAULT_HOPS (8 != 2)
        assert!(
            loaded
                .replace_envelope(id, wrong_hops, None, 2000, false)
                .is_err()
        );
        let mut same_hops = packet(&owner, &peer);
        same_hops.remaining_hops = 2;
        let new_env_id = same_hops.id;
        assert!(
            loaded
                .replace_envelope(id, same_hops, None, 2000, false)
                .unwrap()
        );
        let listed = loaded.app_list(&chat, &[peer.id()]);
        assert_eq!(listed["entries"][0]["message_id"], json!(id));
        assert_eq!(listed["entries"][0]["hops"], 2);
        assert_eq!(file_version(&loaded), 10);
        // Inner payload stays readable by either id.
        assert_eq!(
            loaded.read_inner(new_env_id, &owner).unwrap(),
            Some(inner_payload("secure app"))
        );
    }

    // ---- D-16: caps, cleanup, app cancel and forget, revoke ----

    /// A clock that is set (after `sessions::CLOCK_SET_MS`), for the tests of the 24-hour cleanup.
    const T0: u64 = 1_796_387_000_000;
    const DAY: u64 = APP_FINISHED_KEEP_MS;

    fn channel(name: &str) -> AppChannel {
        name.parse().unwrap()
    }

    fn queue_app(outbox: &mut Outbox, owner: &Identity, peer: &Identity, c: &AppChannel) -> Uuid {
        let p = packet(owner, peer);
        let id = p.id;
        outbox.enqueue_app(p, c.clone(), 60_000, T0).unwrap();
        id
    }

    /// What the worker does before it writes: count the attempt, then commit `in_flight`.
    fn start(outbox: &mut Outbox, id: Uuid, now: u64) {
        outbox.attempt(id, now, None).unwrap();
        assert!(outbox.begin_transmission(id, now).unwrap());
    }

    fn entry_of(outbox: &Outbox, id: Uuid) -> Option<&Entry> {
        outbox.document.entries.iter().find(|e| e.names(id))
    }

    #[test]
    fn the_check_channel_holds_sixteen_and_other_channels_still_eight() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let check: AppChannel = "com.pathweft.app.check".parse().unwrap();
        let chat = channel("org.example.chat");
        assert_eq!(app_outbox_cap(&check), 16);
        assert_eq!(app_outbox_cap(&chat), 8);
        // Sixteen check rows fit; the seventeenth is refused at the channel cap.
        for _ in 0..CHECK_APP_OUTBOX_CAP {
            queue_app(&mut outbox, &owner, &peer, &check);
        }
        let error = outbox
            .check_room(60_000, None, Some(&check))
            .unwrap_err()
            .to_string();
        assert!(error.contains("already has 16 saved sends"), "{error}");
        // While the check channel holds all 16 of its places, two other apps together
        // still get their guaranteed 8 of the 24 all-apps places (4 + 4 here).
        for name in ["org.example.a", "org.example.b"] {
            let other = channel(name);
            for _ in 0..4 {
                queue_app(&mut outbox, &owner, &peer, &other);
            }
        }
        // The 25th app row refuses at the all-apps cap, and the person's 40 places
        // (64 - 24) are untouched below.
        let notes = channel("org.example.notes");
        let error = outbox
            .check_room(60_000, None, Some(&notes))
            .unwrap_err()
            .to_string();
        assert!(error.contains("apps together already hold 24"), "{error}");
        outbox.check_room(60_000, None, None).unwrap();
        for _ in 0..40 {
            outbox.enqueue(packet(&owner, &peer), 60_000, T0).unwrap();
        }
        assert_eq!(outbox.document.entries.len(), CAPACITY);
    }

    #[test]
    fn forget_lets_go_of_unconfirmed_dead_check_rows_but_keeps_listed_ones() {
        // H2: an Unconfirmed check row past its lifetime is done and frees its
        // place, unless the caller still needs it (result not yet saved).
        let (_directory, owner, peer, mut outbox) = fixture();
        let check: AppChannel = "com.pathweft.app.check".parse().unwrap();
        queue_app(&mut outbox, &owner, &peer, &check);
        queue_app(&mut outbox, &owner, &peer, &check);
        let ids: Vec<Uuid> = outbox
            .document
            .entries
            .iter()
            .map(|e| e.message_id())
            .collect();
        for entry in outbox.document.entries.iter_mut() {
            entry.state = DeliveryState::Unconfirmed;
            entry.expires_at_ms = entry.created_at_ms + 1;
            entry.attempts = 1;
            entry.last_attempt_ms = Some(entry.created_at_ms);
        }
        let keep: std::collections::BTreeSet<Uuid> = [ids[0]].into_iter().collect();
        assert_eq!(
            outbox.forget_finished_check_rows_except(&keep).unwrap(),
            1,
            "only the unlisted dead row goes"
        );
        assert!(outbox.document.entries.iter().any(|e| e.names(ids[0])));
        assert_eq!(
            outbox
                .forget_finished_check_rows_except(&std::collections::BTreeSet::new())
                .unwrap(),
            1
        );
        assert!(outbox.document.entries.is_empty());
    }

    #[test]
    fn an_app_holds_at_most_eight_entries_and_all_apps_at_most_twenty_four() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let notes = channel("org.example.notes");
        let mail = channel("org.example.mail");
        let late = channel("org.example.late");
        assert_eq!((APP_OUTBOX_PER_APP, APP_OUTBOX_ALL_APPS), (8, 24));

        // Finished entries count: cancel and forget are the only ways to free a place.
        let mut chat_ids = Vec::new();
        for _ in 0..APP_OUTBOX_PER_APP {
            chat_ids.push(queue_app(&mut outbox, &owner, &peer, &chat));
        }
        outbox.cancel_app(&chat, chat_ids[0], T0).unwrap();
        start(&mut outbox, chat_ids[1], T0);
        outbox
            .confirm_at(chat_ids[1], peer.id(), Uuid::new_v4(), T0)
            .unwrap();
        outbox.ready(T0 + 60_000).unwrap(); // the other six expire
        assert!(
            chat_ids
                .iter()
                .all(|id| entry_of(&outbox, *id).unwrap().is_finished())
        );

        // Over the per-app cap: refused with a clear error, and nothing is saved.
        let before = fs::read(&outbox.path).unwrap();
        let error = outbox
            .enqueue_app(packet(&owner, &peer), chat.clone(), 60_000, T0)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already has 8 saved sends"), "{error}");
        let error = outbox
            .check_room(60_000, None, Some(&chat))
            .unwrap_err()
            .to_string();
        assert!(error.contains("already has 8 saved sends"), "{error}");
        assert_eq!(fs::read(&outbox.path).unwrap(), before);
        assert_eq!(outbox.document.entries.len(), 8);
        // The caps are for apps only: the owner's own check and queue are unaffected.
        outbox.check_room(60_000, None, None).unwrap();
        outbox.enqueue(packet(&owner, &peer), 60_000, T0).unwrap();
        // Another app has its own eight.
        outbox.check_room(60_000, None, Some(&notes)).unwrap();

        // Forgetting one gives the place back.
        outbox.forget_app(&chat, chat_ids[0]).unwrap();
        outbox.check_room(60_000, None, Some(&chat)).unwrap();
        queue_app(&mut outbox, &owner, &peer, &chat);
        assert!(outbox.check_room(60_000, None, Some(&chat)).is_err());

        // All apps together: 8 + 8 + 8 = 24, then a fourth app is refused, whatever its own count.
        for _ in 0..APP_OUTBOX_PER_APP {
            queue_app(&mut outbox, &owner, &peer, &notes);
            queue_app(&mut outbox, &owner, &peer, &mail);
        }
        let app_entries = |o: &Outbox| {
            o.document
                .entries
                .iter()
                .filter(|e| e.channel.is_some())
                .count()
        };
        assert_eq!(app_entries(&outbox), APP_OUTBOX_ALL_APPS);
        let before = fs::read(&outbox.path).unwrap();
        let error = outbox
            .check_room(60_000, Some(2_000), Some(&late))
            .unwrap_err()
            .to_string();
        assert!(error.contains("apps together already hold 24"), "{error}");
        let error = outbox
            .enqueue_app(packet(&owner, &peer), late.clone(), 60_000, T0)
            .unwrap_err()
            .to_string();
        assert!(error.contains("apps together already hold 24"), "{error}");
        assert_eq!(fs::read(&outbox.path).unwrap(), before);
        // The person still has the rest of the 64 places, up to the whole outbox.
        while outbox.document.entries.len() < CAPACITY {
            outbox.enqueue(packet(&owner, &peer), 60_000, T0).unwrap();
        }
        assert_eq!(app_entries(&outbox), APP_OUTBOX_ALL_APPS);
        assert!(outbox.enqueue(packet(&owner, &peer), 60_000, T0).is_err());
        // The caps are not part of the file's validity: a reopened file keeps loading.
        Outbox::open(outbox.path.clone(), owner.id(), T0).unwrap();
    }

    #[test]
    fn a_finished_app_entry_is_stamped_when_it_finishes_and_removed_after_24_hours() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let finish = |outbox: &Outbox, id: Uuid| entry_of(outbox, id).unwrap().finished_at_ms;

        let cancelled = queue_app(&mut outbox, &owner, &peer, &chat);
        let delivered = queue_app(&mut outbox, &owner, &peer, &chat);
        let expired = queue_app(&mut outbox, &owner, &peer, &chat);
        let waiting = queue_app(&mut outbox, &owner, &peer, &chat);
        let unconfirmed = queue_app(&mut outbox, &owner, &peer, &chat);
        let owner_entry = packet(&owner, &peer);
        let owner_id = owner_entry.id;
        outbox.enqueue(owner_entry, 1_000, T0).unwrap();

        outbox.cancel_app(&chat, cancelled, T0 + 10).unwrap();
        start(&mut outbox, delivered, T0 + 20);
        outbox
            .confirm_at(delivered, peer.id(), Uuid::new_v4(), T0 + 30)
            .unwrap();
        start(&mut outbox, unconfirmed, T0 + 40);
        outbox
            .unconfirmed(unconfirmed, Failure::ReceiptTimeout)
            .unwrap();
        assert_eq!(finish(&outbox, cancelled), Some(T0 + 10));
        assert_eq!(finish(&outbox, delivered), Some(T0 + 30));
        assert_eq!(finish(&outbox, waiting), None);
        assert_eq!(finish(&outbox, unconfirmed), None);
        // Expiry is recorded by the pass that expires it, on the clock the outbox uses for expiry.
        outbox.document.entries.iter_mut().for_each(|e| {
            if e.names(expired) {
                e.expires_at_ms = T0 + 100;
            }
        });
        outbox.ready(T0 + 100).unwrap();
        assert_eq!(
            entry_of(&outbox, expired).unwrap().state,
            DeliveryState::Expired
        );
        assert_eq!(finish(&outbox, expired), Some(T0 + 100));
        assert_eq!(file_version(&outbox), 10);
        let saved = fs::read_to_string(&outbox.path).unwrap();
        assert!(saved.contains("finished_at_ms"), "{saved}");

        // Nothing is due before 24 hours have passed; the owner's expired entry never is.
        assert_eq!(outbox.sweep_app_entries(T0 + 10 + DAY - 1).unwrap(), 0);
        assert!(entry_of(&outbox, cancelled).is_some());
        // An unconfirmed entry whose lifetime ended is done: this pass stamped it, and the
        // stamp survives a reload (the file validates with a finish time on it).
        assert_eq!(finish(&outbox, unconfirmed), Some(T0 + 10 + DAY - 1));
        assert_eq!(finish(&outbox, waiting), None);
        Outbox::open(outbox.path.clone(), owner.id(), T0 + 10 + DAY - 1).unwrap();
        // An app cancels only a queued entry, as the owner does.
        outbox
            .cancel_app(&chat, unconfirmed, T0 + 10 + DAY - 1)
            .unwrap_err();
        // 24 hours after each finish time, that entry goes.
        assert_eq!(outbox.sweep_app_entries(T0 + 10 + DAY).unwrap(), 1);
        assert!(entry_of(&outbox, cancelled).is_none());
        assert_eq!(outbox.sweep_app_entries(T0 + 30 + DAY).unwrap(), 1);
        assert_eq!(outbox.sweep_app_entries(T0 + 100 + DAY).unwrap(), 1);
        // The unconfirmed entry goes 24 hours after its stamp. A queued entry and owner entries
        // are never removed.
        assert_eq!(outbox.sweep_app_entries(T0 + 10 * DAY).unwrap(), 1);
        assert!(entry_of(&outbox, unconfirmed).is_none());
        for id in [waiting, owner_id] {
            assert!(entry_of(&outbox, id).is_some());
        }
        assert_eq!(outbox.document.entries.len(), 2);

        // The sweep runs when the file is opened, too. Removing the last app entry that needs
        // version 10 returns the file to an older version.
        outbox.cancel_app(&chat, waiting, T0 + 11 * DAY).unwrap();
        let reopened = Outbox::open(outbox.path.clone(), owner.id(), T0 + 11 * DAY + DAY).unwrap();
        assert!(entry_of(&reopened, waiting).is_none());
        assert_eq!(file_version(&reopened), 4);
        assert_eq!(reopened.document.entries.len(), 1);
    }

    #[test]
    fn nothing_is_removed_while_the_clock_is_not_set_and_old_entries_are_stamped_on_first_sight() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let (a, b) = (
            queue_app(&mut outbox, &owner, &peer, &chat),
            queue_app(&mut outbox, &owner, &peer, &chat),
        );
        // Finished while the clock was not set (1970-ish): no finish time can be recorded.
        outbox.cancel_app(&chat, a, 5_000).unwrap();
        assert_eq!(entry_of(&outbox, a).unwrap().finished_at_ms, None);
        assert_eq!(outbox.sweep_app_entries(5_000).unwrap(), 0);
        assert_eq!(outbox.sweep_app_entries(5_000 + 10 * DAY).unwrap(), 0);
        assert_eq!(entry_of(&outbox, a).unwrap().finished_at_ms, None);
        // The first pass that sees a set clock stamps it (it is not removed that day).
        assert_eq!(outbox.sweep_app_entries(T0).unwrap(), 0);
        assert_eq!(entry_of(&outbox, a).unwrap().finished_at_ms, Some(T0));
        assert_eq!(outbox.sweep_app_entries(T0 + DAY - 1).unwrap(), 0);
        assert_eq!(outbox.sweep_app_entries(T0 + DAY).unwrap(), 1);

        // An entry that finished before the field existed (no `finished_at_ms` in the file) is
        // stamped when the file is opened, and removed 24 hours after that.
        outbox.cancel_app(&chat, b, T0).unwrap();
        rewrite(&outbox, |d| {
            d["entries"][0]
                .as_object_mut()
                .unwrap()
                .remove("finished_at_ms")
                .expect("the entry had a finish time");
        });
        let mut legacy = Outbox::open(outbox.path.clone(), owner.id(), T0 + 5_000).unwrap();
        assert_eq!(
            entry_of(&legacy, b).unwrap().finished_at_ms,
            Some(T0 + 5_000)
        );
        assert!(
            fs::read_to_string(&legacy.path)
                .unwrap()
                .contains("finished_at_ms")
        );
        assert_eq!(legacy.sweep_app_entries(T0 + 5_000 + DAY - 1).unwrap(), 0);
        assert_eq!(legacy.sweep_app_entries(T0 + 5_000 + DAY).unwrap(), 1);
        // A restart with the clock still unset removes nothing either.
        let id = queue_app(&mut legacy, &owner, &peer, &chat);
        legacy.cancel_app(&chat, id, 7_000).unwrap();
        let restarted = Outbox::open(legacy.path.clone(), owner.id(), 9_000).unwrap();
        assert!(entry_of(&restarted, id).is_some());
    }

    #[test]
    fn a_finish_time_is_refused_on_an_owner_entry_in_an_old_version_or_while_waiting() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let app_id = queue_app(&mut outbox, &owner, &peer, &chat);
        outbox.cancel_app(&chat, app_id, T0).unwrap();
        outbox.enqueue(packet(&owner, &peer), 60_000, T0).unwrap();
        let pristine = fs::read(&outbox.path).unwrap();
        // The pristine file loads and carries the finish time on the app entry only.
        Outbox::open(outbox.path.clone(), owner.id(), T0).unwrap();
        let loaded: Value = serde_json::from_slice(&pristine).unwrap();
        assert_eq!(loaded["entries"][0]["finished_at_ms"], json!(T0));
        assert!(loaded["entries"][1].get("finished_at_ms").is_none());

        // On an owner entry (it also is not finished).
        rewrite(&outbox, |d| d["entries"][1]["finished_at_ms"] = json!(T0));
        let error = Outbox::open(outbox.path.clone(), owner.id(), T0)
            .err()
            .unwrap();
        assert!(error.to_string().contains("finish time"), "{error}");
        // On a finished owner entry (an expired one), too.
        rewrite(&outbox, |d| d["entries"][1]["state"] = json!("expired"));
        let error = Outbox::open(outbox.path.clone(), owner.id(), T0)
            .err()
            .unwrap();
        assert!(error.to_string().contains("finish time"), "{error}");
        fs::write(&outbox.path, &pristine).unwrap();

        // In a version below 10 (the entry's channel is refused there too, so both are named).
        for version in [4, 9] {
            rewrite(&outbox, |d| d["version"] = json!(version));
            assert!(Outbox::open(outbox.path.clone(), owner.id(), T0).is_err());
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // On an app entry that is still waiting.
        rewrite(&outbox, |d| d["entries"][0]["state"] = json!("queued"));
        let error = Outbox::open(outbox.path.clone(), owner.id(), T0)
            .err()
            .unwrap();
        assert!(error.to_string().contains("finish time"), "{error}");
        fs::write(&outbox.path, &pristine).unwrap();
        // A file written before the field existed (an app entry without it) still loads.
        rewrite(&outbox, |d| {
            d["entries"][0]
                .as_object_mut()
                .unwrap()
                .remove("finished_at_ms");
        });
        Outbox::open(outbox.path.clone(), owner.id(), 1000).unwrap();
    }

    #[test]
    fn a_field_only_a_newer_version_has_is_refused_in_an_older_file_even_when_null() {
        let (_directory, owner, peer, mut outbox) = fixture();
        outbox.enqueue(packet(&owner, &peer), 60_000, T0).unwrap();
        let pristine = fs::read(&outbox.path).unwrap();
        // `drop_off_ms` (version 12) in a version 11 file, and below.
        for version in [4, 11] {
            rewrite(&outbox, |d| {
                d["version"] = json!(version);
                d["entries"][0]["drop_off_ms"] = Value::Null;
            });
            let error = Outbox::open(outbox.path.clone(), owner.id(), T0)
                .err()
                .unwrap();
            assert!(error.to_string().contains("drop-off time"), "{error}");
            fs::write(&outbox.path, &pristine).unwrap();
        }
        // `finished_at_ms` (version 10) in a version 9 file.
        rewrite(&outbox, |d| {
            d["version"] = json!(9);
            d["entries"][0]["finished_at_ms"] = Value::Null;
        });
        let error = Outbox::open(outbox.path.clone(), owner.id(), T0)
            .err()
            .unwrap();
        assert!(error.to_string().contains("finish time"), "{error}");
        fs::write(&outbox.path, &pristine).unwrap();
        // An empty field in the version that has it is read as before.
        rewrite(&outbox, |d| {
            d["version"] = json!(12);
            d["entries"][0]["drop_off_ms"] = Value::Null;
        });
        Outbox::open(outbox.path.clone(), owner.id(), T0).unwrap();
    }

    #[test]
    fn an_app_cancels_and_forgets_only_its_own_entries_and_others_look_unknown() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let notes = channel("org.example.notes");
        let mine = queue_app(&mut outbox, &owner, &peer, &chat);
        let theirs = queue_app(&mut outbox, &owner, &peer, &notes);
        let owner_entry = packet(&owner, &peer);
        let owner_id = owner_entry.id;
        outbox.enqueue(owner_entry, 60_000, T0).unwrap();

        // Another app's entry, an owner entry and a made-up id all answer the same way.
        let unknown = outbox
            .cancel_app(&chat, Uuid::new_v4(), T0)
            .unwrap_err()
            .to_string();
        assert_eq!(unknown, "unknown outbox message");
        for other in [theirs, owner_id] {
            assert_eq!(
                outbox.cancel_app(&chat, other, T0).unwrap_err().to_string(),
                unknown
            );
            assert_eq!(
                outbox.forget_app(&chat, other).unwrap_err().to_string(),
                unknown
            );
        }
        assert_eq!(
            outbox
                .forget_app(&chat, Uuid::new_v4())
                .unwrap_err()
                .to_string(),
            unknown
        );
        assert_eq!(
            entry_of(&outbox, theirs).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(
            entry_of(&outbox, owner_id).unwrap().state,
            DeliveryState::Queued
        );

        // Forget needs a finished entry; cancel needs a waiting, unsent one (the owner's rules).
        assert!(outbox.forget_app(&chat, mine).is_err());
        let cancelled = outbox.cancel_app(&chat, mine, T0).unwrap();
        assert_eq!(cancelled["state"], "cancelled");
        assert_eq!(cancelled["message_id"], json!(mine));
        assert!(
            cancelled.get("channel").is_none(),
            "the app's view has no channel"
        );
        assert!(outbox.cancel_app(&chat, mine, T0).is_err());
        assert_eq!(
            outbox.forget_app(&chat, mine).unwrap(),
            json!({"forgotten":mine})
        );
        assert!(entry_of(&outbox, mine).is_none());
        assert_eq!(
            outbox.forget_app(&chat, mine).unwrap_err().to_string(),
            unknown
        );
        // In flight cannot be cancelled by the app (only a queued entry can), nor forgotten.
        let sent = queue_app(&mut outbox, &owner, &peer, &chat);
        start(&mut outbox, sent, T0);
        assert!(outbox.cancel_app(&chat, sent, T0).is_err());
        assert!(outbox.forget_app(&chat, sent).is_err());
        // An unconfirmed one can be forgotten, as the owner can forget it.
        outbox.unconfirmed(sent, Failure::ReceiptTimeout).unwrap();
        outbox.forget_app(&chat, sent).unwrap();
        // The owner's own cancel and forget still reach every entry, an app's included.
        outbox.cancel(theirs).unwrap();
        outbox.forget(theirs).unwrap();
    }

    #[test]
    fn at_start_only_apps_without_a_grant_lose_their_waiting_entries() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let notes = channel("org.example.notes");
        let revoked = queue_app(&mut outbox, &owner, &peer, &chat);
        let kept = queue_app(&mut outbox, &owner, &peer, &notes);
        let owner_entry = packet(&owner, &peer);
        let owner_id = owner_entry.id;
        outbox.enqueue(owner_entry, 60_000, T0).unwrap();
        let cancelled = outbox
            .cancel_waiting_for_apps_except(|c| c == &notes, T0 + 5)
            .unwrap();
        assert_eq!(cancelled, 1);
        assert_eq!(
            entry_of(&outbox, revoked).unwrap().state,
            DeliveryState::Cancelled
        );
        assert_eq!(
            entry_of(&outbox, kept).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(
            entry_of(&outbox, owner_id).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(
            outbox
                .cancel_waiting_for_apps_except(|c| c == &notes, T0 + 6)
                .unwrap(),
            0
        );
    }

    #[test]
    fn revoking_an_app_cancels_its_waiting_entries_in_every_waiting_state() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let chat = channel("org.example.chat");
        let notes = channel("org.example.notes");
        let queued = queue_app(&mut outbox, &owner, &peer, &chat);
        let in_flight = queue_app(&mut outbox, &owner, &peer, &chat);
        let unconfirmed = queue_app(&mut outbox, &owner, &peer, &chat);
        let delivered = queue_app(&mut outbox, &owner, &peer, &chat);
        let other_app = queue_app(&mut outbox, &owner, &peer, &notes);
        let owner_entry = packet(&owner, &peer);
        let owner_id = owner_entry.id;
        outbox.enqueue(owner_entry, 60_000, T0).unwrap();
        start(&mut outbox, in_flight, T0);
        start(&mut outbox, unconfirmed, T0);
        outbox
            .unconfirmed(unconfirmed, Failure::WriteFailed)
            .unwrap();
        start(&mut outbox, delivered, T0);
        outbox
            .confirm_at(delivered, peer.id(), Uuid::new_v4(), T0 + 1)
            .unwrap();

        assert_eq!(outbox.cancel_waiting_for_app(&chat, T0 + 50).unwrap(), 3);
        for id in [queued, in_flight, unconfirmed] {
            let entry = entry_of(&outbox, id).unwrap();
            assert_eq!(entry.state, DeliveryState::Cancelled);
            assert_eq!(entry.finished_at_ms, Some(T0 + 50));
        }
        // A finished entry keeps its own finish time; other apps and the owner are untouched.
        assert_eq!(
            entry_of(&outbox, delivered).unwrap().finished_at_ms,
            Some(T0 + 1)
        );
        assert_eq!(
            entry_of(&outbox, other_app).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(
            entry_of(&outbox, owner_id).unwrap().state,
            DeliveryState::Queued
        );
        assert_eq!(outbox.cancel_waiting_for_app(&chat, T0 + 60).unwrap(), 0);
        // Nothing the worker does can revive a cancelled entry: a late receipt, a late attempt, a
        // receipt query and a redelivery all leave it cancelled.
        assert!(
            !outbox
                .confirm_at(in_flight, peer.id(), Uuid::new_v4(), T0 + 70)
                .unwrap()
        );
        assert!(!outbox.begin_transmission(queued, T0 + 70).unwrap());
        assert!(!outbox.query_attempt(unconfirmed, T0 + 70, None).unwrap());
        assert!(
            !outbox
                .redelivery_attempt(unconfirmed, T0 + 70, None)
                .unwrap()
        );
        assert!(outbox.attempt(queued, T0 + 70, None).is_err());
        assert!(
            outbox
                .ready(T0 + 70)
                .unwrap()
                .is_some_and(|e| e.names(other_app) || e.names(owner_id))
        );
        for id in [queued, in_flight, unconfirmed] {
            assert_eq!(
                entry_of(&outbox, id).unwrap().state,
                DeliveryState::Cancelled
            );
        }
        // They are removed 24 hours after they were cancelled (the delivered one, finished
        // earlier, goes in the same pass).
        assert_eq!(outbox.sweep_app_entries(T0 + 50 + DAY - 1).unwrap(), 1);
        assert!(entry_of(&outbox, delivered).is_none());
        assert_eq!(outbox.sweep_app_entries(T0 + 50 + DAY).unwrap(), 3);
        assert!(entry_of(&outbox, queued).is_none());
        assert!(entry_of(&outbox, other_app).is_some() && entry_of(&outbox, owner_id).is_some());
    }
    /// Fill `entry` in for the size measurement, in `state`.
    ///
    /// With `synthetic` false, only what the node can produce for that kind of entry:
    /// - An app entry (no mailbox) lives up to 7 days, so a counter reaches at most 20 160 (one try
    ///   every 30 seconds). A queued entry has only `attempts`; once sent, only the FIRST recovery
    ///   pass is a receipt query (`receipt_queries` is at most 1), then it redelivers, so
    ///   `redeliveries` grows. `begin_transmission` clears `last_error`, an unconfirmed entry's
    ///   `last_error` is `receipt_timeout`, `write_failed` or `interrupted` (the longest is 15 characters),
    ///   `confirm` clears every error, and a cancelled entry keeps whatever it had.
    /// - An owner entry with a mailbox deposit (the longest owner shape) lives up to 7 days and never
    ///   redelivers: its receipt queries grow, `redeliveries` stays 0, a stored deposit result means
    ///   `begin_mailbox_attempt` cleared `last_error`, and only the query error can be set.
    ///
    /// With `synthetic` true, an upper bound the node cannot reach: every counter at the file limit
    /// and the longest error text in all three error fields.
    fn fill_entry(entry: &mut Entry, state: DeliveryState, synthetic: bool) {
        entry.state = state;
        let app = entry.channel.is_some();
        if synthetic {
            entry.attempts = 100_000;
            entry.last_attempt_ms = Some(T0 + MAX_WAIT_MS);
            entry.receipt_queries = 100_000;
            entry.redeliveries = 100_000;
            if state == DeliveryState::Delivered {
                entry.receipt_id = Some(Uuid::new_v4());
            } else {
                entry.last_error = Some(Failure::RedeliverySendFailed);
                entry.last_query_error = Some(Failure::RedeliverySendFailed);
                entry.last_redelivery_error = Some(Failure::RedeliverySendFailed);
            }
        } else {
            let counter = 20_160;
            let sent = !matches!(state, DeliveryState::Queued | DeliveryState::Expired);
            if state != DeliveryState::Queued || app {
                entry.attempts = counter;
                entry.last_attempt_ms = Some(T0 + MAX_WAIT_MS);
            }
            if state == DeliveryState::Queued || state == DeliveryState::Expired {
                // Still unsent: only the failures of the connection attempts.
                entry.last_error = Some(Failure::RecipientNotPinned);
            }
            if sent
                && matches!(
                    state,
                    DeliveryState::Unconfirmed
                        | DeliveryState::Cancelled
                        | DeliveryState::Delivered
                )
            {
                // An app entry left at a mailbox by the node (E-16 follow-up) keeps the redeliveries
                // of its direct tries and then queries for its receipt as long as it lives.
                entry.receipt_queries = if app && entry.mailbox.is_none() {
                    1
                } else {
                    counter
                };
                entry.redeliveries = if app { counter } else { 0 };
            }
            match state {
                DeliveryState::Delivered => entry.receipt_id = Some(Uuid::new_v4()),
                DeliveryState::Unconfirmed | DeliveryState::Cancelled => {
                    entry.last_query_error = Some(Failure::RecipientNotPinned);
                    if app {
                        entry.last_error = Some(Failure::ReceiptTimeout);
                        entry.last_redelivery_error = Some(Failure::RedeliverySendFailed);
                    }
                }
                _ => {}
            }
        }
        if let Some(mailbox) = &mut entry.mailbox {
            mailbox.result = Some(DepositResult::Retired);
        }
    }

    /// An outbox with `apps_per_channel` entries on each of three channels (64-character names) and
    /// `owner_entries` owner entries with a mailbox deposit, every entry filled in by [`fill_entry`].
    /// Returns the size of the owner's whole `outbox list` reply (what the control socket frames),
    /// and of one app entry and one owner entry.
    fn listing_bytes(
        apps_per_channel: usize,
        owner_entries: usize,
        state: DeliveryState,
        synthetic: bool,
    ) -> (usize, usize, usize) {
        listing_bytes_with(apps_per_channel, owner_entries, state, synthetic, false)
    }

    /// As [`listing_bytes`]; with `app_deposits` every app entry also carries a mailbox deposit, as
    /// after an automatic drop-off.
    fn listing_bytes_with(
        apps_per_channel: usize,
        owner_entries: usize,
        state: DeliveryState,
        synthetic: bool,
        app_deposits: bool,
    ) -> (usize, usize, usize) {
        let (_directory, owner, peer, mut outbox) = fixture();
        let relay = MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let channels: Vec<AppChannel> = ["a", "b", "c"]
            .iter()
            .map(|c| format!("org.{}{}", "x".repeat(59), c).parse().unwrap())
            .collect();
        assert!(channels.iter().all(|c| c.as_str().len() == 64));
        for channel in &channels {
            for _ in 0..apps_per_channel {
                let mut p = packet(&owner, &peer);
                p.remaining_hops = 5;
                let deposit = app_deposits
                    .then(|| Deposit::new(relay, Uuid::new_v4(), peer.public_key(), &p).unwrap());
                outbox
                    .enqueue_app(p, channel.clone(), MAX_WAIT_MS, T0)
                    .unwrap();
                if let Some(deposit) = deposit {
                    let entry = outbox.document.entries.last_mut().unwrap();
                    entry.mailbox = Some(deposit);
                    entry.drop_off_ms = Some(T0);
                }
            }
        }
        for _ in 0..owner_entries {
            let p = packet(&owner, &peer);
            let deposit = Deposit::new(relay, Uuid::new_v4(), peer.public_key(), &p).unwrap();
            outbox.enqueue_mailbox(p, MAX_WAIT_MS, T0, deposit).unwrap();
        }
        assert_eq!(
            outbox.document.entries.len(),
            apps_per_channel * 3 + owner_entries
        );
        for entry in &mut outbox.document.entries {
            fill_entry(entry, state, synthetic);
        }
        let whole = serde_json::to_vec(&crate::Response::success(outbox.list()))
            .unwrap()
            .len();
        let one = |e: &Entry| serde_json::to_vec(&e.summary()).unwrap().len();
        let app = outbox.document.entries.iter().find(|e| e.channel.is_some());
        let owner = outbox.document.entries.iter().find(|e| e.channel.is_none());
        (whole, app.map_or(0, one), owner.map_or(0, one))
    }

    const STATES: [DeliveryState; 6] = [
        DeliveryState::Queued,
        DeliveryState::InFlight,
        DeliveryState::Unconfirmed,
        DeliveryState::Delivered,
        DeliveryState::Expired,
        DeliveryState::Cancelled,
    ];

    /// D-16 asked whether the owner's `outbox list` still fits the 32 KiB control frame with the
    /// outbox full: 24 app entries (64-character channel names) and 40 owner entries, every entry
    /// in the worst state for size. It does, for every state the node can produce (all 64 entries in
    /// the same state, which is larger than any mix). The size limit is only exceeded by a synthetic
    /// upper bound the node cannot reach, which is measured and held to its 4 Dec 2026 size here so a
    /// change to the listing shows up. See docs/outbox.md and
    /// work/e16-d16-rework-2026-12-04.json for the measured sizes.
    #[test]
    fn the_owners_list_of_a_full_outbox_fits_the_control_frame_in_every_reachable_state() {
        let frame = crate::wire::MAX_FRAME_BYTES;
        let apps = APP_OUTBOX_ALL_APPS / 3;
        let owner = CAPACITY - APP_OUTBOX_ALL_APPS;
        let mut report = vec![];
        let mut worst = (0, DeliveryState::Queued);
        for state in STATES {
            let (whole, app_entry, owner_entry) = listing_bytes(apps, owner, state, false);
            report.push(format!(
                "{state:?} {whole} (app entry {app_entry}, owner entry {owner_entry})"
            ));
            if whole > worst.0 {
                worst = (whole, state);
            }
        }
        // Every app entry left at a mailbox by the node: its `mailbox` result is part of the
        // owner's listing only, and the listing still fits.
        let mut app_deposit_worst = (0, DeliveryState::Queued);
        for state in STATES {
            let (whole, ..) = listing_bytes_with(apps, owner, state, false, true);
            if whole > app_deposit_worst.0 {
                app_deposit_worst = (whole, state);
            }
        }
        println!(
            "24 app entries left at a mailbox + 40 owner entries: worst {} bytes ({:?})",
            app_deposit_worst.0, app_deposit_worst.1
        );
        assert!(
            app_deposit_worst.0 <= frame,
            "app entries with a mailbox deposit do not fit: {:?} is {} bytes, the frame holds {frame}",
            app_deposit_worst.1,
            app_deposit_worst.0
        );
        // The outbox owned entirely by the person, as before D-16 (mailbox entries are the largest).
        let (all_owner, ..) = listing_bytes(0, CAPACITY, DeliveryState::Unconfirmed, false);
        // The synthetic upper bound the node cannot reach.
        let (synthetic, ..) = listing_bytes(apps, owner, DeliveryState::Unconfirmed, true);
        let (synthetic_owner, ..) = listing_bytes(0, CAPACITY, DeliveryState::Unconfirmed, true);
        println!(
            "frame {frame}; 24 app + 40 owner entries, every entry in one state: {}; \
             worst reachable {} bytes ({:?}); 64 owner entries unconfirmed {all_owner}; \
             synthetic upper bound {synthetic} (64 owner entries {synthetic_owner})",
            report.join(", "),
            worst.0,
            worst.1
        );
        assert!(
            worst.0 <= frame,
            "a reachable state does not fit: {:?} is {} bytes, the frame holds {frame}",
            worst.1,
            worst.0
        );
        assert!(all_owner <= frame, "64 owner entries: {all_owner} bytes");
        // Not reachable, and only kept as a tripwire for a change to the listing.
        assert!(synthetic > frame && synthetic <= 35 * 1024, "{synthetic}");
    }
    /// A group-only peer's copies use the same per-peer limit of four live copies (across all
    /// groups) and the same 32-slot reserve as a pinned contact's group copies.
    #[test]
    fn scoped_group_copies_keep_the_peer_limit_and_the_32_slot_reserve() {
        const RESERVE: usize = 32;
        let (_directory, owner, peer, mut outbox) = fixture();
        let group = Identity::generate().unwrap().id();
        let other_group = Identity::generate().unwrap().id();
        for n in 0..GROUP_LIVE_PER_PEER {
            // Rows of two groups, and a pinned-style group copy, share the one limit.
            let queued = packet(&owner, &peer);
            if n == 3 {
                outbox
                    .enqueue_group(&owner, queued, None, 1000, RESERVE)
                    .unwrap();
            } else {
                let scope = if n == 0 { group } else { other_group };
                outbox
                    .enqueue_scoped_group(queued, scope, 1000, RESERVE)
                    .unwrap();
            }
        }
        assert_eq!(outbox.group_room(peer.id(), 1000, RESERVE), 0);
        assert!(
            outbox
                .enqueue_scoped_group(packet(&owner, &peer), group, 1000, RESERVE)
                .is_err(),
            "a fifth live copy for one peer must be refused"
        );
        // Other peers fill the outbox up to the reserve and no further.
        for _ in 0..CAPACITY {
            let other = Identity::generate().unwrap();
            while outbox.group_room(other.id(), 1000, RESERVE) > 0 {
                outbox
                    .enqueue_scoped_group(packet(&owner, &other), group, 1000, RESERVE)
                    .unwrap();
            }
        }
        assert_eq!(outbox.free_slots(), RESERVE);
        let fresh = Identity::generate().unwrap();
        assert!(
            outbox
                .enqueue_scoped_group(packet(&owner, &fresh), group, 1000, RESERVE)
                .is_err(),
            "the last 32 slots stay free of scoped copies"
        );
        // The owner's own messages still use the reserved slots.
        for _ in 0..RESERVE {
            outbox
                .enqueue(packet(&owner, &fresh), 60_000, 1000)
                .unwrap();
        }
        assert_eq!(outbox.free_slots(), 0);
    }

    /// E-55: the receipt for a message can arrive while the message waits to be sent again, because
    /// it was encrypted again for a new session. The receiver answers every later copy with the
    /// same receipt, which then counts as a repeat, so this first one must not be lost.
    #[test]
    fn a_receipt_counts_while_its_message_waits_to_be_sent_again() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let original = packet(&owner, &peer);
        let id = original.id;
        outbox
            .enqueue_inner(
                &owner,
                original,
                &inner_payload("sealed"),
                60_000,
                1000,
                None,
            )
            .unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        let again = packet(&owner, &peer);
        let envelope = again.id;
        assert!(
            outbox
                .replace_envelope(id, again, None, 1500, false)
                .unwrap()
        );
        assert_eq!(outbox.list()["entries"][0]["state"], "queued");
        // The worker has read the entry, and then the receipt arrives.
        let held = outbox.ready(1500).unwrap().unwrap();
        assert_eq!(held.packet.id, envelope);
        let stranger = Identity::generate().unwrap();
        let receipt = Uuid::new_v4();
        assert!(!outbox.confirm(id, stranger.id(), receipt).unwrap());
        assert!(outbox.confirm(id, peer.id(), receipt).unwrap());
        assert_eq!(outbox.list()["entries"][0]["state"], "delivered");
        // So the worker has nothing to send, and that is no error.
        outbox.attempt(envelope, 1500, None).unwrap();
        assert!(!outbox.begin_transmission(envelope, 1500).unwrap());
        assert!(outbox.ready(60_000).unwrap().is_none());
        let path = outbox.path.clone();
        drop(outbox);
        let mut outbox = Outbox::open(path, owner.id(), 2000).unwrap();
        assert_eq!(outbox.list()["entries"][0]["state"], "delivered");
        // A cancelled message stays cancelled, whatever arrives later.
        let other = packet(&owner, &peer);
        let cancelled = other.id;
        outbox.enqueue(other, 60_000, 2000).unwrap();
        outbox.cancel(cancelled).unwrap();
        assert!(!outbox.confirm(cancelled, peer.id(), receipt).unwrap());
    }

    /// A receipt finishes a scoped row only for its own group and its own peer, and a personal
    /// receipt never does.
    #[test]
    fn a_receipt_confirms_a_scoped_row_only_inside_its_own_group() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let group = Identity::generate().unwrap().id();
        let other_group = Identity::generate().unwrap().id();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        outbox.enqueue_scoped_group(queued, group, 1000, 0).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        let stranger = Identity::generate().unwrap();
        let receipt = Uuid::new_v4();
        // Another group, another peer, and a personal receipt: none of them finishes the row.
        assert!(
            !outbox
                .confirm_scoped(id, peer.id(), other_group, receipt, 1001)
                .unwrap()
        );
        assert!(
            !outbox
                .confirm_scoped(id, stranger.id(), group, receipt, 1001)
                .unwrap()
        );
        assert!(!outbox.confirm(id, peer.id(), receipt).unwrap());
        assert_eq!(outbox.list()["entries"][0]["state"], "in_flight");
        // Its own group does, also while the row waits to be sent again (E-55).
        outbox.unwritten(id, Failure::WriteFailed).unwrap();
        assert_eq!(outbox.list()["entries"][0]["state"], "queued");
        assert!(
            outbox
                .confirm_scoped(id, peer.id(), group, receipt, 1001)
                .unwrap()
        );
        assert_eq!(outbox.list()["entries"][0]["state"], "delivered");
    }

    /// A send that began but wrote nothing goes back to the queue; one that may have written
    /// stays unconfirmed. `unwritten` touches only an in-flight row.
    #[test]
    fn an_unwritten_send_goes_back_to_the_queue() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let group = Identity::generate().unwrap().id();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        outbox.enqueue_scoped_group(queued, group, 1000, 0).unwrap();
        // A queued row is left alone.
        outbox.unwritten(id, Failure::GroupLinkUnavailable).unwrap();
        assert_eq!(outbox.list()["entries"][0]["state"], "queued");
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        assert_eq!(outbox.list()["entries"][0]["state"], "in_flight");
        outbox.unwritten(id, Failure::GroupLinkUnavailable).unwrap();
        let row = &outbox.list()["entries"][0];
        assert_eq!(row["state"], "queued");
        assert_eq!(row["last_error"], "group_link_unavailable");
        // It can start again.
        outbox.attempt(id, 1001, None).unwrap();
        assert!(outbox.begin_transmission(id, 1001).unwrap());
        outbox.unconfirmed(id, Failure::WriteFailed).unwrap();
        assert_eq!(outbox.list()["entries"][0]["state"], "unconfirmed");
        outbox.unwritten(id, Failure::GroupLinkUnavailable).unwrap();
        assert_eq!(outbox.list()["entries"][0]["state"], "unconfirmed");
    }

    /// An unconfirmed scoped row at `2000` (written once at `1000`, no receipt): the state the
    /// recovery rounds of E-38 start from. Returns the row's id.
    fn unconfirmed_scoped(outbox: &mut Outbox, owner: &Identity, peer: &Identity) -> Uuid {
        let group = Identity::generate().unwrap().id();
        let queued = packet(owner, peer);
        let id = queued.id;
        outbox.enqueue_scoped_group(queued, group, 1000, 0).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        outbox.unconfirmed(id, Failure::WriteFailed).unwrap();
        id
    }

    /// E-38 (D-48), review fix: a first send whose seal spent a ratchet step but whose write never
    /// started (the link closed, the route moved) goes back to the queue and is charged a round.
    /// After ten such failures the queued row is not tried again and wakes no one; a personal row
    /// on the same call is only put back, uncharged.
    #[test]
    fn a_scoped_seal_that_was_never_written_is_charged_as_a_round() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let group = Identity::generate().unwrap().id();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        outbox.enqueue_scoped_group(queued, group, 1000, 0).unwrap();
        let mut now = 1000;
        for round in 1..=10_u32 {
            let due = outbox.ready(now).unwrap().expect("the queued row is due");
            assert_eq!(due.packet.id, id);
            outbox.attempt(id, now, None).unwrap();
            assert!(outbox.begin_transmission(id, now).unwrap());
            outbox
                .unwritten_after_scoped_seal(id, Failure::GroupLinkUnavailable, now)
                .unwrap();
            let entry = &outbox.document.entries[0];
            assert_eq!(entry.state, DeliveryState::Queued);
            assert_eq!(entry.scoped_rounds, round);
            if round < 10 {
                // The next try waits the D-48 pause, not the ordinary queue backoff.
                let pause = RESEAL_PAUSES_MS[round as usize];
                assert_eq!(entry.next_attempt_ms, now + pause);
                assert!(outbox.ready(now + pause - 1).unwrap().is_none());
                now += pause;
            }
        }
        let (expires, _) = outbox.document.entries[0].lifetime();
        assert!(outbox.document.entries[0].scoped_retries_exhausted());
        for later in [now, now + 60_000, expires - 1] {
            assert!(outbox.ready(later).unwrap().is_none(), "{later}");
            assert!(outbox.wait_ms(later).is_none(), "{later}");
        }

        let (_directory, owner, peer, mut outbox) = fixture();
        let personal = packet(&owner, &peer);
        let id = personal.id;
        outbox.enqueue(personal, 1000, 1000).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        outbox
            .unwritten_after_scoped_seal(id, Failure::GroupLinkUnavailable, 1000)
            .unwrap();
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.state, DeliveryState::Queued);
        assert_eq!(entry.scoped_rounds, 0);
    }

    /// The pause after round `round`: the schedule's entry `round`.
    fn pause_after(round: usize) -> u64 {
        RESEAL_PAUSES_MS[round]
    }

    /// One round as the node runs it: the row is due, the redelivery is counted and the round is
    /// counted.
    fn run_round(outbox: &mut Outbox, id: Uuid, now: u64) {
        let due = outbox.ready(now).unwrap().expect("the row is due");
        assert_eq!(due.packet.id, id);
        assert!(outbox.redelivery_attempt(id, now, None).unwrap());
        assert!(outbox.scoped_round(id, now).unwrap());
    }

    /// E-38 (D-48): a scoped row that is never receipted gets exactly ten rounds, spaced by the
    /// step 3a pauses (5 s covered by the receipt wait, then 15 s, 45 s, 2 min, 5 min, 15 min,
    /// 45 min, 2 h, 6 h, 12 h), and then nothing: no packet, no query, no wake-up.
    #[test]
    fn a_silent_peer_gets_ten_scoped_rounds_on_the_step_3a_pauses_and_then_nothing() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let id = unconfirmed_scoped(&mut outbox, &owner, &peer);
        assert_eq!(RESEAL_PAUSES_MS.len(), 10);
        assert_eq!(MAX_RESEALS, 10);
        assert_eq!(
            RESEAL_PAUSES_MS,
            [
                5_000, 15_000, 45_000, 120_000, 300_000, 900_000, 2_700_000, 7_200_000, 21_600_000,
                43_200_000
            ]
        );
        let mut now = 2000;
        let first = now;
        for round in 1..=10_usize {
            assert!(!outbox.document.entries[0].scoped_retries_exhausted());
            run_round(&mut outbox, id, now);
            assert_eq!(outbox.document.entries[0].scoped_rounds as usize, round);
            if round < 10 {
                // The pause after round `n` is entry `n`: nothing is due a millisecond early,
                // and the 30 s backoff of the ordinary recovery never shortens it.
                let pause = pause_after(round);
                assert!(
                    outbox.ready(now + pause - 1).unwrap().is_none(),
                    "round {round}"
                );
                assert!(
                    outbox.ready(now + pause).unwrap().is_some(),
                    "round {round}"
                );
                now += pause;
            }
        }
        // 15 s + 45 s + 2 min + 5 min + 15 min + 45 min + 2 h + 6 h + 12 h after round 1.
        let spent: u64 = RESEAL_PAUSES_MS[1..].iter().sum();
        assert_eq!(now - first, spent);
        assert!(now - first > 21 * 60 * 60 * 1000 && now - first < 22 * 60 * 60 * 1000);
        // The tenth round was the last. The row stays unconfirmed, takes no work and wakes no one.
        let (expires, _) = outbox.document.entries[0].lifetime();
        assert!(now < expires);
        assert!(outbox.document.entries[0].scoped_retries_exhausted());
        for later in [now, now + 1, now + 60_000, expires - 1] {
            assert!(outbox.ready(later).unwrap().is_none(), "{later}");
            assert!(outbox.wait_ms(later).is_none(), "{later}");
        }
        assert!(!outbox.redelivery_attempt(id, now + 1, None).unwrap());
        assert!(!outbox.scoped_round(id, now + 1).unwrap());
        assert_eq!(outbox.document.entries[0].scoped_rounds, 10);
        let row = &outbox.list()["entries"][0];
        assert_eq!(row["state"], "unconfirmed");
        assert_eq!(row["last_error"], "write_failed");
    }

    /// A late receipt still finishes an exhausted row, and the sweep removes an unfinished one
    /// only at its expiry. Until then it keeps its place in the peer's live limit.
    #[test]
    fn a_receipt_still_finishes_an_exhausted_scoped_row_and_the_sweep_waits_for_expiry() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let id = unconfirmed_scoped(&mut outbox, &owner, &peer);
        let group = outbox.document.entries[0].group_scope.unwrap();
        let mut now = 2000;
        for round in 1..=10_usize {
            run_round(&mut outbox, id, now);
            if round < 10 {
                now += pause_after(round);
            }
        }
        let (expires, _) = outbox.document.entries[0].lifetime();
        assert!(outbox.document.entries[0].scoped_retries_exhausted());
        // Not swept, and still counted against the peer's four live copies.
        assert_eq!(outbox.sweep_group_entries(expires - 1).unwrap(), 0);
        assert_eq!(
            outbox.group_room(peer.id(), expires - 1, 0),
            GROUP_LIVE_PER_PEER - 1
        );
        // The wrong group and a personal receipt do not finish it; the right receipt does.
        let receipt = Uuid::new_v4();
        let other = Identity::generate().unwrap().id();
        assert!(
            !outbox
                .confirm_scoped(id, peer.id(), other, receipt, now)
                .unwrap()
        );
        assert!(!outbox.confirm(id, peer.id(), receipt).unwrap());
        assert!(
            outbox
                .confirm_scoped(id, peer.id(), group, receipt, now + 5)
                .unwrap()
        );
        assert_eq!(outbox.list()["entries"][0]["state"], "delivered");
        assert_eq!(outbox.sweep_group_entries(now + 6).unwrap(), 1);

        // A second row that never gets a receipt is swept when its lifetime ends.
        let id = unconfirmed_scoped(&mut outbox, &owner, &peer);
        let mut now = 2000;
        for round in 1..=10_usize {
            run_round(&mut outbox, id, now);
            if round < 10 {
                now += pause_after(round);
            }
        }
        let (expires, _) = outbox.document.entries[0].lifetime();
        assert_eq!(outbox.sweep_group_entries(expires - 1).unwrap(), 0);
        assert_eq!(outbox.sweep_group_entries(expires).unwrap(), 1);
        assert!(outbox.list()["entries"].as_array().unwrap().is_empty());
    }

    /// The round count is on disk: a restart neither forgets it nor cuts a pause short (a restart
    /// loop must not use up the rounds), and an exhausted row stays exhausted.
    #[test]
    fn the_scoped_round_count_and_pause_survive_a_restart() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let id = unconfirmed_scoped(&mut outbox, &owner, &peer);
        let mut now = 2000;
        for round in 1..=3_usize {
            run_round(&mut outbox, id, now);
            if round < 3 {
                now += pause_after(round);
            }
        }
        let next_due = now + RESEAL_PAUSES_MS[3];
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(raw["version"], VERSION_GROUP_SCOPES);
        assert_eq!(raw["entries"][0]["scoped_rounds"], 3);
        let mut restarted = Outbox::open(outbox.path.clone(), owner.id(), now + 10).unwrap();
        assert_eq!(restarted.document.entries[0].scoped_rounds, 3);
        assert!(restarted.ready(now + 10).unwrap().is_none());
        assert!(restarted.ready(next_due - 1).unwrap().is_none());
        assert!(restarted.ready(next_due).unwrap().is_some());
        // Round 4 .. 10, a restart between each: the count never resets and never overshoots.
        let mut now = next_due;
        for round in 4..=10_usize {
            run_round(&mut restarted, id, now);
            restarted = Outbox::open(outbox.path.clone(), owner.id(), now + 1).unwrap();
            assert_eq!(restarted.document.entries[0].scoped_rounds as usize, round);
            if round < 10 {
                assert!(restarted.ready(now + 2).unwrap().is_none());
                now += pause_after(round);
            }
        }
        assert!(restarted.document.entries[0].scoped_retries_exhausted());
        assert!(restarted.ready(now + 60_000).unwrap().is_none());
        assert!(restarted.wait_ms(now + 60_000).is_none());
        assert!(!restarted.scoped_round(id, now + 60_000).unwrap());
    }

    /// A file written before the field existed loads with no rounds; nothing is written for a row
    /// that has had none, so the file only changes shape once a round is counted.
    #[test]
    fn a_file_without_the_round_count_loads_and_a_fresh_row_writes_none() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let id = unconfirmed_scoped(&mut outbox, &owner, &peer);
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert!(raw["entries"][0].get("scoped_rounds").is_none());
        assert_eq!(raw["version"], VERSION_GROUP_SCOPES);
        // A row that had rounds before, with the field removed by hand, loads with none.
        run_round(&mut outbox, id, 2000);
        rewrite(&outbox, |document| {
            assert_eq!(document["entries"][0]["scoped_rounds"], 1);
            document["entries"][0]
                .as_object_mut()
                .unwrap()
                .remove("scoped_rounds");
        });
        let mut loaded = Outbox::open(outbox.path.clone(), owner.id(), 3000).unwrap();
        assert_eq!(loaded.document.entries[0].scoped_rounds, 0);
        assert!(!loaded.document.entries[0].scoped_retries_exhausted());
        // With no rounds the restart makes it due at once, as it always did.
        let due = loaded.ready(3000).unwrap().unwrap();
        assert_eq!(due.packet.id, id);
        assert!(loaded.scoped_round(id, 3000).unwrap());
        assert_eq!(loaded.document.entries[0].scoped_rounds, 1);
    }

    /// Personal rows, and group copies of a pinned contact (no scope), keep the ordinary recovery:
    /// no round count, no cap, a backoff of at most 30 s. A scoped row's waits for a route or a
    /// link are not rounds either.
    #[test]
    fn personal_and_unscoped_group_rows_and_scoped_waits_are_not_capped() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let personal = packet(&owner, &peer);
        let personal_id = personal.id;
        outbox.enqueue(personal, 24 * 60 * 60 * 1000, 1000).unwrap();
        let pinned = packet(&owner, &peer);
        let pinned_id = pinned.id;
        outbox.enqueue_group(&owner, pinned, None, 1000, 0).unwrap();
        let scoped = unconfirmed_scoped(&mut outbox, &owner, &peer);
        for id in [personal_id, pinned_id] {
            outbox.attempt(id, 1000, None).unwrap();
            assert!(outbox.begin_transmission(id, 1000).unwrap());
            outbox.unconfirmed(id, Failure::WriteFailed).unwrap();
        }
        // Only a scoped row can be given a round.
        assert!(!outbox.scoped_round(personal_id, 2000).unwrap());
        assert!(!outbox.scoped_round(pinned_id, 2000).unwrap());
        let mut now = 2000;
        // Far more than ten recoveries: all three keep coming back within 30 s.
        for _ in 0..25 {
            let mut seen = HashSet::new();
            for _ in 0..3 {
                let due = outbox.ready(now).unwrap().expect("still due");
                assert!(outbox.redelivery_attempt(due.packet.id, now, None).unwrap());
                seen.insert(due.packet.id);
            }
            assert_eq!(seen, HashSet::from([personal_id, pinned_id, scoped]));
            assert!(outbox.ready(now).unwrap().is_none());
            now += 30_000;
        }
        for entry in &outbox.document.entries {
            assert!(!entry.scoped_retries_exhausted());
            assert_eq!(entry.scoped_rounds, 0);
        }
        assert!(outbox.wait_ms(now).is_some());
        let rows = outbox.list();
        for row in rows["entries"].as_array().unwrap() {
            assert_eq!(row["state"], "unconfirmed");
            assert!(row["redeliveries"].as_u64().unwrap() >= 25);
        }
    }

    /// Runs one sent, never receipted row through its whole lifetime on an explicit clock, as
    /// the worker does: the first recovery is a receipt query and every later one a redelivery.
    /// Returns the resend times (first query included) and the pause scheduled after each one.
    fn recovery_to_expiry(outbox: &mut Outbox, id: Uuid, t0: u64) -> (Vec<u64>, Vec<u64>) {
        outbox.attempt(id, t0, None).unwrap();
        assert!(outbox.begin_transmission(id, t0).unwrap());
        let expires = outbox
            .document
            .entries
            .iter()
            .find(|entry| entry.packet.id == id)
            .unwrap()
            .expires_at_ms;
        let mut now = t0 + RECEIPT_WAIT_MS;
        let due = outbox.ready(now).unwrap().expect("the receipt wait ended");
        assert_eq!(due.packet.id, id);
        assert_eq!(due.state, DeliveryState::Unconfirmed);
        let mut times = Vec::new();
        let mut pauses = Vec::new();
        loop {
            let entry = outbox
                .document
                .entries
                .iter()
                .find(|entry| entry.packet.id == id)
                .unwrap();
            assert_eq!(entry.state, DeliveryState::Unconfirmed);
            let counted = if entry.needs_receipt_query() {
                outbox.query_attempt(id, now, None).unwrap()
            } else {
                outbox.redelivery_attempt(id, now, None).unwrap()
            };
            assert!(counted);
            times.push(now);
            let next = outbox
                .document
                .entries
                .iter()
                .find(|entry| entry.packet.id == id)
                .unwrap()
                .next_attempt_ms;
            pauses.push(next.saturating_sub(now));
            if next >= expires {
                break;
            }
            assert!(
                outbox.ready(next - 1).unwrap().is_none(),
                "early resend at {next}"
            );
            let due = outbox.ready(next).unwrap().expect("due at next_attempt_ms");
            assert_eq!(due.packet.id, id);
            assert_eq!(due.state, DeliveryState::Unconfirmed);
            now = next;
        }
        assert!(outbox.ready(expires).unwrap().is_none());
        assert!(outbox.wait_ms(expires).is_none());
        (times, pauses)
    }

    /// E-43: a pinned contact's group control copy keeps the ordinary recovery backoff for its
    /// first hour, then resends only every 10 minutes until its 24-hour lifetime ends:
    /// 262 resends instead of the 2,884 of the ordinary 30-second schedule (see the direct
    /// message test below, which keeps the old timing).
    #[test]
    fn a_pinned_contact_control_copy_slows_to_ten_minute_resends_after_an_hour() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue_group(&owner, queued, None, t0, 0).unwrap();
        let (times, pauses) = recovery_to_expiry(&mut outbox, id, t0);
        let first = times[0];
        assert_eq!(first, t0 + RECEIPT_WAIT_MS);
        assert_eq!(times.len(), 262);
        assert!(times.len() < 300);
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.control_resend_started_ms, Some(first));
        assert_eq!(entry.state, DeliveryState::Unconfirmed);
        let threshold = first + CONTROL_RESEND_CAP_AFTER_MS;
        let first_slow = times.iter().position(|&at| at >= threshold).unwrap();
        assert!(first_slow > 0);
        assert_eq!(first_slow, 124);
        assert!(pauses[..first_slow].iter().all(|&pause| pause <= 30_000));
        assert!(
            pauses[first_slow..]
                .iter()
                .all(|&pause| pause == CONTROL_RESEND_SLOW_MS)
        );
        assert!(pauses.iter().filter(|&&p| p == 30_000).count() > 100);
        // The last resend is before expiry and its next 10-minute deadline is after it.
        assert!(times.last().unwrap() < &entry.expires_at_ms);
        assert!(times.last().unwrap() + CONTROL_RESEND_SLOW_MS >= entry.expires_at_ms);
    }

    /// E-43: a reconnect makes a slow-phase group control copy due at once; the next resend
    /// after that still waits the slow spacing because the resend start is not reset.
    #[test]
    fn a_reconnect_during_the_slow_phase_resends_a_control_copy_at_once() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue_group(&owner, queued, None, t0, 0).unwrap();
        outbox.attempt(id, t0, None).unwrap();
        assert!(outbox.begin_transmission(id, t0).unwrap());
        let mut now = t0 + RECEIPT_WAIT_MS;
        assert!(outbox.ready(now).unwrap().is_some());
        assert!(outbox.query_attempt(id, now, None).unwrap());
        let threshold = now + CONTROL_RESEND_CAP_AFTER_MS;
        loop {
            now = outbox.document.entries[0].next_attempt_ms;
            assert!(outbox.ready(now).unwrap().is_some());
            assert!(outbox.redelivery_attempt(id, now, None).unwrap());
            if now >= threshold {
                break;
            }
        }
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.next_attempt_ms, now + CONTROL_RESEND_SLOW_MS);
        assert_eq!(outbox.wait_ms(now), Some(CONTROL_RESEND_SLOW_MS));
        assert!(outbox.ready(now + 1).unwrap().is_none());
        // A different contact waking up changes nothing, and the row stays waiting.
        let other = Identity::generate().unwrap();
        assert_eq!(outbox.contact_reconnected(other.id(), now + 1).unwrap(), 0);
        assert!(outbox.ready(now + 1).unwrap().is_none());
        // A reconnect to this contact makes the slow row due for this attempt only.
        assert_eq!(outbox.contact_reconnected(peer.id(), now + 1).unwrap(), 1);
        let due = outbox.ready(now + 1).unwrap().expect("due at once");
        assert_eq!(due.packet.id, id);
        assert_eq!(due.state, DeliveryState::Unconfirmed);
        assert!(outbox.redelivery_attempt(id, now + 1, None).unwrap());
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.control_resend_started_ms, Some(t0 + RECEIPT_WAIT_MS));
        assert_eq!(entry.next_attempt_ms, now + 1 + CONTROL_RESEND_SLOW_MS);
    }

    /// E-43: ordinary direct messages keep the scheme they had: the recovery backoff of 1, 2, 4,
    /// 8 and 16 s then 30 s for the whole lifetime, with no slow phase and no new saved field.
    /// This runs two hours (the old schedule gives 2,884 resends over 24 hours).
    #[test]
    fn direct_message_recovery_timing_is_unchanged() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue(queued, MAX_TTL_MS, t0).unwrap();
        outbox.attempt(id, t0, None).unwrap();
        assert!(outbox.begin_transmission(id, t0).unwrap());
        let mut now = t0 + RECEIPT_WAIT_MS;
        assert!(outbox.ready(now).unwrap().is_some());
        let start = now;
        let two_hours = start + 2 * CONTROL_RESEND_CAP_AFTER_MS;
        let mut times = Vec::new();
        let mut pauses = Vec::new();
        loop {
            let entry = &outbox.document.entries[0];
            assert_eq!(entry.state, DeliveryState::Unconfirmed);
            let counted = if entry.needs_receipt_query() {
                outbox.query_attempt(id, now, None).unwrap()
            } else {
                outbox.redelivery_attempt(id, now, None).unwrap()
            };
            assert!(counted);
            times.push(now);
            let next = outbox.document.entries[0].next_attempt_ms;
            pauses.push(next - now);
            if next >= two_hours {
                break;
            }
            assert!(outbox.ready(next).unwrap().is_some());
            now = next;
        }
        assert_eq!(times.len(), 244);
        assert_eq!(&pauses[..6], &[1000, 2000, 4000, 8000, 16000, 30_000]);
        let threshold = start + CONTROL_RESEND_CAP_AFTER_MS;
        let after_hour = times.iter().position(|&at| at >= threshold).unwrap();
        assert!(pauses[after_hour..].iter().all(|&pause| pause == 30_000));
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.control_resend_started_ms, None);
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert!(raw["entries"][0].get("control_resend_started_ms").is_none());
    }

    /// E-43: an outbox file written before the optional resend timestamp existed loads with no
    /// start time; the field is written only once a group control row is resent, with no file
    /// version bump, and a file with the field removed by hand loads as an old file would.
    #[test]
    fn an_old_outbox_file_without_the_control_resend_start_loads() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        outbox.enqueue_group(&owner, queued, None, 1000, 0).unwrap();
        outbox.attempt(id, 1000, None).unwrap();
        assert!(outbox.begin_transmission(id, 1000).unwrap());
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(raw["version"], VERSION_GROUP_LOG);
        assert!(raw["entries"][0].get("control_resend_started_ms").is_none());
        let mut loaded = Outbox::open(outbox.path.clone(), owner.id(), 1500).unwrap();
        assert_eq!(loaded.document.entries[0].control_resend_started_ms, None);
        let due = loaded.ready(1500).unwrap().expect("restart makes it due");
        assert_eq!(due.packet.id, id);
        assert!(loaded.query_attempt(id, 1500, None).unwrap());
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert_eq!(raw["version"], VERSION_GROUP_LOG);
        assert_eq!(raw["entries"][0]["control_resend_started_ms"], 1500);
        rewrite(&loaded, |document| {
            document["entries"][0]
                .as_object_mut()
                .unwrap()
                .remove("control_resend_started_ms");
        });
        let loaded = Outbox::open(loaded.path.clone(), owner.id(), 2000).unwrap();
        assert_eq!(loaded.document.entries[0].control_resend_started_ms, None);
    }

    /// E-43 review: a slow-phase pinned-contact control row keeps both its resend start and its
    /// stored deadline across a restart. A clock that went backwards puts it in the fast phase.
    #[test]
    fn a_slow_contact_control_copy_keeps_its_timestamp_and_deadline_across_a_restart() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue_group(&owner, queued, None, t0, 0).unwrap();
        outbox.attempt(id, t0, None).unwrap();
        assert!(outbox.begin_transmission(id, t0).unwrap());
        let mut now = t0 + RECEIPT_WAIT_MS;
        assert!(outbox.ready(now).unwrap().is_some());
        assert!(outbox.query_attempt(id, now, None).unwrap());
        let threshold = now + CONTROL_RESEND_CAP_AFTER_MS;
        loop {
            now = outbox.document.entries[0].next_attempt_ms;
            assert!(outbox.ready(now).unwrap().is_some());
            assert!(outbox.redelivery_attempt(id, now, None).unwrap());
            if now >= threshold {
                break;
            }
        }
        let stored_start = t0 + RECEIPT_WAIT_MS;
        let deadline = now + CONTROL_RESEND_SLOW_MS;
        assert_eq!(
            outbox.document.entries[0].control_resend_started_ms,
            Some(stored_start)
        );
        assert_eq!(outbox.document.entries[0].next_attempt_ms, deadline);
        let restart = now + 10_000;
        let mut reopened = Outbox::open(outbox.path.clone(), owner.id(), restart).unwrap();
        assert_eq!(
            reopened.document.entries[0].control_resend_started_ms,
            Some(stored_start)
        );
        assert_eq!(reopened.document.entries[0].next_attempt_ms, deadline);
        assert!(reopened.ready(restart).unwrap().is_none());
        assert_eq!(reopened.ready(deadline).unwrap().unwrap().packet.id, id);
        // A clock below the stored resend start is the fast phase: due at once.
        let backward = stored_start - 1;
        let mut rewound = Outbox::open(outbox.path.clone(), owner.id(), backward).unwrap();
        assert_eq!(
            rewound.document.entries[0].control_resend_started_ms,
            Some(stored_start)
        );
        assert_eq!(rewound.document.entries[0].next_attempt_ms, backward);
        assert_eq!(
            rewound
                .ready(backward)
                .unwrap()
                .expect("due in the fast phase")
                .packet
                .id,
            id
        );
    }

    /// E-43 review: an old file saved after a clock correction may carry a resend start before
    /// the row's creation time. It loads, and the field is dropped so the row is in the fast phase.
    #[test]
    fn an_old_control_resend_start_before_creation_loads() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue_group(&owner, queued, None, t0, 0).unwrap();
        let now = t0 + CONTROL_RESEND_CAP_AFTER_MS + 1;
        outbox.force_contact_control_slow(id, now);
        rewrite(&outbox, |document| {
            document["entries"][0]["control_resend_started_ms"] = json!(t0 - 1);
        });
        let loaded = Outbox::open(outbox.path.clone(), owner.id(), now).unwrap();
        assert_eq!(loaded.document.entries[0].control_resend_started_ms, None);
        let raw: Value = serde_json::from_slice(&fs::read(&outbox.path).unwrap()).unwrap();
        assert!(raw["entries"][0].get("control_resend_started_ms").is_none());
    }

    /// E-43 review: a saved resend start at expiry, or on a row never attempted, is dropped on
    /// load instead of refusing the file; the row then validates normally.
    #[test]
    fn other_invalid_control_resend_starts_are_dropped_on_load() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let t0 = 1000;
        outbox.enqueue_group(&owner, queued, None, t0, 0).unwrap();
        let now = t0 + CONTROL_RESEND_CAP_AFTER_MS + 1;
        outbox.force_contact_control_slow(id, now);
        let expires = outbox.document.entries[0].expires_at_ms;
        for (field, value) in [("control_resend_started_ms", expires), ("attempts", 0)] {
            rewrite(&outbox, |document| {
                document["entries"][0][field] = json!(value);
                if field == "attempts" {
                    document["entries"][0]["state"] = json!("queued");
                    document["entries"][0]["control_resend_started_ms"] = json!(t0);
                    document["entries"][0]["last_attempt_ms"] = Value::Null;
                }
            });
            let loaded = Outbox::open(outbox.path.clone(), owner.id(), now).unwrap();
            assert_eq!(loaded.document.entries[0].control_resend_started_ms, None);
        }
    }

    /// E-43 review: a recovery attempt with the clock behind the row's creation still commits;
    /// the resend start is clamped to the creation time.
    #[test]
    fn recovery_with_the_clock_behind_creation_commits() {
        let (_directory, owner, peer, mut outbox) = fixture();
        let queued = packet(&owner, &peer);
        let id = queued.id;
        let created = 10_000;
        outbox
            .enqueue_group(&owner, queued, None, created, 0)
            .unwrap();
        outbox.attempt(id, created, None).unwrap();
        assert!(outbox.begin_transmission(id, created).unwrap());
        outbox.unconfirmed(id, Failure::WriteFailed).unwrap();
        let behind = created - 5_000;
        assert!(outbox.query_attempt(id, behind, None).unwrap());
        let entry = &outbox.document.entries[0];
        assert_eq!(entry.control_resend_started_ms, Some(created));
        assert_eq!(entry.next_attempt_ms, behind + RECOVERY_STEP_MS);
        let loaded = Outbox::open(outbox.path.clone(), owner.id(), created).unwrap();
        assert_eq!(
            loaded.document.entries[0].control_resend_started_ms,
            Some(created)
        );
    }
}
