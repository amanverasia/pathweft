//! PAGES version 1 format (docs/pages-design.md section A): page key, label and link,
//! signed header encode/decode/verify, claim signature, name/title rules and version
//! helpers. Pure data helpers: no clock, no I/O.
//!
//! Signed headers follow the feed-post rule: the bytes carried are the exact bytes signed
//! and verified, never re-serialised. Anything that does not parse exactly is refused.

use crate::{Error, NodeId, SigningKey, verify_signature};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

pub const PAGE_HEADER_VERSION: u8 = 1;
/// At most this many signed headers travel in one `shelf` list.
pub const MAX_SHELF_PAGES: usize = 8;
/// Take-down notices on a list are carried for this long (90 days, docs/names-and-visits-design.md V).
pub const SHELF_NOTICE_KEEP_MS: u64 = 90 * 24 * 60 * 60 * 1000;
/// Longest label, in ASCII bytes (empty = home page).
pub const MAX_PAGE_LABEL_BYTES: usize = 32;
/// Longest title, in bytes (at least 1).
pub const MAX_PAGE_TITLE_BYTES: usize = 80;
/// Longest claimed author name, in bytes (may be empty).
pub const MAX_PAGE_NAME_BYTES: usize = 64;
/// Largest plain HTML page, in bytes (64 KiB).
pub const MAX_PAGE_HTML_BYTES: usize = 65_536;
/// Largest signed header: 163 fixed + 32 label + 80 title + 64 name.
pub const MAX_PAGE_HEADER_BYTES: usize = 339;
/// Header slot size carried in item bytes and offers.
pub const PAGE_HEADER_SLOT_BYTES: usize = 512;
/// Largest page item (header slot plus HTML).
pub const MAX_PAGE_ITEM_BYTES: u32 = PAGE_HEADER_SLOT_BYTES as u32 + MAX_PAGE_HTML_BYTES as u32;
/// Fixed bytes of a signed header (including the 64-byte signature).
pub const PAGE_HEADER_FIXED_BYTES: usize = 163;
/// A page version or publish time further ahead of this phone's clock than this is refused.
pub const PAGE_FUTURE_MS: u64 = 86_400_000;
/// Link prefix: `pathweft:page/1/<64 hex key>/<label>`.
pub const PAGE_LINK_PREFIX: &str = "pathweft:page/1/";
/// Longest accepted link text.
pub const MAX_PAGE_LINK_CHARS: usize = PAGE_LINK_PREFIX.len() + 64 + 1 + MAX_PAGE_LABEL_BYTES;

pub const PAGE_HEADER_DOMAIN: &[u8] = b"pathweft/page-header/v1\0";
pub const PAGE_CLAIM_DOMAIN: &[u8] = b"pathweft/page-claim/v1\0";

/// What is wrong with a page field, header, claim or link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageError {
    BadKey,
    BadLabel,
    BadTitle,
    BadName,
    TooLarge,
    BadHeader,
    BadSignature,
    BadClaim,
    BadShelf,
    BadLink,
    FromFuture,
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PageError::BadKey => "page key must be 64 lowercase hex characters",
            PageError::BadLabel => "invalid page label",
            PageError::BadTitle => "invalid page title",
            PageError::BadName => "invalid page author name",
            PageError::TooLarge => "page is too large",
            PageError::BadHeader => "invalid page header",
            PageError::BadSignature => "page signature does not verify",
            PageError::BadClaim => "invalid page claim",
            PageError::BadShelf => "invalid page shelf",
            PageError::BadLink => "invalid page link",
            PageError::FromFuture => "page says it was made in the future",
        })
    }
}

impl std::error::Error for PageError {}

impl From<PageError> for Error {
    fn from(error: PageError) -> Error {
        Error::InvalidPage(error)
    }
}

/// Ed25519 public key of a page: 32 bytes, written as 64 lowercase hex characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey([u8; 32]);

impl PageKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, PageError> {
        if bytes == [0; 32] {
            return Err(PageError::BadKey);
        }
        Ok(Self(bytes))
    }

    pub fn from_signing_key(key: &SigningKey) -> Self {
        Self(key.public_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Strict: exactly 64 lowercase hex characters, not all zero.
    pub fn parse(text: &str) -> Result<Self, PageError> {
        let bytes: [u8; 32] = decode_lower_hex(text, 64).ok_or(PageError::BadKey)?;
        Self::from_bytes(bytes)
    }
}

impl fmt::Display for PageKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl FromStr for PageKey {
    type Err = PageError;

    fn from_str(s: &str) -> Result<Self, PageError> {
        Self::parse(s)
    }
}

impl Serialize for PageKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PageKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        PageKey::parse(&text).map_err(de::Error::custom)
    }
}

/// A page label: empty (home page) or 1..=32 lowercase ASCII letters, digits and hyphens,
/// starting and ending with a letter or digit.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PageLabel(String);

impl PageLabel {
    pub fn parse(text: &str) -> Result<Self, PageError> {
        validate_label(text)?;
        Ok(Self(text.to_owned()))
    }

    pub fn home() -> Self {
        Self(String::new())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Display for PageLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for PageLabel {
    type Err = PageError;

    fn from_str(s: &str) -> Result<Self, PageError> {
        Self::parse(s)
    }
}

impl Serialize for PageLabel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PageLabel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        PageLabel::parse(&text).map_err(de::Error::custom)
    }
}

/// A 128-hex Ed25519 signature as carried in a page claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSignature([u8; 64]);

impl PageSignature {
    pub fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    pub fn parse(text: &str) -> Result<Self, PageError> {
        let bytes: [u8; 64] = decode_lower_hex(text, 128).ok_or(PageError::BadClaim)?;
        Ok(Self(bytes))
    }
}

impl fmt::Display for PageSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl Serialize for PageSignature {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PageSignature {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        PageSignature::parse(&text).map_err(de::Error::custom)
    }
}

/// Strict lowercase hex decode: exact character length, lowercase only.
fn decode_lower_hex<const N: usize>(text: &str, chars: usize) -> Option<[u8; N]> {
    if text.len() != chars
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let bytes = hex::decode(text).ok()?;
    bytes.try_into().ok()
}

/// Strict NodeId hex (64 lowercase characters, not all zero) for the page claim JSON.
pub mod strict_node_id {
    use crate::NodeId;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(id: &NodeId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(id.as_bytes()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NodeId, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom(
                "expected 64 lowercase hex characters for identity",
            ));
        }
        let bytes: [u8; 32] = hex::decode(&text)
            .map_err(de::Error::custom)?
            .try_into()
            .map_err(|_| de::Error::custom("expected 64 lowercase hex characters for identity"))?;
        if bytes == [0; 32] {
            return Err(de::Error::custom("identity must not be all zero"));
        }
        Ok(NodeId(bytes))
    }
}

/// Label rule: empty (home page) or `^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$`.
pub fn validate_label(label: &str) -> Result<(), PageError> {
    let bytes = label.as_bytes();
    if bytes.len() > MAX_PAGE_LABEL_BYTES {
        return Err(PageError::BadLabel);
    }
    if bytes.is_empty() {
        return Ok(());
    }
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let edge = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !bytes.iter().all(|b| allowed(*b)) || !edge(bytes[0]) || !edge(bytes[bytes.len() - 1]) {
        return Err(PageError::BadLabel);
    }
    Ok(())
}

/// Title rule: valid UTF-8 of 1..=80 bytes, no NUL or C0/C1 controls, and no invisible or
/// direction-changing characters (the same set the Nearby name filter uses). Check marks
/// are fine in a title.
pub fn validate_title(title: &str) -> Result<(), PageError> {
    if title.is_empty() || title.len() > MAX_PAGE_TITLE_BYTES {
        return Err(PageError::BadTitle);
    }
    if title
        .chars()
        .any(|c| c == '\0' || c.is_control() || crate::nearby::is_refused_in_name(c))
    {
        return Err(PageError::BadTitle);
    }
    Ok(())
}

/// Combining marks (Mn/Mc/Me) of scripts whose letters need them; `char::is_alphabetic`
/// alone misses marks such as viramas and vowel signs that are not Other_Alphabetic.
fn is_name_mark(c: u32) -> bool {
    matches!(
        c,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            | 0x07EB..=0x07F3
            | 0x0816..=0x082D
            | 0x0859..=0x085B
            | 0x08D3..=0x0902
            | 0x093A
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0981
            | 0x09BC
            | 0x09C1..=0x09C4
            | 0x09CD
            | 0x09E2..=0x09E3
            | 0x0A01..=0x0A02
            | 0x0A3C
            | 0x0A41..=0x0A42
            | 0x0A47..=0x0A48
            | 0x0A4B..=0x0A4D
            | 0x0A51
            | 0x0A70..=0x0A71
            | 0x0A75
            | 0x0A81..=0x0A82
            | 0x0ABC
            | 0x0AC1..=0x0AC5
            | 0x0AC7..=0x0AC8
            | 0x0ACD
            | 0x0AE2..=0x0AE3
            | 0x0B01
            | 0x0B3C
            | 0x0B3F
            | 0x0B41..=0x0B44
            | 0x0B4D
            | 0x0B56
            | 0x0B62..=0x0B63
            | 0x0B82
            | 0x0BC0
            | 0x0BCD
            | 0x0C00
            | 0x0C04
            | 0x0C3E..=0x0C40
            | 0x0C46..=0x0C48
            | 0x0C4A..=0x0C4D
            | 0x0C55..=0x0C56
            | 0x0C62..=0x0C63
            | 0x0C81
            | 0x0CBC
            | 0x0CBF
            | 0x0CC6
            | 0x0CCC..=0x0CCD
            | 0x0CE2..=0x0CE3
            | 0x0D00..=0x0D01
            | 0x0D3B..=0x0D3C
            | 0x0D41..=0x0D44
            | 0x0D4D
            | 0x0D62..=0x0D63
            | 0x0DCA
            | 0x0DD2..=0x0DD6
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x0F18..=0x0F19
            | 0x0F35
            | 0x0F37
            | 0x0F39
            | 0x0F71..=0x0F7E
            | 0x0F80..=0x0F84
            | 0x0F86..=0x0F87
            | 0x102D..=0x1030
            | 0x1032..=0x1037
            | 0x1039..=0x103A
            | 0x103D..=0x103E
            | 0x1058..=0x1059
            | 0x105E..=0x1060
            | 0x1071..=0x1074
            | 0x1082
            | 0x1085..=0x1086
            | 0x108D
            | 0x109D
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

/// Claimed author name rule (main thread decision 7, names research section 8 point 9):
/// a list of what is ALLOWED: Unicode letters, marks and decimal digits of any script,
/// single spaces, hyphen and the plain apostrophe U+0027. No circled letters or other
/// symbol look-alikes, no invisible or direction-changing characters, 0..=64 bytes,
/// trimmed, no NUL or control characters.
pub fn validate_name(name: &str) -> Result<(), PageError> {
    if name.len() > MAX_PAGE_NAME_BYTES {
        return Err(PageError::BadName);
    }
    if name.trim() != name || name.contains("  ") {
        return Err(PageError::BadName);
    }
    for c in name.chars() {
        if c == ' ' || c == '-' || c == '\'' {
            continue;
        }
        if c == '\0' || c.is_control() || crate::nearby::is_refused_in_name(c) {
            return Err(PageError::BadName);
        }
        let cp = c as u32;
        // Circled letters and numbers are letters/digits to std but look like checked marks.
        if matches!(
            cp,
            0x2460..=0x24FF | 0x2776..=0x2793 | 0x3200..=0x33FF | 0x1F100..=0x1F1FF
        ) {
            return Err(PageError::BadName);
        }
        if !(c.is_alphabetic() || c.is_numeric() || is_name_mark(cp)) {
            return Err(PageError::BadName);
        }
    }
    Ok(())
}

/// A verified signed page header. `bytes` are the exact bytes carried and signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageHeader {
    pub page_key: PageKey,
    pub label: PageLabel,
    pub page_version: u64,
    pub publish_ms: u64,
    pub end_ms: u64,
    pub gone: bool,
    pub title: String,
    pub name: String,
    pub content_len: u32,
    pub content_sha256: [u8; 32],
    pub signature: [u8; 64],
    bytes: Vec<u8>,
}

fn header_signed_message(prefix: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(PAGE_HEADER_DOMAIN.len() + prefix.len());
    message.extend_from_slice(PAGE_HEADER_DOMAIN);
    message.extend_from_slice(prefix);
    message
}

fn check_header_fields(
    gone: bool,
    page_version: u64,
    publish_ms: u64,
    end_ms: u64,
    content_len: u32,
    content_sha256: &[u8; 32],
) -> Result<(), PageError> {
    if page_version == 0 {
        return Err(PageError::BadHeader);
    }
    if end_ms != 0 && end_ms <= publish_ms {
        return Err(PageError::BadHeader);
    }
    if gone {
        if content_len != 0 || content_sha256 != &[0; 32] {
            return Err(PageError::BadHeader);
        }
    } else {
        if content_len == 0 || content_len as usize > MAX_PAGE_HTML_BYTES {
            return Err(PageError::TooLarge);
        }
        if content_sha256 == &[0; 32] {
            return Err(PageError::BadHeader);
        }
    }
    Ok(())
}

impl PageHeader {
    /// Lay out, sign and verify one header from its fields. The page key is the signing
    /// key's public key (never derived from the node identity).
    #[allow(clippy::too_many_arguments)]
    pub fn sign(
        signer: &SigningKey,
        label: &PageLabel,
        page_version: u64,
        publish_ms: u64,
        end_ms: u64,
        gone: bool,
        title: &str,
        name: &str,
        content_len: u32,
        content_sha256: [u8; 32],
    ) -> Result<Self, PageError> {
        validate_label(label.as_str())?;
        validate_title(title)?;
        validate_name(name)?;
        check_header_fields(
            gone,
            page_version,
            publish_ms,
            end_ms,
            content_len,
            &content_sha256,
        )?;
        let page_key = PageKey::from_signing_key(signer);
        let mut bytes = Vec::with_capacity(
            PAGE_HEADER_FIXED_BYTES + label.as_str().len() + title.len() + name.len(),
        );
        bytes.push(PAGE_HEADER_VERSION);
        bytes.extend_from_slice(page_key.as_bytes());
        bytes.push(label.as_str().len() as u8);
        bytes.extend_from_slice(label.as_str().as_bytes());
        bytes.extend_from_slice(&page_version.to_be_bytes());
        bytes.extend_from_slice(&publish_ms.to_be_bytes());
        bytes.extend_from_slice(&end_ms.to_be_bytes());
        bytes.push(if gone { 1 } else { 0 });
        bytes.extend_from_slice(&(title.len() as u16).to_be_bytes());
        bytes.extend_from_slice(title.as_bytes());
        bytes.extend_from_slice(&(name.len() as u16).to_be_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&content_len.to_be_bytes());
        bytes.extend_from_slice(&content_sha256);
        let signature = signer
            .sign(&header_signed_message(&bytes))
            .map_err(|_| PageError::BadSignature)?;
        bytes.extend_from_slice(&signature);
        if bytes.len() > MAX_PAGE_HEADER_BYTES {
            return Err(PageError::BadHeader);
        }
        Self::decode_verified(&bytes)
    }

    /// Parse exactly one header and verify its signature. Size is checked before any
    /// parsing; truncation, trailing bytes, any field rule violation or a bad signature fail.
    pub fn decode_verified(bytes: &[u8]) -> Result<Self, PageError> {
        if bytes.len() > MAX_PAGE_HEADER_BYTES {
            return Err(PageError::BadHeader);
        }
        if bytes.len() < PAGE_HEADER_FIXED_BYTES {
            return Err(PageError::BadHeader);
        }
        let mut at = 0usize;
        let take = |at: &mut usize, n: usize| -> Result<&[u8], PageError> {
            let end = at.checked_add(n).ok_or(PageError::BadHeader)?;
            if end > bytes.len() {
                return Err(PageError::BadHeader);
            }
            let slice = &bytes[*at..end];
            *at = end;
            Ok(slice)
        };
        let version = take(&mut at, 1)?[0];
        if version != PAGE_HEADER_VERSION {
            return Err(PageError::BadHeader);
        }
        let mut key_bytes = [0_u8; 32];
        key_bytes.copy_from_slice(take(&mut at, 32)?);
        let page_key = PageKey::from_bytes(key_bytes).map_err(|_| PageError::BadHeader)?;
        let label_len = usize::from(take(&mut at, 1)?[0]);
        if label_len > MAX_PAGE_LABEL_BYTES {
            return Err(PageError::BadLabel);
        }
        let label_bytes = take(&mut at, label_len)?;
        let label_text = std::str::from_utf8(label_bytes).map_err(|_| PageError::BadLabel)?;
        let label = PageLabel::parse(label_text)?;
        let page_version = u64::from_be_bytes(take(&mut at, 8)?.try_into().unwrap());
        let publish_ms = u64::from_be_bytes(take(&mut at, 8)?.try_into().unwrap());
        let end_ms = u64::from_be_bytes(take(&mut at, 8)?.try_into().unwrap());
        let flags = take(&mut at, 1)?[0];
        if flags & 0xFE != 0 {
            return Err(PageError::BadHeader);
        }
        let gone = flags & 1 != 0;
        let title_len = usize::from(u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()));
        if title_len == 0 || title_len > MAX_PAGE_TITLE_BYTES {
            return Err(PageError::BadTitle);
        }
        let title_bytes = take(&mut at, title_len)?;
        let title = std::str::from_utf8(title_bytes)
            .map_err(|_| PageError::BadTitle)?
            .to_owned();
        validate_title(&title)?;
        let name_len = usize::from(u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()));
        if name_len > MAX_PAGE_NAME_BYTES {
            return Err(PageError::BadName);
        }
        let name_bytes = take(&mut at, name_len)?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| PageError::BadName)?
            .to_owned();
        validate_name(&name)?;
        let content_len = u32::from_be_bytes(take(&mut at, 4)?.try_into().unwrap());
        let mut content_sha256 = [0_u8; 32];
        content_sha256.copy_from_slice(take(&mut at, 32)?);
        check_header_fields(
            gone,
            page_version,
            publish_ms,
            end_ms,
            content_len,
            &content_sha256,
        )?;
        let signed_len = at;
        let sig_bytes = take(&mut at, 64)?;
        if at != bytes.len() {
            return Err(PageError::BadHeader);
        }
        let mut signature = [0_u8; 64];
        signature.copy_from_slice(sig_bytes);
        if !verify_signature(
            page_key.as_bytes(),
            &header_signed_message(&bytes[..signed_len]),
            &signature,
        ) {
            return Err(PageError::BadSignature);
        }
        Ok(Self {
            page_key,
            label,
            page_version,
            publish_ms,
            end_ms,
            gone,
            title,
            name,
            content_len,
            content_sha256,
            signature,
            bytes: bytes.to_vec(),
        })
    }

    /// The exact bytes carried and signed.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn signature(&self) -> &[u8; 64] {
        &self.signature
    }

    /// Check a complete page item (header bytes already verified as this header, plus the
    /// HTML bytes if any) against the signed header and the offer's whole-item SHA-256.
    /// Gone pages carry no HTML and hash the header alone.
    pub fn check_item(&self, html: &[u8], item_hash: &[u8; 32]) -> Result<(), PageError> {
        if self.gone {
            if !html.is_empty() {
                return Err(PageError::BadHeader);
            }
            let digest: [u8; 32] = Sha256::digest(self.bytes()).into();
            if &digest != item_hash {
                return Err(PageError::BadHeader);
            }
            return Ok(());
        }
        if html.len() != self.content_len as usize {
            return Err(PageError::BadHeader);
        }
        let html_digest: [u8; 32] = Sha256::digest(html).into();
        if html_digest != self.content_sha256 {
            return Err(PageError::BadHeader);
        }
        let mut whole = Vec::with_capacity(self.bytes.len() + html.len());
        whole.extend_from_slice(&self.bytes);
        whole.extend_from_slice(html);
        let whole_digest: [u8; 32] = Sha256::digest(&whole).into();
        if &whole_digest != item_hash {
            return Err(PageError::BadHeader);
        }
        Ok(())
    }
}

/// `"pathweft/page-claim/v1\0" || identity_bytes || page_key_bytes`.
fn claim_message(identity: &NodeId, page_key: &PageKey) -> Vec<u8> {
    let mut message = Vec::with_capacity(PAGE_CLAIM_DOMAIN.len() + 64);
    message.extend_from_slice(PAGE_CLAIM_DOMAIN);
    message.extend_from_slice(identity.as_bytes());
    message.extend_from_slice(page_key.as_bytes());
    message
}

/// Ed25519 signature by the page key over the claim message.
pub fn claim_signature(page_signer: &SigningKey, identity: &NodeId) -> [u8; 64] {
    let page_key = PageKey::from_signing_key(page_signer);
    page_signer
        .sign(&claim_message(identity, &page_key))
        .unwrap_or([0; 64])
}

/// Verify a claim signature with the page key.
pub fn verify_claim_signature(page_key: &PageKey, identity: &NodeId, signature: &[u8; 64]) -> bool {
    verify_signature(
        page_key.as_bytes(),
        &claim_message(identity, page_key),
        signature,
    )
}

/// Claim: "this page key is mine". Ratchet-only `Inner::PageClaim` carries these fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageClaim {
    pub page_key: PageKey,
    #[serde(with = "strict_node_id")]
    pub identity: NodeId,
    pub signature: PageSignature,
}

impl PageClaim {
    pub fn sign(page_signer: &SigningKey, identity: NodeId) -> Self {
        let page_key = PageKey::from_signing_key(page_signer);
        let signature = PageSignature::from_bytes(claim_signature(page_signer, &identity));
        Self {
            page_key,
            identity,
            signature,
        }
    }

    pub fn verify(&self) -> bool {
        verify_claim_signature(&self.page_key, &self.identity, self.signature.as_bytes())
    }
}

/// The `shelf` list carried inside `Inner::PageClaim` (docs/names-and-visits-design.md V):
/// `{"version":<ms>,"pages":["<base64 signed header>", ...]}`. The default (version 0, no
/// pages) is omitted from the claim JSON; any version above 0 is carried even with no pages
/// so a visitor learns that the list became empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageShelf {
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub pages: Vec<String>,
}

impl PageShelf {
    pub fn is_empty(&self) -> bool {
        self.version == 0 && self.pages.is_empty()
    }

    /// Build a shelf from already-signed headers, carrying exact header bytes in standard
    /// base64 with padding.
    pub fn from_headers(version: u64, headers: &[PageHeader]) -> Self {
        Self {
            version,
            pages: headers
                .iter()
                .map(|header| BASE64.encode(header.bytes()))
                .collect(),
        }
    }

    /// Wire-shape check used by `Inner::validate`: at most eight headers. Everything that can
    /// make the whole list be dropped instead of the claim (base64, signature, key, labels) is
    /// checked by [`PageShelf::verify`] when a list is received.
    pub fn validate_wire(&self) -> Result<(), PageError> {
        if self.pages.len() > MAX_SHELF_PAGES {
            return Err(PageError::BadShelf);
        }
        Ok(())
    }

    /// Verify every header in the list against `page_key`: strict base64, signed header that
    /// verifies, belongs to this page key, no label twice, at most eight. Any failure rejects
    /// the whole list. Returns the headers in the order carried.
    pub fn verify(&self, page_key: &PageKey) -> Result<Vec<PageHeader>, PageError> {
        self.validate_wire()?;
        if self.version == 0 && !self.pages.is_empty() {
            return Err(PageError::BadShelf);
        }
        let mut labels = BTreeSet::new();
        let mut headers = Vec::with_capacity(self.pages.len());
        for text in &self.pages {
            let bytes = BASE64.decode(text).map_err(|_| PageError::BadShelf)?;
            if BASE64.encode(&bytes) != *text
                || bytes.is_empty()
                || bytes.len() > MAX_PAGE_HEADER_BYTES
            {
                return Err(PageError::BadShelf);
            }
            let header = PageHeader::decode_verified(&bytes).map_err(|_| PageError::BadShelf)?;
            if header.page_key != *page_key || !labels.insert(header.label.clone()) {
                return Err(PageError::BadShelf);
            }
            headers.push(header);
        }
        Ok(headers)
    }
}

/// Build the link text `pathweft:page/1/<64 lowercase hex key>/<label>` (home ends in `/`).
pub fn page_link(page_key: &PageKey, label: &PageLabel) -> Result<String, PageError> {
    validate_label(label.as_str())?;
    Ok(format!("{PAGE_LINK_PREFIX}{page_key}/{label}"))
}

/// Strict link parsing: key and label exact, no checksum, no extras.
pub fn parse_page_link(text: &str) -> Result<(PageKey, PageLabel), PageError> {
    if text.len() > MAX_PAGE_LINK_CHARS {
        return Err(PageError::BadLink);
    }
    let rest = text
        .strip_prefix(PAGE_LINK_PREFIX)
        .ok_or(PageError::BadLink)?;
    if rest.len() < 65 {
        return Err(PageError::BadLink);
    }
    let (key_text, after_key) = rest.split_at(64);
    let label_text = after_key.strip_prefix('/').ok_or(PageError::BadLink)?;
    let key = PageKey::parse(key_text).map_err(|_| PageError::BadLink)?;
    let label = PageLabel::parse(label_text).map_err(|_| PageError::BadLink)?;
    Ok((key, label))
}

/// Publish time = max(last publish time + 1, now), never zero when first publishing.
pub fn next_publish_ms(last_publish_ms: u64, now_ms: u64) -> u64 {
    last_publish_ms.saturating_add(1).max(now_ms)
}

/// Next version = max(last version + 1, publish time); returns `(version, publish_ms)`.
pub fn next_page_version(last_version: u64, last_publish_ms: u64, now_ms: u64) -> (u64, u64) {
    let publish_ms = next_publish_ms(last_publish_ms, now_ms);
    let version = last_version.saturating_add(1).max(publish_ms);
    (version, publish_ms)
}

/// Refuse a page whose version or publish time is more than 86,400,000 ms ahead of this
/// phone's clock.
pub fn check_page_not_future(
    page_version: u64,
    publish_ms: u64,
    now_ms: u64,
) -> Result<(), PageError> {
    let ceiling = now_ms.saturating_add(PAGE_FUTURE_MS);
    if page_version > ceiling || publish_ms > ceiling {
        return Err(PageError::FromFuture);
    }
    Ok(())
}

/// SHA-256 of the plain HTML page (the header's content hash).
pub fn page_content_hash(html: &[u8]) -> [u8; 32] {
    Sha256::digest(html).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Inner;
    use crate::item::{
        ITEM_PIECE_BYTES, ItemCodec, ItemKind, PageMeta, PhotoMeta, VoiceMeta, item_hash,
        open_item_piece, seal_item_piece, validate_item_offer,
    };
    use uuid::Uuid;

    fn key() -> SigningKey {
        SigningKey::from_seed([0x11; 32]).unwrap()
    }

    fn other_key() -> SigningKey {
        SigningKey::from_seed([0x22; 32]).unwrap()
    }

    const KNOWN_HTML: &[u8] = b"<p>Hello page</p>";

    fn home_header() -> PageHeader {
        let sha = page_content_hash(KNOWN_HTML);
        PageHeader::sign(
            &key(),
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            "Hello",
            "Aman",
            KNOWN_HTML.len() as u32,
            sha,
        )
        .unwrap()
    }

    fn gone_header(version: u64, publish_ms: u64) -> PageHeader {
        PageHeader::sign(
            &key(),
            &PageLabel::home(),
            version,
            publish_ms,
            0,
            true,
            "Hello",
            "Aman",
            0,
            [0; 32],
        )
        .unwrap()
    }

    /// Raw signed header for testing rules that `sign` refuses (bad UTF-8, control title).
    #[allow(clippy::too_many_arguments)]
    fn raw_header(
        signer: &SigningKey,
        label: &[u8],
        page_version: u64,
        publish_ms: u64,
        end_ms: u64,
        gone: bool,
        title: &[u8],
        name: &[u8],
        content_len: u32,
        content_sha256: [u8; 32],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.push(PAGE_HEADER_VERSION);
        bytes.extend_from_slice(&signer.public_bytes());
        bytes.push(label.len() as u8);
        bytes.extend_from_slice(label);
        bytes.extend_from_slice(&page_version.to_be_bytes());
        bytes.extend_from_slice(&publish_ms.to_be_bytes());
        bytes.extend_from_slice(&end_ms.to_be_bytes());
        bytes.push(if gone { 1 } else { 0 });
        bytes.extend_from_slice(&(title.len() as u16).to_be_bytes());
        bytes.extend_from_slice(title);
        bytes.extend_from_slice(&(name.len() as u16).to_be_bytes());
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(&content_len.to_be_bytes());
        bytes.extend_from_slice(&content_sha256);
        let signature = signer.sign(&header_signed_message(&bytes)).unwrap();
        bytes.extend_from_slice(&signature);
        bytes
    }

    fn page_offer(header: &PageHeader, html: &[u8], meta: Option<PageMeta>) -> Inner {
        let mut item = header.bytes().to_vec();
        item.extend_from_slice(html);
        let hash = item_hash(&item);
        let page_count = item.len().div_ceil(ITEM_PIECE_BYTES);
        let piece_count = u16::try_from(page_count).unwrap();
        Inner::ItemOffer {
            item_id: Uuid::from_bytes([0x44; 16]),
            item_kind: ItemKind::Page,
            group_id: None,
            total_len: item.len() as u32,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count,
            hash,
            expiry_ms: 1_800_000_000_000,
            sent_at_ms: 0,
            key: [0x33; 32],
            photo: None,
            voice: None,
            page: meta,
            duration_ms: None,
            codec: None,
            store: None,
        }
    }

    fn good_meta(header: &PageHeader) -> PageMeta {
        PageMeta {
            header_len: header.bytes().len() as u32,
            page_key: header.page_key,
            label: header.label.clone(),
            version: header.page_version,
            gone: header.gone,
            visit: false,
        }
    }

    /// V1: valid home header (empty label, title `Hello`, name `Aman`, known HTML):
    /// exact bytes/hex. Fixed seed 0x11 repeated 32 times.
    #[test]
    fn v1_home_header_exact_bytes() {
        let header = home_header();
        assert_eq!(
            hex::encode(header.bytes()),
            "01d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737000000000000000001000001a3185c5000000000000000000000000548656c6c6f0004416d616e00000011d44d2d3b4b193a9c3d7d0d9df8d9cea8bebe6929ea73a09975af89af797b9854ccd09206d60640bcc60e36ff743c3ddd8cb5bc17452d632c751a1d4fb8e87dbf9c819e90b6e21b30ec03997f8cc92a1366ee8a01604c7f7fd80febad574a0302"
        );
        assert_eq!(header.page_key, PageKey::from_signing_key(&key()));
        let decoded = PageHeader::decode_verified(header.bytes()).unwrap();
        assert_eq!(decoded, header);
        assert_eq!(decoded.label.as_str(), "");
        assert_eq!(decoded.title, "Hello");
        assert_eq!(decoded.name, "Aman");
        assert_eq!(decoded.page_version, 1);
        assert_eq!(decoded.publish_ms, 1_800_000_000_000);
        assert_eq!(decoded.end_ms, 0);
        assert!(!decoded.gone);
        assert_eq!(decoded.content_len, KNOWN_HTML.len() as u32);
        assert_eq!(decoded.content_sha256, page_content_hash(KNOWN_HTML));
        assert_eq!(header.bytes().len(), 163 + 5 + 4);
    }

    /// V2: each field mutated alone fails, plus truncation and trailing bytes.
    #[test]
    fn v2_header_mutations_truncation_trailing_fail() {
        let header = home_header();
        let bytes = header.bytes();
        // Offsets: version 0, page key 1..33, label len 33, label 34..34,
        // version 34..42, publish 42..50, end 50..58, flags 58, title len 59..61,
        // title 61..66, name len 66..68, name 68..72, content len 72..76,
        // sha 76..108, signature 108..172.
        for at in 0..bytes.len() {
            let mut bad = bytes.to_vec();
            bad[at] ^= 0x01;
            assert!(
                PageHeader::decode_verified(&bad).is_err(),
                "byte {at} mutation verified"
            );
        }
        let mut truncated = bytes.to_vec();
        truncated.pop();
        assert!(PageHeader::decode_verified(&truncated).is_err());
        let mut trailing = bytes.to_vec();
        trailing.push(0);
        assert!(PageHeader::decode_verified(&trailing).is_err());
        let mut longer = bytes.to_vec();
        longer.extend_from_slice(&[0; 200]);
        assert!(PageHeader::decode_verified(&longer).is_err());
        assert!(PageHeader::decode_verified(&[]).is_err());
        assert!(PageHeader::decode_verified(&bytes[..PAGE_HEADER_FIXED_BYTES - 1]).is_err());
    }

    /// V3: labels valid and invalid.
    #[test]
    fn v3_labels() {
        for good in ["", "a", "home", "a-b", "a0"] {
            assert!(validate_label(good).is_ok(), "label {good:?}");
            assert!(PageLabel::parse(good).is_ok());
        }
        let good32 = "a".repeat(32);
        let good_mid = format!("a{}b", "b".repeat(30));
        for good in [good32.as_str(), good_mid.as_str()] {
            assert!(validate_label(good).is_ok(), "label {good:?}");
            assert!(PageLabel::parse(good).is_ok());
        }
        for bad in [
            "A",
            "Home",
            "-a",
            "a-",
            &"a".repeat(33),
            "a b",
            "a/b",
            "é",
            "a_b",
            "a.b",
            "a\n",
        ] {
            assert!(validate_label(bad).is_err(), "label {bad:?}");
        }
    }

    /// V4: claimed names by the allow-list: the 21 names to refuse and 11 to accept from
    /// names research section 8 point 9, plus the earlier examples.
    #[test]
    fn v4_names_allow_list() {
        let refuse = [
            "aman.esdy.cc".to_string(),
            "a@b".to_string(),
            "a/b".to_string(),
            "✓ Aman".to_string(),
            "✔".to_string(),
            "✅".to_string(),
            "☑".to_string(),
            "a".repeat(65),
            "a\0b".to_string(),
            // The 21 test names to refuse (names research section 8 point 9).
            "aman\u{2024}esdy\u{2024}cc".to_string(),
            "aman\u{FF0E}esdy\u{FF0E}cc".to_string(),
            "aman\u{00B7}esdy\u{00B7}cc".to_string(),
            "aman\u{3002}esdy\u{3002}cc".to_string(),
            "aman\u{0970}esdy\u{0970}cc".to_string(),
            "aman\u{0964}esdy".to_string(),
            "aman\u{FF20}esdy".to_string(),
            "aman\u{2215}menu".to_string(),
            "Aman \u{221A}".to_string(),
            "Aman \u{1F535}".to_string(),
            "Aman \u{1F5F9}".to_string(),
            "Aman \u{2612}".to_string(),
            "Aman \u{1F6E1}".to_string(),
            "Aman \u{1F165}".to_string(),
            "Aman \u{24E5}".to_string(),
            "Aman \u{272A}".to_string(),
            "Aman \u{202E}x".to_string(),
            "A\u{200B}man".to_string(),
            "Aman\u{2028}By Riya".to_string(),
            "Riya\u{2019}, your contact".to_string(),
            format!("\"Riya, your contact\"{}{}", " ".repeat(40), "x"),
        ];
        assert_eq!(refuse.len(), 30); // 9 earlier examples + 21 allow-list test names
        for bad in refuse {
            assert!(validate_name(&bad).is_err(), "name {bad:?} accepted");
        }
        for trimmed in [" Aman", "Aman ", "A  man", "Aman\t", "Aman\n"] {
            assert!(validate_name(trimmed).is_err(), "name {trimmed:?} accepted");
        }
        let accept = [
            "Aman",
            "अमन वर्मा",
            "O'Brien",
            "Trek Club 7",
            "Ana-María",
            "ஆனந்த்",
            "محمد",
            "李雷",
            "Zoë",
            "রিয়া",
            "ਗੁਰਪ੍ਰੀਤ",
        ];
        assert_eq!(accept.len(), 11);
        for good in accept {
            assert!(validate_name(good).is_ok(), "name {good:?} refused");
            assert!(good.len() <= MAX_PAGE_NAME_BYTES);
        }
        assert!(validate_name("").is_ok());
    }

    /// V5: title 1/80 valid; 81/control/bad UTF-8/invisible/direction invalid.
    #[test]
    fn v5_titles() {
        assert!(validate_title("a").is_ok());
        assert!(validate_title(&"a".repeat(80)).is_ok());
        assert!(validate_title("Packing list ✅").is_ok());
        assert!(validate_title(&"a".repeat(81)).is_err());
        assert!(validate_title("").is_err());
        assert!(validate_title("bad\0title").is_err());
        assert!(validate_title("bad\u{0007}title").is_err());
        assert!(validate_title("bad\u{0085}title").is_err());
        assert!(validate_title("bad\u{202E}title").is_err());
        assert!(validate_title("bad\u{200B}title").is_err());
        assert!(validate_title("bad\u{2028}title").is_err());
        assert!(validate_title("bad\u{FE0F}title").is_err());
        // Bad UTF-8 title in a correctly signed header is refused.
        let sha = page_content_hash(KNOWN_HTML);
        let bad_utf8 = raw_header(
            &key(),
            b"",
            1,
            1_800_000_000_000,
            0,
            false,
            &[0xFF, 0xFE],
            b"Aman",
            KNOWN_HTML.len() as u32,
            sha,
        );
        assert!(PageHeader::decode_verified(&bad_utf8).is_err());
        // A control title, even correctly signed, is refused.
        let control = raw_header(
            &key(),
            b"",
            1,
            1_800_000_000_000,
            0,
            false,
            b"bad\x07",
            b"Aman",
            KNOWN_HTML.len() as u32,
            sha,
        );
        assert!(PageHeader::decode_verified(&control).is_err());
        // An 81-byte title signed raw is refused.
        let long_title = raw_header(
            &key(),
            b"",
            1,
            1_800_000_000_000,
            0,
            false,
            &[b'a'; 81],
            b"Aman",
            KNOWN_HTML.len() as u32,
            sha,
        );
        assert!(PageHeader::decode_verified(&long_title).is_err());
        // 80 bytes is accepted when signed.
        let ok80 = PageHeader::sign(
            &key(),
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            &"a".repeat(80),
            "Aman",
            KNOWN_HTML.len() as u32,
            sha,
        )
        .unwrap();
        assert_eq!(ok80.title.len(), 80);
    }

    /// V6: gone header verifies; gone with HTML or non-gone with len 0 fails.
    #[test]
    fn v6_gone_header() {
        let gone = gone_header(2, 1_800_000_100_000);
        assert!(gone.gone);
        assert_eq!(gone.content_len, 0);
        assert_eq!(gone.content_sha256, [0; 32]);
        assert_eq!(PageHeader::decode_verified(gone.bytes()).unwrap(), gone);
        // Gone with content length or non-zero hash is refused.
        let sha = page_content_hash(KNOWN_HTML);
        for bad in [
            raw_header(
                &key(),
                b"",
                2,
                1_800_000_000_000,
                0,
                true,
                b"Hello",
                b"Aman",
                1,
                [0; 32],
            ),
            raw_header(
                &key(),
                b"",
                2,
                1_800_000_000_000,
                0,
                true,
                b"Hello",
                b"Aman",
                0,
                sha,
            ),
        ] {
            assert!(PageHeader::decode_verified(&bad).is_err());
        }
        assert!(
            PageHeader::sign(
                &key(),
                &PageLabel::home(),
                2,
                1_800_000_000_000,
                0,
                true,
                "Hello",
                "Aman",
                1,
                [0; 32]
            )
            .is_err()
        );
        // Non-gone with length 0 fails.
        assert!(
            PageHeader::sign(
                &key(),
                &PageLabel::home(),
                1,
                1_800_000_000_000,
                0,
                false,
                "Hello",
                "Aman",
                0,
                sha
            )
            .is_err()
        );
        let bad_live = raw_header(
            &key(),
            b"",
            1,
            1_800_000_000_000,
            0,
            false,
            b"Hello",
            b"Aman",
            0,
            sha,
        );
        assert!(PageHeader::decode_verified(&bad_live).is_err());
        // A gone header checks the header alone: no HTML and the header's hash.
        let header_hash = item_hash(gone.bytes());
        assert!(gone.check_item(&[], &header_hash).is_ok());
        assert!(gone.check_item(KNOWN_HTML, &header_hash).is_err());
        let live = home_header();
        let whole_hash = item_hash(&[live.bytes(), KNOWN_HTML].concat());
        assert!(live.check_item(KNOWN_HTML, &whole_hash).is_ok());
        assert!(live.check_item(&[], &whole_hash).is_err());
    }

    /// V7: claim valid; wrong identity/key/signature fails; wire JSON exact.
    #[test]
    fn v7_claim() {
        let identity = crate::NodeId([0x55; 32]);
        let claim = PageClaim::sign(&key(), identity);
        assert!(claim.verify());
        let bytes = Inner::PageClaim {
            page_key: claim.page_key,
            identity: claim.identity,
            signature: claim.signature,
            shelf: PageShelf::default(),
        }
        .to_bytes()
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["kind"], "page_claim");
        assert_eq!(value["version"], crate::FORMAT);
        assert_eq!(value["page_key"], claim.page_key.to_string());
        assert_eq!(
            value["identity"],
            "5555555555555555555555555555555555555555555555555555555555555555"
        );
        assert_eq!(value["signature"].as_str().unwrap().len(), 128);
        let parsed = Inner::from_bytes(&bytes).unwrap();
        assert_eq!(
            parsed,
            Inner::PageClaim {
                page_key: claim.page_key,
                identity,
                signature: claim.signature,
                shelf: PageShelf::default(),
            }
        );
        // Wrong identity fails the signature.
        assert!(!verify_claim_signature(
            &claim.page_key,
            &crate::NodeId([0x56; 32]),
            claim.signature.as_bytes()
        ));
        // Wrong key fails.
        let wrong_key = PageKey::from_signing_key(&other_key());
        assert!(!verify_claim_signature(
            &wrong_key,
            &identity,
            claim.signature.as_bytes()
        ));
        // Mutated signature fails.
        let mut bad_sig = *claim.signature.as_bytes();
        bad_sig[0] ^= 0x01;
        assert!(!verify_claim_signature(
            &claim.page_key,
            &identity,
            &bad_sig
        ));
        let mut bad_json = value.clone();
        bad_json["signature"] = serde_json::json!(hex::encode(bad_sig));
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad_json).unwrap()).is_err());
        // Strict hex: uppercase and extra fields are refused.
        let mut upper = value.clone();
        upper["page_key"] = serde_json::json!(claim.page_key.to_string().to_uppercase());
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&upper).unwrap()).is_err());
        let mut extra = value.clone();
        extra["extra"] = serde_json::json!(1);
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&extra).unwrap()).is_err());
    }

    /// V8: versions: first max(1, now); lower clock -> last+1; +86,400,000 accepted,
    /// +86,400,001 refused.
    #[test]
    fn v8_versions() {
        let now = 1_800_000_000_000u64;
        assert_eq!(next_page_version(0, 0, 0), (1, 1));
        assert_eq!(next_page_version(0, 0, now), (now, now));
        assert_eq!(next_page_version(10, 0, 100), (100, 100));
        // Lower clock: publish time = last publish + 1, version = last + 1.
        assert_eq!(next_page_version(100, 100, 50), (101, 101));
        // A version above the publish time keeps last + 1.
        assert_eq!(next_page_version(1000, 100, 50), (1001, 101));
        assert_eq!(next_publish_ms(0, 0), 1);
        assert_eq!(next_publish_ms(500, 100), 501);
        assert_eq!(next_publish_ms(0, 600), 600);
        // Future check: exactly one day ahead is accepted, 1 ms more is refused.
        assert!(check_page_not_future(now, now + PAGE_FUTURE_MS, now).is_ok());
        assert!(check_page_not_future(now + PAGE_FUTURE_MS, now, now).is_ok());
        assert_eq!(
            check_page_not_future(now, now + PAGE_FUTURE_MS + 1, now),
            Err(PageError::FromFuture)
        );
        assert_eq!(
            check_page_not_future(now + PAGE_FUTURE_MS + 1, now, now),
            Err(PageError::FromFuture)
        );
        assert!(check_page_not_future(now - 1000, now - 999, now).is_ok());
    }

    /// V9: link parse, strict.
    #[test]
    fn v9_links() {
        let key = PageKey::from_signing_key(&key());
        let key_hex = key.to_string();
        let home = page_link(&key, &PageLabel::home()).unwrap();
        assert_eq!(home, format!("pathweft:page/1/{key_hex}/"));
        assert_eq!(parse_page_link(&home).unwrap(), (key, PageLabel::home()));
        let label = PageLabel::parse("home").unwrap();
        let link = page_link(&key, &label).unwrap();
        assert_eq!(link, format!("pathweft:page/1/{key_hex}/home"));
        assert_eq!(parse_page_link(&link).unwrap(), (key, label));
        for bad in [
            format!("pathweft:page/2/{key_hex}/"),
            format!("pathweft:page/1/{}/", key_hex.to_uppercase()),
            format!("pathweft:page/1/{key_hex}"),
            format!("pathweft:page/1/{key_hex}/Home"),
            format!("pathweft:page/1/{key_hex}/a/b"),
            format!("pathweft:page/1/{key_hex}/a b"),
            format!("pathweft:page/1/{key_hex}/home "),
            format!("pathweft:page/1/{key_hex}/home\n"),
            format!("pathweft:page/1/{key_hex}/{}", "a".repeat(33)),
            format!("pathweft:page/1/{}/home", &key_hex[..63]),
            format!(" pathweft:page/1/{key_hex}/"),
            format!("pathweft:page/1/{}", "0".repeat(64)),
        ] {
            assert!(parse_page_link(&bad).is_err(), "link {bad:?} parsed");
        }
    }

    /// V10: PageMeta/offer: max 22 pieces, 65,537 refused, gone needs total_len =
    /// header_len, html_len = 0, header_len 0/513 refused, offer fields equal signed header.
    #[test]
    fn v10_page_meta_and_offer() {
        let header = home_header();
        let meta = good_meta(&header);
        let total = header.bytes().len() as u32 + KNOWN_HTML.len() as u32;
        let hash = item_hash(&[header.bytes(), KNOWN_HTML].concat());
        assert!(meta.check_against_header(&header, total, &hash).is_ok());
        assert!(meta.matches_header(&header));
        // Max page: 512 header slot + 65,536 HTML = 66,048 bytes = 22 pieces.
        let max_meta = PageMeta {
            header_len: 512,
            page_key: header.page_key,
            label: PageLabel::home(),
            version: 1,
            gone: false,
            visit: false,
        };
        let max_total = MAX_PAGE_ITEM_BYTES;
        assert_eq!(max_total, 512 + 65_536);
        assert_eq!(max_total.div_ceil(ITEM_PIECE_BYTES as u32), 22);
        let valid = |kind, total_len, meta: Option<&PageMeta>| {
            validate_item_offer(
                Uuid::from_bytes([1; 16]),
                kind,
                total_len,
                ITEM_PIECE_BYTES as u32,
                total_len.div_ceil(ITEM_PIECE_BYTES as u32) as u16,
                &hash,
                1_800_000_000_000,
                &[0x33; 32],
                None,
                None,
                None,
                None,
                None,
                meta,
            )
        };
        assert!(valid(ItemKind::Page, max_total, Some(&max_meta)).is_ok());
        // 65,537 bytes of HTML is refused even though the whole is under 66,048.
        let over_meta = PageMeta {
            header_len: 163,
            ..max_meta.clone()
        };
        assert!(valid(ItemKind::Page, 163 + 65_537, Some(&over_meta)).is_err());
        // header_len 0 and 513 refused.
        for header_len in [0u32, 513] {
            let bad = PageMeta {
                header_len,
                ..max_meta.clone()
            };
            assert!(valid(ItemKind::Page, 1000, Some(&bad)).is_err());
            assert!(bad.validate(1000).is_err());
        }
        // Gone needs total_len = header_len and html_len = 0.
        let gone_meta = PageMeta {
            header_len: 200,
            gone: true,
            ..max_meta.clone()
        };
        assert!(valid(ItemKind::Page, 200, Some(&gone_meta)).is_ok());
        assert!(valid(ItemKind::Page, 201, Some(&gone_meta)).is_err());
        assert!(valid(ItemKind::Page, 199, Some(&gone_meta)).is_err());
        // Page meta required for page, forbidden for photo/voice.
        assert!(valid(ItemKind::Page, total, None).is_err());
        let photo_meta = PhotoMeta {
            thumbnail_len: 100,
            width: 10,
            height: 10,
            caption: None,
        };
        assert!(
            validate_item_offer(
                Uuid::from_bytes([1; 16]),
                ItemKind::Photo,
                1000,
                ITEM_PIECE_BYTES as u32,
                1,
                &hash,
                1_800_000_000_000,
                &[0x33; 32],
                Some(&photo_meta),
                None,
                None,
                None,
                None,
                Some(&meta),
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                Uuid::from_bytes([1; 16]),
                ItemKind::Voice,
                1000,
                ITEM_PIECE_BYTES as u32,
                1,
                &hash,
                1_800_000_000_000,
                &[0x33; 32],
                None,
                Some(&VoiceMeta { waveform_len: 32 }),
                Some(5000),
                Some(ItemCodec::AacLcMp4),
                None,
                Some(&meta),
            )
            .is_err()
        );
        // Every offer field must equal the signed header; wrong total/hash refused.
        let mut bad = meta.clone();
        bad.header_len += 1;
        assert!(bad.check_against_header(&header, total + 1, &hash).is_err());
        let mut bad = meta.clone();
        bad.page_key = PageKey::from_signing_key(&other_key());
        assert!(bad.check_against_header(&header, total, &hash).is_err());
        let mut bad = meta.clone();
        bad.label = PageLabel::parse("home").unwrap();
        assert!(bad.check_against_header(&header, total, &hash).is_err());
        let mut bad = meta.clone();
        bad.version += 1;
        assert!(bad.check_against_header(&header, total, &hash).is_err());
        let mut bad = meta.clone();
        bad.gone = true;
        assert!(bad.check_against_header(&header, total, &hash).is_err());
        assert!(
            meta.check_against_header(&header, total + 1, &hash)
                .is_err()
        );
        // Real gone header: hash of the header alone; wrong total/hash refused.
        let gone = gone_header(2, 1_800_000_100_000);
        let gone_meta = good_meta(&gone);
        let gone_hash = item_hash(gone.bytes());
        assert!(
            gone_meta
                .check_against_header(&gone, gone.bytes().len() as u32, &gone_hash)
                .is_ok()
        );
        assert!(
            gone_meta
                .check_against_header(&gone, gone.bytes().len() as u32 + 1, &gone_hash)
                .is_err()
        );
        let mut wrong_hash = gone_hash;
        wrong_hash[0] ^= 1;
        assert!(
            gone_meta
                .check_against_header(&gone, gone.bytes().len() as u32, &wrong_hash)
                .is_err()
        );
        // Inner::ItemOffer wire: page field present for page, absent otherwise.
        let offer = page_offer(&header, KNOWN_HTML, Some(meta.clone()));
        let bytes = offer.to_bytes().unwrap();
        assert!(bytes.len() <= crate::MAX_INNER_BYTES);
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), offer);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["item_kind"], "page");
        assert_eq!(value["page"]["version"], 1);
        assert_eq!(value["page"]["gone"], false);
        assert_eq!(value["page"]["header_len"], header.bytes().len());
        assert_eq!(value["page"]["page_key"], header.page_key.to_string());
        assert_eq!(value["page"]["label"], "");
        // The visit flag is left out when false, allowed on a live offer, and refused
        // with gone or inside a group.
        assert!(value["page"].get("visit").is_none());
        let mut visited_meta = meta.clone();
        visited_meta.visit = true;
        let visited = page_offer(&header, KNOWN_HTML, Some(visited_meta.clone()));
        let visited_bytes = visited.to_bytes().unwrap();
        let visited_value: serde_json::Value = serde_json::from_slice(&visited_bytes).unwrap();
        assert_eq!(visited_value["page"]["visit"], true);
        let gone_header = PageHeader::sign(
            &key(),
            &PageLabel::home(),
            2,
            1_800_000_000_000,
            0,
            true,
            "Hello",
            "Aman",
            0,
            [0; 32],
        )
        .unwrap();
        let mut visit_gone = good_meta(&gone_header);
        visit_gone.visit = true;
        assert!(
            page_offer(&gone_header, b"", Some(visit_gone))
                .to_bytes()
                .is_err()
        );
        let mut grouped = visited.clone();
        if let Inner::ItemOffer { group_id, .. } = &mut grouped {
            *group_id = Some("11".repeat(32).parse().unwrap());
        }
        assert!(grouped.to_bytes().is_err());
        assert!(visited.to_bytes().is_ok());
        // Page kind without page metadata fails validation.
        let no_meta = page_offer(&header, KNOWN_HTML, None);
        assert!(no_meta.to_bytes().is_err());
        // Page metadata with a field changed does not match the header.
        let mut bad = meta.clone();
        bad.version = 2;
        assert!(bad.check_against_header(&header, total, &hash).is_err());
        // Extra field or uppercase key in page JSON is refused.
        let mut extra = value.clone();
        extra["page"]["extra"] = serde_json::json!(1);
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&extra).unwrap()).is_err());
        let mut upper = value.clone();
        upper["page"]["page_key"] = serde_json::json!(header.page_key.to_string().to_uppercase());
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&upper).unwrap()).is_err());
        // Photo offer with a page field is refused.
        let mut photo_json = value.clone();
        photo_json["item_kind"] = serde_json::json!("photo");
        photo_json["page"] = value["page"].clone();
        photo_json["photo"] = serde_json::json!({
            "thumbnail_len": 100, "width": 10, "height": 10
        });
        assert!(
            serde_json::from_slice::<Inner>(&serde_json::to_vec(&photo_json).unwrap()).is_err()
        );
    }

    /// V11: piece vector (header ‖ HTML, fixed id/K, first/last piece, AEAD/hash).
    #[test]
    fn v11_piece_vector() {
        let html: Vec<u8> = (0..4000).map(|i| b'a' + (i % 26) as u8).collect();
        let sha = page_content_hash(&html);
        let header = PageHeader::sign(
            &key(),
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            "Hello",
            "Aman",
            html.len() as u32,
            sha,
        )
        .unwrap();
        let mut item = header.bytes().to_vec();
        item.extend_from_slice(&html);
        let total = item.len() as u32;
        assert!(total > ITEM_PIECE_BYTES as u32 && total <= 2 * ITEM_PIECE_BYTES as u32 + 200);
        let piece_count = total.div_ceil(ITEM_PIECE_BYTES as u32) as u16;
        assert_eq!(piece_count, 2);
        let hash = item_hash(&item);
        let id = Uuid::from_bytes(
            hex::decode("00112233445566778899aabbccddeeff")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let k: [u8; 32] = core::array::from_fn(|i| i as u8);
        let first = seal_item_piece(
            &k,
            &id,
            0,
            piece_count,
            total,
            &hash,
            &item[..ITEM_PIECE_BYTES],
        )
        .unwrap();
        let last_len = item.len() - ITEM_PIECE_BYTES;
        let last = seal_item_piece(
            &k,
            &id,
            1,
            piece_count,
            total,
            &hash,
            &item[ITEM_PIECE_BYTES..],
        )
        .unwrap();
        assert_eq!(first.len(), ITEM_PIECE_BYTES + crate::ITEM_PIECE_TAG_BYTES);
        assert_eq!(last.len(), last_len + crate::ITEM_PIECE_TAG_BYTES);
        assert_eq!(
            &*open_item_piece(&k, &id, 0, piece_count, total, &hash, &first).unwrap(),
            &item[..ITEM_PIECE_BYTES]
        );
        assert_eq!(
            &*open_item_piece(&k, &id, 1, piece_count, total, &hash, &last).unwrap(),
            &item[ITEM_PIECE_BYTES..]
        );
        assert_eq!(
            hex::encode(hash),
            "89ded9f6886371dadc1352cfc9f9edcbfa631d01cf5899d6eb0689316371ec24"
        );
        assert_eq!(
            hex::encode(&first),
            "4ee8ff21de1ebe13448f0249f70b3fb65907539020a978da82fab1aa95698b30d9204aedad43914cc27e05becab3a965d7eb1c6dc592d2c20a16417e3b7444c83a75f4df371ad1f981889f70167f4528b141ed4271153eb4704e965a25749fbd5c5adf5696c9b87a22db35e6f44d1b6b5cd10b26e67f7161aadf6a6c4beec804feda236f4857542bd57ef362145ec783722398622cea48a18da0fb22bfff2a23cd127bb9823a23a94c687a7bbca2ea8e59bfb7c6e53035cc6179deae6a5f7acf70dd2d18ba85d7654ac7ebdb22a60e6ed3305a53e03675f938a890c7df92943af3aaffd80842e5818c8325614c055b36045ebb5cfb86166d8b581e1d4e153ad7fc3d72e7a12e6def7702010d3a10d109ea1484d25ddee0ea72eb946f965f6a8d5188c8e362e9038a6894c526306d176c2741f8b90e548bde6743c1b909bf96e5dc27690ab6454312b4b5d5de1a626afe293c6731d6df90fda61624d6c7d8e5ca75d9259cdbcdae9c48bf1df0c01c98eb6cbdc83422b7795e744b10b092b8fef06f099989a5c096383c795eff1c00ad69b3f5a4462bed1c91ff666d9246e74f7e0da2efab4df06f815f49348bca37a2ae95f3bc8d5c0c76481f7b4be7a1e5b656b2cd0c18b217dca0d3a9e69af3be2f7ea9d00db49b24adb69b2f9339fed4fcd6a7af0af683e7b473adc35b4645af5f9baff39885a6476ef33cead5843b8fa6209522f568bf309e4b7a535d7ae6fa0492bd07bf74d56861b0389142c7e36dc9404a7164221648ddc88066b2566e7498d5ec6d55b942d837cc797da93dd224b83ea282bc77da7865e7bc066b06994d9a22861ff1d90f9c98e9fdaa4ee1d1b89de393ba480ca6f656a002b5581e26c275c5c1c5ba62650854904e05065aba51dc5841bdff0238073b0933954da1483e09fdd3bc6a29c4087c186df2613aeca20743364d109ee380f24b3a1372634b8d52514b8260c67362c60f3ca6e88e83aaaf1eb54e4868017d5f6b4f2551dc7557e8f174729d1d482f98b4e6e0a8dac7732378fb5b0712617e13dcf2f9958a62172d372f1a5978d74e34c846b45430cfc6ecc4f898676c931124a669bce3a683c3957ee813bced2e0165de9dd0cc044eefbdcc74ed1c16bfbe7ad98d33f1bfc1cc4f42772d80e647326ffea4e649aeec5ef589b8901f0cd100199f6c3bc4b77eff6f361bce6641a41f18150167d54596673fa945c2817eac776db322566ca66e3b5db7eb58febc2242bd97ac40e431dd13460767dfd03c15578105b5230d49f34042e1b80383978745af7c5ae025728ab9b3e93ad3689df8bf020b37b5299a08dd06669697534bc7f0ed28fbe1680ac923631ab7ef310ef7cca9a2c61062c4e7f1bd5f71f9bcf39d40983dca8d509e00dff8ac9ec6241f4d049753ef36e1a839d6d90aea78cb5efc526fdc3979c4a555167fe0fc963579dd1c576f1811ec38bf40ab044183bb3c7c4181df6faffed27f4a447b2476fc662358ae0ffc94d41534732cc27823396ec450846a3ec9aa3c4f742888651d99d76b6210f1de54a97d597a8a44c57fc189e21113d465779b91debfe7f7dfddf90a374da7567a38c1736b11b11c1fc25b9bd9deb20b57c57fd626625988a3ee512b88b046d8832ad69f49e81c7b37c55859eca418017305e355ea45b065162d04492f82164d03ff4cadfc7ac7d05496ed2364593c00fe5ad66d6724c3535fded0f46101a397bac48628b0acfcb5283eb9ac176e5bfa0d4ef297be400019cdb155ce2c71342e4f65998185ae58a3b96ac82cd5e9484306931a1dc9b9b788158d2cef5abe8412c20129a90bb760794e5ffb757fe8bfa9fc67b72e4defe814ed35d27aaa7d092c3ba9b9cfa64ad1cecbcdd65c46f01fb7fae0b6668bc73cb3ab47ffa6ebbb039f87f4acd854df2fc528484c6d8dfd791502082ef5b5bbcc566a6f1c2bef1ec38673c58ff290f8b55678941e6bdaccfe8e972cd885ce0ee8afc6d92d9c6e7127fe00a23333471bff83fca88098db41d019650b1815affc196fbaf25c4fdf3efcfd7b23b50c87195d139d58155ece7cbc410d9030ae483437f395847daec40cf025f7972ee220b87fcf94dfa29880b9958d0a64a2a8380d8334f0f7e5852a265a8949de4c1f9be937c1e93b06c34dfe0182df103a0c01d6e89b6c77ef1a9332812ff6ca37f46f741d885d48a5e59ba0c3e9cbdeb8d7a19cf7ca1dca85c5f059415fdf35e329aa86787f088f518c9d2b6999ff350105aa4e22abcab5a6b449447c748d25da62b47c251f539fb6c0578a2578cd5ed40c16ca8bbd4312f23ac051e3982bbf2763fb87ddd4a9dd71636a63e7ccbc013c0c9b6c838223fe7e81af7771471ac7d7890c8ee104ea708e05324b3c8b16b277cf26dc355c0898690938cf07adac65e7e41fbbe30567bb15b5771a8e6bfef7ae10bf8ed5369bb45c7d4e2c34fa98827a6db44855a3ef9c8e5eb4edaf068126807d4ca93758f0b28ae204e9a8a0e0631c1a6a419715faff0a777a64330840e9461396080d69b56f475a25c1b3002c6848b4557ec046900dd9d9c53c48ae6060a9c8ae7eb713abad780e2a9c3032f1ab703aa87fa1a5a159a649e44c4672c0e0da04f3de6804deef527a05266ebf535b4d3e08bc7c4aa8c7732d549b3f33248e6ce92f99762ad22649de2cb013be6c95b95177eebec5e624542b00cfe47f8530dd010c49ec8ffeb40525374266de45eb5fa2439547117d1b4edd5a546c8ba0789976ef634d6f933730d1d9eeaf271b3526e2e4c4bca823a0cbfe457a73abc1fbc9fe78d7984fb34e900e4a1d1e88d936e3b9a527db78a4d35e743149ef7ef76b7985c9f62605650a27f62047fcb8858b1cc0ae656e96b09521c9e33772cdab2ef1a63992f22331022a06e0a96757c26520eda72c1ce72b52552e57ab868766742b3d7c72b949414ed26589c5c767ea45496928f1c33fc11c0d2e89e41ce57a3c45d5b535962f76536b5282284142c9ebf2030b47f1a215399bc9a50180535c0450104008b377a0a7015b940ebbe1132046516e9c0fe11ef1d61b08f0f0332a8a0158c8c83b2e0143d6b9942a603b5ab8b1b09f2ba8311bb1987cf88679dea1af750c4f4ec94107b5371f1cb421f256b161d140b73f2010b9e1e201f1b9ee2ae6248722eb7cc71b96df1c7744adf1cf6d670fa5aa2826646be000d512664b45a9c5ff2e339179ffbd2cf2290f7718fe2b4b5ce8d35c5acf87473025bcf48c56e1cfd7db66588563daafed86f3ad9676b0c60f27ec9cec5d48eba5a368692556afb438bde66e65028760188c9b37f99771f95a608266355acc8e8605d01d36cde4a70e8f817f2ec3e4eda38d69f2cfce1362632abaccf9cd1817e9681c8e23faffb699b10b2cec39e9c181a5f979b395dba9922625c00a8a20e07be20a5c9179d56a8259595fa3b5e6f1bd0eb9276b859544a1c4816f1beb61b5c78d3bfa3b0354f2cb5c3f4938ddbb2b612ececfc79d8dc902509e01a85237d85e3329232946a1e1e8c4cb7c2c41309cf4657471df284cda786883c817d646eb14af51d07ac28751487f6ce1b4c508119e41a0b1a560e76211fd34cd518e4c154aaff60f01681b69087ae63984cc5a38888ed17339e8d198d26d3c02f9c6f6275baad32f24ad3569318e584eb817774e445a3eea07447482f03371f44b5045f80c523cab950b6de5168c32255c32a47396b2879b609574dcbab4ea3e75060a5fef48ec329f7963142b3c49b47375224517a69e57a07690470dcb31b94217ae346e373879556a52a070c0ad753d2d89a307d398ffa24cf943cb40cd57e2ca4219832c481c5671a47be8c6b829666452a2f48c51a058283670082e00912ca578e9804495f4cd924b385f12502026097d9ad326fd6a9427614685b65a37357fb53d9a1530bd20ed0a133c3db6f566e9c9afc6bf88066656ce55682a572d68b2919a20f103e4eeddb97564e8fac99da75b1832622b37b10495dd28ffca5ffbc41e3ac29bfcbf556dbf9a0f95cb0690a3379d1f29f96e15006b1636686678cf3d410fa6c12c7b345b6d9ba6728ad95b83f48319984b8a56024f204faf4cdedee5caaf099f2bbf49d4848070fdb05761fe4ffbf9d46977d52eb0c341fd946fcef06ed32118cd38264e1b6944bd4b9b1326e2a0c06fd9964f52fd1643260644df3c7be4ac7d94db5fb9520208cf6e5b450e710fbfeb6c2d22425b28de3fd81f2a4cf7418c30fec8b433d2ab2921c72ee8302c0048ad9ed28160a7d1b6fdf172d88c2b37fceda4374320907c3ef469d724f6809f077fe686a352a873605978cd5613860160bbc6fbf5e5912227afed012cf75b3c84f93de75ebba0f8e86bd242d7"
        );
        assert_eq!(
            hex::encode(&last),
            "97a8c6279cd51f763fcfc61ba600e7378438fcfa45b65c865507670359eebc9f69409456c8f1a2e30e6e8ea8b6267b075b76270e2879d0fd71d2cccde4b1ac92f4efc3706aa861085051df6bae030b4faf647c2d1d040fd05ace2b0e6fec1b0925ea978ea7fd97eaed9944c795a444779b7a9655a7340011e745a6dfcc2abaedc330e9964eda44fecbbd8fe4206f52be235edcada3c9a5601cf47dada05b8c9cfa0085b8d6ee39105b61f0b77b52afe7e12a9c9a8277baa5b7cbc77e7089d0af2631d2b402f4b7aa8d592cc3a8e0c72e522ca8d5556816cd0b1d9417d2152cf58f6ec97655f28555ec2f6f15fc2a7100a43866c95e26ca74215e9c951aa3370416fdf58fe489590c840c1322313405f4f3fafec01f4acbf389b5d9bcb7f79f6dc026116d23ac05cfb8c4fc19b57e200367677178a38c491a047b977479329b1b60f7ab510cf6e66f6b5e9b7110c88350d0abf61bdf09cca1d86510ef9e82c04849c64fa47bf72214c95e09f96cdd44cb8059f74b1fee3ade471ac04fcb527ef184addae3ee6d47f05661924a49f20c1e14a81b9db230bd0f4c5693853791dab71414cf4fca69c9308710016199e69abac5de01c36cb8dceb0cb268127c635b05bb2d1fab90e0393be3e43f7eb868d0b4cf8374968e816091d672cd27343c4b7d587a6d683ea4400128ce834c16996a55c5074ee3d12f39d3f74410900947fad56bfbcacf6d2b7cdcc900eda73c1fb44d0b8cc5bdb270a994211ef3177235b417570a3b892318b728a7a29d5f340268fa1eb801dbc9f0e4320ec237ce93299cd98b4945e14e09ab2075ffea9f3d4859b24294e99269c4d2b7b9eba646f2f8e6c9c0e0f0a1bfce4137e06bea7488e1dacf8230b31cff85f2e7a93fcbbd9fc7e9d605fec75eedc8ab10385498ef894f43cc5481be59d6ee639ce83d4b411c31f0877f1a5abca053e6086d8ca2437bfcccea03184a93e24e1e8aa9b4769b7d1d2683b30aa1b8c5a461187083242f37eb7b7122079e50551d84048373e7bec09cbc9a01b4e547c8d5919ab7eba36d9d941fbbd6758f9f5addaf9b47e994e6320a2a95c1634d5c49ba3904a039918b7934966dfc7907c9e95064044634ca28664a8e679eac9ea2aaeb77e6a0a80f3bd28c71c31832c6caf9a1e6190e21d0002e1c98dc7c8d68c8a06e9d51116ec9471c46c03f954749e9447c48c1e0267dd3a4ee8cafb312dddc10068ab6aef84245694eeca8d7854a988afbcbf8848ec293653ee0f94694d0ea51b8f6c047fe9e782e8cd99b5b0d7dc5a3f6e8f38c8acf8391a64fd8e2de68ac86e3fa2a06e09db81664ef4cc0583561d3937df1be3d679bf5a754e7f9818c76630c2f6825d74ad57ce20e21837a19c2b79b8287c273676af53e577f2f7e48617c168753c8755245fda00217468395add6b3301ce1a5b7aa51eda1048c72b693fdd28706c1a1f557c476b805b94d73e42c31a8a9e1c15f472182e53c2c7bd8c6ef2cc5824feaab738899ba74bb000f67c290458a64acef4a42d93e3555954944744b5a05275d01d0f945035a8c0063e23d123e29c50fe907"
        );
    }

    /// V12: SHA mismatch and header/offer mismatch refused.
    #[test]
    fn v12_hash_and_header_offer_mismatch() {
        let header = home_header();
        let meta = good_meta(&header);
        let total = header.bytes().len() as u32 + KNOWN_HTML.len() as u32;
        let whole = [header.bytes(), KNOWN_HTML].concat();
        let hash = item_hash(&whole);
        // Correct item passes.
        assert!(header.check_item(KNOWN_HTML, &hash).is_ok());
        // Wrong HTML, wrong length and wrong item hash are refused.
        assert!(header.check_item(b"<p>Hello page!</p>", &hash).is_err());
        assert!(header.check_item(KNOWN_HTML, &[0; 32]).is_err());
        let mut bad_hash = hash;
        bad_hash[5] ^= 0x01;
        assert!(header.check_item(KNOWN_HTML, &bad_hash).is_err());
        let mut short = KNOWN_HTML.to_vec();
        short.pop();
        assert!(
            header
                .check_item(&short, &item_hash(&[header.bytes(), &short].concat()))
                .is_err()
        );
        // Header/offer mismatch: every field and the total are refused.
        assert!(meta.check_against_header(&header, total, &hash).is_ok());
        assert!(
            meta.check_against_header(&header, total - 1, &hash)
                .is_err()
        );
        let mut wrong = meta.clone();
        wrong.gone = true;
        assert!(wrong.check_against_header(&header, total, &hash).is_err());
        let mut wrong = meta;
        wrong.version = 99;
        assert!(wrong.check_against_header(&header, total, &hash).is_err());
        // A different signed header with another key but same label/title fails offer equality.
        let other = PageHeader::sign(
            &other_key(),
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            "Hello",
            "Aman",
            KNOWN_HTML.len() as u32,
            page_content_hash(KNOWN_HTML),
        )
        .unwrap();
        assert!(
            good_meta(&other)
                .check_against_header(&header, total, &hash)
                .is_err()
        );
    }

    /// List wire format: exact bytes, max size with eight longest headers, nine refused,
    /// every list check (foreign key, label twice, one bad header) rejects the whole list.
    #[test]
    fn v13_shelf_wire_limits_and_verify() {
        let header = home_header();
        let page_key = header.page_key;
        let shelf = PageShelf::from_headers(1_798_876_800_000, std::slice::from_ref(&header));
        let shelf_json = serde_json::to_string(&shelf).unwrap();
        assert_eq!(
            shelf_json,
            r#"{"version":1798876800000,"pages":["AdBKsjJ0K7SrOhNovUYV5ObQIkq3GgFrr4UgozLJd4c3AAAAAAAAAAABAAABoxhcUAAAAAAAAAAAAAAABUhlbGxvAARBbWFuAAAAEdRNLTtLGTqcPX0NnfjZzqi+vmkp6nOgmXWvia95e5hUzNCSBtYGQLzGDjb/dDw93Yy1vBdFLWMsdRodT7jofb+cgZ6QtuIbMOwDmX+MySoTZu6KAWBMf3/YD+utV0oDAg=="]}"#
        );
        assert_eq!(shelf_json.len(), 270);
        let identity = NodeId([0x55; 32]);
        let claim = PageClaim::sign(&key(), identity);
        let inner = Inner::PageClaim {
            page_key: claim.page_key,
            identity,
            signature: claim.signature,
            shelf: shelf.clone(),
        };
        let bytes = inner.to_bytes().unwrap();
        assert_eq!(bytes.len(), 611, "claim with one page");
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["shelf"]["version"], 1_798_876_800_000u64);
        assert_eq!(value["shelf"]["pages"][0].as_str().unwrap(), shelf.pages[0]);
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), inner);
        // A claim with the default shelf carries no `shelf` field at all (332 bytes).
        let plain = Inner::PageClaim {
            page_key: claim.page_key,
            identity,
            signature: claim.signature,
            shelf: PageShelf::default(),
        };
        let plain_bytes = plain.to_bytes().unwrap();
        assert_eq!(plain_bytes.len(), 332);
        let plain_value: serde_json::Value = serde_json::from_slice(&plain_bytes).unwrap();
        assert!(plain_value.get("shelf").is_none());
        // An empty list above version 0 is carried, so a visitor learns it became empty.
        let emptied = PageShelf {
            version: 5,
            pages: Vec::new(),
        };
        assert!(!emptied.is_empty());
        assert_eq!(
            serde_json::to_string(&emptied).unwrap(),
            r#"{"version":5,"pages":[]}"#
        );

        // Eight longest headers fit one inner message; nine are refused.
        let mut headers = Vec::new();
        for i in 0..8u8 {
            let label = PageLabel::parse(&format!("l{:031}", i as u64)).unwrap();
            let h = PageHeader::sign(
                &key(),
                &label,
                u64::from(i) + 1,
                1_800_000_000_000 + u64::from(i),
                0,
                false,
                &"T".repeat(80),
                &"N".repeat(64),
                1,
                page_content_hash(b"x"),
            )
            .unwrap();
            assert_eq!(h.bytes().len(), MAX_PAGE_HEADER_BYTES);
            headers.push(h);
        }
        let eight = PageShelf::from_headers(1_798_876_800_000, &headers);
        assert_eq!(eight.pages.len(), MAX_SHELF_PAGES);
        let verified = eight.verify(&page_key).unwrap();
        assert_eq!(verified, headers);
        let big = Inner::PageClaim {
            page_key: claim.page_key,
            identity,
            signature: claim.signature,
            shelf: eight.clone(),
        };
        let big_bytes = big.to_bytes().unwrap();
        assert_eq!(big_bytes.len(), 4_016, "eight longest headers fit");
        assert!(big_bytes.len() <= crate::MAX_INNER_BYTES);
        let mut nine = eight.clone();
        nine.pages.push(eight.pages[0].clone());
        assert_eq!(nine.verify(&page_key), Err(PageError::BadShelf));
        let nine_inner = Inner::PageClaim {
            page_key: claim.page_key,
            identity,
            signature: claim.signature,
            shelf: nine,
        };
        assert!(nine_inner.to_bytes().is_err());

        // Foreign key, label twice, one bad header, non-standard base64, version 0 with pages:
        // the whole list fails.
        let other_header = PageHeader::sign(
            &other_key(),
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            "Hello",
            "Aman",
            KNOWN_HTML.len() as u32,
            page_content_hash(KNOWN_HTML),
        )
        .unwrap();
        let foreign = PageShelf::from_headers(1, std::slice::from_ref(&other_header));
        assert!(foreign.verify(&page_key).is_err());
        let twice = PageShelf {
            version: 1,
            pages: vec![shelf.pages[0].clone(), shelf.pages[0].clone()],
        };
        assert!(twice.verify(&page_key).is_err());
        let mut bad_bytes = header.bytes().to_vec();
        bad_bytes[0] ^= 1;
        let bad = PageShelf {
            version: 1,
            pages: vec![BASE64.encode(&bad_bytes)],
        };
        assert!(bad.verify(&page_key).is_err());
        let unpadded = PageShelf {
            version: 1,
            pages: vec![shelf.pages[0].trim_end_matches('=').to_owned()],
        };
        assert!(unpadded.verify(&page_key).is_err());
        let zero_version = PageShelf {
            version: 0,
            pages: shelf.pages.clone(),
        };
        assert!(zero_version.verify(&page_key).is_err());
        let valid = shelf.verify(&page_key).unwrap();
        assert_eq!(valid, vec![header]);
    }
}
