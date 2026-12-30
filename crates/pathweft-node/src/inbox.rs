use crate::{
    history::{History, Row},
    sessions::Label,
    storage,
};
use anyhow::{Context, Result, bail, ensure};
use pathweft_core::{AppChannel, Envelope, Identity, NodeId, Payload, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) const CAPACITY: usize = 64;
/// Each app channel's share of the inbox (app-interface decision 8, D-7, E-15): at most this many
/// messages and this many bytes (the saved size of its records, checked when a message arrives).
pub(crate) const APP_SHARE_MESSAGES: usize = 16;
pub(crate) const APP_SHARE_BYTES: usize = 512 * 1024;
/// All apps together may use at most this many bytes (owner decision, 4 Dec 2026), so the 16 own
/// places still fit in the 2 MiB file when a contact crafts maximum-size app messages.
pub(crate) const APP_TOTAL_BYTES: usize = 768 * 1024;
/// Places always kept for the person's own (untagged) messages: apps together use the rest.
pub(crate) const OWN_RESERVED: usize = 16;
const APP_PLACES: usize = CAPACITY - OWN_RESERVED;
/// With a history (E-49), the older half of the own messages moves there when this many are here.
const OWN_MOVE_AT: usize = 32;
/// An app's message is deleted this long after it arrived, read or not (decision 8).
pub(crate) const APP_MESSAGE_LIFETIME_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// After each start nothing expires until the node has run this long, so apps can fetch what
/// arrived before a long power-off (owner decision, 4 Dec 2026).
pub(crate) const APP_EXPIRY_START_GRACE: Duration = Duration::from_secs(24 * 60 * 60);
const FORGOTTEN_CAPACITY: usize = 1024;
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Plain entries only: the envelope is saved and decrypted again on read.
const VERSION_ENVELOPE: u8 = 1;
/// May also hold entries that carry `inner`, the payload sealed with the identity's at-rest key.
/// Written only when such an entry exists, so a node that never creates one keeps version 1.
const VERSION_INNER: u8 = 2;
/// May also hold a ratchet `label` on a message record or a forgotten marker, and the
/// `plain_after_secure` flag. Written only while one exists (forward secrecy, slice 3a).
const VERSION_LABEL: u8 = 3;
/// May also hold the sealed `receipt` envelope minted for a `Secure` message (forward secrecy,
/// slice 3b). Written only while one exists.
const VERSION_RECEIPT: u8 = 4;
/// May also hold a `message_id` on a `Secure` record whose inner message id differs from the id of
/// the envelope that carried it (forward secrecy, slice 4a: the inner id is the message id, the
/// outer envelope id is transport only), and `more_labels` on a record or a forgotten marker (the
/// labels of further ciphertexts of the same message). Written only while one exists.
const VERSION_MESSAGE_ID: u8 = 5;
/// May also hold two records (retained or forgotten) with the same message id from different
/// senders: a message is the pair (sender, id), so one contact's id cannot block another
/// contact's message (security review E-1, PENDING S-21). Written only while such a pair exists.
const VERSION_SHARED_ID: u8 = 6;
/// May also hold the `unconfirmed` flag on a `Secure` text that arrived on a restart session the
/// peer had not yet proved (PENDING E-1, forward-secrecy spec section 10). Written only while a
/// flagged record exists.
const VERSION_UNCONFIRMED: u8 = 7;
/// Further ratchet labels remembered per message: a re-encryption of a message is another ratchet
/// message with another label, and a repeat of it must still be recognised as a duplicate.
const MAX_MORE_LABELS: usize = 8;
const STORE_KIND: &str = "inbox";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    packet: Envelope,
    sender_key: PublicKey,
    received_at_ms: u64,
    /// The decrypted payload JSON sealed at rest (version 2). `packet` then only identifies the
    /// message and deduplicates it; the payload is read from here, not from the envelope.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "storage::optional_base64"
    )]
    inner: Option<Vec<u8>>,
    /// The ratchet label `(ratchet_pub, n)` of a `Secure` message (version 3): what makes a
    /// second delivery of the same ratchet message a duplicate even after the session moved on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<Label>,
    /// A plain message that arrived after a `Secure` one from the same contact (version 3).
    #[serde(default, skip_serializing_if = "is_false")]
    plain_after_secure: bool,
    /// The exact sealed envelope of the `Secure` receipt minted for this message (version 4),
    /// stored BEFORE it is first sent. A duplicate is answered with these bytes unchanged, so the
    /// ratchet never takes another step for the same message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Envelope>,
    /// The message id of a `Secure` text when it is not the id of `packet` (version 5): the inner
    /// id is THE message id (listings, reads, forgetting, receipts and duplicates all use it), the
    /// envelope id is transport only. Absent means "the same as `packet.id`".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<Uuid>,
    /// The labels of further ciphertexts of this same message (version 5), oldest first, at most
    /// eight: the original and a re-encryption are two ratchet messages. Only the first delivery
    /// is stored; later ones are duplicates, and their label is remembered here so that a repeat
    /// of such a ciphertext is a duplicate too (answered with the stored receipt).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more_labels: Vec<Label>,
    /// The text arrived on a restart session that was not yet confirmed (version 7). Set once,
    /// when the message is saved, and never changed: promotion of the session does not clear it,
    /// because it records how the message arrived. A record without it means "not unconfirmed".
    #[serde(default, skip_serializing_if = "is_false")]
    unconfirmed: bool,
    // Restore from authenticated ciphertext at startup, and never persist in the clear.
    #[serde(skip)]
    channel: Option<AppChannel>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// True when two records (retained or forgotten) carry the same message id. Pairs are unique, so
/// such records come from different senders.
fn shares_an_id(document: &Document) -> bool {
    let mut ids = HashSet::new();
    !document
        .messages
        .iter()
        .map(Message::id)
        .chain(document.forgotten.iter().map(|m| m.message_id))
        .all(|id| ids.insert(id))
}

impl Message {
    /// The message id: the inner id of a `Secure` text, otherwise the envelope's id.
    fn id(&self) -> Uuid {
        self.message_id.unwrap_or(self.packet.id)
    }

    fn carries(&self, label: &Label) -> bool {
        self.label.as_ref() == Some(label) || self.more_labels.contains(label)
    }

    /// The saved payload: from the at-rest blob when there is one, otherwise by authenticating
    /// the stored envelope again.
    fn payload(&self, owner: &Identity) -> Result<Payload> {
        match &self.inner {
            Some(inner) => storage::open_inner(owner, STORE_KIND, self.id(), inner),
            None => Ok(owner.open(self.sender_key, &self.packet)?),
        }
    }

    fn summary(&self) -> Value {
        let mut result = json!({"message_id":self.id(),"source":self.packet.source,"received_at_ms":self.received_at_ms});
        if let Some(channel) = &self.channel {
            result["channel"] = json!(channel);
        }
        if self.plain_after_secure {
            result["plain_after_secure"] = json!(true);
        }
        if self.unconfirmed {
            result["unconfirmed"] = json!(true);
        }
        result
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    Owner(Option<&'a AppChannel>),
    App {
        channel: &'a AppChannel,
        contacts: &'a [NodeId],
    },
}

impl Scope<'_> {
    fn includes(self, message: &Message) -> bool {
        match self {
            Self::Owner(channel) => message.channel.as_ref() == channel,
            Self::App { channel, contacts } => {
                message.channel.as_ref() == Some(channel)
                    && contacts.contains(&message.packet.source)
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Forgotten {
    /// The message id (the inner id of a `Secure` message).
    message_id: Uuid,
    source: NodeId,
    content_hash: [u8; 32],
    /// The ratchet label of the forgotten `Secure` message (version 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<Label>,
    /// The labels of further ciphertexts of the message (version 5), see `Message::more_labels`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more_labels: Vec<Label>,
}

impl Forgotten {
    fn carries(&self, label: &Label) -> bool {
        self.label.as_ref() == Some(label) || self.more_labels.contains(label)
    }
}

/// A message refused because its app's share of the inbox is full (E-15). It is refused like a
/// full inbox: no receipt, nothing saved, and the sender may deliver it again later.
#[derive(Debug)]
pub(crate) struct ShareFull {
    pub channel: AppChannel,
    pub reason: &'static str,
}

impl fmt::Display for ShareFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "app inbox share full for {} ({}); the app must forget messages first",
            self.channel.as_str(),
            self.reason
        )
    }
}

impl std::error::Error for ShareFull {}

fn record_bytes(message: &Message) -> usize {
    serde_json::to_vec(message).map_or(usize::MAX, |bytes| bytes.len())
}

/// The marker a removed message leaves behind, so a later delivery of it is not stored again.
fn forgotten_marker(removed: Message) -> Forgotten {
    Forgotten {
        message_id: removed.id(),
        source: removed.packet.source,
        content_hash: removed.packet.content_hash(),
        label: removed.label,
        more_labels: removed.more_labels,
    }
}

fn push_forgotten(document: &mut Document, marker: Forgotten) {
    document.forgotten.push(marker);
    if document.forgotten.len() > FORGOTTEN_CAPACITY {
        document.forgotten.remove(0);
    }
}

/// Markers for messages that are about to leave the history. They are saved first: after a crash in
/// between, the start removes the messages they name. An earlier try may have saved some already.
fn mark_older(document: &mut Document, contact: NodeId, gone: Vec<Older>) {
    let marked = document.forgotten.iter().filter(|m| m.source == contact);
    let marked: HashSet<_> = marked.map(|m| m.message_id).collect();
    for older in gone {
        if !marked.contains(&older.message_id) {
            push_forgotten(document, older.marker(contact));
        }
    }
}

/// Remember one more label (oldest dropped past the bound); true when the list changed.
fn remember_label(more: &mut Vec<Label>, label: Label) -> bool {
    if more.contains(&label) {
        return false;
    }
    more.push(label);
    if more.len() > MAX_MORE_LABELS {
        more.remove(0);
    }
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: NodeId,
    messages: Vec<Message>,
    forgotten: Vec<Forgotten>,
}

/// What the inbox holds for the receipt of one message from one contact.
pub(crate) enum ReceiptSlot {
    /// No record (never received, or the owner forgot it).
    Absent,
    /// A plain message: the receipt is the ordinary plain one.
    Plain,
    /// A `Secure` message whose receipt was not minted yet (or whose bytes were lost in a crash).
    Unminted,
    /// A `Secure` message with its stored receipt.
    Stored(Box<Envelope>),
}

#[cfg_attr(test, derive(Debug))]
pub(crate) enum Acceptance {
    New { legacy_text: Option<String> },
    Duplicate,
    Forgotten,
}

/// One of the person's own messages in the history (E-49). It is still a retained message: a repeat
/// of it is a duplicate, and its receipt can be asked for. The envelope is gone.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Older {
    message_id: Uuid,
    received_at_ms: u64,
    content_hash: [u8; 32],
    #[serde(with = "storage::base64_bytes")]
    inner: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<Label>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more_labels: Vec<Label>,
    #[serde(default, skip_serializing_if = "is_false")]
    plain_after_secure: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    unconfirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Envelope>,
}

impl Older {
    fn new(message: &Message, owner: &Identity) -> Result<Self> {
        let inner = match &message.inner {
            Some(inner) => inner.clone(),
            None => storage::seal_inner(
                owner,
                STORE_KIND,
                message.id(),
                &owner.open(message.sender_key, &message.packet)?,
            )?,
        };
        Ok(Self {
            message_id: message.id(),
            received_at_ms: message.received_at_ms,
            content_hash: message.packet.content_hash(),
            inner,
            label: message.label,
            more_labels: message.more_labels.clone(),
            plain_after_secure: message.plain_after_secure,
            unconfirmed: message.unconfirmed,
            receipt: message.receipt.clone(),
        })
    }

    fn carries(&self, label: &Label) -> bool {
        self.label.as_ref() == Some(label) || self.more_labels.contains(label)
    }

    fn marker(self, source: NodeId) -> Forgotten {
        Forgotten {
            message_id: self.message_id,
            source,
            content_hash: self.content_hash,
            label: self.label,
            more_labels: self.more_labels,
        }
    }
}

impl Row for Older {
    fn id(&self) -> Uuid {
        self.message_id
    }

    fn validate(&self, owner: NodeId, contact: NodeId) -> Result<()> {
        storage::check_inner_size(&self.inner)?;
        ensure!(
            self.more_labels.len() <= MAX_MORE_LABELS
                && (self.label.is_some()
                    || (self.more_labels.is_empty() && self.receipt.is_none())),
            "invalid labels in the saved inbox history"
        );
        if let Some(receipt) = &self.receipt {
            receipt.validate()?;
            ensure!(
                receipt.source == owner && receipt.destination == contact,
                "inbox history receipt endpoint mismatch"
            );
        }
        Ok(())
    }
}

/// Where a retained message is.
enum Place {
    Inbox(usize),
    History(NodeId),
}

/// How a message is saved: sealed inner payload or the envelope, its ratchet label, its flag.
struct Stored {
    seal_inner: bool,
    label: Option<Label>,
    plain_after_secure: bool,
    unconfirmed: bool,
}

impl Stored {
    fn envelope(plain_after_secure: bool) -> Self {
        Self {
            seal_inner: false,
            label: None,
            plain_after_secure,
            unconfirmed: false,
        }
    }
}

pub(crate) struct Inbox {
    path: PathBuf,
    document: Document,
    failed: bool,
    /// No app message expires before this point in running time (monotonic, memory only).
    expiry_grace_until: Instant,
    /// App messages expired since the node started, per channel; the app is told in its inbox
    /// reply. Kept in memory only, so a restart loses it.
    expired: HashMap<AppChannel, u64>,
    /// Older own messages, when the host keeps them (E-49). Without it a full inbox refuses.
    history: Option<History<Older>>,
}

impl Inbox {
    pub fn path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".inbox.json")
    }

    pub fn open(path: PathBuf, owner: &Identity) -> Result<Self> {
        let mut document = storage::read_private_json(&path, MAX_FILE_BYTES)?.unwrap_or(Document {
            version: VERSION_ENVELOPE,
            owner: owner.id(),
            messages: vec![],
            forgotten: vec![],
        });
        Self::validate(&document, owner.id())?;
        for message in &mut document.messages {
            let (_, channel) = message
                .payload(owner)?
                .into_text()
                .context("inbox contains a non-text payload")?;
            message.channel = channel;
        }
        storage::discard_private_temporary(&path, owner.id(), MAX_FILE_BYTES)?;
        Ok(Self {
            path,
            document,
            failed: false,
            expiry_grace_until: Instant::now() + APP_EXPIRY_START_GRACE,
            expired: HashMap::new(),
            history: None,
        })
    }

    /// Where older own messages go when the host keeps them (E-49).
    pub fn history_path_for(control: &Path) -> Result<PathBuf> {
        storage::state_path(control, ".inbox-history")
    }

    /// From now on move older own messages to `directory` instead of refusing new ones.
    pub fn keep_history(&mut self, directory: PathBuf, owner: &Identity) -> Result<()> {
        let mut history = History::<Older>::open(directory, self.document.owner)?;
        // A crash can leave a message in both places: between the two saves of a move, or of a
        // deletion. The inbox is right in both cases.
        let messages = &self.document.messages;
        let here: HashSet<_> = messages
            .iter()
            .map(|m| (m.packet.source, m.id()))
            .chain(
                self.document
                    .forgotten
                    .iter()
                    .map(|m| (m.source, m.message_id)),
            )
            .collect();
        history.remove(|contact, id| here.contains(&(contact, id)))?;
        self.history = Some(history);
        self.make_room(owner)
    }

    fn older(&self, contact: NodeId) -> &[Older] {
        self.history
            .as_ref()
            .map_or(&[], |history| history.rows(contact))
    }

    fn find_older(&self, contact: NodeId, id: Uuid) -> Option<&Older> {
        self.history.as_ref()?.find(contact, id)
    }

    /// Move the older half of the own messages to the history when they take half of the inbox, or
    /// when the inbox is full.
    fn make_room(&mut self, owner: &Identity) -> Result<()> {
        if self.history.is_none() {
            return Ok(());
        }
        let messages = &self.document.messages;
        let own: Vec<_> = (0..messages.len())
            .filter(|index| messages[*index].channel.is_none())
            .collect();
        if own.is_empty() || (own.len() < OWN_MOVE_AT && messages.len() < CAPACITY) {
            return Ok(());
        }
        let mut older = BTreeMap::<NodeId, Vec<Older>>::new();
        for index in &own[..own.len().div_ceil(2)] {
            let message = &messages[*index];
            let rows = older.entry(message.packet.source).or_default();
            rows.push(Older::new(message, owner)?);
        }
        let mut history = self.history.take().context("no saved history")?;
        let (moved, result) = history.add(older, |contact, dropped| {
            // A repeat of a message that no longer fits stays away, also after a crash in between.
            let mut next = self.document.clone();
            mark_older(&mut next, contact, dropped);
            self.commit(next)
        });
        self.history = Some(history);
        // What did move leaves the inbox also when another contact's file could not be saved.
        if !moved.is_empty() {
            let mut next = self.document.clone();
            next.messages
                .retain(|m| !moved.contains(&(m.packet.source, m.id())));
            self.commit(next)?;
        }
        result
    }

    fn validate(document: &Document, owner: NodeId) -> Result<()> {
        ensure!(
            matches!(
                document.version,
                VERSION_ENVELOPE
                    | VERSION_INNER
                    | VERSION_LABEL
                    | VERSION_RECEIPT
                    | VERSION_MESSAGE_ID
                    | VERSION_SHARED_ID
                    | VERSION_UNCONFIRMED
            ),
            "inbox version mismatch"
        );
        ensure!(document.owner == owner, "{}", storage::OLDER_IDENTITY);
        ensure!(
            document.messages.len() <= CAPACITY && document.forgotten.len() <= FORGOTTEN_CAPACITY,
            "inbox capacity exceeded"
        );
        // A message is the pair (sender, id); one pair is either retained or forgotten, once.
        let mut ids = HashSet::new();
        for message in &document.messages {
            message.packet.validate()?;
            ensure!(
                message.packet.destination == owner
                    && message.packet.source == message.sender_key.node_id(),
                "inbox endpoint/key mismatch"
            );
            ensure!(
                ids.insert((message.packet.source, message.id())),
                "duplicate inbox message id"
            );
            ensure!(
                message.more_labels.len() <= MAX_MORE_LABELS
                    && (message.more_labels.is_empty()
                        || (document.version >= VERSION_MESSAGE_ID
                            && message.label.is_some()
                            && message.inner.is_some())),
                "invalid inbox label list"
            );
            if let Some(message_id) = message.message_id {
                ensure!(
                    document.version >= VERSION_MESSAGE_ID
                        && message.inner.is_some()
                        && !message_id.is_nil()
                        && message_id != message.packet.id,
                    "invalid inbox message id"
                );
            }
            if let Some(inner) = &message.inner {
                ensure!(
                    document.version >= VERSION_INNER,
                    "inbox version 1 cannot hold saved inner payloads"
                );
                storage::check_inner_size(inner)?;
            }
            ensure!(
                (message.label.is_none() && !message.plain_after_secure)
                    || document.version >= VERSION_LABEL,
                "inbox version {} cannot hold ratchet labels",
                document.version
            );
            ensure!(
                !message.unconfirmed || document.version >= VERSION_UNCONFIRMED,
                "inbox version {} cannot hold the unconfirmed flag",
                document.version
            );
            if let Some(receipt) = &message.receipt {
                ensure!(
                    document.version >= VERSION_RECEIPT && message.label.is_some(),
                    "inbox receipt without a version 4 file or a ratchet label"
                );
                receipt.validate()?;
                ensure!(
                    receipt.source == owner
                        && receipt.destination == message.packet.source
                        && receipt.id != message.packet.id,
                    "inbox receipt endpoint mismatch"
                );
            }
            // A label belongs to a `Secure` message, which is always saved with its inner payload.
            ensure!(
                message.label.is_none() || message.inner.is_some(),
                "inbox label without a saved inner payload"
            );
        }
        for message in &document.forgotten {
            ensure!(
                !message.message_id.is_nil()
                    && message.source != owner
                    && ids.insert((message.source, message.message_id)),
                "invalid forgotten-message record"
            );
            ensure!(
                message.label.is_none() || document.version >= VERSION_LABEL,
                "inbox version {} cannot hold ratchet labels",
                document.version
            );
            ensure!(
                message.more_labels.len() <= MAX_MORE_LABELS
                    && (message.more_labels.is_empty()
                        || (document.version >= VERSION_MESSAGE_ID && message.label.is_some())),
                "invalid forgotten-message label list"
            );
        }
        ensure!(
            document.version >= VERSION_SHARED_ID || !shares_an_id(document),
            "inbox version {} cannot hold one message id from two senders",
            document.version
        );
        Ok(())
    }

    fn commit(&mut self, mut next: Document) -> Result<()> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        // Old binaries keep reading the file until an entry that needs version 2 exists.
        next.version = if next.messages.iter().any(|m| m.unconfirmed) {
            VERSION_UNCONFIRMED
        } else if shares_an_id(&next) {
            VERSION_SHARED_ID
        } else if next
            .messages
            .iter()
            .any(|m| m.message_id.is_some() || !m.more_labels.is_empty())
            || next.forgotten.iter().any(|m| !m.more_labels.is_empty())
        {
            VERSION_MESSAGE_ID
        } else if next.messages.iter().any(|m| m.receipt.is_some()) {
            VERSION_RECEIPT
        } else if next
            .messages
            .iter()
            .any(|m| m.label.is_some() || m.plain_after_secure)
            || next.forgotten.iter().any(|m| m.label.is_some())
        {
            VERSION_LABEL
        } else if next.messages.iter().any(|m| m.inner.is_some()) {
            VERSION_INNER
        } else {
            VERSION_ENVELOPE
        };
        Self::validate(&next, self.document.owner)?;
        let bytes = serde_json::to_vec(&next)?;
        ensure!(bytes.len() <= MAX_FILE_BYTES, "inbox exceeds size limit");
        if let Err(error) =
            storage::write_private_state(&self.path, self.document.owner, &bytes, MAX_FILE_BYTES)
        {
            self.failed = true;
            return Err(error.context("inbox storage failed; restart to inspect persisted state"));
        }
        self.document = next;
        Ok(())
    }

    /// Called only with a currently pinned key. Authenticate again at the storage
    /// boundary so callers cannot save/acknowledge unverified or non-text content.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn accept(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        now: u64,
    ) -> Result<Acceptance> {
        self.accept_flagged(owner, sender_key, packet, now, false)
    }

    /// [`Inbox::accept`] for a plain message; `plain_after_secure` marks one that arrived after
    /// a `Secure` message from the same contact was accepted (stored and receipted all the same,
    /// but flagged in the record and the listing).
    pub fn accept_flagged(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        now: u64,
        plain_after_secure: bool,
    ) -> Result<Acceptance> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        ensure!(owner.id() == self.document.owner, "inbox owner mismatch");
        let payload = owner.open(sender_key, packet)?;
        self.store(
            owner,
            sender_key,
            packet,
            packet.id,
            payload,
            Stored::envelope(plain_after_secure),
            now,
        )
    }

    /// [`Inbox::accept_inner_as`] for a message whose id is the id of its envelope.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn accept_inner(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        payload: Payload,
        now: u64,
        label: Option<Label>,
    ) -> Result<Acceptance> {
        self.accept_inner_as(owner, sender_key, packet, packet.id, payload, now, label)
    }

    /// Save a message whose payload the caller already authenticated and decrypted (a ratchet
    /// message inside the envelope), sealing the payload at rest instead of relying on the
    /// envelope being decryptable later. `message_id` is the INNER id: the message's id, which may
    /// differ from the id of the envelope that carried it (a re-encryption travels under a new
    /// envelope id). `label` is the message's ratchet label (kept for duplicate detection); it is
    /// saved in the same write as the message. A message that is already held (or was forgotten)
    /// under this inner id from the same source is a duplicate whatever envelope or ciphertext
    /// carried it again.
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn accept_inner_as(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        message_id: Uuid,
        payload: Payload,
        now: u64,
        label: Option<Label>,
    ) -> Result<Acceptance> {
        self.accept_inner_unconfirmed(
            owner, sender_key, packet, message_id, payload, now, label, false,
        )
    }

    /// [`Inbox::accept_inner_as`] that also says whether the message arrived on a restart session
    /// that was not yet confirmed (`unconfirmed`, PENDING E-1). The flag is saved with the record
    /// in the same write and is never set or cleared on a message that is already held.
    #[allow(clippy::too_many_arguments)]
    pub fn accept_inner_unconfirmed(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        message_id: Uuid,
        payload: Payload,
        now: u64,
        label: Option<Label>,
        unconfirmed: bool,
    ) -> Result<Acceptance> {
        ensure!(
            !message_id.is_nil(),
            "an inner message cannot have a nil id"
        );
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        ensure!(owner.id() == self.document.owner, "inbox owner mismatch");
        self.store(
            owner,
            sender_key,
            packet,
            message_id,
            payload,
            Stored {
                seal_inner: true,
                label,
                plain_after_secure: false,
                unconfirmed,
            },
            now,
        )
    }

    /// True when a saved message or a forgotten marker from `contact` carries this ratchet label.
    pub fn has_label(&self, contact: NodeId, label: &Label) -> Result<bool> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        Ok(self
            .document
            .messages
            .iter()
            .any(|m| m.packet.source == contact && m.carries(label))
            || self.older(contact).iter().any(|m| m.carries(label))
            || self
                .document
                .forgotten
                .iter()
                .any(|m| m.source == contact && m.carries(label)))
    }

    /// The id of the retained message from `contact` that carries this ratchet label, if the inbox
    /// still holds it (a forgotten marker keeps the label but not the message: `None`). The label
    /// names the ratchet message; its id is the INNER id, which a duplicate delivered under another
    /// envelope id does not tell us any more.
    pub fn message_for_label(&self, contact: NodeId, label: &Label) -> Result<Option<Uuid>> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        Ok(self
            .document
            .messages
            .iter()
            .find(|m| m.packet.source == contact && m.carries(label))
            .map(Message::id)
            .or_else(|| {
                let mut older = self.older(contact).iter();
                older.find(|m| m.carries(label)).map(Row::id)
            }))
    }

    /// All ratchet labels recorded for retained message `id` from `contact` (primary label plus
    /// any re-encrypted delivery labels). Empty for plain messages or messages no longer retained.
    pub fn labels_for(&self, contact: NodeId, id: Uuid) -> Result<Vec<Label>> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        let Some(message) = self
            .document
            .messages
            .iter()
            .find(|m| m.id() == id && m.packet.source == contact)
        else {
            let older = self.find_older(contact, id);
            let labels = older.map(|m| m.label.iter().chain(&m.more_labels).copied().collect());
            return Ok(labels.unwrap_or_default());
        };
        let mut labels = Vec::new();
        if let Some(label) = message.label {
            labels.push(label);
        }
        labels.extend_from_slice(&message.more_labels);
        Ok(labels)
    }

    #[allow(clippy::too_many_arguments)]
    fn store(
        &mut self,
        owner: &Identity,
        sender_key: PublicKey,
        packet: &Envelope,
        message_id: Uuid,
        payload: Payload,
        stored: Stored,
        now: u64,
    ) -> Result<Acceptance> {
        let Stored {
            seal_inner,
            label,
            plain_after_secure,
            unconfirmed,
        } = stored;
        let inner = if seal_inner {
            Some(storage::seal_inner(
                owner, STORE_KIND, message_id, &payload,
            )?)
        } else {
            None
        };
        let (text, channel) = payload
            .into_text()
            .context("only text can enter the inbox")?;
        let hash = packet.content_hash();
        // Two `Secure` deliveries of one inner id (the original and a re-encryption) are different
        // ciphertexts in different envelopes: for an inner-sealed record the message is the
        // (source, inner id) pair and nothing else. A plain record keeps the content-hash rule.
        if let Some(index) = self
            .document
            .messages
            .iter()
            .position(|m| m.id() == message_id && m.packet.source == packet.source)
        {
            let existing = &self.document.messages[index];
            if seal_inner && existing.inner.is_some() {
                // Remember this ciphertext's label with the message, in one atomic write: its
                // key is consumed by the caller's session commit (which follows), so a repeat of
                // it can only be recognised by the label.
                if let Some(label) = label
                    && existing.label.is_some()
                    && !existing.carries(&label)
                {
                    let mut next = self.document.clone();
                    remember_label(&mut next.messages[index].more_labels, label);
                    self.commit(next)?;
                }
            } else {
                ensure!(
                    existing.packet.content_hash() == hash,
                    "conflicting authenticated message id"
                );
            }
            return Ok(Acceptance::Duplicate);
        }
        if let Some(existing) = self.find_older(packet.source, message_id) {
            // The same rules as for a message that is still in the inbox.
            if seal_inner && existing.label.is_some() {
                if let Some(label) = label
                    && !existing.carries(&label)
                {
                    self.change_older(packet.source, message_id, |older| {
                        remember_label(&mut older.more_labels, label);
                        Ok(())
                    })?;
                }
            } else {
                ensure!(
                    existing.content_hash == hash,
                    "conflicting authenticated message id"
                );
            }
            return Ok(Acceptance::Duplicate);
        }
        if let Some(index) = self
            .document
            .forgotten
            .iter()
            .position(|m| m.message_id == message_id && m.source == packet.source)
        {
            let existing = &self.document.forgotten[index];
            if seal_inner && existing.label.is_some() {
                if let Some(label) = label
                    && !existing.carries(&label)
                {
                    let mut next = self.document.clone();
                    remember_label(&mut next.forgotten[index].more_labels, label);
                    self.commit(next)?;
                }
            } else {
                ensure!(
                    existing.content_hash == hash,
                    "conflicting forgotten message id"
                );
            }
            return Ok(Acceptance::Forgotten);
        }
        // When the history cannot be saved, the message still gets any place that is left.
        let moved = self.make_room(owner);
        if self.document.messages.len() >= CAPACITY {
            moved?;
            bail!("inbox full; forget retained messages before accepting more");
        }
        let legacy_text = channel.is_none().then_some(text);
        let message = Message {
            packet: packet.clone(),
            sender_key,
            received_at_ms: now,
            inner,
            label,
            plain_after_secure,
            receipt: None,
            message_id: (message_id != packet.id).then_some(message_id),
            more_labels: Vec::new(),
            unconfirmed,
            channel,
        };
        if let Some(channel) = &message.channel {
            self.check_share(channel, record_bytes(&message))?;
        }
        let mut next = self.document.clone();
        next.messages.push(message);
        self.commit(next)?;
        Ok(Acceptance::New { legacy_text })
    }

    /// What the inbox holds for the receipt of message `id` from `source`.
    pub fn receipt_slot(&self, source: NodeId, id: Uuid) -> Result<ReceiptSlot> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before receipt recovery"
        );
        Ok(
            match self
                .document
                .messages
                .iter()
                .find(|m| m.id() == id && m.packet.source == source)
            {
                None => match self.find_older(source, id) {
                    None => ReceiptSlot::Absent,
                    Some(older) if older.label.is_none() => ReceiptSlot::Plain,
                    Some(older) => match &older.receipt {
                        Some(receipt) => ReceiptSlot::Stored(Box::new(receipt.clone())),
                        None => ReceiptSlot::Unminted,
                    },
                },
                Some(message) if message.label.is_none() => ReceiptSlot::Plain,
                Some(message) => match &message.receipt {
                    Some(receipt) => ReceiptSlot::Stored(Box::new(receipt.clone())),
                    None => ReceiptSlot::Unminted,
                },
            },
        )
    }

    /// Keep the sealed receipt minted for a `Secure` message, in the same atomic write as the rest
    /// of the file, BEFORE it is first sent. At most one receipt per message: a second call for a
    /// message that already has one changes nothing and returns false.
    pub fn store_receipt(&mut self, source: NodeId, id: Uuid, receipt: Envelope) -> Result<bool> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        if let Some(older) = self.find_older(source, id) {
            if older.receipt.is_some() {
                return Ok(false);
            }
            return self.replace_receipt(source, id, receipt);
        }
        let mut next = self.document.clone();
        let message = next
            .messages
            .iter_mut()
            .find(|m| m.id() == id && m.packet.source == source)
            .context("no retained message to attach a receipt to")?;
        ensure!(
            message.label.is_some(),
            "only a Secure message has a stored receipt"
        );
        if message.receipt.is_some() {
            return Ok(false);
        }
        message.receipt = Some(receipt);
        self.commit(next)?;
        Ok(true)
    }

    /// Replace the stored receipt of a `Secure` message with a freshly minted one: the stored
    /// bytes were sealed under a session that no longer exists (slice 4a), so the peer cannot read
    /// them. Same atomic write rules as `store_receipt`.
    pub fn replace_receipt(&mut self, source: NodeId, id: Uuid, receipt: Envelope) -> Result<bool> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        if self.find_older(source, id).is_some() {
            self.change_older(source, id, |older| {
                ensure!(
                    older.label.is_some(),
                    "only a Secure message has a stored receipt"
                );
                older.receipt = Some(receipt);
                Ok(())
            })?;
            return Ok(true);
        }
        let mut next = self.document.clone();
        let message = next
            .messages
            .iter_mut()
            .find(|m| m.id() == id && m.packet.source == source)
            .context("no retained message to attach a receipt to")?;
        ensure!(
            message.label.is_some(),
            "only a Secure message has a stored receipt"
        );
        message.receipt = Some(receipt);
        self.commit(next)?;
        Ok(true)
    }

    // delivery check (D-94): the channel of a retained message, for the check intercept.
    pub(crate) fn channel_of(&self, id: Uuid, source: NodeId) -> Result<Option<AppChannel>> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before receipt recovery"
        );
        Ok(self
            .document
            .messages
            .iter()
            .find(|m| m.id() == id && m.packet.source == source)
            .and_then(|m| m.channel.clone()))
    }

    pub fn retained_from(&self, id: Uuid, source: NodeId) -> Result<bool> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before receipt recovery"
        );
        Ok(self
            .document
            .messages
            .iter()
            .any(|m| m.id() == id && m.packet.source == source)
            || self.find_older(source, id).is_some())
    }

    fn change_older(
        &mut self,
        contact: NodeId,
        id: Uuid,
        change: impl FnOnce(&mut Older) -> Result<()>,
    ) -> Result<()> {
        let history = self.history.as_mut().context("no saved history")?;
        history.change(contact, |rows| {
            let row = rows.iter_mut().find(|row| row.message_id == id);
            change(row.context("unknown message in the saved history")?)
        })
    }

    /// Refuses a new message for `channel` when its share, or the places apps share, is full.
    fn check_share(&self, channel: &AppChannel, bytes: usize) -> Result<()> {
        let (app_messages, app_bytes) = self
            .document
            .messages
            .iter()
            .filter(|m| m.channel.is_some())
            .fold((0, 0usize), |(count, used), m| {
                (count + 1, used.saturating_add(record_bytes(m)))
            });
        let (count, used) = self
            .document
            .messages
            .iter()
            .filter(|m| m.channel.as_ref() == Some(channel))
            .fold((0, 0usize), |(count, used), m| {
                (count + 1, used.saturating_add(record_bytes(m)))
            });
        let reason = if count >= APP_SHARE_MESSAGES {
            "16 messages"
        } else if used.saturating_add(bytes) > APP_SHARE_BYTES {
            "512 KiB"
        } else if app_messages >= APP_PLACES {
            "48 places for all apps"
        } else if app_bytes.saturating_add(bytes) > APP_TOTAL_BYTES {
            "768 KiB for all apps"
        } else {
            return Ok(());
        };
        Err(ShareFull {
            channel: channel.clone(),
            reason,
        }
        .into())
    }

    /// Each app channel's use of the inbox, including channels no app was approved for, and
    /// channels whose messages expired since the node started (`expired`, kept in memory: the
    /// owner's screen reads it here, since events can be dropped while it is closed).
    pub fn shares(&self) -> Vec<Value> {
        let mut shares = BTreeMap::<&AppChannel, (usize, usize)>::new();
        for message in &self.document.messages {
            if let Some(channel) = &message.channel {
                let entry = shares.entry(channel).or_default();
                entry.0 += 1;
                entry.1 = entry.1.saturating_add(record_bytes(message));
            }
        }
        for channel in self.expired.keys() {
            shares.entry(channel).or_default();
        }
        shares
            .into_iter()
            .map(|(channel, (messages, bytes))| {
                json!({"channel":channel,"messages":messages,"bytes":bytes,
                    "full": messages >= APP_SHARE_MESSAGES || bytes >= APP_SHARE_BYTES,
                    "expired": self.expired_count(channel)})
            })
            .collect()
    }

    pub fn list(&self, channel: Option<&AppChannel>) -> Value {
        let (app_messages, app_bytes) = self
            .document
            .messages
            .iter()
            .filter(|m| m.channel.is_some())
            .fold((0, 0usize), |(count, used), m| {
                (count + 1, used.saturating_add(record_bytes(m)))
            });
        // `shares[].full` is one app's own limit; `apps_full` is the limit for all apps together.
        // A message can be refused for either, and the bytes ones depend on the next message's
        // size, so a share that is not marked full can still refuse a large message.
        json!({"storage_error":self.failed,"capacity":CAPACITY,"forgotten":self.document.forgotten.len(),
            "app_share_messages":APP_SHARE_MESSAGES,"app_share_bytes":APP_SHARE_BYTES,
            "app_total_bytes":APP_TOTAL_BYTES,"own_reserved":OWN_RESERVED,
            "app_places_left":APP_PLACES.saturating_sub(app_messages),
            "app_bytes":app_bytes,
            "apps_full": app_messages >= APP_PLACES || app_bytes >= APP_TOTAL_BYTES,
            "shares":self.shares(),"entries":self.entries(Scope::Owner(channel))})
    }

    /// App messages of `channel` expired since the node started.
    pub fn expired_count(&self, channel: &AppChannel) -> u64 {
        self.expired.get(channel).copied().unwrap_or(0)
    }

    /// Deletes app messages 7 days after they arrived (decision 8), leaving forgotten markers,
    /// and returns how many each channel lost. Only with a set clock; nothing in the first 24
    /// hours of running time after a start.
    pub fn expire_apps(&mut self, now: u64) -> Result<Vec<(AppChannel, usize)>> {
        let grace_over = Instant::now() >= self.expiry_grace_until;
        self.expire_apps_at(now, grace_over)
    }

    fn expire_apps_at(&mut self, now: u64, grace_over: bool) -> Result<Vec<(AppChannel, usize)>> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        if now < crate::sessions::CLOCK_SET_MS {
            return Ok(Vec::new());
        }
        let stale_stamp =
            |m: &Message| m.channel.is_some() && m.received_at_ms < crate::sessions::CLOCK_SET_MS;
        let due = |m: &Message| {
            grace_over
                && m.channel.is_some()
                && !stale_stamp(m)
                && now.saturating_sub(m.received_at_ms) >= APP_MESSAGE_LIFETIME_MS
        };
        if !self
            .document
            .messages
            .iter()
            .any(|m| stale_stamp(m) || due(m))
        {
            return Ok(Vec::new());
        }
        let mut next = self.document.clone();
        let mut lost = BTreeMap::<AppChannel, usize>::new();
        let mut kept = Vec::with_capacity(next.messages.len());
        for mut message in std::mem::take(&mut next.messages) {
            if due(&message) {
                *lost.entry(message.channel.clone().unwrap()).or_default() += 1;
                push_forgotten(&mut next, forgotten_marker(message));
            } else {
                // Stamped before the clock was set: its age is unknown, so it counts from now.
                if stale_stamp(&message) {
                    message.received_at_ms = now;
                }
                kept.push(message);
            }
        }
        next.messages = kept;
        self.commit(next)?;
        for (channel, count) in &lost {
            *self.expired.entry(channel.clone()).or_default() += *count as u64;
        }
        Ok(lost.into_iter().collect())
    }

    /// Deletes every message of one app channel at once (the app was uninstalled), leaving
    /// forgotten markers. Returns how many were deleted.
    pub fn delete_channel(&mut self, channel: &AppChannel) -> Result<usize> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before further changes"
        );
        let mut next = self.document.clone();
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut next.messages)
            .into_iter()
            .partition(|m| m.channel.as_ref() == Some(channel));
        next.messages = kept;
        let deleted = gone.len();
        if deleted == 0 {
            return Ok(0);
        }
        for message in gone {
            push_forgotten(&mut next, forgotten_marker(message));
        }
        self.commit(next)?;
        Ok(deleted)
    }

    /// Index the owner's own texts, the older ones first, without opening bodies. A UUID alone is
    /// not unique.
    pub(crate) fn personal_index(&self) -> Result<impl Iterator<Item = (NodeId, Uuid, u64)> + '_> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before reading saved messages"
        );
        let older = self.history.iter().flat_map(|history| {
            history.iter().flat_map(|(contact, rows)| {
                rows.iter()
                    .map(move |row| (contact, row.message_id, row.received_at_ms))
            })
        });
        let messages = self.document.messages.iter();
        Ok(older.chain(
            messages
                .filter(|message| Scope::Owner(None).includes(message))
                .map(|message| (message.packet.source, message.id(), message.received_at_ms)),
        ))
    }

    pub fn entries(&self, scope: Scope<'_>) -> Vec<Value> {
        self.document
            .messages
            .iter()
            .filter(|message| scope.includes(message))
            .map(Message::summary)
            .collect()
    }

    pub fn summary(&self) -> Value {
        let shares = self.shares();
        let mut summary = json!({"stored":self.document.messages.len(),
            "forgotten":self.document.forgotten.len(),
            "app_messages":shares.iter().map(|s| s["messages"].as_u64().unwrap_or(0)).sum::<u64>(),
            "full_shares":shares.iter().filter(|s| s["full"] == true).count(),
            "storage_error":self.failed});
        if let Some(history) = &self.history {
            let older: usize = history.iter().map(|(_, rows)| rows.len()).sum();
            summary["older"] = json!(older);
        }
        summary
    }

    /// The one retained message in `scope` named by `id` (and by `source`, when given). Two
    /// senders may use the same id (S-21): then the caller must name the sender, and the inbox
    /// refuses to guess. Messages outside `scope` are never counted, so a scoped caller learns
    /// nothing about them.
    fn position_of(&self, id: Uuid, source: Option<NodeId>, scope: Scope<'_>) -> Result<Place> {
        let here = self.document.messages.iter().enumerate().filter(|(_, m)| {
            m.id() == id
                && scope.includes(m)
                && source.is_none_or(|source| m.packet.source == source)
        });
        let own = matches!(scope, Scope::Owner(None));
        let older = self.history.iter().filter(|_| own).flat_map(|history| {
            history.iter().filter(|(contact, rows)| {
                source.is_none_or(|source| *contact == source)
                    && rows.iter().any(|row| row.message_id == id)
            })
        });
        let mut found = here
            .map(|(index, _)| Place::Inbox(index))
            .chain(older.map(|(contact, _)| Place::History(contact)));
        let place = found.next().context("unknown retained message")?;
        ensure!(
            found.next().is_none(),
            "two senders used this message id; name the sender (source)"
        );
        Ok(place)
    }

    pub fn read(
        &self,
        id: Uuid,
        source: Option<NodeId>,
        owner: &Identity,
        scope: Scope<'_>,
    ) -> Result<Value> {
        ensure!(
            !self.failed,
            "inbox storage failed; restart before reading retained messages"
        );
        let (payload, mut result) = match self.position_of(id, source, scope)? {
            Place::Inbox(index) => {
                let message = &self.document.messages[index];
                (message.payload(owner)?, message.summary())
            }
            Place::History(contact) => {
                let older = self.find_older(contact, id).context("unknown message")?;
                let mut summary = json!({"message_id":id,"source":contact,
                    "received_at_ms":older.received_at_ms});
                for (name, set) in [
                    ("plain_after_secure", older.plain_after_secure),
                    ("unconfirmed", older.unconfirmed),
                ] {
                    if set {
                        summary[name] = json!(true);
                    }
                }
                let payload = storage::open_inner(owner, STORE_KIND, id, &older.inner)?;
                (payload, summary)
            }
        };
        let (text, _) = payload
            .into_text()
            .context("inbox contains a non-text payload")?;
        result["text"] = json!(text);
        Ok(result)
    }

    pub fn forget(&mut self, id: Uuid, source: Option<NodeId>, scope: Scope<'_>) -> Result<Value> {
        match self.position_of(id, source, scope)? {
            Place::Inbox(index) => {
                let mut next = self.document.clone();
                let removed = next.messages.remove(index);
                push_forgotten(&mut next, forgotten_marker(removed));
                self.commit(next)?;
            }
            Place::History(contact) => {
                self.forget_texts(contact, &HashSet::from([id]))?;
            }
        }
        Ok(json!({"forgotten":id}))
    }

    /// Delete these own messages from `contact`, here and in the history. Returns how many.
    pub fn forget_texts(&mut self, contact: NodeId, ids: &HashSet<Uuid>) -> Result<usize> {
        let older = self.older(contact).iter();
        let older: Vec<_> = older.filter(|m| ids.contains(&m.id())).cloned().collect();
        let mut next = self.document.clone();
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut next.messages)
            .into_iter()
            .partition(|m| {
                m.channel.is_none() && m.packet.source == contact && ids.contains(&m.id())
            });
        next.messages = kept;
        let deleted = older.len() + gone.len();
        if deleted == 0 {
            return Ok(0);
        }
        mark_older(&mut next, contact, older);
        for message in gone {
            push_forgotten(&mut next, forgotten_marker(message));
        }
        self.commit(next)?;
        if let Some(history) = &mut self.history {
            history.remove(|from, id| from == contact && ids.contains(&id))?;
        }
        Ok(deleted)
    }
}

#[cfg(test)]
impl Inbox {
    /// Ends the 24-hour start grace for expiry, as if the node had run a day (E-15).
    pub(crate) fn end_expiry_grace_for_test(&mut self) {
        self.expiry_grace_until = Instant::now();
    }

    /// Moves every saved arrival time back by `ms`.
    pub(crate) fn age_for_test(&mut self, ms: u64) {
        for message in &mut self.document.messages {
            message.received_at_ms = message.received_at_ms.saturating_sub(ms);
        }
    }
}

#[cfg(test)]
mod history_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::Payload;
    use std::{fs, os::unix::fs::PermissionsExt};
    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn fixture() -> (Directory, Identity, Identity, Inbox) {
        let directory =
            Directory(std::env::temp_dir().join(format!("pw-inbox-{}", Uuid::new_v4())));
        let owner = Identity::generate().unwrap();
        let sender = Identity::generate().unwrap();
        let inbox = Inbox::open(directory.0.join("inbox.json"), &owner).unwrap();
        (directory, owner, sender, inbox)
    }
    fn packet(sender: &Identity, owner: &Identity) -> Envelope {
        sender
            .seal(
                owner.public_key(),
                Payload::Text {
                    reply: None,
                    text: "private received 🌍".into(),
                },
            )
            .unwrap()
    }
    #[test]
    fn encrypted_inbox_survives_restart_and_deduplicates_changed_hop_budget() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let mut p = packet(&sender, &owner);
        let id = p.id;
        assert!(matches!(
            inbox.accept(&owner, sender.public_key(), &p, 1000).unwrap(),
            Acceptance::New { .. }
        ));
        assert_eq!(
            fs::metadata(&inbox.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            !fs::read_to_string(&inbox.path)
                .unwrap()
                .contains("private received")
        );
        let mut restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert_eq!(
            restarted
                .read(id, None, &owner, Scope::Owner(None))
                .unwrap()["text"],
            "private received 🌍"
        );
        p.remaining_hops = 0;
        assert!(matches!(
            restarted
                .accept(&owner, sender.public_key(), &p, 2000)
                .unwrap(),
            Acceptance::Duplicate
        ));
        assert_eq!(restarted.list(None)["entries"].as_array().unwrap().len(), 1);
        assert!(!restarted.retained_from(id, owner.id()).unwrap());
        assert!(restarted.retained_from(id, sender.id()).unwrap());
    }
    #[test]
    fn authentication_and_non_text_rejection_do_not_create_storage() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let mut bad = packet(&sender, &owner);
        bad.ciphertext[0] ^= 1;
        assert!(
            inbox
                .accept(&owner, sender.public_key(), &bad, 1000)
                .is_err()
        );
        let receipt = sender
            .seal(
                owner.public_key(),
                Payload::Receipt {
                    message_id: Uuid::new_v4(),
                },
            )
            .unwrap();
        assert!(
            inbox
                .accept(&owner, sender.public_key(), &receipt, 1000)
                .is_err()
        );
        assert!(!inbox.path.exists());
        let p = packet(&sender, &owner);
        inbox.accept(&owner, sender.public_key(), &p, 1000).unwrap();
        let mut corrupt: Value = serde_json::from_slice(&fs::read(&inbox.path).unwrap()).unwrap();
        let old = corrupt["messages"][0]["packet"]["ciphertext"][0]
            .as_u64()
            .unwrap();
        corrupt["messages"][0]["packet"]["ciphertext"][0] = json!(old ^ 1);
        fs::write(&inbox.path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
    }
    #[test]
    fn capacity_forgetting_and_bounded_tombstones_prevent_immediate_replay() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let first = packet(&sender, &owner);
        inbox
            .accept(&owner, sender.public_key(), &first, 1000)
            .unwrap();
        for _ in 1..CAPACITY {
            inbox
                .accept(&owner, sender.public_key(), &packet(&sender, &owner), 1000)
                .unwrap();
        }
        assert!(
            inbox
                .accept(&owner, sender.public_key(), &packet(&sender, &owner), 1000)
                .is_err()
        );
        assert!(
            serde_json::to_vec(&inbox.list(None)).unwrap().len() < crate::wire::MAX_FRAME_BYTES
        );
        inbox.forget(first.id, None, Scope::Owner(None)).unwrap();
        let mut restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert!(matches!(
            restarted
                .accept(&owner, sender.public_key(), &first, 2000)
                .unwrap(),
            Acceptance::Forgotten
        ));
        assert!(!restarted.retained_from(first.id, sender.id()).unwrap());
        assert!(
            restarted
                .read(first.id, None, &owner, Scope::Owner(None))
                .is_err()
        );
        assert_eq!(restarted.list(None)["forgotten"], 1);
        // Exercise FIFO eviction directly while keeping disk I/O bounded.
        let mut next = restarted.document.clone();
        next.messages.clear();
        next.forgotten = (0..FORGOTTEN_CAPACITY)
            .map(|_| Forgotten {
                message_id: Uuid::new_v4(),
                source: sender.id(),
                content_hash: [1; 32],
                label: None,
                more_labels: Vec::new(),
            })
            .collect();
        restarted.commit(next).unwrap();
        let p = packet(&sender, &owner);
        restarted
            .accept(&owner, sender.public_key(), &p, 2000)
            .unwrap();
        restarted.forget(p.id, None, Scope::Owner(None)).unwrap();
        assert_eq!(restarted.document.forgotten.len(), FORGOTTEN_CAPACITY);
    }
    #[test]
    fn private_owner_and_io_failures_block_acknowledgement() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let p = packet(&sender, &owner);
        inbox.accept(&owner, sender.public_key(), &p, 1000).unwrap();
        let error = Inbox::open(inbox.path.clone(), &sender).err().unwrap();
        assert!(
            error.to_string().contains("belongs to an older identity"),
            "{error}"
        );
        fs::set_permissions(&inbox.path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::set_permissions(&inbox.path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::create_dir(storage::temporary_path(&inbox.path, owner.id())).unwrap();
        assert!(inbox.forget(p.id, None, Scope::Owner(None)).is_err());
        assert_eq!(inbox.summary()["storage_error"], true);
        assert!(inbox.retained_from(p.id, sender.id()).is_err());
        assert!(inbox.accept(&owner, sender.public_key(), &p, 2000).is_err());
    }

    fn inner_payload(text: &str) -> Payload {
        Payload::AppText {
            channel: "org.example.chat".parse().unwrap(),
            text: text.into(),
        }
    }
    /// An envelope that no key can open: the saved inner payload alone carries the message.
    fn opaque_packet(sender: &Identity, owner: &Identity) -> Envelope {
        Envelope {
            ciphertext: vec![7; 1246],
            ..sender
                .seal(
                    owner.public_key(),
                    Payload::Text {
                        reply: None,
                        text: "x".into(),
                    },
                )
                .unwrap()
        }
    }
    fn rewrite(inbox: &Inbox, change: impl FnOnce(&mut Value)) {
        let mut document: Value = serde_json::from_slice(&fs::read(&inbox.path).unwrap()).unwrap();
        change(&mut document);
        fs::write(&inbox.path, serde_json::to_vec(&document).unwrap()).unwrap();
    }
    fn file_version(inbox: &Inbox) -> u64 {
        serde_json::from_slice::<Value>(&fs::read(&inbox.path).unwrap()).unwrap()["version"]
            .as_u64()
            .unwrap()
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
    fn inner_entries_persist_and_read_the_inner_payload_not_the_envelope() {
        let (_directory, owner, sender, mut inbox) = fixture();
        // The envelope would decrypt to different text; the saved inner payload must win.
        let p = packet(&sender, &owner);
        let id = p.id;
        let payload = inner_payload("inner secret 🌍");
        assert!(matches!(
            inbox
                .accept_inner(&owner, sender.public_key(), &p, payload.clone(), 1000, None)
                .unwrap(),
            Acceptance::New { legacy_text: None }
        ));
        assert_eq!(file_version(&inbox), 2);
        let raw = fs::read_to_string(&inbox.path).unwrap();
        assert!(!raw.contains("inner secret") && !raw.contains("private received"));
        assert_eq!(
            fs::metadata(&inbox.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let read = restarted
            .read(id, None, &owner, Scope::Owner(Some(&channel)))
            .unwrap();
        assert_eq!(read["text"], "inner secret 🌍");
        assert_eq!(read["channel"], "org.example.chat");
        // The channel came from the inner payload: the envelope carried a plain text.
        assert!(
            restarted
                .read(id, None, &owner, Scope::Owner(None))
                .is_err()
        );
        assert_eq!(
            restarted.list(Some(&channel))["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(restarted.retained_from(id, sender.id()).unwrap());
        // Same message again is a duplicate; a forgotten one is not shown again.
        let mut restarted = restarted;
        assert!(matches!(
            restarted
                .accept_inner(&owner, sender.public_key(), &p, payload, 2000, None)
                .unwrap(),
            Acceptance::Duplicate
        ));
        restarted
            .forget(id, None, Scope::Owner(Some(&channel)))
            .unwrap();
        assert_eq!(
            file_version(&restarted),
            1,
            "no inner entry left: old format"
        );
        assert!(matches!(
            Inbox::open(restarted.path.clone(), &owner)
                .unwrap()
                .accept_inner(
                    &owner,
                    sender.public_key(),
                    &p,
                    inner_payload("again"),
                    3000,
                    None
                )
                .unwrap(),
            Acceptance::Forgotten
        ));
    }

    #[test]
    fn inner_entries_do_not_need_a_decryptable_envelope_and_mix_with_old_entries() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let old = packet(&sender, &owner);
        inbox
            .accept(&owner, sender.public_key(), &old, 1000)
            .unwrap();
        assert_eq!(file_version(&inbox), 1);
        let opaque = opaque_packet(&sender, &owner);
        assert!(owner.open(sender.public_key(), &opaque).is_err());
        inbox
            .accept_inner(
                &owner,
                sender.public_key(),
                &opaque,
                inner_payload("sealed"),
                1500,
                None,
            )
            .unwrap();
        assert_eq!(file_version(&inbox), 2);
        let restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        assert_eq!(
            restarted
                .read(old.id, None, &owner, Scope::Owner(None))
                .unwrap()["text"],
            "private received 🌍"
        );
        assert_eq!(
            restarted
                .read(opaque.id, None, &owner, Scope::Owner(Some(&channel)))
                .unwrap()["text"],
            "sealed"
        );
        // A non-text inner payload, and a redelivery wrapper, never enter the inbox.
        let mut restarted = restarted;
        for bad in [
            Payload::Receipt {
                message_id: Uuid::new_v4(),
            },
            Payload::Redelivery {
                packet: old.clone(),
            },
        ] {
            let before = restarted.document.messages.len();
            assert!(
                restarted
                    .accept_inner(
                        &owner,
                        sender.public_key(),
                        &opaque_packet(&sender, &owner),
                        bad,
                        2000,
                        None
                    )
                    .is_err()
            );
            assert_eq!(restarted.document.messages.len(), before);
        }
    }

    #[test]
    fn version_one_files_load_unchanged_and_stay_version_one() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let p = packet(&sender, &owner);
        inbox.accept(&owner, sender.public_key(), &p, 1000).unwrap();
        let bytes = fs::read(&inbox.path).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("\"version\":1") && !text.contains("inner"));
        // Loading and re-saving a version 1 file keeps it byte-identical in shape.
        let mut again = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert!(again.read(p.id, None, &owner, Scope::Owner(None)).is_ok());
        again.forget(p.id, None, Scope::Owner(None)).unwrap();
        assert_eq!(file_version(&again), 1);
        // Unknown versions are refused even when no entry uses the new field.
        for version in [0, 8, 255] {
            rewrite(&again, |d| d["version"] = json!(version));
            let error = Inbox::open(again.path.clone(), &owner).err().unwrap();
            assert!(
                error.to_string().contains("inbox version mismatch"),
                "{error}"
            );
        }
        rewrite(&again, |d| d["version"] = json!(2));
        assert!(Inbox::open(again.path.clone(), &owner).is_ok());
        rewrite(&again, |d| d["version"] = json!(1));
        // A version 1 file may not contain the new field.
        let mut with_inner = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let q = opaque_packet(&sender, &owner);
        with_inner
            .accept_inner(&owner, sender.public_key(), &q, inner_payload("x"), 1, None)
            .unwrap();
        rewrite(&with_inner, |d| d["version"] = json!(1));
        let error = Inbox::open(with_inner.path.clone(), &owner).err().unwrap();
        assert!(
            error.to_string().contains("version 1 cannot hold"),
            "{error}"
        );
    }

    #[test]
    fn inner_entries_refuse_tampering_swaps_other_identities_and_unknown_versions() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let (first, second) = (
            opaque_packet(&sender, &owner),
            opaque_packet(&sender, &owner),
        );
        for (p, text) in [(&first, "one"), (&second, "two")] {
            inbox
                .accept_inner(
                    &owner,
                    sender.public_key(),
                    p,
                    inner_payload(text),
                    1000,
                    None,
                )
                .unwrap();
        }
        let pristine = fs::read(&inbox.path).unwrap();
        let document: Value = serde_json::from_slice(&pristine).unwrap();
        let blob_one = unb64(document["messages"][0]["inner"].as_str().unwrap());
        let blob_two = unb64(document["messages"][1]["inner"].as_str().unwrap());
        let reopen = |inbox: &Inbox| Inbox::open(inbox.path.clone(), &owner);

        for index in [0, 1, 25, blob_one.len() - 1] {
            let mut bad = blob_one.clone();
            bad[index] ^= 1;
            rewrite(&inbox, |d| d["messages"][0]["inner"] = json!(b64(&bad)));
            assert!(reopen(&inbox).is_err(), "byte {index}");
            fs::write(&inbox.path, &pristine).unwrap();
        }
        for bad in [
            blob_one[..blob_one.len() - 1].to_vec(),
            blob_one[..10].to_vec(),
            vec![1; 5000],
            vec![],
        ] {
            rewrite(&inbox, |d| d["messages"][0]["inner"] = json!(b64(&bad)));
            assert!(reopen(&inbox).is_err());
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // Not base64 at all, or a number array like the envelope uses.
        for bad in [json!("%%%"), json!([1, 2, 3]), json!(7)] {
            rewrite(&inbox, |d| d["messages"][0]["inner"] = bad.clone());
            assert!(reopen(&inbox).is_err());
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // Moved between records, or from the outbox (same ID, other store kind).
        rewrite(&inbox, |d| {
            d["messages"][0]["inner"] = json!(b64(&blob_two))
        });
        assert!(reopen(&inbox).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        let from_outbox = owner
            .seal_at_rest(
                &storage::at_rest_label("outbox", first.id),
                &serde_json::to_vec(&inner_payload("one")).unwrap(),
            )
            .unwrap();
        rewrite(&inbox, |d| {
            d["messages"][0]["inner"] = json!(b64(&from_outbox))
        });
        assert!(reopen(&inbox).is_err());
        fs::write(&inbox.path, &pristine).unwrap();

        // A blob sealed by another identity with the right label, inside a store the owner owns:
        // the failure is the authentication of the blob, not the owner check.
        let other = Identity::generate().unwrap();
        let foreign = other
            .seal_at_rest(
                &storage::at_rest_label(STORE_KIND, first.id),
                &serde_json::to_vec(&inner_payload("one")).unwrap(),
            )
            .unwrap();
        rewrite(&inbox, |d| d["messages"][0]["inner"] = json!(b64(&foreign)));
        let error = reopen(&inbox).err().unwrap().to_string();
        assert!(error.contains("failed authentication"), "{error}");
        fs::write(&inbox.path, &pristine).unwrap();

        for version in [0, 8, 255] {
            rewrite(&inbox, |d| d["version"] = json!(version));
            let error = reopen(&inbox).err().unwrap().to_string();
            assert!(error.contains("inbox version mismatch"), "{error}");
        }
        fs::write(&inbox.path, &pristine).unwrap();
        assert!(reopen(&inbox).is_ok());
    }

    fn label(n: u32) -> Label {
        Label {
            ratchet_pub: [9; 32],
            n,
        }
    }

    #[test]
    fn labels_are_saved_with_the_message_survive_forgetting_and_make_a_version_three_file() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let other = Identity::generate().unwrap();
        let p = opaque_packet(&sender, &owner);
        assert!(!inbox.has_label(sender.id(), &label(1)).unwrap());
        inbox
            .accept_inner(
                &owner,
                sender.public_key(),
                &p,
                inner_payload("labelled"),
                1000,
                Some(label(1)),
            )
            .unwrap();
        assert_eq!(file_version(&inbox), 3);
        assert!(inbox.has_label(sender.id(), &label(1)).unwrap());
        // The label belongs to that contact and to that exact label.
        assert!(!inbox.has_label(other.id(), &label(1)).unwrap());
        assert!(!inbox.has_label(sender.id(), &label(2)).unwrap());
        let raw = fs::read_to_string(&inbox.path).unwrap();
        assert!(raw.contains(&"09".repeat(32)));
        // Reload: the label and the message survive; the listing is unchanged by the label.
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let mut restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert!(restarted.has_label(sender.id(), &label(1)).unwrap());
        let entry = restarted.list(Some(&channel))["entries"][0].clone();
        assert!(entry.get("plain_after_secure").is_none(), "{entry}");
        // Forgetting keeps the label in the marker (version stays 3 while the marker exists).
        restarted
            .forget(p.id, None, Scope::Owner(Some(&channel)))
            .unwrap();
        assert_eq!(file_version(&restarted), 3);
        assert!(restarted.has_label(sender.id(), &label(1)).unwrap());
        assert!(!restarted.retained_from(p.id, sender.id()).unwrap());
        let again = Inbox::open(restarted.path.clone(), &owner).unwrap();
        assert!(again.has_label(sender.id(), &label(1)).unwrap());
    }

    #[test]
    fn a_plain_message_flagged_after_secure_is_stored_listed_and_versioned() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let p = packet(&sender, &owner);
        inbox
            .accept_flagged(&owner, sender.public_key(), &p, 1000, true)
            .unwrap();
        assert_eq!(file_version(&inbox), 3);
        let restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let entry = restarted.list(None)["entries"][0].clone();
        assert_eq!(entry["plain_after_secure"], true);
        assert_eq!(
            restarted
                .read(p.id, None, &owner, Scope::Owner(None))
                .unwrap()["text"],
            "private received 🌍"
        );
        // An unflagged plain message adds no field and keeps the file at version 1 when alone.
        let (_d2, owner2, sender2, mut inbox2) = fixture();
        let q = packet(&sender2, &owner2);
        inbox2
            .accept_flagged(&owner2, sender2.public_key(), &q, 1000, false)
            .unwrap();
        assert_eq!(file_version(&inbox2), 1);
        assert!(
            inbox2.list(None)["entries"][0]
                .get("plain_after_secure")
                .is_none()
        );
    }

    #[test]
    fn older_versions_refuse_labels_and_flags_and_still_load_without_them() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let p = opaque_packet(&sender, &owner);
        inbox
            .accept_inner(
                &owner,
                sender.public_key(),
                &p,
                inner_payload("x"),
                1,
                Some(label(7)),
            )
            .unwrap();
        let pristine = fs::read(&inbox.path).unwrap();
        for version in [1, 2] {
            rewrite(&inbox, |d| d["version"] = json!(version));
            let error = Inbox::open(inbox.path.clone(), &owner).err().unwrap();
            assert!(
                error.to_string().contains("cannot hold"),
                "version {version}: {error}"
            );
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // A label without a sealed inner payload is refused too.
        rewrite(&inbox, |d| {
            d["messages"][0].as_object_mut().unwrap().remove("inner");
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        // A forgotten marker with a label is refused in a version 2 file.
        let mut open = Inbox::open(inbox.path.clone(), &owner).unwrap();
        open.forget(
            p.id,
            None,
            Scope::Owner(Some(&"org.example.chat".parse().unwrap())),
        )
        .unwrap();
        rewrite(&open, |d| d["version"] = json!(2));
        let error = Inbox::open(open.path.clone(), &owner).err().unwrap();
        assert!(error.to_string().contains("cannot hold"), "{error}");
        // Version 1 and 2 files without any of the new fields keep loading.
        let (_d, owner2, sender2, mut plain) = fixture();
        plain
            .accept(&owner2, sender2.public_key(), &packet(&sender2, &owner2), 1)
            .unwrap();
        assert_eq!(file_version(&plain), 1);
        assert!(Inbox::open(plain.path.clone(), &owner2).is_ok());
        let (_d3, owner3, sender3, mut with_inner) = fixture();
        with_inner
            .accept_inner(
                &owner3,
                sender3.public_key(),
                &opaque_packet(&sender3, &owner3),
                inner_payload("y"),
                1,
                None,
            )
            .unwrap();
        assert_eq!(file_version(&with_inner), 2);
        assert!(Inbox::open(with_inner.path.clone(), &owner3).is_ok());
    }

    /// A sealed envelope from `owner` to `sender`, standing in for a minted receipt.
    fn receipt_envelope(owner: &Identity, sender: &Identity) -> Envelope {
        owner
            .seal(
                sender.public_key(),
                Payload::Receipt {
                    message_id: Uuid::new_v4(),
                },
            )
            .unwrap()
    }

    #[test]
    fn a_receipt_is_stored_once_with_the_message_survives_restart_and_makes_a_version_four_file() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let secure = opaque_packet(&sender, &owner);
        let plain = packet(&sender, &owner);
        assert!(matches!(
            inbox.receipt_slot(sender.id(), secure.id).unwrap(),
            ReceiptSlot::Absent
        ));
        inbox
            .accept_inner(
                &owner,
                sender.public_key(),
                &secure,
                inner_payload("secure"),
                1000,
                Some(label(1)),
            )
            .unwrap();
        inbox
            .accept(&owner, sender.public_key(), &plain, 1000)
            .unwrap();
        assert!(matches!(
            inbox.receipt_slot(sender.id(), secure.id).unwrap(),
            ReceiptSlot::Unminted
        ));
        assert!(matches!(
            inbox.receipt_slot(sender.id(), plain.id).unwrap(),
            ReceiptSlot::Plain
        ));
        assert_eq!(file_version(&inbox), 3, "no receipt yet");
        let receipt = receipt_envelope(&owner, &sender);
        assert!(
            inbox
                .store_receipt(sender.id(), secure.id, receipt.clone())
                .unwrap()
        );
        assert_eq!(file_version(&inbox), 4);
        // The first stored receipt wins; a second call changes nothing.
        let bytes = fs::read(&inbox.path).unwrap();
        assert!(
            !inbox
                .store_receipt(sender.id(), secure.id, receipt_envelope(&owner, &sender))
                .unwrap()
        );
        assert_eq!(fs::read(&inbox.path).unwrap(), bytes);
        let restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let ReceiptSlot::Stored(stored) = restarted.receipt_slot(sender.id(), secure.id).unwrap()
        else {
            panic!("the receipt survives a restart");
        };
        assert_eq!(
            serde_json::to_vec(&*stored).unwrap(),
            serde_json::to_vec(&receipt).unwrap()
        );
        // A plain message and an unknown id never get one.
        assert!(
            inbox
                .store_receipt(sender.id(), plain.id, receipt_envelope(&owner, &sender))
                .is_err()
        );
        assert!(
            inbox
                .store_receipt(sender.id(), Uuid::new_v4(), receipt.clone())
                .is_err()
        );
        // Another contact's message id is not ours to answer.
        assert!(matches!(
            inbox.receipt_slot(owner.id(), secure.id).unwrap(),
            ReceiptSlot::Absent
        ));
        // Forgetting drops the receipt bytes and keeps only the marker's label.
        let mut restarted = restarted;
        restarted
            .forget(
                secure.id,
                None,
                Scope::Owner(Some(&"org.example.chat".parse().unwrap())),
            )
            .unwrap();
        assert!(matches!(
            restarted.receipt_slot(sender.id(), secure.id).unwrap(),
            ReceiptSlot::Absent
        ));
        assert!(
            !fs::read_to_string(&restarted.path)
                .unwrap()
                .contains("\"receipt\"")
        );
    }

    #[test]
    fn a_receipt_in_an_older_version_or_with_wrong_endpoints_is_refused() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let secure = opaque_packet(&sender, &owner);
        inbox
            .accept_inner(
                &owner,
                sender.public_key(),
                &secure,
                inner_payload("secure"),
                1000,
                Some(label(1)),
            )
            .unwrap();
        inbox
            .store_receipt(sender.id(), secure.id, receipt_envelope(&owner, &sender))
            .unwrap();
        let pristine = fs::read(&inbox.path).unwrap();
        for version in [1, 2, 3] {
            rewrite(&inbox, |d| d["version"] = json!(version));
            let error = Inbox::open(inbox.path.clone(), &owner).err().unwrap();
            assert!(
                error.to_string().contains("cannot hold")
                    || error.to_string().contains("receipt without a version 4"),
                "version {version}: {error}"
            );
            if version == 3 {
                assert!(error.to_string().contains("receipt without a version 4"));
            }
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // A receipt that is not from the owner to the sender, or on a message with no label.
        let stranger = Identity::generate().unwrap();
        let wrong_source = receipt_envelope(&stranger, &sender);
        rewrite(&inbox, |d| {
            d["messages"][0]["receipt"] = serde_json::to_value(&wrong_source).unwrap()
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        rewrite(&inbox, |d| {
            d["messages"][0].as_object_mut().unwrap().remove("label");
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        // An unknown field next to it is still refused, and the pristine file loads.
        rewrite(&inbox, |d| d["messages"][0]["receipts"] = json!([]));
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_ok());
    }

    // ----- slice 4a part 1: the inner id is the message id --------------------------------------

    fn accept_as(
        inbox: &mut Inbox,
        owner: &Identity,
        sender: &Identity,
        packet: &Envelope,
        message_id: Uuid,
        text: &str,
        label: Option<Label>,
    ) -> Result<Acceptance> {
        inbox.accept_inner_as(
            owner,
            sender.public_key(),
            packet,
            message_id,
            inner_payload(text),
            1000,
            label,
        )
    }

    #[test]
    fn a_record_keyed_by_an_inner_id_lists_reads_forgets_and_receipts_by_that_id() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let (packet, inner_id) = (opaque_packet(&sender, &owner), Uuid::new_v4());
        assert_ne!(packet.id, inner_id);
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &packet,
                inner_id,
                "by inner id",
                Some(label(1))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        // Version 5 only while such a record exists, the file names the inner id and no plaintext.
        assert_eq!(file_version(&inbox), 5);
        let raw = fs::read_to_string(&inbox.path).unwrap();
        assert!(raw.contains(&inner_id.to_string()) && !raw.contains("by inner id"));
        let restarted = Inbox::open(inbox.path.clone(), &owner).unwrap();
        let mut inbox = restarted;
        let listing = inbox.list(Some(&channel));
        assert_eq!(listing["entries"][0]["message_id"], json!(inner_id));
        assert_eq!(
            inbox
                .read(inner_id, None, &owner, Scope::Owner(Some(&channel)))
                .unwrap()["text"],
            "by inner id"
        );
        assert!(
            inbox
                .read(packet.id, None, &owner, Scope::Owner(Some(&channel)))
                .is_err(),
            "the envelope id names nothing"
        );
        assert!(inbox.retained_from(inner_id, sender.id()).unwrap());
        assert!(!inbox.retained_from(packet.id, sender.id()).unwrap());
        assert!(matches!(
            inbox.receipt_slot(sender.id(), inner_id).unwrap(),
            ReceiptSlot::Unminted
        ));
        assert!(matches!(
            inbox.receipt_slot(sender.id(), packet.id).unwrap(),
            ReceiptSlot::Absent
        ));
        assert_eq!(
            inbox.message_for_label(sender.id(), &label(1)).unwrap(),
            Some(inner_id)
        );
        assert_eq!(
            inbox.message_for_label(sender.id(), &label(2)).unwrap(),
            None
        );
        assert_eq!(
            inbox.message_for_label(owner.id(), &label(1)).unwrap(),
            None
        );
        let receipt = receipt_envelope(&owner, &sender);
        assert!(
            inbox
                .store_receipt(sender.id(), inner_id, receipt.clone())
                .unwrap()
        );
        assert!(
            inbox
                .store_receipt(sender.id(), packet.id, receipt_envelope(&owner, &sender))
                .is_err()
        );
        assert_eq!(
            file_version(&inbox),
            5,
            "the message_id wins over the receipt"
        );
        let again = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert!(matches!(
            again.receipt_slot(sender.id(), inner_id).unwrap(),
            ReceiptSlot::Stored(_)
        ));
        // Forgetting by the inner id leaves a marker keyed by the inner id (with its label);
        // the file goes back to an older version once no record needs the field.
        inbox
            .forget(inner_id, None, Scope::Owner(Some(&channel)))
            .unwrap();
        assert!(!inbox.retained_from(inner_id, sender.id()).unwrap());
        assert!(inbox.has_label(sender.id(), &label(1)).unwrap());
        assert_eq!(
            inbox.message_for_label(sender.id(), &label(1)).unwrap(),
            None
        );
        assert_eq!(file_version(&inbox), 3, "only the marker's label is left");
    }

    #[test]
    fn two_inner_deliveries_of_one_message_id_are_one_record_whatever_the_envelope_or_ciphertext() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let inner_id = Uuid::new_v4();
        let (first, second) = (
            opaque_packet(&sender, &owner),
            Envelope {
                ciphertext: vec![9; 1300],
                ..opaque_packet(&sender, &owner)
            },
        );
        assert_ne!(first.content_hash(), second.content_hash());
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &first,
                inner_id,
                "one",
                Some(label(1))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        assert!(!inbox.has_label(sender.id(), &label(2)).unwrap());
        // The original and a re-encryption: another envelope id, another ciphertext, another
        // label. A duplicate: no second record and not a conflict; only the new label is
        // remembered with the message (a repeat of that ciphertext is a duplicate too).
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &second,
                inner_id,
                "one",
                Some(label(2))
            )
            .unwrap(),
            Acceptance::Duplicate
        ));
        assert_eq!(file_version(&inbox), 5);
        assert!(inbox.has_label(sender.id(), &label(2)).unwrap());
        assert_eq!(
            inbox.message_for_label(sender.id(), &label(2)).unwrap(),
            Some(inner_id)
        );
        let document: Value = serde_json::from_slice(&fs::read(&inbox.path).unwrap()).unwrap();
        assert_eq!(document["messages"].as_array().unwrap().len(), 1);
        assert_eq!(
            document["messages"][0]["more_labels"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let bytes = fs::read(&inbox.path).unwrap();
        // The same label again, or the first one, changes nothing.
        for again in [label(2), label(1)] {
            assert!(matches!(
                accept_as(
                    &mut inbox,
                    &owner,
                    &sender,
                    &second,
                    inner_id,
                    "one",
                    Some(again)
                )
                .unwrap(),
                Acceptance::Duplicate
            ));
        }
        assert_eq!(fs::read(&inbox.path).unwrap(), bytes, "nothing was written");
        // Remembered labels need a version 5 file and a labelled, sealed record.
        let pristine = fs::read(&inbox.path).unwrap();
        rewrite(&inbox, |d| {
            d["version"] = json!(4);
            d["messages"][0]
                .as_object_mut()
                .unwrap()
                .remove("message_id");
        });
        let error = Inbox::open(inbox.path.clone(), &owner).err().unwrap();
        assert!(
            error.to_string().contains("invalid inbox label list"),
            "{error}"
        );
        fs::write(&inbox.path, &pristine).unwrap();
        // The list is bounded, oldest first.
        for n in 3..3 + MAX_MORE_LABELS as u32 + 2 {
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &second,
                inner_id,
                "one",
                Some(label(n)),
            )
            .unwrap();
        }
        let document: Value = serde_json::from_slice(&fs::read(&inbox.path).unwrap()).unwrap();
        assert_eq!(
            document["messages"][0]["more_labels"]
                .as_array()
                .unwrap()
                .len(),
            MAX_MORE_LABELS
        );
        assert!(
            !inbox.has_label(sender.id(), &label(2)).unwrap(),
            "dropped, oldest first"
        );
        assert!(
            inbox
                .has_label(sender.id(), &label(3 + MAX_MORE_LABELS as u32 + 1))
                .unwrap()
        );
        assert!(
            inbox.has_label(sender.id(), &label(1)).unwrap(),
            "the first label stays"
        );
        assert_eq!(inbox.list(None)["entries"].as_array().unwrap().len(), 0);
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        assert_eq!(
            inbox.list(Some(&channel))["entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Same inner id from ANOTHER source is another message (S-21), never a duplicate of ours.
        let stranger = Identity::generate().unwrap();
        let foreign = opaque_packet(&stranger, &owner);
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &stranger,
                &foreign,
                inner_id,
                "x",
                Some(label(3))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        // A forgotten message stays forgotten whatever carries it again; the marker keeps the
        // remembered labels and learns a new one.
        inbox
            .forget(inner_id, Some(sender.id()), Scope::Owner(Some(&channel)))
            .unwrap();
        assert!(inbox.has_label(sender.id(), &label(1)).unwrap());
        assert!(
            inbox
                .has_label(sender.id(), &label(3 + MAX_MORE_LABELS as u32 + 1))
                .unwrap()
        );
        assert_eq!(
            inbox
                .message_for_label(sender.id(), &label(3 + MAX_MORE_LABELS as u32 + 1))
                .unwrap(),
            None
        );
        assert!(!inbox.has_label(sender.id(), &label(500)).unwrap());
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &second,
                inner_id,
                "one",
                Some(label(500))
            )
            .unwrap(),
            Acceptance::Forgotten
        ));
        assert!(inbox.has_label(sender.id(), &label(500)).unwrap());
        let reloaded = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert!(reloaded.has_label(sender.id(), &label(500)).unwrap());
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &second,
                inner_id,
                "one",
                Some(label(2))
            )
            .unwrap(),
            Acceptance::Forgotten
        ));
        // The stranger's own message with that id is untouched by our marker.
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &stranger,
                &foreign,
                inner_id,
                "x",
                Some(label(3))
            )
            .unwrap(),
            Acceptance::Duplicate
        ));
    }

    fn text_of(inbox: &Inbox, owner: &Identity, id: Uuid, source: Option<NodeId>) -> Result<Value> {
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        inbox
            .read(id, source, owner, Scope::Owner(Some(&channel)))
            .map(|read| read["text"].clone())
    }

    /// Security review E-1 (S-21): a message is the pair (sender, id). A contact that saw another
    /// contact's message id in transit (a forwarding relay sees the envelope id, and a first
    /// `Secure` send uses it as the inner id too) and used it first no longer blocks the genuine
    /// message, before or after its own message is forgotten, for `Secure` and plain messages.
    #[test]
    fn a_contact_cannot_claim_another_contacts_message_id_first() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let squatter = Identity::generate().unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        // Secure: the squatter's message with id X arrives first, then the genuine one.
        let stolen = Uuid::new_v4();
        let squat = opaque_packet(&squatter, &owner);
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &squatter,
                &squat,
                stolen,
                "decoy",
                Some(label(1))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        assert_eq!(file_version(&inbox), 5, "one id, one sender");
        let genuine = opaque_packet(&sender, &owner);
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &genuine,
                stolen,
                "real",
                Some(label(1))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        assert_eq!(file_version(&inbox), 6, "one id from two senders");
        assert_eq!(
            inbox.list(Some(&channel))["entries"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // A redelivery of either is a duplicate of its own record.
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &genuine,
                stolen,
                "real",
                Some(label(2))
            )
            .unwrap(),
            Acceptance::Duplicate
        ));
        // The id alone no longer names one message: the inbox refuses to guess.
        let ambiguous = text_of(&inbox, &owner, stolen, None).unwrap_err();
        assert!(
            ambiguous.to_string().contains("name the sender"),
            "{ambiguous}"
        );
        assert!(
            inbox
                .forget(stolen, None, Scope::Owner(Some(&channel)))
                .is_err()
        );
        assert_eq!(
            text_of(&inbox, &owner, stolen, Some(sender.id())).unwrap(),
            "real"
        );
        assert_eq!(
            text_of(&inbox, &owner, stolen, Some(squatter.id())).unwrap(),
            "decoy"
        );
        assert!(text_of(&inbox, &owner, stolen, Some(owner.id())).is_err());
        // Both survive a restart; then forgetting the decoy leaves the genuine one alone.
        let mut inbox = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert_eq!(
            text_of(&inbox, &owner, stolen, Some(sender.id())).unwrap(),
            "real"
        );
        inbox
            .forget(stolen, Some(squatter.id()), Scope::Owner(Some(&channel)))
            .unwrap();
        assert_eq!(
            file_version(&inbox),
            6,
            "a forgotten marker still holds the id"
        );
        assert_eq!(text_of(&inbox, &owner, stolen, None).unwrap(), "real");
        inbox
            .forget(stolen, None, Scope::Owner(Some(&channel)))
            .unwrap();
        assert_eq!(
            file_version(&inbox),
            6,
            "two forgotten markers still share the id"
        );

        // A forgotten decoy does not block a genuine message that arrives later.
        let later = Uuid::new_v4();
        accept_as(
            &mut inbox,
            &owner,
            &squatter,
            &squat,
            later,
            "decoy",
            Some(label(7)),
        )
        .unwrap();
        inbox
            .forget(later, None, Scope::Owner(Some(&channel)))
            .unwrap();
        assert!(matches!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &genuine,
                later,
                "real",
                Some(label(7))
            )
            .unwrap(),
            Acceptance::New { .. }
        ));
        assert_eq!(text_of(&inbox, &owner, later, None).unwrap(), "real");

        // Plain: the squatter seals its own envelope under the genuine envelope's id.
        let real_plain = packet(&sender, &owner);
        let fake_plain = squatter
            .seal_with_id(
                owner.public_key(),
                Payload::Text {
                    reply: None,
                    text: "decoy".into(),
                },
                real_plain.id,
            )
            .unwrap();
        assert!(matches!(
            inbox
                .accept(&owner, squatter.public_key(), &fake_plain, 1000)
                .unwrap(),
            Acceptance::New { .. }
        ));
        assert!(matches!(
            inbox
                .accept(&owner, sender.public_key(), &real_plain, 1000)
                .unwrap(),
            Acceptance::New { .. }
        ));
        let read = inbox
            .read(real_plain.id, Some(sender.id()), &owner, Scope::Owner(None))
            .unwrap();
        assert_eq!(read["text"], "private received 🌍");
        // A plain repeat from the same sender keeps the content rule.
        let changed = sender
            .seal_with_id(
                owner.public_key(),
                Payload::Text {
                    reply: None,
                    text: "changed".into(),
                },
                real_plain.id,
            )
            .unwrap();
        assert!(
            inbox
                .accept(&owner, sender.public_key(), &changed, 1000)
                .is_err()
        );
    }

    #[test]
    fn an_app_sees_only_its_contacts_when_two_senders_share_an_id() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let other = Identity::generate().unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let id = Uuid::new_v4();
        accept_as(
            &mut inbox,
            &owner,
            &other,
            &opaque_packet(&other, &owner),
            id,
            "theirs",
            Some(label(1)),
        )
        .unwrap();
        accept_as(
            &mut inbox,
            &owner,
            &sender,
            &opaque_packet(&sender, &owner),
            id,
            "mine",
            Some(label(1)),
        )
        .unwrap();
        let contacts = [sender.id()];
        let scope = Scope::App {
            channel: &channel,
            contacts: &contacts,
        };
        // The other sender is outside the grant: never counted, never named.
        assert_eq!(inbox.read(id, None, &owner, scope).unwrap()["text"], "mine");
        let outside = inbox.read(id, Some(other.id()), &owner, scope).unwrap_err();
        assert_eq!(outside.to_string(), "unknown retained message");
        assert!(inbox.forget(id, Some(other.id()), scope).is_err());
        inbox.forget(id, None, scope).unwrap();
        assert_eq!(text_of(&inbox, &owner, id, None).unwrap(), "theirs");
    }

    #[test]
    fn one_id_from_two_senders_needs_a_version_six_file() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let other = Identity::generate().unwrap();
        let id = Uuid::new_v4();
        accept_as(
            &mut inbox,
            &owner,
            &other,
            &opaque_packet(&other, &owner),
            id,
            "a",
            Some(label(1)),
        )
        .unwrap();
        accept_as(
            &mut inbox,
            &owner,
            &sender,
            &opaque_packet(&sender, &owner),
            id,
            "b",
            Some(label(1)),
        )
        .unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_ok());
        rewrite(&inbox, |d| d["version"] = json!(5));
        let refused = Inbox::open(inbox.path.clone(), &owner).err().unwrap();
        assert!(
            format!("{refused:#}").contains("two senders"),
            "{refused:#}"
        );
        // The same pair twice is refused in any version.
        rewrite(&inbox, |d| {
            d["version"] = json!(6);
            let first = d["messages"][0].clone();
            d["messages"][1] = first;
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
    }

    #[test]
    fn plain_records_keep_the_content_hash_rule_and_a_nil_inner_id_is_refused() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let plain = packet(&sender, &owner);
        inbox
            .accept(&owner, sender.public_key(), &plain, 1000)
            .unwrap();
        // A different envelope claiming the same id as a plain record is a conflict.
        let impostor = Envelope {
            ciphertext: vec![1; 40],
            ..plain.clone()
        };
        assert!(
            inbox
                .accept_inner(
                    &owner,
                    sender.public_key(),
                    &impostor,
                    inner_payload("x"),
                    1,
                    None
                )
                .is_err()
        );
        assert!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &opaque_packet(&sender, &owner),
                plain.id,
                "x",
                Some(label(5))
            )
            .is_err(),
            "an inner message cannot take the id of a plain record"
        );
        assert!(
            accept_as(
                &mut inbox,
                &owner,
                &sender,
                &opaque_packet(&sender, &owner),
                Uuid::nil(),
                "x",
                None
            )
            .is_err()
        );
        // The same plain envelope with another hop budget is still a duplicate.
        let mut again = plain.clone();
        again.remaining_hops = 0;
        assert!(matches!(
            inbox
                .accept(&owner, sender.public_key(), &again, 2)
                .unwrap(),
            Acceptance::Duplicate
        ));
        assert_eq!(file_version(&inbox), 1);
    }

    #[test]
    fn a_message_id_needs_a_version_5_file_an_inner_payload_and_must_differ_from_the_envelope_id() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let (packet, inner_id) = (opaque_packet(&sender, &owner), Uuid::new_v4());
        accept_as(
            &mut inbox,
            &owner,
            &sender,
            &packet,
            inner_id,
            "x",
            Some(label(1)),
        )
        .unwrap();
        let pristine = fs::read(&inbox.path).unwrap();
        for version in [1, 2, 3, 4] {
            rewrite(&inbox, |d| d["version"] = json!(version));
            let error = Inbox::open(inbox.path.clone(), &owner).err().unwrap();
            assert!(
                error.to_string().contains("invalid inbox message id"),
                "version {version}: {error}"
            );
            fs::write(&inbox.path, &pristine).unwrap();
        }
        for bad in [json!(Uuid::nil()), json!(packet.id), json!("nope")] {
            rewrite(&inbox, |d| d["messages"][0]["message_id"] = bad.clone());
            assert!(Inbox::open(inbox.path.clone(), &owner).is_err(), "{bad}");
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // A message_id on a record without a sealed inner payload.
        rewrite(&inbox, |d| {
            d["messages"][0].as_object_mut().unwrap().remove("inner");
            d["messages"][0].as_object_mut().unwrap().remove("label");
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        // The sealed payload is bound to the inner id: moving the record to another id fails.
        rewrite(&inbox, |d| {
            d["messages"][0]["message_id"] = json!(Uuid::new_v4())
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_ok());
        // Two records may not share an inner id (and an inner id may not repeat a plain id).
        let other = opaque_packet(&sender, &owner);
        accept_as(
            &mut inbox,
            &owner,
            &sender,
            &other,
            Uuid::new_v4(),
            "y",
            Some(label(2)),
        )
        .unwrap();
        let two = fs::read(&inbox.path).unwrap();
        let document: Value = serde_json::from_slice(&two).unwrap();
        let second_message_id = document["messages"][1]["message_id"].clone();
        rewrite(&inbox, |d| {
            d["messages"][0]["message_id"] = second_message_id.clone()
        });
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
    }

    // ----- E-15: per-app shares and expiry ------------------------------------------------------

    const WALL: u64 = 1_800_000_000_000;

    fn app(name: &str) -> AppChannel {
        name.parse().unwrap()
    }

    fn text_for(sender: &Identity, owner: &Identity, channel: Option<&AppChannel>) -> Envelope {
        sender
            .seal(
                owner.public_key(),
                Payload::text("x".into(), channel.cloned()),
            )
            .unwrap()
    }

    fn reason(error: anyhow::Error) -> &'static str {
        error.downcast::<ShareFull>().unwrap().reason
    }

    #[test]
    fn e15_each_app_has_16_places_and_16_stay_for_own_messages() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let key = sender.public_key();
        let (a, b, c, d) = (
            app("org.example.a"),
            app("org.example.b"),
            app("org.example.c"),
            app("org.example.d"),
        );
        let mut first_of_a = None;
        for channel in [&a, &b, &c] {
            for _ in 0..APP_SHARE_MESSAGES {
                let p = text_for(&sender, &owner, Some(channel));
                assert!(matches!(
                    inbox.accept(&owner, key, &p, 1000).unwrap(),
                    Acceptance::New { .. }
                ));
                first_of_a.get_or_insert(p);
            }
        }
        let first_of_a = first_of_a.unwrap();
        let p = text_for(&sender, &owner, Some(&a));
        assert_eq!(
            reason(inbox.accept(&owner, key, &p, 1000).unwrap_err()),
            "16 messages"
        );
        let p = text_for(&sender, &owner, Some(&d));
        assert_eq!(
            reason(inbox.accept(&owner, key, &p, 1000).unwrap_err()),
            "48 places for all apps"
        );
        // A duplicate is still recognised (and receipted by the caller) while its share is full.
        assert!(matches!(
            inbox.accept(&owner, key, &first_of_a, 1000).unwrap(),
            Acceptance::Duplicate
        ));
        for _ in 0..OWN_RESERVED {
            let p = text_for(&sender, &owner, None);
            assert!(matches!(
                inbox.accept(&owner, key, &p, 1000).unwrap(),
                Acceptance::New { .. }
            ));
        }
        let p = text_for(&sender, &owner, None);
        let error = inbox.accept(&owner, key, &p, 1000).unwrap_err();
        assert!(error.downcast_ref::<ShareFull>().is_none());
        assert!(error.to_string().contains("inbox full"), "{error:#}");
        let list = inbox.list(None);
        assert_eq!(list["app_places_left"], 0);
        assert_eq!(list["apps_full"], true);
        assert_eq!(list["shares"].as_array().unwrap().len(), 3);
        assert!(
            list["shares"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["full"] == true && s["messages"] == 16)
        );
        assert_eq!(inbox.summary()["app_messages"], 48);
        assert_eq!(inbox.summary()["full_shares"], 3);
        // Once the app forgets one, its share takes a new message again.
        inbox
            .forget(first_of_a.id, None, Scope::Owner(Some(&a)))
            .unwrap();
        let p = text_for(&sender, &owner, Some(&a));
        assert!(matches!(
            inbox.accept(&owner, key, &p, 1000).unwrap(),
            Acceptance::New { .. }
        ));
    }

    #[test]
    fn e15_byte_limits_per_app_and_for_all_apps_keep_the_own_places() {
        let (_directory, owner, sender, mut inbox) = fixture();
        // 1024 forgotten markers that each carry a ratchet label.
        let mut next = inbox.document.clone();
        next.forgotten = (0..FORGOTTEN_CAPACITY)
            .map(|n| Forgotten {
                message_id: Uuid::new_v4(),
                source: sender.id(),
                content_hash: [255; 32],
                label: Some(Label {
                    ratchet_pub: [255; 32],
                    n: n as u32,
                }),
                more_labels: Vec::new(),
            })
            .collect();
        inbox.commit(next).unwrap();
        // Crafted maximum-size envelopes carrying maximum control texts (about 38 KB a record).
        let big = || Envelope {
            version: pathweft_core::VERSION,
            id: Uuid::new_v4(),
            source: sender.id(),
            destination: owner.id(),
            remaining_hops: 8,
            nonce: [255; 24],
            ciphertext: vec![255; pathweft_core::MAX_CIPHERTEXT_BYTES],
        };
        let text = |channel: Option<&AppChannel>| {
            Payload::text(
                "\u{1}".repeat(pathweft_core::MAX_TEXT_BYTES),
                channel.cloned(),
            )
        };
        let mut fill = |channel: &AppChannel| {
            let mut stored = 0;
            loop {
                match inbox.accept_inner(
                    &owner,
                    sender.public_key(),
                    &big(),
                    text(Some(channel)),
                    1000,
                    None,
                ) {
                    Ok(_) => stored += 1,
                    Err(error) => return (stored, reason(error)),
                }
            }
        };
        let (stored_a, why_a) = fill(&app("org.example.a"));
        assert_eq!(why_a, "512 KiB");
        assert!((1..APP_SHARE_MESSAGES).contains(&stored_a), "{stored_a}");
        let (_, why_b) = fill(&app("org.example.b"));
        assert_eq!(why_b, "768 KiB for all apps");
        for _ in 0..OWN_RESERVED {
            assert!(matches!(
                inbox
                    .accept_inner(&owner, sender.public_key(), &big(), text(None), 1000, None)
                    .unwrap(),
                Acceptance::New { .. }
            ));
        }
        assert!(fs::metadata(&inbox.path).unwrap().len() <= MAX_FILE_BYTES as u64);
    }

    #[test]
    fn e15_app_messages_expire_seven_days_after_arrival_with_a_start_grace() {
        let (directory, owner, sender, mut inbox) = fixture();
        let key = sender.public_key();
        let a = app("org.example.a");
        let app_message = text_for(&sender, &owner, Some(&a));
        let own = text_for(&sender, &owner, None);
        let unstamped = text_for(&sender, &owner, Some(&a));
        inbox.accept(&owner, key, &app_message, WALL).unwrap();
        inbox.accept(&owner, key, &own, WALL).unwrap();
        // Arrived while the clock was not set.
        inbox.accept(&owner, key, &unstamped, 1000).unwrap();
        let stamp = |inbox: &Inbox| {
            inbox
                .document
                .messages
                .iter()
                .find(|m| m.packet.id == unstamped.id)
                .unwrap()
                .received_at_ms
        };
        // Without a set clock nothing happens.
        assert!(
            inbox
                .expire_apps_at(1000 + APP_MESSAGE_LIFETIME_MS, true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(stamp(&inbox), 1000);
        // The first pass with a set clock counts its age from then.
        assert!(inbox.expire_apps_at(WALL, true).unwrap().is_empty());
        assert_eq!(stamp(&inbox), WALL);
        let due = WALL + APP_MESSAGE_LIFETIME_MS;
        assert!(inbox.expire_apps_at(due - 1, true).unwrap().is_empty());
        // In the start grace nothing expires.
        assert!(inbox.expire_apps_at(due, false).unwrap().is_empty());
        assert_eq!(inbox.document.messages.len(), 3);
        assert_eq!(
            inbox.expire_apps_at(due, true).unwrap(),
            vec![(a.clone(), 2)]
        );
        assert_eq!(inbox.expired_count(&a), 2);
        assert_eq!(
            inbox.shares(),
            vec![
                json!({"channel":"org.example.a","messages":0,"bytes":0,"full":false,"expired":2})
            ]
        );
        let left = inbox.entries(Scope::Owner(None));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["message_id"], json!(own.id));
        // A replay of an expired message is not stored again.
        assert!(matches!(
            inbox.accept(&owner, key, &app_message, due).unwrap(),
            Acceptance::Forgotten
        ));
        // The timer's call is held by the grace right after a start.
        let fresh = text_for(&sender, &owner, Some(&a));
        inbox.accept(&owner, key, &fresh, WALL).unwrap();
        assert!(inbox.expire_apps(WALL * 2).unwrap().is_empty());
        assert_eq!(inbox.entries(Scope::Owner(Some(&a))).len(), 1);
        // The count told to the app is kept in memory only.
        drop(inbox);
        let reopened = Inbox::open(directory.0.join("inbox.json"), &owner).unwrap();
        assert_eq!(reopened.expired_count(&a), 0);
    }

    #[test]
    fn e15_forgetting_an_app_deletes_its_messages_and_leaves_markers() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let key = sender.public_key();
        let (a, b) = (app("org.example.a"), app("org.example.b"));
        let of_a: Vec<_> = (0..3)
            .map(|_| text_for(&sender, &owner, Some(&a)))
            .collect();
        for p in &of_a {
            inbox.accept(&owner, key, p, 1000).unwrap();
        }
        inbox
            .accept(&owner, key, &text_for(&sender, &owner, Some(&b)), 1000)
            .unwrap();
        inbox
            .accept(&owner, key, &text_for(&sender, &owner, None), 1000)
            .unwrap();
        assert_eq!(inbox.delete_channel(&a).unwrap(), 3);
        assert!(inbox.entries(Scope::Owner(Some(&a))).is_empty());
        assert_eq!(inbox.entries(Scope::Owner(Some(&b))).len(), 1);
        assert_eq!(inbox.entries(Scope::Owner(None)).len(), 1);
        assert!(matches!(
            inbox.accept(&owner, key, &of_a[0], 1000).unwrap(),
            Acceptance::Forgotten
        ));
        assert_eq!(inbox.delete_channel(&a).unwrap(), 0);
    }

    // ----- PENDING E-1: the unconfirmed flag lives in the record --------------------------------

    /// Saves a sealed text with the given flag, as the node does for a `Secure` text.
    fn accept_flagged_inner(
        inbox: &mut Inbox,
        owner: &Identity,
        sender: &Identity,
        message_id: Uuid,
        label: Option<Label>,
        unconfirmed: bool,
    ) -> Acceptance {
        // The envelope carries the message id itself (no `message_id` field, so the file stays
        // at the lowest version the flag and label allow).
        let mut packet = opaque_packet(sender, owner);
        packet.id = message_id;
        inbox
            .accept_inner_unconfirmed(
                owner,
                sender.public_key(),
                &packet,
                message_id,
                inner_payload("restart text"),
                1000,
                label,
                unconfirmed,
            )
            .unwrap()
    }

    #[test]
    fn an_unconfirmed_text_is_saved_listed_read_and_survives_a_restart() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let (flagged, unflagged) = (Uuid::new_v4(), Uuid::new_v4());
        accept_flagged_inner(&mut inbox, &owner, &sender, flagged, Some(label(1)), true);
        accept_flagged_inner(
            &mut inbox,
            &owner,
            &sender,
            unflagged,
            Some(label(2)),
            false,
        );
        assert_eq!(file_version(&inbox), 7);
        for open in [
            Inbox::open(inbox.path.clone(), &owner).unwrap(),
            Inbox::open(inbox.path.clone(), &owner).unwrap(),
        ] {
            let scope = Scope::Owner(Some(&channel));
            let entries = open.entries(scope);
            let row = |id: Uuid| {
                entries
                    .iter()
                    .find(|e| e["message_id"] == json!(id))
                    .unwrap()
                    .clone()
            };
            assert_eq!(row(flagged)["unconfirmed"], true);
            // Only a true flag is listed, as for `plain_after_secure`.
            assert!(row(unflagged).get("unconfirmed").is_none());
            let read = open.read(flagged, None, &owner, scope).unwrap();
            assert_eq!(read["unconfirmed"], true);
            assert_eq!(read["text"], "restart text");
            assert!(open.read(unflagged, None, &owner, scope).unwrap()["unconfirmed"].is_null());
        }
    }

    #[test]
    fn a_node_that_never_sees_the_flag_keeps_writing_older_files() {
        let (_directory, owner, sender, mut inbox) = fixture();
        accept_flagged_inner(
            &mut inbox,
            &owner,
            &sender,
            Uuid::new_v4(),
            Some(label(1)),
            false,
        );
        assert_eq!(file_version(&inbox), 3);
        let raw = fs::read_to_string(&inbox.path).unwrap();
        assert!(!raw.contains("unconfirmed"), "{raw}");
    }

    #[test]
    fn the_flag_is_never_set_or_cleared_on_a_message_already_held() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        accept_flagged_inner(&mut inbox, &owner, &sender, first, Some(label(1)), true);
        accept_flagged_inner(&mut inbox, &owner, &sender, second, Some(label(2)), false);
        // The same messages again, with the opposite flag and a new label (a re-encryption).
        assert!(matches!(
            accept_flagged_inner(&mut inbox, &owner, &sender, first, Some(label(3)), false),
            Acceptance::Duplicate
        ));
        assert!(matches!(
            accept_flagged_inner(&mut inbox, &owner, &sender, second, Some(label(4)), true),
            Acceptance::Duplicate
        ));
        let entries = inbox.entries(Scope::Owner(Some(&"org.example.chat".parse().unwrap())));
        let flag = |id: Uuid| {
            entries
                .iter()
                .find(|e| e["message_id"] == json!(id))
                .unwrap()
                .get("unconfirmed")
                .cloned()
        };
        assert_eq!(flag(first), Some(json!(true)));
        assert_eq!(flag(second), None);
    }

    #[test]
    fn older_versions_refuse_the_unconfirmed_flag_and_still_load_without_it() {
        let (_directory, owner, sender, mut inbox) = fixture();
        accept_flagged_inner(
            &mut inbox,
            &owner,
            &sender,
            Uuid::new_v4(),
            Some(label(1)),
            true,
        );
        let pristine = fs::read(&inbox.path).unwrap();
        for version in 1..=6 {
            rewrite(&inbox, |d| d["version"] = json!(version));
            assert!(
                Inbox::open(inbox.path.clone(), &owner).is_err(),
                "version {version} must refuse the flag"
            );
            fs::write(&inbox.path, &pristine).unwrap();
        }
        // Without labels, versions 2 to 6 are refused for the flag itself.
        let (_d2, owner2, sender2, mut bare) = fixture();
        accept_flagged_inner(&mut bare, &owner2, &sender2, Uuid::new_v4(), None, true);
        let bare_file = fs::read(&bare.path).unwrap();
        for version in 2..=6 {
            rewrite(&bare, |d| d["version"] = json!(version));
            let error = Inbox::open(bare.path.clone(), &owner2).err().unwrap();
            assert!(
                error
                    .to_string()
                    .contains("cannot hold the unconfirmed flag"),
                "version {version}: {error}"
            );
            fs::write(&bare.path, &bare_file).unwrap();
        }
        // An unknown version is refused, and the pristine version 7 file loads.
        rewrite(&inbox, |d| d["version"] = json!(8));
        assert!(Inbox::open(inbox.path.clone(), &owner).is_err());
        fs::write(&inbox.path, &pristine).unwrap();
        assert!(Inbox::open(inbox.path.clone(), &owner).is_ok());
        // A file from before the flag (version 1 to 6, no field) loads unchanged: the entries
        // mean "not unconfirmed" and the next write keeps the lower version.
        let (_d3, owner3, sender3, mut before) = fixture();
        accept_flagged_inner(
            &mut before,
            &owner3,
            &sender3,
            Uuid::new_v4(),
            Some(label(1)),
            false,
        );
        let mut reopened = Inbox::open(before.path.clone(), &owner3).unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        assert!(
            reopened.entries(Scope::Owner(Some(&channel)))[0]
                .get("unconfirmed")
                .is_none()
        );
        accept_flagged_inner(
            &mut reopened,
            &owner3,
            &sender3,
            Uuid::new_v4(),
            Some(label(2)),
            false,
        );
        assert_eq!(file_version(&reopened), 3);
    }

    #[test]
    fn forgetting_the_last_flagged_text_returns_the_file_to_an_older_version() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let (flagged, other) = (Uuid::new_v4(), Uuid::new_v4());
        accept_flagged_inner(&mut inbox, &owner, &sender, flagged, Some(label(1)), true);
        accept_flagged_inner(&mut inbox, &owner, &sender, other, Some(label(2)), false);
        assert_eq!(file_version(&inbox), 7);
        inbox
            .forget(flagged, None, Scope::Owner(Some(&channel)))
            .unwrap();
        // The labels are still kept (in the marker and the other record): version 3.
        assert_eq!(file_version(&inbox), 3);
        let again = Inbox::open(inbox.path.clone(), &owner).unwrap();
        assert_eq!(again.entries(Scope::Owner(Some(&channel))).len(), 1);
        // The marker does not keep the flag.
        let raw = fs::read_to_string(&inbox.path).unwrap();
        assert!(!raw.contains("unconfirmed"), "{raw}");
    }

    #[test]
    fn an_app_sees_the_flag_only_on_messages_it_may_already_see() {
        let (_directory, owner, sender, mut inbox) = fixture();
        let other = Identity::generate().unwrap();
        let channel: AppChannel = "org.example.chat".parse().unwrap();
        let (mine, theirs) = (Uuid::new_v4(), Uuid::new_v4());
        accept_flagged_inner(&mut inbox, &owner, &sender, mine, Some(label(1)), true);
        accept_flagged_inner(&mut inbox, &owner, &other, theirs, Some(label(1)), true);
        let granted = [sender.id()];
        let scope = Scope::App {
            channel: &channel,
            contacts: &granted,
        };
        let rows = inbox.entries(scope);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["message_id"], json!(mine));
        assert_eq!(rows[0]["unconfirmed"], true);
        assert_eq!(
            inbox.read(mine, None, &owner, scope).unwrap()["unconfirmed"],
            true
        );
        // The other contact's flagged message is not listed and not readable by this app.
        assert!(inbox.read(theirs, None, &owner, scope).is_err());
        // The owner's untagged view holds neither (both belong to the app channel).
        assert!(inbox.entries(Scope::Owner(None)).is_empty());
    }
}
