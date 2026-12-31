//! E-121 pairing wire formats and cryptography (`NearbyInvite` and `PWP1` 4-step protocol).
//!
//! Pure crypto and binary codecs with no sockets or platform APIs.
//! Reference spec: `docs/contact-flow-and-settings-0.3.27-design.md` §1.5 A, B, D, F.
//! Independent Python vectors: `scripts/pair_reference.py`.

use crate::{
    Error, Identity, PublicKey, crypto, internet::records::InternetInvite, seal_anonymous,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use constant_time_eq::constant_time_eq;
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::Zeroizing;

// ---- NearbyInvite v1 constants -----------------------------------------------------------------

pub const NEARBY_INVITE_PREFIX: &str = "pathweft:contact-invite/1/";
pub const MAX_NEARBY_INVITE_CHARS: usize = 512;
pub const NEARBY_INVITE_VERSION: u8 = 1;
/// Passed to [`Identity::sign`] / [`PublicKey::verify`], which appends the `\0` separator.
pub const NEARBY_INVITE_DOMAIN: &[u8] = b"pathweft/contact-invite/v1";

// ---- InternetInvite / App Link helpers ---------------------------------------------------------

pub const INVITE_LINK_PREFIX: &str = "https://pathweft.com/i#";
pub const MAX_INTERNET_INVITE_CHARS: usize = 4096;

pub const MAX_INVITE_LIFETIME_SECS: u64 = 86_400;
pub const CLOCK_SKEW_SECS: u64 = 900;

// ---- PWP1 frame constants ----------------------------------------------------------------------

pub const PWP1_MAGIC: &[u8; 4] = b"PWP1";
pub const PWP1_VERSION: u8 = 1;
pub const PWP1_HEADER_LEN: usize = 16; // magic(4) + version(1) + kind(1) + tag(8) + sealed_len(2)

pub const PAIR_REQUEST_INNER_LEN: usize = 768;
pub const PAIR_CHALLENGE_INNER_LEN: usize = 192;
pub const PAIR_CONFIRM_INNER_LEN: usize = 768;
pub const PAIR_ACK_INNER_LEN: usize = 128;

pub const SEAL_OVERHEAD: usize = 48;

pub const PAIR_REQUEST_SEALED_LEN: usize = PAIR_REQUEST_INNER_LEN + SEAL_OVERHEAD; // 816
pub const PAIR_CHALLENGE_SEALED_LEN: usize = PAIR_CHALLENGE_INNER_LEN + SEAL_OVERHEAD; // 240
pub const PAIR_CONFIRM_SEALED_LEN: usize = PAIR_CONFIRM_INNER_LEN + SEAL_OVERHEAD; // 816
pub const PAIR_ACK_SEALED_LEN: usize = PAIR_ACK_INNER_LEN + SEAL_OVERHEAD; // 176

pub const MAX_PAIR_NAME_BYTES: usize = 32;
pub const MAX_PAIR_DESC_BYTES: usize = 512;

// ---- Domain-separation constants ---------------------------------------------------------------

/// SHA-256 / HMAC-SHA256 domains include the trailing `\0` directly.
pub const PAIR_REQ_TAG_DOMAIN: &[u8] = b"pathweft/pair-req-tag/v1\0";
pub const PAIR_CHALLENGE_TAG_DOMAIN: &[u8] = b"pathweft/pair-challenge-tag/v1\0";
pub const PAIR_CONFIRM_TAG_DOMAIN: &[u8] = b"pathweft/pair-confirm-tag/v1\0";
pub const PAIR_ACK_TAG_DOMAIN: &[u8] = b"pathweft/pair-ack-tag/v1\0";

pub const PAIR_REQ_HMAC_DOMAIN: &[u8] = b"pathweft/pair-req-hmac/v1\0";
pub const PAIR_REQ_HASH_DOMAIN: &[u8] = b"pathweft/pair-req-hash/v1\0";
pub const PAIR_MATCH_DOMAIN: &[u8] = b"pathweft/pair-match/v1\0";

/// Ed25519 domains omit `\0` because [`Identity::sign`] / [`PublicKey::verify`] appends it.
pub const PAIR_REQ_SIG_DOMAIN: &[u8] = b"pathweft/pair-req-sig/v1";
pub const PAIR_CHALLENGE_SIG_DOMAIN: &[u8] = b"pathweft/pair-challenge-sig/v1";
pub const PAIR_CONFIRM_SIG_DOMAIN: &[u8] = b"pathweft/pair-confirm-sig/v1";

const ZERO32: [u8; 32] = [0_u8; 32];
const NEARBY_INVITE_MIN_BYTES: usize = 1 + 64 + 32 + 8 + 8 + 32 + 1 + 64; // 210
const NEARBY_INVITE_MAX_BYTES: usize = NEARBY_INVITE_MIN_BYTES + MAX_PAIR_NAME_BYTES; // 242

// ---- Shared validation helpers -----------------------------------------------------------------

fn is_hidden_or_control(c: char) -> bool {
    c.is_control()
        || matches!(
            c as u32,
            0x00AD
                | 0x061C
                | 0x115F
                | 0x1160
                | 0x200B
                | 0x200E
                | 0x200F
                | 0x2028
                | 0x2029
                | 0x3164
                | 0xFEFF
                | 0xFFA0
                | 0x202A..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x2069
        )
}

fn validate_pair_name(name: &str) -> Result<(), Error> {
    if name.len() > MAX_PAIR_NAME_BYTES {
        return Err(Error::InvalidPair("name exceeds 32 UTF-8 bytes"));
    }
    if name.chars().any(is_hidden_or_control) {
        return Err(Error::InvalidPair(
            "name contains control or hidden formatting characters",
        ));
    }
    Ok(())
}

fn sanitize_name(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\n' | '\t' => out.push(' '),
            c if is_hidden_or_control(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn clean_claimed_name(value: &str) -> Option<String> {
    let out = sanitize_name(value);
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Clean a person's own name for the pairing wire formats and cut it to at most 32 UTF-8 bytes
/// at a character boundary. Never fails and never leaves a hidden or control character, so a
/// long or unusual own name cannot make pairing or invite creation fail.
pub fn clean_own_name(value: &str) -> String {
    let cleaned = sanitize_name(value);
    let mut out = String::with_capacity(MAX_PAIR_NAME_BYTES);
    for c in cleaned.trim().chars() {
        if out.len() + c.len_utf8() > MAX_PAIR_NAME_BYTES {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_owned()
}

fn check_secret_nonzero(secret: &[u8; 32]) -> Result<(), Error> {
    if constant_time_eq(secret, &ZERO32) {
        return Err(Error::InvalidPair("pairing secret must not be all zero"));
    }
    Ok(())
}

/// Strictly require an `InternetInvite` secret to be present and non-zero.
pub fn require_nonzero_secret(secret: Option<&Zeroizing<[u8; 32]>>) -> Result<&[u8; 32], Error> {
    let bytes: &[u8; 32] = secret
        .map(|s| &**s)
        .ok_or(Error::InvalidPair("pairing secret is required"))?;
    check_secret_nonzero(bytes)?;
    Ok(bytes)
}

fn check_zero_padding(padding: &[u8]) -> Result<(), Error> {
    if padding.iter().any(|&b| b != 0) {
        return Err(Error::InvalidPair("non-zero padding byte in PWP1 frame"));
    }
    Ok(())
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(Error::InvalidPair("buffer length overflow"))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or(Error::InvalidPair("truncated pairing frame"))?;
        self.pos = end;
        Ok(slice)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.take(N)?
            .try_into()
            .map_err(|_| Error::InvalidPair("truncated pairing frame"))
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.array::<1>()?[0])
    }

    fn u16_be(&mut self) -> Result<u16, Error> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u64_be(&mut self) -> Result<u64, Error> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    fn rest(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }
}

// ---- NearbyInvite v1 ---------------------------------------------------------------------------

/// Offline / nearby-only signed contact invite (`pathweft:contact-invite/1/<base64url>`).
#[derive(Clone, PartialEq, Eq)]
pub struct NearbyInvite {
    pub identity: PublicKey,
    pub invite_id: [u8; 32],
    pub created: u64,
    pub expires: u64,
    pub secret: Zeroizing<[u8; 32]>,
    pub name: String,
}

impl fmt::Debug for NearbyInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NearbyInvite")
            .field("identity", &self.identity)
            .field("invite_id", &hex::encode(self.invite_id))
            .field("created", &self.created)
            .field("expires", &self.expires)
            .field("secret", &"<redacted>")
            .field("name", &self.name)
            .finish()
    }
}

impl NearbyInvite {
    fn check_structure(&self) -> Result<(), Error> {
        check_secret_nonzero(&self.secret)?;
        if self.created == 0 {
            if self.expires != 0 {
                return Err(Error::InvalidPair(
                    "clockless invite must have expires set to 0",
                ));
            }
        } else if self.expires <= self.created
            || self.expires - self.created > MAX_INVITE_LIFETIME_SECS
        {
            return Err(Error::InvalidPair(
                "invite expiry must be within 24 hours after creation",
            ));
        }
        validate_pair_name(&self.name)?;
        Ok(())
    }

    /// Encode and sign this invite with `id` (must match `self.identity`).
    pub fn sign(&self, id: &Identity) -> Result<Zeroizing<Vec<u8>>, Error> {
        self.check_structure()?;
        if id.public_key() != self.identity {
            return Err(Error::InvalidPair(
                "signing identity does not match invite identity",
            ));
        }
        let name_bytes = self.name.as_bytes();
        let body_len = 1 + 64 + 32 + 8 + 8 + 32 + 1 + name_bytes.len();
        let mut out = Zeroizing::new(Vec::with_capacity(body_len + 64));
        out.push(NEARBY_INVITE_VERSION);
        out.extend_from_slice(&self.identity.to_bytes());
        out.extend_from_slice(&self.invite_id);
        out.extend_from_slice(&self.created.to_be_bytes());
        out.extend_from_slice(&self.expires.to_be_bytes());
        out.extend_from_slice(&*self.secret);
        out.push(name_bytes.len() as u8);
        out.extend_from_slice(name_bytes);
        let sig = id.sign(NEARBY_INVITE_DOMAIN, &out)?;
        out.extend_from_slice(&sig);
        Ok(out)
    }

    /// Export as `pathweft:contact-invite/1/<base64url>` (strictly within `MAX_NEARBY_INVITE_CHARS`).
    pub fn export(&self, id: &Identity) -> Result<Zeroizing<String>, Error> {
        let raw = self.sign(id)?;
        let mut text = Zeroizing::new(String::with_capacity(MAX_NEARBY_INVITE_CHARS));
        text.push_str(NEARBY_INVITE_PREFIX);
        URL_SAFE_NO_PAD.encode_string(&*raw, &mut text);
        if text.len() > MAX_NEARBY_INVITE_CHARS {
            return Err(Error::InvalidPair("encoded nearby invite is too long"));
        }
        Ok(text)
    }

    /// Decode and verify a binary `NearbyInvite` without checking against caller's wall clock.
    pub fn decode_without_clock(bytes: &[u8]) -> Result<Self, Error> {
        if !(NEARBY_INVITE_MIN_BYTES..=NEARBY_INVITE_MAX_BYTES).contains(&bytes.len()) {
            return Err(Error::InvalidPair("invalid nearby invite byte length"));
        }
        let body = &bytes[..bytes.len() - 64];
        let sig: [u8; 64] = bytes[bytes.len() - 64..]
            .try_into()
            .map_err(|_| Error::InvalidPair("invalid nearby invite signature length"))?;
        let mut cur = Cursor::new(body);
        if cur.byte()? != NEARBY_INVITE_VERSION {
            return Err(Error::InvalidPair("unsupported nearby invite version"));
        }
        let identity = PublicKey::from_bytes(&cur.array()?)?;
        let invite_id = cur.array()?;
        let created = cur.u64_be()?;
        let expires = cur.u64_be()?;
        let secret = Zeroizing::new(cur.array()?);
        let name_len = usize::from(cur.byte()?);
        if name_len > MAX_PAIR_NAME_BYTES {
            return Err(Error::InvalidPair("name exceeds 32 UTF-8 bytes"));
        }
        let name_bytes = cur.take(name_len)?;
        if !cur.rest().is_empty() {
            return Err(Error::InvalidPair("trailing bytes in nearby invite"));
        }
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| Error::InvalidPair("nearby invite name is not valid UTF-8"))?
            .to_owned();
        let invite = Self {
            identity,
            invite_id,
            created,
            expires,
            secret,
            name,
        };
        invite.check_structure()?;
        if !invite.identity.verify(NEARBY_INVITE_DOMAIN, body, &sig) {
            return Err(Error::InvalidPair("nearby invite signature is invalid"));
        }
        Ok(invite)
    }

    /// Import `pathweft:contact-invite/1/<base64url>` without checking against caller's wall clock.
    pub fn import_without_clock(text: &str) -> Result<Self, Error> {
        if text.len() > MAX_NEARBY_INVITE_CHARS {
            return Err(Error::InvalidPair("nearby invite text is too long"));
        }
        let body = text
            .strip_prefix(NEARBY_INVITE_PREFIX)
            .ok_or(Error::InvalidPair("not a version 1 nearby contact invite"))?;
        let bytes = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(body)
                .map_err(|_| Error::InvalidPair("invalid nearby invite base64url"))?,
        );
        Self::decode_without_clock(&bytes)
    }

    /// Check expiry against `now` (Unix seconds). Clockless invites (`created == 0`) pass here
    /// and are enforced via local monotonic TTL on the invite creator's device.
    pub fn check_expiry(&self, now: u64) -> Result<(), Error> {
        if self.created == 0 {
            return Ok(());
        }
        if self.created > now.saturating_add(CLOCK_SKEW_SECS) || self.expires <= now {
            return Err(Error::InvalidPair(
                "nearby invite is expired or not yet valid",
            ));
        }
        Ok(())
    }
}

// ---- Clock-independent InternetInvite helpers --------------------------------------------------

fn peek_internet_invite_created(bytes: &[u8]) -> Result<u64, Error> {
    if !(129..=1600).contains(&bytes.len()) {
        return Err(Error::InvalidPair("invalid internet invite length"));
    }
    let body = &bytes[..bytes.len() - 64];
    let mut cur = Cursor::new(body);
    if cur.byte()? != 1 {
        return Err(Error::InvalidPair("unsupported internet invite version"));
    }
    cur.take(64)?; // identity
    cur.take(32)?; // invite_id
    cur.take(32)?; // dedicated_inbox_key
    let relay_count = cur.byte()?;
    if !(1..=5).contains(&relay_count) {
        return Err(Error::InvalidPair("invalid internet invite relay count"));
    }
    for _ in 0..relay_count {
        let len = usize::from(cur.u16_be()?);
        if len > 255 {
            return Err(Error::InvalidPair("internet invite relay URL too long"));
        }
        cur.take(len)?;
    }
    if cur.byte()? != 1 {
        return Err(Error::InvalidPair("unsupported internet invite record tag"));
    }
    cur.take(2)?; // capabilities
    cur.u64_be()
}

/// Decode and verify an `InternetInvite` v1 without rejecting on the caller's wall clock,
/// and strictly enforce that its secret is present and non-zero.
pub fn decode_internet_invite_without_clock(
    bytes: &[u8],
) -> Result<(InternetInvite, Zeroizing<[u8; 32]>), Error> {
    let created = peek_internet_invite_created(bytes)?;
    let invite = InternetInvite::decode(bytes, created)
        .map_err(|_| Error::InvalidPair("invalid internet invite"))?;
    let secret = Zeroizing::new(*require_nonzero_secret(invite.secret.as_ref())?);
    Ok((invite, secret))
}

fn is_url_safe_b64_token(body: &str) -> bool {
    !body.is_empty()
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_name(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let raw = value.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            if i + 2 >= raw.len() {
                return None;
            }
            let hi = hex_nibble(raw[i + 1])?;
            let lo = hex_nibble(raw[i + 2])?;
            bytes.push((hi << 4) | lo);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    // Character (code point) limit like InviteLink.kt `percentDecodeName` / `Contacts.MAX_NAME`.
    if decoded.chars().count() > MAX_PAIR_NAME_BYTES {
        return None;
    }
    clean_claimed_name(&decoded)
}

/// Build the unified `https://pathweft.com/i#...` link from a base64url invite body and the
/// phone's own cleaned name. The name is percent-encoded UTF-8; an empty name is omitted.
pub fn build_internet_link(token_body: &str, name: &str) -> String {
    let name = clean_own_name(name);
    let mut out = String::from(INVITE_LINK_PREFIX);
    if !name.is_empty() {
        out.push_str("n=");
        for byte in name.as_bytes() {
            let keep = byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~');
            if keep {
                out.push(*byte as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(out, "%{byte:02X}");
            }
        }
        out.push('&');
    }
    out.push_str("i=");
    out.push_str(token_body);
    out
}

/// Extract `(base64url_body, optional_untrusted_claimed_name)` from
/// `https://pathweft.com/i#...`.
pub fn extract_invite_link_parts(text: &str) -> Option<(&str, Option<String>)> {
    if text.len() > MAX_INTERNET_INVITE_CHARS {
        return None;
    }
    let fragment = text.strip_prefix(INVITE_LINK_PREFIX)?;
    if fragment.is_empty()
        || fragment
            .chars()
            .any(|c| c <= ' ' || c == '\x7f' || c == '#' || c == '?' || c == '\\')
    {
        return None;
    }
    let mut parts = fragment.split('&');
    let mut seen_name = false;
    let mut name: Option<String> = None;
    let mut body: Option<&str> = None;
    for count in 0.. {
        let Some(part) = parts.next() else {
            break;
        };
        if count >= 2 {
            return None;
        }
        let (key, value) = part.split_once('=')?;
        if key.is_empty() || value.contains('=') {
            return None;
        }
        match key {
            "n" => {
                if seen_name {
                    return None;
                }
                seen_name = true;
                name = Some(percent_decode_name(value)?);
            }
            "i" => {
                if body.is_some()
                    || !is_url_safe_b64_token(value)
                    || INVITE_LINK_PREFIX.len() + 2 + value.len() > MAX_INTERNET_INVITE_CHARS
                {
                    return None;
                }
                body = Some(value);
            }
            _ => return None,
        }
    }
    Some((body?, name))
}

/// Import a `https://pathweft.com/i#...` link without rejecting on the caller's wall clock,
/// and strictly requiring a non-zero secret.
pub fn import_internet_invite_without_clock(
    text: &str,
) -> Result<(InternetInvite, Zeroizing<[u8; 32]>), Error> {
    let (body, _) = extract_invite_link_parts(text)
        .ok_or(Error::InvalidPair("invalid internet invite or link"))?;
    let bytes = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| Error::InvalidPair("invalid internet invite base64url"))?,
    );
    decode_internet_invite_without_clock(&bytes)
}

// ---- PWP1 outer framing ------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PairFrameKind {
    Request = 1,
    Challenge = 2,
    Confirm = 3,
    Ack = 4,
}

impl PairFrameKind {
    pub const fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Request),
            2 => Some(Self::Challenge),
            3 => Some(Self::Confirm),
            4 => Some(Self::Ack),
            _ => None,
        }
    }

    pub const fn inner_len(self) -> usize {
        match self {
            Self::Request => PAIR_REQUEST_INNER_LEN,
            Self::Challenge => PAIR_CHALLENGE_INNER_LEN,
            Self::Confirm => PAIR_CONFIRM_INNER_LEN,
            Self::Ack => PAIR_ACK_INNER_LEN,
        }
    }

    pub const fn sealed_len(self) -> usize {
        match self {
            Self::Request => PAIR_REQUEST_SEALED_LEN,
            Self::Challenge => PAIR_CHALLENGE_SEALED_LEN,
            Self::Confirm => PAIR_CONFIRM_SEALED_LEN,
            Self::Ack => PAIR_ACK_SEALED_LEN,
        }
    }

    pub const fn total_len(self) -> usize {
        PWP1_HEADER_LEN + self.sealed_len()
    }
}

/// Outer `PWP1` wire frame carrying an anonymously sealed, fixed-size inner message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pwp1Frame {
    pub kind: PairFrameKind,
    pub tag: [u8; 8],
    pub sealed: Vec<u8>,
}

impl Pwp1Frame {
    /// Fast O(1) header and exact frame-length validation before any asymmetric crypto.
    pub fn peek_header(bytes: &[u8]) -> Result<(PairFrameKind, [u8; 8]), Error> {
        if bytes.len() < PWP1_HEADER_LEN {
            return Err(Error::InvalidPair("truncated PWP1 header"));
        }
        if &bytes[0..4] != PWP1_MAGIC {
            return Err(Error::InvalidPair("invalid PWP1 magic"));
        }
        if bytes[4] != PWP1_VERSION {
            return Err(Error::InvalidPair("unsupported PWP1 version"));
        }
        let kind = PairFrameKind::from_byte(bytes[5])
            .ok_or(Error::InvalidPair("unknown PWP1 frame kind"))?;
        let tag: [u8; 8] = bytes[6..14]
            .try_into()
            .map_err(|_| Error::InvalidPair("invalid PWP1 tag"))?;
        let sealed_len = usize::from(u16::from_be_bytes([bytes[14], bytes[15]]));
        if sealed_len != kind.sealed_len() {
            return Err(Error::InvalidPair("PWP1 sealed length mismatch"));
        }
        if bytes.len() != kind.total_len() {
            return Err(Error::InvalidPair("PWP1 frame total length mismatch"));
        }
        Ok((kind, tag))
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let expected_sealed = self.kind.sealed_len();
        if self.sealed.len() != expected_sealed {
            return Err(Error::InvalidPair("PWP1 sealed payload length mismatch"));
        }
        let mut out = Vec::with_capacity(self.kind.total_len());
        out.extend_from_slice(PWP1_MAGIC);
        out.push(PWP1_VERSION);
        out.push(self.kind as u8);
        out.extend_from_slice(&self.tag);
        out.extend_from_slice(&(expected_sealed as u16).to_be_bytes());
        out.extend_from_slice(&self.sealed);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let (kind, tag) = Self::peek_header(bytes)?;
        Ok(Self {
            kind,
            tag,
            sealed: bytes[PWP1_HEADER_LEN..].to_vec(),
        })
    }
}

// ---- Link-bound routing tags & crypto derivations ----------------------------------------------

fn tag8(domain: &[u8], parts: &[&[u8]]) -> [u8; 8] {
    let mut hash = Sha256::new();
    hash.update(domain);
    for part in parts {
        hash.update(part);
    }
    let digest = hash.finalize();
    let mut out = [0_u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

pub fn request_tag(
    invite_id: &[u8; 32],
    secret: &[u8; 32],
    link_binding: &[u8; 32],
) -> Result<[u8; 8], Error> {
    check_secret_nonzero(secret)?;
    Ok(tag8(
        PAIR_REQ_TAG_DOMAIN,
        &[invite_id, secret, link_binding],
    ))
}

pub fn challenge_tag(
    invite_id: &[u8; 32],
    secret: &[u8; 32],
    nonce_a: &[u8; 16],
    link_binding: &[u8; 32],
) -> Result<[u8; 8], Error> {
    check_secret_nonzero(secret)?;
    Ok(tag8(
        PAIR_CHALLENGE_TAG_DOMAIN,
        &[invite_id, secret, nonce_a, link_binding],
    ))
}

pub fn confirm_tag(
    invite_id: &[u8; 32],
    secret: &[u8; 32],
    nonce_a: &[u8; 16],
    link_binding: &[u8; 32],
) -> Result<[u8; 8], Error> {
    check_secret_nonzero(secret)?;
    Ok(tag8(
        PAIR_CONFIRM_TAG_DOMAIN,
        &[invite_id, secret, nonce_a, link_binding],
    ))
}

pub fn ack_tag(
    invite_id: &[u8; 32],
    secret: &[u8; 32],
    nonce_a: &[u8; 16],
    nonce_b: &[u8; 16],
    link_binding: &[u8; 32],
) -> Result<[u8; 8], Error> {
    check_secret_nonzero(secret)?;
    Ok(tag8(
        PAIR_ACK_TAG_DOMAIN,
        &[invite_id, secret, nonce_a, nonce_b, link_binding],
    ))
}

/// Constant-time 8-byte routing tag comparison.
pub fn tag_eq(a: &[u8; 8], b: &[u8; 8]) -> bool {
    constant_time_eq(a, b)
}

pub fn pair_req_hmac(
    secret: &[u8; 32],
    invite_id: &[u8; 32],
    b_pk: &PublicKey,
    a_pk: &PublicKey,
    nonce_a: &[u8; 16],
) -> Result<[u8; 32], Error> {
    check_secret_nonzero(secret)?;
    let mut msg = Vec::with_capacity(PAIR_REQ_HMAC_DOMAIN.len() + 32 + 64 + 64 + 16);
    msg.extend_from_slice(PAIR_REQ_HMAC_DOMAIN);
    msg.extend_from_slice(invite_id);
    msg.extend_from_slice(&b_pk.to_bytes());
    msg.extend_from_slice(&a_pk.to_bytes());
    msg.extend_from_slice(nonce_a);
    let mac = crypto::hmac_sha256(secret, &msg)?;
    Ok(*mac)
}

pub fn pair_req_hash(inner_768: &[u8; PAIR_REQUEST_INNER_LEN]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(PAIR_REQ_HASH_DOMAIN);
    hash.update(inner_768);
    hash.finalize().into()
}

pub fn match_code(
    secret: &[u8; 32],
    invite_id: &[u8; 32],
    b_pk: &PublicKey,
    a_pk: &PublicKey,
    req_hash: &[u8; 32],
    nonce_b: &[u8; 16],
) -> Result<u32, Error> {
    check_secret_nonzero(secret)?;
    let mut msg = Vec::with_capacity(PAIR_MATCH_DOMAIN.len() + 32 + 64 + 64 + 32 + 16);
    msg.extend_from_slice(PAIR_MATCH_DOMAIN);
    msg.extend_from_slice(invite_id);
    msg.extend_from_slice(&b_pk.to_bytes());
    msg.extend_from_slice(&a_pk.to_bytes());
    msg.extend_from_slice(req_hash);
    msg.extend_from_slice(nonce_b);
    let mac = crypto::hmac_sha256(secret, &msg)?;
    let value = u32::from_be_bytes([mac[0], mac[1], mac[2], mac[3]]);
    Ok(value % 1_000_000)
}

pub fn format_match_code(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

/// Compare user-typed match digits (allowing ASCII spaces) against `expected` in constant time.
pub fn verify_match_code_digits(expected: u32, typed: &str) -> bool {
    if expected >= 1_000_000 {
        return false;
    }
    let mut digits = [0_u8; 6];
    let mut count = 0_usize;
    for b in typed.bytes() {
        if b == b' ' {
            continue;
        }
        if !b.is_ascii_digit() || count >= 6 {
            return false;
        }
        digits[count] = b;
        count += 1;
    }
    if count != 6 {
        return false;
    }
    let expected_str = format!("{expected:06}");
    constant_time_eq(expected_str.as_bytes(), &digits)
}

// ---- Signature input helpers -------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn req_sig_input(
    invite_id: &[u8; 32],
    b_pk: &PublicKey,
    a_pk: &PublicKey,
    nonce_a: &[u8; 16],
    qr_proof: &[u8; 32],
    a_name: &str,
    a_desc: &[u8],
    link_binding: &[u8; 32],
) -> Vec<u8> {
    let desc_hash = Sha256::digest(a_desc);
    let mut msg = Vec::with_capacity(32 + 64 + 64 + 16 + 32 + 1 + a_name.len() + 32 + 32);
    msg.extend_from_slice(invite_id);
    msg.extend_from_slice(&b_pk.to_bytes());
    msg.extend_from_slice(&a_pk.to_bytes());
    msg.extend_from_slice(nonce_a);
    msg.extend_from_slice(qr_proof);
    msg.push(a_name.len() as u8);
    msg.extend_from_slice(a_name.as_bytes());
    msg.extend_from_slice(&desc_hash);
    msg.extend_from_slice(link_binding);
    msg
}

fn challenge_sig_input(
    invite_id: &[u8; 32],
    b_pk: &PublicKey,
    a_pk: &PublicKey,
    req_hash: &[u8; 32],
    nonce_b: &[u8; 16],
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(32 + 64 + 64 + 32 + 16);
    msg.extend_from_slice(invite_id);
    msg.extend_from_slice(&b_pk.to_bytes());
    msg.extend_from_slice(&a_pk.to_bytes());
    msg.extend_from_slice(req_hash);
    msg.extend_from_slice(nonce_b);
    msg
}

fn confirm_sig_input(
    invite_id: &[u8; 32],
    b_pk: &PublicKey,
    a_pk: &PublicKey,
    req_hash: &[u8; 32],
    nonce_b: &[u8; 16],
    b_desc: &[u8],
) -> Vec<u8> {
    let desc_hash = Sha256::digest(b_desc);
    let mut msg = Vec::with_capacity(32 + 64 + 64 + 32 + 16 + 32);
    msg.extend_from_slice(invite_id);
    msg.extend_from_slice(&b_pk.to_bytes());
    msg.extend_from_slice(&a_pk.to_bytes());
    msg.extend_from_slice(req_hash);
    msg.extend_from_slice(nonce_b);
    msg.extend_from_slice(&desc_hash);
    msg
}

// ---- Step 1: PairRequest -----------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct PairRequest {
    pub invite_id: [u8; 32],
    pub nonce_a: [u8; 16],
    pub a_pk: PublicKey,
    pub a_name: String,
    pub a_desc: Vec<u8>,
    pub qr_proof: [u8; 32],
    pub sig_a: [u8; 64],
}

impl fmt::Debug for PairRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairRequest")
            .field("invite_id", &hex::encode(self.invite_id))
            .field("nonce_a", &"<redacted>")
            .field("a_pk", &"<redacted>")
            .field("a_name", &"<redacted>")
            .field("a_desc_len", &self.a_desc.len())
            .field("qr_proof", &"<redacted>")
            .field("sig_a", &"<redacted>")
            .finish()
    }
}

impl PairRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        a_id: &Identity,
        b_pk: &PublicKey,
        invite_id: [u8; 32],
        secret: &[u8; 32],
        nonce_a: [u8; 16],
        a_name: String,
        a_desc: Vec<u8>,
        link_binding: &[u8; 32],
    ) -> Result<(Self, [u8; PAIR_REQUEST_INNER_LEN], [u8; 32]), Error> {
        let a_pk = a_id.public_key();
        if a_pk == *b_pk {
            return Err(Error::InvalidPair("cannot pair an identity with itself"));
        }
        check_secret_nonzero(secret)?;
        validate_pair_name(&a_name)?;
        if a_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let qr_proof = pair_req_hmac(secret, &invite_id, b_pk, &a_pk, &nonce_a)?;
        let sig_input = req_sig_input(
            &invite_id,
            b_pk,
            &a_pk,
            &nonce_a,
            &qr_proof,
            &a_name,
            &a_desc,
            link_binding,
        );
        let sig_a = a_id.sign(PAIR_REQ_SIG_DOMAIN, &sig_input)?;
        let req = Self {
            invite_id,
            nonce_a,
            a_pk,
            a_name,
            a_desc,
            qr_proof,
            sig_a,
        };
        let inner = req.encode_inner()?;
        let req_hash = pair_req_hash(&inner);
        Ok((req, inner, req_hash))
    }

    pub fn encode_inner(&self) -> Result<[u8; PAIR_REQUEST_INNER_LEN], Error> {
        validate_pair_name(&self.a_name)?;
        if self.a_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let mut out = [0_u8; PAIR_REQUEST_INNER_LEN];
        let mut pos = 0;
        out[pos] = PWP1_VERSION;
        pos += 1;
        out[pos..pos + 32].copy_from_slice(&self.invite_id);
        pos += 32;
        out[pos..pos + 16].copy_from_slice(&self.nonce_a);
        pos += 16;
        out[pos..pos + 64].copy_from_slice(&self.a_pk.to_bytes());
        pos += 64;
        out[pos] = self.a_name.len() as u8;
        pos += 1;
        out[pos..pos + self.a_name.len()].copy_from_slice(self.a_name.as_bytes());
        pos += self.a_name.len();
        out[pos..pos + 2].copy_from_slice(&(self.a_desc.len() as u16).to_be_bytes());
        pos += 2;
        out[pos..pos + self.a_desc.len()].copy_from_slice(&self.a_desc);
        pos += self.a_desc.len();
        out[pos..pos + 32].copy_from_slice(&self.qr_proof);
        pos += 32;
        out[pos..pos + 64].copy_from_slice(&self.sig_a);
        Ok(out)
    }

    /// Decode a 768-byte inner `PairRequest` with strict zero-padding checks.
    /// Returns `(request, req_hash)`.
    pub fn decode_inner(bytes: &[u8]) -> Result<(Self, [u8; 32]), Error> {
        let exact: &[u8; PAIR_REQUEST_INNER_LEN] = bytes
            .try_into()
            .map_err(|_| Error::InvalidPair("PairRequest inner length must be 768 bytes"))?;
        let mut cur = Cursor::new(exact);
        if cur.byte()? != PWP1_VERSION {
            return Err(Error::InvalidPair("unsupported PairRequest version"));
        }
        let invite_id = cur.array()?;
        let nonce_a = cur.array()?;
        let a_pk = PublicKey::from_bytes(&cur.array()?)?;
        let a_name_len = usize::from(cur.byte()?);
        if a_name_len > MAX_PAIR_NAME_BYTES {
            return Err(Error::InvalidPair("name exceeds 32 UTF-8 bytes"));
        }
        let a_name = std::str::from_utf8(cur.take(a_name_len)?)
            .map_err(|_| Error::InvalidPair("PairRequest name is not valid UTF-8"))?
            .to_owned();
        validate_pair_name(&a_name)?;
        let a_desc_len = usize::from(cur.u16_be()?);
        if a_desc_len > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let a_desc = cur.take(a_desc_len)?.to_vec();
        let qr_proof = cur.array()?;
        let sig_a = cur.array()?;
        check_zero_padding(cur.rest())?;
        let req_hash = pair_req_hash(exact);
        Ok((
            Self {
                invite_id,
                nonce_a,
                a_pk,
                a_name,
                a_desc,
                qr_proof,
                sig_a,
            },
            req_hash,
        ))
    }

    pub fn verify(
        &self,
        b_pk: &PublicKey,
        secret: &[u8; 32],
        link_binding: &[u8; 32],
    ) -> Result<(), Error> {
        check_secret_nonzero(secret)?;
        if self.a_pk == *b_pk {
            return Err(Error::InvalidPair("cannot pair an identity with itself"));
        }
        validate_pair_name(&self.a_name)?;
        if self.a_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let expected_proof =
            pair_req_hmac(secret, &self.invite_id, b_pk, &self.a_pk, &self.nonce_a)?;
        if !constant_time_eq(&expected_proof, &self.qr_proof) {
            return Err(Error::InvalidPair("PairRequest qr_proof mismatch"));
        }
        let sig_input = req_sig_input(
            &self.invite_id,
            b_pk,
            &self.a_pk,
            &self.nonce_a,
            &self.qr_proof,
            &self.a_name,
            &self.a_desc,
            link_binding,
        );
        if !self
            .a_pk
            .verify(PAIR_REQ_SIG_DOMAIN, &sig_input, &self.sig_a)
        {
            return Err(Error::InvalidPair("PairRequest signature is invalid"));
        }
        Ok(())
    }

    pub fn seal_frame(
        &self,
        b_pk: PublicKey,
        secret: &[u8; 32],
        link_binding: &[u8; 32],
    ) -> Result<Vec<u8>, Error> {
        let inner = self.encode_inner()?;
        let tag = request_tag(&self.invite_id, secret, link_binding)?;
        let sealed = seal_anonymous(b_pk, &inner)?;
        Pwp1Frame {
            kind: PairFrameKind::Request,
            tag,
            sealed,
        }
        .encode()
    }

    pub fn open_frame(b_id: &Identity, frame: &Pwp1Frame) -> Result<(Self, [u8; 32]), Error> {
        if frame.kind != PairFrameKind::Request {
            return Err(Error::InvalidPair("expected PairRequest frame"));
        }
        let plain = b_id.open_anonymous(&frame.sealed)?;
        Self::decode_inner(&plain)
    }
}

// ---- Step 2: PairChallenge ---------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct PairChallenge {
    pub invite_id: [u8; 32],
    pub req_hash: [u8; 32],
    pub nonce_b: [u8; 16],
    pub sig_b: [u8; 64],
}

impl fmt::Debug for PairChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairChallenge")
            .field("invite_id", &hex::encode(self.invite_id))
            .field("req_hash", &hex::encode(self.req_hash))
            .field("nonce_b", &"<redacted>")
            .field("sig_b", &"<redacted>")
            .finish()
    }
}

impl PairChallenge {
    pub fn build(
        b_id: &Identity,
        a_pk: &PublicKey,
        invite_id: [u8; 32],
        req_hash: [u8; 32],
        nonce_b: [u8; 16],
    ) -> Result<(Self, [u8; PAIR_CHALLENGE_INNER_LEN]), Error> {
        let b_pk = b_id.public_key();
        let sig_input = challenge_sig_input(&invite_id, &b_pk, a_pk, &req_hash, &nonce_b);
        let sig_b = b_id.sign(PAIR_CHALLENGE_SIG_DOMAIN, &sig_input)?;
        let challenge = Self {
            invite_id,
            req_hash,
            nonce_b,
            sig_b,
        };
        let inner = challenge.encode_inner();
        Ok((challenge, inner))
    }

    pub fn encode_inner(&self) -> [u8; PAIR_CHALLENGE_INNER_LEN] {
        let mut out = [0_u8; PAIR_CHALLENGE_INNER_LEN];
        let mut pos = 0;
        out[pos] = PWP1_VERSION;
        pos += 1;
        out[pos..pos + 32].copy_from_slice(&self.invite_id);
        pos += 32;
        out[pos..pos + 32].copy_from_slice(&self.req_hash);
        pos += 32;
        out[pos..pos + 16].copy_from_slice(&self.nonce_b);
        pos += 16;
        out[pos..pos + 64].copy_from_slice(&self.sig_b);
        out
    }

    pub fn decode_inner(bytes: &[u8]) -> Result<Self, Error> {
        let exact: &[u8; PAIR_CHALLENGE_INNER_LEN] = bytes
            .try_into()
            .map_err(|_| Error::InvalidPair("PairChallenge inner length must be 192 bytes"))?;
        let mut cur = Cursor::new(exact);
        if cur.byte()? != PWP1_VERSION {
            return Err(Error::InvalidPair("unsupported PairChallenge version"));
        }
        let invite_id = cur.array()?;
        let req_hash = cur.array()?;
        let nonce_b = cur.array()?;
        let sig_b = cur.array()?;
        check_zero_padding(cur.rest())?;
        Ok(Self {
            invite_id,
            req_hash,
            nonce_b,
            sig_b,
        })
    }

    pub fn verify(&self, b_pk: &PublicKey, a_pk: &PublicKey) -> Result<(), Error> {
        let sig_input =
            challenge_sig_input(&self.invite_id, b_pk, a_pk, &self.req_hash, &self.nonce_b);
        if !b_pk.verify(PAIR_CHALLENGE_SIG_DOMAIN, &sig_input, &self.sig_b) {
            return Err(Error::InvalidPair("PairChallenge signature is invalid"));
        }
        Ok(())
    }

    /// Seal a retained 192-byte inner plaintext afresh with a link-bound `challenge_tag`.
    pub fn seal_inner(
        inner_192: &[u8; PAIR_CHALLENGE_INNER_LEN],
        a_pk: PublicKey,
        invite_id: &[u8; 32],
        secret: &[u8; 32],
        nonce_a: &[u8; 16],
        link_binding: &[u8; 32],
    ) -> Result<Vec<u8>, Error> {
        let tag = challenge_tag(invite_id, secret, nonce_a, link_binding)?;
        let sealed = seal_anonymous(a_pk, inner_192)?;
        Pwp1Frame {
            kind: PairFrameKind::Challenge,
            tag,
            sealed,
        }
        .encode()
    }

    pub fn open_frame(a_id: &Identity, frame: &Pwp1Frame) -> Result<Self, Error> {
        if frame.kind != PairFrameKind::Challenge {
            return Err(Error::InvalidPair("expected PairChallenge frame"));
        }
        let plain = a_id.open_anonymous(&frame.sealed)?;
        Self::decode_inner(&plain)
    }
}

// ---- Step 3: PairConfirm -----------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct PairConfirm {
    pub invite_id: [u8; 32],
    pub req_hash: [u8; 32],
    pub nonce_b: [u8; 16],
    pub b_desc: Vec<u8>,
    pub sig_b: [u8; 64],
}

impl fmt::Debug for PairConfirm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairConfirm")
            .field("invite_id", &hex::encode(self.invite_id))
            .field("req_hash", &hex::encode(self.req_hash))
            .field("nonce_b", &"<redacted>")
            .field("b_desc_len", &self.b_desc.len())
            .field("sig_b", &"<redacted>")
            .finish()
    }
}

impl PairConfirm {
    pub fn build(
        b_id: &Identity,
        a_pk: &PublicKey,
        invite_id: [u8; 32],
        req_hash: [u8; 32],
        nonce_b: [u8; 16],
        b_desc: Vec<u8>,
    ) -> Result<(Self, [u8; PAIR_CONFIRM_INNER_LEN]), Error> {
        if b_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let b_pk = b_id.public_key();
        let sig_input = confirm_sig_input(&invite_id, &b_pk, a_pk, &req_hash, &nonce_b, &b_desc);
        let sig_b = b_id.sign(PAIR_CONFIRM_SIG_DOMAIN, &sig_input)?;
        let confirm = Self {
            invite_id,
            req_hash,
            nonce_b,
            b_desc,
            sig_b,
        };
        let inner = confirm.encode_inner()?;
        Ok((confirm, inner))
    }

    pub fn encode_inner(&self) -> Result<[u8; PAIR_CONFIRM_INNER_LEN], Error> {
        if self.b_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let mut out = [0_u8; PAIR_CONFIRM_INNER_LEN];
        let mut pos = 0;
        out[pos] = PWP1_VERSION;
        pos += 1;
        out[pos..pos + 32].copy_from_slice(&self.invite_id);
        pos += 32;
        out[pos..pos + 32].copy_from_slice(&self.req_hash);
        pos += 32;
        out[pos..pos + 16].copy_from_slice(&self.nonce_b);
        pos += 16;
        out[pos..pos + 2].copy_from_slice(&(self.b_desc.len() as u16).to_be_bytes());
        pos += 2;
        out[pos..pos + self.b_desc.len()].copy_from_slice(&self.b_desc);
        pos += self.b_desc.len();
        out[pos..pos + 64].copy_from_slice(&self.sig_b);
        Ok(out)
    }

    pub fn decode_inner(bytes: &[u8]) -> Result<Self, Error> {
        let exact: &[u8; PAIR_CONFIRM_INNER_LEN] = bytes
            .try_into()
            .map_err(|_| Error::InvalidPair("PairConfirm inner length must be 768 bytes"))?;
        let mut cur = Cursor::new(exact);
        if cur.byte()? != PWP1_VERSION {
            return Err(Error::InvalidPair("unsupported PairConfirm version"));
        }
        let invite_id = cur.array()?;
        let req_hash = cur.array()?;
        let nonce_b = cur.array()?;
        let b_desc_len = usize::from(cur.u16_be()?);
        if b_desc_len > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let b_desc = cur.take(b_desc_len)?.to_vec();
        let sig_b = cur.array()?;
        check_zero_padding(cur.rest())?;
        Ok(Self {
            invite_id,
            req_hash,
            nonce_b,
            b_desc,
            sig_b,
        })
    }

    pub fn verify(&self, b_pk: &PublicKey, a_pk: &PublicKey) -> Result<(), Error> {
        if self.b_desc.len() > MAX_PAIR_DESC_BYTES {
            return Err(Error::InvalidPair("descriptor exceeds 512 bytes"));
        }
        let sig_input = confirm_sig_input(
            &self.invite_id,
            b_pk,
            a_pk,
            &self.req_hash,
            &self.nonce_b,
            &self.b_desc,
        );
        if !b_pk.verify(PAIR_CONFIRM_SIG_DOMAIN, &sig_input, &self.sig_b) {
            return Err(Error::InvalidPair("PairConfirm signature is invalid"));
        }
        Ok(())
    }

    /// Seal a retained 768-byte inner plaintext afresh with a link-bound `confirm_tag`.
    pub fn seal_inner(
        inner_768: &[u8; PAIR_CONFIRM_INNER_LEN],
        a_pk: PublicKey,
        invite_id: &[u8; 32],
        secret: &[u8; 32],
        nonce_a: &[u8; 16],
        link_binding: &[u8; 32],
    ) -> Result<Vec<u8>, Error> {
        let tag = confirm_tag(invite_id, secret, nonce_a, link_binding)?;
        let sealed = seal_anonymous(a_pk, inner_768)?;
        Pwp1Frame {
            kind: PairFrameKind::Confirm,
            tag,
            sealed,
        }
        .encode()
    }

    pub fn open_frame(a_id: &Identity, frame: &Pwp1Frame) -> Result<Self, Error> {
        if frame.kind != PairFrameKind::Confirm {
            return Err(Error::InvalidPair("expected PairConfirm frame"));
        }
        let plain = a_id.open_anonymous(&frame.sealed)?;
        Self::decode_inner(&plain)
    }
}

// ---- Step 4: PairAck ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct PairAck {
    pub invite_id: [u8; 32],
    pub nonce_a: [u8; 16],
    pub nonce_b: [u8; 16],
}

impl fmt::Debug for PairAck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairAck")
            .field("invite_id", &hex::encode(self.invite_id))
            .field("nonce_a", &"<redacted>")
            .field("nonce_b", &"<redacted>")
            .finish()
    }
}

impl PairAck {
    pub fn encode_inner(&self) -> [u8; PAIR_ACK_INNER_LEN] {
        let mut out = [0_u8; PAIR_ACK_INNER_LEN];
        let mut pos = 0;
        out[pos] = PWP1_VERSION;
        pos += 1;
        out[pos..pos + 32].copy_from_slice(&self.invite_id);
        pos += 32;
        out[pos..pos + 16].copy_from_slice(&self.nonce_a);
        pos += 16;
        out[pos..pos + 16].copy_from_slice(&self.nonce_b);
        out
    }

    pub fn decode_inner(bytes: &[u8]) -> Result<Self, Error> {
        let exact: &[u8; PAIR_ACK_INNER_LEN] = bytes
            .try_into()
            .map_err(|_| Error::InvalidPair("PairAck inner length must be 128 bytes"))?;
        let mut cur = Cursor::new(exact);
        if cur.byte()? != PWP1_VERSION {
            return Err(Error::InvalidPair("unsupported PairAck version"));
        }
        let invite_id = cur.array()?;
        let nonce_a = cur.array()?;
        let nonce_b = cur.array()?;
        check_zero_padding(cur.rest())?;
        Ok(Self {
            invite_id,
            nonce_a,
            nonce_b,
        })
    }

    pub fn seal_frame(
        &self,
        b_pk: PublicKey,
        secret: &[u8; 32],
        link_binding: &[u8; 32],
    ) -> Result<Vec<u8>, Error> {
        let inner = self.encode_inner();
        let tag = ack_tag(
            &self.invite_id,
            secret,
            &self.nonce_a,
            &self.nonce_b,
            link_binding,
        )?;
        let sealed = seal_anonymous(b_pk, &inner)?;
        Pwp1Frame {
            kind: PairFrameKind::Ack,
            tag,
            sealed,
        }
        .encode()
    }

    pub fn open_frame(b_id: &Identity, frame: &Pwp1Frame) -> Result<Self, Error> {
        if frame.kind != PairFrameKind::Ack {
            return Err(Error::InvalidPair("expected PairAck frame"));
        }
        let plain = b_id.open_anonymous(&frame.sealed)?;
        Self::decode_inner(&plain)
    }
}

// ---- Unit tests & independent Python reference vectors -----------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internet::keys::public_key as secp_pub;

    // Exact reference vectors printed by `scripts/pair_reference.py` (stdlib only).
    const A_SEED: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const B_SEED: &str = "00000000000000000000000000000000000000000000000000000000000000ff";
    const INVITE_ID: &str = "101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f";
    const SECRET: &str = "404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f";
    const NONCE_A: &str = "707172737475767778797a7b7c7d7e7f";
    const NONCE_B: &str = "909192939495969798999a9b9c9d9e9f";
    const LB1: &str = "a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5";
    const LB2: &str = "5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";

    const NEARBY_CLOCK_RAW: &str = "0199613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f00000000695247c00000000069524b44404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f04526176697f15fd4b07491567e224487cc13154c4a863d3e7339facc58663639bf4d70ee6c0d1293b1385547806712079b7e68ac80cbd99d2cfeed634f9a8c69fa1626b0d";
    const NEARBY_CLOCK_TEXT: &str = "pathweft:contact-invite/1/AZlhOr4q1TOfi0Eam76LQzHI4TKl4vKKz-0nrtsokNYqZMteY2VyKOZJUXvlKfN4A4Ol4Wu4Yl6aHznjFE7C_TUQERITFBUWFxgZGhscHR4fICEiIyQlJicoKSorLC0uLwAAAABpUkfAAAAAAGlSS0RAQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVpbXF1eXwRSYXZpfxX9SwdJFWfiJEh8wTFUxKhj0-czn6zFhmNjm_TXDubA0Sk7E4VUeAZxIHm35orIDL2Z0s_u1jT5qMafoWJrDQ";
    const NEARBY_CLOCKLESS_RAW: &str = "0199613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f00000000000000000000000000000000404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f0030f46de8fa3a6ea85360ad90f9e817834500312dadb3a9c2f661ebdddef35c0b9e5161f85840c71e731776df01ebde17ca237c349e411a10c45b4c1e8e46c908";
    const NEARBY_CLOCKLESS_TEXT: &str = "pathweft:contact-invite/1/AZlhOr4q1TOfi0Eam76LQzHI4TKl4vKKz-0nrtsokNYqZMteY2VyKOZJUXvlKfN4A4Ol4Wu4Yl6aHznjFE7C_TUQERITFBUWFxgZGhscHR4fICEiIyQlJicoKSorLC0uLwAAAAAAAAAAAAAAAAAAAABAQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVpbXF1eXwAw9G3o-jpuqFNgrZD56BeDRQAxLa2zqcL2Yevd3vNcC55RYfhYQMcecxd23wHr3hfKI3w0nkEaEMRbTB6ORskI";

    const REQ_TAG_1: &str = "585addb7157f36bb";
    const CHAL_TAG_1: &str = "19da0221da698ce9";
    const CONF_TAG_1: &str = "c4e8a1d85412976c";
    const ACK_TAG_1: &str = "9770ca0bc57777c6";

    const REQ_TAG_2: &str = "981ddfa6b0a3277d";
    const CHAL_TAG_2: &str = "0f61d0d3c211fb0e";
    const CONF_TAG_2: &str = "a03570e345158c94";
    const ACK_TAG_2: &str = "b7ee696924eab8af";

    const A_DESC: &str = "01646573632d612d73616d706c65";
    const B_DESC: &str = "02646573632d622d73616d706c65";
    const QR_PROOF: &str = "ba331d12597e3afe1faf94770ddb3321d5caf9a66e97d419b01587d9c97f335b";
    const REQ_SIG_A: &str = "f7552e533718e927f80c2d6b9ef4045c66a82ba5ed87a3103ce0aa83bc2a82cd9c1d73ab1c7bdb1f8dd65241166fb643bf55c054b00f42860bbf0bd8113ef906";
    const REQ_HASH: &str = "a2acbcda69784fc62fab4dd61b40c41bfce02357a0e754325f7425fb32e8d754";
    const CHAL_SIG_B: &str = "46be9a6737b86fb3a3a61a03cced4e4b4abb37dd8932199378abd1571be4b88a5cb444af5aca35a6deff36585be64822476403b70c5481fcdc2c62c7c2478f00";
    const MATCH_CODE: u32 = 953_158;
    const CONF_SIG_B: &str = "b36fbcef3eaad90c54beba3a7737db3f38584cf33c2defcc79278fe88898928c7e327d99f668e3bbc852adc48ca57c1803447bc55cab25daa74f9c8261b0e205";

    const REQ_INNER_PREFIX: &str = "01101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f707172737475767778797a7b7c7d7e7f753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0044d617961000e01646573632d612d73616d706c65ba331d12597e3afe1faf94770ddb3321d5caf9a66e97d419b01587d9c97f335bf7552e533718e927f80c2d6b9ef4045c66a82ba5ed87a3103ce0aa83bc2a82cd9c1d73ab1c7bdb1f8dd65241166fb643bf55c054b00f42860bbf0bd8113ef906";
    const CHAL_INNER_PREFIX: &str = "01101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2fa2acbcda69784fc62fab4dd61b40c41bfce02357a0e754325f7425fb32e8d754909192939495969798999a9b9c9d9e9f46be9a6737b86fb3a3a61a03cced4e4b4abb37dd8932199378abd1571be4b88a5cb444af5aca35a6deff36585be64822476403b70c5481fcdc2c62c7c2478f00";
    const CONF_INNER_PREFIX: &str = "01101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2fa2acbcda69784fc62fab4dd61b40c41bfce02357a0e754325f7425fb32e8d754909192939495969798999a9b9c9d9e9f000e02646573632d622d73616d706c65b36fbcef3eaad90c54beba3a7737db3f38584cf33c2defcc79278fe88898928c7e327d99f668e3bbc852adc48ca57c1803447bc55cab25daa74f9c8261b0e205";
    const ACK_INNER_PREFIX: &str = "01101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f707172737475767778797a7b7c7d7e7f909192939495969798999a9b9c9d9e9f";

    fn arr<const N: usize>(hex_str: &str) -> [u8; N] {
        hex::decode(hex_str).unwrap().try_into().unwrap()
    }

    fn id_from(seed_hex: &str) -> Identity {
        Identity::from_seed(arr(seed_hex)).unwrap()
    }

    fn padded<const N: usize>(prefix_hex: &str) -> [u8; N] {
        let prefix = hex::decode(prefix_hex).unwrap();
        let mut out = [0_u8; N];
        out[..prefix.len()].copy_from_slice(&prefix);
        out
    }

    fn sample_internet_invite(
        owner: &Identity,
        created: u64,
        expires: u64,
        secret: Option<Zeroizing<[u8; 32]>>,
    ) -> InternetInvite {
        InternetInvite {
            identity: owner.public_key(),
            invite_id: arr(INVITE_ID),
            dedicated_inbox_key: secp_pub(&[9; 32]).unwrap(),
            relays: vec!["wss://a.org/".into(), "wss://b.org/".into()],
            capabilities: 1,
            created,
            expires,
            secret,
        }
    }

    #[test]
    fn reference_vectors_match_python_byte_for_byte() {
        let a_id = id_from(A_SEED);
        let b_id = id_from(B_SEED);
        let a_pk = a_id.public_key();
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let secret: [u8; 32] = arr(SECRET);
        let nonce_a: [u8; 16] = arr(NONCE_A);
        let nonce_b: [u8; 16] = arr(NONCE_B);
        let lb1: [u8; 32] = arr(LB1);
        let lb2: [u8; 32] = arr(LB2);

        // 1. NearbyInvite (with clock & clockless)
        let inv_clock = NearbyInvite {
            identity: b_pk,
            invite_id,
            created: 1_767_000_000,
            expires: 1_767_000_900,
            secret: Zeroizing::new(secret),
            name: "Ravi".into(),
        };
        assert_eq!(
            hex::encode(&*inv_clock.sign(&b_id).unwrap()),
            NEARBY_CLOCK_RAW
        );
        assert_eq!(inv_clock.export(&b_id).unwrap().as_str(), NEARBY_CLOCK_TEXT);
        let parsed_clock = NearbyInvite::import_without_clock(NEARBY_CLOCK_TEXT).unwrap();
        assert_eq!(parsed_clock, inv_clock);
        assert!(parsed_clock.check_expiry(1_767_000_500).is_ok());
        assert!(parsed_clock.check_expiry(1_767_000_900).is_err());
        assert!(parsed_clock.check_expiry(1_766_999_000).is_err());
        assert!(!format!("{inv_clock:?}").contains(SECRET));

        let inv_zero = NearbyInvite {
            identity: b_pk,
            invite_id,
            created: 0,
            expires: 0,
            secret: Zeroizing::new(secret),
            name: String::new(),
        };
        assert_eq!(
            hex::encode(&*inv_zero.sign(&b_id).unwrap()),
            NEARBY_CLOCKLESS_RAW
        );
        assert_eq!(
            inv_zero.export(&b_id).unwrap().as_str(),
            NEARBY_CLOCKLESS_TEXT
        );
        let parsed_zero = NearbyInvite::import_without_clock(NEARBY_CLOCKLESS_TEXT).unwrap();
        assert_eq!(parsed_zero, inv_zero);
        assert!(parsed_zero.check_expiry(1_900_000_000).is_ok());

        // 2. Link-bound routing tags for two distinct link bindings
        assert_eq!(
            hex::encode(request_tag(&invite_id, &secret, &lb1).unwrap()),
            REQ_TAG_1
        );
        assert_eq!(
            hex::encode(challenge_tag(&invite_id, &secret, &nonce_a, &lb1).unwrap()),
            CHAL_TAG_1
        );
        assert_eq!(
            hex::encode(confirm_tag(&invite_id, &secret, &nonce_a, &lb1).unwrap()),
            CONF_TAG_1
        );
        assert_eq!(
            hex::encode(ack_tag(&invite_id, &secret, &nonce_a, &nonce_b, &lb1).unwrap()),
            ACK_TAG_1
        );

        assert_eq!(
            hex::encode(request_tag(&invite_id, &secret, &lb2).unwrap()),
            REQ_TAG_2
        );
        assert_eq!(
            hex::encode(challenge_tag(&invite_id, &secret, &nonce_a, &lb2).unwrap()),
            CHAL_TAG_2
        );
        assert_eq!(
            hex::encode(confirm_tag(&invite_id, &secret, &nonce_a, &lb2).unwrap()),
            CONF_TAG_2
        );
        assert_eq!(
            hex::encode(ack_tag(&invite_id, &secret, &nonce_a, &nonce_b, &lb2).unwrap()),
            ACK_TAG_2
        );

        assert_ne!(REQ_TAG_1, REQ_TAG_2);
        assert_ne!(CHAL_TAG_1, CHAL_TAG_2);
        assert_ne!(CONF_TAG_1, CONF_TAG_2);
        assert_ne!(ACK_TAG_1, ACK_TAG_2);

        // 3. PairRequest
        let (req, req_inner, req_hash) = PairRequest::build(
            &a_id,
            &b_pk,
            invite_id,
            &secret,
            nonce_a,
            "Maya".into(),
            hex::decode(A_DESC).unwrap(),
            &lb1,
        )
        .unwrap();
        assert_eq!(hex::encode(req.qr_proof), QR_PROOF);
        assert_eq!(hex::encode(req.sig_a), REQ_SIG_A);
        assert_eq!(hex::encode(req_hash), REQ_HASH);
        assert_eq!(
            req_inner,
            padded::<PAIR_REQUEST_INNER_LEN>(REQ_INNER_PREFIX)
        );
        let (req_dec, req_hash_dec) = PairRequest::decode_inner(&req_inner).unwrap();
        assert_eq!(req_dec, req);
        assert_eq!(req_hash_dec, req_hash);
        assert!(req_dec.verify(&b_pk, &secret, &lb1).is_ok());
        // Different link_binding rejects sig_A
        assert!(req_dec.verify(&b_pk, &secret, &lb2).is_err());

        // 4. PairChallenge + Match code
        let (chal, chal_inner) =
            PairChallenge::build(&b_id, &a_pk, invite_id, req_hash, nonce_b).unwrap();
        assert_eq!(hex::encode(chal.sig_b), CHAL_SIG_B);
        assert_eq!(
            chal_inner,
            padded::<PAIR_CHALLENGE_INNER_LEN>(CHAL_INNER_PREFIX)
        );
        let chal_dec = PairChallenge::decode_inner(&chal_inner).unwrap();
        assert_eq!(chal_dec, chal);
        assert!(chal_dec.verify(&b_pk, &a_pk).is_ok());
        assert!(chal_dec.verify(&a_pk, &b_pk).is_err());

        let code = match_code(&secret, &invite_id, &b_pk, &a_pk, &req_hash, &nonce_b).unwrap();
        assert_eq!(code, MATCH_CODE);
        assert_eq!(format_match_code(code), "953 158");

        // 5. PairConfirm
        let (conf, conf_inner) = PairConfirm::build(
            &b_id,
            &a_pk,
            invite_id,
            req_hash,
            nonce_b,
            hex::decode(B_DESC).unwrap(),
        )
        .unwrap();
        assert_eq!(hex::encode(conf.sig_b), CONF_SIG_B);
        assert_eq!(
            conf_inner,
            padded::<PAIR_CONFIRM_INNER_LEN>(CONF_INNER_PREFIX)
        );
        let conf_dec = PairConfirm::decode_inner(&conf_inner).unwrap();
        assert_eq!(conf_dec, conf);
        assert!(conf_dec.verify(&b_pk, &a_pk).is_ok());
        assert!(conf_dec.verify(&a_pk, &b_pk).is_err());

        // 6. PairAck
        let ack = PairAck {
            invite_id,
            nonce_a,
            nonce_b,
        };
        let ack_inner = ack.encode_inner();
        assert_eq!(ack_inner, padded::<PAIR_ACK_INNER_LEN>(ACK_INNER_PREFIX));
        assert_eq!(PairAck::decode_inner(&ack_inner).unwrap(), ack);
    }

    #[test]
    fn seal_open_roundtrip_and_fresh_resealing() {
        let a_id = id_from(A_SEED);
        let b_id = id_from(B_SEED);
        let a_pk = a_id.public_key();
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let secret: [u8; 32] = arr(SECRET);
        let nonce_a: [u8; 16] = arr(NONCE_A);
        let nonce_b: [u8; 16] = arr(NONCE_B);
        let lb1: [u8; 32] = arr(LB1);
        let lb2: [u8; 32] = arr(LB2);

        // Request
        let (req, req_inner, req_hash) = PairRequest::build(
            &a_id,
            &b_pk,
            invite_id,
            &secret,
            nonce_a,
            "Maya".into(),
            vec![],
            &lb1,
        )
        .unwrap();
        let req_wire = req.seal_frame(b_pk, &secret, &lb1).unwrap();
        assert_eq!(req_wire.len(), PairFrameKind::Request.total_len());
        let (kind, tag) = Pwp1Frame::peek_header(&req_wire).unwrap();
        assert_eq!(kind, PairFrameKind::Request);
        assert!(tag_eq(
            &tag,
            &request_tag(&invite_id, &secret, &lb1).unwrap()
        ));
        let req_frame = Pwp1Frame::decode(&req_wire).unwrap();
        let (req_opened, req_hash_opened) = PairRequest::open_frame(&b_id, &req_frame).unwrap();
        assert_eq!(req_opened, req);
        assert_eq!(req_hash_opened, req_hash);
        assert_eq!(req_inner.len(), PAIR_REQUEST_INNER_LEN);

        // Challenge fresh re-seal
        let (chal, chal_inner) =
            PairChallenge::build(&b_id, &a_pk, invite_id, req_hash, nonce_b).unwrap();
        let c1 = PairChallenge::seal_inner(&chal_inner, a_pk, &invite_id, &secret, &nonce_a, &lb1)
            .unwrap();
        let c2 = PairChallenge::seal_inner(&chal_inner, a_pk, &invite_id, &secret, &nonce_a, &lb1)
            .unwrap();
        let c3 = PairChallenge::seal_inner(&chal_inner, a_pk, &invite_id, &secret, &nonce_a, &lb2)
            .unwrap();
        assert_ne!(c1, c2, "fresh anonymous sealing must differ on every send");
        assert_ne!(&c1[6..14], &c3[6..14], "tag must bind link_binding");
        assert_eq!(c1.len(), PairFrameKind::Challenge.total_len());
        assert_eq!(
            PairChallenge::open_frame(&a_id, &Pwp1Frame::decode(&c1).unwrap()).unwrap(),
            chal
        );
        assert_eq!(
            PairChallenge::open_frame(&a_id, &Pwp1Frame::decode(&c2).unwrap()).unwrap(),
            chal
        );

        // Confirm fresh re-seal
        let (conf, conf_inner) =
            PairConfirm::build(&b_id, &a_pk, invite_id, req_hash, nonce_b, vec![42; 512]).unwrap();
        let f1 = PairConfirm::seal_inner(&conf_inner, a_pk, &invite_id, &secret, &nonce_a, &lb1)
            .unwrap();
        let f2 = PairConfirm::seal_inner(&conf_inner, a_pk, &invite_id, &secret, &nonce_a, &lb1)
            .unwrap();
        let f3 = PairConfirm::seal_inner(&conf_inner, a_pk, &invite_id, &secret, &nonce_a, &lb2)
            .unwrap();
        assert_ne!(f1, f2, "fresh anonymous sealing must differ on every send");
        assert_ne!(&f1[6..14], &f3[6..14], "tag must bind link_binding");
        assert_eq!(f1.len(), PairFrameKind::Confirm.total_len());
        assert_eq!(
            PairConfirm::open_frame(&a_id, &Pwp1Frame::decode(&f1).unwrap()).unwrap(),
            conf
        );

        // Ack
        let ack = PairAck {
            invite_id,
            nonce_a,
            nonce_b,
        };
        let ack_wire = ack.seal_frame(b_pk, &secret, &lb1).unwrap();
        assert_eq!(ack_wire.len(), PairFrameKind::Ack.total_len());
        assert_eq!(
            PairAck::open_frame(&b_id, &Pwp1Frame::decode(&ack_wire).unwrap()).unwrap(),
            ack
        );

        // Wrong frame kind refused on open
        assert!(PairChallenge::open_frame(&a_id, &req_frame).is_err());
        assert!(PairConfirm::open_frame(&a_id, &req_frame).is_err());
        assert!(PairAck::open_frame(&b_id, &req_frame).is_err());
        assert!(PairRequest::open_frame(&b_id, &Pwp1Frame::decode(&ack_wire).unwrap()).is_err());
    }

    #[test]
    fn zero_secret_is_refused_everywhere() {
        let a_id = id_from(A_SEED);
        let b_id = id_from(B_SEED);
        let a_pk = a_id.public_key();
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let nonce_a: [u8; 16] = arr(NONCE_A);
        let nonce_b: [u8; 16] = arr(NONCE_B);
        let lb1: [u8; 32] = arr(LB1);
        let req_hash: [u8; 32] = arr(REQ_HASH);

        // NearbyInvite sign and decode
        let zero_nearby = NearbyInvite {
            identity: b_pk,
            invite_id,
            created: 0,
            expires: 0,
            secret: Zeroizing::new(ZERO32),
            name: String::new(),
        };
        assert!(zero_nearby.sign(&b_id).is_err());

        // Manually signed NearbyInvite with zero secret must still be rejected on decode
        let mut body = vec![NEARBY_INVITE_VERSION];
        body.extend_from_slice(&b_pk.to_bytes());
        body.extend_from_slice(&invite_id);
        body.extend_from_slice(&0_u64.to_be_bytes());
        body.extend_from_slice(&0_u64.to_be_bytes());
        body.extend_from_slice(&ZERO32);
        body.push(0);
        let sig = b_id.sign(NEARBY_INVITE_DOMAIN, &body).unwrap();
        body.extend_from_slice(&sig);
        assert!(NearbyInvite::decode_without_clock(&body).is_err());

        // require_nonzero_secret & InternetInvite helper
        assert!(require_nonzero_secret(None).is_err());
        let z = Zeroizing::new(ZERO32);
        assert!(require_nonzero_secret(Some(&z)).is_err());
        let inv_none = sample_internet_invite(&b_id, 1000, 2000, None);
        assert!(inv_none.sign(&b_id, 1000).is_err());
        let inv_zero = sample_internet_invite(&b_id, 1000, 2000, Some(Zeroizing::new(ZERO32)));
        assert!(inv_zero.sign(&b_id, 1000).is_err());
        // A manually signed record with no secret or an all-zero secret is still refused on decode.
        for secret in [None, Some(Zeroizing::new(ZERO32))] {
            let inv = sample_internet_invite(&b_id, 1000, 2000, secret);
            let mut body = Zeroizing::new(vec![1]);
            body.extend_from_slice(&inv.identity.to_bytes());
            body.extend_from_slice(&inv.invite_id);
            body.extend_from_slice(&inv.dedicated_inbox_key);
            body.push(inv.relays.len() as u8);
            for relay in &inv.relays {
                body.extend_from_slice(&(relay.len() as u16).to_be_bytes());
                body.extend_from_slice(relay.as_bytes());
            }
            body.push(1);
            body.extend_from_slice(&inv.capabilities.to_be_bytes());
            body.extend_from_slice(&inv.created.to_be_bytes());
            body.extend_from_slice(&inv.expires.to_be_bytes());
            match &inv.secret {
                Some(s) => {
                    body.push(1);
                    body.extend_from_slice(&**s);
                }
                None => body.push(0),
            }
            let sig = b_id.sign(b"pathweft/internet/invite/v1", &body).unwrap();
            body.extend_from_slice(&sig);
            assert!(InternetInvite::decode(&body, 1000).is_err());
        }

        // Tags, qr_proof, match_code, PairRequest build/verify, seal_inner/seal_frame
        assert!(request_tag(&invite_id, &ZERO32, &lb1).is_err());
        assert!(challenge_tag(&invite_id, &ZERO32, &nonce_a, &lb1).is_err());
        assert!(confirm_tag(&invite_id, &ZERO32, &nonce_a, &lb1).is_err());
        assert!(ack_tag(&invite_id, &ZERO32, &nonce_a, &nonce_b, &lb1).is_err());
        assert!(pair_req_hmac(&ZERO32, &invite_id, &b_pk, &a_pk, &nonce_a).is_err());
        assert!(match_code(&ZERO32, &invite_id, &b_pk, &a_pk, &req_hash, &nonce_b).is_err());
        assert!(
            PairRequest::build(
                &a_id,
                &b_pk,
                invite_id,
                &ZERO32,
                nonce_a,
                "Maya".into(),
                vec![],
                &lb1
            )
            .is_err()
        );
        let secret: [u8; 32] = arr(SECRET);
        let (req, _, _) = PairRequest::build(
            &a_id,
            &b_pk,
            invite_id,
            &secret,
            nonce_a,
            "Maya".into(),
            vec![],
            &lb1,
        )
        .unwrap();
        assert!(req.verify(&b_pk, &ZERO32, &lb1).is_err());
        assert!(req.seal_frame(b_pk, &ZERO32, &lb1).is_err());
        assert!(
            PairChallenge::seal_inner(&[0; 192], a_pk, &invite_id, &ZERO32, &nonce_a, &lb1)
                .is_err()
        );
        assert!(
            PairConfirm::seal_inner(&[0; 768], a_pk, &invite_id, &ZERO32, &nonce_a, &lb1).is_err()
        );
        assert!(
            PairAck {
                invite_id,
                nonce_a,
                nonce_b
            }
            .seal_frame(b_pk, &ZERO32, &lb1)
            .is_err()
        );
    }

    #[test]
    fn strict_zero_padding_rejects_every_padding_byte() {
        // PairRequest with max name & max desc (12 trailing zero bytes)
        let a_id = id_from(A_SEED);
        let b_id = id_from(B_SEED);
        let a_pk = a_id.public_key();
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let secret: [u8; 32] = arr(SECRET);
        let nonce_a: [u8; 16] = arr(NONCE_A);
        let nonce_b: [u8; 16] = arr(NONCE_B);
        let lb1: [u8; 32] = arr(LB1);

        let (_, req_inner, req_hash) = PairRequest::build(
            &a_id,
            &b_pk,
            invite_id,
            &secret,
            nonce_a,
            "a".repeat(MAX_PAIR_NAME_BYTES),
            vec![7; MAX_PAIR_DESC_BYTES],
            &lb1,
        )
        .unwrap();
        let req_pop =
            1 + 32 + 16 + 64 + 1 + MAX_PAIR_NAME_BYTES + 2 + MAX_PAIR_DESC_BYTES + 32 + 64;
        assert_eq!(req_pop, 756);
        for i in req_pop..PAIR_REQUEST_INNER_LEN {
            let mut bad = req_inner;
            bad[i] = 1;
            assert!(PairRequest::decode_inner(&bad).is_err(), "req pad byte {i}");
        }

        // PairChallenge (47 trailing zero bytes)
        let (_, chal_inner) =
            PairChallenge::build(&b_id, &a_pk, invite_id, req_hash, nonce_b).unwrap();
        let chal_pop = 1 + 32 + 32 + 16 + 64;
        assert_eq!(chal_pop, 145);
        for i in chal_pop..PAIR_CHALLENGE_INNER_LEN {
            let mut bad = chal_inner;
            bad[i] = 0x80;
            assert!(
                PairChallenge::decode_inner(&bad).is_err(),
                "chal pad byte {i}"
            );
        }

        // PairConfirm with max desc (109 trailing zero bytes)
        let (_, conf_inner) = PairConfirm::build(
            &b_id,
            &a_pk,
            invite_id,
            req_hash,
            nonce_b,
            vec![9; MAX_PAIR_DESC_BYTES],
        )
        .unwrap();
        let conf_pop = 1 + 32 + 32 + 16 + 2 + MAX_PAIR_DESC_BYTES + 64;
        assert_eq!(conf_pop, 659);
        for i in conf_pop..PAIR_CONFIRM_INNER_LEN {
            let mut bad = conf_inner;
            bad[i] = 1;
            assert!(
                PairConfirm::decode_inner(&bad).is_err(),
                "conf pad byte {i}"
            );
        }

        // PairAck (63 trailing zero bytes)
        let ack_inner = PairAck {
            invite_id,
            nonce_a,
            nonce_b,
        }
        .encode_inner();
        let ack_pop = 1 + 32 + 16 + 16;
        assert_eq!(ack_pop, 65);
        for i in ack_pop..PAIR_ACK_INNER_LEN {
            let mut bad = ack_inner;
            bad[i] = 1;
            assert!(PairAck::decode_inner(&bad).is_err(), "ack pad byte {i}");
        }

        // Wrong inner lengths rejected too
        assert!(PairRequest::decode_inner(&req_inner[..767]).is_err());
        assert!(PairChallenge::decode_inner(&chal_inner[..191]).is_err());
        assert!(PairConfirm::decode_inner(&conf_inner[..767]).is_err());
        assert!(PairAck::decode_inner(&ack_inner[..127]).is_err());
    }

    #[test]
    fn outer_frame_header_and_length_validation() {
        let valid = Pwp1Frame {
            kind: PairFrameKind::Ack,
            tag: [1; 8],
            sealed: vec![2; PAIR_ACK_SEALED_LEN],
        }
        .encode()
        .unwrap();
        assert_eq!(valid.len(), 192);
        assert!(Pwp1Frame::decode(&valid).is_ok());

        // Short & long outer frames
        assert!(Pwp1Frame::decode(&valid[..15]).is_err());
        assert!(Pwp1Frame::decode(&valid[..191]).is_err());
        let mut long = valid.clone();
        long.push(0);
        assert!(Pwp1Frame::decode(&long).is_err());

        // Bad magic, version, kind, sealed_len
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert!(Pwp1Frame::decode(&bad_magic).is_err());

        let mut bad_ver = valid.clone();
        bad_ver[4] = 2;
        assert!(Pwp1Frame::decode(&bad_ver).is_err());

        let mut bad_kind = valid.clone();
        bad_kind[5] = 5;
        assert!(Pwp1Frame::decode(&bad_kind).is_err());

        let mut bad_len = valid;
        bad_len[14..16].copy_from_slice(&(PAIR_ACK_SEALED_LEN as u16 - 1).to_be_bytes());
        assert!(Pwp1Frame::decode(&bad_len).is_err());

        // Encode with wrong sealed length
        assert!(
            Pwp1Frame {
                kind: PairFrameKind::Challenge,
                tag: [0; 8],
                sealed: vec![0; 10],
            }
            .encode()
            .is_err()
        );
    }

    #[test]
    fn nearby_invite_edge_cases() {
        let b_id = id_from(B_SEED);
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let secret: [u8; 32] = arr(SECRET);

        // Max valid name (32 bytes) still fits well under 512 chars
        let max_inv = NearbyInvite {
            identity: b_pk,
            invite_id,
            created: 1_767_000_000,
            expires: 1_767_000_000 + MAX_INVITE_LIFETIME_SECS,
            secret: Zeroizing::new(secret),
            name: "x".repeat(MAX_PAIR_NAME_BYTES),
        };
        let exported = max_inv.export(&b_id).unwrap();
        assert!(exported.len() <= MAX_NEARBY_INVITE_CHARS);
        assert_eq!(
            NearbyInvite::import_without_clock(&exported).unwrap(),
            max_inv
        );

        // Invalid lifetimes
        let over_24h = NearbyInvite {
            expires: max_inv.expires + 1,
            ..max_inv.clone()
        };
        assert!(over_24h.sign(&b_id).is_err());

        let clockless_nonzero_exp = NearbyInvite {
            created: 0,
            expires: 1,
            ..max_inv.clone()
        };
        assert!(clockless_nonzero_exp.sign(&b_id).is_err());

        // Control and bidi chars refused in names
        for bad_name in ["a\0b", "a\nb", "a\rb", "a\u{202E}b", "a\u{200B}b"] {
            let bad = NearbyInvite {
                name: bad_name.into(),
                ..max_inv.clone()
            };
            assert!(bad.sign(&b_id).is_err(), "expected error for {bad_name:?}");
        }

        // Trailing byte & bad signature & wrong prefix & oversized text
        let mut raw = max_inv.sign(&b_id).unwrap().to_vec();
        let mut with_extra = raw.clone();
        with_extra.push(0);
        assert!(NearbyInvite::decode_without_clock(&with_extra).is_err());
        raw[10] ^= 1;
        assert!(NearbyInvite::decode_without_clock(&raw).is_err());
        assert!(NearbyInvite::import_without_clock("pathweft:contact-invite/2/abc").is_err());
        assert!(
            NearbyInvite::import_without_clock(&format!(
                "{NEARBY_INVITE_PREFIX}{}",
                "A".repeat(MAX_NEARBY_INVITE_CHARS)
            ))
            .is_err()
        );
    }

    #[test]
    fn internet_invite_clockless_and_app_link_helpers() {
        let b_id = id_from(B_SEED);
        let secret: [u8; 32] = arr(SECRET);
        let created = 1_000_000;
        let expires = created + 3600;
        let inv = sample_internet_invite(&b_id, created, expires, Some(Zeroizing::new(secret)));
        let signed = inv.sign(&b_id, created).unwrap();
        let text = inv.export(&b_id, created).unwrap();

        // Accepted even though caller's clock would be wildly skewed (decode_without_clock ignores wall clock)
        let (decoded, dec_secret) = decode_internet_invite_without_clock(&signed).unwrap();
        assert_eq!(decoded.invite_id, inv.invite_id);
        assert_eq!(*dec_secret, secret);

        let (imp, imp_secret) = import_internet_invite_without_clock(&text).unwrap();
        assert_eq!(imp.invite_id, inv.invite_id);
        assert_eq!(*imp_secret, secret);

        // App link form with claimed name `n=`
        assert!(text.starts_with(INVITE_LINK_PREFIX));
        assert!(
            text.strip_prefix(INVITE_LINK_PREFIX)
                .unwrap()
                .starts_with("i=")
        );
        let body = extract_invite_link_parts(&text).unwrap().0.to_owned();
        let link = format!("{INVITE_LINK_PREFIX}n=Ravi%20K&i={body}");
        let (ext_body, ext_name) = extract_invite_link_parts(&link).unwrap();
        assert_eq!(ext_body, body);
        assert_eq!(ext_name.as_deref(), Some("Ravi K"));
        let (link_inv, link_secret) = import_internet_invite_without_clock(&link).unwrap();
        assert_eq!(link_inv.invite_id, inv.invite_id);
        assert_eq!(*link_secret, secret);

        // Bidi/control chars cleaned from claimed name
        let link_bidi = format!("{INVITE_LINK_PREFIX}n=Ravi%E2%80%AEK&i={body}");
        assert_eq!(
            extract_invite_link_parts(&link_bidi).unwrap().1.as_deref(),
            Some("RaviK")
        );

        // Reject bad signature, >24h lifetime, bad relay, >4096 chars, malformed link/base64url
        let mut bad_sig = signed.to_vec();
        *bad_sig.last_mut().unwrap() ^= 1;
        assert!(decode_internet_invite_without_clock(&bad_sig).is_err());

        // Lifetime > 86400 with valid signature
        let mut over = signed[..signed.len() - 64].to_vec();
        // expires is right before secret_flag (1) + secret (32)
        let exp_off = over.len() - 33 - 8;
        over[exp_off..exp_off + 8]
            .copy_from_slice(&(created + MAX_INVITE_LIFETIME_SECS + 1).to_be_bytes());
        let over_sig = b_id.sign(b"pathweft/internet/invite/v1", &over).unwrap();
        over.extend_from_slice(&over_sig);
        assert!(decode_internet_invite_without_clock(&over).is_err());

        // Non-canonical relay (.lan) with valid signature must be rejected on decode
        let mut bad_relay = signed[..signed.len() - 64].to_vec();
        let needle = b"wss://a.org/";
        let pos = bad_relay
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap();
        bad_relay[pos..pos + needle.len()].copy_from_slice(b"wss://x.lan/");
        let bad_relay_sig = b_id
            .sign(b"pathweft/internet/invite/v1", &bad_relay)
            .unwrap();
        bad_relay.extend_from_slice(&bad_relay_sig);
        assert!(decode_internet_invite_without_clock(&bad_relay).is_err());

        // Oversized link / malformed fragment / missing i= / bad padding
        let oversized = format!(
            "{INVITE_LINK_PREFIX}i={}",
            "A".repeat(MAX_INTERNET_INVITE_CHARS)
        );
        assert!(import_internet_invite_without_clock(&oversized).is_err());
        assert!(extract_invite_link_parts(&format!("{INVITE_LINK_PREFIX}n=Ravi")).is_none());
        assert!(extract_invite_link_parts(&format!("{INVITE_LINK_PREFIX}x=1&i={body}")).is_none());
        assert!(
            extract_invite_link_parts(&format!("{INVITE_LINK_PREFIX}n=%ZZ&i={body}")).is_none()
        );
        assert!(extract_invite_link_parts(&format!("{INVITE_LINK_PREFIX}i={body}==")).is_none());
    }

    #[test]
    fn claimed_link_name_limit_is_32_code_points_devanagari() {
        let encode = |name: &str| {
            let mut out = String::new();
            for byte in name.as_bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
            out
        };
        let name32 = "क".repeat(32);
        assert_eq!(name32.chars().count(), 32);
        assert_eq!(name32.len(), 96, "Devanagari is 3 UTF-8 bytes per letter");
        let link32 = format!("{INVITE_LINK_PREFIX}n={}&i=AAAA", encode(&name32));
        assert_eq!(
            extract_invite_link_parts(&link32).unwrap().1.as_deref(),
            Some(name32.as_str()),
            "a 32-code-point Devanagari name (96 UTF-8 bytes) must be accepted"
        );

        let name33 = "क".repeat(33);
        let link33 = format!("{INVITE_LINK_PREFIX}n={}&i=AAAA", encode(&name33));
        assert!(
            extract_invite_link_parts(&link33).is_none(),
            "33 code points must be refused, like InviteLink.kt"
        );
    }

    #[test]
    fn clean_own_name_cuts_at_32_bytes_and_strips_controls() {
        // Plain, Devanagari (3-byte), emoji (4-byte) and control/hidden characters.
        assert_eq!(clean_own_name("Maya"), "Maya");
        let deva = "नमस्ते";
        assert_eq!(clean_own_name(deva), deva);
        let cut_deva = clean_own_name("नमस्ते दुनिया");
        assert!(cut_deva.len() <= MAX_PAIR_NAME_BYTES);
        let long_deva = "क".repeat(20); // 60 UTF-8 bytes
        let cut = clean_own_name(&long_deva);
        assert!(cut.len() <= MAX_PAIR_NAME_BYTES);
        assert_eq!(
            cut.chars().count(),
            10,
            "floor(32 / 3) = 10 complete letters"
        );
        assert_eq!(cut, "क".repeat(10));

        let emoji = "🌍".repeat(9); // 36 bytes
        let cut_emoji = clean_own_name(&emoji);
        assert_eq!(cut_emoji.len(), 32);
        assert_eq!(cut_emoji, "🌍".repeat(8));
        assert_eq!(clean_own_name(&"😀".repeat(32)), "😀".repeat(8));

        // Newlines and tabs become spaces, ISO controls and hidden formatting are removed,
        // and the result is trimmed at the ends and fits the wire byte cap.
        assert_eq!(clean_own_name("  Ada\nLovelace\t "), "Ada Lovelace");
        assert_eq!(clean_own_name("A\u{202E}B\u{200B}C\u{0007}D"), "ABCD");
        assert_eq!(clean_own_name("\u{202E}\u{200B}\n"), "");
        // Every character FeedText.kt's `hidden` set removes is also removed here.
        let hidden = [
            0x00AD, 0x061C, 0x115F, 0x1160, 0x200B, 0x200E, 0x200F, 0x2028, 0x2029, 0x3164, 0xFEFF,
            0xFFA0, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x2060, 0x2061, 0x2062, 0x2063, 0x2064,
            0x2066, 0x2067, 0x2068, 0x2069,
        ];
        for code in hidden {
            let c = char::from_u32(code).unwrap();
            assert_eq!(clean_own_name(&format!("x{c}y")), "xy", "U+{code:04X}");
        }
        // A long own name with emoji near the cut still yields valid UTF-8 <= 32 bytes.
        let mixed = format!("{}{}", "a".repeat(30), "🌍");
        let cleaned = clean_own_name(&mixed);
        assert_eq!(cleaned, "a".repeat(30));
        assert!(cleaned.len() <= MAX_PAIR_NAME_BYTES);
    }

    #[test]
    fn debug_output_redacts_pair_material() {
        let a_id = id_from(A_SEED);
        let b_id = id_from(B_SEED);
        let a_pk = a_id.public_key();
        let b_pk = b_id.public_key();
        let invite_id: [u8; 32] = arr(INVITE_ID);
        let secret: [u8; 32] = arr(SECRET);
        let nonce_a: [u8; 16] = arr(NONCE_A);
        let nonce_b: [u8; 16] = arr(NONCE_B);
        let lb1: [u8; 32] = arr(LB1);

        let (req, _, req_hash) = PairRequest::build(
            &a_id,
            &b_pk,
            invite_id,
            &secret,
            nonce_a,
            "Maya".into(),
            vec![1, 2, 3],
            &lb1,
        )
        .unwrap();
        let (chal, _) = PairChallenge::build(&b_id, &a_pk, invite_id, req_hash, nonce_b).unwrap();
        let (conf, _) =
            PairConfirm::build(&b_id, &a_pk, invite_id, req_hash, nonce_b, vec![4, 5, 6]).unwrap();
        let ack = PairAck {
            invite_id,
            nonce_a,
            nonce_b,
        };

        let req_debug = format!("{req:?}");
        for secret_value in [
            hex::encode(a_pk.to_bytes()),
            hex::encode(nonce_a),
            hex::encode(req.qr_proof),
            hex::encode(req.sig_a),
            "Maya".to_owned(),
            "010203".to_owned(),
        ] {
            assert!(
                !req_debug.contains(&secret_value),
                "PairRequest Debug leaked {secret_value}"
            );
        }
        let chal_debug = format!("{chal:?}");
        for secret_value in [
            hex::encode(a_pk.to_bytes()),
            hex::encode(b_pk.to_bytes()),
            hex::encode(nonce_b),
            hex::encode(chal.sig_b),
        ] {
            assert!(
                !chal_debug.contains(&secret_value),
                "PairChallenge Debug leaked {secret_value}"
            );
        }
        let conf_debug = format!("{conf:?}");
        for secret_value in [
            hex::encode(a_pk.to_bytes()),
            hex::encode(b_pk.to_bytes()),
            hex::encode(nonce_b),
            hex::encode(conf.sig_b),
            "040506".to_owned(),
        ] {
            assert!(
                !conf_debug.contains(&secret_value),
                "PairConfirm Debug leaked {secret_value}"
            );
        }
        let ack_debug = format!("{ack:?}");
        assert!(!ack_debug.contains(&hex::encode(nonce_a)));
        assert!(!ack_debug.contains(&hex::encode(nonce_b)));
        assert!(req_debug.contains(&hex::encode(invite_id)));
        assert!(chal_debug.contains("<redacted>"));
    }

    #[test]
    fn match_code_digit_verification() {
        assert!(verify_match_code_digits(953_158, "953158"));
        assert!(verify_match_code_digits(953_158, "953 158"));
        assert!(verify_match_code_digits(953_158, "  9 5 3  1 5 8  "));
        assert!(verify_match_code_digits(7, "000 007"));
        assert_eq!(format_match_code(7), "000 007");

        assert!(!verify_match_code_digits(953_158, "953 159"));
        assert!(!verify_match_code_digits(953_158, "95315"));
        assert!(!verify_match_code_digits(953_158, "9531580"));
        assert!(!verify_match_code_digits(953_158, "953-158"));
        assert!(!verify_match_code_digits(953_158, "95315a"));
        assert!(!verify_match_code_digits(953_158, ""));
        assert!(!verify_match_code_digits(1_000_000, "000000"));
    }

    #[test]
    fn build_internet_link_roundtrips_name_and_token() {
        assert_eq!(
            build_internet_link("AAAA", "Maya"),
            "https://pathweft.com/i#n=Maya&i=AAAA"
        );
        let link = build_internet_link("AAAA", "नमस्ते Ravi");
        assert_eq!(
            extract_invite_link_parts(&link),
            Some(("AAAA", Some("नमस्ते Ravi".into())))
        );
        assert_eq!(
            build_internet_link("AAAA", "\u{202E}\n"),
            "https://pathweft.com/i#i=AAAA"
        );
    }
}
