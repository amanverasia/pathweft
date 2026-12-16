//! Announcement feeds: one-way signed channels (Phase 1, offline only).
//!
//! A feed has its own Ed25519 key. Every post is signed by that key and the
//! exact bytes are what is stored and later forwarded; nothing is re-serialised.
//! See `docs/feeds-spec.md` for the wire format and reader rules.
//!
//! Feed cards are `pathweft:feed/1/<64 hex key>/<4 hex checksum>[/<name>]`.
//! The checksum catches typos only, and the name is an untrusted label.

use crate::{Error, SigningKey, verify_signature};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
};

pub const MAX_FEED_TEXT_BYTES: usize = 2048;
pub const MAX_FEED_POST_BYTES: usize = 2180;
pub const MIN_LIFETIME_MS: u64 = 1000;
pub const MAX_LIFETIME_MS: u64 = 7 * 24 * 3600 * 1000;
pub const MAX_POSTS_PER_FEED: usize = 64;
pub const MAX_RETRACTIONS_PER_FEED: usize = 64;
pub const MAX_FOLLOWED_FEEDS: usize = 64;
/// Most handoffs a device will still make for an item. Larger wire values are clamped.
pub const MAX_FEED_HOPS: u8 = 3;
/// Most missing numbers a device asks for per neighbour, per feed, per round.
pub const MAX_FEED_CATCHUP_ITEMS_PER_ROUND: usize = 24;
/// Most numbers a single `get` request may ask for.
pub const MAX_GET_NUMBERS: usize = 5;
/// Held items per feed: posts, corrections (one per post) and retraction markers.
const MAX_ITEMS_PER_FEED: usize = 2 * MAX_POSTS_PER_FEED + MAX_RETRACTIONS_PER_FEED;
/// Refused numbers remembered per feed, for `lacking` only.
const MAX_REFUSED_PER_FEED: usize = 192;
/// A device with a trusted clock refuses posts published further ahead than this,
/// so a far-future `published_ms` cannot defeat the 7-day lifetime ceiling.
pub const FUTURE_TOLERANCE_MS: u64 = 10 * 60 * 1000;

const FEED_VERSION: u8 = 1;
const HEADER_BYTES: usize = 1 + 32 + 8 + 1 + 8 + 8 + 8 + 2;
const SIGNATURE_BYTES: usize = 64;
const POST_DOMAIN: &[u8] = b"pathweft/feed-post/v1\0";
const ID_DOMAIN: &[u8] = b"pathweft/feed-id/v1\0";
const CARD_DOMAIN: &[u8] = b"pathweft/feed-card/v1\0";
const CARD_PREFIX: &str = "pathweft:feed/1/";
/// Longest accepted feed card text; checked before any parsing.
pub const MAX_CARD_CHARS: usize = 128;
const MAX_NAME_CHARS: usize = 32;

fn invalid(reason: &'static str) -> Error {
    Error::InvalidFeed(reason)
}

/// Ed25519 public key that identifies a feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FeedPublicKey([u8; 32]);

impl FeedPublicKey {
    /// Wrap 32 raw bytes, e.g. from `SigningKey::public_bytes`. Unlike
    /// `FromStr` this does not reject any value; bad keys fail verification.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn feed_id(&self) -> FeedId {
        let digest = Sha256::new()
            .chain_update(ID_DOMAIN)
            .chain_update(self.0)
            .finalize();
        FeedId(digest.into())
    }
}

impl fmt::Display for FeedPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl FromStr for FeedPublicKey {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        if s.len() != 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("key must be 64 lowercase hex characters"));
        }
        let bytes: [u8; 32] = hex::decode(s)
            .map_err(|_| invalid("key must be 64 lowercase hex characters"))?
            .try_into()
            .map_err(|_| invalid("key must be 64 lowercase hex characters"))?;
        if bytes == [0; 32] {
            return Err(invalid("key is all zero"));
        }
        Ok(Self(bytes))
    }
}

/// SHA-256 identity of a feed: `SHA-256("pathweft/feed-id/v1\0" || key)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FeedId([u8; 32]);

impl fmt::Display for FeedId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

/// A feed card as text (what a QR code carries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedCard {
    pub key: FeedPublicKey,
    pub name: Option<String>,
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME_CHARS).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn card_checksum(key: &FeedPublicKey, name: Option<&str>) -> String {
    let mut hash = Sha256::new();
    hash.update(CARD_DOMAIN);
    hash.update(key.0);
    hash.update(name.unwrap_or("").as_bytes());
    hex::encode(&hash.finalize()[..2])
}

impl FeedCard {
    pub fn new(key: FeedPublicKey, name: Option<String>) -> Result<Self, Error> {
        if name.as_deref().is_some_and(|name| !valid_name(name)) {
            return Err(invalid(
                "name must be 1-32 ASCII letters, digits, '_' or '-'",
            ));
        }
        Ok(Self { key, name })
    }

    /// Parse card text strictly. Rejects other prefixes (including contact
    /// cards), unknown versions, uppercase hex, bad checksums and bad names.
    pub fn parse(text: &str) -> Result<Self, Error> {
        // The prefix check is constant time; doing it first keeps the clear "not a feed card"
        // message for a (longer) version 2 contact card, which the apps show to people.
        let rest = text
            .strip_prefix(CARD_PREFIX)
            .ok_or(invalid("not a version 1 Pathweft feed card"))?;
        if text.len() > MAX_CARD_CHARS {
            return Err(invalid("card is too long"));
        }
        let mut parts = rest.split('/');
        let key = parts.next().unwrap_or("");
        let sum = parts.next().ok_or(invalid("missing checksum"))?;
        let name = parts.next();
        if parts.next().is_some() {
            return Err(invalid("too many fields"));
        }
        let key: FeedPublicKey = key.parse()?;
        if name.is_some_and(|name| !valid_name(name)) {
            return Err(invalid(
                "name must be 1-32 ASCII letters, digits, '_' or '-'",
            ));
        }
        if sum != card_checksum(&key, name) {
            return Err(invalid("checksum mismatch (typo or damaged card)"));
        }
        Ok(Self {
            key,
            name: name.map(str::to_owned),
        })
    }
}

impl fmt::Display for FeedCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{CARD_PREFIX}{}/{}",
            self.key,
            card_checksum(&self.key, self.name.as_deref())
        )?;
        if let Some(name) = &self.name {
            write!(f, "/{name}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedPostKind {
    Post,
    Correction,
    Retraction,
}

impl FeedPostKind {
    fn wire(self) -> u8 {
        match self {
            Self::Post => 0,
            Self::Correction => 1,
            Self::Retraction => 2,
        }
    }
}

/// A decoded post whose signature has been verified. `bytes` are the exact
/// signed bytes, kept for storage and forwarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedPost {
    pub version: u8,
    pub feed: FeedPublicKey,
    pub number: u64,
    pub kind: FeedPostKind,
    pub target: u64,
    pub published_ms: u64,
    pub expires_ms: u64,
    pub text: String,
    pub bytes: Vec<u8>,
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&bytes[at..at + 8]);
    u64::from_be_bytes(buf)
}

/// Field rules shared by the builder and the decoder.
fn check_fields(
    number: u64,
    kind: FeedPostKind,
    target: u64,
    published_ms: u64,
    expires_ms: u64,
    text: &[u8],
) -> Result<(), Error> {
    if number == 0 {
        return Err(invalid("number must be at least 1"));
    }
    match kind {
        FeedPostKind::Post if target != 0 => {
            return Err(invalid("a post must have target 0"));
        }
        FeedPostKind::Correction | FeedPostKind::Retraction if target == 0 || target >= number => {
            return Err(invalid("target must be an earlier post number"));
        }
        _ => {}
    }
    if expires_ms <= published_ms {
        return Err(invalid("expires must be after published"));
    }
    let lifetime = expires_ms - published_ms;
    if !(MIN_LIFETIME_MS..=MAX_LIFETIME_MS).contains(&lifetime) {
        return Err(invalid("lifetime must be 1 second to 7 days"));
    }
    if text.len() > MAX_FEED_TEXT_BYTES {
        return Err(invalid("text is too long"));
    }
    match kind {
        FeedPostKind::Retraction if !text.is_empty() => {
            return Err(invalid("a retraction must not carry text"));
        }
        FeedPostKind::Post | FeedPostKind::Correction if text.is_empty() => {
            return Err(invalid("text must not be empty"));
        }
        _ => {}
    }
    if text.contains(&0) {
        return Err(invalid("text must not contain NUL"));
    }
    Ok(())
}

/// Bytes covered by the signature: the domain tag, then `prefix`.
fn signed_message(prefix: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(POST_DOMAIN.len() + prefix.len());
    message.extend_from_slice(POST_DOMAIN);
    message.extend_from_slice(prefix);
    message
}

/// Lay out and sign the exact wire bytes without applying field rules.
/// Only `FeedPost::sign` and tests call this; readers always go through
/// `decode_verified`.
fn encode_signed(
    key: &SigningKey,
    number: u64,
    kind: u8,
    target: u64,
    published_ms: u64,
    expires_ms: u64,
    text: &[u8],
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + text.len() + SIGNATURE_BYTES);
    bytes.push(FEED_VERSION);
    bytes.extend_from_slice(&key.public_bytes());
    bytes.extend_from_slice(&number.to_be_bytes());
    bytes.push(kind);
    bytes.extend_from_slice(&target.to_be_bytes());
    bytes.extend_from_slice(&published_ms.to_be_bytes());
    bytes.extend_from_slice(&expires_ms.to_be_bytes());
    let text_len = u16::try_from(text.len()).map_err(|_| invalid("text is too long"))?;
    bytes.extend_from_slice(&text_len.to_be_bytes());
    bytes.extend_from_slice(text);
    let signature = key.sign(&signed_message(&bytes))?;
    bytes.extend_from_slice(&signature);
    Ok(bytes)
}

impl FeedPost {
    /// Parse exactly one post and verify its signature. Size is checked before
    /// anything else; trailing bytes, truncation and any rule violation fail.
    pub fn decode_verified(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_FEED_POST_BYTES {
            return Err(invalid("post is too large"));
        }
        if bytes.len() < HEADER_BYTES + SIGNATURE_BYTES {
            return Err(invalid("post is truncated"));
        }
        let version = bytes[0];
        if version != FEED_VERSION {
            return Err(invalid("unsupported version"));
        }
        let mut feed = [0_u8; 32];
        feed.copy_from_slice(&bytes[1..33]);
        let feed = FeedPublicKey(feed);
        let number = read_u64(bytes, 33);
        let kind = match bytes[41] {
            0 => FeedPostKind::Post,
            1 => FeedPostKind::Correction,
            2 => FeedPostKind::Retraction,
            _ => return Err(invalid("unknown post kind")),
        };
        let target = read_u64(bytes, 42);
        let published_ms = read_u64(bytes, 50);
        let expires_ms = read_u64(bytes, 58);
        let text_len = usize::from(u16::from_be_bytes([bytes[66], bytes[67]]));
        if text_len > MAX_FEED_TEXT_BYTES {
            return Err(invalid("text is too long"));
        }
        let total = HEADER_BYTES + text_len + SIGNATURE_BYTES;
        match bytes.len().cmp(&total) {
            std::cmp::Ordering::Less => return Err(invalid("post is truncated")),
            std::cmp::Ordering::Greater => return Err(invalid("trailing bytes after post")),
            std::cmp::Ordering::Equal => {}
        }
        let text_bytes = &bytes[HEADER_BYTES..HEADER_BYTES + text_len];
        check_fields(number, kind, target, published_ms, expires_ms, text_bytes)?;
        let text = std::str::from_utf8(text_bytes)
            .map_err(|_| invalid("text is not valid UTF-8"))?
            .to_owned();
        let (signed, signature) = bytes.split_at(total - SIGNATURE_BYTES);
        let mut sig = [0_u8; SIGNATURE_BYTES];
        sig.copy_from_slice(signature);
        if !verify_signature(&feed.0, &signed_message(signed), &sig) {
            return Err(invalid("signature does not verify"));
        }
        Ok(Self {
            version,
            feed,
            number,
            kind,
            target,
            published_ms,
            expires_ms,
            text,
            bytes: bytes.to_vec(),
        })
    }

    /// Build, sign and return a post. The result is the same value
    /// `decode_verified` returns for its bytes.
    pub fn sign(
        key: &SigningKey,
        number: u64,
        kind: FeedPostKind,
        target: u64,
        published_ms: u64,
        expires_ms: u64,
        text: &str,
    ) -> Result<Self, Error> {
        check_fields(
            number,
            kind,
            target,
            published_ms,
            expires_ms,
            text.as_bytes(),
        )?;
        let bytes = encode_signed(
            key,
            number,
            kind.wire(),
            target,
            published_ms,
            expires_ms,
            text.as_bytes(),
        )?;
        Self::decode_verified(&bytes)
    }

    pub fn lifetime_ms(&self) -> u64 {
        self.expires_ms - self.published_ms
    }
}

/// What a reader shows for one post after corrections and retractions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayPost {
    pub number: u64,
    pub published_ms: u64,
    pub expires_ms: u64,
    pub text: String,
    pub corrected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoreReason {
    /// The device does not follow this feed.
    NotFollowed,
    /// A correction names a post this device does not hold.
    TargetUnknown,
    /// The post was retracted, or a retraction for this number is held.
    Retracted,
    /// A newer correction, or an earlier retraction, already applies.
    Superseded,
    /// The number is at or below a number this device has already dropped.
    BelowWindow,
    /// Published further ahead of this device's trusted clock than the tolerance allows.
    FutureDated,
    /// The wire said zero handoffs are left, so this device may not store or forward it.
    NoReach,
}

/// What the wire says about an item as it arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrival {
    /// Handoffs counted including the one being made. The receiver stores
    /// `min(hops_left, MAX_FEED_HOPS) - 1`.
    pub hops_left: u8,
    /// Age the item already has along its path, in milliseconds.
    pub age_ms: u64,
}

/// One item as offered to a neighbour: its exact bytes and the metadata to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    /// The stored `hops` of the item, which is what the next receiver gets as `hops_left`.
    pub hops_left: u8,
    /// Current age of the item at the time of the offer.
    pub age_ms: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    Stored,
    Corrected,
    Retracted,
    /// Identical bytes already held.
    Duplicate,
    /// Same number as a held post with different bytes. The feed is marked.
    Conflict,
    /// Past its signed expiry on a device with a trusted clock.
    Expired,
    Ignored(IgnoreReason),
}

/// A verified post plus the local reach and age that came with it. The reach and
/// age are outside the signature and are never sent as part of `post.bytes`.
/// How an item reached this device: from the wire, or from this device's own publisher.
#[derive(Clone, Copy)]
enum Source {
    Received(Arrival),
    /// The publisher's reach, already clamped to `1..=MAX_FEED_HOPS`.
    Own(u8),
}

#[derive(Clone, Debug)]
struct Held {
    post: FeedPost,
    /// Handoffs this device may still make. Zero means held but never offered.
    hops: u8,
    /// Age on arrival, from `Arrival::age_ms`.
    age_base_ms: u64,
    /// Injected monotonic time at arrival.
    arrived_mono_ms: u64,
}

impl Held {
    fn new(post: FeedPost, hops: u8, age_ms: u64, mono_ms: u64) -> Self {
        Self {
            post,
            hops,
            age_base_ms: age_ms,
            arrived_mono_ms: mono_ms,
        }
    }

    /// Age at monotonic time `mono_ms`: the age on arrival plus time held since.
    fn age_at(&self, mono_ms: u64) -> u64 {
        self.age_base_ms
            .saturating_add(mono_ms.saturating_sub(self.arrived_mono_ms))
    }

    fn alive(&self, mono_ms: u64) -> bool {
        self.age_at(mono_ms) < self.post.lifetime_ms()
    }

    fn offerable(&self, mono_ms: u64) -> bool {
        self.hops >= 1 && self.alive(mono_ms)
    }

    fn offered(&self, mono_ms: u64) -> Offered {
        Offered {
            hops_left: self.hops,
            age_ms: self.age_at(mono_ms),
            bytes: self.post.bytes.clone(),
        }
    }
}

#[derive(Clone, Debug)]
struct PostEntry {
    held: Held,
    correction: Option<Held>,
}

#[derive(Clone, Debug, Default)]
struct FeedState {
    posts: BTreeMap<u64, PostEntry>,
    /// Retraction markers keyed by target number.
    tombstones: BTreeMap<u64, Held>,
    /// Numbers at or below this were dropped by a cap and are refused if
    /// they arrive again.
    floor: u64,
    /// Numbers that were seen with two different signed byte strings.
    conflicts: BTreeSet<u64>,
    /// Numbers recently refused without being held (unknown target, retracted,
    /// superseded or below the window). `lacking` skips them so junk cannot fill
    /// its cap. This is a performance hint only: it is not exported, and
    /// `restore` always starts it empty.
    refused: BTreeSet<u64>,
}

impl FeedState {
    /// Remember a refused number, evicting the smallest one when the set is full.
    fn refuse(&mut self, number: u64) {
        if self.refused.contains(&number) {
            return;
        }
        if self.refused.len() >= MAX_REFUSED_PER_FEED {
            self.refused.pop_first();
        }
        self.refused.insert(number);
    }

    /// Every held item: each post, then its correction, then every retraction marker.
    fn items(&self) -> impl Iterator<Item = &Held> {
        self.posts
            .values()
            .flat_map(|entry| std::iter::once(&entry.held).chain(entry.correction.as_ref()))
            .chain(self.tombstones.values())
    }

    /// The held item (post, correction or retraction) with `number`, if any.
    fn item(&self, number: u64) -> Option<&Held> {
        self.items().find(|held| held.post.number == number)
    }

    fn drop_oldest_post(&mut self) {
        if let Some((number, _)) = self.posts.pop_first() {
            self.floor = self.floor.max(number);
        }
    }

    /// Refuse the evicted target's number from now on. Only that number is
    /// protected; the retraction's own number is not, so newer posts still pass.
    fn drop_oldest_tombstone(&mut self) {
        if let Some((target, _)) = self.tombstones.pop_first() {
            self.floor = self.floor.max(target);
        }
    }
}

/// One held item as persisted: exact signed bytes plus the local reach and age.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedItem {
    pub bytes: Vec<u8>,
    /// Handoffs this device may still make (at most `MAX_FEED_HOPS`; own posts store the publisher's reach).
    pub hops: u8,
    /// Age at the time of export. `restore` starts counting from it.
    pub age_ms: u64,
}

/// One followed feed's held state as exact signed bytes, for persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedFeed {
    pub key: FeedPublicKey,
    /// Numbers at or below this stay refused after a restore.
    pub floor: u64,
    /// Every held post, then every held correction, then every held retraction,
    /// each group in ascending number order.
    pub items: Vec<ExportedItem>,
    /// Numbers marked as equivocated, ascending.
    pub conflicts: Vec<u64>,
}

fn export_item(held: &Held, mono_ms: u64) -> ExportedItem {
    ExportedItem {
        bytes: held.post.bytes.clone(),
        hops: held.hops,
        age_ms: held.age_at(mono_ms),
    }
}

/// Rebuild one feed's state, enforcing the same invariants the live reader keeps.
fn restore_feed(exported: &ExportedFeed, mono_ms: u64) -> Result<FeedState, Error> {
    if exported.conflicts.len() > MAX_POSTS_PER_FEED {
        return Err(invalid("too many conflict markers"));
    }
    let mut state = FeedState {
        floor: exported.floor,
        ..FeedState::default()
    };
    let mut numbers = BTreeSet::new();
    let mut corrections = Vec::new();
    let mut retractions = Vec::new();
    for item in &exported.items {
        // A publisher's own items store its reach (up to MAX_FEED_HOPS); received items store one less.
        if item.hops > MAX_FEED_HOPS {
            return Err(invalid("stored hops exceed the feed reach"));
        }
        let post = FeedPost::decode_verified(&item.bytes)?;
        if post.feed != exported.key {
            return Err(invalid("stored item belongs to another feed"));
        }
        if item.age_ms >= post.lifetime_ms() {
            return Err(invalid("stored item is past its lifetime"));
        }
        if !numbers.insert(post.number) {
            return Err(invalid("stored feed repeats a post number"));
        }
        let kind = post.kind;
        let held = Held::new(post, item.hops, item.age_ms, mono_ms);
        match kind {
            FeedPostKind::Post => {
                if state.posts.len() >= MAX_POSTS_PER_FEED {
                    return Err(invalid("too many posts in a feed"));
                }
                let number = held.post.number;
                state.posts.insert(
                    number,
                    PostEntry {
                        held,
                        correction: None,
                    },
                );
            }
            FeedPostKind::Correction => corrections.push(held),
            FeedPostKind::Retraction => retractions.push(held),
        }
    }
    for correction in corrections {
        let entry = state
            .posts
            .get_mut(&correction.post.target)
            .ok_or(invalid("correction targets a post that is not held"))?;
        if entry.correction.is_some() {
            return Err(invalid("two corrections for one post"));
        }
        entry.correction = Some(correction);
    }
    for retraction in retractions {
        if state.posts.contains_key(&retraction.post.target) {
            return Err(invalid("retracted post is still held"));
        }
        if state.tombstones.len() >= MAX_RETRACTIONS_PER_FEED {
            return Err(invalid("too many retractions in a feed"));
        }
        let target = retraction.post.target;
        if state.tombstones.insert(target, retraction).is_some() {
            return Err(invalid("two retractions for one post"));
        }
    }
    for &number in &exported.conflicts {
        if !state.conflicts.insert(number) {
            return Err(invalid("conflict marker is listed twice"));
        }
    }
    Ok(state)
}

/// In-memory reader state for followed feeds. No I/O and no clock: every
/// method that depends on time takes the caller's monotonic `mono_ms`, and
/// every wall-clock check takes an explicit `Option<u64>`.
#[derive(Clone, Debug, Default)]
pub struct FeedStore {
    feeds: BTreeMap<FeedPublicKey, FeedState>,
}

impl FeedStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start following a feed. Following again is a no-op.
    pub fn follow(&mut self, key: FeedPublicKey) -> Result<(), Error> {
        if self.feeds.contains_key(&key) {
            return Ok(());
        }
        if self.feeds.len() >= MAX_FOLLOWED_FEEDS {
            return Err(invalid("too many followed feeds"));
        }
        self.feeds.insert(key, FeedState::default());
        Ok(())
    }

    /// Stop following and forget the feed's posts. Returns whether it was followed.
    pub fn unfollow(&mut self, key: &FeedPublicKey) -> bool {
        self.feeds.remove(key).is_some()
    }

    pub fn followed(&self) -> Vec<FeedPublicKey> {
        self.feeds.keys().copied().collect()
    }

    /// Numbers for which two different signed posts were seen (bounded to
    /// `MAX_POSTS_PER_FEED` entries). Non-empty means the feed key may be compromised.
    pub fn conflicts(&self, feed: &FeedPublicKey) -> Vec<u64> {
        self.feeds
            .get(feed)
            .map(|state| state.conflicts.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Cheap pre-check for pushes: true iff `post_bytes` is long enough to hold a
    /// feed key and that key is followed. The signature is not verified.
    pub fn is_followed_bytes(&self, post_bytes: &[u8]) -> bool {
        let Some(Ok(key)) = post_bytes.get(1..33).map(<[u8; 32]>::try_from) else {
            return false;
        };
        self.feeds.contains_key(&FeedPublicKey::from_bytes(key))
    }

    /// Ingest a post published directly to this device: stored `hops` 0, age 0,
    /// and monotonic time 0. Existing callers and tests use this; relays use
    /// `ingest_with`.
    pub fn ingest(&mut self, bytes: &[u8], now_ms: Option<u64>) -> Result<IngestOutcome, Error> {
        self.ingest_with(
            bytes,
            Arrival {
                hops_left: 1,
                age_ms: 0,
            },
            now_ms,
            0,
        )
    }

    /// Verify, then apply the reader rules to one post's exact bytes.
    /// `wall_ms` is `Some` only when the device has a trusted clock. `mono_ms`
    /// is the caller's monotonic time now, used to start the item's age.
    ///
    /// Order: verification, follow check, wall-clock expiry, future-dated,
    /// age expiry, reach (`hops_left` 0), then duplicate, conflict, floor and kind rules.
    /// A duplicate never changes stored metadata, and there are no upgrades:
    /// a device that already holds an item keeps the reach it first accepted.
    pub fn ingest_with(
        &mut self,
        bytes: &[u8],
        arrival: Arrival,
        wall_ms: Option<u64>,
        mono_ms: u64,
    ) -> Result<IngestOutcome, Error> {
        self.ingest_from(bytes, Source::Received(arrival), wall_ms, mono_ms)
    }

    /// Verify and apply one of this device's own feed's posts. `hops` is the
    /// publisher's reach, clamped to `1..=MAX_FEED_HOPS` and stored as-is (not
    /// minus one), with age 0. Otherwise the same rules as `ingest_with` apply.
    pub fn ingest_own(
        &mut self,
        bytes: &[u8],
        hops: u8,
        wall_ms: Option<u64>,
        mono_ms: u64,
    ) -> Result<IngestOutcome, Error> {
        let hops = hops.clamp(1, MAX_FEED_HOPS);
        self.ingest_from(bytes, Source::Own(hops), wall_ms, mono_ms)
    }

    /// Verify, apply the rules, and remember a refused number when the refusal
    /// is one that `lacking` would otherwise ask for again.
    fn ingest_from(
        &mut self,
        bytes: &[u8],
        source: Source,
        wall_ms: Option<u64>,
        mono_ms: u64,
    ) -> Result<IngestOutcome, Error> {
        let post = FeedPost::decode_verified(bytes)?;
        let (feed, number) = (post.feed, post.number);
        let outcome = self.apply(post, source, wall_ms, mono_ms);
        if matches!(
            outcome,
            IngestOutcome::Ignored(
                IgnoreReason::TargetUnknown
                    | IgnoreReason::Retracted
                    | IgnoreReason::Superseded
                    | IgnoreReason::BelowWindow
            )
        ) && let Some(state) = self.feeds.get_mut(&feed)
        {
            state.refuse(number);
        }
        Ok(outcome)
    }

    /// The reader rules for one verified post. See `ingest_with` for the order.
    fn apply(
        &mut self,
        post: FeedPost,
        source: Source,
        wall_ms: Option<u64>,
        mono_ms: u64,
    ) -> IngestOutcome {
        let Some(state) = self.feeds.get_mut(&post.feed) else {
            return IngestOutcome::Ignored(IgnoreReason::NotFollowed);
        };
        if wall_ms.is_some_and(|now| now >= post.expires_ms) {
            return IngestOutcome::Expired;
        }
        if wall_ms.is_some_and(|now| post.published_ms > now.saturating_add(FUTURE_TOLERANCE_MS)) {
            return IngestOutcome::Ignored(IgnoreReason::FutureDated);
        }
        let (hops, age_ms) = match source {
            Source::Received(arrival) => {
                if arrival.age_ms >= post.lifetime_ms() {
                    return IngestOutcome::Expired;
                }
                if arrival.hops_left == 0 {
                    return IngestOutcome::Ignored(IgnoreReason::NoReach);
                }
                (arrival.hops_left.min(MAX_FEED_HOPS) - 1, arrival.age_ms)
            }
            Source::Own(hops) => (hops, 0),
        };
        match state
            .item(post.number)
            .map(|held| held.post.bytes.as_slice() == post.bytes.as_slice())
        {
            Some(true) => return IngestOutcome::Duplicate,
            Some(false) => {
                if state.conflicts.len() < MAX_POSTS_PER_FEED {
                    state.conflicts.insert(post.number);
                }
                return IngestOutcome::Conflict;
            }
            None => {}
        }
        if post.number <= state.floor {
            return IngestOutcome::Ignored(IgnoreReason::BelowWindow);
        }
        match post.kind {
            FeedPostKind::Post => {
                if state.tombstones.contains_key(&post.number) {
                    return IngestOutcome::Ignored(IgnoreReason::Retracted);
                }
                if state.posts.len() >= MAX_POSTS_PER_FEED {
                    let oldest = state.posts.keys().next().copied().unwrap_or(0);
                    if post.number < oldest {
                        return IngestOutcome::Ignored(IgnoreReason::BelowWindow);
                    }
                    state.drop_oldest_post();
                }
                let number = post.number;
                state.posts.insert(
                    number,
                    PostEntry {
                        held: Held::new(post, hops, age_ms, mono_ms),
                        correction: None,
                    },
                );
                IngestOutcome::Stored
            }
            FeedPostKind::Correction => {
                if state.tombstones.contains_key(&post.target) {
                    return IngestOutcome::Ignored(IgnoreReason::Retracted);
                }
                let Some(entry) = state.posts.get_mut(&post.target) else {
                    return IngestOutcome::Ignored(IgnoreReason::TargetUnknown);
                };
                if entry
                    .correction
                    .as_ref()
                    .is_some_and(|current| current.post.number >= post.number)
                {
                    return IngestOutcome::Ignored(IgnoreReason::Superseded);
                }
                entry.correction = Some(Held::new(post, hops, age_ms, mono_ms));
                IngestOutcome::Corrected
            }
            FeedPostKind::Retraction => {
                if state.tombstones.contains_key(&post.target) {
                    return IngestOutcome::Ignored(IgnoreReason::Superseded);
                }
                state.posts.remove(&post.target);
                let target = post.target;
                state
                    .tombstones
                    .insert(target, Held::new(post, hops, age_ms, mono_ms));
                if state.tombstones.len() > MAX_RETRACTIONS_PER_FEED {
                    state.drop_oldest_tombstone();
                }
                IngestOutcome::Retracted
            }
        }
    }

    /// Numbers of held items (posts, corrections, retraction markers) that may be
    /// offered at `mono_ms`: stored `hops` at least 1 and not yet past their lifetime.
    /// Ascending, at most 192.
    pub fn offerable_numbers(&self, feed: &FeedPublicKey, mono_ms: u64) -> Vec<u64> {
        let Some(state) = self.feeds.get(feed) else {
            return Vec::new();
        };
        let mut numbers: Vec<u64> = state
            .items()
            .filter(|held| held.offerable(mono_ms))
            .map(|held| held.post.number)
            .collect();
        numbers.sort_unstable();
        numbers.truncate(MAX_ITEMS_PER_FEED);
        numbers
    }

    /// Offerable items for the requested numbers. Only the first `MAX_GET_NUMBERS`
    /// requested numbers are considered; unheld and not offerable numbers are skipped.
    /// Output is in ascending number order.
    pub fn offered(&self, feed: &FeedPublicKey, numbers: &[u64], mono_ms: u64) -> Vec<Offered> {
        let Some(state) = self.feeds.get(feed) else {
            return Vec::new();
        };
        let mut wanted: Vec<u64> = numbers.iter().take(MAX_GET_NUMBERS).copied().collect();
        wanted.sort_unstable();
        wanted.dedup();
        wanted
            .into_iter()
            .filter_map(|number| state.item(number))
            .filter(|held| held.offerable(mono_ms))
            .map(|held| held.offered(mono_ms))
            .collect()
    }

    /// The numbers this device lacks from `numbers`: not held as a post, correction
    /// or retraction marker, above the feed's floor, and at least 1. Numbers recently refused
    /// (see `FeedState::refused`) are skipped too. Ascending, deduplicated,
    /// at most `MAX_FEED_CATCHUP_ITEMS_PER_ROUND`. Empty for a feed not followed.
    pub fn lacking(&self, feed: &FeedPublicKey, numbers: &[u64]) -> Vec<u64> {
        let Some(state) = self.feeds.get(feed) else {
            return Vec::new();
        };
        let held: BTreeSet<u64> = state.items().map(|item| item.post.number).collect();
        numbers
            .iter()
            .copied()
            .filter(|&number| {
                number >= 1
                    && number > state.floor
                    && !held.contains(&number)
                    && !state.refused.contains(&number)
            })
            .collect::<BTreeSet<u64>>()
            .into_iter()
            .take(MAX_FEED_CATCHUP_ITEMS_PER_ROUND)
            .collect()
    }

    /// The item with `number` as an offer, iff it is offerable at `mono_ms`.
    /// Used right after a first acceptance to forward it.
    pub fn forward_info(&self, feed: &FeedPublicKey, number: u64, mono_ms: u64) -> Option<Offered> {
        self.feeds
            .get(feed)?
            .item(number)
            .filter(|held| held.offerable(mono_ms))
            .map(|held| held.offered(mono_ms))
    }

    /// Drop every item (post, correction, retraction marker) whose age at
    /// `mono_ms` has reached its lifetime. A dropped post raises the floor the
    /// same way a cap eviction does; a dropped correction is cleared; a dropped
    /// retraction marker is removed without touching the floor, as `prune` does.
    pub fn age_prune(&mut self, mono_ms: u64) {
        for state in self.feeds.values_mut() {
            let expired: Vec<u64> = state
                .posts
                .iter()
                .filter(|(_, entry)| !entry.held.alive(mono_ms))
                .map(|(number, _)| *number)
                .collect();
            for number in expired {
                state.posts.remove(&number);
                state.floor = state.floor.max(number);
            }
            for entry in state.posts.values_mut() {
                if entry
                    .correction
                    .as_ref()
                    .is_some_and(|correction| !correction.alive(mono_ms))
                {
                    entry.correction = None;
                }
            }
            state.tombstones.retain(|_, held| held.alive(mono_ms));
        }
    }

    /// Count `extra_ms` of time the device was off as age on every held item, then
    /// drop what has reached its lifetime, exactly as `age_prune` does. A device with
    /// a trusted clock calls this after `restore` with the downtime it measured.
    pub fn age_by(&mut self, extra_ms: u64, mono_ms: u64) {
        if extra_ms == 0 {
            return;
        }
        for state in self.feeds.values_mut() {
            for entry in state.posts.values_mut() {
                entry.held.age_base_ms = entry.held.age_base_ms.saturating_add(extra_ms);
                if let Some(correction) = entry.correction.as_mut() {
                    correction.age_base_ms = correction.age_base_ms.saturating_add(extra_ms);
                }
            }
            for held in state.tombstones.values_mut() {
                held.age_base_ms = held.age_base_ms.saturating_add(extra_ms);
            }
        }
        self.age_prune(mono_ms);
    }

    /// Remove every held item, floor and conflict marker for every feed, keeping
    /// the follow list. A device without a trusted clock calls this on restart.
    pub fn discard_items(&mut self) {
        for state in self.feeds.values_mut() {
            *state = FeedState::default();
        }
    }

    /// Like `discard_items`, but the state of `keep` (the node's own feed) is left intact.
    pub fn discard_items_except(&mut self, keep: &FeedPublicKey) {
        for (key, state) in self.feeds.iter_mut() {
            if key != keep {
                *state = FeedState::default();
            }
        }
    }

    /// Every followed feed with the exact bytes and current reach and age of
    /// everything it holds, for persistence. `restore` rebuilds an equivalent
    /// store from this output. The refused-number hint is not exported;
    /// `restore` starts it empty. Export does not drop expired items: an item at or
    /// past its lifetime at `mono_ms` makes `restore` fail, so call `age_prune`
    /// with the same `mono_ms` first.
    pub fn export(&self, mono_ms: u64) -> Vec<ExportedFeed> {
        self.feeds
            .iter()
            .map(|(key, state)| {
                let posts = state
                    .posts
                    .values()
                    .map(|entry| export_item(&entry.held, mono_ms));
                let corrections = state
                    .posts
                    .values()
                    .filter_map(|entry| entry.correction.as_ref())
                    .map(|held| export_item(held, mono_ms));
                let retractions = state
                    .tombstones
                    .values()
                    .map(|held| export_item(held, mono_ms));
                ExportedFeed {
                    key: *key,
                    floor: state.floor,
                    items: posts.chain(corrections).chain(retractions).collect(),
                    conflicts: state.conflicts.iter().copied().collect(),
                }
            })
            .collect()
    }

    /// Rebuild a store from `export` output, starting every item's age clock at
    /// `mono_ms`, without re-running expiry. Every item is verified again, and any
    /// broken invariant (wrong feed, a correction or retraction without its target,
    /// a repeated number, a cap exceeded, hops above `MAX_FEED_HOPS`, or an
    /// age at or past the lifetime) rejects the whole restore.
    pub fn restore(feeds: Vec<ExportedFeed>, mono_ms: u64) -> Result<Self, Error> {
        if feeds.len() > MAX_FOLLOWED_FEEDS {
            return Err(invalid("too many followed feeds"));
        }
        let mut store = Self::new();
        for exported in feeds {
            if store.feeds.contains_key(&exported.key) {
                return Err(invalid("feed is listed twice"));
            }
            let state = restore_feed(&exported, mono_ms)?;
            store.feeds.insert(exported.key, state);
        }
        Ok(store)
    }

    /// Remove posts and retraction markers whose wall-clock expiry has passed.
    /// Call this only when the device has a trusted clock.
    pub fn prune(&mut self, now_ms: u64) {
        for state in self.feeds.values_mut() {
            state
                .posts
                .retain(|_, entry| entry.held.post.expires_ms > now_ms);
            state
                .tombstones
                .retain(|_, held| held.post.expires_ms > now_ms);
        }
    }

    /// The wall-clock expiry rule of `prune`, for one feed only.
    pub fn prune_feed(&mut self, feed: &FeedPublicKey, now_ms: u64) {
        if let Some(state) = self.feeds.get_mut(feed) {
            state
                .posts
                .retain(|_, entry| entry.held.post.expires_ms > now_ms);
            state
                .tombstones
                .retain(|_, held| held.post.expires_ms > now_ms);
        }
    }

    /// Non-retracted posts in number order, showing the latest correction.
    pub fn visible(&self, feed: &FeedPublicKey) -> Vec<DisplayPost> {
        let Some(state) = self.feeds.get(feed) else {
            return Vec::new();
        };
        state
            .posts
            .values()
            .map(|entry| {
                let shown = entry
                    .correction
                    .as_ref()
                    .map_or(&entry.held.post, |correction| &correction.post);
                DisplayPost {
                    number: entry.held.post.number,
                    published_ms: entry.held.post.published_ms,
                    expires_ms: entry.held.post.expires_ms,
                    text: shown.text.clone(),
                    corrected: entry.correction.is_some(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "feed_tests.rs"]
mod tests;
