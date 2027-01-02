//! The `Secure` payload (one Double Ratchet message carried inside the ordinary authenticated
//! envelope) and the `Inner` payload that the ratchet encrypts (docs/forward-secrecy-spec.md,
//! "Message format"). Pure data helpers: no clock, no randomness, no I/O.

use crate::{
    AppChannel, Error, FORMAT, GroupMessageCopy, GroupMessageReceipt, GroupMsgHave, GroupMsgSync,
    GroupMsgWant, ItemCodec, ItemKind, ItemRefuseReason, ItemWantStatus, MAX_TEXT_BYTES, NodeId,
    Payload, PhotoMeta, PieceRange, StorePlace, VoiceMeta, ratchet::Header,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Largest inner payload (the ratchet's plaintext JSON). Equals the node's
/// `MAX_INNER_PLAINTEXT_BYTES`. A 512-byte text of control characters escapes to about 3.1 KB of
/// JSON, so ordinary texts always fit; this is the hard bound.
pub const MAX_INNER_BYTES: usize = 4096;
/// Largest descriptor text an `InternetOffer` may carry, as encoded text
/// length: the exported `pathweft:internet-descriptor/1/...` string is the
/// prefix plus base64url of at most 1,600 decoded bytes, 2,165 characters.
pub const MAX_INTERNET_OFFER_RECORD_BYTES: usize = 2165;

fn validate_internet_offer(id: Uuid, record: &str) -> Result<(), Error> {
    if id.is_nil()
        || record.is_empty()
        || record.len() > MAX_INTERNET_OFFER_RECORD_BYTES
        || !record.starts_with("pathweft:internet-descriptor/1/")
    {
        return Err(Error::InvalidEnvelope("invalid internet offer"));
    }
    Ok(())
}
/// Tag bytes the ratchet AEAD appends.
const TAG_BYTES: usize = 16;
/// Smallest and largest ratchet ciphertext a `Secure` payload may carry.
pub const MIN_SECURE_CIPHERTEXT_BYTES: usize = TAG_BYTES;
pub const MAX_SECURE_CIPHERTEXT_BYTES: usize = MAX_INNER_BYTES + TAG_BYTES;
/// Longest canonical header (init block with a hello id): 32 + 4 + 4 + 1 + 32 + 1 + 8.
const MAX_HEADER_BYTES: usize = 82;

fn encoded_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4 - (3 - bytes % 3) % 3
}

/// Strict base64url without padding: canonical alphabet, no padding, no whitespace, and the
/// decoded bytes re-encode to exactly the input (so there is one text per byte string).
pub(crate) fn decode_strict(
    text: &str,
    min: usize,
    max: usize,
    what: &'static str,
) -> Result<Vec<u8>, Error> {
    if text.len() > encoded_len(max) || text.len() < encoded_len(min) {
        return Err(Error::InvalidEnvelope(what));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| Error::InvalidEnvelope(what))?;
    if bytes.len() < min || bytes.len() > max || URL_SAFE_NO_PAD.encode(&bytes) != text {
        return Err(Error::InvalidEnvelope(what));
    }
    Ok(bytes)
}

pub(crate) mod group_id {
    use super::NodeId;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(id: &NodeId, serializer: S) -> Result<S::Ok, S::Error> {
        crate::hex32::serialize(id.as_bytes(), serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NodeId, D::Error> {
        let bytes = crate::hex32::deserialize(deserializer)?;
        if bytes == [0; 32] {
            return Err(de::Error::custom("zero group or event id"));
        }
        Ok(NodeId(bytes))
    }
}

pub(crate) mod group_tips {
    use super::{NodeId, group_id};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Tip(#[serde(with = "group_id")] NodeId);

    pub fn serialize<S: Serializer>(tips: &[NodeId], serializer: S) -> Result<S::Ok, S::Error> {
        tips.iter()
            .copied()
            .map(Tip)
            .collect::<Vec<_>>()
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<NodeId>, D::Error> {
        Ok(Vec::<Tip>::deserialize(deserializer)?
            .into_iter()
            .map(|tip| tip.0)
            .collect())
    }
}

pub const MAX_GROUP_EVENTS: usize = 3;

pub(crate) fn validate_group_events(events: &[String]) -> Result<(), Error> {
    if !(1..=MAX_GROUP_EVENTS).contains(&events.len()) {
        return Err(Error::InvalidEnvelope("invalid group batch size"));
    }
    for event in events {
        decode_strict(
            event,
            1,
            crate::group::MAX_EVENT_WIRE,
            "invalid group event encoding",
        )?;
    }
    Ok(())
}

pub(crate) fn validate_group_have(tips: &[NodeId], version_hint: u8) -> Result<(), Error> {
    if version_hint == 0
        || tips.len() > crate::group::MAX_PARENTS
        || tips.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::InvalidEnvelope("invalid group summary"));
    }
    Ok(())
}

pub(crate) fn validate_secure(header: &str, ciphertext: &str) -> Result<(), Error> {
    let header = decode_strict(header, 41, MAX_HEADER_BYTES, "invalid secure header")?;
    Header::from_bytes(&header).map_err(|_| Error::InvalidEnvelope("invalid secure header"))?;
    decode_strict(
        ciphertext,
        MIN_SECURE_CIPHERTEXT_BYTES,
        MAX_SECURE_CIPHERTEXT_BYTES,
        "invalid secure ciphertext",
    )?;
    Ok(())
}

impl Payload {
    /// A `Secure` payload from a ratchet header and ciphertext (`ciphertext || tag`). Not
    /// validated here; `Identity::seal` and `Identity::open` validate it.
    pub fn secure(header: &Header, ciphertext: &[u8]) -> Payload {
        Payload::Secure {
            header: URL_SAFE_NO_PAD.encode(header.to_bytes()),
            ciphertext: URL_SAFE_NO_PAD.encode(ciphertext),
        }
    }

    /// The ratchet header and ciphertext of a `Secure` payload (strictly decoded again).
    pub fn decode_secure(&self) -> Result<(Header, Vec<u8>), Error> {
        let Payload::Secure { header, ciphertext } = self else {
            return Err(Error::InvalidEnvelope("not a secure payload"));
        };
        let header = decode_strict(header, 41, MAX_HEADER_BYTES, "invalid secure header")?;
        let header = Header::from_bytes(&header)
            .map_err(|_| Error::InvalidEnvelope("invalid secure header"))?;
        let ciphertext = decode_strict(
            ciphertext,
            MIN_SECURE_CIPHERTEXT_BYTES,
            MAX_SECURE_CIPHERTEXT_BYTES,
            "invalid secure ciphertext",
        )?;
        Ok((header, ciphertext))
    }
}

/// Why a node could not decrypt a `Secure` message and asks the sender to start over
/// (`Payload::SessionReset`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetReason {
    /// No session record at all for the contact and the message was not a first flight.
    NoSession,
    /// A first flight named a hello key that is not held (deleted or never issued).
    UnknownHello,
    /// Authentication failed on the live chain (or on a first flight).
    Auth,
    /// A gap of more than `MAX_SKIP` on the live chain.
    SkipLimit,
    Malformed,
}

impl ResetReason {
    pub fn name(self) -> &'static str {
        match self {
            ResetReason::NoSession => "no_session",
            ResetReason::UnknownHello => "unknown_hello",
            ResetReason::Auth => "auth",
            ResetReason::SkipLimit => "skip_limit",
            ResetReason::Malformed => "malformed",
        }
    }
}

/// The original a reply answers, named by its inner id only (never its text, so nobody can put
/// words into someone else's mouth). `mine` is true when the original was written by the one who
/// replies: it tells the receiver whether to look in its outbox (its own texts) or its inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyRef {
    pub to: Uuid,
    pub mine: bool,
}

/// The ratchet's plaintext: what a `Secure` message carries. Slice 3b adds receipts and receipt
/// requests, which name the message they are about (`message_id`) and have no id of their own.
/// Slice 4b-2 adds `SessionAck` (payload-free confirmation sent once by an initiator on first
/// receive so a responder's pending restart promotes without waiting for a second message).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Inner {
    ContactMailbox(crate::ContactMailbox),
    Text {
        id: Uuid,
        text: String,
        /// Left out of the JSON when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<ReplyRef>,
        /// The sender's clock when Send was pressed, in Unix milliseconds.
        sent_at_ms: u64,
    },
    AppText {
        id: Uuid,
        channel: AppChannel,
        text: String,
        sent_at_ms: u64,
    },
    GroupEvents {
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
        events: Vec<String>,
    },
    GroupHave {
        #[serde(with = "group_id")]
        group_id: NodeId,
        #[serde(with = "group_tips")]
        tips: Vec<NodeId>,
        count: u16,
        #[serde(with = "crate::hex32")]
        digest: [u8; 32],
        version_hint: u8,
        #[serde(with = "crate::hex32")]
        after: [u8; 32],
    },
    GroupMsg(GroupMessageCopy),
    GroupMsgReceipt(GroupMessageReceipt),
    GroupMsgReceiptRequest(GroupMessageReceipt),
    GroupMsgHave(GroupMsgHave),
    GroupMsgWant(GroupMsgWant),
    GroupMsgSync(GroupMsgSync),
    /// Delivery confirmation for the message with this id (the receiver's own mailbox view).
    Receipt {
        message_id: Uuid,
    },
    /// "Did you get the message with this id?" (the sender's receipt recovery).
    ReceiptRequest {
        message_id: Uuid,
    },
    /// Payload-free confirmation sent by an initiator once its session becomes established so a
    /// responder holding a pending restart sees a fresh ratchet key and promotes immediately.
    /// Struct variant (not unit) so `deny_unknown_fields` rejects extra fields in internally tagged JSON.
    SessionAck {},
    /// One signed internet descriptor (`pathweft:internet-descriptor/1/...`) offered to an
    /// existing pinned contact over the established secure session only (D-95). There is no
    /// `Payload` form, so it can never travel in plaintext. `answer` marks the one reply sent
    /// after importing an offer: an answer is never answered again. Older versions fail to
    /// parse this unknown kind and drop it as malformed (no reset, no receipt).
    InternetOffer {
        id: Uuid,
        record: String,
        answer: bool,
    },
    /// A reaction to one personal message: `emoji` 0 removes the reactor's reaction, 1 to 6 are
    /// the fixed set. `n` counts the reactor's changes to that one message; the receiver keeps
    /// the highest `n`. Who reacted is never a field: it is the authenticated session sender.
    /// A 0.3.22 phone refuses this kind whole (malformed, no reset, no receipt).
    Reaction {
        id: Uuid,
        to: Uuid,
        mine: bool,
        emoji: u8,
        n: u32,
    },
    /// A reaction to one signed group message (`to` is its 32-byte id, hex). Sent as its own
    /// pairwise message, never inside the signed item, so catch-up cannot pair a false link.
    GroupReaction {
        id: Uuid,
        #[serde(with = "group_id")]
        group_id: NodeId,
        #[serde(with = "crate::hex32")]
        to: [u8; 32],
        emoji: u8,
        n: u32,
    },
    /// "This page key is mine": ratchet-only claim, never shown and never receipted.
    /// Signed by the page key over `"pathweft/page-claim/v1\0" || identity || page_key`.
    /// Older versions drop this unknown kind as malformed (no reset, no receipt).
    PageClaim {
        page_key: crate::PageKey,
        #[serde(with = "crate::page::strict_node_id")]
        identity: NodeId,
        signature: crate::PageSignature,
        /// The author's list of marked pages (docs/names-and-visits-design.md V), omitted when
        /// version 0 with no pages.
        #[serde(default, skip_serializing_if = "crate::PageShelf::is_empty")]
        shelf: crate::PageShelf,
    },
    /// A visitor asks an author for the list, and optionally for one page newer than `have`
    /// (docs/names-and-visits-design.md V). Ratchet-only, direct session only; never shown,
    /// receipted, stored or sent to a group.
    PageAsk {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<crate::PageLabel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        have: Option<u64>,
        /// Loaded ahead of time by the visitor's phone (D-152, docs/names-and-visits).
        /// Only with `label`; left out when false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ahead: bool,
    },
    /// A large item on offer (docs/large-items-design.md section 4.1): the item id, its kind,
    /// sizes, SHA-256 of the whole item, an expiry in milliseconds since the Unix epoch, and the
    /// fresh per-recipient piece key `K`. Photo-only fields live in `photo`, required for photos
    /// and absent for other kinds such as voice. A ratchet message, never receipted as a text.
    /// Older versions drop this unknown kind as malformed (no reset, no receipt).
    ItemOffer {
        item_id: Uuid,
        item_kind: ItemKind,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            with = "crate::item::option_group_id"
        )]
        group_id: Option<NodeId>,
        total_len: u32,
        piece_size: u32,
        piece_count: u16,
        #[serde(with = "crate::hex32")]
        hash: [u8; 32],
        expiry_ms: u64,
        /// The sender's clock when Send was pressed, in Unix milliseconds (as for texts).
        sent_at_ms: u64,
        #[serde(with = "crate::hex32")]
        key: [u8; 32],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        photo: Option<PhotoMeta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voice: Option<VoiceMeta>,
        /// Page-only offer fields, required for `page` and absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<crate::item::PageMeta>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<ItemCodec>,
        /// Stored-copy place for the internet path (never a URL). Nearby offers carry none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        store: Option<StorePlace>,
    },
    /// Which pieces of an item are still missing, or `done`, or a refusal with its reason.
    /// Never stored and never receipted, like `SessionAck`. Ranges are half-open
    /// (`start` inclusive, `end` exclusive), at most 16, sorted and non-overlapping.
    ItemWant {
        item_id: Uuid,
        status: ItemWantStatus,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ranges: Vec<PieceRange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<ItemRefuseReason>,
    },
}

impl Inner {
    /// The id of a text, app text, or group event batch; `None` for control payloads
    /// (receipts/requests name another message, see [`Inner::target`]).
    pub fn id(&self) -> Option<Uuid> {
        match self {
            Inner::ContactMailbox(update) => update.id().ok(),
            Inner::GroupMsg(copy) => Some(copy.id),
            Inner::GroupMsgHave(have) => Some(have.id()),
            Inner::GroupMsgWant(want) => Some(want.id),
            Inner::GroupMsgSync(sync) => Some(sync.id),
            Inner::Text { id, .. }
            | Inner::AppText { id, .. }
            | Inner::InternetOffer { id, .. }
            | Inner::Reaction { id, .. }
            | Inner::GroupReaction { id, .. }
            | Inner::GroupEvents { id, .. } => Some(*id),
            // Offers and wants name their item; the item id is the message's id here. The node
            // handles both kinds by their variant before any text-style bookkeeping.
            Inner::ItemOffer { item_id, .. } | Inner::ItemWant { item_id, .. } => Some(*item_id),
            Inner::PageClaim { .. }
            | Inner::PageAsk { .. }
            | Inner::Receipt { .. }
            | Inner::ReceiptRequest { .. }
            | Inner::SessionAck {}
            | Inner::GroupHave { .. }
            | Inner::GroupMsgReceipt(_)
            | Inner::GroupMsgReceiptRequest(_) => None,
        }
    }

    /// The time of sending carried by a text or app text, if this inner message is one.
    pub fn sent_at_ms(&self) -> Option<u64> {
        match self {
            Inner::Text { sent_at_ms, .. } | Inner::AppText { sent_at_ms, .. } => Some(*sent_at_ms),
            _ => None,
        }
    }

    /// The message a receipt or receipt request is about; `None` for a text or session ack.
    pub fn target(&self) -> Option<Uuid> {
        match self {
            Inner::Receipt { message_id } | Inner::ReceiptRequest { message_id } => {
                Some(*message_id)
            }
            Inner::GroupMsgReceipt(receipt) | Inner::GroupMsgReceiptRequest(receipt) => {
                Some(receipt.message_id)
            }
            Inner::ContactMailbox(_)
            | Inner::GroupMsg(_)
            | Inner::GroupMsgHave(_)
            | Inner::GroupMsgWant(_)
            | Inner::GroupMsgSync(_)
            | Inner::Text { .. }
            | Inner::AppText { .. }
            | Inner::SessionAck {}
            | Inner::InternetOffer { .. }
            | Inner::Reaction { .. }
            | Inner::GroupReaction { .. }
            | Inner::ItemOffer { .. }
            | Inner::ItemWant { .. }
            | Inner::PageClaim { .. }
            | Inner::PageAsk { .. }
            | Inner::GroupEvents { .. }
            | Inner::GroupHave { .. } => None,
        }
    }

    /// The same rules as `Payload::validate` for text, plus a non-nil id; a receipt or request
    /// must name a non-nil message; a session ack carries no fields.
    pub fn validate(&self) -> Result<(), Error> {
        let (id, text) = match self {
            Inner::ContactMailbox(update) => return update.id().map(|_| ()),
            Inner::GroupMsg(copy) => return copy.decode().map(|_| ()),
            Inner::GroupMsgReceipt(receipt) | Inner::GroupMsgReceiptRequest(receipt) => {
                return receipt.validate();
            }
            Inner::GroupMsgHave(have) => return have.validate(),
            Inner::GroupMsgWant(want) => return want.validate(),
            Inner::GroupMsgSync(sync) => return sync.validate(),

            Inner::Text {
                id, text, reply, ..
            } => {
                if reply.is_some_and(|reply| reply.to.is_nil()) {
                    return Err(Error::InvalidEnvelope("nil reply id"));
                }
                (id, text)
            }
            Inner::AppText { id, text, .. } => (id, text),
            Inner::Reaction { id, to, emoji, .. } => {
                if id.is_nil() || to.is_nil() {
                    return Err(Error::InvalidEnvelope("nil reaction id"));
                }
                if *emoji > 6 {
                    return Err(Error::InvalidEnvelope("invalid emoji"));
                }
                return Ok(());
            }
            Inner::GroupReaction { id, to, emoji, .. } => {
                if id.is_nil() || *to == [0; 32] {
                    return Err(Error::InvalidEnvelope("nil reaction id"));
                }
                if *emoji > 6 {
                    return Err(Error::InvalidEnvelope("invalid emoji"));
                }
                return Ok(());
            }
            Inner::Receipt { message_id } | Inner::ReceiptRequest { message_id } => {
                if message_id.is_nil() {
                    return Err(Error::InvalidEnvelope("nil message id"));
                }
                return Ok(());
            }
            Inner::SessionAck {} => return Ok(()),
            Inner::PageClaim {
                page_key,
                identity,
                signature,
                shelf,
            } => {
                if identity.as_bytes() == &[0; 32]
                    || !crate::verify_claim_signature(page_key, identity, signature.as_bytes())
                {
                    return Err(Error::InvalidPage(crate::PageError::BadClaim));
                }
                shelf.validate_wire()?;
                return Ok(());
            }
            Inner::PageAsk { label, have, ahead } => {
                if label.is_some() != have.is_some() {
                    return Err(Error::InvalidEnvelope(
                        "page ask label and have must go together",
                    ));
                }
                if *ahead && label.is_none() {
                    return Err(Error::InvalidEnvelope("ahead page ask needs a label"));
                }
                return Ok(());
            }
            Inner::InternetOffer { id, record, .. } => {
                validate_internet_offer(*id, record)?;
                return Ok(());
            }
            Inner::GroupEvents { id, events, .. } => {
                if id.is_nil() {
                    return Err(Error::InvalidEnvelope("nil message id"));
                }
                return validate_group_events(events);
            }
            Inner::GroupHave {
                tips, version_hint, ..
            } => return validate_group_have(tips, *version_hint),
            Inner::ItemOffer {
                item_id,
                item_kind,
                group_id,
                total_len,
                piece_size,
                piece_count,
                hash,
                expiry_ms,
                key,
                photo,
                voice,
                page,
                duration_ms,
                codec,
                store,
                ..
            } => {
                crate::item::validate_item_offer(
                    *item_id,
                    *item_kind,
                    *total_len,
                    *piece_size,
                    *piece_count,
                    hash,
                    *expiry_ms,
                    key,
                    photo.as_ref(),
                    voice.as_ref(),
                    *duration_ms,
                    *codec,
                    store.as_ref(),
                    page.as_ref(),
                )?;
                if page.as_ref().is_some_and(|meta| meta.visit) && group_id.is_some() {
                    return Err(Error::InvalidEnvelope("visit page in a group"));
                }
                return Ok(());
            }
            Inner::ItemWant {
                item_id,
                status,
                ranges,
                reason,
            } => return crate::item::validate_item_want(*item_id, *status, ranges, *reason),
        };
        if id.is_nil() {
            return Err(Error::InvalidEnvelope("nil message id"));
        }
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return Err(Error::InvalidText);
        }
        Ok(())
    }

    /// The plaintext to encrypt: validated JSON of at most [`MAX_INNER_BYTES`], with the one
    /// [`FORMAT`] version beside its fields.
    pub fn to_bytes(&self) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.validate()?;
        let mut value = serde_json::to_value(self)?;
        let object = value
            .as_object_mut()
            .ok_or(Error::InvalidEnvelope("inner message is not an object"))?;
        object.insert("version".into(), serde_json::Value::from(FORMAT));
        let bytes = Zeroizing::new(serde_json::to_vec(&value)?);
        if bytes.len() > MAX_INNER_BYTES {
            return Err(Error::InvalidText);
        }
        Ok(bytes)
    }

    /// The format version carried by decrypted ratchet content, read after authentication.
    /// Content from before [`FORMAT`] (a bare inner object without `version`) reads as 0.
    pub fn format_of(bytes: &[u8]) -> Result<u8, Error> {
        if bytes.len() > MAX_INNER_BYTES {
            return Err(Error::InvalidText);
        }
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        let object = value
            .as_object()
            .ok_or(Error::InvalidEnvelope("inner message is not an object"))?;
        match object.get("version") {
            Some(serde_json::Value::Number(number)) => number
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .ok_or(Error::InvalidEnvelope("invalid inner format version")),
            Some(_) => Err(Error::InvalidEnvelope("invalid inner format version")),
            None => Ok(0),
        }
    }

    /// Strict parse of decrypted plaintext: size bound, the one [`FORMAT`] version, no unknown
    /// fields, then `validate`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Inner, Error> {
        let inner = Self::parse_bytes(bytes)?;
        inner.validate()?;
        Ok(inner)
    }

    /// Parse an authenticated payload, deferring semantic group validation to group intake.
    pub fn from_authenticated_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let inner = Self::parse_bytes(bytes)?;
        match &inner {
            Inner::GroupHave { .. }
            | Inner::GroupMsg(_)
            | Inner::GroupMsgHave(_)
            | Inner::GroupMsgWant(_)
            | Inner::GroupMsgSync(_) => {}
            Inner::GroupEvents { id, .. } if !id.is_nil() => {}
            _ => inner.validate()?,
        }
        Ok(inner)
    }

    fn parse_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_INNER_BYTES {
            return Err(Error::InvalidText);
        }
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        let object = value
            .as_object()
            .ok_or(Error::InvalidEnvelope("inner message is not an object"))?;
        let version = match object.get("version") {
            Some(serde_json::Value::Number(number)) => number
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .ok_or(Error::InvalidEnvelope("invalid inner format version"))?,
            Some(_) => return Err(Error::InvalidEnvelope("invalid inner format version")),
            None => 0,
        };
        if version != FORMAT {
            return Err(Error::FormatMismatch(version));
        }
        let mut object = object.clone();
        object.remove("version");
        Ok(serde_json::from_value(serde_json::Value::Object(object))?)
    }

    /// The inner form of text, app text, or group data sent under message id `id`; `None` for any
    /// other payload kind.
    pub fn from_payload(id: Uuid, payload: &Payload) -> Option<Inner> {
        match payload {
            Payload::ContactMailbox(update) if update.id().ok() == Some(id) => {
                Some(Inner::ContactMailbox(update.clone()))
            }
            Payload::GroupMsg(copy) if copy.id == id => Some(Inner::GroupMsg(copy.clone())),
            Payload::GroupMsgReceipt(receipt) => Some(Inner::GroupMsgReceipt(*receipt)),
            Payload::GroupMsgReceiptRequest(receipt) => {
                Some(Inner::GroupMsgReceiptRequest(*receipt))
            }
            Payload::GroupMsgHave(have) if have.id() == id => {
                Some(Inner::GroupMsgHave(have.clone()))
            }
            Payload::GroupMsgWant(want) if want.id == id => Some(Inner::GroupMsgWant(want.clone())),
            Payload::GroupMsgSync(sync) if sync.id == id => Some(Inner::GroupMsgSync(sync.clone())),
            Payload::Text {
                text,
                reply,
                sent_at_ms,
            } => Some(Inner::Text {
                id,
                text: text.clone(),
                reply: *reply,
                sent_at_ms: *sent_at_ms,
            }),
            Payload::AppText {
                channel,
                text,
                sent_at_ms,
            } => Some(Inner::AppText {
                id,
                channel: channel.clone(),
                text: text.clone(),
                sent_at_ms: *sent_at_ms,
            }),
            Payload::GroupEvents { group_id, events } => Some(Inner::GroupEvents {
                id,
                group_id: *group_id,
                events: events.clone(),
            }),
            Payload::GroupHave {
                group_id,
                tips,
                count,
                digest,
                version_hint,
                after,
            } => Some(Inner::GroupHave {
                group_id: *group_id,
                tips: tips.clone(),
                count: *count,
                digest: *digest,
                version_hint: *version_hint,
                after: *after,
            }),
            _ => None,
        }
    }

    /// The message id and the ordinary payload a text or app-text inner message stands for;
    /// `None` for a receipt, receipt request, or session ack.
    pub fn into_payload(self) -> Option<(Uuid, Payload)> {
        match self {
            Inner::ContactMailbox(update) => {
                Some((update.id().ok()?, Payload::ContactMailbox(update)))
            }
            Inner::GroupMsg(copy) => Some((copy.id, Payload::GroupMsg(copy))),
            Inner::GroupMsgHave(have) => {
                let id = have.id();
                Some((id, Payload::GroupMsgHave(have)))
            }
            Inner::GroupMsgWant(want) => Some((want.id, Payload::GroupMsgWant(want))),
            Inner::GroupMsgSync(sync) => Some((sync.id, Payload::GroupMsgSync(sync))),
            // The reply link is not stored with a received text's payload: the node saves it
            // to the chat extras instead, so the stored form stays the 0.3.22 bytes.
            Inner::Text {
                id,
                text,
                sent_at_ms,
                ..
            } => Some((
                id,
                Payload::Text {
                    text,
                    reply: None,
                    sent_at_ms,
                },
            )),
            Inner::AppText {
                id,
                channel,
                text,
                sent_at_ms,
            } => Some((
                id,
                Payload::AppText {
                    channel,
                    text,
                    sent_at_ms,
                },
            )),
            Inner::GroupEvents {
                id,
                group_id,
                events,
            } => Some((id, Payload::GroupEvents { group_id, events })),
            Inner::GroupHave { .. } => None,
            Inner::Receipt { .. }
            | Inner::ReceiptRequest { .. }
            | Inner::GroupMsgReceipt(_)
            | Inner::GroupMsgReceiptRequest(_)
            | Inner::InternetOffer { .. }
            | Inner::Reaction { .. }
            | Inner::GroupReaction { .. }
            | Inner::ItemOffer { .. }
            | Inner::ItemWant { .. }
            | Inner::PageClaim { .. }
            | Inner::PageAsk { .. }
            | Inner::SessionAck {} => None,
        }
    }
}

/// The inner message id is THE message id (slice 4a: re-encryption sends the same message under a
/// new outer envelope id, so the outer id is transport only). Nothing ties it to the envelope's id
/// any more; what remains is that a text must carry a non-nil id (a receipt or a receipt request
/// must name a non-nil message). `Inner::from_bytes` already enforces this; it is kept as an
/// explicit check at the point where the node accepts an inner message.
pub fn check_inner_id(inner: &Inner) -> Result<(), Error> {
    let id = inner.id().or_else(|| inner.target());
    match id {
        Some(id) if id.is_nil() => Err(Error::InvalidEnvelope("nil message id")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod group_payload_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn group_network_wire_validation() {
        let group = "11".repeat(32);
        for version in [0, 1, 255] {
            let value = json!({"version": FORMAT,"kind":"group_have","group_id":group,"tips":[],
                "count":0,"digest":"00".repeat(32),"version_hint":version,
                "after":"00".repeat(32)});
            let mut outer_value = value.clone();
            outer_value.as_object_mut().unwrap().remove("version");
            let outer: Payload = serde_json::from_value(outer_value).unwrap();
            assert_eq!(outer.validate().is_ok(), version != 0);
            assert_eq!(
                Inner::from_bytes(&serde_json::to_vec(&value).unwrap()).is_ok(),
                version != 0
            );
        }
        // The page cursor is part of the summary: one that lacks it, or has a bad one, is refused.
        let summary = json!({"kind":"group_have","group_id":group,"tips":[],
            "count":0,"digest":"00".repeat(32),"version_hint":1});
        assert!(serde_json::from_value::<Payload>(summary.clone()).is_err());
        for after in ["00".repeat(31), "zz".repeat(32)] {
            let mut bad = summary.clone();
            bad["after"] = json!(after);
            assert!(serde_json::from_value::<Payload>(bad).is_err());
        }
        let mut value = json!({"kind":"group_events","group_id":group,"events":["AA"]});
        assert!(
            serde_json::from_value::<Payload>(value.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
        value["extra"] = json!(true);
        assert!(serde_json::from_value::<Payload>(value.clone()).is_err());
        value["id"] = json!(Uuid::new_v4());
        value["version"] = json!(FORMAT);
        assert!(Inner::from_bytes(&serde_json::to_vec(&value).unwrap()).is_err());

        for events in [
            json!([]),
            json!(["AA=="]),
            json!(["AB"]),
            json!(["AA", "AA", "AA", "AA"]),
        ] {
            let copy = json!({"kind":"group_events","group_id":group,"events":events});
            assert!(
                serde_json::from_value::<Payload>(copy)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }
}
