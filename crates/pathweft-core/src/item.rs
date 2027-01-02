//! Large-item format (docs/large-items-design.md sections 4 and 9): an offer naming an item,
//! its per-recipient key and hash; encrypted pieces; and wants for missing pieces.
//! Pure data helpers: no clock, no I/O. Piece encryption is XChaCha20-Poly1305-IETF under the
//! item key `K` with a nonce and associated data derived only from the offer fields below, so a
//! piece is identical every time it is sealed and any change to index, length, total, count or
//! hash makes it fail to open. Older code has no `ItemOffer`/`ItemWant`/`ItemPiece` kind and
//! drops these messages as malformed (no session reset); an unknown [`ItemKind`] is likewise
//! refused by validation, so a future kind is additive.

use crate::Error;
use crate::crypto::{aead_decrypt, aead_encrypt};
use crate::page::{
    MAX_PAGE_HEADER_BYTES, MAX_PAGE_ITEM_BYTES, PAGE_HEADER_SLOT_BYTES, PageError, PageHeader,
    PageKey, PageLabel,
};
use crate::secure::decode_strict;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Plaintext bytes in one piece. Every v1 kind uses this size.
pub const ITEM_PIECE_BYTES: usize = 3072;
/// Tag bytes the piece AEAD appends.
pub const ITEM_PIECE_TAG_BYTES: usize = 16;
/// Largest sealed piece (a full piece plus its tag).
pub const MAX_ITEM_PIECE_BYTES: usize = ITEM_PIECE_BYTES + ITEM_PIECE_TAG_BYTES;
/// Photo item limit: 200 KiB JPEG plus at most 6 KiB of thumbnail (section 4.2).
pub const MAX_PHOTO_ITEM_BYTES: u32 = 200 * 1024 + 6 * 1024;
/// Longest caption, in Unicode scalar values, sent together with a photo. It lives in the
/// photo's offer (inside the encrypted item message), so a 500-character caption of 4-byte
/// characters is 2,000 bytes of UTF-8 and still fits every message size bound.
pub const MAX_CAPTION_CHARS: usize = 500;
/// Largest photo thumbnail, in bytes.
pub const MAX_PHOTO_THUMBNAIL_BYTES: u32 = 6 * 1024;
/// Largest width or height a photo offer may claim. The sender sends at most 1,280 px; the
/// receiver-side image check in section 4.9 allows up to 2,048 px, so the format allows that.
pub const MAX_PHOTO_DIMENSION_PX: u32 = 2048;
/// Voice item limit (the second kind): the item is `waveform || data`, the data part caps at
/// 200 KiB and the waveform at 128 bytes, so the total caps at 200 KiB + 128.
pub const MAX_VOICE_ITEM_BYTES: u32 = 200 * 1024 + 128;
/// Voice waveform limits: 16 to 128 one-byte levels (the contract's `thumbnail` for voice).
pub const MIN_VOICE_WAVEFORM_BYTES: u32 = 16;
pub const MAX_VOICE_WAVEFORM_BYTES: u32 = 128;
/// Voice duration limits in milliseconds: the sender records at most 60,000 ms; receiving
/// allows the voice design's +1 s tolerance, so offers may claim up to 61,000 ms.
pub const MIN_VOICE_DURATION_MS: u32 = 1000;
pub const MAX_VOICE_DURATION_MS: u32 = 61_000;
/// Most ranges one `ItemWant` may carry (section 4.1).
pub const MAX_ITEM_WANT_RANGES: usize = 16;
/// Associated-data prefix of every piece (section 4.1).
pub const ITEM_PIECE_AD_PREFIX: &[u8] = b"pathweft/item-piece/v1";

/// What an item's bytes are. Adding a kind later is additive: old receivers refuse the unknown
/// name in validation and drop the offer as malformed instead of resetting anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Photo,
    Voice,
    Page,
}

impl ItemKind {
    /// Largest total item length this kind may claim, in bytes.
    pub fn max_total_bytes(self) -> u32 {
        match self {
            ItemKind::Photo => MAX_PHOTO_ITEM_BYTES,
            ItemKind::Voice => MAX_VOICE_ITEM_BYTES,
            ItemKind::Page => MAX_PAGE_ITEM_BYTES,
        }
    }

    /// Whether this kind carries photo-only metadata (thumbnail length, width, height).
    pub fn requires_photo_meta(self) -> bool {
        matches!(self, ItemKind::Photo)
    }

    /// Thumbnail length bounds for this kind (voice: its waveform, page: its signed header
    /// slot), used by the node store.
    pub fn thumbnail_len_range(self) -> (u32, u32) {
        match self {
            ItemKind::Photo => (1, MAX_PHOTO_THUMBNAIL_BYTES),
            ItemKind::Voice => (MIN_VOICE_WAVEFORM_BYTES, MAX_VOICE_WAVEFORM_BYTES),
            ItemKind::Page => (1, PAGE_HEADER_SLOT_BYTES as u32),
        }
    }
}

/// Page-only offer fields, nested like [`PhotoMeta`]: required for `page`, forbidden for
/// every other kind. Every field must equal the verified signed header once it arrives
/// ([`PageMeta::check_against_header`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageMeta {
    pub header_len: u32,
    pub page_key: PageKey,
    pub label: PageLabel,
    pub version: u64,
    pub gone: bool,
    /// A visit copy asked for from the author's list (docs/names-and-visits-design.md V):
    /// forbidden in groups and with `gone`. Left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub visit: bool,
}

impl PageMeta {
    pub fn validate(&self, total_len: u32) -> Result<(), PageError> {
        if self.header_len == 0 || self.header_len > PAGE_HEADER_SLOT_BYTES as u32 {
            return Err(PageError::BadHeader);
        }
        if self.version == 0 {
            return Err(PageError::BadHeader);
        }
        if self.visit && self.gone {
            return Err(PageError::BadHeader);
        }
        if self.gone {
            // A take-down notice is the header alone: no HTML bytes.
            if total_len != self.header_len {
                return Err(PageError::BadHeader);
            }
        } else {
            let html_len = total_len
                .checked_sub(self.header_len)
                .ok_or(PageError::BadHeader)?;
            if html_len == 0 || html_len as usize > crate::page::MAX_PAGE_HTML_BYTES {
                return Err(PageError::BadHeader);
            }
        }
        Ok(())
    }

    /// Whether all five offer fields equal the verified signed header.
    pub fn matches_header(&self, header: &PageHeader) -> bool {
        self.header_len as usize == header.bytes().len()
            && self.page_key == header.page_key
            && self.label == header.label
            && self.version == header.page_version
            && self.gone == header.gone
    }

    /// Check this offer against the verified signed header and the whole-item hash.
    /// Gone items carry the header alone, so their item hash is checked here too.
    pub fn check_against_header(
        &self,
        header: &PageHeader,
        total_len: u32,
        hash: &[u8; 32],
    ) -> Result<(), PageError> {
        if self.header_len > PAGE_HEADER_SLOT_BYTES as u32
            || self.header_len as usize > MAX_PAGE_HEADER_BYTES
            || !self.matches_header(header)
        {
            return Err(PageError::BadHeader);
        }
        let header_len = self.header_len;
        if header.gone {
            if total_len != header_len || hash != &item_hash(header.bytes()) {
                return Err(PageError::BadHeader);
            }
        } else {
            let want = header_len
                .checked_add(header.content_len)
                .ok_or(PageError::BadHeader)?;
            if total_len != want {
                return Err(PageError::BadHeader);
            }
        }
        Ok(())
    }
}

/// Audio codec/container of a voice item, as named in the offer. An unknown value is refused
/// by validation, so a future codec drops as malformed on today's code instead of resetting
/// anything; adding one later is additive like a new kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ItemCodec {
    #[serde(rename = "aac-lc-mp4")]
    AacLcMp4,
}

/// Photo-only offer fields, nested so other kinds do not carry them: required for `photo`,
/// forbidden for every other kind. A future kind adds its own optional nested field here or
/// beside it without changing the fields above.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhotoMeta {
    pub thumbnail_len: u32,
    pub width: u32,
    pub height: u32,
    /// Optional text shown under the photo, cleaned like message text. Absent when there is no
    /// caption. Part of the encrypted offer, never stored in the clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

/// Whether a character is invisible or changes text direction: the same set the app's message
/// text cleaning removes (`FeedText.hidden`).
fn is_hidden_in_caption(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{200B}' | '\u{200E}' |
        '\u{200F}' | '\u{2028}' | '\u{2029}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}' |
        '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}')
}

/// Clean a photo caption the same way message text is cleaned when shown: remove ISO control
/// characters and hidden/direction characters, turn tabs into spaces, keep line breaks (at most
/// one blank line in a row), trim lines and cap at [`MAX_CAPTION_CHARS`] Unicode scalar values.
/// Used on receipt so a bad caption never stops the photo; returns `None` when nothing remains.
pub fn clean_caption(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(4 * MAX_CAPTION_CHARS));
    for c in raw.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if c.is_control() || is_hidden_in_caption(c) => {}
            c => out.push(c),
        }
    }
    let mut lines: Vec<&str> = Vec::new();
    for line in out.split('\n') {
        let trimmed = line.trim_end();
        if trimmed.is_empty() && (lines.is_empty() || lines.last().is_some_and(|l| l.is_empty())) {
            continue;
        }
        lines.push(trimmed);
    }
    let text = lines.join("\n");
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let capped: String = text.chars().take(MAX_CAPTION_CHARS).collect();
    let capped = capped.trim_end();
    (!capped.is_empty()).then(|| capped.to_string())
}

/// Where a stored copy of the sealed item lives (Decision 3, 6 and 8): only the object id and
/// delete token, never a URL. Both are 32 lower-case hex digits from 16 random bytes; strict
/// parsing like the other offer fields, and zero values are refused by validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorePlace {
    #[serde(with = "hex16")]
    pub object_id: [u8; 16],
    #[serde(with = "hex16")]
    pub delete_token: [u8; 16],
}

impl StorePlace {
    pub fn validate(&self) -> Result<(), Error> {
        if self.object_id == [0; 16] || self.delete_token == [0; 16] {
            return Err(invalid("invalid item store place"));
        }
        Ok(())
    }
}

mod hex16 {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(bytes: &[u8; 16], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 16], D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() != 32
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(de::Error::custom("expected 32 lowercase hex characters"));
        }
        let mut out = [0_u8; 16];
        hex::decode_to_slice(&text, &mut out).map_err(de::Error::custom)?;
        Ok(out)
    }
}

/// Voice-only offer fields, nested like [`PhotoMeta`]: required for `voice`, forbidden for
/// every other kind. A voice note has a waveform (the contract's voice `thumbnail`) instead of
/// photo dimensions; its `duration_ms` and `codec` are top-level offer fields (below).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceMeta {
    pub waveform_len: u32,
}

/// One missing run of pieces: `start` inclusive, `end` exclusive (half-open, like Rust ranges).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PieceRange {
    pub start: u32,
    pub end: u32,
}

impl PieceRange {
    pub fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// Why a receiver refuses an item (section 4.1). `bad` covers a hash or image check failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemRefuseReason {
    Full,
    Blocked,
    TooLarge,
    Bad,
    /// The stored copy is gone or damaged (404, wrong tag or hash): the sender may store a
    /// fresh copy under the same key before the offer expires.
    Gone,
}

/// Whether an `ItemWant` asks for pieces, reports completion, or refuses the item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemWantStatus {
    Missing,
    Done,
    Refused,
}

#[doc(hidden)]
pub mod option_group_id {
    use crate::NodeId;
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(id: &Option<NodeId>, serializer: S) -> Result<S::Ok, S::Error> {
        match id {
            Some(id) => crate::hex32::serialize(id.as_bytes(), serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NodeId>, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(None),
            Some(text) => text.parse::<NodeId>().map(Some).map_err(de::Error::custom),
        }
    }
}

/// SHA-256 of the whole item (`thumbnail || photo` for a photo), as carried in an offer.
pub fn item_hash(item: &[u8]) -> [u8; 32] {
    Sha256::digest(item).into()
}

/// Plaintext length of piece `index`, or `None` if the index is out of range or the sizes are
/// inconsistent. `total_len` and `piece_count` must agree (see [`validate_item_offer`]).
pub fn expected_piece_len(
    total_len: u32,
    piece_size: u32,
    piece_count: u16,
    index: u32,
) -> Option<usize> {
    if piece_size == 0 || piece_count == 0 || index >= u32::from(piece_count) {
        return None;
    }
    let start = u64::from(index) * u64::from(piece_size);
    let remaining = u64::from(total_len).checked_sub(start)?;
    if remaining == 0 {
        return None;
    }
    if remaining > u64::from(piece_size) && index + 1 == u32::from(piece_count) {
        return None;
    }
    if remaining < u64::from(piece_size) && index + 1 < u32::from(piece_count) {
        return None;
    }
    Some(remaining.min(u64::from(piece_size)) as usize)
}

fn invalid(what: &'static str) -> Error {
    Error::InvalidEnvelope(what)
}

/// Longest allowed offer lifetime for a group item, from the moment it is offered
/// (received group items are kept at most 30 days, design 4.8).
pub const MAX_OFFER_DURATION_GROUP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Longest allowed offer lifetime for a one-to-one item (a waiting send gives up after
/// 7 days, design 4.8).
pub const MAX_OFFER_DURATION_PERSONAL_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Freshness rule for an offer's expiry against the receiver's own clock at accept time:
/// the expiry must be in the future and no further away than the longest allowed duration
/// for its context (group or one-to-one) plus one day of grace, so an honest sender whose
/// clock differs by up to a day is still accepted. This needs a clock, so it lives beside
/// `validate_item_offer` instead of inside it; the node store applies it on accept.
pub fn validate_item_offer_expiry(expiry_ms: u64, now_ms: u64, group: bool) -> Result<(), Error> {
    let max = if group {
        MAX_OFFER_DURATION_GROUP_MS
    } else {
        MAX_OFFER_DURATION_PERSONAL_MS
    };
    if expiry_ms <= now_ms || expiry_ms > now_ms.saturating_add(max + 24 * 60 * 60 * 1000) {
        return Err(invalid("item expiry out of range"));
    }
    Ok(())
}

/// Every rule an offer must satisfy, whatever its kind: non-nil id, kind limits, exact piece
/// arithmetic, a non-zero key and hash, a non-zero expiry (milliseconds since the Unix epoch),
/// and photo metadata present exactly for kinds that require it.
#[allow(clippy::too_many_arguments)] // one parameter per offer field
pub fn validate_item_offer(
    item_id: Uuid,
    kind: ItemKind,
    total_len: u32,
    piece_size: u32,
    piece_count: u16,
    hash: &[u8; 32],
    expiry_ms: u64,
    key: &[u8; 32],
    photo: Option<&PhotoMeta>,
    voice: Option<&VoiceMeta>,
    duration_ms: Option<u32>,
    codec: Option<ItemCodec>,
    store: Option<&StorePlace>,
    page: Option<&PageMeta>,
) -> Result<(), Error> {
    if item_id.is_nil() {
        return Err(invalid("nil item id"));
    }
    if total_len == 0 || total_len > kind.max_total_bytes() {
        return Err(invalid("invalid item total length"));
    }
    if piece_size != ITEM_PIECE_BYTES as u32 {
        return Err(invalid("invalid item piece size"));
    }
    let expected_count = total_len.div_ceil(piece_size);
    if piece_count == 0 || u32::from(piece_count) != expected_count {
        return Err(invalid("invalid item piece count"));
    }
    if *hash == [0; 32] {
        return Err(invalid("invalid item hash"));
    }
    if *key == [0; 32] {
        return Err(invalid("invalid item key"));
    }
    if expiry_ms == 0 {
        return Err(invalid("invalid item expiry"));
    }
    if let Some(store) = store {
        store.validate()?;
    }
    // `duration_ms` and `codec` are required for voice and refused for photo (the other way
    // round from `width`/`height`, which live in the photo metadata checked below).
    match kind {
        ItemKind::Voice => {
            let duration = duration_ms.ok_or_else(|| invalid("voice item needs a duration"))?;
            if !(MIN_VOICE_DURATION_MS..=MAX_VOICE_DURATION_MS).contains(&duration) {
                return Err(invalid("invalid voice duration"));
            }
            if codec.is_none() {
                return Err(invalid("voice item needs a codec"));
            }
        }
        ItemKind::Photo | ItemKind::Page => {
            if duration_ms.is_some() {
                return Err(invalid("voice duration on a non-voice item"));
            }
            if codec.is_some() {
                return Err(invalid("voice codec on a non-voice item"));
            }
        }
    }
    if kind.requires_photo_meta() {
        if voice.is_some() {
            return Err(invalid("voice metadata on a non-voice item"));
        }
    } else if photo.is_some() {
        return Err(invalid("photo metadata on a non-photo item"));
    }
    match kind {
        ItemKind::Page => {
            if voice.is_some() {
                return Err(invalid("voice metadata on a page item"));
            }
            let meta = page.ok_or_else(|| invalid("page item needs page metadata"))?;
            meta.validate(total_len)?;
            return Ok(());
        }
        _ => {
            if page.is_some() {
                return Err(invalid("page metadata on a non-page item"));
            }
        }
    }
    match (kind.requires_photo_meta(), photo) {
        (true, Some(meta)) => {
            if meta.thumbnail_len == 0
                || meta.thumbnail_len > MAX_PHOTO_THUMBNAIL_BYTES
                || meta.thumbnail_len >= total_len
            {
                return Err(invalid("invalid photo thumbnail length"));
            }
            if meta.width == 0
                || meta.width > MAX_PHOTO_DIMENSION_PX
                || meta.height == 0
                || meta.height > MAX_PHOTO_DIMENSION_PX
            {
                return Err(invalid("invalid photo dimensions"));
            }
            Ok(())
        }
        (true, None) => Err(invalid("photo item needs photo metadata")),
        (false, Some(_)) => Err(invalid("photo metadata on a non-photo item")),
        (false, None) => match voice {
            Some(meta) => {
                if kind != ItemKind::Voice {
                    return Err(invalid("voice metadata on a non-voice item"));
                }
                if !(MIN_VOICE_WAVEFORM_BYTES..=MAX_VOICE_WAVEFORM_BYTES)
                    .contains(&meta.waveform_len)
                    || meta.waveform_len >= total_len
                {
                    return Err(invalid("invalid voice waveform length"));
                }
                Ok(())
            }
            None => Err(invalid("voice item needs voice metadata")),
        },
    }
}

/// Ranges a want may carry for an item of `piece_count` pieces: at most
/// [`MAX_ITEM_WANT_RANGES`], each non-empty and in bounds, strictly increasing and not
/// overlapping (neighbours that touch are allowed only as one merged range would be;
/// touching ranges are refused so there is one text per missing set).
pub fn validate_item_ranges(ranges: &[PieceRange], piece_count: u16) -> Result<(), Error> {
    if ranges.len() > MAX_ITEM_WANT_RANGES {
        return Err(invalid("too many item ranges"));
    }
    let mut prev: Option<PieceRange> = None;
    for range in ranges {
        if range.start >= range.end || range.end > u32::from(piece_count) {
            return Err(invalid("invalid item range"));
        }
        if let Some(prev) = prev
            && (range.start <= prev.start || range.start < prev.end)
        {
            return Err(invalid("overlapping item ranges"));
        }
        prev = Some(*range);
    }
    Ok(())
}

/// Rules for an `ItemWant`'s fields together: ranges only with `missing`, a reason only with
/// `refused`, at most [`MAX_ITEM_WANT_RANGES`] sorted non-overlapping ranges.
pub fn validate_item_want(
    item_id: Uuid,
    status: ItemWantStatus,
    ranges: &[PieceRange],
    reason: Option<ItemRefuseReason>,
) -> Result<(), Error> {
    if item_id.is_nil() {
        return Err(invalid("nil item id"));
    }
    match status {
        ItemWantStatus::Missing => {
            if reason.is_some() {
                return Err(invalid("item want reason with missing pieces"));
            }
            if ranges.is_empty() || ranges.len() > MAX_ITEM_WANT_RANGES {
                return Err(invalid("invalid item want ranges"));
            }
            let mut prev: Option<PieceRange> = None;
            for range in ranges {
                if range.start >= range.end {
                    return Err(invalid("invalid item range"));
                }
                if let Some(prev) = prev
                    && (range.start <= prev.start || range.start < prev.end)
                {
                    return Err(invalid("overlapping item ranges"));
                }
                prev = Some(*range);
            }
            Ok(())
        }
        ItemWantStatus::Done => {
            if reason.is_some() || !ranges.is_empty() {
                return Err(invalid("done item want carries ranges or a reason"));
            }
            Ok(())
        }
        ItemWantStatus::Refused => {
            if reason.is_none() || !ranges.is_empty() {
                return Err(invalid("refused item want needs a reason and no ranges"));
            }
            Ok(())
        }
    }
}

/// The pieces still missing from `received` (sorted, non-overlapping, half-open), as at most
/// [`MAX_ITEM_WANT_RANGES`] ranges in order. Extra missing ranges past the cap are left for a
/// later want, once earlier pieces arrive.
pub fn missing_item_ranges(piece_count: u16, received: &[PieceRange]) -> Vec<PieceRange> {
    let mut missing = Vec::new();
    let mut next = 0_u32;
    for range in received {
        if range.start > next && missing.len() < MAX_ITEM_WANT_RANGES {
            missing.push(PieceRange::new(
                next,
                range.start.min(u32::from(piece_count)),
            ));
        }
        next = next.max(range.end);
    }
    if next < u32::from(piece_count) && missing.len() < MAX_ITEM_WANT_RANGES {
        missing.push(PieceRange::new(next, u32::from(piece_count)));
    }
    missing
}

/// Piece nonce (section 4.1): `item id (16) || index as u32 big-endian || 4 zero bytes`.
/// All integer fields in this module are big-endian; `piece_count` is a u16, `total_len` a u32.
pub fn item_piece_nonce(item_id: &Uuid, index: u32) -> [u8; 24] {
    let mut nonce = [0_u8; 24];
    nonce[..16].copy_from_slice(item_id.as_bytes());
    nonce[16..20].copy_from_slice(&index.to_be_bytes());
    nonce
}

/// Piece associated data (section 4.1):
/// `"pathweft/item-piece/v1" || item id || index (u32 BE) || piece count (u16 BE) ||
/// total length (u32 BE) || SHA-256`.
pub fn item_piece_ad(
    item_id: &Uuid,
    index: u32,
    piece_count: u16,
    total_len: u32,
    hash: &[u8; 32],
) -> Vec<u8> {
    let mut ad = Vec::with_capacity(ITEM_PIECE_AD_PREFIX.len() + 16 + 4 + 2 + 4 + 32);
    ad.extend_from_slice(ITEM_PIECE_AD_PREFIX);
    ad.extend_from_slice(item_id.as_bytes());
    ad.extend_from_slice(&index.to_be_bytes());
    ad.extend_from_slice(&piece_count.to_be_bytes());
    ad.extend_from_slice(&total_len.to_be_bytes());
    ad.extend_from_slice(hash);
    ad
}

fn check_piece(
    item_id: &Uuid,
    index: u32,
    piece_count: u16,
    total_len: u32,
    bytes_len: usize,
    sealed: bool,
) -> Result<usize, Error> {
    if item_id.is_nil() || piece_count == 0 || total_len == 0 {
        return Err(invalid("invalid item piece"));
    }
    let plain_len = expected_piece_len(total_len, ITEM_PIECE_BYTES as u32, piece_count, index)
        .ok_or_else(|| invalid("invalid item piece index"))?;
    let want = if sealed {
        plain_len + ITEM_PIECE_TAG_BYTES
    } else {
        plain_len
    };
    if bytes_len != want {
        return Err(invalid("invalid item piece length"));
    }
    Ok(plain_len)
}

/// Seal one piece of an item under its key `K`: XChaCha20-Poly1305-IETF with the nonce and
/// associated data above. Returns `ciphertext || tag`. The plaintext must be exactly the slice
/// of the item at `index` (full-size except for the last piece).
pub fn seal_item_piece(
    key: &[u8; 32],
    item_id: &Uuid,
    index: u32,
    piece_count: u16,
    total_len: u32,
    hash: &[u8; 32],
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    check_piece(
        item_id,
        index,
        piece_count,
        total_len,
        plaintext.len(),
        false,
    )?;
    let nonce = item_piece_nonce(item_id, index);
    let ad = item_piece_ad(item_id, index, piece_count, total_len, hash);
    aead_encrypt(key, &nonce, &ad, plaintext)
}

/// Open one sealed piece. Any change to the index, count, total, hash, item id, key or bytes —
/// or a wrong length for this index — fails authentication.
pub fn open_item_piece(
    key: &[u8; 32],
    item_id: &Uuid,
    index: u32,
    piece_count: u16,
    total_len: u32,
    hash: &[u8; 32],
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    check_piece(item_id, index, piece_count, total_len, sealed.len(), true)?;
    let nonce = item_piece_nonce(item_id, index);
    let ad = item_piece_ad(item_id, index, piece_count, total_len, hash);
    aead_decrypt(key, &nonce, &ad, sealed)
}

/// Bounds for a `Payload::ItemPiece` before the offer is known: non-nil item id, index within a
/// u16 piece count, and strictly encoded sealed data (17..=[`MAX_ITEM_PIECE_BYTES`]). The exact
/// length for the index is checked by [`open_item_piece`] once the offer's fields are known.
pub(crate) fn validate_item_piece_payload(
    item_id: Uuid,
    index: u32,
    data: &str,
) -> Result<(), Error> {
    if item_id.is_nil() {
        return Err(invalid("nil item id"));
    }
    if index >= u32::from(u16::MAX) {
        return Err(invalid("invalid item piece index"));
    }
    decode_strict(
        data,
        ITEM_PIECE_TAG_BYTES + 1,
        MAX_ITEM_PIECE_BYTES,
        "invalid item piece",
    )?;
    Ok(())
}

/// Encode sealed piece bytes for [`crate::Payload::ItemPiece`]'s `data` field.
pub fn encode_item_piece(sealed: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(sealed)
}

/// Decode a `Payload::ItemPiece` `data` field back to sealed bytes (strict, bounds as above).
pub fn decode_item_piece(data: &str) -> Result<Vec<u8>, Error> {
    decode_strict(
        data,
        ITEM_PIECE_TAG_BYTES + 1,
        MAX_ITEM_PIECE_BYTES,
        "invalid item piece",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inner, Payload};

    fn fixed() -> (Uuid, [u8; 32], u16, u32, [u8; 32], Vec<u8>) {
        let item_id = Uuid::from_bytes(
            hex::decode("00112233445566778899aabbccddeeff")
                .unwrap()
                .try_into()
                .unwrap(),
        );
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let item: Vec<u8> = (0..7000).map(|i| ((i * 7 + 3) % 256) as u8).collect();
        let hash = item_hash(&item);
        (item_id, key, 3, 7000, hash, item)
    }

    /// Fixed vector from an independent Python check (PyNaCl
    /// `crypto_aead_xchacha20poly1305_ietf_encrypt`, script kept with the P1/P3 work):
    /// K = 00..1f, item id 00112233445566778899aabbccddeeff, index 1 of 3, total 7000,
    /// item[i] = (7i+3) mod 256. Nonce and AD are asserted byte for byte below.
    #[test]
    fn piece_fixed_vector_from_python() {
        let (item_id, key, count, total, hash, item) = fixed();
        assert_eq!(
            hex::encode(hash),
            "50b2ac30b050ce97b11b13b0c33a8bd04ab92d2ccc8f3e4d99ccfbed96fa164c"
        );
        assert_eq!(
            hex::encode(item_piece_nonce(&item_id, 1)),
            "00112233445566778899aabbccddeeff0000000100000000"
        );
        assert_eq!(
            hex::encode(item_piece_ad(&item_id, 1, count, total, &hash)),
            "70617468776566742f6974656d2d70696563652f763100112233445566778899aabbccddeeff00000001000300001b5850b2ac30b050ce97b11b13b0c33a8bd04ab92d2ccc8f3e4d99ccfbed96fa164c"
        );
        let expected1 = hex::decode(concat!("fbd2a64df087473473f5f631903ce13f92241a1aa34aaa4e93dbb1b3ef521a37ffdc12d64e8dce957628c2fee6705721",
"63402b08287fdc0b8934201b34676054564771ccd028eb94c239bd17d4734113ed2c4e11272425cc48c633ec8b06ebf3",
"e1284f5c73573750590bdc45112e340dff18ce07e9605e31c97198d7c22ea4fd2dd4177ea00e9a3e0509314c8ecbd630",
"b3c0b8c3cbb7d12e5caa29838865a8b2ea1e81b6de10cdfea1a13a63a98a0d435b9a161e00ef28d1cdabad2a22d192eb",
"1c01e28e3ef6bfb891b3cc3954120fec8ee6186fe9cabe5f9797146db4795a8dc9229f2603dea36dda236915fa2687f8",
"42d4b01988ea16d289e820139a25ab927e9b89f994df054acc3a2f04111219e2e1e21c2cf5ba313f4b6d0b101d5725c1",
"52be93e1a9dc7fa3da9cb44be12400295355797aa79659f0e0997fa6ade85bd1d44503f3b27268fff53af5096ebccd10",
"8effd823e12de2b1c6611e17607634b689089b7aa35986aa79d08d67f45330b5e037a31547a07ee06d2afa4bc95a6ce5",
"6e4d20171ca585349cd128eeeb5a9e8a9e287bf7de42c54d000cc3af1bb3e285180ecf45c69b31d26bcad1ab4f3a3c12",
"73628743ea244a836ace1e422a3f1d4d8d11398bb6fc352dfb02d388489e1c721755d8302e27cc074ef44151444a271b",
"1a323f3464846a3d1ac681500c8980a927ef9c3f0beff36f45eca8128dcd6a4f0f99b2bd19613c869d32d5851835a457",
"0f8e3d4f5c845754efca2dbfdc910aa7d98ea501ad6cc948c9f6c3177a464cd42e8605d5c1eef0dcee3cc3005bf75817",
"3bf7e14fe6973faeef9f80eb4f301bf618c4c3b64bfce0a3a3ebacb20000042d1a30207b636ce9855ce16aee1473b2ad",
"fe5ae346a3c7bad59515eba799cbffcee31231ae1b046dc8eef83e4f2fe3d554d20dc829a0821fdaa06b17673c17ccb1",
"771c46aab0a51aee855a7e85bb3a705cb1a0c81f68de84e6cbcc04d7375d7ccf81328394efb47b14727bccddc311bbbb",
"f6d536f2f1a7348e07f16fccb4e6dcf055e6ad0596f1bfaa89efad758380f15b288141478419612bf94d3a7eac9ebe0b",
"a10d392231f47d5af017b5b5411a8273fc77f33711be80da8ce4108cc4e23cd3142c043638831582caf8557f90c443f7",
"3212c6c0f5b3fefbe2db20cae2de400ed037c8620cfc05d39d14b92d6a3a8677c31b6fc962407ec9e63a6b2352126a47",
"65ce1b1cd6ba2600167eced3f9d880ceaff306decabd87cebca8ee857528ecffa47c2216ab783c1c95563cc4943c5307",
"d9850fb9d99682afdec297a1b58c7fe2e6dc70be92091ad0f232457ad2ae5ff664faadf35d07e391d04919d3bbe30ab7",
"d7a5b25e4d1831682b23b43d9206caef53a4bd6c1f25360942edf3049d4033117f200c2f3428b37df2755851efb8e0f3",
"bc735f69146be2a85b051d3ec3752380f602c6e98190cf549d8bd56df844b007a547831ed0d3407b3d0b9ffd872e5384",
"aaf74e567940a3fa39a6ed33ced58c4c9d2c1977d49c596c8c5a138c821fe2e3fd33f5f2c4ddc683af2b7db6ca3b96fa",
"8241fb58b2f65dfc34a23b25b4c23715875b8b8bcd1bb62e50af4a268941d57fa8954deb97a68f10b73e1a0f3de3a6d6",
"bac36ee06642e22b1e5b42ca0c3b4d5dc2913ea4ebc3ac28ce701f8bb1fe01f51e85b5a4d49c89a6dc2f84a1121dfa1f",
"88605d9500321c30df01ce95b6813b79f763c26f3c9403da357c2bf1248423d272de1605459687bad247045ace8bd0a5",
"b19157a5878e345de21d486b18cb281271c7f7378c7afaf4f3360f217a11acb6a7dc21b046584de55ac617c908408680",
"0271d937178c7f25870ba8313690fa846dc55a0263c5b4d5b472f65b4a73fe4b9a49571bb36059db147c381e51a060ff",
"1531acffd5fda73edd34ebb71277931b0d589bc28ea3954606e643ba68f19e6f7911ce7c1791d8992068589ff07c8c6f",
"22c6116b51422d3d5f066de6206801b1bd6defa2f6d1c7c27a4fd10a6d7a8776fd68f089fc84dc6a07eac0c3b4d3ed88",
"a112af34e0e6849bd1ac8e8cc54ff98d8f09b8008b4d26cdb9752b70079ed6b4ae96fcda7e75d646530cbca78fef6361",
"6d5205f9e395d2de1b33405ed6067b24938f663b524bfb9384ba71c597f1334db3865712180deaa18b5feddaa2508059",
"2dd1b22e6ac51fb52d5b9e61e299dbe5e7c4b2e25f838e76bb3f22145b45f54ef56951b653519e56c56f5cef36b4251e",
"7131cb4d6ab1ef3ab23418c4799d77407ecd6580af11b03b19657da871653b95eb328bd215ad378abeb4a5a2a10752bb",
"7221217cd79be4a6ca9f4a30982e4480d80412cf2f7c1c4beda9df2197003bbb6f927448fd3890dcf3e8e616d99b3546",
"55e4a7512ad17ed1d493b3667fc45b473c3df44521607d2466f79ba2d55357d11ef888197289e2b200ce00c94a1cf4ba",
"f68ea6dac5590007697c98357ace746644ddc5b45b9d832a40abc511e9b4deb866dbb26e7c0854ce349bf51c2da83e9a",
"7464dc184d18d5d1956cc43c745ece0d8b0a9f35fd2bd984ed311104616afe24ad4442f52fbdc564969c56ae6b6b0d86",
"618dce9798dafd5e2af38a63570882b03a6e5d4e5d11c3b454e71ca9a19eac76bc5e2faf79c0e7c57d0c4288c51be326",
"e0483b062ae3f94b9d37473f013e09bc02dc2af8f5ee62e2f2a8cb6251f9f054ccc80b459c06d4e2a183ae4cec906cf8",
"3b6de1491800e60db236d0b84e65620ad81622efdf29470bf0932c96a2b356156299f3961c3f3135123228d05172321b",
"db8a0f9b56d6bbf325bd7a12ca2bad910f74bb3a2f816fb6f98da2aeff04cce116745bf94fbc291e0a24adc4d029babc",
"8fb367206f1a692aff5a28bb7473783b7cc9a2fc9eea4db16d9ab9cee6ae704e3fefb7cad8cc41631c8f4ef694713c34",
"f40e4e720f54823f11ad70874cccbe7620a23e543ce471a55e2383c78dbee86972b0bc125a713e58b5f1679f9cea83cb",
"d9e95663bda9ebfd84ec3d144efb94fe7e6d4b4ae71d7d2168ed92402e2eb7777c43ab91a964eb42586b96b31654cfc0",
"53e8d3db32ff6d8c0d723ba680cf3ce75b994b9a8eca5132ff12caaf56d8ed8d6e826a317e4e4cf1b36ccc64a6b77afe",
"45f3cf870370bd31910e0170df34ab68c080060f72e6e3ad7d0e562dae89b68893ce3ae9356847a6f7bf8d9bed07c93c",
"cfa824a92bdd35e2aad0f939d1ea20eb95fb26070529356d03d47ee40dd3016fbe1886b6adc3674072a7fadb664d0588",
"e3f86adfe6df093aa57355eb715062a6e2a414c632c42854d9561a9bc33d1878cd67f18b43dd9f9f7f47ea9b54b0d163",
"0c5ea139d4b5c3c95178cf0fd3f910aa16562028ba70e58a4776c534edecabd7c28b101c018a525b3768150a61b7a9e0",
"edea82ae9c8bee0d7e41f8077b51e9a2a6bf06aa3299acf3c25de42bc908a79e3f3252d27c2a798e967a9122fc57c402",
"84e5ab068e077b3eda903aae8849e94853b455fc900337dd26c146aa1eb5bf93df535a2fbdf6b3d5822a96087445b8ee",
"6fcef116cf38cc0e5361aa6c164ce27ca544ac5b0f839c5853e53869c77697e9f340ed44407494699a6598badcf40d45",
"5dcf5a464bb5d3fd4efb62b967723aa225cfd23c4704c336765ca26c852bfad2c58f2a56d4b3a312b5033a8fed0a4326",
"e1921284ea35e52a611dc0fd89038c789f853b27e1b2235fae934096f046a9bd1bc3fff68b4fab7ee07f04e1383cd6da",
"c130dfef01d9b1f3968487eedb9c977235bec7082f20c9081f42d3c083186d7eb0e8ccdabcb7cfcc27c5a53f3a2a43ad",
"5671bf14abd0a568f1cbca8d05d421d1216a1205f4eacd21f79a8e6bd15c6d268d5041e78f7cb816333a5fc4b7b72940",
"c3ca3df97c56004c3b04b6c723d08f8d7456e09e9fdf27a9c1607735aae237ec9510ca610d9802eb6b24bf826dc5e6b1",
"979bbfc8a14b1b72c5058e1b026ce801c038bd7fc6ca15be746bcd221cbf0a506a293e65c0dd5eca6e64d4ea450fea76",
"96b4ca1cf7fb10575b1a0f97524ef8d0885e4396fe1829dde57b90c981a47387d3ea6973fa8687695c0be89526c5ff45",
"0b12ad24ff96ec6019c59ffcebff782fc6e76c74fe2c6efdd913129b9bb05d506d40138f47c44a13888043a9945f6863",
"65a021759c8a386534665ec1017d6f50d20ab202d86a785d1118d53b2a46398aa9c8c88844b079675a97a2c591864c77",
"156e367559710efead9b9b00e9172e81f181815901105e5b323d18259d008d249462abc28b9f04716875567416b7fc06",
"d8adff77aaa9550e8ac0e82089a99165cbfbe8e3ab313e298e69f52bb35b2703a5163fe58c39b7c629c9298dde901088",
"4404e193c10aeb9ab185680507fc8202")).unwrap();
        let sealed =
            seal_item_piece(&key, &item_id, 1, count, total, &hash, &item[3072..6144]).unwrap();
        assert_eq!(sealed, expected1);
        assert_eq!(
            &*open_item_piece(&key, &item_id, 1, count, total, &hash, &sealed).unwrap(),
            &item[3072..6144]
        );
        let expected2 = hex::decode(concat!("6b1ac0a2a88258c71adda4e8a39425bf58d70b9fc73c22106b8dee3f744dd07df38f14b7d18f537cf7a268baf63786d5",
"4bed2f1ea8acf5d421b6ad9a6545104dbc68cb56a596b00d1f721f8f1035a4478349c63f8b3035e278f6c3f3cc9e3005",
"c67d6ea101566dcdf10390d8adc86888a74769a609cd31f8e9b4ed23f7d1864c8c15dcc0f43a5afafcc53fcbc18612df",
"02cc1f72a8b9aa4747a2400b3f6fe42a828aa4e3ec6db0bc13caca110a352fa83911514ac0aefe2cb72788abc8cb5a68",
"f7271de981a9ee881c7959af076b3b7c370fb1c448d1ad5983bf311255af1efe33b0578026acc724bcea21763e3459b0",
"2c82b058c3de28424b515850cb9146eeea5fe6d38303ba5190bf9c3138fd3145bd88561cd4388ad7db16d51c587d64e0",
"179d3438876bfa7aa1f0030a767e45ead095aa539ff699526bd744f03e171386bd8cdd90ca18a573835650c7ddde6a84",
"eb682ff5979de345b075d4fbd28de114c3064d149cb52e7fe4426f4163f9341fc4749b82cb13befe71a3dbf845968a12",
"3e346b9c70ee230eb9ab4831e7a16d471ea46c506e5091c31d81ebba7592997c8f75a6082dfecd62d9c0ef95c8be6d9c",
"23f1d59b1e7374e8b952952e50e3a0874a20cefe8ee59f6a8cdb172d35f4620129f7674f4b7668092f9e6d7bd9b36c14",
"47381c91fe35b7f3a21795b5791f99b35838d7be0aeb96553c6c0e17f160d54b12cd000d7362cade6b735118114b3937",
"e52a27236100ac92a6efdeb61cb77adf04054da8eadde5ab8d99d6be673cdbf10d5df2fccf5978bd3e39659aae6c4037",
"2b4f471bff3f3105748917ba1925960dd3ecca2416b1d89a713753cb0fd52f5f9010fc941c6906cd66a950eb15cfb586",
"59474cad0d6c341762f43f92308828c2453ca3d26334204c4f4f7081dbd6e015a290907100caa4551f7fd60ff6021d1d",
"c233d9a1dd684f0d79821c2d6259e439d0b864f8ca5004372f7274209cd06a85882e3e00224d20a390d058b07a16d1e3",
"4552dd6e0be821de283db4967ecadd5085ecca8aab7f7e6449d9aac15a504a8234af98a65ee70f444cdad14bcfeafe87",
"604f214a3805da41d89d8118e308ae84448c62eb8b68fd42c9ff1a867eca786339d6014c794bc7af376b971381397341",
"808ce830c1b00ce783809b841da916c8682c44db2b688deafc504f5b46179d52dfd0ad82dadce0e3b3d3f979e4419b66",
"69a78a9434d63250")).unwrap();
        let sealed2 =
            seal_item_piece(&key, &item_id, 2, count, total, &hash, &item[6144..]).unwrap();
        assert_eq!(sealed2, expected2);
        assert_eq!(
            &*open_item_piece(&key, &item_id, 2, count, total, &hash, &sealed2).unwrap(),
            &item[6144..]
        );
    }

    #[test]
    fn tampered_piece_inputs_fail() {
        let (item_id, key, count, total, hash, item) = fixed();
        let sealed =
            seal_item_piece(&key, &item_id, 1, count, total, &hash, &item[3072..6144]).unwrap();
        // Wrong index (also wrong expected length handled separately), count, total, hash, id, key.
        assert!(open_item_piece(&key, &item_id, 0, count, total, &hash, &sealed).is_err());
        assert!(open_item_piece(&key, &item_id, 1, 4, total, &hash, &sealed).is_err());
        assert!(open_item_piece(&key, &item_id, 1, count, total + 3072, &hash, &sealed).is_err());
        let mut bad_hash = hash;
        bad_hash[0] ^= 1;
        assert!(open_item_piece(&key, &item_id, 1, count, total, &bad_hash, &sealed).is_err());
        assert!(open_item_piece(&key, &Uuid::new_v4(), 1, count, total, &hash, &sealed).is_err());
        let mut bad_key = key;
        bad_key[0] ^= 1;
        assert!(open_item_piece(&bad_key, &item_id, 1, count, total, &hash, &sealed).is_err());
        // Tampered bytes and lengths.
        let mut bad = sealed.clone();
        bad[10] ^= 1;
        assert!(open_item_piece(&key, &item_id, 1, count, total, &hash, &bad).is_err());
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(open_item_piece(&key, &item_id, 1, count, total, &hash, &bad).is_err());
        assert!(
            open_item_piece(
                &key,
                &item_id,
                1,
                count,
                total,
                &hash,
                &sealed[..sealed.len() - 1]
            )
            .is_err()
        );
        let mut longer = sealed.clone();
        longer.push(9);
        assert!(open_item_piece(&key, &item_id, 1, count, total, &hash, &longer).is_err());
        // A full-size piece offered as the short last piece, and sealing wrong lengths.
        assert!(open_item_piece(&key, &item_id, 2, count, total, &hash, &sealed).is_err());
        assert!(seal_item_piece(&key, &item_id, 1, count, total, &hash, &item[..100]).is_err());
        assert!(
            seal_item_piece(&key, &item_id, 3, count, total, &hash, &item[3072..6144]).is_err()
        );
        assert!(
            seal_item_piece(&key, &item_id, 2, count, total, &hash, &item[3072..6144]).is_err()
        );
    }

    #[test]
    fn offer_limits_photo_and_voice() {
        let (item_id, key, _, _, hash, _) = fixed();
        let photo = PhotoMeta {
            thumbnail_len: 100,
            width: 1280,
            height: 960,
            caption: None,
        };
        let voice_meta = VoiceMeta { waveform_len: 32 };
        let ok = |kind, total, count, photo: Option<PhotoMeta>| {
            validate_item_offer(
                item_id,
                kind,
                total,
                ITEM_PIECE_BYTES as u32,
                count,
                &hash,
                1,
                &key,
                photo.as_ref(),
                if kind == ItemKind::Voice {
                    Some(&voice_meta)
                } else {
                    None
                },
                if kind == ItemKind::Voice {
                    Some(5000)
                } else {
                    None
                },
                if kind == ItemKind::Voice {
                    Some(ItemCodec::AacLcMp4)
                } else {
                    None
                },
                None,
                None,
            )
        };
        assert!(
            ok(
                ItemKind::Photo,
                MAX_PHOTO_ITEM_BYTES,
                69,
                Some(photo.clone())
            )
            .is_ok()
        );
        assert!(
            ok(
                ItemKind::Photo,
                MAX_PHOTO_ITEM_BYTES + 1,
                70,
                Some(photo.clone())
            )
            .is_err()
        );
        assert!(ok(ItemKind::Photo, 1000, 1, None).is_err());
        assert!(
            ok(
                ItemKind::Photo,
                1000,
                1,
                Some(PhotoMeta {
                    thumbnail_len: 0,
                    ..photo.clone()
                })
            )
            .is_err()
        );
        assert!(
            ok(
                ItemKind::Photo,
                1000,
                1,
                Some(PhotoMeta {
                    thumbnail_len: 6 * 1024 + 1,
                    ..photo.clone()
                })
            )
            .is_err()
        );
        assert!(
            ok(
                ItemKind::Photo,
                1000,
                1,
                Some(PhotoMeta {
                    width: 0,
                    ..photo.clone()
                })
            )
            .is_err()
        );
        assert!(
            ok(
                ItemKind::Photo,
                1000,
                1,
                Some(PhotoMeta {
                    height: 2049,
                    ..photo.clone()
                })
            )
            .is_err()
        );
        assert!(
            ok(
                ItemKind::Photo,
                1000,
                1,
                Some(PhotoMeta {
                    thumbnail_len: 1000,
                    ..photo.clone()
                })
            )
            .is_err()
        );
        // Voice: no photo meta allowed, its own (larger) total limit.
        assert!(ok(ItemKind::Voice, 1000, 1, None).is_ok());
        assert!(ok(ItemKind::Voice, MAX_VOICE_ITEM_BYTES, 67, None).is_ok());
        assert_eq!(MAX_VOICE_ITEM_BYTES, 200 * 1024 + 128);
        assert!(ok(ItemKind::Voice, MAX_VOICE_ITEM_BYTES + 1, 67, None).is_err());
        assert!(ok(ItemKind::Voice, 1000, 1, Some(photo)).is_err());
        // Waveform is a prefix of the item: it must leave at least one data byte.
        let short_voice = |waveform_len| {
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                32,
                ITEM_PIECE_BYTES as u32,
                1,
                &hash,
                1,
                &key,
                None,
                Some(&VoiceMeta { waveform_len }),
                Some(5000),
                Some(ItemCodec::AacLcMp4),
                None,
                None,
            )
        };
        assert!(short_voice(16).is_ok());
        assert!(short_voice(32).is_err());
        assert!(short_voice(128).is_err());
        // Shared strictness.
        assert!(
            validate_item_offer(
                Uuid::nil(),
                ItemKind::Voice,
                1000,
                3072,
                1,
                &hash,
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                0,
                3072,
                1,
                &hash,
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                1000,
                3071,
                1,
                &hash,
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                7000,
                3072,
                2,
                &hash,
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                7000,
                3072,
                4,
                &hash,
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                1000,
                3072,
                1,
                &[0; 32],
                1,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                1000,
                3072,
                1,
                &hash,
                1,
                &[0; 32],
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Voice,
                1000,
                3072,
                1,
                &hash,
                0,
                &key,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // Expiry freshness: at most 7 days one-to-one / 30 days in a group, plus one
        // day of clock-difference grace on both sides of the boundary.
        let day = 24 * 60 * 60 * 1000;
        assert!(
            validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_PERSONAL_MS, 1000, false).is_ok()
        );
        assert!(
            validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_PERSONAL_MS + day, 1000, false)
                .is_ok()
        );
        assert!(
            validate_item_offer_expiry(
                1000 + MAX_OFFER_DURATION_PERSONAL_MS + day + 1,
                1000,
                false
            )
            .is_err()
        );
        assert!(
            validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_PERSONAL_MS + 1, 1000, true)
                .is_ok()
        );
        assert!(validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_GROUP_MS, 1000, true).is_ok());
        assert!(
            validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_GROUP_MS + day, 1000, true)
                .is_ok()
        );
        assert!(
            validate_item_offer_expiry(1000 + MAX_OFFER_DURATION_GROUP_MS + day + 1, 1000, true)
                .is_err()
        );
        assert!(validate_item_offer_expiry(1000, 1000, false).is_err());
        assert!(validate_item_offer_expiry(999, 1000, true).is_err());
        assert_eq!(expected_piece_len(7000, 3072, 3, 2), Some(856));
        assert_eq!(expected_piece_len(7000, 3072, 2, 1), None);
        assert_eq!(expected_piece_len(7000, 3072, 3, 3), None);
    }

    #[test]
    fn want_ranges_are_strict_and_bounded() {
        let id = Uuid::new_v4();
        let missing = |ranges: Vec<PieceRange>| {
            validate_item_want(id, ItemWantStatus::Missing, &ranges, None)
        };
        assert!(missing(vec![PieceRange::new(0, 3), PieceRange::new(5, 6)]).is_ok());
        assert!(missing(vec![]).is_err());
        assert!(missing(vec![PieceRange::new(3, 3)]).is_err());
        assert!(missing(vec![PieceRange::new(4, 3)]).is_err());
        assert!(missing(vec![PieceRange::new(0, 3), PieceRange::new(2, 4)]).is_err());
        assert!(missing(vec![PieceRange::new(5, 6), PieceRange::new(0, 3)]).is_err());
        assert!(missing(vec![PieceRange::new(0, 1); 17]).is_err());
        assert!(
            validate_item_want(
                id,
                ItemWantStatus::Missing,
                &[PieceRange::new(0, 1)],
                Some(ItemRefuseReason::Full)
            )
            .is_err()
        );
        assert!(validate_item_want(id, ItemWantStatus::Done, &[], None).is_ok());
        assert!(
            validate_item_want(id, ItemWantStatus::Done, &[PieceRange::new(0, 1)], None).is_err()
        );
        assert!(
            validate_item_want(
                id,
                ItemWantStatus::Refused,
                &[],
                Some(ItemRefuseReason::Full)
            )
            .is_ok()
        );
        assert!(validate_item_want(id, refused_status(), &[], None).is_err());
        assert!(validate_item_want(Uuid::nil(), ItemWantStatus::Done, &[], None).is_err());
        // Against a known piece count.
        assert!(validate_item_ranges(&[PieceRange::new(0, 3)], 3).is_ok());
        assert!(validate_item_ranges(&[PieceRange::new(0, 4)], 3).is_err());
        assert!(validate_item_ranges(&[PieceRange::new(0, 2), PieceRange::new(1, 3)], 3).is_err());
        // Missing computation caps at 16 ranges.
        let received: Vec<PieceRange> = (0..20)
            .map(|i| PieceRange::new(i * 2 + 1, i * 2 + 2))
            .collect();
        let miss = missing_item_ranges(41, &received);
        assert_eq!(miss.len(), 16);
        assert_eq!(miss[0], PieceRange::new(0, 1));
        assert_eq!(missing_item_ranges(3, &[PieceRange::new(0, 3)]), vec![]);
        assert_eq!(missing_item_ranges(3, &[]), vec![PieceRange::new(0, 3)]);
    }

    fn refused_status() -> ItemWantStatus {
        ItemWantStatus::Refused
    }

    #[test]
    fn wire_forms_validate_and_unknown_kinds_drop() {
        let (item_id, key, count, total, hash, item) = fixed();
        let offer = Inner::ItemOffer {
            item_id,
            item_kind: ItemKind::Photo,
            group_id: None,
            total_len: total,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: count,
            hash,
            expiry_ms: 1_800_000_000_000,
            sent_at_ms: 0,
            key,
            photo: Some(PhotoMeta {
                thumbnail_len: 10,
                width: 1280,
                height: 720,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store: None,
        };
        let bytes = offer.to_bytes().unwrap();
        assert!(bytes.len() <= crate::MAX_INNER_BYTES);
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), offer);
        // Item offers and wants carry the one shared FORMAT inside the authenticated content.
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], serde_json::json!(crate::FORMAT));
        let mut newer = value.clone();
        newer["version"] = serde_json::json!(crate::FORMAT + 1);
        assert!(matches!(
            Inner::from_bytes(&serde_json::to_vec(&newer).unwrap()),
            Err(crate::Error::FormatMismatch(v)) if v == crate::FORMAT + 1
        ));
        let want = Inner::ItemWant {
            item_id,
            status: ItemWantStatus::Done,
            ranges: Vec::new(),
            reason: None,
        };
        let want_json: serde_json::Value =
            serde_json::from_slice(&want.to_bytes().unwrap()).unwrap();
        assert_eq!(want_json["version"], serde_json::json!(crate::FORMAT));
        // A voice offer needs no photo fields on the wire.
        let mut voice = offer.clone();
        if let Inner::ItemOffer {
            item_kind,
            photo,
            voice: v,
            duration_ms,
            codec,
            ..
        } = &mut voice
        {
            *item_kind = ItemKind::Voice;
            *photo = None;
            *v = Some(VoiceMeta { waveform_len: 32 });
            *duration_ms = Some(5000);
            *codec = Some(ItemCodec::AacLcMp4);
        }
        assert_eq!(
            Inner::from_bytes(&voice.to_bytes().unwrap()).unwrap(),
            voice
        );
        // Tampered wire fields fail validation.
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["total_len"] = serde_json::json!(10000);
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["piece_count"] = serde_json::json!(99);
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["item_kind"] = serde_json::json!("voice");
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        // Extra fields are refused (deny_unknown_fields).
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["surprise"] = serde_json::json!(1);
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&bad).unwrap()).is_err());
        // What today's (pre-item) code does with a new kind: the JSON does not parse at all, so
        // the node drops it as malformed without a session reset. Shown for both an unknown
        // inner kind, an unknown item kind, and an unknown payload kind.
        for wire in [
            r#"{"kind":"item_offer_v9","item_id":"00112233-4455-6677-8899-aabbccddeeff"}"#,
            r#"{"kind":"item_want_v9"}"#,
        ] {
            assert!(Inner::from_bytes(wire.as_bytes()).is_err());
        }
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["item_kind"] = serde_json::json!("video");
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        // Codec and duration are voice-only and required there; width/height stay photo-only.
        for mutate in [
            serde_json::json!("aac-lc-mp4"),
            serde_json::json!("opus-ogg"),
        ] {
            let mut bad = serde_json::to_value(&offer).unwrap();
            bad["codec"] = mutate;
            assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        let mut bad = serde_json::to_value(&voice).unwrap();
        bad.as_object_mut().unwrap().remove("codec");
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&voice).unwrap();
        bad.as_object_mut().unwrap().remove("duration_ms");
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&voice).unwrap();
        bad["duration_ms"] = serde_json::json!(61_001);
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&voice).unwrap();
        bad["photo"] = serde_json::json!({"thumbnail_len": 10, "width": 10, "height": 10});
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&offer).unwrap();
        bad["item_kind"] = serde_json::json!("photo");
        bad["photo"]["duration_ms"] = serde_json::json!(10);
        assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&bad).unwrap()).is_err());
        // ItemWant wire round-trip and hostile ranges.
        let want = Inner::ItemWant {
            item_id,
            status: ItemWantStatus::Missing,
            ranges: vec![PieceRange::new(0, 2)],
            reason: None,
        };
        assert_eq!(Inner::from_bytes(&want.to_bytes().unwrap()).unwrap(), want);
        let mut bad = serde_json::to_value(&want).unwrap();
        bad["ranges"] = serde_json::json!([{"start":0,"end":1},{"start":0,"end":2}]);
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        let mut bad = serde_json::to_value(&want).unwrap();
        bad["ranges"] = serde_json::to_value(
            (0..17)
                .map(|_| serde_json::json!({"start":0,"end":1}))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(Inner::from_bytes(&serde_json::to_vec(&bad).unwrap()).is_err());
        // Payload piece: strict encoding and bounds, exact length enforced at open time.
        let sealed =
            seal_item_piece(&key, &item_id, 1, count, total, &hash, &item[3072..6144]).unwrap();
        let payload = Payload::ItemPiece {
            item_id,
            index: 1,
            data: encode_item_piece(&sealed),
        };
        payload.validate().unwrap();
        assert_eq!(decode_item_piece(&payload_data(&payload)).unwrap(), sealed);
        let short = Payload::ItemPiece {
            item_id,
            index: 2,
            data: encode_item_piece(&sealed),
        };
        short.validate().unwrap(); // bounds only; exact length for index 2 fails at open
        assert!(
            open_item_piece(
                &key,
                &item_id,
                2,
                count,
                total,
                &hash,
                &decode_item_piece(&payload_data(&short)).unwrap()
            )
            .is_err()
        );
        let piece = |item_id, index, data: String| Payload::ItemPiece {
            item_id,
            index,
            data,
        };
        assert!(
            piece(Uuid::nil(), 1, encode_item_piece(&sealed))
                .validate()
                .is_err()
        );
        assert!(
            piece(item_id, 70000, encode_item_piece(&sealed))
                .validate()
                .is_err()
        );
        assert!(piece(item_id, 1, "AA==".into()).validate().is_err());
        assert!(
            piece(
                item_id,
                1,
                encode_item_piece(&vec![7_u8; MAX_ITEM_PIECE_BYTES + 1])
            )
            .validate()
            .is_err()
        );
    }

    #[test]
    fn store_place_wire_is_strict_and_gone_is_known() {
        let (item_id, key, count, total, hash, _) = fixed();
        let make = |store: Option<StorePlace>| Inner::ItemOffer {
            item_id,
            item_kind: ItemKind::Photo,
            group_id: None,
            total_len: total,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: count,
            hash,
            expiry_ms: 1_800_000_000_000,
            sent_at_ms: 0,
            key,
            photo: Some(PhotoMeta {
                thumbnail_len: 10,
                width: 1280,
                height: 720,
                caption: None,
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store,
        };
        let place = StorePlace {
            object_id: [0x11; 16],
            delete_token: [0x22; 16],
        };
        let offer = make(Some(place));
        let bytes = offer.to_bytes().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["store"],
            serde_json::json!({
                "object_id": "11111111111111111111111111111111",
                "delete_token": "22222222222222222222222222222222",
            })
        );
        assert!(value["store"].get("url").is_none());
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), offer);
        // A 0.3.31 offer has no store part and still reads.
        let legacy = make(None);
        let mut legacy_json = serde_json::to_value(&legacy).unwrap();
        legacy_json.as_object_mut().unwrap().remove("store");
        legacy_json["version"] = serde_json::json!(crate::FORMAT);
        assert_eq!(
            Inner::from_bytes(&serde_json::to_vec(&legacy_json).unwrap()).unwrap(),
            legacy
        );
        // Strict store parsing: no URL or extra field, lower-case 32 hex only, non-zero values.
        for mutate in [
            serde_json::json!({"object_id": "11111111111111111111111111111111", "delete_token": "22222222222222222222222222222222", "url": "https://store.pathweft.com"}),
            serde_json::json!({"object_id": "11111111111111111111111111111111"}),
            serde_json::json!({"object_id": "11111111111111111111111111111111", "delete_token": "22222222222222222222222222222222", "extra": 1}),
            serde_json::json!({"object_id": "1111111111111111111111111111111A", "delete_token": "22222222222222222222222222222222"}),
            serde_json::json!({"object_id": "11", "delete_token": "22222222222222222222222222222222"}),
            serde_json::json!({"object_id": "zz111111111111111111111111111111", "delete_token": "22222222222222222222222222222222"}),
        ] {
            let mut bad = value.clone();
            bad["store"] = mutate;
            assert!(serde_json::from_slice::<Inner>(&serde_json::to_vec(&bad).unwrap()).is_err());
        }
        for place in [
            StorePlace {
                object_id: [0; 16],
                delete_token: [1; 16],
            },
            StorePlace {
                object_id: [1; 16],
                delete_token: [0; 16],
            },
        ] {
            assert!(make(Some(place)).to_bytes().is_err());
        }
        // The refusal reason for a gone or damaged stored copy is on the wire as `gone`.
        let refused = Inner::ItemWant {
            item_id,
            status: ItemWantStatus::Refused,
            ranges: Vec::new(),
            reason: Some(ItemRefuseReason::Gone),
        };
        let bytes = refused.to_bytes().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["reason"], serde_json::json!("gone"));
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), refused);
    }

    #[test]
    fn caption_cleaning_limits_and_max_offer_size() {
        // 500 different 4-byte characters (emoji block): 2,000 bytes of UTF-8.
        let max: String = (0..MAX_CAPTION_CHARS)
            .map(|i| char::from_u32(0x1F300 + i as u32).unwrap())
            .collect();
        assert_eq!(max.chars().count(), MAX_CAPTION_CHARS);
        assert_eq!(max.len(), 2_000);
        assert_eq!(clean_caption(&max).as_deref(), Some(max.as_str()));
        // Overlong input is capped at 500 characters, not rejected.
        let over = format!("{max}extra");
        assert_eq!(clean_caption(&over).as_deref(), Some(max.as_str()));
        // Control, hidden and direction characters are removed; tabs become spaces; lines stay.
        let dirty = "  hi\u{0007}\u{202E}\u{200B} there\r\n\n\nline2\t\u{2066}x  ";
        assert_eq!(clean_caption(dirty).as_deref(), Some("hi there\n\nline2 x"));
        assert_eq!(clean_caption(" \u{0000}\u{202E}\t\n "), None);
        assert_eq!(clean_caption(""), None);

        // The largest offer (photo with the max caption) stays inside MAX_INNER_BYTES,
        // with or without a stored-copy place.
        let (item_id, key, count, total, hash, _item) = fixed();
        let offer = |store: Option<StorePlace>| Inner::ItemOffer {
            item_id,
            item_kind: ItemKind::Photo,
            group_id: None,
            total_len: total,
            piece_size: ITEM_PIECE_BYTES as u32,
            piece_count: count,
            hash,
            expiry_ms: 1_800_000_000_000,
            sent_at_ms: 0,
            key,
            photo: Some(PhotoMeta {
                thumbnail_len: 512,
                width: 1280,
                height: 960,
                caption: Some(max.clone()),
            }),
            voice: None,
            duration_ms: None,
            codec: None,
            page: None,
            store,
        };
        for (name, inner) in [
            ("nearby", offer(None)),
            (
                "store",
                offer(Some(StorePlace {
                    object_id: [5; 16],
                    delete_token: [6; 16],
                })),
            ),
        ] {
            let bytes = inner.to_bytes().unwrap();
            eprintln!("max caption offer {name}: {} bytes", bytes.len());
            assert!(
                bytes.len() <= crate::MAX_INNER_BYTES,
                "{name}: {}",
                bytes.len()
            );
            assert_eq!(Inner::from_bytes(&bytes).unwrap(), inner);
        }
        // The offer validator accepts the max caption too.
        assert!(
            validate_item_offer(
                item_id,
                ItemKind::Photo,
                total,
                ITEM_PIECE_BYTES as u32,
                count,
                &hash,
                1_800_000_000_000,
                &key,
                Some(&PhotoMeta {
                    thumbnail_len: 512,
                    width: 1280,
                    height: 960,
                    caption: Some(max),
                }),
                None,
                None,
                None,
                None,
                None,
            )
            .is_ok()
        );
    }

    fn payload_data(payload: &Payload) -> String {
        match payload {
            Payload::ItemPiece { data, .. } => data.clone(),
            _ => panic!("not a piece"),
        }
    }
}
