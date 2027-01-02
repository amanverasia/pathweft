//! Controlled-prototype messages and routing; no sockets or platform radio APIs.
#![deny(unsafe_code)]

pub mod contact;
#[allow(unsafe_code)]
mod crypto;
pub mod discovery;
pub mod feed;
pub mod group;
pub mod group_invite;
pub mod internet;
pub mod item;
pub mod link;
pub mod mailbox_invite;
pub mod nearby;
pub mod nearby_ask;
pub mod page;
pub mod pair;
pub mod ratchet;
mod router;
mod secret_json;
mod secure;
pub mod spread;

mod contact_mailbox;
mod group_catchup;
mod group_delivery;
pub use contact_mailbox::{ContactMailbox, ContactMailboxRelay, VerifiedContactMailbox};
pub use group_catchup::{
    CatalogDigest, CatchupFingerprint, DecodedNumberProof, DecodedSyncItem, GroupMsgHave,
    GroupMsgSync, GroupMsgWant, MAX_CATCHUP_PAYLOAD_BYTES, MAX_HAVE_PAGE_BYTES,
    MAX_HAVE_PAGE_ITEMS, MAX_NUMBER_REPLY_BYTES, MAX_SYNC_BYTES, MAX_SYNC_ITEM_BYTES,
    MAX_SYNC_ITEMS, MAX_WANT_BYTES, MAX_WANT_IDS, NumberProof, PageState, Required, SyncItem,
    catalog_digest,
};
pub use group_delivery::{GroupMessageCapability, GroupMessageCopy, GroupMessageReceipt};

pub use contact::{ContactCard, verification_code};
pub use crypto::{Identity, SigningKey, random_secret, seal_anonymous, verify_signature};
pub use feed::{
    DisplayPost, FeedCard, FeedId, FeedPost, FeedPostKind, FeedPublicKey, FeedStore, IgnoreReason,
    IngestOutcome,
};
pub use mailbox_invite::{
    INVITE_CARD_PREFIX, INVITE_SECRET_BYTES, InviteCard, MAX_INVITE_CARD_CHARS, invite_secret_hash,
    random_invite_id, random_invite_secret, valid_invite_note, validate_canonical_socket_addr,
};
pub use page::{
    MAX_PAGE_HEADER_BYTES, MAX_PAGE_HTML_BYTES, MAX_PAGE_ITEM_BYTES, MAX_PAGE_LABEL_BYTES,
    MAX_PAGE_NAME_BYTES, MAX_PAGE_TITLE_BYTES, MAX_SHELF_PAGES, PAGE_FUTURE_MS,
    PAGE_HEADER_SLOT_BYTES, PageClaim, PageError, PageHeader, PageKey, PageLabel, PageShelf,
    PageSignature, SHELF_NOTICE_KEEP_MS, check_page_not_future, claim_signature, next_page_version,
    next_publish_ms, page_content_hash, page_link, parse_page_link, validate_label, validate_name,
    validate_title, verify_claim_signature,
};
pub use router::{Action, DropReason, Origin, Router, SEEN_CAPACITY};
pub use secret_json::to_zeroizing_json;
mod scoped_group;
pub use item::{
    ITEM_PIECE_AD_PREFIX, ITEM_PIECE_BYTES, ITEM_PIECE_TAG_BYTES, ItemCodec, ItemKind,
    ItemRefuseReason, ItemWantStatus, MAX_CAPTION_CHARS, MAX_ITEM_PIECE_BYTES,
    MAX_ITEM_WANT_RANGES, MAX_OFFER_DURATION_GROUP_MS, MAX_OFFER_DURATION_PERSONAL_MS,
    MAX_PHOTO_DIMENSION_PX, MAX_PHOTO_ITEM_BYTES, MAX_PHOTO_THUMBNAIL_BYTES, MAX_VOICE_DURATION_MS,
    MAX_VOICE_ITEM_BYTES, MAX_VOICE_WAVEFORM_BYTES, MIN_VOICE_DURATION_MS,
    MIN_VOICE_WAVEFORM_BYTES, PageMeta, PhotoMeta, PieceRange, StorePlace, VoiceMeta,
    clean_caption, decode_item_piece, encode_item_piece, expected_piece_len, item_hash,
    item_piece_ad, item_piece_nonce, missing_item_ranges, open_item_piece, seal_item_piece,
    validate_item_offer, validate_item_offer_expiry, validate_item_ranges, validate_item_want,
};
pub use scoped_group::{ScopedGroup, ScopedGroupKind};
pub use secure::{
    Inner, MAX_GROUP_EVENTS, MAX_INNER_BYTES, MAX_SECURE_CIPHERTEXT_BYTES,
    MIN_SECURE_CIPHERTEXT_BYTES, ReplyRef, ResetReason, check_inner_id,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use std::{fmt, str::FromStr};
use uuid::Uuid;

pub const VERSION: u8 = 1;
/// The one format version inside authenticated content: `ProtectedContent.version`, the ratchet
/// `Inner` content and `ScopedGroup`. One number for every form; always sent, never asked first.
pub const FORMAT: u8 = 2;
pub const DEFAULT_HOPS: u8 = 8;
pub const MAX_HOPS: u8 = 16;
pub const MAX_TEXT_BYTES: usize = 512;
pub const MAX_CHANNEL_BYTES: usize = 64;
/// Largest protected plaintext (an outer envelope's content). Raised from 4096 so a `Redelivery`
/// wrapper can carry the unchanged sealed original; see docs/protocol.md "Size bounds".
pub const MAX_PLAINTEXT_BYTES: usize = 8192;
pub const MAX_CIPHERTEXT_BYTES: usize = MAX_PLAINTEXT_BYTES + 16;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid public key or identity (expected 128 lowercase hex characters)")]
    InvalidKey,
    #[error(
        "public keys are now 128 hex characters (two keys); re-add this contact from a new card"
    )]
    OldPublicKey,
    #[error("invalid envelope: {0}")]
    InvalidEnvelope(&'static str),
    #[error("message must contain 1 to {MAX_TEXT_BYTES} UTF-8 bytes")]
    InvalidText,
    #[error(
        "app channel must be a dot-separated name like org.example.chat, up to {MAX_CHANNEL_BYTES} ASCII bytes"
    )]
    InvalidChannel,
    #[error("cryptographic operation failed")]
    Crypto,
    #[error("packet is not addressed to this identity")]
    WrongRecipient,
    #[error("sender key does not match the packet source")]
    WrongSender,
    #[error("authenticated content does not match the envelope")]
    HeaderMismatch,
    /// Authenticated content carried a format version other than [`FORMAT`].
    #[error("authenticated content has format {0}, not {FORMAT}")]
    FormatMismatch(u8),
    #[error("invalid contact card: {0}")]
    InvalidCard(&'static str),
    #[error("invalid feed: {0}")]
    InvalidFeed(&'static str),
    #[error("invalid mailbox invite: {0}")]
    InvalidInvite(&'static str),
    #[error("invalid pairing data: {0}")]
    InvalidPair(&'static str),
    #[error("invalid page: {0}")]
    InvalidPage(crate::page::PageError),
    #[error("invalid payload: {0}")]
    Json(#[from] serde_json::Error),
}

macro_rules! hex_type {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub(crate) [u8; 32]);
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }
        impl FromStr for $name {
            type Err = Error;
            fn from_str(s: &str) -> Result<Self, Error> {
                let bytes: [u8; 32] = hex::decode(s)
                    .map_err(|_| Error::InvalidKey)?
                    .try_into()
                    .map_err(|_| Error::InvalidKey)?;
                if bytes == [0; 32] {
                    return Err(Error::InvalidKey);
                }
                Ok(Self(bytes))
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.to_string())
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                String::deserialize(d)?.parse().map_err(de::Error::custom)
            }
        }
    };
}
hex_type!(NodeId);

impl NodeId {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
/// Domain tag for node IDs (identity v2).
const NODE_ID_DOMAIN: &[u8] = b"pathweft/node-id/v2\0";

/// A public identity: an X25519 encryption key and an Ed25519 signing key (docs/identity-v2-spec.md).
/// Written as 128 lowercase hex characters, the X25519 half first. The halves are named fields on
/// purpose: there is no single "key bytes" accessor, so every use must choose one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PublicKey {
    pub(crate) enc: [u8; 32],
    pub(crate) sign: [u8; 32],
}

impl PublicKey {
    pub(crate) fn from_parts(enc: [u8; 32], sign: [u8; 32]) -> Self {
        Self { enc, sign }
    }

    /// The X25519 encryption half.
    pub fn enc_bytes(&self) -> [u8; 32] {
        self.enc
    }

    /// The Ed25519 signing half.
    pub fn sign_bytes(&self) -> [u8; 32] {
        self.sign
    }

    /// All 64 bytes, encryption half first.
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut out = [0_u8; 64];
        out[..32].copy_from_slice(&self.enc);
        out[32..].copy_from_slice(&self.sign);
        out
    }

    pub fn node_id(self) -> NodeId {
        let mut hash = Sha256::new();
        hash.update(NODE_ID_DOMAIN);
        hash.update(self.to_bytes());
        NodeId(hash.finalize().into())
    }

    /// Verify a signature made by [`Identity::sign`] with the same `domain`.
    pub fn verify(&self, domain: &[u8], message: &[u8], signature: &[u8; 64]) -> bool {
        verify_signature(
            &self.sign,
            &crypto::domain_separated(domain, message),
            signature,
        )
    }

    /// Parse a strict 64-byte raw public key (`enc || sign`).
    pub fn from_bytes(bytes: &[u8; 64]) -> Result<Self, Error> {
        let enc: [u8; 32] = bytes[..32].try_into().map_err(|_| Error::InvalidKey)?;
        let sign: [u8; 32] = bytes[32..].try_into().map_err(|_| Error::InvalidKey)?;
        if enc == [0; 32] || !crypto::valid_signing_public(&sign) {
            return Err(Error::InvalidKey);
        }
        Ok(Self { enc, sign })
    }

    /// Parse the 128-hex form. A 64-hex value is an old single-key identity and gets its own message.
    fn parse_hex(text: &str) -> Result<Self, Error> {
        if text.len() == 64 {
            return Err(Error::OldPublicKey);
        }
        if text.len() != 128
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::InvalidKey);
        }
        let bytes: [u8; 64] = hex::decode(text)
            .map_err(|_| Error::InvalidKey)?
            .try_into()
            .map_err(|_| Error::InvalidKey)?;
        Self::from_bytes(&bytes)
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.to_bytes()))
    }
}

impl FromStr for PublicKey {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse_hex(s)
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(de::Error::custom)
    }
}

/// An application name carried only inside the encrypted message.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct AppChannel(String);

impl AppChannel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for AppChannel {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self, Error> {
        Self::try_from(name.to_owned())
    }
}

impl TryFrom<String> for AppChannel {
    type Error = Error;

    fn try_from(name: String) -> Result<Self, Error> {
        if name.len() > MAX_CHANNEL_BYTES
            || !name.contains('.')
            || !name.split('.').all(|part| {
                part.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                    && part.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
        {
            return Err(Error::InvalidChannel);
        }
        Ok(Self(name))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub version: u8,
    pub id: Uuid,
    pub source: NodeId,
    pub destination: NodeId,
    pub remaining_hops: u8,
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

impl Envelope {
    /// Bind local deduplication records to authenticated content. Hop budget is
    /// mutable in transit and deliberately excluded; this hash is not a signature.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"pathweft/stored-envelope/v1");
        hash.update([self.version]);
        hash.update(self.id.as_bytes());
        hash.update(self.source.0);
        hash.update(self.destination.0);
        hash.update(self.nonce);
        hash.update(&self.ciphertext);
        hash.finalize().into()
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.version != VERSION {
            return Err(Error::InvalidEnvelope("unsupported version"));
        }
        if self.id.is_nil() {
            return Err(Error::InvalidEnvelope("nil message id"));
        }
        if self.source == self.destination {
            return Err(Error::InvalidEnvelope("identical endpoints"));
        }
        if self.remaining_hops > MAX_HOPS {
            return Err(Error::InvalidEnvelope("excessive hop budget"));
        }
        if !(16..=MAX_CIPHERTEXT_BYTES).contains(&self.ciphertext.len()) {
            return Err(Error::InvalidEnvelope("invalid ciphertext size"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Payload {
    ScopedGroup(ScopedGroup),
    GroupInvitation(group_invite::Invitation),
    ContactMailbox(ContactMailbox),
    Text {
        text: String,
        /// Left out of the JSON when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<ReplyRef>,
        /// The sender's clock when Send was pressed, in Unix milliseconds. Required and always
        /// inside the authenticated encrypted content.
        sent_at_ms: u64,
    },
    AppText {
        channel: AppChannel,
        text: String,
        sent_at_ms: u64,
    },
    GroupEvents {
        #[serde(with = "secure::group_id")]
        group_id: NodeId,
        events: Vec<String>,
    },
    GroupHave {
        #[serde(with = "secure::group_id")]
        group_id: NodeId,
        #[serde(with = "secure::group_tips")]
        tips: Vec<NodeId>,
        count: u16,
        #[serde(with = "crate::hex32")]
        digest: [u8; 32],
        version_hint: u8,
        /// Page cursor: the last event of the sender's answer that the asker has received. The
        /// answerer continues after it. All zero means "from the start".
        #[serde(with = "crate::hex32")]
        after: [u8; 32],
    },
    GroupMsg(GroupMessageCopy),
    GroupMsgReceipt(GroupMessageReceipt),
    GroupMsgReceiptRequest(GroupMessageReceipt),
    GroupMsgCapability(GroupMessageCapability),
    GroupMsgHave(GroupMsgHave),
    GroupMsgWant(GroupMsgWant),
    GroupMsgSync(GroupMsgSync),
    Receipt {
        message_id: Uuid,
    },
    ReceiptRequest {
        message_id: Uuid,
    },
    /// A fresh outer envelope carries the unchanged sealed text after an
    /// uncertain transmission. The recipient deduplicates the inner message.
    Redelivery {
        packet: Envelope,
    },
    /// Offers the sender's current one-time hello public key (forward secrecy, outside the
    /// ratchet). `id` names the key; the receiver keeps the highest id it has seen. Carries no
    /// message content and is never stored as a message.
    Hello {
        id: u64,
        #[serde(with = "hex32")]
        hk_public: [u8; 32],
    },
    /// One Double Ratchet message (forward secrecy) inside the ordinary authenticated envelope.
    /// Both fields are strict base64url without padding: `header` is the canonical
    /// `ratchet::Header::to_bytes`, `ciphertext` is the ratchet AEAD output (`ciphertext || tag`).
    /// Build with [`Payload::secure`], read with [`Payload::decode_secure`].
    Secure {
        header: String,
        ciphertext: String,
    },
    /// "I cannot read your session": sent outside the ratchet by a node that could not decrypt a
    /// `Secure` message. `failed_ratchet_pub` echoes the ratchet public key of the message that
    /// failed; the sender acts only if it is one of its own recent sending keys for this contact.
    /// `hello_floor` is the lowest unused hello id the sender of the reset still holds (its next
    /// id when it holds none): a hello key the receiver stored with a LOWER id is dead. Carries
    /// no message content.
    SessionReset {
        #[serde(with = "hex32")]
        failed_ratchet_pub: [u8; 32],
        reason: ResetReason,
        hello_floor: u64,
    },
    /// One encrypted piece of a large item (section 4.1), plain-sealed to the recipient so any
    /// relay can forward it. `data` is the strict base64url of `ciphertext || tag` under the
    /// item key (see [`crate::item`]); its exact length for `index` is checked when the piece
    /// is opened with the offer's fields. Older versions drop this unknown kind as malformed.
    ItemPiece {
        item_id: Uuid,
        index: u32,
        data: String,
    },
}

/// A 32-byte value written as exactly 64 lowercase hex characters, so the JSON stays small and
/// strict (no number arrays, no upper case, no whitespace).
mod hex32 {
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

impl Payload {
    pub fn text(text: String, channel: Option<AppChannel>, sent_at_ms: u64) -> Self {
        match channel {
            Some(channel) => Self::AppText {
                channel,
                text,
                sent_at_ms,
            },
            None => Self::Text {
                text,
                reply: None,
                sent_at_ms,
            },
        }
    }

    pub fn into_text(self) -> Option<(String, Option<AppChannel>)> {
        match self {
            Self::Text { text, .. } => Some((text, None)),
            Self::AppText { channel, text, .. } => Some((text, Some(channel))),
            _ => None,
        }
    }

    /// The time of sending carried by a text or app text, if this payload is one.
    pub fn sent_at_ms(&self) -> Option<u64> {
        match self {
            Self::Text { sent_at_ms, .. } | Self::AppText { sent_at_ms, .. } => Some(*sent_at_ms),
            _ => None,
        }
    }

    pub fn is_group_log(&self) -> bool {
        matches!(self, Self::GroupEvents { .. } | Self::GroupHave { .. })
    }

    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Text {
                reply: Some(reply), ..
            } if reply.to.is_nil() => Err(Error::InvalidEnvelope("nil reply id")),
            Self::Text { text, .. } | Self::AppText { text, .. }
                if text.is_empty() || text.len() > MAX_TEXT_BYTES =>
            {
                Err(Error::InvalidText)
            }
            Self::ContactMailbox(update) => update.id().map(|_| ()),
            Self::GroupMsg(copy) => copy.decode().map(|_| ()),
            Self::GroupMsgReceipt(receipt) | Self::GroupMsgReceiptRequest(receipt) => {
                receipt.validate()
            }
            Self::GroupMsgCapability(capability) => capability.validate(),
            Self::GroupMsgHave(have) => have.validate(),
            Self::GroupMsgWant(want) => want.validate(),
            Self::GroupMsgSync(sync) => sync.validate(),
            Self::ScopedGroup(packet) => packet.validate(),
            Self::GroupInvitation(packet) => packet.validate(),
            Self::GroupEvents { events, .. } => secure::validate_group_events(events),
            Self::GroupHave {
                tips, version_hint, ..
            } => secure::validate_group_have(tips, *version_hint),
            Self::Receipt { message_id } | Self::ReceiptRequest { message_id }
                if message_id.is_nil() =>
            {
                Err(Error::InvalidEnvelope("nil receipt id"))
            }
            Self::Hello { id, hk_public } if *id == 0 || *hk_public == [0; 32] => {
                Err(Error::InvalidEnvelope("invalid hello"))
            }
            Self::Secure { header, ciphertext } => secure::validate_secure(header, ciphertext),
            Self::ItemPiece {
                item_id,
                index,
                data,
            } => item::validate_item_piece_payload(*item_id, *index, data),
            Self::SessionReset {
                failed_ratchet_pub,
                hello_floor,
                ..
            } if *failed_ratchet_pub == [0; 32] || *hello_floor == 0 => {
                Err(Error::InvalidEnvelope("invalid session reset"))
            }
            Self::Redelivery { packet } => {
                packet.validate()?;
                if packet.remaining_hops != DEFAULT_HOPS {
                    return Err(Error::InvalidEnvelope(
                        "redelivery must contain the original hop budget",
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProtectedContent {
    pub domain: String,
    pub version: u8,
    pub id: Uuid,
    pub source: NodeId,
    pub destination: NodeId,
    pub payload: Payload,
}

#[cfg(test)]
mod secure_tests;
#[cfg(test)]
mod tests;
