//! Version 1 signed group messages, retracts and text-free stubs (docs/group-messages-spec.md §2).
//!
//! The exact bytes of the signed header `M` are hashed and signed; nothing is re-encoded before
//! it is checked. Decoding is strict and checks structure only. A caller checks the signature
//! against the key the author's membership entry carries at the cited view
//! ([`super::MembershipView`]); the text commitment is checked here because it needs no key.
//!
//! ```text
//! M = version(1) || kind(1) || group(32) || author(32) || seq(8) || n_seen(1) || seen(16 each)
//!     || n_log_tips(1) || log_tips(8 each) || kind_body(32)
//! message = M || signature(64) || salt(16) || text_len(2) || text
//! retract = M || signature(64)
//! stub    = M || signature(64)            (kind = message, text and salt stripped)
//! ```
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{Identity, NodeId, PublicKey};

use super::GroupId;

pub const MESSAGE_VERSION: u8 = 2;
pub const MAX_SEEN: usize = 4;
pub const MAX_LOG_TIPS: usize = 8;
pub const MAX_GROUP_TEXT_BYTES: usize = 512;
pub const SALT_BYTES: usize = 16;
pub const SIGNATURE_BYTES: usize = 64;
/// `1 + 1 + 32 + 32 + 8 + 1 + 4 * 16 + 1 + 8 * 8 + 32` (§2 size budget).
pub const MAX_HEADER_BYTES: usize = 244;
/// A retract or a stub: the largest header plus its signature.
pub const MAX_SIGNED_BYTES: usize = MAX_HEADER_BYTES + SIGNATURE_BYTES;
/// The largest message: signed bytes, salt, the length field and 512 bytes of text.
pub const MAX_MESSAGE_WIRE: usize = MAX_SIGNED_BYTES + SALT_BYTES + 2 + MAX_GROUP_TEXT_BYTES;

const KIND_MESSAGE: u8 = 1;
const KIND_RETRACT: u8 = 2;
/// Bytes before the variable parts: version, kind, group, author, sequence number.
const FIXED_BYTES: usize = 2 + 32 + 32 + 8;
const SIGN_DOMAIN: &[u8] = b"pathweft/group-msg/v2";
const ID_DOMAIN: &[u8] = b"pathweft/group-msg-id/v2\0";
const TEXT_DOMAIN: &[u8] = b"pathweft/group-msg-text/v2\0";

/// `SHA-256(b"pathweft/group-msg-id/v1\0" || M)`.
pub type MessageId = [u8; 32];
/// The first 16 bytes of a message ID: what `seen` cites.
pub type MessageFingerprint = [u8; 16];
/// The first 8 bytes of a membership event ID.
pub type LogTip = [u8; 8];

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum MessageError {
    #[error("item is shorter than its fields")]
    TooShort,
    #[error("item exceeds the wire limit")]
    Oversized,
    #[error("unsupported item version")]
    Version,
    #[error("unknown item kind")]
    Kind,
    #[error("wrong item kind for this decoder")]
    WrongKind,
    #[error("group ID is zero")]
    ZeroGroup,
    #[error("item belongs to a different group")]
    WrongGroup,
    #[error("author is zero")]
    ZeroAuthor,
    #[error("sequence number is zero")]
    ZeroSeq,
    #[error("too many seen fingerprints")]
    TooManySeen,
    #[error("seen fingerprints must be strictly ascending")]
    SeenOrder,
    #[error("log tip count must be 1 to 8")]
    LogTipCount,
    #[error("log tips must be strictly ascending")]
    LogTipOrder,
    #[error("text must be 1 to 512 bytes")]
    TextLength,
    #[error("text is not valid UTF-8")]
    TextUtf8,
    #[error("text contains NUL")]
    TextNul,
    #[error("text commitment does not match")]
    TextCommit,
    #[error("target message ID is zero")]
    ZeroTarget,
    #[error("trailing bytes")]
    TrailingBytes,
    #[error("retract does not name this stub")]
    TargetMismatch,
    #[error("could not sign item")]
    Signing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderBody {
    Message { text_commit: [u8; 32] },
    Retract { target: MessageId },
}

/// The signed header `M`, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub group: GroupId,
    pub author: NodeId,
    pub seq: u64,
    /// The sender's clock when the author pressed Send, in Unix milliseconds. Signed with the
    /// rest of the header; never used for order, expiry or deduplication.
    pub sent_at_ms: u64,
    pub seen: Vec<MessageFingerprint>,
    pub log_tips: Vec<LogTip>,
    pub body: HeaderBody,
}

fn ascending<const N: usize>(values: &[[u8; N]]) -> bool {
    values.is_sorted_by(|left, right| left < right)
}

fn take<'a>(input: &mut &'a [u8], count: usize) -> Result<&'a [u8], MessageError> {
    let (head, rest) = input
        .split_at_checked(count)
        .ok_or(MessageError::TooShort)?;
    *input = rest;
    Ok(head)
}

fn take_array<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], MessageError> {
    Ok(take(input, N)?.try_into().expect("take returns N bytes"))
}

/// `SHA-256(b"pathweft/group-msg-text/v1\0" || salt || text)`.
pub fn text_commitment(salt: &[u8; SALT_BYTES], text: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(TEXT_DOMAIN);
    hash.update(salt);
    hash.update(text);
    hash.finalize().into()
}

fn message_id(header_bytes: &[u8]) -> MessageId {
    let mut hash = Sha256::new();
    hash.update(ID_DOMAIN);
    hash.update(header_bytes);
    hash.finalize().into()
}

impl Header {
    fn kind_code(&self) -> u8 {
        match self.body {
            HeaderBody::Message { .. } => KIND_MESSAGE,
            HeaderBody::Retract { .. } => KIND_RETRACT,
        }
    }

    /// The rules of §2 that need no signature, in the order the spec lists them.
    fn validate(&self) -> Result<(), MessageError> {
        if self.group == [0; 32] {
            return Err(MessageError::ZeroGroup);
        }
        if self.author.0 == [0; 32] {
            return Err(MessageError::ZeroAuthor);
        }
        if self.seq == 0 {
            return Err(MessageError::ZeroSeq);
        }
        if self.seen.len() > MAX_SEEN {
            return Err(MessageError::TooManySeen);
        }
        if !ascending(&self.seen) {
            return Err(MessageError::SeenOrder);
        }
        if !(1..=MAX_LOG_TIPS).contains(&self.log_tips.len()) {
            return Err(MessageError::LogTipCount);
        }
        if !ascending(&self.log_tips) {
            return Err(MessageError::LogTipOrder);
        }
        if matches!(self.body, HeaderBody::Retract { target } if target == [0; 32]) {
            return Err(MessageError::ZeroTarget);
        }
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MAX_HEADER_BYTES);
        bytes.push(MESSAGE_VERSION);
        bytes.push(self.kind_code());
        bytes.extend_from_slice(&self.group);
        bytes.extend_from_slice(&self.author.0);
        bytes.extend_from_slice(&self.seq.to_be_bytes());
        bytes.extend_from_slice(&self.sent_at_ms.to_be_bytes());
        bytes.push(self.seen.len() as u8);
        for fingerprint in &self.seen {
            bytes.extend_from_slice(fingerprint);
        }
        bytes.push(self.log_tips.len() as u8);
        for tip in &self.log_tips {
            bytes.extend_from_slice(tip);
        }
        match self.body {
            HeaderBody::Message { text_commit } => bytes.extend_from_slice(&text_commit),
            HeaderBody::Retract { target } => bytes.extend_from_slice(&target),
        }
        bytes
    }

    /// Read `M` from the front of `input`, applying every header rule as soon as its field is
    /// known so a malformed count never drives a read.
    fn parse(input: &mut &[u8], expected: GroupId) -> Result<Self, MessageError> {
        let fixed = take(input, FIXED_BYTES)?;
        if fixed[0] != MESSAGE_VERSION {
            return Err(MessageError::Version);
        }
        let kind = fixed[1];
        if !matches!(kind, KIND_MESSAGE | KIND_RETRACT) {
            return Err(MessageError::Kind);
        }
        let group: GroupId = fixed[2..34].try_into().expect("fixed length");
        let author = NodeId(fixed[34..66].try_into().expect("fixed length"));
        let seq = u64::from_be_bytes(fixed[66..74].try_into().expect("fixed length"));
        let sent_at_ms = u64::from_be_bytes(take_array(input)?);
        if group == [0; 32] {
            return Err(MessageError::ZeroGroup);
        }
        if author.0 == [0; 32] {
            return Err(MessageError::ZeroAuthor);
        }
        if group != expected {
            return Err(MessageError::WrongGroup);
        }
        if seq == 0 {
            return Err(MessageError::ZeroSeq);
        }
        let seen_count = usize::from(take_array::<1>(input)?[0]);
        if seen_count > MAX_SEEN {
            return Err(MessageError::TooManySeen);
        }
        let seen = (0..seen_count)
            .map(|_| take_array(input))
            .collect::<Result<Vec<_>, _>>()?;
        if !ascending(&seen) {
            return Err(MessageError::SeenOrder);
        }
        let tip_count = usize::from(take_array::<1>(input)?[0]);
        if !(1..=MAX_LOG_TIPS).contains(&tip_count) {
            return Err(MessageError::LogTipCount);
        }
        let log_tips = (0..tip_count)
            .map(|_| take_array(input))
            .collect::<Result<Vec<_>, _>>()?;
        if !ascending(&log_tips) {
            return Err(MessageError::LogTipOrder);
        }
        let body: [u8; 32] = take_array(input)?;
        let body = if kind == KIND_MESSAGE {
            HeaderBody::Message { text_commit: body }
        } else if body == [0; 32] {
            return Err(MessageError::ZeroTarget);
        } else {
            HeaderBody::Retract { target: body }
        };
        Ok(Self {
            group,
            author,
            seq,
            sent_at_ms,
            seen,
            log_tips,
            body,
        })
    }
}

/// A header with its signature: the bytes `M || signature` that a retracted stub also is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signed {
    header: Header,
    /// `M || signature`.
    bytes: Vec<u8>,
    id: MessageId,
}

impl Signed {
    fn read(input: &mut &[u8], expected: GroupId) -> Result<Self, MessageError> {
        let start = *input;
        let header = Header::parse(input, expected)?;
        let header_len = start.len() - input.len();
        let signature = take(input, SIGNATURE_BYTES)?;
        let mut bytes = start[..header_len].to_vec();
        let id = message_id(&bytes);
        bytes.extend_from_slice(signature);
        Ok(Self { header, bytes, id })
    }

    fn sign(signer: &Identity, header: Header) -> Result<Self, MessageError> {
        header.validate()?;
        let mut bytes = header.encode();
        let id = message_id(&bytes);
        let signature = signer
            .sign(SIGN_DOMAIN, &bytes)
            .map_err(|_| MessageError::Signing)?;
        bytes.extend_from_slice(&signature);
        Ok(Self { header, bytes, id })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn id(&self) -> MessageId {
        self.id
    }

    pub fn fingerprint(&self) -> MessageFingerprint {
        self.id[..16].try_into().expect("16 of 32 bytes")
    }

    pub fn author(&self) -> NodeId {
        self.header.author
    }

    pub fn seq(&self) -> u64 {
        self.header.seq
    }

    /// `M || signature`, exactly as signed and as a retracted stub carries it.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `M`, the bytes that are hashed and signed.
    pub fn header_bytes(&self) -> &[u8] {
        &self.bytes[..self.bytes.len() - SIGNATURE_BYTES]
    }

    pub fn signature(&self) -> &[u8; SIGNATURE_BYTES] {
        self.bytes
            .last_chunk()
            .expect("signed bytes include a signature")
    }

    /// Ed25519 check against `key`, which must belong to the author.
    pub fn verify(&self, key: &PublicKey) -> bool {
        key.node_id() == self.header.author
            && key.verify(SIGN_DOMAIN, self.header_bytes(), self.signature())
    }
}

/// A group message with its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupMessage {
    signed: Signed,
    salt: [u8; SALT_BYTES],
    text: String,
    wire: Vec<u8>,
}

impl GroupMessage {
    /// Sign a message. The salt is 16 fresh random bytes chosen by the caller.
    pub fn sign(
        signer: &Identity,
        group: GroupId,
        seq: u64,
        seen: &[MessageFingerprint],
        log_tips: &[LogTip],
        salt: [u8; SALT_BYTES],
        text: &str,
    ) -> Result<Self, MessageError> {
        Self::sign_at(signer, group, seq, seen, log_tips, salt, text, 1)
    }

    /// Sign a message with the sender's clock (Unix milliseconds). Production uses this.
    #[allow(clippy::too_many_arguments)]
    pub fn sign_at(
        signer: &Identity,
        group: GroupId,
        seq: u64,
        seen: &[MessageFingerprint],
        log_tips: &[LogTip],
        salt: [u8; SALT_BYTES],
        text: &str,
        sent_at_ms: u64,
    ) -> Result<Self, MessageError> {
        check_bytes(text.as_bytes())?;
        let header = Header {
            group,
            author: signer.id(),
            seq,
            sent_at_ms,
            seen: seen.to_vec(),
            log_tips: log_tips.to_vec(),
            body: HeaderBody::Message {
                text_commit: text_commitment(&salt, text.as_bytes()),
            },
        };
        let signed = Signed::sign(signer, header)?;
        let mut wire = signed.bytes().to_vec();
        wire.extend_from_slice(&salt);
        wire.extend_from_slice(&(text.len() as u16).to_be_bytes());
        wire.extend_from_slice(text.as_bytes());
        // Decode what was built: the one path that defines a valid message.
        Self::decode(&wire, group)
    }

    /// Strictly decode a message for `group`. The signature is not checked here.
    pub fn decode(wire: &[u8], group: GroupId) -> Result<Self, MessageError> {
        if wire.len() > MAX_MESSAGE_WIRE {
            return Err(MessageError::Oversized);
        }
        let mut input = wire;
        let signed = Signed::read(&mut input, group)?;
        let HeaderBody::Message { text_commit } = signed.header.body else {
            return Err(MessageError::WrongKind);
        };
        let salt: [u8; SALT_BYTES] = take_array(&mut input)?;
        let length = usize::from(u16::from_be_bytes(take_array(&mut input)?));
        if length == 0 || length > MAX_GROUP_TEXT_BYTES {
            return Err(MessageError::TextLength);
        }
        let text = take(&mut input, length)?;
        if !input.is_empty() {
            return Err(MessageError::TrailingBytes);
        }
        check_bytes(text)?;
        if text_commitment(&salt, text) != text_commit {
            return Err(MessageError::TextCommit);
        }
        Ok(Self {
            signed,
            salt,
            text: String::from_utf8(text.to_vec()).expect("checked as UTF-8"),
            wire: wire.to_vec(),
        })
    }

    pub fn signed(&self) -> &Signed {
        &self.signed
    }

    pub fn id(&self) -> MessageId {
        self.signed.id
    }

    pub fn author(&self) -> NodeId {
        self.signed.header.author
    }

    pub fn seq(&self) -> u64 {
        self.signed.header.seq
    }

    pub fn salt(&self) -> &[u8; SALT_BYTES] {
        &self.salt
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn wire(&self) -> &[u8] {
        &self.wire
    }

    /// The text-free signed prefix: what a blocked or retracted message is kept as.
    pub fn stub(&self) -> Stub {
        Stub {
            signed: self.signed.clone(),
        }
    }
}

fn check_bytes(text: &[u8]) -> Result<(), MessageError> {
    if text.is_empty() || text.len() > MAX_GROUP_TEXT_BYTES {
        return Err(MessageError::TextLength);
    }
    let text = std::str::from_utf8(text).map_err(|_| MessageError::TextUtf8)?;
    if text.contains('\0') {
        return Err(MessageError::TextNul);
    }
    Ok(())
}

/// The text rules of §2 (1 to 512 bytes, valid UTF-8, no NUL), for a caller that checks before it
/// reserves a sequence number.
pub fn check_text(text: &str) -> Result<(), MessageError> {
    check_bytes(text.as_bytes())
}

/// The signed prefix of a message with its salt and text removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stub {
    signed: Signed,
}

impl Stub {
    /// Strictly decode `M || signature` of a message, with nothing after it.
    pub fn decode(bytes: &[u8], group: GroupId) -> Result<Self, MessageError> {
        if bytes.len() > MAX_SIGNED_BYTES {
            return Err(MessageError::Oversized);
        }
        let mut input = bytes;
        let signed = Signed::read(&mut input, group)?;
        if !matches!(signed.header.body, HeaderBody::Message { .. }) {
            return Err(MessageError::WrongKind);
        }
        if !input.is_empty() {
            return Err(MessageError::TrailingBytes);
        }
        Ok(Self { signed })
    }

    pub fn signed(&self) -> &Signed {
        &self.signed
    }

    pub fn id(&self) -> MessageId {
        self.signed.id
    }

    pub fn author(&self) -> NodeId {
        self.signed.header.author
    }

    pub fn seq(&self) -> u64 {
        self.signed.header.seq
    }

    pub fn bytes(&self) -> &[u8] {
        self.signed.bytes()
    }
}

/// A signed retract of one message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retract {
    signed: Signed,
    target: MessageId,
}

impl Retract {
    pub fn sign(
        signer: &Identity,
        group: GroupId,
        seq: u64,
        seen: &[MessageFingerprint],
        log_tips: &[LogTip],
        target: MessageId,
    ) -> Result<Self, MessageError> {
        Self::sign_at(signer, group, seq, seen, log_tips, target, 1)
    }

    /// Sign a retract with the sender's clock (Unix milliseconds).
    pub fn sign_at(
        signer: &Identity,
        group: GroupId,
        seq: u64,
        seen: &[MessageFingerprint],
        log_tips: &[LogTip],
        target: MessageId,
        sent_at_ms: u64,
    ) -> Result<Self, MessageError> {
        let header = Header {
            group,
            author: signer.id(),
            seq,
            sent_at_ms,
            seen: seen.to_vec(),
            log_tips: log_tips.to_vec(),
            body: HeaderBody::Retract { target },
        };
        let signed = Signed::sign(signer, header)?;
        Self::decode(signed.bytes(), group)
    }

    pub fn decode(wire: &[u8], group: GroupId) -> Result<Self, MessageError> {
        if wire.len() > MAX_SIGNED_BYTES {
            return Err(MessageError::Oversized);
        }
        let mut input = wire;
        let signed = Signed::read(&mut input, group)?;
        let HeaderBody::Retract { target } = signed.header.body else {
            return Err(MessageError::WrongKind);
        };
        if !input.is_empty() {
            return Err(MessageError::TrailingBytes);
        }
        Ok(Self { signed, target })
    }

    pub fn signed(&self) -> &Signed {
        &self.signed
    }

    pub fn id(&self) -> MessageId {
        self.signed.id
    }

    pub fn author(&self) -> NodeId {
        self.signed.header.author
    }

    pub fn seq(&self) -> u64 {
        self.signed.header.seq
    }

    pub fn target(&self) -> MessageId {
        self.target
    }

    pub fn wire(&self) -> &[u8] {
        self.signed.bytes()
    }
}

/// Either kind of item a group member sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Message(GroupMessage),
    Retract(Retract),
}

impl Item {
    /// Strictly decode a message or a retract, chosen by the signed kind byte.
    pub fn decode(wire: &[u8], group: GroupId) -> Result<Self, MessageError> {
        match wire.get(1) {
            Some(&KIND_MESSAGE) => GroupMessage::decode(wire, group).map(Self::Message),
            Some(&KIND_RETRACT) => Retract::decode(wire, group).map(Self::Retract),
            // A short or wrongly versioned item reports the first rule it breaks.
            _ => {
                let mut input = wire;
                match Header::parse(&mut input, group) {
                    Err(error) => Err(error),
                    Ok(_) => Err(MessageError::Kind),
                }
            }
        }
    }

    pub fn id(&self) -> MessageId {
        match self {
            Self::Message(item) => item.id(),
            Self::Retract(item) => item.id(),
        }
    }

    pub fn signed(&self) -> &Signed {
        match self {
            Self::Message(item) => item.signed(),
            Self::Retract(item) => item.signed(),
        }
    }
}

/// The author of an item, read from its fixed offset without decoding anything else. For a
/// caller that must ask the block list before the item is checked. `None` when too short.
pub fn peek_author(wire: &[u8]) -> Option<NodeId> {
    wire.get(34..66)
        .map(|bytes| NodeId(bytes.try_into().expect("32 bytes")))
}
