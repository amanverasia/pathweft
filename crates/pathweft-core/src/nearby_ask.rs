//! Ask to chat: the sealed three-step exchange of `docs/nearby-design.md`, section D
//! (D1 exchange, D2 limits, D3 day change), plus the pure per-phone state machine.
//!
//! Format (all steps the same size and shape, section D1):
//!
//! ```text
//! outer: version(1) | sender day identity(64) | sent(4) | sealed length(2, BE) |
//!        sealed(560) | signature(64, domain `pathweft/nearby-ask/v1` over all before it)
//! inner (512 bytes, zero padded, sealed with `seal_anonymous` to the receiver's day key):
//!   step:    Ask(1)  = step | request number(16), then zeros (no name: the receiver
//!                               shows the name this day key used in the channel)
//!            Yes(2) / Done(3) = step | request number(16) | contact key(64) |
//!                               card-name length(1; 0 = none) | card name | binding signature(64)
//! ```
//!
//! The binding signature is made by the signer's permanent contact key over domain
//! `pathweft/nearby-bind/v1` and `request number | A day key | B day key | role | whole
//! card (contact key and card name)`, where A is the asker of step 1 (in a
//! both-ask-at-once pair, the smaller day key) and B the other phone. Nobody can hand
//! over somebody else's card, reflect an answer back, or use an answer elsewhere.
//! Every step is sealed once and its exact bytes kept in its record; spreading resends
//! those bytes (no timed repeats), and the asker makes exactly one Done per number.
//!
//! Pure code like `nearby.rs` and `spread.rs`: no sockets, files or clock of its own. Callers
//! pass times in seconds, the day identities that may open steps, and (through the node) the
//! wire bytes this module returns. Not connected to the node yet: the app behaves as before.
//!
//! Spread hook: every step is [`WIRE_BYTES`] long, which fits spread's item cap, and
//! [`AskWire::spread_id`] / [`AskWire::author_tag`] / [`AskWire::have_entry`] give the values a
//! class-2 `have` frame needs. The spread state machine itself still carries channel messages
//! only; generalising it to class 2 is the node branch's part.

use crate::discovery::Random;
use crate::nearby::{AuthorTag, MessageId, NearbyError, author_tag, validate_name};
use crate::spread::{CLASS_ASK, HaveEntry};
use crate::{ContactCard, Error, Identity, NodeId, PublicKey, seal_anonymous};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The outer Ask wire is public and checked before its signature verifies (any nearby device can send these
/// bytes), so it keeps its own version byte; authenticated content carries the shared `FORMAT` instead.
pub const VERSION: u8 = 1;
pub const STEP_ASK: u8 = 1;
pub const STEP_YES: u8 = 2;
pub const STEP_DONE: u8 = 3;
/// The asker of step 1 is A; the phone that answers is B (section D1).
pub const ROLE_A: u8 = 1;
pub const ROLE_B: u8 = 2;

/// Signing domain for the outer signature (passed to `Identity::sign`, which appends `\0`).
pub const ASK_SIGN_DOMAIN: &[u8] = b"pathweft/nearby-ask/v1";
/// Signing domain for the binding signature by the contact key.
pub const BIND_SIGN_DOMAIN: &[u8] = b"pathweft/nearby-bind/v1";
/// Hash domain for the 16-byte spread ID (includes trailing `\0`).
pub const ASK_ID_DOMAIN: &[u8] = b"pathweft/nearby-ask-id/v1\0";

/// Bytes inside the seal, every step (section D1: "always padded to one size, 512 bytes inside").
pub const INNER_BYTES: usize = 512;
/// `seal_anonymous` overhead: an ephemeral public key and a MAC.
pub const SEAL_OVERHEAD_BYTES: usize = 48;
pub const SEALED_BYTES: usize = INNER_BYTES + SEAL_OVERHEAD_BYTES;
/// version(1) + day identity(64) + sent(4) + sealed length(2) + sealed + signature(64).
pub const WIRE_BYTES: usize = 1 + 64 + 4 + 2 + SEALED_BYTES + 64;
/// The spread class these steps travel in (they already fit its item cap).
pub const SPREAD_CLASS: u8 = CLASS_ASK;

const _: () = assert!(WIRE_BYTES <= crate::spread::MAX_ITEM_PAYLOAD_BYTES);

pub const REQUEST_NUMBER_BYTES: usize = 16;
pub const REQUEST_LIFETIME_SECS: u64 = 6 * 3600;
/// How long a finished or refused pair is remembered so the same pair of day keys cannot
/// start again that day (section D2): a day key lives at most 24 hours, and a request made
/// with it can end 6 hours after the last change, so 30 hours covers every same-pair retry.
pub const PAIR_MEMORY_SECS: u64 = 30 * 3600;
/// A signed time further than this in the future is refused, as for channel messages.
pub const FUTURE_TOLERANCE_SECS: u64 = 10 * 60;

pub const MAX_SENDER_ASKS_PER_HOUR: usize = 5;
pub const SENDER_WINDOW_SECS: u64 = 3600;
/// Incoming steps waiting for the person's yes.
pub const MAX_WAITING_INCOMING: usize = 10;
/// Steps this device accepts per minute, apart from the channel (section D2).
pub const MAX_DEVICE_STEPS_PER_MINUTE: usize = 10;
/// Day keys whose channel messages this phone holds or has seen are remembered this far
/// ahead at most; the caller gives the real end (the next 04:00) when noting one.
const MAX_SEEN_REMEMBERED: usize = 1_000;
/// Blocks remembered at once; the cap keeps every export restorable (count is u16).
pub const MAX_BLOCKED: usize = 1024;
/// Own outgoing asks open at once (contract `nearby_ask_full`).
pub const MAX_OWN_OPEN: usize = 10;
/// Declined-ask digests remembered so the very same step-1 wire bytes, brought again by a
/// carrier after a not-now, stay dead. Bounded: the oldest digest goes when full.
pub const MAX_DECLINED_DIGESTS: usize = 1024;
/// Hash domain for a declined ask's digest (16 bytes of SHA-256 over the exact wire).
pub const DECLINED_DIGEST_DOMAIN: &[u8] = b"pathweft/nearby-ask-declined/v1\0";

/// The digest under which a declined step-1 wire is remembered.
pub fn declined_digest(wire_bytes: &[u8]) -> [u8; 16] {
    let digest = Sha256::new()
        .chain_update(DECLINED_DIGEST_DOMAIN)
        .chain_update(wire_bytes)
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}
/// Agreed rows whose card is not saved yet, plus yes-sent rows waiting for Done.
/// Unsaved agreed rows are never dropped by pruning or list pressure; at this cap
/// new asks, new yeses (including the crossed-asks auto-yes, which then shows as
/// an ordinary waiting row) and asker-side completions are refused instead, so
/// both sides of an exchange can always finish once a yes is given.
pub const MAX_UNSAVED_AGREED: usize = 32;
const MAX_RECORDS: usize = 1024;
const MAX_WINDOW_STAMPS: usize = 4096;
const STATE_VERSION: u8 = 6;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AskError {
    #[error("ask message is too short")]
    TooShort,
    #[error("ask message is too large")]
    TooLarge,
    #[error("unsupported ask message version: {0}")]
    UnsupportedVersion(u8),
    #[error("invalid ask sender day identity")]
    InvalidAuthor,
    #[error("invalid sealed length in ask message")]
    InvalidSealedLength,
    #[error("ask message signature does not verify")]
    BadSignature,
    #[error("ask cryptographic operation failed")]
    Crypto,
    #[error("invalid ask inner part: {0}")]
    InvalidInner(&'static str),
    #[error("invalid nearby name: {0}")]
    InvalidName(&'static str),
    #[error("binding signature does not match the card and the exchange")]
    BadBinding,
    #[error("ask timestamp does not fit in u32 seconds")]
    TimestampOutOfRange,
    #[error("the contact key does not match the signing identity")]
    ContactKeyMismatch,
    #[error("asking to chat is switched off")]
    SwitchOff,
    #[error("this day identity is blocked")]
    Blocked,
    #[error("this phone has not seen a message from that day identity today")]
    PeerNotSeenToday,
    #[error("there is already a request between these two day identities")]
    PairAlreadyRequested,
    #[error("this sender already asked 5 times in the last hour")]
    SenderRateLimited,
    #[error("there is no incoming request from that day identity")]
    NoPendingRequest,
    #[error("this phone does not hold the day identity needed")]
    MissingDayIdentity,
    #[error("already 10 own asks open")]
    TooManyOpen,
    #[error("the block list is full")]
    BlockListFull,
    #[error("no ask-to-chat row with that id")]
    NoSuchRow,
    #[error("that row is not in a state for this")]
    WrongState,
    #[error("invalid contact card: {0}")]
    InvalidCard(&'static str),
    #[error("ask-to-chat state is full of open requests")]
    StateFull,
    #[error("saved ask-to-chat state cannot be read")]
    InvalidState,
}

impl From<Error> for AskError {
    fn from(_: Error) -> Self {
        Self::Crypto
    }
}

impl From<NearbyError> for AskError {
    fn from(error: NearbyError) -> Self {
        match error {
            NearbyError::InvalidName(why) => Self::InvalidName(why),
            NearbyError::Crypto => Self::Crypto,
            _ => Self::InvalidInner("name rejected by nearby rules"),
        }
    }
}

/// The payload covered by a binding signature: `number | A day key | B day key | role |
/// contact key | card-name length | card name` — the whole card, so neither the key nor
/// the name on it can be changed under the signature. Both day keys in canonical order
/// are what stops an answer being reflected back or used in another exchange.
pub fn binding_payload(
    number: &[u8; REQUEST_NUMBER_BYTES],
    a_day: &PublicKey,
    b_day: &PublicKey,
    role: u8,
    card: &ContactCard,
) -> Vec<u8> {
    let name = card.name.as_deref().unwrap_or("");
    let mut out = Vec::with_capacity(REQUEST_NUMBER_BYTES + 64 + 64 + 1 + 64 + 1 + name.len());
    out.extend_from_slice(number);
    out.extend_from_slice(&a_day.to_bytes());
    out.extend_from_slice(&b_day.to_bytes());
    out.push(role);
    out.extend_from_slice(&card.key.to_bytes());
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
    out
}

/// Sign the binding payload with the permanent contact identity. The card must carry that
/// identity's own key, which is the key the card in the same step carries.
pub fn sign_binding(
    contact: &Identity,
    number: &[u8; REQUEST_NUMBER_BYTES],
    a_day: &PublicKey,
    b_day: &PublicKey,
    role: u8,
    card: &ContactCard,
) -> Result<[u8; 64], AskError> {
    if contact.public_key() != card.key {
        return Err(AskError::ContactKeyMismatch);
    }
    Ok(contact.sign(
        BIND_SIGN_DOMAIN,
        &binding_payload(number, a_day, b_day, role, card),
    )?)
}

/// Check a binding signature against the card it travels with and this exchange.
pub fn verify_binding(
    card: &ContactCard,
    binding: &[u8; 64],
    number: &[u8; REQUEST_NUMBER_BYTES],
    a_day: &PublicKey,
    b_day: &PublicKey,
    role: u8,
) -> bool {
    card.key.verify(
        BIND_SIGN_DOMAIN,
        &binding_payload(number, a_day, b_day, role, card),
        binding,
    )
}

/// The decoded inside of a step. Both card steps share one shape, so an observer cannot tell
/// a Yes from a Done (or from an Ask) by size or layout. Holds a contact key and a binding
/// signature, so dropping it wipes those bytes (see the `Drop` impl): a step handed around
/// must not linger in freed memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inner {
    /// Step 1: only a random request number. No name and no free text (D1): the receiver
    /// shows the name this day key used in the channel, which they already hold.
    Ask { number: [u8; REQUEST_NUMBER_BYTES] },
    /// Step 2 (`STEP_YES`) or step 3 (`STEP_DONE`): the number, a contact card and the
    /// binding signature over the card's key.
    Card {
        step: u8,
        number: [u8; REQUEST_NUMBER_BYTES],
        card: ContactCard,
        binding: [u8; 64],
    },
}

impl Inner {
    pub fn step(&self) -> u8 {
        match self {
            Self::Ask { .. } => STEP_ASK,
            Self::Card { step, .. } => *step,
        }
    }

    pub fn number(&self) -> &[u8; REQUEST_NUMBER_BYTES] {
        match self {
            Self::Ask { number, .. } | Self::Card { number, .. } => number,
        }
    }

    /// The exact 512 bytes that are sealed: the fields above, then zeros. A decoder refuses
    /// anything else in the padding, so a second meaning cannot hide there. Returned wiped
    /// on drop, since a card step holds a permanent key.
    pub fn to_padded(&self) -> Result<Zeroizing<[u8; INNER_BYTES]>, AskError> {
        let mut out = [0_u8; INNER_BYTES];
        out[0] = self.step();
        out[1..1 + REQUEST_NUMBER_BYTES].copy_from_slice(self.number());
        let mut pos = 1 + REQUEST_NUMBER_BYTES;
        match self {
            // Step 1 is the number and nothing else; the rest stays zero.
            Self::Ask { .. } => {}
            Self::Card { card, binding, .. } => {
                // Re-check the card: its fields are public, so a hand-built one may not obey
                // the card rules (name spelling, a usable key).
                let card = ContactCard::new(card.key, card.name.clone()).map_err(|_| {
                    AskError::InvalidCard("card does not follow the contact card rules")
                })?;
                PublicKey::from_bytes(&card.key.to_bytes())
                    .map_err(|_| AskError::InvalidCard("card key is not usable"))?;
                out[pos..pos + 64].copy_from_slice(&card.key.to_bytes());
                pos += 64;
                let name = card.name.as_deref().unwrap_or("");
                out[pos] = u8::try_from(name.len())
                    .map_err(|_| AskError::InvalidCard("card name is too long"))?;
                pos += 1;
                out[pos..pos + name.len()].copy_from_slice(name.as_bytes());
                pos += name.len();
                out[pos..pos + 64].copy_from_slice(binding);
            }
        }
        Ok(Zeroizing::new(out))
    }
}

impl Drop for Inner {
    /// Wipe the number, the card key and its name, and the binding signature before the
    /// memory is freed, as the ratchet state does for its secrets.
    fn drop(&mut self) {
        use zeroize::Zeroize;
        fn wipe_text(text: &mut String) {
            text.zeroize();
        }
        match self {
            // Step 1 holds only a random request number: nothing sensitive to wipe.
            Self::Ask { .. } => {}
            Self::Card { card, binding, .. } => {
                card.key.enc.zeroize();
                card.key.sign.zeroize();
                if let Some(name) = &mut card.name {
                    wipe_text(name);
                }
                binding.zeroize();
            }
        }
    }
}

fn check_number(number: &[u8; REQUEST_NUMBER_BYTES]) -> Result<(), AskError> {
    if *number == [0; REQUEST_NUMBER_BYTES] {
        return Err(AskError::InvalidInner("request number is all zeros"));
    }
    Ok(())
}

/// Parse the 512 sealed bytes strictly: known step, bounded lengths, valid name and card,
/// and zeros everywhere after the fields.
pub fn parse_inner(bytes: &[u8]) -> Result<Inner, AskError> {
    if bytes.len() != INNER_BYTES {
        return Err(AskError::InvalidInner("inner part is not 512 bytes"));
    }
    let step = bytes[0];
    let mut number = [0_u8; REQUEST_NUMBER_BYTES];
    number.copy_from_slice(&bytes[1..1 + REQUEST_NUMBER_BYTES]);
    check_number(&number)?;
    let mut pos = 1 + REQUEST_NUMBER_BYTES;
    let trailing_zero = |from: usize| bytes[from..].iter().all(|&b| b == 0);
    match step {
        STEP_ASK => {
            // Step 1 carries no name (or anything else): number, then zeros to the end.
            if !trailing_zero(pos) {
                return Err(AskError::InvalidInner(
                    "ask step has bytes after the number",
                ));
            }
            Ok(Inner::Ask { number })
        }
        STEP_YES | STEP_DONE => {
            let key_bytes: [u8; 64] = bytes[pos..pos + 64]
                .try_into()
                .map_err(|_| AskError::InvalidInner("truncated contact key"))?;
            let key = PublicKey::from_bytes(&key_bytes)
                .map_err(|_| AskError::InvalidCard("card key is not usable"))?;
            pos += 64;
            let name_len = usize::from(bytes[pos]);
            pos += 1;
            let name_end = pos + name_len;
            let sig_end = name_end + 64;
            if sig_end > INNER_BYTES || !trailing_zero(sig_end) {
                return Err(AskError::InvalidInner("card name, signature or padding"));
            }
            let card_name = if name_len == 0 {
                None
            } else {
                Some(
                    std::str::from_utf8(&bytes[pos..name_end])
                        .map_err(|_| AskError::InvalidCard("invalid UTF-8"))?
                        .to_owned(),
                )
            };
            let card = ContactCard::new(key, card_name).map_err(|_| {
                AskError::InvalidCard("card does not follow the contact card rules")
            })?;
            let mut binding = [0_u8; 64];
            binding.copy_from_slice(&bytes[name_end..sig_end]);
            Ok(Inner::Card {
                step,
                number,
                card,
                binding,
            })
        }
        other => Err(AskError::InvalidInner(match other {
            0 => "step is zero",
            _ => "unknown step",
        })),
    }
}

/// Build a step-2 or step-3 inner part, signing the binding with the card owner's contact
/// identity. `card` must carry that same identity's key (`sign_binding` refuses otherwise).
pub fn build_card_inner(
    step: u8,
    signer_contact: &Identity,
    card: ContactCard,
    number: [u8; REQUEST_NUMBER_BYTES],
    a_day: &PublicKey,
    b_day: &PublicKey,
) -> Result<Inner, AskError> {
    if step != STEP_YES && step != STEP_DONE {
        return Err(AskError::InvalidInner("card steps are Yes and Done only"));
    }
    check_number(&number)?;
    let role = if step == STEP_YES { ROLE_B } else { ROLE_A };
    let binding = sign_binding(signer_contact, &number, a_day, b_day, role, &card)?;
    Ok(Inner::Card {
        step,
        number,
        card,
        binding,
    })
}

fn id_from_prefix(prefix: &[u8]) -> MessageId {
    let digest = Sha256::new()
        .chain_update(ASK_ID_DOMAIN)
        .chain_update(prefix)
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    MessageId(out)
}

/// A decoded outer step with a verified signature. The sealed part is opaque here: only the
/// receiver's day identity can open it, and every phone with a live day key tries (D1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskWire {
    author: PublicKey,
    sent_secs: u32,
    sealed: Vec<u8>,
    wire: Vec<u8>,
    id: MessageId,
}

impl AskWire {
    pub fn author(&self) -> PublicKey {
        self.author
    }

    pub fn sent_secs(&self) -> u32 {
        self.sent_secs
    }

    pub fn sealed_bytes(&self) -> &[u8] {
        &self.sealed
    }

    pub fn wire_bytes(&self) -> &[u8] {
        &self.wire
    }

    /// The spread ID: 16 bytes of `SHA-256("pathweft/nearby-ask-id/v1\0" || bytes before the
    /// signature)`. The signature is left out, as for channel messages.
    pub fn id(&self) -> MessageId {
        self.id
    }

    /// Alias of [`Self::id`] for spread callers.
    pub fn spread_id(&self) -> MessageId {
        self.id
    }

    pub fn author_tag(&self) -> AuthorTag {
        author_tag(&self.author)
    }

    /// The `have` entry a class-2 offer of this step carries.
    pub fn have_entry(&self, hops_left: u8, age_secs: u16) -> HaveEntry {
        HaveEntry {
            id: self.id,
            author_tag: self.author_tag(),
            hops_left,
            age_secs,
        }
    }

    /// Sign an already-sealed part with the sender's day identity. Split out so tests (and the
    /// Python reference) can pin the outer signature for a fixed sealed part; production
    /// callers use [`seal_and_sign`].
    pub fn sign_outer(
        sender_day: &Identity,
        sent_secs: u32,
        sealed: &[u8],
    ) -> Result<Self, AskError> {
        if sealed.len() != SEALED_BYTES {
            return Err(AskError::InvalidSealedLength);
        }
        if sender_day.public_key().enc_bytes() == [0; 32] {
            return Err(AskError::InvalidAuthor);
        }
        let author = sender_day.public_key();
        let mut wire = Vec::with_capacity(WIRE_BYTES);
        wire.push(VERSION);
        wire.extend_from_slice(&author.to_bytes());
        wire.extend_from_slice(&sent_secs.to_be_bytes());
        wire.extend_from_slice(&(SEALED_BYTES as u16).to_be_bytes());
        wire.extend_from_slice(sealed);
        let id = id_from_prefix(&wire);
        let signature = sender_day.sign(ASK_SIGN_DOMAIN, &wire)?;
        wire.extend_from_slice(&signature);
        Ok(Self {
            author,
            sent_secs,
            sealed: sealed.to_vec(),
            wire,
            id,
        })
    }

    /// Seal `inner` to the receiver's day key and sign the outer part with `sender_day`.
    pub fn seal_and_sign(
        sender_day: &Identity,
        receiver_day: PublicKey,
        sent_secs: u32,
        inner: &Inner,
    ) -> Result<Self, AskError> {
        let sealed = seal_anonymous(receiver_day, &*inner.to_padded()?)?;
        Self::sign_outer(sender_day, sent_secs, &sealed)
    }

    /// Open the sealed part with one of my day identities. Fails for every other identity,
    /// which is how a phone finds the steps meant for it (D1).
    pub fn open_with(&self, identity: &Identity) -> Result<Inner, AskError> {
        let plain: Zeroizing<Vec<u8>> = identity
            .open_anonymous(&self.sealed)
            .map_err(|_| AskError::Crypto)?;
        parse_inner(&plain)
    }

    /// Strictly decode one wire step and verify its outer signature. The length is exact:
    /// every step is [`WIRE_BYTES`] bytes, so anything else is hostile or not this version.
    pub fn decode_verified(bytes: &[u8]) -> Result<Self, AskError> {
        if bytes.len() < WIRE_BYTES {
            return Err(AskError::TooShort);
        }
        if bytes.len() > WIRE_BYTES {
            return Err(AskError::TooLarge);
        }
        let version = bytes[0];
        if version != VERSION {
            return Err(AskError::UnsupportedVersion(version));
        }
        let author_slice: &[u8; 64] = bytes[1..65]
            .try_into()
            .map_err(|_| AskError::InvalidAuthor)?;
        let author = PublicKey::from_bytes(author_slice).map_err(|_| AskError::InvalidAuthor)?;
        let sent_secs = u32::from_be_bytes([bytes[65], bytes[66], bytes[67], bytes[68]]);
        let sealed_len = usize::from(u16::from_be_bytes([bytes[69], bytes[70]]));
        if sealed_len != SEALED_BYTES {
            return Err(AskError::InvalidSealedLength);
        }
        let prefix_end = 71 + SEALED_BYTES;
        let mut signature = [0_u8; 64];
        signature.copy_from_slice(&bytes[prefix_end..WIRE_BYTES]);
        if !author.verify(ASK_SIGN_DOMAIN, &bytes[..prefix_end], &signature) {
            return Err(AskError::BadSignature);
        }
        Ok(Self {
            author,
            sent_secs,
            sealed: bytes[71..prefix_end].to_vec(),
            wire: bytes.to_vec(),
            id: id_from_prefix(&bytes[..prefix_end]),
        })
    }
}

/// The spread ID of a wire step without checking its signature, for dropping unsolicited
/// items before any work (as `message_id_from_wire` does for the channel). Returns `None`
/// unless the length, version and sealed length are exactly this version's.
pub fn ask_id_from_wire(bytes: &[u8]) -> Option<MessageId> {
    if bytes.len() != WIRE_BYTES || bytes[0] != VERSION {
        return None;
    }
    if usize::from(u16::from_be_bytes([bytes[69], bytes[70]])) != SEALED_BYTES {
        return None;
    }
    Some(id_from_prefix(&bytes[..WIRE_BYTES - 64]))
}

/// What a receive or tick produced for the caller (the node) to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskAction {
    /// Wire bytes of a Yes or Done step to spread as class 2.
    Send(Vec<u8>),
    /// A new incoming request waits for the person's decision.
    IncomingRequest {
        peer_day: PublicKey,
        peer_name: String,
    },
    /// The exchange completed; save this card as a normal contact. Emitted once, on the
    /// step that completes it (Yes on the asker's phone, Done on the answerer's).
    Completed {
        peer_day: PublicKey,
        peer_card: ContactCard,
    },
}

/// Why a received step was dropped. Drops are silent on the wire; the reason is for the
/// caller and for tests, never sent anywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    Malformed,
    Full,
    SwitchOff,
    Blocked,
    NotForMe,
    Future,
    Expired,
    WrongStep,
    BadBinding,
    PeerNotSeenToday,
    Duplicate,
    NoMatchingRecord,
    SenderRateLimited,
    DeviceRateLimited,
    WaitingFull,
    MissingDayIdentity,
    /// The very same step-1 bytes as an ask this phone already declined: dropped
    /// silently, and not counted against the sender. A new ask still shows.
    DeclinedReplay,
}

impl DropReason {
    /// Whether the same step may be offered again later and then accepted in meaning:
    /// a step refused for the minute's device budget, or because the day key that opens
    /// it is not held right now, is not a refusal of the exchange itself. The node keeps
    /// such steps retryable instead of treating them as answered or refused.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::DeviceRateLimited | Self::MissingDayIdentity | Self::Full
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiveOutcome {
    pub actions: Vec<AskAction>,
    pub dropped: Option<DropReason>,
    /// True when `dropped` is `DeviceRateLimited` or `MissingDayIdentity`: the step is
    /// not refused for good and may be received again.
    pub retryable: bool,
}

impl ReceiveOutcome {
    fn dropped(reason: DropReason) -> Self {
        Self {
            actions: Vec::new(),
            dropped: Some(reason),
            retryable: reason.is_retryable(),
        }
    }

    fn accepted(actions: Vec<AskAction>) -> Self {
        Self {
            actions,
            dropped: None,
            retryable: false,
        }
    }
}

/// Where one pair of day identities stands, for the app. `NoAnswer` is an outgoing request
/// past its 6 hours; the app cannot tell a refusal from silence (section D1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestStatus {
    OutgoingPending {
        peer_day: PublicKey,
        peer_name: String,
        /// The other phone asked at the same time as this one (section D1).
        also_asked: bool,
    },
    IncomingPending {
        peer_day: PublicKey,
        peer_name: String,
    },
    /// This phone said yes and waits for Done; its Yes is repeated until the request ends.
    AnsweredYes {
        peer_day: PublicKey,
        peer_name: String,
    },
    Completed {
        peer_day: PublicKey,
        /// The card to save, until the node confirms it saved it
        /// (`confirm_card_saved`); `None` afterwards.
        peer_card: Option<ContactCard>,
    },
    /// This phone said not now. The asker learns nothing from it.
    Declined {
        peer_day: PublicKey,
    },
    NoAnswer {
        peer_day: PublicKey,
    },
    Expired {
        peer_day: PublicKey,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    OutgoingPending,
    IncomingPending,
    AnsweredYes,
    Completed,
    Declined,
    Expired,
}

impl Phase {
    fn to_byte(self) -> u8 {
        match self {
            Self::OutgoingPending => 1,
            Self::IncomingPending => 2,
            Self::AnsweredYes => 3,
            Self::Completed => 4,
            Self::Expired => 5,
            Self::Declined => 6,
        }
    }

    fn from_byte(byte: u8) -> Result<Self, AskError> {
        match byte {
            1 => Ok(Self::OutgoingPending),
            2 => Ok(Self::IncomingPending),
            3 => Ok(Self::AnsweredYes),
            4 => Ok(Self::Completed),
            5 => Ok(Self::Expired),
            6 => Ok(Self::Declined),
            _ => Err(AskError::InvalidState),
        }
    }

    fn is_active(self) -> bool {
        matches!(
            self,
            Self::OutgoingPending | Self::IncomingPending | Self::AnsweredYes
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    /// Stable random row identity for the node contract, given in by this state's
    /// random source at creation; not derived from any key.
    row_id: [u8; REQUEST_NUMBER_BYTES],
    contact_saved: bool,
    number: [u8; REQUEST_NUMBER_BYTES],
    peer_day: PublicKey,
    my_day: PublicKey,
    a_day: PublicKey,
    b_day: PublicKey,
    my_is_a: bool,
    phase: Phase,
    /// Signed time of step 1; the request ends 6 hours after it (D3).
    sent_secs: u64,
    created_secs: u64,
    /// The exact Yes or Done bytes this phone sealed for this request, kept so a resend
    /// (by spreading, or after a restart) is byte-identical. `None` until that step is made.
    step_wire: Option<Vec<u8>>,
    peer_name: String,
    peer_card: Option<ContactCard>,
    /// Digest of the exact step-1 wire bytes that created this incoming row, if any.
    ask_digest: Option<[u8; 16]>,
    also_asked: bool,
}

/// Per-phone Ask-to-chat state. Holds no day keys: the caller passes the retained day
/// identities (`DayIdentityManager::retained_identities`) to the calls that open or sign
/// steps, and gives the manager this state's `needed_day_keys` (and stamps a key used
/// when it signs with it), so a retired key is kept until its last request has ended (D3).
pub struct AskState {
    own_contact: Box<Identity>,
    own_card: ContactCard,
    rng: Box<dyn Random>,
    enabled: bool,
    records: Vec<Record>,
    blocked: Vec<PublicKey>,
    /// `(day identity, valid until, last channel name)`: channel authors seen today (D2).
    /// The name is what an incoming request shows; step 1 carries no name of its own.
    seen_today: Vec<(PublicKey, u64, String)>,
    /// This phone's own step-1 sends `(my day, secs)`, for the 5-an-hour sender limit.
    own_stamps: Vec<(PublicKey, u64)>,
    /// Step-1 asks accepted here `(peer day, secs)`: the receiver side of the same
    /// 5-an-hour sender limit, kept across a restart and cleared as they age out.
    received_stamps: Vec<(PublicKey, u64)>,
    /// Accepted steps on this device, for the 10-a-minute class-2 limit (D2).
    device_stamps: Vec<u64>,
    /// `(digest of the declined step-1 wire, valid until)`: the same bytes brought
    /// again stay dead until the ask itself could no longer be valid.
    declined_digests: Vec<([u8; 16], u64)>,
    /// Permanent contact block list keys (not part of the Ask snapshot; the node syncs them).
    blocked_contacts: Vec<NodeId>,
}

impl AskState {
    /// `own_card_name` is the name on this phone's own contact card, if it has one.
    pub fn new(
        own_contact: Identity,
        own_card_name: Option<String>,
        rng: Box<dyn Random>,
    ) -> Result<Self, AskError> {
        let own_card = ContactCard::new(own_contact.public_key(), own_card_name)
            .map_err(|_| AskError::InvalidCard("invalid own card name"))?;
        Ok(Self {
            own_contact: Box::new(own_contact),
            own_card,
            rng,
            enabled: true,
            records: Vec::new(),
            blocked: Vec::new(),
            seen_today: Vec::new(),
            own_stamps: Vec::new(),
            received_stamps: Vec::new(),
            device_stamps: Vec::new(),
            declined_digests: Vec::new(),
            blocked_contacts: Vec::new(),
        })
    }

    pub fn own_card(&self) -> &ContactCard {
        &self.own_card
    }

    /// Change the phone's own contact-card name (never sent until a later step is sealed).
    pub fn set_own_card_name(&mut self, name: Option<String>) -> Result<(), AskError> {
        let own_card = ContactCard::new(self.own_contact.public_key(), name)
            .map_err(|_| AskError::InvalidCard("invalid own card name"))?;
        self.own_card = own_card;
        Ok(())
    }

    /// Keep the permanent contact block list keys in step with the node.
    pub fn set_blocked_contacts(&mut self, blocked: Vec<NodeId>) {
        self.blocked_contacts = blocked;
    }

    pub fn asks_enabled(&self) -> bool {
        self.enabled
    }

    fn sent_u32(now_secs: u64) -> Result<u32, AskError> {
        u32::try_from(now_secs).map_err(|_| AskError::TimestampOutOfRange)
    }

    fn random16(&mut self) -> Result<[u8; REQUEST_NUMBER_BYTES], AskError> {
        for _ in 0..16 {
            let mut out = [0_u8; REQUEST_NUMBER_BYTES];
            self.rng.fill(&mut out);
            if out != [0; REQUEST_NUMBER_BYTES] {
                return Ok(out);
            }
        }
        Err(AskError::Crypto)
    }

    fn new_number(&mut self) -> Result<[u8; REQUEST_NUMBER_BYTES], AskError> {
        self.random16()
    }

    fn new_row_id(&mut self) -> Result<[u8; REQUEST_NUMBER_BYTES], AskError> {
        // Given in by the random source; a collision with a live row is re-rolled.
        for _ in 0..16 {
            let row_id = self.random16()?;
            if !self.records.iter().any(|rec| rec.row_id == row_id) {
                return Ok(row_id);
            }
        }
        Err(AskError::Crypto)
    }

    fn prune(&mut self, now_secs: u64) {
        self.seen_today.retain(|&(_, until, _)| until > now_secs);
        self.own_stamps
            .retain(|&(_, t)| t > now_secs || now_secs - t < SENDER_WINDOW_SECS);
        self.received_stamps
            .retain(|&(_, t)| t > now_secs || now_secs - t < SENDER_WINDOW_SECS);
        self.device_stamps
            .retain(|&t| t > now_secs || now_secs - t < 60);
        self.declined_digests.retain(|&(_, until)| until > now_secs);
        for rec in &mut self.records {
            let ended = rec.phase.is_active() || rec.phase == Phase::Declined;
            if ended && now_secs >= rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS) {
                rec.phase = Phase::Expired;
                // An ended record keeps only what refusing a repeat needs (the day
                // keys, the number, the times and the name for its row): the saved
                // card and the step bytes are gone once the 6 hours are over.
                rec.step_wire = None;
                rec.peer_card = None;
            }
        }
        // Agreed rows whose card is not saved yet are never dropped by time: they
        // stay offered until the node confirms saving (or dismisses after that).
        self.records.retain(|rec| {
            now_secs < rec.sent_secs.saturating_add(PAIR_MEMORY_SECS)
                || (rec.phase == Phase::Completed && !rec.contact_saved)
        });
    }

    fn push_capped<T>(vec: &mut Vec<T>, item: T, cap: usize) {
        if vec.len() >= cap {
            vec.remove(0);
        }
        vec.push(item);
    }

    fn find_pair(&self, peer_day: &PublicKey, my_day: &PublicKey) -> Option<usize> {
        // Prefer a row that still counts over an older declined one for this pair,
        // so tapping Ask acts on the waiting request, not the declined memory.
        self.records
            .iter()
            .position(|rec| {
                &rec.peer_day == peer_day && &rec.my_day == my_day && rec.phase != Phase::Declined
            })
            .or_else(|| {
                self.records
                    .iter()
                    .position(|rec| &rec.peer_day == peer_day && &rec.my_day == my_day)
            })
    }

    /// The pair's record that still counts against a new request: a Declined (not-now)
    /// record never blocks a fresh ask from the same pair of day keys.
    fn find_pair_counting(&self, peer_day: &PublicKey, my_day: &PublicKey) -> Option<usize> {
        self.records.iter().position(|rec| {
            &rec.peer_day == peer_day && &rec.my_day == my_day && rec.phase != Phase::Declined
        })
    }

    fn find_by_number(
        &self,
        number: &[u8; REQUEST_NUMBER_BYTES],
        peer_day: &PublicKey,
        my_day: &PublicKey,
    ) -> Option<usize> {
        // Prefer a live or completed record over a declined one with the same number
        // (a fresh ask after not-now may reuse the number space of the declined row).
        let matches: Vec<usize> = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, rec)| {
                &rec.number == number && &rec.peer_day == peer_day && &rec.my_day == my_day
            })
            .map(|(idx, _)| idx)
            .collect();
        matches
            .iter()
            .copied()
            .find(|&idx| !matches!(self.records[idx].phase, Phase::Declined | Phase::Expired))
            .or_else(|| matches.first().copied())
    }

    fn find_row(&self, row_id: &[u8; REQUEST_NUMBER_BYTES]) -> Option<usize> {
        self.records.iter().position(|rec| &rec.row_id == row_id)
    }

    fn is_blocked(&self, peer_day: &PublicKey) -> bool {
        self.blocked.contains(peer_day)
    }

    fn seen_name(&self, peer_day: &PublicKey, now_secs: u64) -> Option<&str> {
        self.seen_today
            .iter()
            .find(|(author, until, _)| author == peer_day && *until > now_secs)
            .map(|(_, _, name)| name.as_str())
    }

    fn seen_now(&self, peer_day: &PublicKey, now_secs: u64) -> bool {
        self.seen_name(peer_day, now_secs).is_some()
    }

    fn sender_count(stamps: &[(PublicKey, u64)], author: &PublicKey, now_secs: u64) -> usize {
        // A stamp in the future (clock set back since it was taken) still counts:
        // turning the clock back must not reset the hour.
        stamps
            .iter()
            .filter(|&&(a, t)| &a == author && now_secs < t.saturating_add(SENDER_WINDOW_SECS))
            .count()
    }

    fn device_count(&self, now_secs: u64) -> usize {
        self.device_stamps
            .iter()
            .filter(|&&t| t <= now_secs && now_secs - t < 60)
            .count()
    }

    fn waiting_incoming(&self) -> usize {
        self.records
            .iter()
            .filter(|rec| rec.phase == Phase::IncomingPending)
            .count()
    }

    /// Add a record without ever dropping an open request, a block, or one of this
    /// phone's own asks. When full, the oldest finished or expired pair remembered is
    /// dropped instead; when there is none, the new record is refused (`false`).
    /// A record that list pressure may drop: finished or expired, never an agreed
    /// row whose card is not saved yet, never an open request or an own ask.
    fn evictable(rec: &Record) -> bool {
        !rec.phase.is_active() && !(rec.phase == Phase::Completed && !rec.contact_saved)
    }

    /// Agreed rows not yet saved plus yes-sent rows waiting for Done: the rows that
    /// have promised a card exchange. The cap on this count is what keeps both
    /// sides of an exchange completable (see `MAX_UNSAVED_AGREED`).
    fn promised_count(&self) -> usize {
        self.records
            .iter()
            .filter(|rec| {
                (rec.phase == Phase::Completed && !rec.contact_saved)
                    || rec.phase == Phase::AnsweredYes
            })
            .count()
    }

    fn push_record(&mut self, rec: Record) -> bool {
        if self.records.len() >= MAX_RECORDS {
            let tombstone = self.records.iter().position(Self::evictable);
            match tombstone {
                Some(at) => {
                    self.records.remove(at);
                }
                None => return false,
            }
        }
        self.records.push(rec);
        true
    }

    fn record_space(&self) -> bool {
        self.records.len() < MAX_RECORDS || self.records.iter().any(Self::evictable)
    }

    /// Note that this phone holds or has seen a channel message from `author` today (D2),
    /// under the name that message used. `valid_until` is when that stops counting,
    /// normally the next 04:00 (`nearby::next_local_4am`). The last name noted for an
    /// author is the one an incoming request from them shows, and a request from an
    /// author with no name noted here is dropped. Refuses an invalid nearby name.
    pub fn note_seen_today(
        &mut self,
        author: PublicKey,
        valid_until: u64,
        channel_name: &str,
    ) -> Result<(), AskError> {
        validate_name(channel_name)?;
        if let Some(entry) = self.seen_today.iter_mut().find(|(a, _, _)| *a == author) {
            entry.1 = entry.1.max(valid_until);
            entry.2 = channel_name.to_owned();
        } else {
            Self::push_capped(
                &mut self.seen_today,
                (author, valid_until, channel_name.to_owned()),
                MAX_SEEN_REMEMBERED,
            );
        }
        Ok(())
    }

    pub fn peer_seen_today(&self, author: &PublicKey, now_secs: u64) -> bool {
        self.seen_now(author, now_secs)
    }

    /// The switch "Let people ask to chat". Turning it off drops every waiting request
    /// (section D2) and refuses new outgoing asks; completed pairs stay remembered.
    pub fn set_asks_enabled(&mut self, on: bool, now_secs: u64) {
        self.prune(now_secs);
        if on || !self.enabled {
            self.enabled = on;
            return;
        }
        self.enabled = false;
        // Safer reading (contract): waiting requests are dropped and leave no number
        // trace, so turning the switch back on shows a fresh ask again, as after
        // not-now. Our own open asks end here, listed as no-answer. A yes already
        // given is not undone: its row stays, and a Done for it still completes
        // while the switch is off (see `receive`).
        for rec in &mut self.records {
            match rec.phase {
                Phase::OutgoingPending => {
                    rec.phase = Phase::Expired;
                    rec.step_wire = None;
                    rec.peer_card = None;
                }
                Phase::IncomingPending => {
                    rec.phase = Phase::Declined;
                    rec.step_wire = None;
                }
                _ => {}
            }
        }
    }

    /// Block a day identity: waiting requests with it are dropped at once and every later
    /// step from it is refused (section D2). A block belongs to that day key; the caller
    /// removes it when the key ends.
    pub fn block(&mut self, peer_day: PublicKey, now_secs: u64) -> Result<(), AskError> {
        self.prune(now_secs);
        // A block is never evicted to make room, and the list is capped so an export
        // always restores: a full list refuses the new block with `BlockListFull`.
        if !self.is_blocked(&peer_day) {
            if self.blocked.len() >= MAX_BLOCKED {
                return Err(AskError::BlockListFull);
            }
            self.blocked.push(peer_day);
        }
        let mut i = 0;
        while i < self.records.len() {
            if self.records[i].peer_day == peer_day {
                if self.records[i].phase.is_active() {
                    self.records.remove(i);
                    continue;
                }
                if self.records[i].phase == Phase::Completed && !self.records[i].contact_saved {
                    self.records[i].contact_saved = true;
                    self.records[i].peer_card = None;
                }
            }
            i += 1;
        }
        Ok(())
    }

    pub fn unblock(&mut self, peer_day: &PublicKey) {
        self.blocked.retain(|a| a != peer_day);
    }

    pub fn is_blocked_day(&self, peer_day: &PublicKey) -> bool {
        self.is_blocked(peer_day)
    }

    /// Every blocked day key, so the node can keep this list equal to its own.
    pub fn blocked_days(&self) -> &[PublicKey] {
        &self.blocked
    }

    /// Forget everything but the agreed rows whose card is not saved yet (and this
    /// phone's card), for a phone that turns Nearby off. Says whether any are left.
    pub fn keep_only_unsaved_agreed(&mut self) -> bool {
        self.enabled = true;
        self.blocked.clear();
        self.seen_today.clear();
        self.own_stamps.clear();
        self.received_stamps.clear();
        self.device_stamps.clear();
        self.declined_digests.clear();
        self.records
            .retain(|rec| rec.phase == Phase::Completed && !rec.contact_saved);
        !self.records.is_empty()
    }
}

type DayIdentities<'a> = [(PublicKey, &'a Identity)];

fn day_identity<'a>(identities: &'a DayIdentities<'a>, day: &PublicKey) -> Option<&'a Identity> {
    identities
        .iter()
        .find(|(public, _)| public == day)
        .map(|(_, identity)| *identity)
}

impl AskState {
    fn card_wire(
        &self,
        step: u8,
        rec: &Record,
        signer_day: &Identity,
        now_secs: u64,
    ) -> Result<Vec<u8>, AskError> {
        let inner = build_card_inner(
            step,
            &self.own_contact,
            self.own_card.clone(),
            rec.number,
            &rec.a_day,
            &rec.b_day,
        )?;
        let receiver = if step == STEP_YES {
            rec.a_day
        } else {
            rec.b_day
        };
        Ok(
            AskWire::seal_and_sign(signer_day, receiver, Self::sent_u32(now_secs)?, &inner)?
                .wire_bytes()
                .to_vec(),
        )
    }

    /// Ask `peer_day` to chat (step 1), sealed once and kept in the record so spreading
    /// resends the same bytes. Step 1 carries no name: the other phone shows the name
    /// this day key used in the channel. If a request from this person is already
    /// waiting here, tapping Ask acts as `answer_yes` instead and returns the step 2
    /// wire. Refuses when the switch is off, the peer is blocked, this phone has not
    /// seen a message from them today, the pair already has a request, this day
    /// identity already asked 5 times in the last hour (section D2), or the record
    /// list is full of open requests. The caller stamps `my_day` used on its day-key
    /// manager after a successful call.
    pub fn begin_ask(
        &mut self,
        now_secs: u64,
        my_day: &Identity,
        peer_day: PublicKey,
    ) -> Result<Vec<u8>, AskError> {
        let number = self.new_number()?;
        self.begin_ask_with_number(now_secs, my_day, peer_day, number)
    }

    /// Like [`Self::begin_ask`] with a caller-chosen request number (deterministic tests).
    pub fn begin_ask_with_number(
        &mut self,
        now_secs: u64,
        my_day: &Identity,
        peer_day: PublicKey,
        number: [u8; REQUEST_NUMBER_BYTES],
    ) -> Result<Vec<u8>, AskError> {
        check_number(&number)?;
        self.prune(now_secs);
        if !self.enabled {
            return Err(AskError::SwitchOff);
        }
        let my_day_key = my_day.public_key();
        if my_day_key == peer_day {
            return Err(AskError::InvalidAuthor);
        }
        if self.is_blocked(&peer_day) {
            return Err(AskError::Blocked);
        }
        if let Some(idx) = self.find_pair(&peer_day, &my_day_key)
            && self.records[idx].phase == Phase::IncomingPending
        {
            // They asked us and we tap Ask on them: both have agreed, so this acts as yes.
            return self.answer_yes_at(now_secs, idx, my_day);
        }
        let peer_name = self
            .seen_name(&peer_day, now_secs)
            .ok_or(AskError::PeerNotSeenToday)?
            .to_owned();
        if self.find_pair_counting(&peer_day, &my_day_key).is_some() {
            return Err(AskError::PairAlreadyRequested);
        }
        let own_open = self
            .records
            .iter()
            .filter(|rec| rec.my_is_a && rec.phase == Phase::OutgoingPending)
            .count();
        if own_open >= MAX_OWN_OPEN {
            return Err(AskError::TooManyOpen);
        }
        if self.promised_count() >= MAX_UNSAVED_AGREED {
            return Err(AskError::StateFull);
        }
        if Self::sender_count(&self.own_stamps, &my_day_key, now_secs) >= MAX_SENDER_ASKS_PER_HOUR {
            return Err(AskError::SenderRateLimited);
        }
        if !self.record_space() {
            return Err(AskError::StateFull);
        }
        let inner = Inner::Ask { number };
        let wire = AskWire::seal_and_sign(my_day, peer_day, Self::sent_u32(now_secs)?, &inner)?;
        Self::push_capped(
            &mut self.own_stamps,
            (my_day_key, now_secs),
            MAX_WINDOW_STAMPS,
        );
        let row_id = self.new_row_id()?;
        let pushed = self.push_record(Record {
            row_id,
            contact_saved: false,
            number,
            peer_day,
            my_day: my_day_key,
            a_day: my_day_key,
            b_day: peer_day,
            my_is_a: true,
            phase: Phase::OutgoingPending,
            sent_secs: now_secs,
            created_secs: now_secs,
            // Step 1 is sealed once here; resends after a loss or a restart reuse
            // exactly these bytes from the record.
            step_wire: Some(wire.wire_bytes().to_vec()),
            ask_digest: None,
            peer_name,
            peer_card: None,
            also_asked: false,
        });
        if !pushed {
            return Err(AskError::StateFull);
        }
        Ok(wire.wire_bytes().to_vec())
    }

    /// Seal the Yes for record `idx` once, keep its exact bytes in the record, and return
    /// them. Spreading resends those bytes; they are never sealed again.
    fn answer_yes_at(
        &mut self,
        now_secs: u64,
        idx: usize,
        signer_day: &Identity,
    ) -> Result<Vec<u8>, AskError> {
        if let Some(wire) = &self.records[idx].step_wire {
            return Ok(wire.clone());
        }
        if self.promised_count() >= MAX_UNSAVED_AGREED {
            return Err(AskError::StateFull);
        }
        let rec = self.records[idx].clone();
        let wire = self.card_wire(STEP_YES, &rec, signer_day, now_secs)?;
        self.records[idx].phase = Phase::AnsweredYes;
        self.records[idx].step_wire = Some(wire.clone());
        Ok(wire)
    }

    /// Say yes to a waiting incoming request (step 2). The card saved on both phones is this
    /// phone's own contact card; the binding signature is made with the contact identity.
    /// The step is sealed once and its bytes kept in the record; calling again returns the
    /// same bytes.
    pub fn answer_yes(
        &mut self,
        now_secs: u64,
        identities: &DayIdentities<'_>,
        peer_day: PublicKey,
    ) -> Result<Vec<u8>, AskError> {
        self.prune(now_secs);
        if !self.enabled {
            return Err(AskError::SwitchOff);
        }
        if self.is_blocked(&peer_day) {
            return Err(AskError::Blocked);
        }
        let idx = self
            .records
            .iter()
            .position(|rec| {
                rec.peer_day == peer_day
                    && (rec.phase == Phase::IncomingPending || rec.phase == Phase::AnsweredYes)
            })
            .ok_or(AskError::NoPendingRequest)?;
        if self.records[idx].phase == Phase::AnsweredYes
            && let Some(wire) = &self.records[idx].step_wire
        {
            return Ok(wire.clone());
        }
        let my_day = self.records[idx].my_day;
        let signer = day_identity(identities, &my_day).ok_or(AskError::MissingDayIdentity)?;
        self.answer_yes_at(now_secs, idx, signer)
    }

    /// Say yes to the waiting request with this row id, even when it waits under an
    /// older own day key than today's. Sealed once, as in [`Self::answer_yes`].
    pub fn answer_yes_by_row(
        &mut self,
        now_secs: u64,
        identities: &DayIdentities<'_>,
        row_id: &[u8; REQUEST_NUMBER_BYTES],
    ) -> Result<Vec<u8>, AskError> {
        self.prune(now_secs);
        if !self.enabled {
            return Err(AskError::SwitchOff);
        }
        let idx = self.find_row(row_id).ok_or(AskError::NoSuchRow)?;
        if self.is_blocked(&self.records[idx].peer_day) {
            return Err(AskError::Blocked);
        }
        if self.records[idx].phase == Phase::AnsweredYes
            && let Some(wire) = &self.records[idx].step_wire
        {
            return Ok(wire.clone());
        }
        if self.records[idx].phase != Phase::IncomingPending {
            return Err(AskError::WrongState);
        }
        let my_day = self.records[idx].my_day;
        let signer = day_identity(identities, &my_day).ok_or(AskError::MissingDayIdentity)?;
        self.answer_yes_at(now_secs, idx, signer)
    }

    /// Say not now: sends nothing (section D1), and the asker learns nothing from it.
    /// The row stays listed as declined until the request would have ended, but it
    /// blocks nothing: a fresh ask from the same pair of day keys shows again.
    pub fn answer_not_now(
        &mut self,
        now_secs: u64,
        row_id: &[u8; REQUEST_NUMBER_BYTES],
    ) -> Result<(), AskError> {
        self.prune(now_secs);
        let idx = self.find_row(row_id).ok_or(AskError::NoSuchRow)?;
        if self.records[idx].phase != Phase::IncomingPending {
            return Err(AskError::WrongState);
        }
        self.records[idx].phase = Phase::Declined;
        self.records[idx].step_wire = None;
        if let Some(digest) = self.records[idx].ask_digest {
            Self::push_capped(
                &mut self.declined_digests,
                (digest, self.records[idx].sent_secs + REQUEST_LIFETIME_SECS),
                MAX_DECLINED_DIGESTS,
            );
        }
        Ok(())
    }

    fn accept_stamp(&mut self, now_secs: u64) {
        Self::push_capped(&mut self.device_stamps, now_secs, MAX_WINDOW_STAMPS);
    }

    /// Receive one wire step. Tries every retained day identity (the caller passes
    /// `DayIdentityManager::retained_identities`), so a step sealed to yesterday's key
    /// still opens while that key is kept (D3). Anything not meant for this phone, refused
    /// by the limits, or not matching a waiting request is dropped silently: the outcome
    /// says why, for the caller and tests, and nothing is sent back.
    pub fn receive(
        &mut self,
        now_secs: u64,
        wire_bytes: &[u8],
        identities: &DayIdentities<'_>,
    ) -> ReceiveOutcome {
        self.prune(now_secs);
        let wire = match AskWire::decode_verified(wire_bytes) {
            Ok(wire) => wire,
            Err(_) => return ReceiveOutcome::dropped(DropReason::Malformed),
        };
        let digest = declined_digest(wire_bytes);
        if self
            .declined_digests
            .iter()
            .any(|(d, until)| d == &digest && *until > now_secs)
        {
            return ReceiveOutcome::dropped(DropReason::DeclinedReplay);
        }
        let peer_day = wire.author();
        if self.is_blocked(&peer_day) {
            return ReceiveOutcome::dropped(DropReason::Blocked);
        }
        let sent = u64::from(wire.sent_secs());
        if sent > now_secs.saturating_add(FUTURE_TOLERANCE_SECS) {
            return ReceiveOutcome::dropped(DropReason::Future);
        }
        if now_secs >= sent.saturating_add(REQUEST_LIFETIME_SECS) {
            return ReceiveOutcome::dropped(DropReason::Expired);
        }
        let mut opened: Option<(PublicKey, Inner)> = None;
        for (public, identity) in identities {
            if let Ok(inner) = wire.open_with(identity) {
                opened = Some((*public, inner));
                break;
            }
        }
        let Some((my_day, inner)) = opened else {
            return ReceiveOutcome::dropped(DropReason::NotForMe);
        };
        let number = *inner.number();
        let _ = peer_day;
        // While the switch is off everything is refused unseen, except a Done for a
        // yes this phone already gave: that exchange completes even now.
        if !self.enabled && !matches!(&inner, Inner::Card { step, .. } if *step == STEP_DONE) {
            return ReceiveOutcome::dropped(DropReason::SwitchOff);
        }
        // Borrowed, not moved: `Inner` wipes itself on drop (it holds a permanent key).
        match &inner {
            Inner::Ask { .. } => {
                self.receive_ask(now_secs, identities, &wire, my_day, number, digest)
            }
            Inner::Card {
                step,
                card,
                binding,
                ..
            } if *step == STEP_YES => self.receive_yes(
                now_secs,
                identities,
                &wire,
                my_day,
                number,
                card.clone(),
                binding,
            ),
            Inner::Card {
                step,
                card,
                binding,
                ..
            } if *step == STEP_DONE => {
                self.receive_done(now_secs, &wire, my_day, number, card.clone(), binding)
            }
            Inner::Card { .. } => ReceiveOutcome::dropped(DropReason::WrongStep),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_ask(
        &mut self,
        now_secs: u64,
        identities: &DayIdentities<'_>,
        wire: &AskWire,
        my_day: PublicKey,
        number: [u8; REQUEST_NUMBER_BYTES],
        digest: [u8; 16],
    ) -> ReceiveOutcome {
        let peer_day = wire.author();
        let sent = u64::from(wire.sent_secs());
        if peer_day == my_day {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        let outgoing_idx = self.records.iter().position(|rec| {
            rec.peer_day == peer_day && rec.my_day == my_day && rec.phase == Phase::OutgoingPending
        });
        if let Some(idx) = outgoing_idx {
            {
                // Both asked at once (D1): the smaller day key counts as A.
                if my_day < peer_day {
                    // We are A: our outgoing ask is the canonical request, and the
                    // other phone is answering it now. Note theirs and wait.
                    self.records[idx].also_asked = true;
                    return ReceiveOutcome::dropped(DropReason::Duplicate);
                }
                // We are B: our own ask is superseded by theirs, and asking them was
                // already our consent, so answer their ask at once, sealed once.
                if Self::sender_count(&self.received_stamps, &peer_day, now_secs)
                    >= MAX_SENDER_ASKS_PER_HOUR
                {
                    return ReceiveOutcome::dropped(DropReason::SenderRateLimited);
                }
                if self.device_count(now_secs) >= MAX_DEVICE_STEPS_PER_MINUTE {
                    return ReceiveOutcome::dropped(DropReason::DeviceRateLimited);
                }
                let Some(peer_name) = self.seen_name(&peer_day, now_secs).map(str::to_owned) else {
                    return ReceiveOutcome::dropped(DropReason::PeerNotSeenToday);
                };
                if self.promised_count() >= MAX_UNSAVED_AGREED {
                    // At the cap no auto-yes is promised: their ask supersedes ours
                    // and waits like any ordinary incoming request.
                    let row_id = self.records[idx].row_id;
                    let rec = Record {
                        row_id,
                        contact_saved: false,
                        number,
                        peer_day,
                        my_day,
                        a_day: peer_day,
                        b_day: my_day,
                        my_is_a: false,
                        phase: Phase::IncomingPending,
                        sent_secs: sent,
                        created_secs: now_secs,
                        step_wire: None,
                        ask_digest: Some(digest),
                        peer_name: peer_name.clone(),
                        peer_card: None,
                        also_asked: true,
                    };
                    self.records.remove(idx);
                    self.push_record(rec);
                    Self::push_capped(
                        &mut self.received_stamps,
                        (peer_day, now_secs),
                        MAX_WINDOW_STAMPS,
                    );
                    self.accept_stamp(now_secs);
                    return ReceiveOutcome::accepted(vec![AskAction::IncomingRequest {
                        peer_day,
                        peer_name,
                    }]);
                }
                let Some(signer) = day_identity(identities, &my_day) else {
                    return ReceiveOutcome::dropped(DropReason::MissingDayIdentity);
                };
                // The canonical request number is A's (the smaller day key's) ask:
                // the one in this wire, not our superseded outgoing number.
                // The row on screen stays the one it was: our own ask's row id.
                let row_id = self.records[idx].row_id;
                let rec = Record {
                    row_id,
                    contact_saved: false,
                    number,
                    peer_day,
                    my_day,
                    a_day: peer_day,
                    b_day: my_day,
                    my_is_a: false,
                    phase: Phase::AnsweredYes,
                    sent_secs: sent,
                    created_secs: now_secs,
                    step_wire: None,
                    ask_digest: Some(digest),
                    peer_name,
                    peer_card: None,
                    also_asked: true,
                };
                let Ok(wire_bytes) = self.card_wire(STEP_YES, &rec, signer, now_secs) else {
                    return ReceiveOutcome::dropped(DropReason::MissingDayIdentity);
                };
                let mut rec = rec;
                rec.step_wire = Some(wire_bytes.clone());
                self.records.remove(idx);
                self.push_record(rec);
                Self::push_capped(
                    &mut self.received_stamps,
                    (peer_day, now_secs),
                    MAX_WINDOW_STAMPS,
                );
                self.accept_stamp(now_secs);
                return ReceiveOutcome::accepted(vec![AskAction::Send(wire_bytes)]);
            }
        } else if self.records.iter().any(|rec| {
            rec.peer_day == peer_day && rec.my_day == my_day && rec.phase != Phase::Declined
        }) {
            return ReceiveOutcome::dropped(DropReason::Duplicate);
        }
        // Step 1 carries no name: the name shown is the last channel name noted for
        // this day key, and a request with none noted is dropped unseen (D2).
        let Some(peer_name) = self.seen_name(&peer_day, now_secs).map(str::to_owned) else {
            return ReceiveOutcome::dropped(DropReason::PeerNotSeenToday);
        };
        // Receiver side of the sender limit: at most 5 accepted asks an hour per
        // sender day key, however often each was declined. Silent on the wire.
        if Self::sender_count(&self.received_stamps, &peer_day, now_secs)
            >= MAX_SENDER_ASKS_PER_HOUR
        {
            return ReceiveOutcome::dropped(DropReason::SenderRateLimited);
        }
        // At most 10 wait here. When full, the new request is refused rather than
        // pushing out a waiting one: this state tracks no channel presence to compare.
        if self.waiting_incoming() >= MAX_WAITING_INCOMING {
            return ReceiveOutcome::dropped(DropReason::WaitingFull);
        }
        if self.device_count(now_secs) >= MAX_DEVICE_STEPS_PER_MINUTE {
            return ReceiveOutcome::dropped(DropReason::DeviceRateLimited);
        }
        let row_id = match self.new_row_id() {
            Ok(id) => id,
            Err(_) => return ReceiveOutcome::dropped(DropReason::Malformed),
        };
        let pushed = self.push_record(Record {
            row_id,
            contact_saved: false,
            number,
            peer_day,
            my_day,
            a_day: peer_day,
            b_day: my_day,
            my_is_a: false,
            phase: Phase::IncomingPending,
            sent_secs: sent,
            created_secs: now_secs,
            step_wire: None,
            ask_digest: Some(digest),
            peer_name: peer_name.clone(),
            peer_card: None,
            also_asked: false,
        });
        if !pushed {
            return ReceiveOutcome::dropped(DropReason::Full);
        }
        Self::push_capped(
            &mut self.received_stamps,
            (peer_day, now_secs),
            MAX_WINDOW_STAMPS,
        );
        self.accept_stamp(now_secs);
        ReceiveOutcome::accepted(vec![AskAction::IncomingRequest {
            peer_day,
            peer_name,
        }])
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_yes(
        &mut self,
        now_secs: u64,
        identities: &DayIdentities<'_>,
        wire: &AskWire,
        my_day: PublicKey,
        number: [u8; REQUEST_NUMBER_BYTES],
        card: ContactCard,
        binding: &[u8; 64],
    ) -> ReceiveOutcome {
        let peer_day = wire.author();
        let Some(idx) = self.find_by_number(&number, &peer_day, &my_day) else {
            return ReceiveOutcome::dropped(DropReason::NoMatchingRecord);
        };
        let rec = self.records[idx].clone();
        if !rec.my_is_a || rec.a_day != my_day || rec.b_day != peer_day {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if rec.phase == Phase::Completed {
            // A repeated Yes (our Done was lost): resend the one Done, byte for byte.
            // Exactly one Done is ever made per request number.
            if let Some(done) = &rec.step_wire {
                return ReceiveOutcome::accepted(vec![AskAction::Send(done.clone())]);
            }
            let Some(signer) = day_identity(identities, &rec.my_day) else {
                return ReceiveOutcome::dropped(DropReason::MissingDayIdentity);
            };
            return match self.card_wire(STEP_DONE, &rec, signer, now_secs) {
                Ok(done) => {
                    self.records[idx].step_wire = Some(done.clone());
                    ReceiveOutcome::accepted(vec![AskAction::Send(done)])
                }
                Err(_) => ReceiveOutcome::dropped(DropReason::MissingDayIdentity),
            };
        }
        if rec.phase != Phase::OutgoingPending {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if !verify_binding(&card, binding, &number, &rec.a_day, &rec.b_day, ROLE_B) {
            return ReceiveOutcome::dropped(DropReason::BadBinding);
        }
        if card.key == self.own_contact.public_key() {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if self.blocked_contacts.contains(&card.key.node_id()) {
            return ReceiveOutcome::dropped(DropReason::Blocked);
        }
        if self.device_count(now_secs) >= MAX_DEVICE_STEPS_PER_MINUTE {
            return ReceiveOutcome::dropped(DropReason::DeviceRateLimited);
        }
        if self.promised_count() >= MAX_UNSAVED_AGREED {
            return ReceiveOutcome::dropped(DropReason::Full);
        }
        let Some(signer) = day_identity(identities, &rec.my_day) else {
            return ReceiveOutcome::dropped(DropReason::MissingDayIdentity);
        };
        let Ok(done) = self.card_wire(STEP_DONE, &rec, signer, now_secs) else {
            return ReceiveOutcome::dropped(DropReason::MissingDayIdentity);
        };
        self.records[idx].peer_card = Some(card.clone());
        self.records[idx].phase = Phase::Completed;
        self.records[idx].step_wire = Some(done.clone());
        self.accept_stamp(now_secs);
        ReceiveOutcome::accepted(vec![
            AskAction::Send(done),
            AskAction::Completed {
                peer_day,
                peer_card: card,
            },
        ])
    }

    fn receive_done(
        &mut self,
        now_secs: u64,
        wire: &AskWire,
        my_day: PublicKey,
        number: [u8; REQUEST_NUMBER_BYTES],
        card: ContactCard,
        binding: &[u8; 64],
    ) -> ReceiveOutcome {
        let peer_day = wire.author();
        let Some(idx) = self.find_by_number(&number, &peer_day, &my_day) else {
            return ReceiveOutcome::dropped(DropReason::NoMatchingRecord);
        };
        let rec = self.records[idx].clone();
        if rec.my_is_a || rec.b_day != my_day || rec.a_day != peer_day {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if rec.phase == Phase::Completed {
            return ReceiveOutcome::dropped(DropReason::Duplicate);
        }
        if rec.phase != Phase::AnsweredYes {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if !verify_binding(&card, binding, &number, &rec.a_day, &rec.b_day, ROLE_A) {
            return ReceiveOutcome::dropped(DropReason::BadBinding);
        }
        if card.key == self.own_contact.public_key() {
            return ReceiveOutcome::dropped(DropReason::WrongStep);
        }
        if self.device_count(now_secs) >= MAX_DEVICE_STEPS_PER_MINUTE {
            return ReceiveOutcome::dropped(DropReason::DeviceRateLimited);
        }
        self.records[idx].peer_card = Some(card.clone());
        self.records[idx].phase = Phase::Completed;
        // B resends nothing after this: its Yes bytes are dropped here.
        self.records[idx].step_wire = None;
        self.accept_stamp(now_secs);
        ReceiveOutcome::accepted(vec![AskAction::Completed {
            peer_day,
            peer_card: card,
        }])
    }

    /// Prune what has ended at `now_secs`. There are no timed repeats: every step is
    /// sealed once, its bytes stay in its record (see `stored_step_wire`), and have/want
    /// spreading resends those same bytes for the request's 6 hours.
    pub fn tick(&mut self, now_secs: u64) {
        self.prune(now_secs);
    }

    /// The sealed-once step bytes kept for this pair of day keys (my `my_day`, their
    /// `peer_day`), if this phone has made that step. Spreading resends exactly these
    /// bytes, including after a restart.
    pub fn stored_step_wire(&self, my_day: &PublicKey, peer_day: &PublicKey) -> Option<&[u8]> {
        self.records
            .iter()
            .filter(|rec| {
                &rec.peer_day == peer_day && &rec.my_day == my_day && rec.step_wire.is_some()
            })
            .max_by_key(|rec| (rec.sent_secs, rec.created_secs))
            .and_then(|rec| rec.step_wire.as_deref())
    }

    /// My day keys that open records still need at `now_secs` (design D3): every active
    /// request's own day key. Give these to the day-key manager
    /// (`set_needed_day_keys`) so it keeps them past their retention deadline.
    pub fn needed_day_keys(&self, now_secs: u64) -> Vec<PublicKey> {
        let mut keys = Vec::new();
        for rec in &self.records {
            // An agreed, unsaved row needs its day key only inside the lifetime:
            // after that its card and step bytes are already stored in the record.
            let still_needed = (rec.phase.is_active()
                || (rec.phase == Phase::Completed && !rec.contact_saved))
                && now_secs < rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS);
            if still_needed && !keys.contains(&rec.my_day) {
                keys.push(rec.my_day);
            }
        }
        keys
    }

    /// Where this pair of day keys stands at `now_secs`, if anything is remembered.
    pub fn status_for(
        &self,
        my_day: &PublicKey,
        peer_day: &PublicKey,
        now_secs: u64,
    ) -> Option<RequestStatus> {
        let rec = self
            .records
            .iter()
            .filter(|rec| &rec.peer_day == peer_day && &rec.my_day == my_day)
            .max_by_key(|rec| (rec.sent_secs, rec.created_secs))?;
        let expired = (rec.phase.is_active() || rec.phase == Phase::Declined)
            && now_secs >= rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS);
        Some(match (rec.phase, expired) {
            (Phase::OutgoingPending, false) => RequestStatus::OutgoingPending {
                peer_day: rec.peer_day,
                peer_name: rec.peer_name.clone(),
                also_asked: rec.also_asked,
            },
            (Phase::OutgoingPending, true) => RequestStatus::NoAnswer {
                peer_day: rec.peer_day,
            },
            (Phase::IncomingPending, false) => RequestStatus::IncomingPending {
                peer_day: rec.peer_day,
                peer_name: rec.peer_name.clone(),
            },
            (Phase::AnsweredYes, false) => RequestStatus::AnsweredYes {
                peer_day: rec.peer_day,
                peer_name: rec.peer_name.clone(),
            },
            (Phase::Expired, _) if rec.my_is_a => RequestStatus::NoAnswer {
                peer_day: rec.peer_day,
            },
            (Phase::Completed, _) => RequestStatus::Completed {
                peer_day: rec.peer_day,
                peer_card: rec.peer_card.clone(),
            },
            (Phase::Declined, false) => RequestStatus::Declined {
                peer_day: rec.peer_day,
            },
            _ => RequestStatus::Expired {
                peer_day: rec.peer_day,
            },
        })
    }

    /// Incoming requests still waiting for an answer at `now_secs`, oldest first.
    pub fn pending_incoming(&self, now_secs: u64) -> Vec<(PublicKey, String)> {
        self.records
            .iter()
            .filter(|rec| {
                rec.phase == Phase::IncomingPending
                    && now_secs < rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS)
            })
            .map(|rec| (rec.peer_day, rec.peer_name.clone()))
            .collect()
    }

    /// Every remembered row at `now_secs`, for the node contract
    /// (`docs/ask-to-chat-contract.md`): one stable row id per request, the states of
    /// that contract, and the peer card until the node confirms it saved it. A row
    /// whose 6 hours are over reads as ended here even before `tick` prunes it.
    /// `peer_day_ended` lists peer day keys the caller knows have ended (their day
    /// key expired), which marks an unanswered outgoing row as `day_ended`.
    pub fn rows(&self, now_secs: u64, peer_day_ended: &[PublicKey]) -> Vec<AskRow> {
        self.records
            .iter()
            .map(|rec| {
                let ended = now_secs >= rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS);
                let state = match (rec.phase, ended) {
                    (Phase::OutgoingPending, false) => RowState::Asked,
                    (Phase::OutgoingPending, true) => RowState::NoAnswer,
                    (Phase::Expired, _) if rec.my_is_a => RowState::NoAnswer,
                    (Phase::IncomingPending, false) => RowState::Waiting,
                    (Phase::AnsweredYes, false) => RowState::YesSent,
                    (Phase::Completed, _) => RowState::Agreed,
                    (Phase::Declined, false) => RowState::NotNow,
                    _ => RowState::Expired,
                };
                AskRow {
                    row_id: rec.row_id,
                    direction: if rec.my_is_a {
                        RowDirection::Out
                    } else {
                        RowDirection::In
                    },
                    peer_day: rec.peer_day,
                    my_day: rec.my_day,
                    name: rec.peer_name.clone(),
                    asked_at_secs: rec.sent_secs,
                    expires_at_secs: rec.sent_secs.saturating_add(REQUEST_LIFETIME_SECS),
                    state,
                    peer_card: rec.peer_card.clone(),
                    contact_saved: rec.contact_saved,
                    day_ended: state == RowState::NoAnswer
                        && peer_day_ended.contains(&rec.peer_day),
                    also_asked: rec.also_asked,
                }
            })
            .collect()
    }

    /// The node saved this row's contact card: forget the card here. The row stays
    /// listed as agreed with `contact_saved: true` until it is dismissed or forgotten.
    pub fn confirm_card_saved(
        &mut self,
        now_secs: u64,
        row_id: &[u8; REQUEST_NUMBER_BYTES],
    ) -> Result<(), AskError> {
        self.prune(now_secs);
        let idx = self.find_row(row_id).ok_or(AskError::NoSuchRow)?;
        if self.records[idx].phase != Phase::Completed {
            return Err(AskError::WrongState);
        }
        self.records[idx].contact_saved = true;
        self.records[idx].peer_card = None;
        Ok(())
    }

    /// Forget a row the node no longer shows (contract `nearby_ask_dismiss`).
    pub fn dismiss(
        &mut self,
        now_secs: u64,
        row_id: &[u8; REQUEST_NUMBER_BYTES],
    ) -> Result<(), AskError> {
        self.prune(now_secs);
        let idx = self.find_row(row_id).ok_or(AskError::NoSuchRow)?;
        // A live row (any active phase inside its 6 hours) must finish, be answered
        // or be declined first, and an agreed card must be saved first:
        // dismissing either would lose it without a word.
        if self.records[idx].phase.is_active()
            || (self.records[idx].phase == Phase::Completed && !self.records[idx].contact_saved)
        {
            return Err(AskError::WrongState);
        }
        self.records.remove(idx);
        Ok(())
    }
}

/// Which side of a row this phone is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowDirection {
    Out,
    In,
}

/// The contract states of `docs/ask-to-chat-contract.md` (part F texts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// Outgoing, step 1 sent, no step 2 yet.
    Asked,
    /// Incoming, waiting for this phone's answer.
    Waiting,
    /// This phone said yes; its step 2 bytes are resent by spreading until step 3.
    YesSent,
    /// Both cards exchanged.
    Agreed,
    /// This phone said not now (kept listed until the request would have ended).
    NotNow,
    /// Outgoing and 6 hours passed with no answer (`day_ended` says whether their
    /// day key ended first).
    NoAnswer,
    /// Incoming or yes-sent and 6 hours passed before agreement.
    Expired,
}

/// One row for the node contract: stable `row_id` (random, given in at creation, not
/// derived from the keys), both day keys, the peer's displayed name, times in seconds,
/// and the peer card until the node confirms saving it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskRow {
    pub row_id: [u8; REQUEST_NUMBER_BYTES],
    pub direction: RowDirection,
    pub peer_day: PublicKey,
    pub my_day: PublicKey,
    pub name: String,
    pub asked_at_secs: u64,
    pub expires_at_secs: u64,
    pub state: RowState,
    pub peer_card: Option<ContactCard>,
    pub contact_saved: bool,
    pub day_ended: bool,
    pub also_asked: bool,
}

// ---- Carrier limiter (for the node, design D2) -------------------------------------------
// A device that only carries class-2 steps cannot open them, so it cannot tell step 1
// from a repeat. What it can enforce, from the sender day key outside the seal, is a
// per-author and per-device budget for class-2 items. The stricter step-1 limits are
// enforced by the two endpoints in `AskState`.

/// Class-2 steps one author day key may pass here per hour, sustained.
pub const CARRIER_AUTHOR_PER_HOUR: u64 = 20;
/// Burst an author day key may pass at once.
pub const CARRIER_AUTHOR_BURST: u64 = 10;
/// Class-2 steps this device passes per minute, apart from the channel.
pub const CARRIER_DEVICE_PER_MINUTE: u64 = 10;
/// Author budgets remembered at once; the least recently seen author is dropped past it
/// (and starts again with a fresh burst, as a new neighbour key would in spreading).
pub const CARRIER_MAX_AUTHORS: usize = 256;

/// Exact integer token bucket in seconds, as in spread's buckets.
#[derive(Clone, Copy)]
struct CarrierBucket {
    units: u64,
    at_secs: u64,
}

impl CarrierBucket {
    fn new_full(now_secs: u64, burst: u64, token_units: u64) -> Self {
        Self {
            units: burst.saturating_mul(token_units),
            at_secs: now_secs,
        }
    }

    fn refill(&mut self, now_secs: u64, units_per_sec: u64, burst: u64, token_units: u64) {
        if now_secs < self.at_secs {
            // The clock went back: rebase to now with nothing elapsed, instead of
            // holding refill hostage until time passes the old stamp again.
            self.at_secs = now_secs;
            return;
        }
        let elapsed = now_secs - self.at_secs;
        self.at_secs = now_secs;
        let cap = burst.saturating_mul(token_units);
        self.units = self
            .units
            .saturating_add(elapsed.saturating_mul(units_per_sec))
            .min(cap);
    }

    fn available(
        &mut self,
        now_secs: u64,
        units_per_sec: u64,
        burst: u64,
        token_units: u64,
    ) -> u64 {
        self.refill(now_secs, units_per_sec, burst, token_units);
        self.units / token_units
    }

    fn take_one(&mut self, token_units: u64) -> bool {
        if self.units >= token_units {
            self.units -= token_units;
            true
        } else {
            false
        }
    }
}

struct AuthorBudget {
    key: PublicKey,
    bucket: CarrierBucket,
    last_seen_secs: u64,
}

/// Pure carrier-side budget for class-2 steps (design D2): at most
/// [`CARRIER_AUTHOR_PER_HOUR`] steps per author day key per hour with a burst of
/// [`CARRIER_AUTHOR_BURST`], at most [`CARRIER_DEVICE_PER_MINUTE`] a minute for the
/// device, and authors whose channel message this phone has seen today go first — half
/// of the device's minute places are reserved for them. Memory is bounded
/// by [`CARRIER_MAX_AUTHORS`] author budgets. Refused steps take nothing.
pub struct CarrierLimiter {
    authors: Vec<AuthorBudget>,
    device: CarrierBucket,
    started_at_secs: u64,
}

impl CarrierLimiter {
    pub fn new(now_secs: u64) -> Self {
        Self {
            authors: Vec::new(),
            // Device bucket: 10 tokens, 1 token = 60 units, +10 units a second (10 a minute).
            device: CarrierBucket::new_full(now_secs, CARRIER_DEVICE_PER_MINUTE, 60),
            started_at_secs: now_secs,
        }
    }

    /// How many author budgets are remembered (for tests and status).
    pub fn tracked_authors(&self) -> usize {
        self.authors.len()
    }

    /// May a class-2 step from `author` pass at `now_secs`? `seen_today` says this phone
    /// holds or has seen a channel message from that day key today.
    pub fn allow(&mut self, now_secs: u64, author: &PublicKey, seen_today: bool) -> bool {
        let now_secs = now_secs.max(self.started_at_secs);
        if !self.authors.iter().any(|entry| &entry.key == author) {
            if self.authors.len() >= CARRIER_MAX_AUTHORS
                && let Some(at) = self
                    .authors
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| entry.last_seen_secs)
                    .map(|(at, _)| at)
            {
                self.authors.remove(at);
            }
            self.authors.push(AuthorBudget {
                key: *author,
                // Author bucket: burst 10, 1 token = 3600 units, +20 units a second.
                bucket: CarrierBucket::new_full(now_secs, CARRIER_AUTHOR_BURST, 3600),
                last_seen_secs: now_secs,
            });
        }
        let entry = self
            .authors
            .iter_mut()
            .find(|entry| &entry.key == author)
            .expect("budget just ensured");
        entry.last_seen_secs = now_secs;
        let author_tokens = entry.bucket.available(
            now_secs,
            CARRIER_AUTHOR_PER_HOUR,
            CARRIER_AUTHOR_BURST,
            3600,
        );
        let device_tokens = self.device.available(
            now_secs,
            CARRIER_DEVICE_PER_MINUTE,
            CARRIER_DEVICE_PER_MINUTE,
            60,
        );
        if author_tokens == 0 || device_tokens == 0 {
            return false;
        }
        // Half of the device's minute places are reserved for authors seen today:
        // an unseen author may use only a device bucket with more than half left.
        if !seen_today && device_tokens <= CARRIER_DEVICE_PER_MINUTE / 2 {
            return false;
        }
        entry.bucket.take_one(3600);
        self.device.take_one(60);
        true
    }
}

// ---- Saving across a restart -------------------------------------------------------------
// Plain bytes, sized up front where keys are written; the caller stores them sealed at
// rest (as the day keys are) and nowhere else. The contact identity itself is never in
// here: it already has its own file.

fn put_u16(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(&(value as u16).to_be_bytes());
}

fn put_key(out: &mut Vec<u8>, key: &PublicKey) {
    out.extend_from_slice(&key.to_bytes());
}

fn put_flag(out: &mut Vec<u8>, flag: bool) {
    out.push(u8::from(flag));
}

impl AskState {
    pub fn export(&self) -> Vec<u8> {
        let card_name = self.own_card.name.as_deref().unwrap_or("");
        let mut out = Vec::with_capacity(
            3 + card_name.len()
                + self.blocked.len() * 64
                + self.seen_today.len() * 112
                + (self.own_stamps.len() + self.received_stamps.len()) * 72
                + self.device_stamps.len() * 8
                + self.declined_digests.len() * 24
                + self.records.len() * 437,
        );
        out.push(STATE_VERSION);
        put_flag(&mut out, self.enabled);
        out.push(card_name.len() as u8);
        out.extend_from_slice(card_name.as_bytes());
        put_u16(&mut out, self.blocked.len());
        for key in &self.blocked {
            put_key(&mut out, key);
        }
        put_u16(&mut out, self.seen_today.len());
        for (author, until, name) in &self.seen_today {
            put_key(&mut out, author);
            out.extend_from_slice(&until.to_be_bytes());
            out.push(name.len() as u8);
            out.extend_from_slice(name.as_bytes());
        }
        for stamps in [&self.own_stamps, &self.received_stamps] {
            put_u16(&mut out, stamps.len());
            for (author, secs) in stamps {
                put_key(&mut out, author);
                out.extend_from_slice(&secs.to_be_bytes());
            }
        }
        put_u16(&mut out, self.device_stamps.len());
        for secs in &self.device_stamps {
            out.extend_from_slice(&secs.to_be_bytes());
        }
        put_u16(&mut out, self.declined_digests.len());
        for (digest, until) in &self.declined_digests {
            out.extend_from_slice(digest);
            out.extend_from_slice(&until.to_be_bytes());
        }
        put_u16(&mut out, self.records.len());
        for rec in &self.records {
            out.extend_from_slice(&rec.row_id);
            put_flag(&mut out, rec.contact_saved);
            out.extend_from_slice(&rec.number);
            put_key(&mut out, &rec.peer_day);
            put_key(&mut out, &rec.my_day);
            put_key(&mut out, &rec.a_day);
            put_key(&mut out, &rec.b_day);
            put_flag(&mut out, rec.my_is_a);
            out.push(rec.phase.to_byte());
            out.extend_from_slice(&rec.sent_secs.to_be_bytes());
            out.extend_from_slice(&rec.created_secs.to_be_bytes());
            match &rec.step_wire {
                None => put_flag(&mut out, false),
                Some(wire) => {
                    put_flag(&mut out, true);
                    out.extend_from_slice(&(wire.len() as u16).to_be_bytes());
                    out.extend_from_slice(wire);
                }
            }
            match &rec.ask_digest {
                None => put_flag(&mut out, false),
                Some(digest) => {
                    put_flag(&mut out, true);
                    out.extend_from_slice(digest);
                }
            }
            put_flag(&mut out, rec.also_asked);
            out.push(rec.peer_name.len() as u8);
            out.extend_from_slice(rec.peer_name.as_bytes());
            match &rec.peer_card {
                None => put_flag(&mut out, false),
                Some(card) => {
                    put_flag(&mut out, true);
                    put_key(&mut out, &card.key);
                    let name = card.name.as_deref().unwrap_or("");
                    out.push(name.len() as u8);
                    out.extend_from_slice(name.as_bytes());
                }
            }
        }
        out
    }

    /// Read back what [`Self::export`] wrote. Strict: unknown version, bad lengths, counts
    /// over the caps, invalid keys, names or cards, and trailing bytes are all refused.
    pub fn restore(
        saved: &[u8],
        own_contact: Identity,
        rng: Box<dyn Random>,
    ) -> Result<Self, AskError> {
        fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], AskError> {
            let (head, tail) = rest.split_at_checked(n).ok_or(AskError::InvalidState)?;
            *rest = tail;
            Ok(head)
        }
        fn number<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], AskError> {
            take(rest, N)?
                .try_into()
                .map_err(|_| AskError::InvalidState)
        }
        fn flag(rest: &mut &[u8]) -> Result<bool, AskError> {
            match number::<1>(rest)? {
                [0] => Ok(false),
                [1] => Ok(true),
                _ => Err(AskError::InvalidState),
            }
        }
        fn count(rest: &mut &[u8], cap: usize) -> Result<usize, AskError> {
            let value = usize::from(u16::from_be_bytes(number(rest)?));
            if value > cap {
                return Err(AskError::InvalidState);
            }
            Ok(value)
        }
        fn key(rest: &mut &[u8]) -> Result<PublicKey, AskError> {
            let bytes = number::<64>(rest)?;
            PublicKey::from_bytes(&bytes).map_err(|_| AskError::InvalidState)
        }
        fn secs(rest: &mut &[u8]) -> Result<u64, AskError> {
            Ok(u64::from_be_bytes(number(rest)?))
        }
        fn short_text(rest: &mut &[u8], max: usize) -> Result<String, AskError> {
            let len = usize::from(number::<1>(rest)?[0]);
            if len > max {
                return Err(AskError::InvalidState);
            }
            std::str::from_utf8(take(rest, len)?)
                .map(|s| s.to_owned())
                .map_err(|_| AskError::InvalidState)
        }

        let rest = &mut &saved[..];
        if number::<1>(rest)? != [STATE_VERSION] {
            return Err(AskError::InvalidState);
        }
        let enabled = flag(rest)?;
        let card_name = short_text(rest, 32)?;
        let own_card_name = if card_name.is_empty() {
            None
        } else {
            Some(card_name)
        };
        let mut state = Self::new(own_contact, own_card_name, rng)?;
        state.enabled = enabled;
        // Blocks are capped at `MAX_BLOCKED`, so every export restores.
        for _ in 0..count(rest, MAX_BLOCKED)? {
            state.blocked.push(key(rest)?);
        }
        for _ in 0..count(rest, MAX_SEEN_REMEMBERED)? {
            let author = key(rest)?;
            let until = secs(rest)?;
            let name = short_text(rest, 40)?;
            if !name.is_empty() {
                validate_name(&name).map_err(|_| AskError::InvalidState)?;
            }
            state.seen_today.push((author, until, name));
        }
        for stamps in [&mut state.own_stamps, &mut state.received_stamps] {
            for _ in 0..count(rest, MAX_WINDOW_STAMPS)? {
                let author = key(rest)?;
                let t = secs(rest)?;
                stamps.push((author, t));
            }
        }
        for _ in 0..count(rest, MAX_WINDOW_STAMPS)? {
            state.device_stamps.push(secs(rest)?);
        }
        for _ in 0..count(rest, MAX_DECLINED_DIGESTS)? {
            let digest = number::<16>(rest)?;
            let until = secs(rest)?;
            state.declined_digests.push((digest, until));
        }
        for _ in 0..count(rest, MAX_RECORDS)? {
            let row_id = number::<REQUEST_NUMBER_BYTES>(rest)?;
            if row_id == [0; REQUEST_NUMBER_BYTES]
                || state.records.iter().any(|rec| rec.row_id == row_id)
            {
                return Err(AskError::InvalidState);
            }
            let contact_saved = flag(rest)?;
            let num = number::<REQUEST_NUMBER_BYTES>(rest)?;
            check_number(&num).map_err(|_| AskError::InvalidState)?;
            let peer_day = key(rest)?;
            let my_day = key(rest)?;
            let a_day = key(rest)?;
            let b_day = key(rest)?;
            let my_is_a = flag(rest)?;
            let phase = Phase::from_byte(number::<1>(rest)?[0])?;
            let sent_secs = secs(rest)?;
            let created_secs = secs(rest)?;
            let step_wire = if flag(rest)? {
                let len = usize::from(u16::from_be_bytes(number(rest)?));
                if len != WIRE_BYTES {
                    return Err(AskError::InvalidState);
                }
                Some(take(rest, len)?.to_vec())
            } else {
                None
            };
            let ask_digest = if flag(rest)? {
                Some(number::<16>(rest)?)
            } else {
                None
            };
            let also_asked = flag(rest)?;
            let peer_name = short_text(rest, 40)?;
            if !peer_name.is_empty() {
                validate_name(&peer_name).map_err(|_| AskError::InvalidState)?;
            }
            let peer_card = if flag(rest)? {
                let card_key = key(rest)?;
                let name = short_text(rest, 32)?;
                Some(
                    ContactCard::new(card_key, if name.is_empty() { None } else { Some(name) })
                        .map_err(|_| AskError::InvalidState)?,
                )
            } else {
                None
            };
            if contact_saved && phase != Phase::Completed {
                return Err(AskError::InvalidState);
            }
            if phase == Phase::Completed {
                if peer_card.is_none() && !contact_saved {
                    return Err(AskError::InvalidState);
                }
            } else if peer_card.is_some() {
                return Err(AskError::InvalidState);
            }
            // Kept step bytes are exactly the ones still needed until the 6 hours end:
            // the ask while outgoing, the Yes while waiting for Done, and the one Done
            // of a completed ask. Everything else (incoming, declined, expired, and a
            // completed answerer, whose Yes is spent) keeps none.
            let wire_ok = match (phase, my_is_a) {
                (Phase::OutgoingPending, true) => step_wire.is_some(),
                (Phase::AnsweredYes, false) => step_wire.is_some(),
                (Phase::Completed, true) => step_wire.is_some(),
                _ => step_wire.is_none(),
            };
            if !wire_ok {
                return Err(AskError::InvalidState);
            }
            // Rows created from a received step-1 wire carry its digest (kept through
            // answering, declining and expiry); purely outgoing rows carry none.
            if matches!(
                phase,
                Phase::IncomingPending | Phase::Declined | Phase::AnsweredYes
            ) && ask_digest.is_none()
            {
                return Err(AskError::InvalidState);
            }
            state.records.push(Record {
                row_id,
                contact_saved,
                number: num,
                peer_day,
                my_day,
                a_day,
                b_day,
                my_is_a,
                phase,
                sent_secs,
                created_secs,
                step_wire,
                peer_name,
                peer_card,
                ask_digest,
                also_asked,
            });
        }
        if !rest.is_empty() {
            return Err(AskError::InvalidState);
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nearby::DayIdentityManager;
    use crate::spread::SpreadFrame;

    const T0: u64 = 1_766_600_000;
    const UNTIL: u64 = T0 + 86_400;

    struct Counter(u32);
    impl Random for Counter {
        fn fill(&mut self, buf: &mut [u8]) {
            for byte in buf {
                self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *byte = (self.0 >> 24) as u8;
            }
        }
    }

    fn ident(seed: [u8; 32]) -> Identity {
        Identity::from_seed(seed).unwrap()
    }

    fn seed(fill: u8) -> [u8; 32] {
        [fill; 32]
    }

    fn make_state(contact_seed: [u8; 32], card_name: &str, rng_seed: u8) -> AskState {
        AskState::new(
            ident(contact_seed),
            Some(card_name.to_owned()),
            Box::new(Counter(u32::from(rng_seed))),
        )
        .unwrap()
    }

    fn ids(day: &Identity) -> [(PublicKey, &Identity); 1] {
        [(day.public_key(), day)]
    }

    fn waiting_row_id(state: &AskState, now: u64) -> [u8; REQUEST_NUMBER_BYTES] {
        state
            .rows(now, &[])
            .iter()
            .find(|row| row.state == RowState::Waiting)
            .unwrap()
            .row_id
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    fn num(tag: u16) -> [u8; REQUEST_NUMBER_BYTES] {
        let mut number = [0_u8; REQUEST_NUMBER_BYTES];
        number[0] = tag as u8;
        number[1] = (tag >> 8) as u8;
        number[15] = 0xff;
        number
    }

    fn craft_ask_wire(
        sender_day: &Identity,
        receiver_day: PublicKey,
        sent: u32,
        number: [u8; REQUEST_NUMBER_BYTES],
    ) -> Vec<u8> {
        let inner = Inner::Ask { number };
        AskWire::seal_and_sign(sender_day, receiver_day, sent, &inner)
            .unwrap()
            .wire_bytes()
            .to_vec()
    }

    #[allow(clippy::too_many_arguments)]
    fn craft_card_wire(
        step: u8,
        signer_contact: &Identity,
        signer_day: &Identity,
        receiver_day: PublicKey,
        sent: u32,
        number: [u8; REQUEST_NUMBER_BYTES],
        a_day: &PublicKey,
        b_day: &PublicKey,
        card: ContactCard,
    ) -> Vec<u8> {
        let inner = build_card_inner(step, signer_contact, card, number, a_day, b_day).unwrap();
        AskWire::seal_and_sign(signer_day, receiver_day, sent, &inner)
            .unwrap()
            .wire_bytes()
            .to_vec()
    }

    /// Drives a full exchange (Ask, Yes, Done all delivered) and returns both states,
    /// the three wires and the keys the observer test searches for.
    struct Exchange {
        a_state: AskState,
        b_state: AskState,
        a_contact_key: PublicKey,
        b_contact_key: PublicKey,
        a_day_key: PublicKey,
        b_day_key: PublicKey,
        ask: Vec<u8>,
        yes: Vec<u8>,
        done: Vec<u8>,
        number: [u8; REQUEST_NUMBER_BYTES],
    }

    fn run_exchange() -> Exchange {
        let a_contact = ident(seed(0xa1));
        let b_contact = ident(seed(0xb1));
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let number = num(7);
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), number)
            .unwrap();
        let at_b = b_state.receive(T0 + 10, &ask, &ids(&b_day));
        assert_eq!(at_b.dropped, None);
        let yes = b_state
            .answer_yes(T0 + 20, &ids(&b_day), a_day.public_key())
            .unwrap();
        let at_a = a_state.receive(T0 + 30, &yes, &ids(&a_day));
        assert_eq!(at_a.dropped, None);
        let done = match &at_a.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("expected Done send, got {other:?}"),
        };
        let at_b2 = b_state.receive(T0 + 40, &done, &ids(&b_day));
        assert_eq!(at_b2.dropped, None);
        Exchange {
            a_state,
            b_state,
            a_contact_key: a_contact.public_key(),
            b_contact_key: b_contact.public_key(),
            a_day_key: a_day.public_key(),
            b_day_key: b_day.public_key(),
            ask,
            yes,
            done,
            number,
        }
    }

    #[test]
    fn matches_python_reference_vectors() {
        // Values from scripts/nearby_ask_reference.py (stdlib only, no installs).
        let a_contact = ident(bytes32_range());
        let b_contact = ident(seed(0x11));
        let a_day = ident(seed(0x22));
        let b_day = ident(seed(0xa5));
        assert_eq!(
            a_day.public_key().to_string(),
            "34ccb62d497c118bd4c3f4ccaabec8f4ba71f5d7752a4175889e33a525010e3cd7421f58ab3206b061d48d1480c22e1a7495a9b5f5b540d46edcbc0ebaf9becb"
        );
        assert_eq!(
            b_day.public_key().to_string(),
            "4ac6fbd9e67d68b018cc27d3239fae9b334320569a75ab52a5329f35590cf44fb4d86f53f5a00410043bb138f768c9e491a866d2b676695b1b4ac7582ed1030c"
        );
        assert!(a_day.public_key() < b_day.public_key());
        let number: [u8; 16] = core::array::from_fn(|i| i as u8);
        let card_a = ContactCard::new(a_contact.public_key(), Some("Dev".to_owned())).unwrap();
        let card_b = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let inner_ask = Inner::Ask { number };
        let inner_yes = build_card_inner(
            STEP_YES,
            &b_contact,
            card_b.clone(),
            number,
            &a_day.public_key(),
            &b_day.public_key(),
        )
        .unwrap();
        let inner_done = build_card_inner(
            STEP_DONE,
            &a_contact,
            card_a.clone(),
            number,
            &a_day.public_key(),
            &b_day.public_key(),
        )
        .unwrap();
        let sha = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
        assert_eq!(
            sha(&*inner_ask.to_padded().unwrap()),
            "e083956fd52088e652c878a36ae2cde5df7fefc96b42f677d6bfd151bd7cf61d"
        );
        assert_eq!(
            sha(&*inner_yes.to_padded().unwrap()),
            "a8063a3e540018144753371a595b1f5fd0257f52f788ffb8e8313d0ed62dcf21"
        );
        assert_eq!(
            sha(&*inner_done.to_padded().unwrap()),
            "f5655ecdcc4cc234f13c33049c0dd1049f78729688b8ade1bd8501b0c0f09750"
        );
        let Inner::Card { binding: by, .. } = &inner_yes else {
            panic!("yes shape")
        };
        let Inner::Card { binding: bd, .. } = &inner_done else {
            panic!("done shape")
        };
        assert_eq!(
            hex::encode(by),
            "2f28c12e526346f089b6c10cef8a2396af9913350d409b31b010d58797fcba24794775756c0deb68bba919a22dd78309f3ea26dd856cb782470697b9c2e85903"
        );
        assert_eq!(
            hex::encode(bd),
            "3abfa68d735f965103cf82274c674af189a3937bbaf1933cbc051b3fdb798986479bd9af40fd831457ad596efc80a4b622aca065056e3bc1d44d609eba358b0f"
        );
        // Outer signature for the Python fixed sealed part.
        let sealed: Vec<u8> = (0..SEALED_BYTES).map(|i| (i % 251) as u8).collect();
        let wire = AskWire::sign_outer(&a_day, 1_766_600_000, &sealed).unwrap();
        assert_eq!(wire.wire_bytes().len(), WIRE_BYTES);
        assert_eq!(
            hex::encode(wire.wire_bytes()),
            concat!(
                "0134ccb62d497c118bd4c3f4ccaabec8f4ba71f5d7752a4175889e33a525010e3cd7421f58ab3206b061d48d1480c22e1a7495a9b5f5b540d46edcbc0ebaf9becb694c2d400230",
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fa",
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fa",
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f30313233343536373839",
                "9dd2edc7e16c28a019cd43057f7ddc820be6f596c5cd1a547a467d2833c396e36a75bffbdbe6fab230363f9516e9116fd0b7f7d52a333fcc05388d905ed95806",
            )
        );
        assert_eq!(wire.id().to_string(), "1d78c1578f60b9dda1d617ae6082384b");
        assert_eq!(wire.author_tag().to_string(), "282d083b");
        assert_eq!(AskWire::decode_verified(wire.wire_bytes()).unwrap(), wire);
        assert_eq!(ask_id_from_wire(wire.wire_bytes()), Some(wire.id()));
        fn bytes32_range() -> [u8; 32] {
            core::array::from_fn(|i| i as u8)
        }
    }

    #[test]
    fn observer_learns_only_what_d1_table_says() {
        let ex = run_exchange();
        // (wire, sender day, receiver day) per step, from the D1 table.
        let steps = [
            (&ex.ask, ex.a_day_key, ex.b_day_key),
            (&ex.yes, ex.b_day_key, ex.a_day_key),
            (&ex.done, ex.a_day_key, ex.b_day_key),
        ];
        let mut lengths = Vec::new();
        for (wire, sender, receiver) in &steps {
            lengths.push(wire.len());
            // Same size and shape: fixed length, sender day key outside at the same place.
            assert_eq!(wire.len(), WIRE_BYTES);
            assert_eq!(wire[0], VERSION);
            assert!(contains(wire, &sender.to_bytes()));
            assert_eq!(
                &wire[1..65],
                &sender.to_bytes(),
                "sender day identity is the outside field"
            );
            // What D1 says nobody else learns: not in the raw bytes, not in their hex.
            let hexed = hex::encode(wire);
            for needle in [
                receiver.to_bytes().to_vec(),
                ex.a_contact_key.to_bytes().to_vec(),
                ex.b_contact_key.to_bytes().to_vec(),
                b"Kite".to_vec(),
                b"Juniper".to_vec(),
                b"Dev".to_vec(),
                b"Mica".to_vec(),
                ex.number.to_vec(),
            ] {
                assert!(
                    !contains(wire, &needle),
                    "step leaks {}",
                    hex::encode(&needle[..needle.len().min(8)])
                );
            }
            for needle in [
                receiver.to_string(),
                ex.a_contact_key.to_string(),
                ex.b_contact_key.to_string(),
            ] {
                assert!(!hexed.contains(&needle), "step leaks a key in hex");
            }
            // And the three steps decode to the same outer shape.
            let decoded = AskWire::decode_verified(wire).unwrap();
            assert_eq!(decoded.author(), *sender);
            assert_eq!(decoded.sealed_bytes().len(), SEALED_BYTES);
            assert_eq!(ask_id_from_wire(wire), Some(decoded.id()));
        }
        assert!(lengths.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn every_outer_byte_changed_once_fails() {
        let ex = run_exchange();
        for wire in [&ex.ask, &ex.yes, &ex.done] {
            for i in 0..wire.len() {
                let mut mutated = wire.clone();
                mutated[i] ^= 0x01;
                assert!(
                    AskWire::decode_verified(&mutated).is_err(),
                    "byte {i} change was accepted"
                );
            }
            // Signature alone changed: id unchanged, decode still refuses.
            let mut mutated = wire.clone();
            let last = mutated.len() - 1;
            mutated[last] ^= 0x80;
            assert_eq!(
                ask_id_from_wire(&mutated),
                ask_id_from_wire(wire),
                "id ignores the signature"
            );
        }
    }

    #[test]
    fn every_inner_field_changed_once_fails() {
        let number = num(9);
        let ask = Inner::Ask { number };
        let mut padded = ask.to_padded().unwrap();
        assert_eq!(parse_inner(&*padded).unwrap(), ask);
        // Padding byte, name length and step byte refuse to parse. A changed request
        // number still parses (it is opaque), but then it matches no waiting request.
        for (at, xor) in [(100usize, 1u8), (17, 0xff), (0, 0xff)] {
            let mut mutated = *padded;
            mutated[at] ^= xor;
            assert!(parse_inner(&mutated).is_err(), "inner byte {at}");
        }
        let mut mutated = *padded;
        mutated[3] ^= 1;
        let changed = parse_inner(&mutated).unwrap();
        assert_ne!(*changed.number(), number);
        // Zero request number.
        padded[1] = 0;
        for byte in &mut padded[2..17] {
            *byte = 0;
        }
        assert!(parse_inner(&*padded).is_err());
        // Card inner: binding, key and card-name changes break verification.
        let b_contact = ident(seed(0xb1));
        let a_day = ident(seed(0xa2)).public_key();
        let b_day = ident(seed(0xb2)).public_key();
        let card = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let yes =
            build_card_inner(STEP_YES, &b_contact, card.clone(), number, &a_day, &b_day).unwrap();
        let Inner::Card {
            binding,
            card: yes_card,
            ..
        } = &yes
        else {
            panic!("yes shape")
        };
        assert!(verify_binding(
            yes_card, binding, &number, &a_day, &b_day, ROLE_B
        ));
        let mut bad_binding = *binding;
        bad_binding[10] ^= 1;
        assert!(!verify_binding(
            yes_card,
            &bad_binding,
            &number,
            &a_day,
            &b_day,
            ROLE_B
        ));
        // Wrong role, swapped day keys, other number, other card: all fail.
        assert!(!verify_binding(
            yes_card, binding, &number, &a_day, &b_day, ROLE_A
        ));
        assert!(!verify_binding(
            yes_card, binding, &number, &b_day, &a_day, ROLE_B
        ));
        assert!(!verify_binding(
            yes_card,
            binding,
            &num(8),
            &a_day,
            &b_day,
            ROLE_B
        ));
        let other_card =
            ContactCard::new(ident(seed(0xc1)).public_key(), Some("Mica".to_owned())).unwrap();
        assert!(!verify_binding(
            &other_card,
            binding,
            &number,
            &a_day,
            &b_day,
            ROLE_B
        ));
        // Inner-level mutations of the card step: the step byte refuses to parse, and
        // a changed key or a changed card name breaks the binding (the whole card is
        // signed now), if the mutated bytes parse at all.
        let padded = yes.to_padded().unwrap();
        let mut mutated = *padded;
        mutated[0] ^= 0xff;
        assert!(parse_inner(&mutated).is_err());
        let mut mutated = *padded;
        mutated[20] ^= 1;
        if let Ok(changed) = parse_inner(&mutated) {
            let Inner::Card {
                card: changed_card,
                binding: changed_binding,
                ..
            } = &changed
            else {
                panic!("card shape");
            };
            assert!(!verify_binding(
                changed_card,
                changed_binding,
                &number,
                &a_day,
                &b_day,
                ROLE_B
            ));
        }
        let mut mutated = *padded;
        mutated[82] ^= 0xff;
        if let Ok(changed) = parse_inner(&mutated) {
            let Inner::Card {
                card: changed_card,
                binding: changed_binding,
                ..
            } = &changed
            else {
                panic!("card shape");
            };
            assert_ne!(changed_card.name.as_deref(), Some("Mica"));
            assert!(!verify_binding(
                changed_card,
                changed_binding,
                &number,
                &a_day,
                &b_day,
                ROLE_B
            ));
        }
    }

    #[test]
    fn full_exchange_saves_both_cards() {
        let ex = run_exchange();
        assert!(matches!(
            ex.a_state.status_for(&ex.a_day_key, &ex.b_day_key, T0 + 50),
            Some(RequestStatus::Completed { peer_card: Some(card), .. }) if card == ContactCard::new(ex.b_contact_key, Some("Mica".to_owned())).unwrap()
        ));
        assert!(matches!(
            ex.b_state.status_for(&ex.b_day_key, &ex.a_day_key, T0 + 50),
            Some(RequestStatus::Completed { peer_card: Some(card), .. }) if card == ContactCard::new(ex.a_contact_key, Some("Dev".to_owned())).unwrap()
        ));
        // The safety code both phones show is the same.
        assert_eq!(
            crate::verification_code(&ex.a_contact_key, &ex.b_contact_key).unwrap(),
            crate::verification_code(&ex.b_contact_key, &ex.a_contact_key).unwrap()
        );
    }

    #[test]
    fn not_now_sends_nothing_and_replay_bytes_stay_dead_new_ask_shows() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(3))
            .unwrap();
        let inb = b_state.receive(T0 + 5, &ask, &ids(&b_day));
        assert!(matches!(
            &inb.actions[..],
            [AskAction::IncomingRequest { peer_name, .. }] if peer_name == "Kite"
        ));
        let row_id = waiting_row_id(&b_state, T0 + 6);
        b_state.answer_not_now(T0 + 6, &row_id).unwrap();
        assert!(b_state.pending_incoming(T0 + 6).is_empty());
        assert_eq!(
            b_state.rows(T0 + 6, &[])[0].state,
            RowState::NotNow,
            "the row stays listed as declined"
        );
        assert_eq!(
            b_state.answer_not_now(T0 + 7, &row_id),
            Err(AskError::WrongState)
        );
        // The very same bytes, brought again by a carrier, stay dead via the
        // declined digest: dropped silently and not counted against the sender.
        let replay = b_state.receive(T0 + 8, &ask, &ids(&b_day));
        assert_eq!(replay.dropped, Some(DropReason::DeclinedReplay));
        assert!(replay.actions.is_empty());
        assert!(b_state.pending_incoming(T0 + 8).is_empty());
        // A NEW ask from the same person still shows, and the digest survives a restart.
        let ask2 = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 9) as u32, num(4));
        let shown = b_state.receive(T0 + 9, &ask2, &ids(&b_day));
        assert!(matches!(
            &shown.actions[..],
            [AskAction::IncomingRequest { .. }]
        ));
        let row2 = waiting_row_id(&b_state, T0 + 10);
        b_state.answer_not_now(T0 + 10, &row2).unwrap();
        let mut restored =
            AskState::restore(&b_state.export(), ident(seed(0xb1)), Box::new(Counter(6))).unwrap();
        assert_eq!(
            restored.receive(T0 + 11, &ask, &ids(&b_day)).dropped,
            Some(DropReason::DeclinedReplay),
            "the digest survives a restart"
        );
        // A sees only silence: pending, then "No answer" after 6 hours.
        assert!(matches!(
            a_state.status_for(&a_day.public_key(), &b_day.public_key(), T0 + 100),
            Some(RequestStatus::OutgoingPending { .. })
        ));
        assert_eq!(
            a_state.status_for(
                &a_day.public_key(),
                &b_day.public_key(),
                T0 + REQUEST_LIFETIME_SECS
            ),
            Some(RequestStatus::NoAnswer {
                peer_day: b_day.public_key()
            })
        );
    }

    #[test]
    fn replay_duplicate_and_repeat_yes_until_done() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(4))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        // Same Ask again: duplicate, no second incoming line.
        assert_eq!(
            b_state.receive(T0 + 2, &ask, &ids(&b_day)).dropped,
            Some(DropReason::Duplicate)
        );
        assert_eq!(b_state.pending_incoming(T0 + 2).len(), 1);
        let yes = b_state
            .answer_yes(T0 + 3, &ids(&b_day), a_day.public_key())
            .unwrap();
        let at_a = a_state.receive(T0 + 4, &yes, &ids(&a_day));
        let done = match &at_a.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        // Done is "lost": spreading resends B's same Yes bytes (there are no timed
        // repeats), and A resends its one Done, byte for byte.
        b_state.tick(T0 + 32);
        let yes2 = b_state
            .stored_step_wire(&b_day.public_key(), &a_day.public_key())
            .unwrap()
            .to_vec();
        assert_eq!(yes2, yes);
        let at_a2 = a_state.receive(T0 + 65, &yes2, &ids(&a_day));
        assert_eq!(at_a2.dropped, None);
        assert_eq!(at_a2.actions.len(), 1, "repeated Yes only re-sends Done");
        let done2 = match &at_a2.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(done2, done, "exactly one Done per request number");
        // B completes on the resent Done; the first Done arriving late is a duplicate.
        assert_eq!(b_state.receive(T0 + 66, &done2, &ids(&b_day)).dropped, None);
        assert_eq!(
            b_state.receive(T0 + 67, &done, &ids(&b_day)).dropped,
            Some(DropReason::Duplicate)
        );
        b_state.tick(T0 + 200);
    }

    #[test]
    fn reflection_and_wrong_steps_fail() {
        let ex = run_exchange();
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        // B's Yes reflected back to B: sealed to A, so B cannot even open it.
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        assert_eq!(
            b_state.receive(T0 + 30, &ex.yes, &ids(&b_day)).dropped,
            Some(DropReason::NotForMe)
        );
        // A's Done reflected back to A: sealed to B.
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        assert_eq!(
            a_state.receive(T0 + 40, &ex.done, &ids(&a_day)).dropped,
            Some(DropReason::NotForMe)
        );
        // A Done step sent straight to A (wrong step for the asker) is refused.
        let a_contact = ident(seed(0xa1));
        let b_contact = ident(seed(0xb1));
        let card_a = ContactCard::new(a_contact.public_key(), Some("Dev".to_owned())).unwrap();
        // A Done-shaped step arriving at the asker (sealed to her, outer author B):
        // the wrong step for her role, refused even though it opens and verifies.
        let fake_done = craft_card_wire(
            STEP_DONE,
            &a_contact,
            &b_day,
            a_day.public_key(),
            (T0 + 10) as u32,
            ex.number,
            &ex.a_day_key,
            &ex.b_day_key,
            card_a,
        );
        let mut asker = make_state(seed(0xa1), "Dev", 3);
        asker
            .note_seen_today(ex.b_day_key, UNTIL, "Juniper")
            .unwrap();
        asker
            .begin_ask_with_number(T0, &a_day, ex.b_day_key, ex.number)
            .unwrap();
        assert_eq!(
            asker.receive(T0 + 11, &fake_done, &ids(&a_day)).dropped,
            Some(DropReason::WrongStep)
        );
        // A Yes with no matching request is refused.
        let card_b = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let orphan_yes = craft_card_wire(
            STEP_YES,
            &b_contact,
            &b_day,
            a_day.public_key(),
            (T0 + 12) as u32,
            num(99),
            &ex.a_day_key,
            &ex.b_day_key,
            card_b,
        );
        let mut nobody = make_state(seed(0xa1), "Dev", 3);
        assert_eq!(
            nobody.receive(T0 + 13, &orphan_yes, &ids(&a_day)).dropped,
            Some(DropReason::NoMatchingRecord)
        );
    }

    #[test]
    fn swapped_card_and_wrong_role_fail() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let b_contact = ident(seed(0xb1));
        let c_contact = ident(seed(0xc1));
        let number = num(11);
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), number)
            .unwrap();
        let card_b = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let card_c = ContactCard::new(c_contact.public_key(), Some("Mica".to_owned())).unwrap();
        // B hands over C's card but signs the binding as B (for B's own key): the binding
        // does not cover the card in the step, so A refuses it.
        let binding_for_b = sign_binding(
            &b_contact,
            &number,
            &a_day.public_key(),
            &b_day.public_key(),
            ROLE_B,
            &card_b,
        )
        .unwrap();
        let inner = Inner::Card {
            step: STEP_YES,
            number,
            card: card_c.clone(),
            binding: binding_for_b,
        };
        let swapped = AskWire::seal_and_sign(&b_day, a_day.public_key(), (T0 + 5) as u32, &inner)
            .unwrap()
            .wire_bytes()
            .to_vec();
        assert_eq!(
            a_state.receive(T0 + 6, &swapped, &ids(&a_day)).dropped,
            Some(DropReason::BadBinding)
        );
        // Binding made with the wrong role, and with the day keys swapped, both fail.
        {
            let role = ROLE_A;
            let binding = sign_binding(
                &b_contact,
                &number,
                &a_day.public_key(),
                &b_day.public_key(),
                role,
                &card_b,
            )
            .unwrap();
            let inner = Inner::Card {
                step: STEP_YES,
                number,
                card: card_b.clone(),
                binding,
            };
            let wire = AskWire::seal_and_sign(&b_day, a_day.public_key(), (T0 + 7) as u32, &inner)
                .unwrap()
                .wire_bytes()
                .to_vec();
            assert_eq!(
                a_state.receive(T0 + 8, &wire, &ids(&a_day)).dropped,
                Some(DropReason::BadBinding)
            );
        }
        let binding = sign_binding(
            &b_contact,
            &number,
            &b_day.public_key(),
            &a_day.public_key(),
            ROLE_B,
            &card_b,
        )
        .unwrap();
        let inner = Inner::Card {
            step: STEP_YES,
            number,
            card: card_b,
            binding,
        };
        let wire = AskWire::seal_and_sign(&b_day, a_day.public_key(), (T0 + 9) as u32, &inner)
            .unwrap()
            .wire_bytes()
            .to_vec();
        assert_eq!(
            a_state.receive(T0 + 10, &wire, &ids(&a_day)).dropped,
            Some(DropReason::BadBinding)
        );
        // Nothing completed and the request is still waiting.
        assert!(matches!(
            a_state.status_for(&a_day.public_key(), &b_day.public_key(), T0 + 11),
            Some(RequestStatus::OutgoingPending { .. })
        ));
    }

    #[test]
    fn both_ask_at_once_smaller_day_key_is_a() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask_a = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(21))
            .unwrap();
        let ask_b = b_state
            .begin_ask_with_number(T0, &b_day, a_day.public_key(), num(22))
            .unwrap();
        let at_b = b_state.receive(T0 + 5, &ask_a, &ids(&b_day));
        let at_a = a_state.receive(T0 + 5, &ask_b, &ids(&a_day));
        // Exactly one side auto-answers the canonical ask; the other notes a duplicate.
        let (smaller_state_is_a, yes_wire) = match (&at_a, &at_b) {
            (out_a, out_b) if out_a.dropped == Some(DropReason::Duplicate) => {
                assert!(matches!(&out_b.actions[..], [AskAction::Send(_)]));
                (
                    true,
                    match &out_b.actions[0] {
                        AskAction::Send(w) => w.clone(),
                        other => panic!("{other:?}"),
                    },
                )
            }
            (out_a, out_b) if out_b.dropped == Some(DropReason::Duplicate) => {
                assert!(matches!(&out_a.actions[..], [AskAction::Send(_)]));
                (
                    false,
                    match &out_a.actions[0] {
                        AskAction::Send(w) => w.clone(),
                        other => panic!("{other:?}"),
                    },
                )
            }
            other => panic!("unexpected simultaneous outcomes: {other:?}"),
        };
        assert_eq!(smaller_state_is_a, a_day.public_key() < b_day.public_key());
        // The canonical number is A's ask number, whoever A is.
        let a_number = if smaller_state_is_a { num(21) } else { num(22) };
        let yes_wire_obj = AskWire::decode_verified(&yes_wire).unwrap();
        let opened = if smaller_state_is_a {
            yes_wire_obj.open_with(&a_day).unwrap()
        } else {
            yes_wire_obj.open_with(&b_day).unwrap()
        };
        assert_eq!(*opened.number(), a_number);
        // Route the Yes to the smaller day key's phone (A), the Done back to B.
        let at_yes = if smaller_state_is_a {
            a_state.receive(T0 + 6, &yes_wire, &ids(&a_day))
        } else {
            b_state.receive(T0 + 6, &yes_wire, &ids(&b_day))
        };
        let done_wire = match &at_yes.actions[0] {
            AskAction::Send(w) => w.clone(),
            other => panic!("{other:?}"),
        };
        assert!(matches!(&at_yes.actions[1], AskAction::Completed { .. }));
        let at_done = if smaller_state_is_a {
            b_state.receive(T0 + 7, &done_wire, &ids(&b_day))
        } else {
            a_state.receive(T0 + 7, &done_wire, &ids(&a_day))
        };
        assert!(matches!(
            &at_done.actions[..],
            [AskAction::Completed { .. }]
        ));
        assert!(matches!(
            a_state.status_for(&a_day.public_key(), &b_day.public_key(), T0 + 8),
            Some(RequestStatus::Completed { .. })
        ));
        assert!(matches!(
            b_state.status_for(&b_day.public_key(), &a_day.public_key(), T0 + 8),
            Some(RequestStatus::Completed { .. })
        ));
    }

    #[test]
    fn day_change_at_4am_request_at_0350_answered_at_0800() {
        // 03:50 local (offset 0), so the day key ends at 04:00 ten minutes later.
        let t0350 = 20_447 * 86_400 + 3 * 3600 + 50 * 60;
        let t0800 = t0350 + 4 * 3600 + 10 * 60;
        let boundary = t0350 + 600;
        let a_day_old = ident(seed(0xa2));
        let a_day_new = ident(seed(0xa3));
        let b_day = ident(seed(0xb2));
        let mut a_mgr = DayIdentityManager::new();
        a_mgr.accept_rules(1);
        a_mgr
            .ensure_key_with(t0350, |_| 0, || Ok(ident(seed(0xa2))))
            .unwrap();
        assert_eq!(
            a_mgr.current_public_key(t0350),
            Some(a_day_old.public_key())
        );
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), boundary, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day_old.public_key(), boundary, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(t0350, &a_day_old, b_day.public_key(), num(31))
            .unwrap();
        assert!(a_mgr.mark_used(&a_day_old.public_key(), t0350));
        assert_eq!(
            b_state.receive(t0350 + 60, &ask, &ids(&b_day)).dropped,
            None
        );
        let yes = b_state
            .answer_yes(t0350 + 120, &ids(&b_day), a_day_old.public_key())
            .unwrap();
        // 04:00 passes: A signs the next channel message with a new key; the old secret
        // is kept because this request still uses it (D3).
        a_mgr
            .ensure_key_with(t0350 + 3600, |_| 0, || Ok(ident(seed(0xa3))))
            .unwrap();
        assert_eq!(
            a_mgr.current_public_key(t0350 + 3600),
            Some(a_day_new.public_key())
        );
        assert!(a_mgr.is_own_author(&a_day_old.public_key()));
        // 08:00: A's Yes, sealed to the old key, still opens with the retained keys.
        let retained = a_mgr.retained_identities();
        assert_eq!(retained.len(), 2);
        let at_a = a_state.receive(t0800, &yes, &retained);
        assert_eq!(at_a.dropped, None);
        let done = match &at_a.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        // Done is signed with the exchange's A day key, not the new day's.
        assert_eq!(
            AskWire::decode_verified(&done).unwrap().author(),
            a_day_old.public_key()
        );
        assert!(a_mgr.mark_used(&a_day_old.public_key(), t0800));
        assert_eq!(b_state.receive(t0800, &done, &ids(&b_day)).dropped, None);
        assert!(matches!(
            a_state.status_for(&a_day_old.public_key(), &b_day.public_key(), t0800),
            Some(RequestStatus::Completed { .. })
        ));
        assert!(matches!(
            b_state.status_for(&b_day.public_key(), &a_day_old.public_key(), t0800),
            Some(RequestStatus::Completed { .. })
        ));
    }

    #[test]
    fn sender_five_an_hour_outgoing_and_incoming() {
        let a_day = ident(seed(0xa2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let peers: Vec<PublicKey> = (0..6_u8)
            .map(|i| ident(seed(0xd0 + i)).public_key())
            .collect();
        for peer in &peers {
            a_state.note_seen_today(*peer, UNTIL, "Juniper").unwrap();
        }
        for (i, peer) in peers.iter().enumerate() {
            let made =
                a_state.begin_ask_with_number(T0 + i as u64, &a_day, *peer, num(40 + i as u16));
            if i < 5 {
                assert!(made.is_ok(), "ask {i}");
            } else {
                assert_eq!(made, Err(AskError::SenderRateLimited));
            }
        }
        // After the hour, the window has room again.
        assert!(
            a_state
                .begin_ask_with_number(T0 + 3601, &a_day, peers[5], num(46))
                .is_ok()
        );
        // Incoming side: the receiver enforces the same 5 an hour per sender day key
        // on accepted asks (tested in full in the receiver-limit test below).
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        for i in 0..6_u8 {
            let my_day = ident(seed(0xe0 + i));
            let wire = craft_ask_wire(
                &a_day,
                my_day.public_key(),
                (T0 + 10) as u32,
                num(50 + u16::from(i)),
            );
            let out = b_state.receive(T0 + 10, &wire, &ids(&my_day));
            if i < 5 {
                assert_eq!(out.dropped, None, "incoming {i}");
            } else {
                assert_eq!(out.dropped, Some(DropReason::SenderRateLimited));
            }
        }
    }

    #[test]
    fn at_most_ten_waiting_and_ten_a_minute() {
        let b_day = ident(seed(0xb2));
        // Waiting cap: the 11th incoming request is dropped.
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        let mut wires = Vec::new();
        for i in 0..11_u8 {
            let peer_day = ident(seed(0x60 + i));
            b_state
                .note_seen_today(peer_day.public_key(), UNTIL, "Juniper")
                .unwrap();
            wires.push(craft_ask_wire(
                &peer_day,
                b_day.public_key(),
                T0 as u32,
                num(60 + u16::from(i)),
            ));
        }
        for (i, wire) in wires.iter().enumerate() {
            let out = b_state.receive(T0, wire, &ids(&b_day));
            // Spacing reuses the same second, so the device limit also applies after
            // ten accepts; either way the 11th never waits.
            if i < 10 {
                assert_eq!(out.dropped, None, "waiting {i}");
            } else {
                assert!(
                    matches!(
                        out.dropped,
                        Some(DropReason::WaitingFull | DropReason::DeviceRateLimited)
                    ),
                    "{out:?}"
                );
            }
        }
        assert_eq!(b_state.pending_incoming(T0).len(), 10);
        // Device limit apart from the waiting cap: accept-and-decline ten inside a
        // minute, then the eleventh in that minute is refused; a minute later it is not.
        let mut b2 = make_state(seed(0xb1), "Mica", 5);
        for i in 0..11_u8 {
            let peer_day = ident(seed(0x70 + i));
            b2.note_seen_today(peer_day.public_key(), UNTIL, "Juniper")
                .unwrap();
            let wire = craft_ask_wire(
                &peer_day,
                b_day.public_key(),
                T0 as u32,
                num(70 + u16::from(i)),
            );
            let out = b2.receive(T0 + 5, &wire, &ids(&b_day));
            if i < 10 {
                assert_eq!(out.dropped, None, "device {i}");
                b2.answer_not_now(T0 + 6, &waiting_row_id(&b2, T0 + 6))
                    .unwrap();
            } else {
                assert_eq!(out.dropped, Some(DropReason::DeviceRateLimited));
                let later = b2.receive(T0 + 66, &wire, &ids(&b_day));
                assert_eq!(later.dropped, None);
            }
        }
    }

    #[test]
    fn switch_off_and_block_drop_everything() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(81))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        // Switch off: the waiting request is dropped and new asks in both directions stop.
        b_state.set_asks_enabled(false, T0 + 2);
        assert!(b_state.pending_incoming(T0 + 2).is_empty());
        assert_eq!(
            b_state.answer_yes(T0 + 3, &ids(&b_day), a_day.public_key()),
            Err(AskError::SwitchOff)
        );
        b_state.set_asks_enabled(true, T0 + 4);
        let again = b_state.receive(T0 + 5, &ask, &ids(&b_day));
        assert!(
            matches!(&again.actions[..], [AskAction::IncomingRequest { .. }]),
            "the switch leaves no trace: a fresh ask shows again"
        );
        // Clear that waiting row out of the way before the block part.
        let row_id = waiting_row_id(&b_state, T0 + 5);
        b_state.answer_not_now(T0 + 5, &row_id).unwrap();
        // Block: a waiting request from a blocked day key is dropped at once, later
        // steps from it are refused, and this phone cannot ask it either.
        let ask2 = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 6) as u32, num(82));
        assert_eq!(b_state.receive(T0 + 6, &ask2, &ids(&b_day)).dropped, None);
        b_state.block(a_day.public_key(), T0 + 7).unwrap();
        assert!(b_state.pending_incoming(T0 + 7).is_empty());
        let ask3 = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 8) as u32, num(83));
        assert_eq!(
            b_state.receive(T0 + 8, &ask3, &ids(&b_day)).dropped,
            Some(DropReason::Blocked)
        );
        assert_eq!(
            b_state.begin_ask_with_number(T0 + 9, &b_day, a_day.public_key(), num(84)),
            Err(AskError::Blocked)
        );
    }

    #[test]
    fn only_seen_today_can_ask_or_be_asked() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        let ask = craft_ask_wire(&a_day, b_day.public_key(), T0 as u32, num(91));
        assert_eq!(
            b_state.receive(T0, &ask, &ids(&b_day)).dropped,
            Some(DropReason::PeerNotSeenToday)
        );
        // Seen, but only until a moment already past: still refused.
        b_state
            .note_seen_today(a_day.public_key(), T0, "Kite")
            .unwrap();
        assert_eq!(
            b_state.receive(T0, &ask, &ids(&b_day)).dropped,
            Some(DropReason::PeerNotSeenToday)
        );
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        assert_eq!(b_state.receive(T0, &ask, &ids(&b_day)).dropped, None);
        // Outgoing side needs the same note.
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        assert_eq!(
            a_state.begin_ask_with_number(T0, &a_day, b_day.public_key(), num(92)),
            Err(AskError::PeerNotSeenToday)
        );
    }

    #[test]
    fn expiry_future_and_hostile_lengths() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL + 100_000, "Kite")
            .unwrap();
        let ask = craft_ask_wire(&a_day, b_day.public_key(), T0 as u32, num(95));
        // Expired signed time, and too far in the future.
        assert_eq!(
            b_state
                .receive(T0 + REQUEST_LIFETIME_SECS, &ask, &ids(&b_day))
                .dropped,
            Some(DropReason::Expired)
        );
        let future = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 601) as u32, num(96));
        assert_eq!(
            b_state.receive(T0, &future, &ids(&b_day)).dropped,
            Some(DropReason::Future)
        );
        // Hostile outer lengths: every truncation refuses, longer refuses.
        for len in 0..ask.len() {
            assert!(AskWire::decode_verified(&ask[..len]).is_err(), "len {len}");
            assert_eq!(ask_id_from_wire(&ask[..len]), None);
        }
        let mut longer = ask.clone();
        longer.push(0);
        assert_eq!(AskWire::decode_verified(&longer), Err(AskError::TooLarge));
        // Version and sealed-length fields: exact errors before the signature check.
        let mut bad_version = ask.clone();
        bad_version[0] = 2;
        assert_eq!(
            AskWire::decode_verified(&bad_version),
            Err(AskError::UnsupportedVersion(2))
        );
        let mut bad_len = ask.clone();
        bad_len[70] = 0;
        assert_eq!(
            AskWire::decode_verified(&bad_len),
            Err(AskError::InvalidSealedLength)
        );
        assert_eq!(
            AskWire::sign_outer(&a_day, T0 as u32, &[0_u8; 10]),
            Err(AskError::InvalidSealedLength)
        );
        // Hostile inner lengths: refused by the parser, never a panic.
        let ask_inner = Inner::Ask { number: num(97) };
        let mut padded = ask_inner.to_padded().unwrap();
        padded[17] = 255;
        assert!(parse_inner(&*padded).is_err());
        assert!(parse_inner(&padded[..511]).is_err());
        let mut long = padded.to_vec();
        long.push(0);
        assert!(parse_inner(&long).is_err());
    }

    #[test]
    fn spread_class2_frames_carry_the_steps() {
        let ex = run_exchange();
        assert_eq!(SPREAD_CLASS, CLASS_ASK);
        const { assert!(WIRE_BYTES <= crate::spread::MAX_ITEM_PAYLOAD_BYTES) }
        let wire = AskWire::decode_verified(&ex.ask).unwrap();
        let entry = wire.have_entry(8, 12);
        assert_eq!(entry.id, wire.id());
        assert_eq!(entry.author_tag, wire.author_tag());
        let sender = crate::discovery::Code([3_u8; 16]);
        let have = SpreadFrame::Have {
            sender,
            class: CLASS_ASK,
            entries: vec![entry],
        };
        let want = SpreadFrame::Want {
            sender,
            class: CLASS_ASK,
            ids: vec![wire.id()],
        };
        let item = SpreadFrame::Item {
            sender,
            class: CLASS_ASK,
            hops_left: 8,
            age_secs: 12,
            bytes: ex.ask.clone(),
        };
        for frame in [have, want, item] {
            let encoded = frame.encode().unwrap();
            assert_eq!(SpreadFrame::decode(&encoded).unwrap(), frame);
        }
    }

    #[test]
    fn export_restore_roundtrip_and_hostile_saves() {
        let ex = run_exchange();
        let saved = ex.a_state.export();
        let restored = AskState::restore(&saved, ident(seed(0xa1)), Box::new(Counter(9))).unwrap();
        assert_eq!(restored.export(), saved);
        assert_eq!(
            restored.status_for(&ex.a_day_key, &ex.b_day_key, T0 + 50),
            ex.a_state.status_for(&ex.a_day_key, &ex.b_day_key, T0 + 50)
        );
        assert_eq!(
            *restored.own_card(),
            ContactCard::new(ex.a_contact_key, Some("Dev".to_owned())).unwrap()
        );
        assert!(restored.peer_seen_today(&ex.b_day_key, T0 + 50));
        // Every proper prefix and a trailing byte are refused.
        for len in 0..saved.len() {
            assert!(
                AskState::restore(&saved[..len], ident(seed(0xa1)), Box::new(Counter(9))).is_err(),
                "prefix {len}"
            );
        }
        let mut trailing = saved.clone();
        trailing.push(0);
        assert!(AskState::restore(&trailing, ident(seed(0xa1)), Box::new(Counter(9))).is_err());
        let mut bad_version = saved.clone();
        bad_version[0] = 9;
        assert!(AskState::restore(&bad_version, ident(seed(0xa1)), Box::new(Counter(9))).is_err());
        // Random damage to counts and flags must error or restore equal bytes, never panic:
        // flipping bytes in the record area changes keys, so only check no panic here by
        // restoring what parses and re-exporting it.
        for at in (0..saved.len()).step_by(37) {
            let mut damaged = saved.clone();
            damaged[at] ^= 0xff;
            if let Ok(state) = AskState::restore(&damaged, ident(seed(0xa1)), Box::new(Counter(9)))
            {
                let again = state.export();
                assert!(AskState::restore(&again, ident(seed(0xa1)), Box::new(Counter(9))).is_ok());
            }
        }
        // An exchange can continue after a restart on the answering side.
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a2 = make_state(seed(0xa1), "Dev", 3);
        let mut b2 = make_state(seed(0xb1), "Mica", 5);
        a2.note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b2.note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a2
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(101))
            .unwrap();
        assert_eq!(b2.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let saved_b = b2.export();
        let mut b_restored =
            AskState::restore(&saved_b, ident(seed(0xb1)), Box::new(Counter(4))).unwrap();
        let yes = b_restored
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        assert_eq!(a2.receive(T0 + 3, &yes, &ids(&a_day)).dropped, None);
    }

    // ---- Security-review fixes (28 Dec): tests written before the fixes -------------------

    #[test]
    fn yes_is_sealed_once_and_done_once_per_number() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(120))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let yes = b_state
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        // Six hours of ticks make no second Yes: the sealed-once bytes stay in the record,
        // and asking again returns those same bytes.
        for at in [T0 + 62, T0 + 600, T0 + 3600, T0 + 21_000] {
            b_state.tick(at);
        }
        assert_eq!(
            b_state.stored_step_wire(&b_day.public_key(), &a_day.public_key()),
            Some(yes.as_slice())
        );
        assert_eq!(
            b_state
                .answer_yes(T0 + 21_100, &ids(&b_day), a_day.public_key())
                .unwrap(),
            yes
        );
        // One Yes delivered 50 times (new sends and replays) makes exactly one Done.
        let mut dones = Vec::new();
        for i in 0..50_u64 {
            let out = a_state.receive(T0 + 10 + i, &yes, &ids(&a_day));
            assert_eq!(out.dropped, None, "delivery {i}");
            match &out.actions[0] {
                AskAction::Send(wire) => dones.push(wire.clone()),
                other => panic!("{other:?}"),
            }
        }
        assert!(dones.windows(2).all(|pair| pair[0] == pair[1]));
        // And after a restart the same Done bytes come back.
        let saved = a_state.export();
        let mut restored =
            AskState::restore(&saved, ident(seed(0xa1)), Box::new(Counter(9))).unwrap();
        let again = restored.receive(T0 + 100, &yes, &ids(&a_day));
        assert_eq!(again.actions[0], AskAction::Send(dones[0].clone()));
    }

    #[test]
    fn ask_step_carries_no_name() {
        // Step 1 is number + zeros only now: a name in the old place must not parse.
        let mut padded = [0_u8; INNER_BYTES];
        padded[0] = STEP_ASK;
        padded[1..17].copy_from_slice(&num(121));
        padded[17] = 4;
        padded[18..22].copy_from_slice(b"Kite");
        assert!(parse_inner(&padded).is_err());
    }

    #[test]
    fn begin_ask_answers_a_waiting_request() {
        // Both orders: whoever was asked first, tapping Ask on that person says yes.
        for asker_is_a in [true, false] {
            let a_day = ident(seed(0xa2));
            let b_day = ident(seed(0xb2));
            let mut a_state = make_state(seed(0xa1), "Dev", 3);
            let mut b_state = make_state(seed(0xb1), "Mica", 5);
            a_state
                .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
                .unwrap();
            b_state
                .note_seen_today(a_day.public_key(), UNTIL, "Kite")
                .unwrap();
            let (ask_wire, first_day, second_day) = if asker_is_a {
                (
                    a_state
                        .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(122))
                        .unwrap(),
                    &a_day,
                    &b_day,
                )
            } else {
                (
                    b_state
                        .begin_ask_with_number(T0, &b_day, a_day.public_key(), num(123))
                        .unwrap(),
                    &b_day,
                    &a_day,
                )
            };
            if asker_is_a {
                assert_eq!(
                    b_state.receive(T0 + 1, &ask_wire, &ids(second_day)).dropped,
                    None
                );
            } else {
                assert_eq!(
                    a_state.receive(T0 + 1, &ask_wire, &ids(second_day)).dropped,
                    None
                );
            }
            // The answerer taps Ask on the asker: this must act as the yes.
            let tapped = if asker_is_a {
                b_state.begin_ask_with_number(T0 + 2, &b_day, a_day.public_key(), num(124))
            } else {
                a_state.begin_ask_with_number(T0 + 2, &a_day, b_day.public_key(), num(125))
            }
            .unwrap();
            let opened = AskWire::decode_verified(&tapped)
                .unwrap()
                .open_with(first_day)
                .unwrap();
            assert_eq!(opened.step(), STEP_YES, "tapping Ask must say yes");
            let answerer_status = if asker_is_a {
                b_state.status_for(&second_day.public_key(), &first_day.public_key(), T0 + 3)
            } else {
                a_state.status_for(&second_day.public_key(), &first_day.public_key(), T0 + 3)
            };
            assert!(matches!(
                answerer_status,
                Some(RequestStatus::AnsweredYes { .. })
            ));
            // The asker completes on it.
            let out = if asker_is_a {
                a_state.receive(T0 + 4, &tapped, &ids(first_day))
            } else {
                b_state.receive(T0 + 4, &tapped, &ids(first_day))
            };
            assert_eq!(out.dropped, None);
            assert!(matches!(&out.actions[1], AskAction::Completed { .. }));
            let _ = second_day;
        }
    }

    #[test]
    fn binding_covers_the_card_name() {
        let b_contact = ident(seed(0xb1));
        let a_day = ident(seed(0xa2)).public_key();
        let b_day = ident(seed(0xb2)).public_key();
        let number = num(130);
        let card = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let yes = build_card_inner(STEP_YES, &b_contact, card, number, &a_day, &b_day).unwrap();
        let Inner::Card {
            binding,
            card: signed_card,
            ..
        } = &yes
        else {
            panic!("yes shape");
        };
        // Same key, different card name: the binding must not verify for this card.
        let renamed = ContactCard::new(b_contact.public_key(), Some("Other".to_owned())).unwrap();
        assert!(!verify_binding(
            &renamed, binding, &number, &a_day, &b_day, ROLE_B
        ));
        assert!(verify_binding(
            signed_card,
            binding,
            &number,
            &a_day,
            &b_day,
            ROLE_B
        ));
    }

    fn dummy_record(peer: PublicKey, my: PublicKey, phase: Phase, tag: u8) -> Record {
        Record {
            row_id: num(u16::from(tag)),
            contact_saved: false,
            number: num(u16::from(tag)),
            peer_day: peer,
            my_day: my,
            a_day: my,
            b_day: peer,
            my_is_a: true,
            phase,
            sent_secs: T0,
            created_secs: T0,
            step_wire: None,
            peer_name: "Juniper".to_owned(),
            peer_card: None,
            ask_digest: None,
            also_asked: false,
        }
    }

    #[test]
    fn full_lists_never_drop_blocks_open_or_own_requests() {
        let b_day = ident(seed(0xb2));
        let mut state = make_state(seed(0xa1), "Dev", 3);
        // Fill the record list with open outgoing asks of ours.
        for i in 0..MAX_RECORDS {
            let peer = ident(seed(1 + (i % 250) as u8)).public_key();
            state.records.push(dummy_record(
                peer,
                b_day.public_key(),
                Phase::OutgoingPending,
                (i % 250) as u8,
            ));
            // Unique numbers, so one record can be told from another in the assertions.
            state.records.last_mut().unwrap().number[..8]
                .copy_from_slice(&(i as u64).to_be_bytes());
        }
        let first_number = state.records[0].number;
        let pushed = state.push_record(dummy_record(
            b_day.public_key(),
            b_day.public_key(),
            Phase::OutgoingPending,
            200,
        ));
        assert!(
            !pushed,
            "full of open requests: the new one is refused, none dropped"
        );
        assert_eq!(state.records.len(), MAX_RECORDS);
        assert!(state.records.iter().any(|rec| rec.number == first_number));
        // With a tombstone present, the tombstone is the one that goes.
        state.records[5].phase = Phase::Completed;
        state.records[5].peer_card =
            Some(ContactCard::new(ident(seed(0xc1)).public_key(), None).unwrap());
        state.records[5].contact_saved = true;
        let tombstone_number = state.records[5].number;
        let pushed = state.push_record(dummy_record(
            b_day.public_key(),
            b_day.public_key(),
            Phase::OutgoingPending,
            201,
        ));
        assert!(pushed);
        assert!(
            !state
                .records
                .iter()
                .any(|rec| rec.number == tombstone_number)
        );
        assert!(state.records.iter().any(|rec| rec.number == first_number));
        // Blocks are never evicted either; at the cap a new block is refused clearly.
        let mut blocked_state = make_state(seed(0xa1), "Dev", 3);
        for i in 0..MAX_BLOCKED as u16 {
            let mut seed_bytes = [0x5a_u8; 32];
            seed_bytes[0] = (i >> 8) as u8;
            seed_bytes[1] = i as u8;
            blocked_state.blocked.push(ident(seed_bytes).public_key());
        }
        let first_block = blocked_state.blocked[0];
        let extra = ident(seed(0xee)).public_key();
        assert_eq!(blocked_state.block(extra, T0), Err(AskError::BlockListFull));
        assert!(blocked_state.is_blocked_day(&first_block));
        assert!(!blocked_state.is_blocked_day(&extra));
    }

    #[test]
    fn request_shows_last_channel_name_for_the_day_key() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        // The same day key under a new channel name: the last name noted is shown.
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite2")
            .unwrap();
        let ask = craft_ask_wire(&a_day, b_day.public_key(), T0 as u32, num(140));
        let out = b_state.receive(T0 + 1, &ask, &ids(&b_day));
        assert!(matches!(
            &out.actions[..],
            [AskAction::IncomingRequest { peer_name, .. }] if peer_name == "Kite2"
        ));
        assert_eq!(
            b_state.pending_incoming(T0 + 1),
            vec![(a_day.public_key(), "Kite2".to_owned())]
        );
    }

    #[test]
    fn carrier_limiter_bounds_and_seen_today_first() {
        let author = ident(seed(0xa2)).public_key();
        // Burst 10 for one author, sustained 20 an hour (one token again after 180 s).
        let mut lim = CarrierLimiter::new(T0);
        for _ in 0..10 {
            assert!(lim.allow(T0, &author, true));
        }
        assert!(!lim.allow(T0, &author, true));
        assert!(lim.allow(T0 + 180, &author, true));
        assert!(!lim.allow(T0 + 180, &author, true));
        // Device limit: 10 a minute across authors, then room again after a minute.
        let mut lim = CarrierLimiter::new(T0);
        for i in 0..10_u8 {
            let other = ident(seed(0x30 + i)).public_key();
            assert!(lim.allow(T0, &other, true), "author {i}");
        }
        let eleventh = ident(seed(0x3b)).public_key();
        assert!(!lim.allow(T0, &eleventh, true));
        assert!(lim.allow(T0 + 60, &eleventh, true));
        // Seen-today authors go first for the device's last place in the minute.
        let mut lim = CarrierLimiter::new(T0);
        for i in 0..9_u8 {
            let other = ident(seed(0x40 + i)).public_key();
            assert!(lim.allow(T0, &other, true));
        }
        let unseen = ident(seed(0x49)).public_key();
        assert!(
            !lim.allow(T0, &unseen, false),
            "unseen may not take the last place"
        );
        let seen = ident(seed(0x4a)).public_key();
        assert!(lim.allow(T0, &seen, true));
        assert!(!lim.allow(T0, &unseen, false));
        // Bounded memory: author budgets never pass the cap.
        let mut lim = CarrierLimiter::new(T0);
        for i in 0..300_u16 {
            let mut seed_bytes = [0x5a_u8; 32];
            seed_bytes[0] = (i >> 8) as u8;
            seed_bytes[1] = i as u8;
            let key = ident(seed_bytes).public_key();
            lim.allow(T0 + u64::from(i), &key, true);
        }
        assert!(lim.tracked_authors() <= CARRIER_MAX_AUTHORS);
    }

    #[test]
    fn needed_day_keys_keep_the_old_key_until_answered_at_0800() {
        // Last channel message at 01:00 (retention deadline 07:00), request received
        // 03:50, answered 08:00: the needed list, not the deadline, keeps the key.
        let t0030 = 20_447 * 86_400 + 30 * 60;
        let t0100 = t0030 + 1800;
        let t0350 = 20_447 * 86_400 + 3 * 3600 + 50 * 60;
        let t0800 = t0350 + 4 * 3600 + 10 * 60;
        let boundary = t0350 + 600;
        let a_day_old = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_mgr = DayIdentityManager::new();
        a_mgr.accept_rules(1);
        a_mgr
            .ensure_key_with(t0030, |_| 0, || Ok(ident(seed(0xa2))))
            .unwrap();
        assert!(a_mgr.mark_used(&a_day_old.public_key(), t0100));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), boundary, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day_old.public_key(), boundary, "Kite")
            .unwrap();
        let ask = b_state
            .begin_ask_with_number(t0350, &b_day, a_day_old.public_key(), num(150))
            .unwrap();
        let retained = a_mgr.retained_identities();
        assert_eq!(a_state.receive(t0350, &ask, &retained).dropped, None);
        let needed = a_state.needed_day_keys(t0350);
        assert_eq!(needed, vec![a_day_old.public_key()]);
        a_mgr.set_needed_day_keys(&needed);
        // The day turns over; at 08:00 the old key is past its deadline but still kept.
        a_mgr
            .ensure_key_with(t0350 + 3600, |_| 0, || Ok(ident(seed(0xa3))))
            .unwrap();
        a_mgr.prune(t0800);
        let retained = a_mgr.retained_identities();
        assert!(
            retained
                .iter()
                .any(|(key, _)| *key == a_day_old.public_key())
        );
        let yes = a_state
            .answer_yes(t0800, &retained, b_day.public_key())
            .unwrap();
        assert_eq!(
            AskWire::decode_verified(&yes).unwrap().author(),
            a_day_old.public_key()
        );
        let at_b = b_state.receive(t0800 + 10, &yes, &ids(&b_day));
        assert_eq!(at_b.dropped, None);
        let done = match &at_b.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(a_state.receive(t0800 + 20, &done, &retained).dropped, None);
        // The agreed row still needs its day key until the card is confirmed saved.
        assert_eq!(
            a_state.needed_day_keys(t0800 + 20),
            vec![a_day_old.public_key()]
        );
        let agreed_row = a_state.rows(t0800 + 20, &[])[0].row_id;
        a_state.confirm_card_saved(t0800 + 21, &agreed_row).unwrap();
        assert!(a_state.needed_day_keys(t0800 + 21).is_empty());
    }

    #[test]
    fn export_restore_every_phase_and_role() {
        // OutgoingPending (A), IncomingPending (B), AnsweredYes (B), Completed (A and B),
        // Expired outgoing (A) and expired AnsweredYes (B): every export must restore.
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let roundtrip = |state: &AskState, contact: [u8; 32]| {
            let saved = state.export();
            let back = AskState::restore(&saved, ident(contact), Box::new(Counter(7))).unwrap();
            assert_eq!(back.export(), saved);
        };
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(160))
            .unwrap();
        roundtrip(&a_state, seed(0xa1)); // A: OutgoingPending
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        roundtrip(&b_state, seed(0xb1)); // B: IncomingPending
        let yes = b_state
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        roundtrip(&b_state, seed(0xb1)); // B: AnsweredYes
        let at_a = a_state.receive(T0 + 3, &yes, &ids(&a_day));
        let done = match &at_a.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        roundtrip(&a_state, seed(0xa1)); // A: Completed
        assert_eq!(b_state.receive(T0 + 4, &done, &ids(&b_day)).dropped, None);
        roundtrip(&b_state, seed(0xb1)); // B: Completed
        // Expired on both sides.
        let mut a2 = make_state(seed(0xa1), "Dev", 3);
        let mut b2 = make_state(seed(0xb1), "Mica", 5);
        a2.note_seen_today(b_day.public_key(), UNTIL + 100_000, "Juniper")
            .unwrap();
        b2.note_seen_today(a_day.public_key(), UNTIL + 100_000, "Kite")
            .unwrap();
        let ask2 = a2
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(161))
            .unwrap();
        assert_eq!(b2.receive(T0 + 1, &ask2, &ids(&b_day)).dropped, None);
        let yes2 = b2
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        let _ = a2.receive(T0 + 3, &yes2, &ids(&a_day)); // done made, never delivered
        a2.tick(T0 + REQUEST_LIFETIME_SECS + 10);
        b2.tick(T0 + REQUEST_LIFETIME_SECS + 10);
        roundtrip(&a2, seed(0xa1)); // A: Completed then Expired
        roundtrip(&b2, seed(0xb1)); // B: AnsweredYes then Expired
    }

    #[test]
    fn new_asks_show_again_after_not_now_and_after_switch_cycle() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let mut shown = 0;
        for i in 0..8_u8 {
            let at = T0 + u64::from(i) * 900;
            let wire = craft_ask_wire(
                &a_day,
                b_day.public_key(),
                at as u32,
                num(170 + u16::from(i)),
            );
            let out = b_state.receive(at + 1, &wire, &ids(&b_day));
            if out
                .actions
                .iter()
                .any(|a| matches!(a, AskAction::IncomingRequest { .. }))
            {
                shown += 1;
                let row_id = waiting_row_id(&b_state, at + 2);
                b_state.answer_not_now(at + 2, &row_id).unwrap();
            }
        }
        assert_eq!(shown, 8, "every new ask after Not now must show");
        // Switch off and on must not change that either.
        b_state.set_asks_enabled(false, T0 + 6400);
        b_state.set_asks_enabled(true, T0 + 6401);
        let wire = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 6402) as u32, num(180));
        let out = b_state.receive(T0 + 6403, &wire, &ids(&b_day));
        assert!(matches!(
            &out.actions[..],
            [AskAction::IncomingRequest { .. }]
        ));
    }

    #[test]
    fn manager_restore_with_needed_keys_keeps_the_old_key() {
        // Channel message 01:00, request received 03:50, restart 07:30 (past the
        // 07:00 retention deadline), yes at 08:00.
        let t0030 = 20_447 * 86_400 + 30 * 60;
        let t0100 = t0030 + 1800;
        let t0350 = 20_447 * 86_400 + 3 * 3600 + 50 * 60;
        let t0730 = t0350 + 3 * 3600 + 40 * 60;
        let t0800 = t0350 + 4 * 3600 + 10 * 60;
        let boundary = t0350 + 600;
        let a_day_old = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_mgr = DayIdentityManager::new();
        a_mgr.accept_rules(1);
        a_mgr
            .ensure_key_with(t0030, |_| 0, || Ok(ident(seed(0xa2))))
            .unwrap();
        assert!(a_mgr.mark_used(&a_day_old.public_key(), t0100));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), boundary, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day_old.public_key(), boundary, "Kite")
            .unwrap();
        let ask = b_state
            .begin_ask_with_number(t0350, &b_day, a_day_old.public_key(), num(190))
            .unwrap();
        let retained = a_mgr.retained_identities();
        assert_eq!(a_state.receive(t0350, &ask, &retained).dropped, None);
        // Restart: ask state first, then the manager with the needed keys from it.
        let a_restored =
            AskState::restore(&a_state.export(), ident(seed(0xa1)), Box::new(Counter(4))).unwrap();
        let needed = a_restored.needed_day_keys(t0730);
        let mgr2 = DayIdentityManager::restore(&a_mgr.export(), Some(t0730), &needed).unwrap();
        let retained = mgr2.retained_identities();
        assert!(
            retained
                .iter()
                .any(|(key, _)| *key == a_day_old.public_key()),
            "the needed key survives the restart prune"
        );
        let mut a_restored = a_restored;
        let yes = a_restored
            .answer_yes(t0800, &retained, b_day.public_key())
            .unwrap();
        assert_eq!(
            AskWire::decode_verified(&yes).unwrap().author(),
            a_day_old.public_key()
        );
    }

    #[test]
    fn both_ask_all_orders_with_restart_and_lost_smaller_ask() {
        // Events: 0 = smaller key's ask reaches the other phone, 1 = larger key's ask
        // reaches the other phone, 2 = both states restart. All 6 orders, and the
        // smaller ask starts out lost (only the stored step-1 bytes can resend it).
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            // Parties are fixed phones: phone A (contact seed a1, day seed a2) and phone
            // B (contact seed b1, day seed b2); smaller/larger is whichever key is less.
            let day_a = ident(seed(0xa2));
            let day_b = ident(seed(0xb2));
            let mut a_state = make_state(seed(0xa1), "Dev", 11);
            let mut b_state = make_state(seed(0xb1), "Mica", 13);
            a_state
                .note_seen_today(day_b.public_key(), UNTIL, "Juniper")
                .unwrap();
            b_state
                .note_seen_today(day_a.public_key(), UNTIL, "Kite")
                .unwrap();
            a_state
                .begin_ask_with_number(T0, &day_a, day_b.public_key(), num(200))
                .unwrap();
            b_state
                .begin_ask_with_number(T0, &day_b, day_a.public_key(), num(201))
                .unwrap();
            let mut pool: Vec<Vec<u8>> = Vec::new();
            let mut now = T0 + 10;
            for event in order {
                now += 10;
                match event {
                    0 => {
                        // A's ask to B, from B's stored-step view: A's sealed-once bytes.
                        let wire = a_state
                            .stored_step_wire(&day_a.public_key(), &day_b.public_key())
                            .unwrap()
                            .to_vec();
                        let out = b_state.receive(now, &wire, &ids(&day_b));
                        for action in out.actions {
                            if let AskAction::Send(w) = action {
                                pool.push(w);
                            }
                        }
                    }
                    1 => {
                        let wire = b_state
                            .stored_step_wire(&day_b.public_key(), &day_a.public_key())
                            .unwrap()
                            .to_vec();
                        let out = a_state.receive(now, &wire, &ids(&day_a));
                        for action in out.actions {
                            if let AskAction::Send(w) = action {
                                pool.push(w);
                            }
                        }
                    }
                    _ => {
                        a_state = AskState::restore(
                            &a_state.export(),
                            ident(seed(0xa1)),
                            Box::new(Counter(21)),
                        )
                        .unwrap();
                        b_state = AskState::restore(
                            &b_state.export(),
                            ident(seed(0xb1)),
                            Box::new(Counter(23)),
                        )
                        .unwrap();
                    }
                }
            }
            // Route whatever was sent, both ways, until both sides are done.
            for _ in 0..6 {
                let pending = pool.clone();
                pool.clear();
                for wire in pending {
                    for (state, day) in [(&mut a_state, &day_a), (&mut b_state, &day_b)] {
                        let out = state.receive(now, &wire, &ids(day));
                        for action in out.actions {
                            if let AskAction::Send(w) = action {
                                pool.push(w);
                            }
                        }
                    }
                    now += 1;
                }
                if pool.is_empty() {
                    break;
                }
            }
            let a_done = matches!(
                a_state.status_for(&day_a.public_key(), &day_b.public_key(), now),
                Some(RequestStatus::Completed { .. })
            );
            let b_done = matches!(
                b_state.status_for(&day_b.public_key(), &day_a.public_key(), now),
                Some(RequestStatus::Completed { .. })
            );
            assert!(
                a_done && b_done,
                "order {order:?}: both sides must complete"
            );
            let a_card = a_state
                .rows(now, &[])
                .iter()
                .find(|row| row.state == RowState::Agreed)
                .and_then(|row| row.peer_card.clone())
                .unwrap();
            let b_card = b_state
                .rows(now, &[])
                .iter()
                .find(|row| row.state == RowState::Agreed)
                .and_then(|row| row.peer_card.clone())
                .unwrap();
            assert_eq!(a_card.key, ident(seed(0xb1)).public_key());
            assert_eq!(b_card.key, ident(seed(0xa1)).public_key());
        }
    }

    #[test]
    fn rows_offer_completed_until_saved_then_dismiss() {
        let ex = run_exchange();
        let mut a_state = ex.a_state;
        let rows = a_state.rows(T0 + 50, &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].direction, RowDirection::Out);
        assert_eq!(rows[0].state, RowState::Agreed);
        assert!(rows[0].peer_card.is_some());
        assert!(!rows[0].contact_saved);
        // Offered again on every listing until the node confirms.
        assert_eq!(a_state.rows(T0 + 51, &[]), rows);
        let row_id = rows[0].row_id;
        a_state.confirm_card_saved(T0 + 52, &row_id).unwrap();
        let rows = a_state.rows(T0 + 53, &[]);
        assert_eq!(rows[0].state, RowState::Agreed);
        assert!(rows[0].peer_card.is_none());
        assert!(rows[0].contact_saved);
        assert_eq!(
            a_state.confirm_card_saved(T0 + 54, &rows[0].row_id),
            Ok(()),
            "confirming again is harmless"
        );
        a_state.dismiss(T0 + 55, &row_id).unwrap();
        assert!(a_state.rows(T0 + 55, &[]).is_empty());
        assert_eq!(a_state.dismiss(T0 + 56, &row_id), Err(AskError::NoSuchRow));
        assert_eq!(
            a_state.confirm_card_saved(T0 + 56, &row_id),
            Err(AskError::NoSuchRow)
        );
    }

    #[test]
    fn rows_show_not_now_and_day_ended() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(210))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let row_id = waiting_row_id(&b_state, T0 + 2);
        b_state.answer_not_now(T0 + 2, &row_id).unwrap();
        let rows = b_state.rows(T0 + 3, &[]);
        assert_eq!(rows[0].state, RowState::NotNow);
        assert_eq!(rows[0].direction, RowDirection::In);
        // A: NoAnswer after 6 hours, and day_ended when their day key is known ended.
        let rows = a_state.rows(T0 + REQUEST_LIFETIME_SECS + 1, &[]);
        assert_eq!(rows[0].state, RowState::NoAnswer);
        assert!(!rows[0].day_ended);
        let rows = a_state.rows(T0 + REQUEST_LIFETIME_SECS + 1, &[b_day.public_key()]);
        assert!(rows[0].day_ended);
    }

    #[test]
    fn ten_own_open_asks_are_the_cap() {
        let a_day = ident(seed(0xa2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let peers: Vec<PublicKey> = (0..11_u8)
            .map(|i| ident(seed(0x90 + i)).public_key())
            .collect();
        for peer in &peers {
            a_state
                .note_seen_today(*peer, UNTIL + 10_000, "Peer")
                .unwrap();
        }
        for (i, peer) in peers.iter().enumerate().take(5) {
            a_state
                .begin_ask_with_number(T0 + i as u64, &a_day, *peer, num(220 + i as u16))
                .unwrap();
        }
        for (i, peer) in peers.iter().enumerate().take(10).skip(5) {
            a_state
                .begin_ask_with_number(
                    T0 + 3601 + (i - 5) as u64,
                    &a_day,
                    *peer,
                    num(220 + i as u16),
                )
                .unwrap();
        }
        assert_eq!(
            a_state.begin_ask_with_number(T0 + 3610, &a_day, peers[10], num(231)),
            Err(AskError::TooManyOpen)
        );
    }

    #[test]
    fn answer_yes_under_older_own_day_key_and_retryable_drops() {
        let a_day = ident(seed(0xa2));
        let b_old = ident(seed(0xb2));
        let b_new = ident(seed(0xb3));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = craft_ask_wire(&a_day, b_old.public_key(), T0 as u32, num(240));
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_old)).dropped, None);
        // Today's key is new, the waiting request sits under the old one.
        let both = [(b_new.public_key(), &b_new), (b_old.public_key(), &b_old)];
        let yes = b_state
            .answer_yes(T0 + 2, &both, a_day.public_key())
            .unwrap();
        assert_eq!(
            AskWire::decode_verified(&yes).unwrap().author(),
            b_old.public_key()
        );
        let row_id = b_state.rows(T0 + 2, &[])[0].row_id;
        assert_eq!(
            b_state.answer_yes_by_row(T0 + 3, &both, &row_id).unwrap(),
            yes,
            "same sealed-once bytes by row"
        );
        // Retryable marking: device-limit drops (and the reason itself) are retryable,
        // other drops are not.
        assert!(DropReason::DeviceRateLimited.is_retryable());
        assert!(DropReason::MissingDayIdentity.is_retryable());
        assert!(!DropReason::Blocked.is_retryable());
        assert!(!DropReason::Duplicate.is_retryable());
    }

    #[test]
    fn carrier_limiter_half_the_device_places_and_clock_back() {
        // Half of the 10 device places are reserved for seen-today authors.
        let mut lim = CarrierLimiter::new(T0);
        for i in 0..4_u8 {
            let key = ident(seed(0x50 + i)).public_key();
            assert!(lim.allow(T0, &key, true));
        }
        let unseen = ident(seed(0x55)).public_key();
        assert!(
            lim.allow(T0, &unseen, false),
            "6 places left: unseen may pass"
        );
        let unseen2 = ident(seed(0x56)).public_key();
        assert!(!lim.allow(T0, &unseen2, false), "5 places left: reserved");
        let seen = ident(seed(0x57)).public_key();
        assert!(lim.allow(T0, &seen, true));
        // Clock going back rebases the bucket instead of delaying refill.
        let mut lim = CarrierLimiter::new(T0);
        let author = ident(seed(0xa2)).public_key();
        for _ in 0..10 {
            assert!(lim.allow(T0 + 3600, &author, true));
        }
        assert!(!lim.allow(T0 + 3600, &author, true));
        assert!(
            !lim.allow(T0 + 3500, &author, true),
            "clock back: nothing elapsed"
        );
        assert!(
            !lim.allow(T0 + 3679, &author, true),
            "179 s after the rebase: not yet"
        );
        assert!(
            lim.allow(T0 + 3680, &author, true),
            "180 s after the rebase: one token"
        );
    }

    #[test]
    fn random_walk_restarts_always_restore() {
        // Three parties, two pairs sharing party A (plus B-C wires failing harmlessly):
        // begins, deliveries and losses, yes, not-now, ticks, switch toggles, blocks,
        // dismiss/confirm, and restarts at every step. Every restart must restore and
        // re-export byte-identical bytes.
        let contacts = [seed(0xa1), seed(0xb1), seed(0xc1)];
        let days = [seed(0xa2), seed(0xb2), seed(0xc2)];
        const NAMES: [&str; 3] = ["Kite", "Juniper", "Peer"];
        let far = T0 + 10_000_000;
        let mut states: Vec<AskState> = (0..3)
            .map(|p| {
                let mut state = make_state(contacts[p], NAMES[p], 31 + 6 * p as u8);
                for q in 0..3 {
                    if q != p {
                        state
                            .note_seen_today(ident(days[q]).public_key(), far, NAMES[q])
                            .unwrap();
                    }
                }
                state
            })
            .collect();
        let mut rng: u64 = 0x1234_5678_9abc_def0;
        let mut next = move || {
            rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (rng >> 33) as u32
        };
        let mut pool: Vec<Vec<u8>> = Vec::new();
        let mut now = T0;
        for step in 0..3000_u32 {
            now += u64::from(next() % 120);
            let party = (next() % 3) as usize;
            let other = (party + 1 + (next() % 2) as usize) % 3;
            match next() % 12 {
                0..=3 => {
                    let day = ident(days[party]);
                    if let Ok(wire) =
                        states[party].begin_ask(now, &day, ident(days[other]).public_key())
                    {
                        pool.push(wire);
                    }
                }
                4 => {
                    if !pool.is_empty() {
                        let wire = pool[(next() as usize) % pool.len()].clone();
                        let day = ident(days[party]);
                        let out = states[party].receive(now, &wire, &ids(&day));
                        for action in out.actions {
                            if let AskAction::Send(w) = action {
                                pool.push(w);
                            }
                        }
                    }
                }
                5 => {
                    let day = ident(days[party]);
                    if let Ok(wire) =
                        states[party].answer_yes(now, &ids(&day), ident(days[other]).public_key())
                    {
                        pool.push(wire);
                    }
                }
                6 => {
                    if let Some(row) = states[party]
                        .rows(now, &[])
                        .iter()
                        .find(|row| row.state == RowState::Waiting)
                    {
                        let row_id = row.row_id;
                        let _ = states[party].answer_not_now(now, &row_id);
                    }
                }
                7 => {
                    for state in &mut states {
                        state.tick(now);
                    }
                }
                8 => {
                    let on = !states[party].asks_enabled();
                    states[party].set_asks_enabled(on, now);
                }
                9 => {
                    let peer = ident(days[other]).public_key();
                    if next() % 2 == 0 {
                        let _ = states[party].block(peer, now);
                    } else {
                        states[party].unblock(&peer);
                    }
                }
                10 => {
                    let rows = states[party].rows(now, &[]);
                    if !rows.is_empty() {
                        let row = &rows[(next() as usize) % rows.len()];
                        let row_id = row.row_id;
                        if row.state == RowState::Agreed && row.peer_card.is_some() {
                            let _ = states[party].confirm_card_saved(now, &row_id);
                        } else {
                            let _ = states[party].dismiss(now, &row_id);
                        }
                    }
                }
                _ => {
                    let saved = states[party].export();
                    states[party] = AskState::restore(
                        &saved,
                        ident(contacts[party]),
                        Box::new(Counter(41 + party as u32)),
                    )
                    .unwrap();
                    assert_eq!(states[party].export(), saved, "step {step}");
                }
            }
            if pool.len() > 512 {
                pool.drain(0..256);
            }
            for state in &states {
                assert!(state.records.len() <= MAX_RECORDS);
                assert!(state.pending_incoming(now).len() <= MAX_WAITING_INCOMING);
            }
            if step % 100 == 99 {
                for (party, state) in states.iter().enumerate() {
                    let saved = state.export();
                    let back =
                        AskState::restore(&saved, ident(contacts[party]), Box::new(Counter(47)))
                            .unwrap();
                    assert_eq!(back.export(), saved, "step {step}");
                }
            }
        }
    }

    #[test]
    fn agreed_unsaved_card_survives_31h_and_full_lists() {
        let ex = run_exchange();
        let mut a_state = ex.a_state;
        let mut b_state = ex.b_state;
        // Export, restore, then tick past the 30-hour pair memory on both sides:
        // the agreed, not-yet-saved row must still be offered with its card.
        a_state =
            AskState::restore(&a_state.export(), ident(seed(0xa1)), Box::new(Counter(3))).unwrap();
        b_state =
            AskState::restore(&b_state.export(), ident(seed(0xb1)), Box::new(Counter(5))).unwrap();
        let later = T0 + 31 * 3600;
        a_state.tick(later);
        b_state.tick(later);
        for (state, mine, theirs) in [
            (&a_state, &ex.a_day_key, &ex.b_day_key),
            (&b_state, &ex.b_day_key, &ex.a_day_key),
        ] {
            let rows = state.rows(later, &[]);
            assert_eq!(rows.len(), 1, "agreed unsaved row must survive 31 h");
            assert_eq!(rows[0].state, RowState::Agreed);
            assert!(rows[0].peer_card.is_some(), "card still offered");
            assert!(rows[0].peer_day == *theirs && rows[0].my_day == *mine);
        }
        // Even with the record list full of finished rows, the unsaved one is not
        // the one pushed out.
        let mut filled = make_state(seed(0xa1), "Dev", 3);
        let mine = ident(seed(0xa2)).public_key();
        for i in 0..MAX_RECORDS - 1 {
            let peer = ident(seed(1 + (i % 250) as u8)).public_key();
            let mut rec = dummy_record(peer, mine, Phase::Completed, (i % 250) as u8);
            rec.contact_saved = true; // finished and saved: evictable
            rec.peer_card = Some(ContactCard::new(peer, None).unwrap());
            filled.records.push(rec);
        }
        let mut keep = dummy_record(ident(seed(0xdd)).public_key(), mine, Phase::Completed, 77);
        keep.contact_saved = false;
        keep.peer_card = Some(
            ContactCard::new(ident(seed(0xdd)).public_key(), Some("Keep".to_owned())).unwrap(),
        );
        let keep_id = keep.row_id;
        filled.records.push(keep);
        assert_eq!(filled.records.len(), MAX_RECORDS);
        let pushed = filled.push_record(dummy_record(
            ident(seed(0xde)).public_key(),
            mine,
            Phase::Expired,
            78,
        ));
        assert!(pushed);
        assert!(filled.records.iter().any(|rec| rec.row_id == keep_id));
    }

    #[test]
    fn unsaved_agreed_have_their_own_cap() {
        // At the cap of unsaved agreed rows, a new ask and a completing yes are
        // refused; an agreed row is never dropped to make room.
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        for i in 0..MAX_UNSAVED_AGREED {
            let peer = ident(seed(1 + (i % 250) as u8)).public_key();
            let mut rec = dummy_record(peer, a_day.public_key(), Phase::Completed, (i % 250) as u8);
            rec.peer_card = Some(ContactCard::new(peer, None).unwrap());
            a_state.records.push(rec);
        }
        assert_eq!(
            a_state.begin_ask_with_number(T0, &a_day, b_day.public_key(), num(230)),
            Err(AskError::StateFull)
        );
        // A completing Yes is refused (retryable) and the outgoing row stays open.
        let ask = craft_ask_wire(&ident(seed(0xa2)), b_day.public_key(), T0 as u32, num(231));
        let _ = ask;
        let mut asker = make_state(seed(0xa1), "Dev", 3);
        asker
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        asker
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(232))
            .unwrap();
        for i in 0..MAX_UNSAVED_AGREED {
            let peer = ident(seed(1 + ((i + 40) % 250) as u8)).public_key();
            let mut rec = dummy_record(peer, a_day.public_key(), Phase::Completed, (i % 250) as u8);
            rec.peer_card = Some(ContactCard::new(peer, None).unwrap());
            asker.records.push(rec);
        }
        let b_contact = ident(seed(0xb1));
        let card_b = ContactCard::new(b_contact.public_key(), Some("Mica".to_owned())).unwrap();
        let yes = craft_card_wire(
            STEP_YES,
            &b_contact,
            &b_day,
            a_day.public_key(),
            (T0 + 5) as u32,
            num(232),
            &a_day.public_key(),
            &b_day.public_key(),
            card_b,
        );
        let out = asker.receive(T0 + 6, &yes, &ids(&a_day));
        assert_eq!(out.dropped, Some(DropReason::Full));
        assert!(out.retryable);
        assert!(matches!(
            asker.status_for(&a_day.public_key(), &b_day.public_key(), T0 + 6),
            Some(RequestStatus::OutgoingPending { .. })
        ));
    }

    #[test]
    fn receiver_enforces_five_asks_an_hour_per_sender() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let mut shown = 0;
        for i in 0..6_u8 {
            let wire = craft_ask_wire(
                &a_day,
                b_day.public_key(),
                (T0 + u64::from(i) * 10) as u32,
                num(240 + u16::from(i)),
            );
            let out = b_state.receive(T0 + u64::from(i) * 10 + 1, &wire, &ids(&b_day));
            if i < 5 {
                assert_eq!(out.dropped, None, "ask {i}");
                shown += 1;
                let row_id = waiting_row_id(&b_state, T0 + u64::from(i) * 10 + 2);
                b_state
                    .answer_not_now(T0 + u64::from(i) * 10 + 2, &row_id)
                    .unwrap();
            } else {
                assert_eq!(out.dropped, Some(DropReason::SenderRateLimited));
                assert!(
                    !out.retryable,
                    "a sender-limit refusal is not offered again"
                );
            }
        }
        assert_eq!(shown, 5);
        // The limit survives a restart and a clock set back, then slides away.
        let mut restored =
            AskState::restore(&b_state.export(), ident(seed(0xb1)), Box::new(Counter(4))).unwrap();
        let wire = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 60) as u32, num(250));
        assert_eq!(
            restored.receive(T0 + 61, &wire, &ids(&b_day)).dropped,
            Some(DropReason::SenderRateLimited),
            "still refused after restart"
        );
        let wire_back = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 5) as u32, num(251));
        assert_eq!(
            restored.receive(T0 + 5, &wire_back, &ids(&b_day)).dropped,
            Some(DropReason::SenderRateLimited),
            "still refused with the clock set back"
        );
        let later_wire = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 3605) as u32, num(252));
        assert_eq!(
            restored
                .receive(T0 + 3605, &later_wire, &ids(&b_day))
                .dropped,
            None,
            "the window has slid by then"
        );
    }

    #[test]
    fn older_not_now_row_does_not_hide_the_newer_one() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        // First ask gets a not-now.
        let ask1 = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(260))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask1, &ids(&b_day)).dropped, None);
        let row1 = waiting_row_id(&b_state, T0 + 2);
        b_state.answer_not_now(T0 + 2, &row1).unwrap();
        // A asks again (crafted, as a changed client would) and B taps Ask on A:
        // that must act as yes for the waiting newer row, not start a new ask.
        let ask2 = craft_ask_wire(&a_day, b_day.public_key(), (T0 + 3) as u32, num(261));
        assert_eq!(b_state.receive(T0 + 3, &ask2, &ids(&b_day)).dropped, None);
        let tapped = b_state
            .begin_ask_with_number(T0 + 4, &b_day, a_day.public_key(), num(262))
            .unwrap();
        let opened = AskWire::decode_verified(&tapped)
            .unwrap()
            .open_with(&a_day)
            .unwrap();
        assert_eq!(opened.step(), STEP_YES);
        // And the stored bytes for the pair are the newer row's Yes, not the old row's none.
        assert_eq!(
            b_state.stored_step_wire(&b_day.public_key(), &a_day.public_key()),
            Some(tapped.as_slice())
        );
    }

    #[test]
    fn switch_off_ends_open_asks_but_done_still_completes() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(270))
            .unwrap();
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let yes = b_state
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        // B switches off after saying yes: its row stays, and Done still completes it.
        b_state.set_asks_enabled(false, T0 + 3);
        let at_a = a_state.receive(T0 + 4, &yes, &ids(&a_day));
        let done = match &at_a.actions[0] {
            AskAction::Send(wire) => wire.clone(),
            other => panic!("{other:?}"),
        };
        let out = b_state.receive(T0 + 5, &done, &ids(&b_day));
        assert_eq!(
            out.dropped, None,
            "Done for a yes already given must complete"
        );
        assert!(matches!(&out.actions[..], [AskAction::Completed { .. }]));
        assert!(matches!(
            b_state.status_for(&b_day.public_key(), &a_day.public_key(), T0 + 6),
            Some(RequestStatus::Completed { .. })
        ));
        // A switches off with another ask open: that row ends as NoAnswer, still listed.
        let c_day = ident(seed(0xc2));
        a_state
            .note_seen_today(c_day.public_key(), UNTIL, "Peer")
            .unwrap();
        a_state
            .begin_ask_with_number(T0 + 7, &a_day, c_day.public_key(), num(271))
            .unwrap();
        a_state.set_asks_enabled(false, T0 + 8);
        let rows = a_state.rows(T0 + 9, &[]);
        let c_row = rows
            .iter()
            .find(|row| row.peer_day == c_day.public_key())
            .unwrap();
        assert_eq!(c_row.state, RowState::NoAnswer);
        assert!(c_row.peer_card.is_none());
        assert!(
            a_state
                .stored_step_wire(&a_day.public_key(), &c_day.public_key())
                .is_none()
        );
        assert!(
            rows.iter()
                .any(|row| row.peer_day == b_day.public_key() && row.state == RowState::Agreed),
            "the completed row is untouched by the switch"
        );
    }

    #[test]
    fn dismiss_refuses_agreed_unsaved_and_waiting_rows() {
        let ex = run_exchange();
        let mut a_state = ex.a_state;
        let row_id = a_state.rows(T0 + 50, &[])[0].row_id;
        assert_eq!(
            a_state.dismiss(T0 + 51, &row_id),
            Err(AskError::WrongState),
            "an agreed, not-yet-saved card must not be dismissible"
        );
        a_state.confirm_card_saved(T0 + 52, &row_id).unwrap();
        a_state.dismiss(T0 + 53, &row_id).unwrap();
        // A waiting incoming row cannot be dismissed either (answer or not-now it).
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = craft_ask_wire(&a_day, b_day.public_key(), T0 as u32, num(280));
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let row_id = waiting_row_id(&b_state, T0 + 2);
        assert_eq!(b_state.dismiss(T0 + 2, &row_id), Err(AskError::WrongState));
    }

    #[test]
    fn manager_export_never_writes_more_keys_than_restore_accepts() {
        // Ten retired keys, eight of them needed: export must stay within the
        // reader's cap, dropping a key no open row needs first.
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(1);
        let mut t = 20_447 * 86_400 + 3600;
        let mut keys = Vec::new();
        for i in 0..11_u8 {
            let seed_byte = 0x40 + i;
            mgr.ensure_key_with(t, |_| 0, || Ok(ident(seed(seed_byte))))
                .unwrap();
            let key = mgr.current_public_key(t).unwrap();
            assert!(mgr.mark_used(&key, t));
            keys.push(key);
            mgr.set_needed_day_keys(&keys);
            t += 86_400;
        }
        // The first two retired keys are not needed; the rest are.
        let needed: Vec<PublicKey> = keys[2..].to_vec();
        mgr.set_needed_day_keys(&needed);
        mgr.prune(t);
        assert!(
            mgr.retired_count() >= 9,
            "setup: more retired than the reader cap"
        );
        let saved = mgr.export();
        let back = DayIdentityManager::restore(&saved, Some(t), &needed).unwrap();
        for key in &needed {
            assert!(back.is_own_author(key), "needed key kept through export");
        }
        assert!(
            !back.is_own_author(&keys[0]),
            "unneeded oldest key dropped first"
        );
    }

    fn fill_promised(state: &mut AskState, my_day: PublicKey, count: usize, saved: bool) {
        for i in 0..count {
            let peer = ident(seed(1 + ((i + 40) % 250) as u8)).public_key();
            let mut rec = dummy_record(peer, my_day, Phase::Completed, (i % 250) as u8);
            rec.contact_saved = saved;
            rec.peer_card = Some(ContactCard::new(peer, None).unwrap());
            state.records.push(rec);
        }
    }

    #[test]
    fn yes_paths_refuse_at_the_promised_cap() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        // answer_yes: 31 promised (unsaved agreed) + this yes is the 32nd and allowed;
        // the next yes would pass the cap and is refused.
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        fill_promised(&mut b_state, b_day.public_key(), 31, false);
        let ask1 = craft_ask_wire(&a_day, b_day.public_key(), T0 as u32, num(300));
        assert_eq!(b_state.receive(T0 + 1, &ask1, &ids(&b_day)).dropped, None);
        let row1 = waiting_row_id(&b_state, T0 + 2);
        assert!(
            b_state
                .answer_yes_by_row(T0 + 2, &ids(&b_day), &row1)
                .is_ok()
        );
        let ask2 = craft_ask_wire(
            &ident(seed(0xa3)),
            b_day.public_key(),
            (T0 + 3) as u32,
            num(301),
        );
        b_state
            .note_seen_today(ident(seed(0xa3)).public_key(), UNTIL, "Kite")
            .unwrap();
        assert_eq!(b_state.receive(T0 + 3, &ask2, &ids(&b_day)).dropped, None);
        let row2 = waiting_row_id(&b_state, T0 + 4);
        assert_eq!(
            b_state.answer_yes_by_row(T0 + 4, &ids(&b_day), &row2),
            Err(AskError::StateFull)
        );
        assert_eq!(
            b_state.answer_yes(T0 + 4, &ids(&b_day), ident(seed(0xa3)).public_key()),
            Err(AskError::StateFull)
        );
        // The begin-as-yes path refuses the same way.
        assert_eq!(
            b_state.begin_ask_with_number(T0 + 5, &b_day, ident(seed(0xa3)).public_key(), num(302)),
            Err(AskError::StateFull)
        );
        // Crossed asks at the cap: no auto-yes; the ask shows as an ordinary waiting one.
        let (small_contact, small_day_seed, large_contact, large_day_seed) =
            if ident(seed(0xa2)).public_key() < ident(seed(0xb2)).public_key() {
                (seed(0xa1), seed(0xa2), seed(0xb1), seed(0xb2))
            } else {
                (seed(0xb1), seed(0xb2), seed(0xa1), seed(0xa2))
            };
        let small_day = ident(small_day_seed);
        let large_day = ident(large_day_seed);
        let mut large_state = make_state(large_contact, "Large", 5);
        large_state
            .note_seen_today(small_day.public_key(), UNTIL, "Small")
            .unwrap();
        large_state
            .begin_ask_with_number(T0, &large_day, small_day.public_key(), num(303))
            .unwrap();
        fill_promised(&mut large_state, large_day.public_key(), 32, false);
        let small_ask = craft_ask_wire(
            &small_day,
            large_day.public_key(),
            (T0 + 1) as u32,
            num(304),
        );
        let out = large_state.receive(T0 + 1, &small_ask, &ids(&large_day));
        assert!(
            matches!(&out.actions[..], [AskAction::IncomingRequest { .. }]),
            "at the cap the crossed ask shows as waiting instead of auto-yes: {out:?}"
        );
        assert_eq!(out.dropped, None);
        assert_eq!(large_state.pending_incoming(T0 + 1).len(), 1);
        let _ = small_contact;
    }

    #[test]
    fn dismiss_refuses_live_active_rows() {
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(310))
            .unwrap();
        // Outgoing live row: refuse.
        let out_row = a_state.rows(T0 + 1, &[])[0].row_id;
        assert_eq!(a_state.dismiss(T0 + 1, &out_row), Err(AskError::WrongState));
        assert_eq!(b_state.receive(T0 + 1, &ask, &ids(&b_day)).dropped, None);
        let yes = b_state
            .answer_yes(T0 + 2, &ids(&b_day), a_day.public_key())
            .unwrap();
        let _ = yes;
        // Yes-sent live row: refuse within its 6 hours, allow after.
        let yes_row = b_state.rows(T0 + 3, &[])[0].row_id;
        assert_eq!(b_state.dismiss(T0 + 3, &yes_row), Err(AskError::WrongState));
        b_state.tick(T0 + REQUEST_LIFETIME_SECS + 1);
        b_state
            .dismiss(T0 + REQUEST_LIFETIME_SECS + 2, &yes_row)
            .unwrap();
    }

    #[test]
    fn needed_keys_for_agreed_rows_end_with_the_lifetime() {
        let ex = run_exchange();
        // A-side agreed (unsaved): the day key is needed inside the 6 hours only.
        assert_eq!(ex.a_state.needed_day_keys(T0 + 3600), vec![ex.a_day_key]);
        assert!(
            ex.a_state
                .needed_day_keys(T0 + REQUEST_LIFETIME_SECS + 1)
                .is_empty(),
            "the Done bytes are stored; after the lifetime the key is not needed"
        );
    }

    #[test]
    fn blocked_contact_step2_is_dropped_and_no_card_goes_out() {
        let a_contact = ident(seed(0xa1));
        let b_contact = ident(seed(0xb1));
        let a_day = ident(seed(0xa2));
        let b_day = ident(seed(0xb2));
        let mut a_state = make_state(seed(0xa1), "Dev", 3);
        let mut b_state = make_state(seed(0xb1), "Mica", 5);
        a_state
            .note_seen_today(b_day.public_key(), UNTIL, "Juniper")
            .unwrap();
        b_state
            .note_seen_today(a_day.public_key(), UNTIL, "Kite")
            .unwrap();
        let ask = a_state
            .begin_ask_with_number(T0, &a_day, b_day.public_key(), num(31))
            .unwrap();
        let at_b = b_state.receive(T0 + 10, &ask, &ids(&b_day));
        assert_eq!(at_b.dropped, None);
        let yes = b_state
            .answer_yes(T0 + 20, &ids(&b_day), a_day.public_key())
            .unwrap();
        assert_eq!(
            b_contact.public_key().node_id(),
            b_state.own_card().key.node_id()
        );
        a_state.set_blocked_contacts(vec![b_contact.public_key().node_id()]);
        let at_a = a_state.receive(T0 + 30, &yes, &ids(&a_day));
        assert_eq!(at_a.dropped, Some(DropReason::Blocked));
        assert!(at_a.actions.is_empty(), "no Done/card may go out: {at_a:?}");
        assert!(
            a_state
                .rows(T0 + 31, &[])
                .iter()
                .all(|row| row.state != RowState::Agreed),
            "blocked contact must not complete the exchange"
        );
        let _ = a_contact;
    }

    #[test]
    fn blocking_marks_agreed_unsaved_rows_saved_so_they_are_not_added_later() {
        let ex = run_exchange();
        let mut a_state = ex.a_state;
        let rows = a_state.rows(T0 + 50, &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, RowState::Agreed);
        assert!(!rows[0].contact_saved);
        a_state.block(ex.b_day_key, T0 + 51).unwrap();
        let rows = a_state.rows(T0 + 52, &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, RowState::Agreed);
        assert!(
            rows[0].contact_saved,
            "blocked agreed row must count as saved"
        );
        assert!(rows[0].peer_card.is_none());
    }
}
