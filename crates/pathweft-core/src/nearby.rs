//! Nearby public channel: binary message format, daily identity, and name/text rules
//! (`docs/nearby-design.md`, sections A1, A3, A9, B, and C2).
//!
//! Pure library module: no sockets, no files, no wall clock. Callers pass timestamps and UTC
//! offsets explicitly.

use crate::discovery::Code;
use crate::{Error, Identity, MAX_TEXT_BYTES as CORE_MAX_TEXT_BYTES, PublicKey};
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::Zeroizing;

pub const VERSION: u8 = 1;
pub const KIND_TEXT: u8 = 0;
pub const RULES_VERSION: u32 = 1;

pub const MIN_NAME_CHARS: usize = 2;
pub const MAX_NAME_CHARS: usize = 20;
pub const MAX_NAME_BYTES: usize = 40;
pub const MIN_TEXT_BYTES: usize = 1;
pub const MAX_TEXT_BYTES: usize = CORE_MAX_TEXT_BYTES;
pub const MAX_TEXT_LINES: usize = 8;

/// version(1) + kind(1) + author(64) + sent(4) + name_len(1) + text_len(2) + signature(64).
pub const FIXED_OVERHEAD_BYTES: usize = 137;
/// Smallest valid message: 137 + 2-byte name + 1-byte text.
pub const MIN_MESSAGE_BYTES: usize = FIXED_OVERHEAD_BYTES + 2 + 1;
/// Largest valid message: 137 + 40-byte name + 512-byte text.
pub const MAX_MESSAGE_BYTES: usize = FIXED_OVERHEAD_BYTES + MAX_NAME_BYTES + MAX_TEXT_BYTES;

pub const MESSAGE_LIFETIME_SECS: u64 = 6 * 3600;
pub const FUTURE_TOLERANCE_SECS: u64 = 10 * 60;
pub const MAX_DAY_KEY_LIFETIME_SECS: u64 = 24 * 3600;
pub const ROLLOVER_LOCAL_SECS: i64 = 4 * 3600;

/// Signing domain passed to [`Identity::sign`] (which appends `\0`).
pub const MSG_SIGN_DOMAIN: &[u8] = b"pathweft/nearby-msg/v1";
/// Hash domain for the 16-byte message ID (includes trailing `\0`).
pub const MSG_ID_DOMAIN: &[u8] = b"pathweft/nearby-id/v1\0";
/// Hash domain for the 4-byte author tag sent in `have` frames.
pub const AUTHOR_TAG_DOMAIN: &[u8] = b"pathweft/nearby-author-tag/v1\0";
/// Hash domain for the 4 display signs shown beside a name.
pub const AUTHOR_SIGNS_DOMAIN: &[u8] = b"pathweft/nearby-signs/v1\0";
/// Hash domain for the `hello.heard` capability echo (section A9).
pub const CAPABILITY_DOMAIN: &[u8] = b"pathweft/nearby/v1";

/// 32-character alphabet without look-alikes (Crockford Base32: no I, L, O, or U).
pub const SIGNS_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const AUTHOR_BYTES: usize = 64;
const SIGNATURE_BYTES: usize = 64;
const MAX_OFFSET_SECS: i32 = 18 * 3600;
const MAX_RETIRED_KEYS: usize = 8;
const STATE_VERSION: u8 = 2;
/// current(1) + seed(32) + created(8) + expires(8) + used(1) + last used(8).
const STATE_KEY_BYTES: usize = 58;

const RESERVED_NAMES: &[&str] = &["pathweft", "you", "admin", "support"];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NearbyError {
    #[error("nearby message is too short")]
    TooShort,
    #[error("nearby message is too large")]
    TooLarge,
    #[error("nearby message is truncated")]
    Truncated,
    #[error("nearby message has trailing bytes")]
    TrailingBytes,
    #[error("unsupported nearby message version: {0}")]
    UnsupportedVersion(u8),
    #[error("unsupported nearby message kind: {0}")]
    UnsupportedKind(u8),
    #[error("invalid nearby author public key")]
    InvalidAuthor,
    #[error("invalid nearby name: {0}")]
    InvalidName(&'static str),
    #[error("invalid nearby text: {0}")]
    InvalidText(&'static str),
    #[error("nearby message signature does not verify")]
    BadSignature,
    #[error("nearby rules version has not been accepted")]
    RulesNotAccepted,
    #[error("nearby name is required before sending")]
    NameRequired,
    #[error("nearby timestamp does not fit in u32 seconds")]
    TimestampOutOfRange,
    #[error("nearby cryptographic operation failed")]
    Crypto,
    #[error("saved nearby day keys cannot be read")]
    InvalidState,
    #[error("nearby day keys are restored only with a trusted clock")]
    NoTrustedClock,
}

impl From<Error> for NearbyError {
    fn from(_: Error) -> Self {
        Self::Crypto
    }
}

/// First 16 bytes of `SHA-256("pathweft/nearby-id/v1\0" || bytes_before_signature)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageId(pub [u8; 16]);

impl MessageId {
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MessageId({})", hex::encode(self.0))
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// First 4 bytes of `SHA-256("pathweft/nearby-author-tag/v1\0" || author_64)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AuthorTag(pub [u8; 4]);

impl AuthorTag {
    pub fn as_bytes(&self) -> &[u8; 4] {
        &self.0
    }
}

impl fmt::Debug for AuthorTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AuthorTag({})", hex::encode(self.0))
    }
}

impl fmt::Display for AuthorTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// Compute the 4-byte author tag carried in `have` frames.
pub fn author_tag(author: &PublicKey) -> AuthorTag {
    let digest = Sha256::new()
        .chain_update(AUTHOR_TAG_DOMAIN)
        .chain_update(author.to_bytes())
        .finalize();
    let mut out = [0_u8; 4];
    out.copy_from_slice(&digest[..4]);
    AuthorTag(out)
}

/// Compute the 4 human-readable signs shown beside a name (first 20 bits of SHA-256,
/// mapped into [`SIGNS_ALPHABET`]).
pub fn author_signs(author: &PublicKey) -> String {
    let digest = Sha256::new()
        .chain_update(AUTHOR_SIGNS_DOMAIN)
        .chain_update(author.to_bytes())
        .finalize();
    let (b0, b1, b2) = (digest[0], digest[1], digest[2]);
    let indices = [
        (b0 >> 3) & 31,
        ((b0 & 7) << 2) | (b1 >> 6),
        (b1 >> 1) & 31,
        ((b1 & 1) << 4) | (b2 >> 4),
    ];
    indices
        .iter()
        .map(|&i| SIGNS_ALPHABET[usize::from(i)] as char)
        .collect()
}

/// Compute the `hello.heard` capability marker advertised to a neighbour (section A9):
/// `SHA-256("pathweft/nearby/v1" || neighbour_code || own_code)[..16]`.
pub fn capability_echo(neighbour_code: Code, own_code: Code) -> Code {
    let digest = Sha256::new()
        .chain_update(CAPABILITY_DOMAIN)
        .chain_update(neighbour_code.0)
        .chain_update(own_code.0)
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    Code(out)
}

fn id_from_prefix(prefix: &[u8]) -> MessageId {
    let digest = Sha256::new()
        .chain_update(MSG_ID_DOMAIN)
        .chain_update(prefix)
        .finalize();
    let mut out = [0_u8; 16];
    out.copy_from_slice(&digest[..16]);
    MessageId(out)
}

/// Compute the message ID directly from raw wire bytes without verifying the signature.
/// Returns `None` if the slice length is outside `[MIN_MESSAGE_BYTES, MAX_MESSAGE_BYTES]`.
/// Used by the spreading state machine to drop unsolicited `item` frames before signature checks.
pub fn message_id_from_wire(wire: &[u8]) -> Option<MessageId> {
    if !(MIN_MESSAGE_BYTES..=MAX_MESSAGE_BYTES).contains(&wire.len()) {
        return None;
    }
    Some(id_from_prefix(&wire[..wire.len() - SIGNATURE_BYTES]))
}

/// The character rule for message text: what can reorder displayed text or appear invisible.
/// Names have their own, stricter rule, so this one can change without loosening theirs.
/// Decision D-116: the joining characters U+200C and U+200D and the emoji presentation
/// selectors U+FE0E and U+FE0F are allowed in text, because emoji sequences and Indic
/// conjuncts need them; every other invisible or direction-changing character is refused.
pub fn is_forbidden_invisible_or_bidi(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F
            | 0x1160
            | 0x17B4
            | 0x17B5
            | 0x180E
            | 0x200B | 0x200E | 0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0D
            | 0xFEFF
            | 0xFFA0
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
            | 0xE0100..=0xE01EF
    )
}

/// Names refuse every Default_Ignorable code point of Unicode, and the other blanks.
pub(crate) fn is_refused_in_name(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0x2800
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFFB
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// A character that shows something by itself: a letter or digit that is not a combining mark,
/// ASCII punctuation, or a symbol or emoji.
fn is_visible_base(c: char) -> bool {
    let combining = matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE20..=0xFE2F
    );
    (c.is_alphanumeric() && !combining)
        || c.is_ascii_graphic()
        || matches!(c as u32, 0x2190..=0x2BFF | 0x1F000..=0x1FAFF)
}

/// Validate a Nearby display name (section A1).
pub fn validate_name(name: &str) -> Result<(), NearbyError> {
    if name.len() > MAX_NAME_BYTES {
        return Err(NearbyError::InvalidName("exceeds 40 UTF-8 bytes"));
    }
    let chars = name.chars().count();
    if !(MIN_NAME_CHARS..=MAX_NAME_CHARS).contains(&chars) {
        return Err(NearbyError::InvalidName("must be 2 to 20 characters"));
    }
    if name.trim() != name {
        return Err(NearbyError::InvalidName(
            "must not start or end with whitespace",
        ));
    }
    for c in name.chars() {
        if c.is_control() {
            return Err(NearbyError::InvalidName("contains control character"));
        }
        if is_refused_in_name(c) {
            return Err(NearbyError::InvalidName(
                "contains invisible or direction-changing character",
            ));
        }
        if c.is_whitespace() && c != ' ' {
            return Err(NearbyError::InvalidName("contains disallowed whitespace"));
        }
    }
    if !name.chars().any(is_visible_base) {
        return Err(NearbyError::InvalidName("has no visible character"));
    }
    let lower = name.to_lowercase();
    if RESERVED_NAMES.contains(&lower.as_str()) {
        return Err(NearbyError::InvalidName("name is reserved"));
    }
    Ok(())
}

/// Validate Nearby message text (section A1).
pub fn validate_text(text: &str) -> Result<(), NearbyError> {
    if !(MIN_TEXT_BYTES..=MAX_TEXT_BYTES).contains(&text.len()) {
        return Err(NearbyError::InvalidText("must be 1 to 512 UTF-8 bytes"));
    }
    for c in text.chars() {
        if c.is_control() && c != '\n' {
            return Err(NearbyError::InvalidText("contains control character"));
        }
        if is_forbidden_invisible_or_bidi(c) {
            return Err(NearbyError::InvalidText(
                "contains invisible or direction-changing character",
            ));
        }
    }
    if text.split('\n').count() > MAX_TEXT_LINES {
        return Err(NearbyError::InvalidText("exceeds 8 lines"));
    }
    // The four D-116 characters show nothing by themselves and are not whitespace, so a
    // text of only them (and blanks) would pass the old check while showing nothing.
    let invisible_but_allowed = |c: char| matches!(c as u32, 0x200C | 0x200D | 0xFE0E | 0xFE0F);
    if !text
        .chars()
        .any(|c| !c.is_whitespace() && !invisible_but_allowed(c))
    {
        return Err(NearbyError::InvalidText("must contain a visible character"));
    }
    Ok(())
}

/// A decoded, signature-verified Nearby text message. `wire` holds the exact signed bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NearbyMessage {
    id: MessageId,
    version: u8,
    author: PublicKey,
    author_tag: AuthorTag,
    sent_secs: u32,
    name: String,
    text: String,
    wire: Vec<u8>,
}

impl NearbyMessage {
    pub fn id(&self) -> MessageId {
        self.id
    }

    pub fn version(&self) -> u8 {
        self.version
    }

    pub fn author(&self) -> PublicKey {
        self.author
    }

    pub fn author_tag(&self) -> AuthorTag {
        self.author_tag
    }

    pub fn author_signs(&self) -> String {
        author_signs(&self.author)
    }

    pub fn sent_secs(&self) -> u32 {
        self.sent_secs
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn wire_bytes(&self) -> &[u8] {
        &self.wire
    }

    /// Encode and sign a new version-1 Nearby text message with `identity`.
    pub fn sign(
        identity: &Identity,
        sent_secs: u32,
        name: &str,
        text: &str,
    ) -> Result<Self, NearbyError> {
        validate_name(name)?;
        validate_text(text)?;
        let author = identity.public_key();
        let name_bytes = name.as_bytes();
        let text_bytes = text.as_bytes();
        let name_len =
            u8::try_from(name_bytes.len()).map_err(|_| NearbyError::InvalidName("too long"))?;
        let text_len =
            u16::try_from(text_bytes.len()).map_err(|_| NearbyError::InvalidText("too long"))?;
        let mut wire =
            Vec::with_capacity(FIXED_OVERHEAD_BYTES + name_bytes.len() + text_bytes.len());
        wire.push(VERSION);
        wire.push(KIND_TEXT);
        wire.extend_from_slice(&author.to_bytes());
        wire.extend_from_slice(&sent_secs.to_be_bytes());
        wire.push(name_len);
        wire.extend_from_slice(name_bytes);
        wire.extend_from_slice(&text_len.to_be_bytes());
        wire.extend_from_slice(text_bytes);
        let id = id_from_prefix(&wire);
        let signature = identity.sign(MSG_SIGN_DOMAIN, &wire)?;
        wire.extend_from_slice(&signature);
        Ok(Self {
            id,
            version: VERSION,
            author,
            author_tag: author_tag(&author),
            sent_secs,
            name: name.to_owned(),
            text: text.to_owned(),
            wire,
        })
    }

    /// Strictly decode one wire message and verify its Ed25519 signature.
    pub fn decode_verified(bytes: &[u8]) -> Result<Self, NearbyError> {
        if bytes.len() < MIN_MESSAGE_BYTES {
            return Err(NearbyError::TooShort);
        }
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(NearbyError::TooLarge);
        }
        let version = bytes[0];
        if version != VERSION {
            return Err(NearbyError::UnsupportedVersion(version));
        }
        let kind = bytes[1];
        if kind != KIND_TEXT {
            return Err(NearbyError::UnsupportedKind(kind));
        }
        let author_slice: &[u8; AUTHOR_BYTES] = bytes[2..2 + AUTHOR_BYTES]
            .try_into()
            .map_err(|_| NearbyError::InvalidAuthor)?;
        let author = PublicKey::from_bytes(author_slice).map_err(|_| NearbyError::InvalidAuthor)?;
        let sent_secs = u32::from_be_bytes([bytes[66], bytes[67], bytes[68], bytes[69]]);
        let name_len = usize::from(bytes[70]);
        if name_len > MAX_NAME_BYTES {
            return Err(NearbyError::InvalidName("exceeds 40 UTF-8 bytes"));
        }
        let name_start: usize = 71;
        let text_len_start = name_start
            .checked_add(name_len)
            .ok_or(NearbyError::Truncated)?;
        let text_start = text_len_start
            .checked_add(2)
            .ok_or(NearbyError::Truncated)?;
        if bytes.len() < text_start {
            return Err(NearbyError::Truncated);
        }
        let name_bytes = &bytes[name_start..text_len_start];
        let text_len = usize::from(u16::from_be_bytes([
            bytes[text_len_start],
            bytes[text_len_start + 1],
        ]));
        if !(MIN_TEXT_BYTES..=MAX_TEXT_BYTES).contains(&text_len) {
            return Err(NearbyError::InvalidText("must be 1 to 512 UTF-8 bytes"));
        }
        let prefix_end = text_start
            .checked_add(text_len)
            .ok_or(NearbyError::Truncated)?;
        let expected_total = prefix_end
            .checked_add(SIGNATURE_BYTES)
            .ok_or(NearbyError::Truncated)?;
        match bytes.len().cmp(&expected_total) {
            std::cmp::Ordering::Less => return Err(NearbyError::Truncated),
            std::cmp::Ordering::Greater => return Err(NearbyError::TrailingBytes),
            std::cmp::Ordering::Equal => {}
        }
        let text_bytes = &bytes[text_start..prefix_end];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| NearbyError::InvalidName("invalid UTF-8"))?;
        let text = std::str::from_utf8(text_bytes)
            .map_err(|_| NearbyError::InvalidText("invalid UTF-8"))?;
        validate_name(name)?;
        validate_text(text)?;
        let prefix = &bytes[..prefix_end];
        let signature: [u8; SIGNATURE_BYTES] = bytes[prefix_end..expected_total]
            .try_into()
            .map_err(|_| NearbyError::BadSignature)?;
        if !author.verify(MSG_SIGN_DOMAIN, prefix, &signature) {
            return Err(NearbyError::BadSignature);
        }
        Ok(Self {
            id: id_from_prefix(prefix),
            version,
            author,
            author_tag: author_tag(&author),
            sent_secs,
            name: name.to_owned(),
            text: text.to_owned(),
            wire: bytes.to_vec(),
        })
    }
}

fn clamp_offset(offset_secs: i32) -> i32 {
    offset_secs.clamp(-MAX_OFFSET_SECS, MAX_OFFSET_SECS)
}

/// Compute the next 04:00 local time after `now_secs` as a fixed UTC timestamp in seconds.
///
/// Handles time-zone offsets, DST spring-forward gaps over 04:00, and DST fall-back repeats
/// around 04:00. Always returns a timestamp strictly greater than `now_secs` (unless `now_secs`
/// is `u64::MAX`) and at most 24 hours later.
pub fn next_local_4am(now_secs: u64, offset_at: impl Fn(u64) -> i32) -> u64 {
    let min_t = now_secs.saturating_add(1);
    let max_t = now_secs.saturating_add(MAX_DAY_KEY_LIFETIME_SECS);
    if min_t == now_secs {
        return now_secs;
    }
    let now_offset = clamp_offset(offset_at(now_secs));
    let local_now = i128::from(now_secs) + i128::from(now_offset);
    let day = local_now.div_euclid(i128::from(MAX_DAY_KEY_LIFETIME_SECS));
    let sod = local_now.rem_euclid(i128::from(MAX_DAY_KEY_LIFETIME_SECS));
    let target_day = if sod < i128::from(ROLLOVER_LOCAL_SECS) {
        day
    } else {
        day + 1
    };
    let target_local =
        target_day * i128::from(MAX_DAY_KEY_LIFETIME_SECS) + i128::from(ROLLOVER_LOCAL_SECS);

    let is_reached = |t: u64| -> bool {
        let off = clamp_offset(offset_at(t));
        i128::from(t) + i128::from(off) >= target_local
    };
    let to_u64 = |val: i128| -> u64 { u64::try_from(val.max(0)).unwrap_or(max_t) };

    let guess = to_u64(target_local - i128::from(now_offset));
    let off1 = clamp_offset(offset_at(guess));
    let cand = to_u64(target_local - i128::from(off1));
    let off2 = clamp_offset(offset_at(cand));

    // Check the earlier occurrence first in case DST falls back across 04:00.
    let earlier = to_u64(target_local - i128::from(off1.max(off2)));
    let raw = if earlier > now_secs && is_reached(earlier) {
        earlier
    } else {
        let lo = guess.min(cand).max(now_secs);
        let hi = guess.max(cand).max(min_t);
        if lo < hi && !is_reached(lo) && is_reached(hi) {
            // Spring-forward gap over 04:00: find the exact transition second.
            let mut left = lo;
            let mut right = hi;
            while left + 1 < right {
                let mid = left + (right - left) / 2;
                if is_reached(mid) {
                    right = mid;
                } else {
                    left = mid;
                }
            }
            right
        } else if cand > now_secs && is_reached(cand) {
            cand
        } else if guess > now_secs && is_reached(guess) {
            guess
        } else {
            max_t
        }
    };
    raw.clamp(min_t, max_t)
}

/// Convenience wrapper for a constant UTC offset in seconds.
pub fn next_local_4am_fixed_offset(now_secs: u64, offset_secs: i32) -> u64 {
    next_local_4am(now_secs, |_| offset_secs)
}

/// One day-scoped Nearby identity (section A3).
pub struct DayKey {
    identity: Box<Identity>,
    created_at: u64,
    expires_at: u64,
    last_used_at: Option<u64>,
}

impl DayKey {
    fn new(identity: Identity, created_at: u64, expires_at: u64) -> Self {
        Self {
            identity: Box::new(identity),
            created_at,
            expires_at,
            last_used_at: None,
        }
    }

    pub fn public_key(&self) -> PublicKey {
        self.identity.public_key()
    }

    pub fn signs(&self) -> String {
        author_signs(&self.identity.public_key())
    }

    pub fn created_at(&self) -> u64 {
        self.created_at
    }

    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    pub fn last_used_at(&self) -> Option<u64> {
        self.last_used_at
    }

    /// Active strictly between creation and its fixed 04:00 expiry. If the clock moves back
    /// before `created_at`, the key is no longer active and a fresh key must be made.
    pub fn is_active_at(&self, now_secs: u64) -> bool {
        now_secs >= self.created_at && now_secs < self.expires_at
    }

    /// Record a signed message (channel text or an Ask-to-chat step) made with this key at
    /// `now_secs`, so the retention deadline in [`Self::retention_deadline`] counts from it.
    pub fn mark_used(&mut self, now_secs: u64) {
        self.last_used_at = Some(now_secs);
    }

    /// When a retired key's secret may be deleted: 6 hours after its last signed message
    /// (or after creation if it was never used).
    pub fn retention_deadline(&self) -> u64 {
        self.last_used_at
            .unwrap_or(self.created_at)
            .saturating_add(MESSAGE_LIFETIME_SECS)
    }
}

/// Manages day-key creation on first write, fixed 04:00 rotation, name reuse, rules gating,
/// and 6-hour retention of retired own keys (sections A3 and C2).
pub struct DayIdentityManager {
    current: Option<DayKey>,
    retired: Vec<DayKey>,
    suggested_name: Option<String>,
    rules_accepted_version: u32,
    /// A key has been made before, even if it is deleted by now: the next one is a new day.
    had_key: bool,
    /// Day keys that open Ask-to-chat records still need (design D3). A key listed here is
    /// kept past its retention deadline until the caller stops listing it. Not saved in
    /// the export: the caller sets it again from its ask state after a restart.
    needed_day_keys: Vec<PublicKey>,
}

impl Default for DayIdentityManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DayIdentityManager {
    pub fn new() -> Self {
        Self {
            current: None,
            retired: Vec::new(),
            suggested_name: None,
            rules_accepted_version: 0,
            had_key: false,
            needed_day_keys: Vec::new(),
        }
    }

    pub fn accept_rules(&mut self, version: u32) {
        if version > self.rules_accepted_version {
            self.rules_accepted_version = version;
        }
    }

    pub fn rules_accepted(&self) -> bool {
        self.rules_accepted_version >= RULES_VERSION
    }

    pub fn suggested_name(&self) -> Option<&str> {
        self.suggested_name.as_deref()
    }

    /// Change the display name without rotating today's key (section A3).
    pub fn set_name(&mut self, name: &str) -> Result<(), NearbyError> {
        validate_name(name)?;
        self.suggested_name = Some(name.to_owned());
        Ok(())
    }

    pub fn has_active_key(&self, now_secs: u64) -> bool {
        self.current
            .as_ref()
            .is_some_and(|key| key.is_active_at(now_secs))
    }

    pub fn current_public_key(&self, now_secs: u64) -> Option<PublicKey> {
        self.current
            .as_ref()
            .filter(|key| key.is_active_at(now_secs))
            .map(|key| key.public_key())
    }

    /// True if `author` is the current day key or a still-retained retired day key.
    pub fn is_own_author(&self, author: &PublicKey) -> bool {
        self.current
            .as_ref()
            .is_some_and(|key| &key.public_key() == author)
            || self.retired.iter().any(|key| &key.public_key() == author)
    }

    pub fn retired_count(&self) -> usize {
        self.retired.len()
    }

    /// The current key and every still-retained retired key, as `(public key, identity)`
    /// pairs. Ask to chat tries each of these to open a sealed step (design D1/D3) and the
    /// caller must also [`Self::mark_used`] each key that signs a step.
    pub fn retained_identities(&self) -> Vec<(PublicKey, &Identity)> {
        self.current
            .iter()
            .chain(self.retired.iter())
            .map(|key| (key.public_key(), &*key.identity))
            .collect()
    }

    /// Say which day keys open Ask-to-chat records still need (design D3), so
    /// [`Self::prune`] keeps them past their retention deadline. The caller refreshes
    /// this from its ask state (its `needed_day_keys`) as requests open and end.
    pub fn set_needed_day_keys(&mut self, keys: &[PublicKey]) {
        self.needed_day_keys = keys.to_vec();
    }

    fn is_needed(&self, author: &PublicKey) -> bool {
        self.needed_day_keys.contains(author)
    }

    /// Record a message signed with `author`'s day key at `now_secs` (for example an Ask
    /// step, which the channel's own signing path does not stamp). Returns false if this
    /// device holds no such key.
    pub fn mark_used(&mut self, author: &PublicKey, now_secs: u64) -> bool {
        let key = self
            .current
            .as_mut()
            .filter(|key| &key.public_key() == author)
            .or_else(|| {
                self.retired
                    .iter_mut()
                    .find(|key| &key.public_key() == author)
            });
        match key {
            Some(key) => {
                key.mark_used(now_secs);
                true
            }
            None => false,
        }
    }

    /// Return the active day key, creating a fresh random one if none exists or the old one
    /// expired (or the clock moved before `created_at`). Returns `(key, rotated)`.
    pub fn ensure_key(
        &mut self,
        now_secs: u64,
        offset_at: impl Fn(u64) -> i32,
    ) -> Result<(&DayKey, bool), NearbyError> {
        self.ensure_key_with(now_secs, offset_at, Identity::generate)
    }

    /// Like [`Self::ensure_key`], with an injected key generator for deterministic tests.
    pub fn ensure_key_with(
        &mut self,
        now_secs: u64,
        offset_at: impl Fn(u64) -> i32,
        make_identity: impl FnOnce() -> Result<Identity, Error>,
    ) -> Result<(&DayKey, bool), NearbyError> {
        self.prune(now_secs);
        let active = self
            .current
            .as_ref()
            .is_some_and(|key| key.is_active_at(now_secs));
        if active {
            return Ok((self.current.as_ref().unwrap(), false));
        }
        if let Some(old) = self.current.take()
            && (old.last_used_at.is_some() || self.is_needed(&old.public_key()))
        {
            self.retired.push(old);
            self.prune(now_secs);
        }
        let identity = make_identity()?;
        let expires_at = next_local_4am(now_secs, offset_at);
        self.current = Some(DayKey::new(identity, now_secs, expires_at));
        let rotated = std::mem::replace(&mut self.had_key, true);
        Ok((self.current.as_ref().unwrap(), rotated))
    }

    /// Validate rules acceptance, name, and text; rotate/mint today's key if needed; and sign.
    pub fn compose_message(
        &mut self,
        now_secs: u64,
        offset_at: impl Fn(u64) -> i32,
        name: Option<&str>,
        text: &str,
    ) -> Result<(NearbyMessage, bool), NearbyError> {
        self.compose_message_with_identity(now_secs, offset_at, name, text, Identity::generate)
    }

    /// Like [`Self::compose_message`], with an injected key generator for deterministic tests.
    pub fn compose_message_with_identity(
        &mut self,
        now_secs: u64,
        offset_at: impl Fn(u64) -> i32,
        name: Option<&str>,
        text: &str,
        make_identity: impl FnOnce() -> Result<Identity, Error>,
    ) -> Result<(NearbyMessage, bool), NearbyError> {
        if !self.rules_accepted() {
            return Err(NearbyError::RulesNotAccepted);
        }
        let chosen_name = name
            .or(self.suggested_name.as_deref())
            .ok_or(NearbyError::NameRequired)?;
        validate_name(chosen_name)?;
        validate_text(text)?;
        let sent_secs = u32::try_from(now_secs).map_err(|_| NearbyError::TimestampOutOfRange)?;
        let chosen_name = chosen_name.to_owned();
        let (_, rotated) = self.ensure_key_with(now_secs, offset_at, make_identity)?;
        let key = self.current.as_mut().unwrap();
        let message = NearbyMessage::sign(&key.identity, sent_secs, &chosen_name, text)?;
        key.last_used_at = Some(now_secs);
        self.suggested_name = Some(chosen_name);
        Ok((message, rotated))
    }

    /// The day keys, their fixed ends, the name and the agreement to the rules. It holds secret
    /// keys: the caller stores it sealed (`seal_at_rest`) and nowhere else.
    pub fn export(&self) -> Zeroizing<Vec<u8>> {
        let name = self.suggested_name.as_deref().unwrap_or("").as_bytes();
        // The reader accepts at most MAX_RETIRED_KEYS + 1 keys, so the writer never
        // writes more: excess retired keys go oldest first, ones no record in the
        // caller's needed list needs first (open rows inside their 6 hours, and
        // agreed-but-unsaved rows inside theirs; after that the stored card and
        // step bytes carry the exchange, not the day key). (Needed keys can
        // outnumber the cap only in crafted states; then the oldest needed go,
        // as the cap is hard.)
        let total = self.retired.len() + usize::from(self.current.is_some());
        let mut excess = total.saturating_sub(MAX_RETIRED_KEYS + 1);
        let mut keep_retired = vec![true; self.retired.len()];
        for needed_pass in [false, true] {
            for (i, key) in self.retired.iter().enumerate() {
                if excess == 0 {
                    break;
                }
                if self.is_needed(&key.public_key()) == needed_pass {
                    keep_retired[i] = false;
                    excess -= 1;
                }
            }
        }
        let keys =
            keep_retired.iter().filter(|&&keep| keep).count() + usize::from(self.current.is_some());
        // Sized up front: growing would leave copies of the seeds behind.
        let mut out = Zeroizing::new(Vec::with_capacity(8 + name.len() + keys * STATE_KEY_BYTES));
        out.push(STATE_VERSION);
        out.extend_from_slice(&self.rules_accepted_version.to_be_bytes());
        out.push(u8::from(self.had_key));
        out.push(name.len() as u8);
        out.extend_from_slice(name);
        out.push(keys as u8);
        let retired = self
            .retired
            .iter()
            .zip(&keep_retired)
            .filter(|(_, keep)| **keep)
            .map(|(key, _)| (false, key));
        for (current, key) in retired.chain(self.current.iter().map(|key| (true, key))) {
            out.push(u8::from(current));
            out.extend_from_slice(key.identity.seed_bytes());
            out.extend_from_slice(&key.created_at.to_be_bytes());
            out.extend_from_slice(&key.expires_at.to_be_bytes());
            out.push(u8::from(key.last_used_at.is_some()));
            out.extend_from_slice(&key.last_used_at.unwrap_or(0).to_be_bytes());
        }
        out
    }

    /// Read back what [`Self::export`] wrote and delete the keys whose time has passed.
    /// `now_secs` is the time of a trusted clock. Without one this refuses, and the caller
    /// keeps the saved state until it has one.
    /// Restore saved keys, pruning at `now_secs` only with `needed_day_keys` already in
    /// place: a key an open Ask-to-chat record still needs survives the pruning a restart
    /// would otherwise do. Restore the ask state first and pass its `needed_day_keys`;
    /// there is deliberately no restore without them, so the wrong order (prune first,
    /// needed keys later) cannot happen.
    pub fn restore(
        saved: &[u8],
        now_secs: Option<u64>,
        needed_day_keys: &[PublicKey],
    ) -> Result<Self, NearbyError> {
        let now_secs = now_secs.ok_or(NearbyError::NoTrustedClock)?;
        fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], NearbyError> {
            let (head, tail) = rest.split_at_checked(n).ok_or(NearbyError::InvalidState)?;
            *rest = tail;
            Ok(head)
        }
        fn number<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], NearbyError> {
            take(rest, N)?
                .try_into()
                .map_err(|_| NearbyError::InvalidState)
        }
        fn flag(rest: &mut &[u8]) -> Result<bool, NearbyError> {
            match number::<1>(rest)? {
                [0] => Ok(false),
                [1] => Ok(true),
                _ => Err(NearbyError::InvalidState),
            }
        }
        let rest = &mut &saved[..];
        if number::<1>(rest)? != [STATE_VERSION] {
            return Err(NearbyError::InvalidState);
        }
        let mut mgr = Self::new();
        mgr.rules_accepted_version = u32::from_be_bytes(number(rest)?);
        mgr.had_key = flag(rest)?;
        let [name_len] = number(rest)?;
        if name_len > 0 {
            let name = std::str::from_utf8(take(rest, usize::from(name_len))?)
                .map_err(|_| NearbyError::InvalidState)?;
            mgr.set_name(name).map_err(|_| NearbyError::InvalidState)?;
        }
        let [keys] = number(rest)?;
        if usize::from(keys) > MAX_RETIRED_KEYS + 1 {
            return Err(NearbyError::InvalidState);
        }
        for _ in 0..keys {
            let current = flag(rest)?;
            let seed = Zeroizing::new(number::<32>(rest)?);
            let created_at = u64::from_be_bytes(number(rest)?);
            let expires_at = u64::from_be_bytes(number(rest)?);
            let used = flag(rest)?;
            let last_used_at = u64::from_be_bytes(number(rest)?);
            if expires_at.saturating_sub(created_at) > MAX_DAY_KEY_LIFETIME_SECS {
                return Err(NearbyError::InvalidState);
            }
            let identity = Identity::from_seed(*seed).map_err(|_| NearbyError::InvalidState)?;
            let mut key = DayKey::new(identity, created_at, expires_at);
            key.last_used_at = used.then_some(last_used_at);
            if !current {
                mgr.retired.push(key);
            } else if mgr.current.replace(key).is_some() {
                return Err(NearbyError::InvalidState);
            }
        }
        if !rest.is_empty() {
            return Err(NearbyError::InvalidState);
        }
        mgr.needed_day_keys = needed_day_keys.to_vec();
        mgr.prune(now_secs);
        Ok(mgr)
    }

    /// [`Self::prune`] while the app runs. Returns whether a key was erased. A clock set
    /// back before today's key changes nothing here, so that a short wrong time does not
    /// end the day key: it still ends when something is written under that clock. Only a
    /// clock set back is held off like this. One that jumps forward past the key's time
    /// ends it for good, also when the clock is put right afterwards (accepted).
    pub fn drop_old(&mut self, now_secs: u64) -> bool {
        if self
            .current
            .as_ref()
            .is_some_and(|key| now_secs < key.created_at)
        {
            return false;
        }
        let keys = |mgr: &Self| mgr.retired.len() + usize::from(mgr.current.is_some());
        let before = keys(self);
        self.prune(now_secs);
        keys(self) < before
    }

    /// Move an expired active key to `retired` if used (otherwise drop it) and erase retired
    /// keys whose 6-hour retention elapsed. Times ahead of the clock delete nothing: a clock
    /// that is far behind must not lose keys.
    pub fn prune(&mut self, now_secs: u64) {
        let needed = &self.needed_day_keys;
        let keep = |key: &DayKey| {
            now_secs < key.retention_deadline() || needed.contains(&key.public_key())
        };
        if let Some(old) = self.current.take_if(|key| !key.is_active_at(now_secs))
            && (old.last_used_at.is_some() && keep(&old) || needed.contains(&old.public_key()))
        {
            self.retired.push(old);
        }
        self.retired.retain(|key| keep(key));
        // The cap drops the oldest keys that are not needed; needed keys stay past it.
        let mut excess = self.retired.len().saturating_sub(MAX_RETIRED_KEYS);
        let mut i = 0;
        while excess > 0 && i < self.retired.len() {
            if !needed.contains(&self.retired[i].public_key()) {
                self.retired.remove(i);
                excess -= 1;
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id_from_hex(seed_hex: &str) -> Identity {
        let seed: [u8; 32] = hex::decode(seed_hex).unwrap().try_into().unwrap();
        Identity::from_seed(seed).unwrap()
    }

    fn code_from_hex(hex_str: &str) -> Code {
        let bytes: [u8; 16] = hex::decode(hex_str).unwrap().try_into().unwrap();
        Code(bytes)
    }

    // Known-answer vectors produced by `python3 scripts/nearby_reference.py` (stdlib only).
    #[test]
    fn matches_python_reference_vectors() {
        let x512 = "x".repeat(512);
        let e20 = "é".repeat(20);
        let vectors = [
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                1_766_600_000_u32,
                "Kite",
                "Is the food stall by the gate still open?",
                "753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0",
                "98f6156e",
                "ZYQD",
                "eadd7f16e1084c239a5b31aba9f36441",
                "c9ddc6c9918b9ae445d5c1f8701f89a4bffd8a27febea51354ecec8d83656fba91be644bcf159c7b1e4ea3cd24287c5fc5efa4bbde8b2e612796771891d50a03",
                182_usize,
            ),
            (
                "00000000000000000000000000000000000000000000000000000000000000ff",
                1_766_603_600_u32,
                "Māya",
                "1 café\n2 naïve\n3 résumé\n4 über\n5 Łódź\n6 Ω\n7 😀\n8 done",
                "99613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35",
                "89730555",
                "3K1F",
                "cc53f692fd4e2c76071338eef8a12d4c",
                "c596a9c341617675363ca16dfde4de4b683d4f0f825c1c21f8490048ca68f89744b5249a6c94408b3d505305eb066b29ec0324fc3ac45b2d0398d763512d7c06",
                206_usize,
            ),
            (
                "1111111111111111111111111111111111111111111111111111111111111111",
                0_u32,
                "Bo",
                "!",
                "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69",
                "4bbf75b0",
                "JPN3",
                "c20dd37232c658c8557d16d01e3bea44",
                "e6bd032a007a54be8e4f7a1969e2a16329be5fc73bcc7dc00ca8582c576f929d61e95cc3b6743bf0c28075b9070475f63c6772e1ab91d2d47edb6a0cb3415e04",
                MIN_MESSAGE_BYTES,
            ),
            (
                "2222222222222222222222222222222222222222222222222222222222222222",
                u32::MAX,
                e20.as_str(),
                x512.as_str(),
                "34ccb62d497c118bd4c3f4ccaabec8f4ba71f5d7752a4175889e33a525010e3cd7421f58ab3206b061d48d1480c22e1a7495a9b5f5b540d46edcbc0ebaf9becb",
                "282d083b",
                "59WD",
                "cfc3f6c1a42fc368bc9f94170c0c6cf7",
                "6a2ecb9e9b381433a252a9a5d677051783ecea9ff9ddbbd967ac078cc1fecd742781a606cfe66763169ed019603ae93906ed40b4529e5446f68f074ae7402b07",
                MAX_MESSAGE_BYTES,
            ),
        ];

        for (seed, sent, name, text, exp_author, exp_tag, exp_signs, exp_id, exp_sig, exp_len) in
            vectors
        {
            let ident = id_from_hex(seed);
            let msg = NearbyMessage::sign(&ident, sent, name, text).unwrap();
            assert_eq!(msg.wire_bytes().len(), exp_len);
            assert_eq!(msg.author().to_string(), exp_author);
            assert_eq!(msg.author_tag().to_string(), exp_tag);
            assert_eq!(msg.author_signs(), exp_signs);
            assert_eq!(msg.id().to_string(), exp_id);
            assert_eq!(
                hex::encode(&msg.wire_bytes()[exp_len - SIGNATURE_BYTES..]),
                exp_sig
            );
            assert_eq!(message_id_from_wire(msg.wire_bytes()), Some(msg.id()));
            let decoded = NearbyMessage::decode_verified(msg.wire_bytes()).unwrap();
            assert_eq!(decoded, msg);
        }

        // Exact wire byte check for basic_ascii vector.
        let basic_wire = "0100753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0694c2d40044b697465002949732074686520666f6f64207374616c6c206279207468652067617465207374696c6c206f70656e3fc9ddc6c9918b9ae445d5c1f8701f89a4bffd8a27febea51354ecec8d83656fba91be644bcf159c7b1e4ea3cd24287c5fc5efa4bbde8b2e612796771891d50a03";
        let ident = id_from_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        let msg = NearbyMessage::sign(
            &ident,
            1_766_600_000,
            "Kite",
            "Is the food stall by the gate still open?",
        )
        .unwrap();
        assert_eq!(hex::encode(msg.wire_bytes()), basic_wire);

        let nb = code_from_hex("000102030405060708090a0b0c0d0e0f");
        let own = code_from_hex("101112131415161718191a1b1c1d1e1f");
        assert_eq!(
            hex::encode(capability_echo(nb, own).0),
            "bd628226348ebeab3e9198f554991c40"
        );
    }

    #[test]
    fn every_single_field_changed_once_fails() {
        let ident = id_from_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        let msg = NearbyMessage::sign(&ident, 1_766_600_000, "Kite", "hello world").unwrap();
        let orig = msg.wire_bytes();

        // Flip every single byte once across version, kind, author(enc+sign), sent(4),
        // name_len, name, text_len(2), text, and signature(64).
        for idx in 0..orig.len() {
            let mut mutated = orig.to_vec();
            mutated[idx] ^= 0x01;
            assert!(
                NearbyMessage::decode_verified(&mutated).is_err(),
                "mutation at byte {idx} was accepted"
            );
        }

        // Changing only the signature leaves message ID unchanged.
        let mut sig_flipped = orig.to_vec();
        let last = sig_flipped.len() - 1;
        sig_flipped[last] ^= 0x01;
        assert_eq!(message_id_from_wire(&sig_flipped), Some(msg.id()));
        assert_eq!(
            NearbyMessage::decode_verified(&sig_flipped),
            Err(NearbyError::BadSignature)
        );

        // Even re-signed with a valid key, invalid version/kind/lengths must fail.
        let mut bad_ver = orig[..orig.len() - SIGNATURE_BYTES].to_vec();
        bad_ver[0] = 2;
        let sig = ident.sign(MSG_SIGN_DOMAIN, &bad_ver).unwrap();
        bad_ver.extend_from_slice(&sig);
        assert_eq!(
            NearbyMessage::decode_verified(&bad_ver),
            Err(NearbyError::UnsupportedVersion(2))
        );

        let mut bad_kind = orig[..orig.len() - SIGNATURE_BYTES].to_vec();
        bad_kind[1] = 1;
        let sig = ident.sign(MSG_SIGN_DOMAIN, &bad_kind).unwrap();
        bad_kind.extend_from_slice(&sig);
        assert_eq!(
            NearbyMessage::decode_verified(&bad_kind),
            Err(NearbyError::UnsupportedKind(1))
        );
    }

    #[test]
    fn rejects_hostile_lengths_characters_and_authors() {
        let ident = id_from_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
        let valid = NearbyMessage::sign(&ident, 100, "Kite", "hi").unwrap();
        assert_eq!(
            NearbyMessage::decode_verified(&[]),
            Err(NearbyError::TooShort)
        );
        assert_eq!(
            NearbyMessage::decode_verified(&[0_u8; MIN_MESSAGE_BYTES - 1]),
            Err(NearbyError::TooShort)
        );
        assert_eq!(
            NearbyMessage::decode_verified(&[0_u8; MAX_MESSAGE_BYTES + 1]),
            Err(NearbyError::TooLarge)
        );
        assert_eq!(message_id_from_wire(&[0_u8; MIN_MESSAGE_BYTES - 1]), None);
        assert_eq!(message_id_from_wire(&[0_u8; MAX_MESSAGE_BYTES + 1]), None);

        let mut trailing = valid.wire_bytes().to_vec();
        trailing.push(0);
        assert_eq!(
            NearbyMessage::decode_verified(&trailing),
            Err(NearbyError::TrailingBytes)
        );

        // Zero X25519 half.
        let mut zero_enc = valid.wire_bytes().to_vec();
        zero_enc[2..34].fill(0);
        assert_eq!(
            NearbyMessage::decode_verified(&zero_enc),
            Err(NearbyError::InvalidAuthor)
        );

        // Small-order Ed25519 identity point (0x01 followed by 31 zeros).
        let mut small_order = valid.wire_bytes().to_vec();
        small_order[34..66].fill(0);
        small_order[34] = 1;
        assert_eq!(
            NearbyMessage::decode_verified(&small_order),
            Err(NearbyError::InvalidAuthor)
        );

        // Invalid UTF-8 in name and text (re-signed).
        let mut bad_name_utf8 = Vec::new();
        bad_name_utf8.extend_from_slice(&[VERSION, KIND_TEXT]);
        bad_name_utf8.extend_from_slice(&ident.public_key().to_bytes());
        bad_name_utf8.extend_from_slice(&100_u32.to_be_bytes());
        bad_name_utf8.push(2);
        bad_name_utf8.extend_from_slice(&[0xff, 0xfe]);
        bad_name_utf8.extend_from_slice(&2_u16.to_be_bytes());
        bad_name_utf8.extend_from_slice(b"hi");
        let sig = ident.sign(MSG_SIGN_DOMAIN, &bad_name_utf8).unwrap();
        bad_name_utf8.extend_from_slice(&sig);
        assert!(matches!(
            NearbyMessage::decode_verified(&bad_name_utf8),
            Err(NearbyError::InvalidName(_))
        ));

        let mut bad_text_utf8 = Vec::new();
        bad_text_utf8.extend_from_slice(&[VERSION, KIND_TEXT]);
        bad_text_utf8.extend_from_slice(&ident.public_key().to_bytes());
        bad_text_utf8.extend_from_slice(&100_u32.to_be_bytes());
        bad_text_utf8.push(4);
        bad_text_utf8.extend_from_slice(b"Kite");
        bad_text_utf8.extend_from_slice(&2_u16.to_be_bytes());
        bad_text_utf8.extend_from_slice(&[0xc0, 0xaf]);
        let sig = ident.sign(MSG_SIGN_DOMAIN, &bad_text_utf8).unwrap();
        bad_text_utf8.extend_from_slice(&sig);
        assert!(matches!(
            NearbyMessage::decode_verified(&bad_text_utf8),
            Err(NearbyError::InvalidText(_))
        ));

        // Invalid name rules.
        let emoji_21 = "😀".repeat(11); // 44 bytes, 11 chars
        for bad in [
            "",
            "A",
            "x".repeat(21).as_str(),
            "é".repeat(21).as_str(),
            emoji_21.as_str(),
            " Kite",
            "Kite ",
            "a\u{00a0}b",
            "a\nb",
            "a\tb",
            "a\0b",
            "a\u{00ad}b",
            "a\u{034f}b",
            "a\u{061c}b",
            "a\u{115f}b",
            "a\u{180e}b",
            "a\u{200b}b",
            "a\u{200e}b",
            "a\u{2028}b",
            "a\u{202e}b",
            "a\u{2060}b",
            "a\u{2066}b",
            "a\u{2800}b",
            "a\u{3164}b",
            "a\u{fe0f}b",
            "a\u{feff}b",
            "a\u{ffa0}b",
            "a\u{fff9}b",
            "a\u{e0001}b",
            "a\u{e0100}b",
            "Pathweft",
            "pathweft",
            "PATHWEFT",
            "You",
            "you",
            "Admin",
            "ADMIN",
            "Support",
            "support",
        ] {
            assert!(validate_name(bad).is_err(), "bad name accepted: {bad:?}");
        }
        assert!(validate_name("Kite 2").is_ok());
        assert!(validate_name(&"é".repeat(20)).is_ok());

        // A reserved name cannot be imitated with a character that shows nothing: every
        // Default_Ignorable range of Unicode, at both ends.
        for hidden in [
            0x00AD, 0x034F, 0x061C, 0x115F, 0x1160, 0x17B4, 0x17B5, 0x180B, 0x180F, 0x200B, 0x200F,
            0x202A, 0x202E, 0x2060, 0x206F, 0x3164, 0xFE00, 0xFE0F, 0xFEFF, 0xFFA0, 0xFFF0, 0xFFF8,
            0x1BCA0, 0x1BCA3, 0x1D173, 0x1D17A, 0xE0000, 0xE0080, 0xE0FFF,
        ] {
            let hidden = char::from_u32(hidden).unwrap();
            let name = format!("Admin{hidden}");
            assert!(validate_name(&name).is_err(), "accepted: {name:?}");
        }
        // A name needs something to see that is not an accent on nothing.
        for bare in ["\u{0301}\u{0301}", "\u{20d7}\u{0300}", "\u{05b0}\u{064b}"] {
            assert!(validate_name(bare).is_err(), "accepted: {bare:?}");
        }
        for fine in [
            "Zoë",
            "Zoe\u{0308}",
            "山田",
            "नमन",
            "Дима",
            "😀😀",
            ":-)",
            "★★",
        ] {
            assert!(validate_name(fine).is_ok(), "refused: {fine:?}");
        }

        // Invalid text rules.
        let nine_lines = "a\nb\nc\nd\ne\nf\ng\nh\ni";
        let eight_lines = "a\nb\nc\nd\ne\nf\ng\nh";
        let too_long_text = "a".repeat(513);
        let max_text = "a".repeat(512);
        for bad in [
            "",
            "   ",
            "\n\n",
            too_long_text.as_str(),
            nine_lines,
            "a\0b",
            "a\rb",
            "a\tb",
            "a\u{001b}b",
            "a\u{00ad}b",
            "a\u{200b}b",
            "a\u{202e}b",
            "a\u{2069}b",
            "a\u{feff}b",
            "a\u{e0020}b",
        ] {
            assert!(validate_text(bad).is_err(), "bad text accepted: {bad:?}");
        }
        assert!(validate_text(eight_lines).is_ok());
        assert!(validate_text(&max_text).is_ok());
        // D-116: joining characters and emoji presentation selectors are allowed in
        // message text (emoji sequences, Indic conjuncts), never in names.
        for fine in [
            "a\u{200c}b",
            "a\u{200d}b",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "क्\u{200d}ष",
            "क्\u{200c}ष",
            "\u{2764}\u{fe0f}",
            "\u{2764}\u{fe0e}",
        ] {
            assert!(validate_text(fine).is_ok(), "refused: {fine:?}");
        }
        for bad_name in ["a\u{200c}b", "a\u{200d}b", "a\u{fe0f}b", "a\u{fe0e}b"] {
            assert!(
                validate_name(bad_name).is_err(),
                "accepted name: {bad_name:?}"
            );
        }
        // Other invisible characters stay refused in text.
        for bad in ["a\u{200b}b", "a\u{200e}b", "a\u{fe00}b"] {
            assert!(validate_text(bad).is_err(), "bad text accepted: {bad:?}");
        }
        // Text of only invisible characters (the four D-116 ones included) shows nothing.
        for bad in [
            "\u{200d}",
            "\u{200c}\u{200d}",
            "\u{fe0f}",
            "\u{fe0e}",
            " \u{200d} ",
            "\n\u{fe0f}\n",
        ] {
            assert!(validate_text(bad).is_err(), "bad text accepted: {bad:?}");
        }
        // Joined emoji and words spelled with a joiner still pass.
        for fine in ["می\u{200c}خواهم", "हिन्दी\u{200d}"] {
            assert!(validate_text(fine).is_ok(), "refused: {fine:?}");
        }
    }

    #[test]
    fn day_rollover_handles_timezones_dst_and_clock_setback() {
        // 2026-12-25 00:00:00 UTC = 1_798_156_800 (check arithmetic via days cleanly).
        let base_utc = 1_766_620_800_u64; // 2025-12-25 00:00:00 UTC (divisible by 86_400).
        assert_eq!(base_utc % 86_400, 0);

        // Fixed offsets: UTC, +05:30, +05:45, -08:00, -03:30, +14:00, -12:00.
        for offset in [0, 19_800, 20_700, -28_800, -12_600, 50_400, -43_200] {
            let local_4am = (base_utc as i64 + 4 * 3600 - i64::from(offset)) as u64;
            assert_eq!(
                next_local_4am_fixed_offset(local_4am - 1, offset),
                local_4am
            );
            assert_eq!(
                next_local_4am_fixed_offset(local_4am, offset),
                local_4am + 86_400
            );
            assert_eq!(
                next_local_4am_fixed_offset(local_4am + 1, offset),
                local_4am + 86_400
            );
        }

        // DST spring-forward at 02:00 UTC (local 02:00 -> 03:00, offset 0 -> +3600):
        // At 00:00 UTC (local 00:00), next 04:00 local is 03:00 UTC (3h away).
        let spring_2am = |t: u64| if t >= base_utc + 2 * 3600 { 3600 } else { 0 };
        assert_eq!(next_local_4am(base_utc, spring_2am), base_utc + 3 * 3600);
        // From previous day 04:00 local (04:00 UTC), full day is 23h.
        let prev_4am = base_utc - 20 * 3600;
        assert_eq!(next_local_4am(prev_4am, spring_2am), base_utc + 3 * 3600);

        // DST fall-back at 03:00 UTC (local 03:00 -> 02:00, offset 0 -> -3600):
        // At 00:00 UTC (local 00:00), next 04:00 local is 05:00 UTC (5h away).
        let fall_3am = |t: u64| if t >= base_utc + 3 * 3600 { -3600 } else { 0 };
        assert_eq!(next_local_4am(base_utc, fall_3am), base_utc + 5 * 3600);
        // Full day across fall-back (25h) is capped at 24h.
        assert_eq!(
            next_local_4am(prev_4am, fall_3am),
            prev_4am + MAX_DAY_KEY_LIFETIME_SECS
        );

        // DST gap skipping 04:00 (03:30 -> 04:30 at base_utc + 3.5h, offset 0 -> +3600).
        let gap_over_4am = |t: u64| if t >= base_utc + 12_600 { 3600 } else { 0 };
        assert_eq!(next_local_4am(base_utc, gap_over_4am), base_utc + 12_600);

        // DST fall-back repeating 04:00 (04:30 -> 03:30 at base_utc + 4.5h, offset 0 -> -3600).
        let repeat_4am = |t: u64| if t >= base_utc + 16_200 { -3600 } else { 0 };
        // Before first 04:00 -> hits first 04:00.
        assert_eq!(next_local_4am(base_utc, repeat_4am), base_utc + 4 * 3600);
        // During repeated 03:45 (at base_utc + 17_100, offset -3600) -> hits second 04:00 (18_000).
        assert_eq!(
            next_local_4am(base_utc + 17_100, repeat_4am),
            base_utc + 18_000
        );

        // DayIdentityManager: reader has no key, rules gate sending, timezone change does not
        // move saved expiry, name change keeps key, clock setback mints a new key, retired key
        // remains own for 6h after last message.
        let mut mgr = DayIdentityManager::new();
        assert!(!mgr.has_active_key(base_utc));
        assert_eq!(
            mgr.compose_message(base_utc, |_| 0, Some("Kite"), "hi"),
            Err(NearbyError::RulesNotAccepted)
        );
        mgr.accept_rules(RULES_VERSION);
        assert!(!mgr.has_active_key(base_utc));

        let id1 = id_from_hex("1111111111111111111111111111111111111111111111111111111111111111");
        let id2 = id_from_hex("2222222222222222222222222222222222222222222222222222222222222222");
        let id3 = id_from_hex("3333333333333333333333333333333333333333333333333333333333333333");
        let pub1 = id1.public_key();
        let pub2 = id2.public_key();
        let pub3 = id3.public_key();

        let (m1, rotated) = mgr
            .compose_message_with_identity(base_utc, |_| 0, Some("Kite"), "first", || Ok(id1))
            .unwrap();
        assert!(!rotated);
        assert_eq!(m1.author(), pub1);
        let fixed_exp = mgr.current.as_ref().unwrap().expires_at();
        assert_eq!(fixed_exp, base_utc + 4 * 3600);

        // Changing timezone offset does NOT move expiry.
        mgr.set_name("Moss").unwrap();
        let (m2, rotated) = mgr
            .compose_message_with_identity(
                base_utc + 60,
                |_| 19_800,
                None,
                "second",
                || panic!("must keep same key"),
            )
            .unwrap();
        assert!(!rotated);
        assert_eq!(m2.author(), pub1);
        assert_eq!(m2.name(), "Moss");
        assert_eq!(mgr.current.as_ref().unwrap().expires_at(), fixed_exp);

        // At 04:00 (fixed_exp), key rotates; old key stays own until last_used + 6h.
        let (m3, rotated) = mgr
            .compose_message_with_identity(fixed_exp, |_| 0, None, "morning", || Ok(id2))
            .unwrap();
        assert!(rotated);
        assert_eq!(m3.author(), pub2);
        assert!(mgr.is_own_author(&pub1));
        assert!(mgr.is_own_author(&pub2));
        assert_eq!(mgr.retired_count(), 1);

        // Still retained right before 6h after m2, deleted right at 6h.
        let drop_at = (base_utc + 60) + MESSAGE_LIFETIME_SECS;
        mgr.prune(drop_at - 1);
        assert!(mgr.is_own_author(&pub1));
        mgr.prune(drop_at);
        assert!(!mgr.is_own_author(&pub1));
        assert_eq!(mgr.retired_count(), 0);

        // Clock set back before current key's created_at rotates to a fresh key.
        let (_, rotated) = mgr
            .compose_message_with_identity(fixed_exp - 600, |_| 0, None, "back", || Ok(id3))
            .unwrap();
        assert!(rotated);
        assert_eq!(mgr.current_public_key(fixed_exp - 600), Some(pub3));
    }

    #[test]
    fn a_clock_far_behind_deletes_no_day_key() {
        // Both sides of 04:00, so there is a retired key and a current one.
        let start = 1_766_620_800_u64 + 3 * 3600;
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(RULES_VERSION);
        let (old, _) = mgr
            .compose_message(start, |_| 0, Some("Kite"), "one")
            .unwrap();
        let (new, _) = mgr
            .compose_message(start + 2 * 3600, |_| 0, None, "two")
            .unwrap();
        let behind = start - 30 * 24 * 3600;
        let mut back = DayIdentityManager::restore(&mgr.export(), Some(behind), &[]).unwrap();
        assert!(back.is_own_author(&old.author()) && back.is_own_author(&new.author()));
        // A new key for what is written under that clock; the others stay.
        let (wrong, rotated) = back.compose_message(behind, |_| 0, None, "three").unwrap();
        assert!(rotated);
        for author in [old.author(), new.author(), wrong.author()] {
            assert!(back.is_own_author(&author));
        }
        // With the clock right again their fixed ends count as before.
        back.prune(start + 2 * 3600 + MESSAGE_LIFETIME_SECS);
        assert!(!back.is_own_author(&new.author()));
    }

    #[test]
    fn drop_old_erases_keys_at_their_time_and_only_then() {
        let start = 1_766_620_800_u64 + 3 * 3600;
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(RULES_VERSION);
        let (note, _) = mgr
            .compose_message(start, |_| 0, Some("Kite"), "one")
            .unwrap();
        let author = note.author();
        // A clock set back leaves today's key as it is.
        assert!(!mgr.drop_old(start - 1));
        assert_eq!(mgr.current_public_key(start), Some(author));
        // At 04:00 the key ends but stays the person's own for its last note.
        assert!(!mgr.drop_old(start + 3600));
        assert_eq!(mgr.current_public_key(start + 3600), None);
        assert!(!mgr.drop_old(start + MESSAGE_LIFETIME_SECS - 1));
        assert!(mgr.is_own_author(&author));
        assert!(mgr.drop_old(start + MESSAGE_LIFETIME_SECS));
        assert!(!mgr.is_own_author(&author));
        assert!(!mgr.drop_old(start + MESSAGE_LIFETIME_SECS + 1));
        // The next note has a new key, and says so.
        let (_, rotated) = mgr
            .compose_message(start + 8 * 3600, |_| 0, None, "two")
            .unwrap();
        assert!(rotated);
        // A key that signed nothing goes at 04:00.
        let mut unused = DayIdentityManager::new();
        unused.ensure_key(start, |_| 0).unwrap();
        assert!(!unused.drop_old(start + 3599));
        assert!(unused.drop_old(start + 3600));
    }

    #[test]
    fn the_day_keys_are_not_restored_without_a_trusted_clock() {
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(RULES_VERSION);
        mgr.compose_message(1_766_620_800, |_| 0, Some("Kite"), "one")
            .unwrap();
        let refused = DayIdentityManager::restore(&mgr.export(), None, &[]);
        assert_eq!(refused.err(), Some(NearbyError::NoTrustedClock));
    }

    #[test]
    fn the_day_keys_survive_a_restart() {
        let midnight = 1_766_620_800_u64;
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(RULES_VERSION);
        let (old, _) = mgr
            .compose_message(midnight + 3 * 3600, |_| 0, Some("Kite"), "late")
            .unwrap();
        let (new, _) = mgr
            .compose_message(midnight + 5 * 3600, |_| 0, None, "early")
            .unwrap();
        let saved = mgr.export();

        let now = midnight + 6 * 3600;
        let mut back = DayIdentityManager::restore(&saved, Some(now), &[]).unwrap();
        assert!(back.rules_accepted());
        assert_eq!(back.suggested_name(), Some("Kite"));
        assert!(back.is_own_author(&old.author()) && back.is_own_author(&new.author()));
        assert_eq!(back.current_public_key(now), Some(new.author()));
        // The same name and signs for the rest of the day, with the same fixed end.
        let (next, rotated) = back
            .compose_message(now, |_| 19_800, None, "again")
            .unwrap();
        assert_eq!((next.author(), rotated), (new.author(), false));

        // After the keys are gone, the next one still counts as a new day.
        let later = midnight + 40 * 3600;
        let mut back = DayIdentityManager::restore(&saved, Some(later), &[]).unwrap();
        assert_eq!(back.retired_count(), 0);
        assert!(!back.is_own_author(&new.author()));
        assert!(back.compose_message(later, |_| 0, None, "next").unwrap().1);

        for cut in 0..saved.len() {
            assert!(DayIdentityManager::restore(&saved[..cut], Some(now), &[]).is_err());
        }
        let mut long = saved.to_vec();
        long.push(0);
        assert!(DayIdentityManager::restore(&long, Some(now), &[]).is_err());
        let mut other_version = saved.to_vec();
        other_version[0] = 9;
        assert!(DayIdentityManager::restore(&other_version, Some(now), &[]).is_err());
        let empty = DayIdentityManager::new().export();
        assert!(
            !DayIdentityManager::restore(&empty, Some(now), &[])
                .unwrap()
                .rules_accepted()
        );
    }

    #[test]
    fn the_new_day_is_told_after_a_night_without_writing() {
        let midnight = 1_766_620_800_u64;
        let mut mgr = DayIdentityManager::new();
        mgr.accept_rules(RULES_VERSION);
        let evening = midnight - 4 * 3600;
        let (first, rotated) = mgr
            .compose_message(evening, |_| 0, Some("Kite"), "evening")
            .unwrap();
        assert!(!rotated);
        let (next, rotated) = mgr
            .compose_message(midnight + 9 * 3600, |_| 0, None, "morning")
            .unwrap();
        assert_ne!(first.author(), next.author());
        assert!(rotated);
    }

    #[test]
    fn deterministic_wire_fuzz_smoke() {
        let mut state = 0xdead_beef_cafe_babe_u64;
        let mut next_u8 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) as u8
        };
        for i in 0..1_000_usize {
            let len = i % (MAX_MESSAGE_BYTES + 20);
            let data: Vec<u8> = (0..len).map(|_| next_u8()).collect();
            let _ = NearbyMessage::decode_verified(&data);
            let _ = message_id_from_wire(&data);
            if let Ok(s) = std::str::from_utf8(&data) {
                let _ = validate_name(s);
                let _ = validate_text(s);
            }
        }
    }
}
