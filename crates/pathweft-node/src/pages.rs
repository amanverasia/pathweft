//! PAGES store (docs/pages-design.md section A, decisions 2 and 3): the page signing key file,
//! durable version counters saved before signing, the sealed page index and sealed HTML files,
//! claims, blocks by page key and space accounting.
//!
//! All work happens under one store mutex. Node handlers call these methods on blocking threads
//! (`spawn_blocking`), never with an async lock held. The bytes of a stored page are never
//! changed without a new signed header: the header in the index and the HTML file on disk are
//! written before the index that names them is replaced, so a crash leaves either the old page
//! or the new one. Page keys, claims, titles and HTML never appear in error text.

use crate::storage;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use pathweft_core::page::{
    MAX_PAGE_HTML_BYTES, MAX_SHELF_PAGES, PageError, PageHeader, PageKey, PageLabel, PageShelf,
    SHELF_NOTICE_KEEP_MS, check_page_not_future, next_page_version, page_content_hash,
    validate_label, validate_name, validate_title,
};
use pathweft_core::{Identity, NodeId, PageClaim, PageMeta, random_secret};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) const MAX_PAGES: usize = 256;
pub(crate) const MAX_PAGE_BYTES: u64 = 16 * 1024 * 1024;
/// At most this many pages (live or gone notices) can come from one sender.
pub(crate) const MAX_PAGES_PER_SENDER: usize = 64;
/// The last 16 places and 1 MiB of the page space are kept for own pages.
pub(crate) const RESERVED_OWN_PAGES: usize = 16;
pub(crate) const RESERVED_OWN_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_RECEIVED_PAGES: usize = MAX_PAGES - RESERVED_OWN_PAGES;
pub(crate) const MAX_RECEIVED_BYTES: u64 = MAX_PAGE_BYTES - RESERVED_OWN_BYTES;
/// Received gone notices older than this many days may be dropped when space is needed.
pub(crate) const PAGE_NOTICE_KEEP_MS: u64 = 90 * 24 * 60 * 60 * 1000;
pub(crate) const MAX_PAGE_BLOCKS: usize = 512;
pub(crate) const MAX_PAGE_CLAIMS: usize = 1024;
/// Visitor side: at most this many contacts' lists and this many bytes, oldest heard first.
pub(crate) const MAX_SHELVES: usize = 1024;
pub(crate) const MAX_SHELVES_BYTES: usize = 1024 * 1024;
const MAX_SHELVES_FILE_LIMIT: usize = MAX_SHELVES_BYTES + 4096;
/// Visitor side: at most this many open asks in all, oldest first (docs/names-and-visits V).
pub(crate) const MAX_OPEN_ASKS: usize = 32;
/// An ask stays open for seven days.
pub(crate) const PAGE_ASK_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// The same thing is asked at most once a minute.
pub(crate) const PAGE_ASK_SAME_MS: u64 = 60_000;
/// Loading ahead (docs/names-and-visits V, D-152): at most four ahead asks open in all.
const MAX_OPEN_AHEAD_ASKS: usize = 4;
/// For one version of one page at most three ahead tries, at least six hours apart.
const AHEAD_TRIES_MAX: u32 = 3;
const AHEAD_TRY_GAP_MS: u64 = 6 * 60 * 60 * 1000;
/// At least 30 seconds between two ahead asks over the internet.
const AHEAD_INTERNET_GAP_MS: u64 = 30_000;
/// At most twelve ahead asks per contact per hour, whatever page version the answer names.
const AHEAD_ASKS_PER_HOUR: usize = 12;
const AHEAD_ASK_WINDOW_MS: u64 = 3_600_000;
/// Ahead copies may fill half of the space for received pages (120 pages, 7.5 MiB).
pub(crate) const MAX_AHEAD_PAGES: usize = MAX_RECEIVED_PAGES / 2;
pub(crate) const MAX_AHEAD_BYTES: u64 = MAX_RECEIVED_BYTES / 2;
/// At most this many page keys can be claimed by one contact.
pub(crate) const MAX_CLAIMS_PER_CONTACT: usize = 4;
/// Claim attempts from one contact inside the window; past it the answer is Full/Same
/// and nothing new is stored.
const CLAIM_RATE_MAX: usize = 32;
const CLAIM_RATE_WINDOW: Duration = Duration::from_secs(600);
/// Enough room for 256 pages with the largest allowed headers and fields.
pub(crate) const MAX_PAGE_INDEX_BYTES: usize = 256 * 1024;
pub(crate) const MAX_PAGE_CLAIMS_BYTES: usize = 128 * 1024;
pub(crate) const MAX_PAGE_COUNTERS_BYTES: usize = 128 * 1024;
pub(crate) const MAX_PAGE_BLOCKS_BYTES: usize = 128 * 1024;
const PAGE_INDEX_FILE_LIMIT: usize = MAX_PAGE_INDEX_BYTES + 4096;
const PAGE_COUNTERS_FILE_LIMIT: usize = MAX_PAGE_COUNTERS_BYTES + 4096;
const PAGE_HTML_SEALED_LIMIT: usize = 1 + 24 + 16 + MAX_PAGE_HTML_BYTES;
const KEY_FILE_LIMIT: usize = 4096;
const FILE_VERSION: u8 = 1;
const PAGE_INDEX_VERSION: u8 = storage::version::PAGE_INDEX;
const PAGE_COUNTERS_VERSION: u8 = storage::version::PAGE_COUNTERS;
const PAGE_CLAIMS_VERSION: u8 = storage::version::PAGE_CLAIMS;
const PAGE_BLOCKS_VERSION: u8 = storage::version::PAGE_BLOCKS;
const PAGE_SHELVES_VERSION: u8 = 1;
const MAX_COUNTER_ROWS: usize = 1024;

/// Errors shown to the app with the contract's fixed prefix; internal paths and content never
/// appear here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PageStoreError {
    BadRequest,
    BadLabel,
    BadTitle,
    BadName,
    TooLarge,
    BadHeader,
    BadSignature,
    FromFuture,
    SpaceFull,
    ShelfFull,
    NotFound,
    NotOwn,
    Gone,
    Blocked,
    KeyDamaged,
    Storage,
    Closed,
}

impl fmt::Display for PageStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PageStoreError::BadRequest => "page_bad_request: invalid page request",
            PageStoreError::BadLabel => "page_bad_label: invalid page label",
            PageStoreError::BadTitle => "page_bad_title: invalid page title",
            PageStoreError::BadName => "page_bad_name: invalid page author name",
            PageStoreError::TooLarge => "page_too_large: the page is too large",
            PageStoreError::BadHeader => "page_bad_header: invalid page header",
            PageStoreError::BadSignature => "page_bad_signature: page signature does not verify",
            PageStoreError::FromFuture => {
                "page_from_future: this page says it was made in the future"
            }
            PageStoreError::SpaceFull => "page_space_full: page space is full",
            PageStoreError::ShelfFull => "page_shelf_full: you can publish 8 pages at a time",
            PageStoreError::NotFound => "page_not_found: no such page",
            PageStoreError::NotOwn => "page_not_own: this page is not yours",
            PageStoreError::Gone => "page_gone: this page was taken down",
            PageStoreError::Blocked => "page_blocked: this author is blocked",
            PageStoreError::KeyDamaged => "page_key_damaged: the page key file is damaged",
            PageStoreError::Storage => "page_storage: the page could not be saved or read",
            PageStoreError::Closed => "node is stopped",
        })
    }
}

impl std::error::Error for PageStoreError {}

impl From<PageError> for PageStoreError {
    fn from(error: PageError) -> Self {
        match error {
            PageError::BadLabel => PageStoreError::BadLabel,
            PageError::BadTitle => PageStoreError::BadTitle,
            PageError::BadName => PageStoreError::BadName,
            PageError::TooLarge => PageStoreError::TooLarge,
            PageError::BadSignature => PageStoreError::BadSignature,
            PageError::FromFuture => PageStoreError::FromFuture,
            PageError::BadKey
            | PageError::BadHeader
            | PageError::BadClaim
            | PageError::BadShelf
            | PageError::BadLink => PageStoreError::BadHeader,
        }
    }
}

/// How a page key is claimed (main thread decision 2 and contract A).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimState {
    None,
    Contact(NodeId),
    Conflict,
}

impl ClaimState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ClaimState::None => "none",
            ClaimState::Contact(_) => "contact",
            ClaimState::Conflict => "conflict",
        }
    }
    pub(crate) fn contact(self) -> Option<NodeId> {
        match self {
            ClaimState::Contact(contact) => Some(contact),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageOfferCheck {
    Ok,
    Blocked,
    Full,
}

#[derive(Clone, Debug)]
pub(crate) struct PageView {
    pub(crate) header: PageHeader,
    pub(crate) own: bool,
    pub(crate) conflict: bool,
    pub(crate) claim: ClaimState,
    pub(crate) shared: bool,
}

impl PageView {
    pub(crate) fn size(&self) -> u64 {
        if self.header.gone {
            0
        } else {
            u64::from(self.header.content_len)
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PublishOutcome {
    pub(crate) header: PageHeader,
    pub(crate) revision: u64,
    /// A repeated take-down of an already taken-down page returns its stored notice.
    pub(crate) already_gone: bool,
    pub(crate) shared: bool,
    pub(crate) list_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShareOutcome {
    pub(crate) page_key: Option<PageKey>,
    pub(crate) shared: bool,
    pub(crate) revision: u64,
    pub(crate) list_changed: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ShelfPageView {
    pub(crate) header: PageHeader,
    pub(crate) have: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ShelfOutcome {
    pub(crate) page_key: Option<PageKey>,
    pub(crate) heard_ms: Option<u64>,
    pub(crate) pages: Vec<ShelfPageView>,
    pub(crate) ask: Option<AskView>,
    pub(crate) revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AskView {
    pub(crate) label: Option<PageLabel>,
    pub(crate) asked_ms: u64,
    pub(crate) sent: String,
    pub(crate) problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AskStartOutcome {
    /// The same thing was asked less than a minute ago and nothing new is sent.
    Fresh { revision: u64 },
    /// Send this ask; `track` is false when a list ask rides beside an open page ask.
    Send {
        label: Option<PageLabel>,
        have: u64,
        page_key: Option<PageKey>,
        track: bool,
        asked_ms: u64,
        revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AskRetry {
    pub(crate) label: Option<PageLabel>,
    pub(crate) have: u64,
    pub(crate) asked_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct AskAnswer {
    pub(crate) claim: PageClaim,
    pub(crate) shelf: PageShelf,
    /// The page that follows when the label is on the list, live and newer than `have`.
    pub(crate) page: Option<(PageHeader, Vec<u8>)>,
}

#[derive(Clone, Debug)]
pub(crate) struct ClaimShelfOutcome {
    pub(crate) claim: ClaimOutcome,
    /// Set when the received list changed pages or the stored list, so the app refreshes.
    pub(crate) revision: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReceivedOutcome {
    /// New page or higher version stored (or a gone notice replaced a live page).
    Stored { header: PageHeader, revision: u64 },
    /// Same version and identical signed bytes: nothing changed.
    Identical { header: PageHeader },
    /// Same version with other bytes: first kept, `conflict` set, warning revision bumped.
    Conflict { header: PageHeader, revision: u64 },
    /// A newer version is already stored: this one is not stored.
    Older { header: PageHeader },
}

#[derive(Clone, Debug)]
pub(crate) struct ReadOutcome {
    pub(crate) blocked: bool,
    pub(crate) page: Option<PageView>,
    /// The plain HTML, when the page is live; `None` when absent or gone.
    pub(crate) html: Option<Vec<u8>>,
    pub(crate) revision: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ListOutcome {
    pub(crate) pages: Vec<PageView>,
    pub(crate) total: usize,
    pub(crate) revision: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct DeleteOutcome {
    pub(crate) deleted: usize,
    pub(crate) freed: u64,
    pub(crate) revision: u64,
    pub(crate) list_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BlockOutcome {
    pub(crate) blocked: bool,
    pub(crate) revision: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct SpaceOutcome {
    pub(crate) used: u64,
    pub(crate) limit: u64,
    pub(crate) count: usize,
    pub(crate) count_limit: usize,
    pub(crate) html_limit: usize,
    pub(crate) blocks: usize,
    pub(crate) blocks_limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaimOutcome {
    /// First valid claim for this page key.
    First { revision: u64 },
    /// The same contact sent it again: nothing changed.
    Same,
    /// A second contact claimed this key: first kept, conflict marked.
    Conflict { revision: u64 },
    /// The claims file is at its row limit; nothing was stored.
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VersionInfo {
    pub(crate) version: u64,
    pub(crate) gone: bool,
    pub(crate) header: PageHeader,
}

#[derive(Clone)]
struct PageEntry {
    header: PageHeader,
    /// Who sent us this copy; `None` for our own pages.
    sender: Option<NodeId>,
    conflict: bool,
    /// Cached claim state in the sealed index (the claims file is authoritative).
    claim: ClaimState,
    /// Author's mark: this own page is published for contacts (docs/names-and-visits V).
    shared: bool,
    /// Received copy that came only by a visit; goes when space runs out or the page leaves
    /// the author's list. A chat copy clears it.
    visit: bool,
    /// An unopened copy loaded ahead of time (D-152); counts against the half of received
    /// space. Opening it once clears this, so it counts as an ordinary visit copy.
    ahead: bool,
}

impl PageEntry {
    fn view(&self, claim: ClaimState, own: bool) -> PageView {
        PageView {
            header: self.header.clone(),
            own,
            conflict: self.conflict,
            claim,
            shared: self.shared,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Counter {
    version: u64,
    publish_ms: u64,
}

#[derive(Clone, Debug)]
struct ShelfEntry {
    page_key: PageKey,
    version: u64,
    heard_ms: u64,
    headers: Vec<PageHeader>,
}

#[derive(Clone, Debug)]
struct OpenAsk {
    label: Option<PageLabel>,
    asked_ms: u64,
    have: u64,
    sent: String,
    sends: u32,
    last_sent_ms: u64,
    problem: Option<String>,
    last_list_ms: u64,
    /// Loading ahead (D-152): hidden from `page_shelf` and away from the tap limits.
    ahead: bool,
    /// An ahead ask whose list answer arrived; the page may still follow.
    answered: bool,
    /// The page version this ahead ask wants (keys the stored tries).
    ahead_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AheadTry {
    version: u64,
    tries: u32,
    last_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AheadCandidate {
    pub(crate) label: PageLabel,
    pub(crate) have: u64,
    pub(crate) version: u64,
}

struct Inner {
    key: Option<pathweft_core::SigningKey>,
    key_damaged: bool,
    pages: BTreeMap<(PageKey, PageLabel), PageEntry>,
    counters: BTreeMap<(PageKey, PageLabel), Counter>,
    claims: BTreeMap<PageKey, NodeId>,
    claim_conflicts: BTreeSet<PageKey>,
    claim_attempts: BTreeMap<NodeId, VecDeque<Instant>>,
    blocks: BTreeSet<PageKey>,
    revision: u64,
    /// Author side: version of the `shelf` list, saved in the index before sending.
    shelf_version: u64,
    /// Visitor side: the last list heard from each contact (never blocked ones).
    shelves: BTreeMap<NodeId, ShelfEntry>,
    /// Visitor side: the open ask per contact, in memory and in the sealed shelves file.
    asks: BTreeMap<NodeId, OpenAsk>,
    /// Visitor side: ahead tries per contact, label and page version (persisted).
    ahead_tries: BTreeMap<NodeId, BTreeMap<PageLabel, AheadTry>>,
    /// Visitor side: when ahead asks went out per contact in the last hour (persisted).
    ahead_ask_times: BTreeMap<NodeId, Vec<u64>>,
    /// Visitor side: when the last ahead ask went out over the internet (persisted).
    ahead_last_internet_ms: u64,
}

impl Inner {
    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
    fn owns_key(&self, key: &PageKey) -> bool {
        self.key
            .as_ref()
            .is_some_and(|signing| PageKey::from_signing_key(signing) == *key)
    }
    fn claim_state(&self, key: &PageKey) -> ClaimState {
        if self.claim_conflicts.contains(key) {
            ClaimState::Conflict
        } else if let Some(contact) = self.claims.get(key) {
            ClaimState::Contact(*contact)
        } else {
            ClaimState::None
        }
    }
    /// Highest version and publish time among the pages of this key. Only the own key is
    /// asked: another author's page may be dated up to a day ahead and must never push
    /// our own next version into the future, where other phones would refuse it.
    fn highest_stored(&self, key: &PageKey) -> (u64, u64) {
        self.pages
            .values()
            .filter(|entry| entry.header.page_key == *key)
            .fold((0, 0), |(version, publish), entry| {
                (
                    version.max(entry.header.page_version),
                    publish.max(entry.header.publish_ms),
                )
            })
    }
    fn entry_bytes(entry: &PageEntry) -> u64 {
        if entry.header.gone {
            0
        } else {
            u64::from(entry.header.content_len)
        }
    }
    fn used_bytes(&self) -> u64 {
        self.pages.values().map(Self::entry_bytes).sum()
    }
    fn received_pages(&self) -> usize {
        self.pages
            .values()
            .filter(|entry| entry.sender.is_some())
            .count()
    }
    fn received_bytes(&self) -> u64 {
        self.pages
            .values()
            .filter(|entry| entry.sender.is_some())
            .map(Self::entry_bytes)
            .sum()
    }
    fn sender_pages(&self, sender: NodeId) -> usize {
        self.pages
            .values()
            .filter(|entry| entry.sender == Some(sender))
            .count()
    }
    /// Unopened ahead copies: how many and how many bytes.
    fn ahead_copies(&self) -> (usize, u64) {
        self.pages
            .values()
            .filter(|entry| entry.sender.is_some() && entry.visit && entry.ahead)
            .fold((0, 0), |(count, bytes), entry| {
                (count + 1, bytes + Self::entry_bytes(entry))
            })
    }
    /// Whether a copy for `slot` of `size` from `sender` fits without evicting anything, and
    /// (when it would be an unopened ahead copy) within the half of received space.
    fn ahead_room_for(&self, slot: &(PageKey, PageLabel), size: u64, sender: NodeId) -> bool {
        let existing = self.pages.get(slot);
        if self.received_over_limit(existing, size, sender, false) {
            return false;
        }
        let would_be_ahead = existing.is_none_or(|entry| entry.visit && entry.ahead);
        if !would_be_ahead {
            return true;
        }
        let old_ahead =
            existing.is_some_and(|entry| entry.sender.is_some() && entry.visit && entry.ahead);
        let old_size = existing
            .filter(|entry| entry.sender.is_some() && entry.visit && entry.ahead)
            .map(Self::entry_bytes)
            .unwrap_or(0);
        let (pages, bytes) = self.ahead_copies();
        pages - usize::from(old_ahead) < MAX_AHEAD_PAGES
            && bytes - old_size + size <= MAX_AHEAD_BYTES
    }
    /// True when making room for an unopened ahead copy would exceed the half of received space.
    fn ahead_half_over(&self, slot: &(PageKey, PageLabel), size: u64) -> bool {
        let existing = self.pages.get(slot);
        let old_ahead =
            existing.is_some_and(|entry| entry.sender.is_some() && entry.visit && entry.ahead);
        let old_size = existing
            .filter(|entry| entry.sender.is_some() && entry.visit && entry.ahead)
            .map(Self::entry_bytes)
            .unwrap_or(0);
        let (pages, bytes) = self.ahead_copies();
        let next_pages = pages - usize::from(old_ahead) + 1;
        let next_bytes = bytes - old_size + size;
        next_pages > MAX_AHEAD_PAGES || next_bytes > MAX_AHEAD_BYTES
    }
    /// Old received gone notices that may be dropped when space is needed, oldest first.
    fn evictable_notices(
        &self,
        now_ms: u64,
        except: Option<&(PageKey, PageLabel)>,
    ) -> Vec<(PageKey, PageLabel)> {
        let mut slots: Vec<((PageKey, PageLabel), u64)> = self
            .pages
            .iter()
            .filter(|(slot, entry)| {
                Some(*slot) != except
                    && entry.sender.is_some()
                    && entry.header.gone
                    && now_ms.saturating_sub(entry.header.publish_ms) > PAGE_NOTICE_KEEP_MS
            })
            .map(|(slot, entry)| (slot.clone(), entry.header.publish_ms))
            .collect();
        slots.sort_by_key(|(slot, at)| (*at, slot.0.to_string(), slot.1.as_str().to_owned()));
        slots.into_iter().map(|(slot, _)| slot).collect()
    }
    /// Received visit copies that may be dropped when space is needed, oldest publish date
    /// first (docs/names-and-visits-design.md V: right after old notices).
    fn evictable_visits(&self, except: Option<&(PageKey, PageLabel)>) -> Vec<(PageKey, PageLabel)> {
        let mut slots: Vec<((PageKey, PageLabel), u64)> = self
            .pages
            .iter()
            .filter(|(slot, entry)| Some(*slot) != except && entry.sender.is_some() && entry.visit)
            .map(|(slot, entry)| (slot.clone(), entry.header.publish_ms))
            .collect();
        slots.sort_by_key(|(slot, at)| (*at, slot.0.to_string(), slot.1.as_str().to_owned()));
        slots.into_iter().map(|(slot, _)| slot).collect()
    }
    /// Eviction order when space runs out: old notices first, then visit copies (oldest
    /// publish date first).
    fn eviction_order(
        &self,
        now_ms: u64,
        except: Option<&(PageKey, PageLabel)>,
    ) -> Vec<(PageKey, PageLabel)> {
        let mut order = self.evictable_notices(now_ms, except);
        order.extend(self.evictable_visits(except));
        order
    }
    /// Number of own pages marked for contacts (live or taken down; at most 8).
    fn shared_count(&self) -> usize {
        self.pages
            .iter()
            .filter(|((key, _), entry)| self.owns_key(key) && entry.shared)
            .count()
    }
    /// Headers carried in the list: own marked live pages newest first, then take-down
    /// notices of marked pages younger than 90 days if there is room. Never a page that was
    /// only sent in chats.
    fn shelf_headers(&self, now_ms: u64) -> Vec<PageHeader> {
        let is_shared =
            |(key, _): &(PageKey, PageLabel), entry: &PageEntry| self.owns_key(key) && entry.shared;
        let mut live: Vec<&PageEntry> = self
            .pages
            .iter()
            .filter(|(slot, entry)| is_shared(slot, entry) && !entry.header.gone)
            .map(|(_, entry)| entry)
            .collect();
        live.sort_by(|a, b| {
            b.header
                .publish_ms
                .cmp(&a.header.publish_ms)
                .then_with(|| b.header.page_version.cmp(&a.header.page_version))
                .then_with(|| a.header.label.as_str().cmp(b.header.label.as_str()))
        });
        let mut gone: Vec<&PageEntry> = self
            .pages
            .iter()
            .filter(|(slot, entry)| {
                is_shared(slot, entry)
                    && entry.header.gone
                    && now_ms.saturating_sub(entry.header.publish_ms) < SHELF_NOTICE_KEEP_MS
            })
            .map(|(_, entry)| entry)
            .collect();
        gone.sort_by(|a, b| {
            b.header
                .publish_ms
                .cmp(&a.header.publish_ms)
                .then_with(|| b.header.page_version.cmp(&a.header.page_version))
                .then_with(|| a.header.label.as_str().cmp(b.header.label.as_str()))
        });
        live.into_iter()
            .chain(gone)
            .take(MAX_SHELF_PAGES)
            .map(|entry| entry.header.clone())
            .collect()
    }
    /// Whether adding/replacing a received page of `size` from `sender` would exceed
    /// the total, received-reserve or per-sender limits.
    fn received_over_limit(
        &self,
        existing: Option<&PageEntry>,
        size: u64,
        sender: NodeId,
        gone: bool,
    ) -> bool {
        // A take-down notice for a page we hold only frees space: never refuse it.
        if gone && existing.is_some() {
            return false;
        }
        let old_size = existing.map(Self::entry_bytes).unwrap_or(0);
        let old_received = existing.is_some_and(|entry| entry.sender.is_some());
        let old_same_sender = existing.is_some_and(|entry| entry.sender == Some(sender));
        let total_pages = self.pages.len() - usize::from(existing.is_some()) + 1;
        let total_bytes = self.used_bytes() - old_size + size;
        let received_pages = self.received_pages() - usize::from(old_received) + 1;
        let received_bytes = self.received_bytes() - if old_received { old_size } else { 0 } + size;
        let sender_pages = self.sender_pages(sender) - usize::from(old_same_sender) + 1;
        total_pages > MAX_PAGES
            || total_bytes > MAX_PAGE_BYTES
            || received_pages > MAX_RECEIVED_PAGES
            || received_bytes > MAX_RECEIVED_BYTES
            || sender_pages > MAX_PAGES_PER_SENDER
    }
}

/// A random high start inside the signed 64-bit range, like the item revision.
fn random_revision() -> u64 {
    let secret = random_secret();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&secret[..8]);
    (u64::from_be_bytes(bytes) >> 2) | (1_u64 << 61) | 1
}

fn index_label(owner: &NodeId) -> Vec<u8> {
    let mut label = b"pageindex\0".to_vec();
    label.extend_from_slice(owner.as_bytes());
    label
}

fn counters_label(owner: &NodeId) -> Vec<u8> {
    let mut label = b"pagecounters\0".to_vec();
    label.extend_from_slice(owner.as_bytes());
    label
}

fn shelves_label(owner: &NodeId) -> Vec<u8> {
    let mut label = b"pageshelves\0".to_vec();
    label.extend_from_slice(owner.as_bytes());
    label
}

/// Contract A: HTML at-rest label `"page" || page_key || 0x00 || label`.
pub(crate) fn page_html_label(key: &PageKey, label: &PageLabel) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 32 + 1 + label.as_str().len());
    out.extend_from_slice(b"page");
    out.extend_from_slice(key.as_bytes());
    out.push(0);
    out.extend_from_slice(label.as_str().as_bytes());
    out
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    version: u8,
    seed: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexFile {
    version: u8,
    owner: NodeId,
    pages: Vec<PageFile>,
    #[serde(default, skip_serializing_if = "is_zero")]
    shelf_version: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageFile {
    page_key: PageKey,
    label: PageLabel,
    version: u64,
    header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender: Option<NodeId>,
    gone: bool,
    conflict: bool,
    claim: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shared: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    visit: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ahead: bool,
}

impl PageFile {
    fn from_entry(key: &PageKey, label: &PageLabel, entry: &PageEntry) -> Self {
        Self {
            page_key: *key,
            label: label.clone(),
            version: entry.header.page_version,
            header: BASE64.encode(entry.header.bytes()),
            sender: entry.sender,
            gone: entry.header.gone,
            conflict: entry.conflict,
            claim: entry.claim.as_str().to_owned(),
            shared: entry.shared,
            visit: entry.visit,
            ahead: entry.ahead,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShelvesFile {
    version: u8,
    owner: NodeId,
    contacts: Vec<ShelfContactFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    asks: Vec<AskContactFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ahead_tries: Vec<AheadTriesFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ahead_asks: Vec<AheadAsksFile>,
    #[serde(default, skip_serializing_if = "is_zero")]
    ahead_last_internet_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AheadTriesFile {
    contact: NodeId,
    tries: Vec<AheadTryFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AheadAsksFile {
    contact: NodeId,
    times: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AheadTryFile {
    label: PageLabel,
    version: u64,
    tries: u32,
    last_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShelfContactFile {
    contact: NodeId,
    page_key: PageKey,
    version: u64,
    heard_ms: u64,
    pages: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskContactFile {
    contact: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<PageLabel>,
    asked_ms: u64,
    #[serde(default)]
    have: u64,
    sent: String,
    #[serde(default)]
    sends: u32,
    #[serde(default)]
    last_sent_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    #[serde(default)]
    last_list_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ahead: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    answered: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    ahead_version: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CountersFile {
    version: u8,
    owner: NodeId,
    counters: Vec<CounterFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CounterFile {
    page_key: PageKey,
    label: PageLabel,
    version: u64,
    publish_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimsFile {
    version: u8,
    owner: NodeId,
    claims: BTreeMap<PageKey, NodeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    conflicts: BTreeSet<PageKey>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BlocksFile {
    version: u8,
    owner: NodeId,
    blocked: Vec<PageKey>,
}

/// The PAGES store. All page files live in the node's state directory: `page.key`,
/// `page_claims.json`, `page_blocks.json` and `pages/` (sealed `index.json`, sealed
/// `counters.json` and sealed HTML files).
pub(crate) struct PageStore {
    state_dir: PathBuf,
    pages_dir: PathBuf,
    identity: Arc<Identity>,
    owner: NodeId,
    inner: Mutex<Inner>,
}

impl PageStore {
    pub(crate) fn open(
        control: &Path,
        identity: Arc<Identity>,
        owner: NodeId,
    ) -> Result<Arc<Self>> {
        let state_dir = control
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        storage::private_directory(&state_dir)?;
        let pages_dir = state_dir.join("pages");
        storage::private_directory(&pages_dir)?;
        let (key, key_damaged) = match read_page_key(&state_dir.join("page.key")) {
            Ok(key) => (key, false),
            Err(_) => (None, true),
        };
        let store = Arc::new(Self {
            state_dir,
            pages_dir,
            identity,
            owner,
            inner: Mutex::new(Inner {
                key,
                key_damaged,
                pages: BTreeMap::new(),
                counters: BTreeMap::new(),
                claims: BTreeMap::new(),
                claim_conflicts: BTreeSet::new(),
                claim_attempts: BTreeMap::new(),
                blocks: BTreeSet::new(),
                revision: random_revision(),
                shelf_version: 0,
                shelves: BTreeMap::new(),
                asks: BTreeMap::new(),
                ahead_tries: BTreeMap::new(),
                ahead_ask_times: BTreeMap::new(),
                ahead_last_internet_ms: 0,
            }),
        });
        store.load()?;
        Ok(store)
    }

    fn key_path(&self) -> PathBuf {
        self.state_dir.join("page.key")
    }
    fn index_path(&self) -> PathBuf {
        self.pages_dir.join("index.json")
    }
    fn counters_path(&self) -> PathBuf {
        self.pages_dir.join("counters.json")
    }
    fn shelves_path(&self) -> PathBuf {
        self.pages_dir.join("shelves.json")
    }
    fn claims_path(&self) -> PathBuf {
        self.state_dir.join("page_claims.json")
    }
    fn blocks_path(&self) -> PathBuf {
        self.state_dir.join("page_blocks.json")
    }
    fn html_path(&self, key: &PageKey, label: &PageLabel, version: u64) -> PathBuf {
        self.pages_dir
            .join(format!("{}_{}.{}.html", key, label.as_str(), version))
    }

    fn load(self: &Arc<Self>) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        // Claims, blocks and counters first, so the index pages can be checked against them.
        // A damaged file is moved aside and the node starts without it.
        let claims_path = self.claims_path();
        match storage::read_private_json::<ClaimsFile>(&claims_path, MAX_PAGE_CLAIMS_BYTES) {
            Ok(Some(file))
                if file.version == PAGE_CLAIMS_VERSION
                    && file.owner == self.owner
                    && file.claims.len() <= MAX_PAGE_CLAIMS =>
            {
                inner.claims = file.claims;
                inner.claim_conflicts = file.conflicts;
            }
            Ok(Some(_)) | Err(_) => storage::set_aside_old_state(&claims_path),
            Ok(None) => {}
        }
        let blocks_path = self.blocks_path();
        match storage::read_private_json::<BlocksFile>(&blocks_path, MAX_PAGE_BLOCKS_BYTES) {
            Ok(Some(file))
                if file.version == PAGE_BLOCKS_VERSION
                    && file.owner == self.owner
                    && file.blocked.len() <= MAX_PAGE_BLOCKS =>
            {
                inner.blocks = file.blocked.into_iter().collect();
            }
            Ok(Some(_)) | Err(_) => storage::set_aside_old_state(&blocks_path),
            Ok(None) => {}
        }
        let counters_path = self.counters_path();
        match read_sealed(
            &counters_path,
            &self.identity,
            &counters_label(&self.owner),
            PAGE_COUNTERS_FILE_LIMIT,
        ) {
            Ok(Some(plain)) => {
                let parsed = serde_json::from_slice::<CountersFile>(&plain)
                    .ok()
                    .filter(|file| {
                        file.version == PAGE_COUNTERS_VERSION
                            && file.owner == self.owner
                            && file.counters.len() <= MAX_COUNTER_ROWS
                    });
                match parsed {
                    Some(file) => {
                        for row in file.counters {
                            inner.counters.insert(
                                (row.page_key, row.label),
                                Counter {
                                    version: row.version,
                                    publish_ms: row.publish_ms,
                                },
                            );
                        }
                    }
                    None => storage::set_aside_old_state(&counters_path),
                }
            }
            Err(_) => storage::set_aside_old_state(&counters_path),
            Ok(None) => {}
        }
        let shelves_path = self.shelves_path();
        match read_sealed(
            &shelves_path,
            &self.identity,
            &shelves_label(&self.owner),
            MAX_SHELVES_FILE_LIMIT,
        ) {
            Ok(Some(plain)) => {
                let parsed = serde_json::from_slice::<ShelvesFile>(&plain)
                    .ok()
                    .filter(|file| {
                        file.version == PAGE_SHELVES_VERSION
                            && file.owner == self.owner
                            && file.contacts.len() <= MAX_SHELVES
                            && file.asks.len() <= MAX_OPEN_ASKS
                            && file.ahead_tries.len() <= MAX_SHELVES
                            && file.ahead_asks.len() <= MAX_SHELVES
                    });
                match parsed {
                    Some(file) => {
                        for row in file.contacts {
                            if inner.shelves.contains_key(&row.contact)
                                || row.pages.len() > MAX_SHELF_PAGES
                            {
                                continue;
                            }
                            let mut headers = Vec::with_capacity(row.pages.len());
                            let mut labels = BTreeSet::new();
                            let mut ok = true;
                            for text in &row.pages {
                                let Some(bytes) = decode_base64_strict(text) else {
                                    ok = false;
                                    break;
                                };
                                let Ok(header) = PageHeader::decode_verified(&bytes) else {
                                    ok = false;
                                    break;
                                };
                                if header.page_key != row.page_key
                                    || !labels.insert(header.label.clone())
                                {
                                    ok = false;
                                    break;
                                }
                                headers.push(header);
                            }
                            if !ok || (row.version == 0 && !headers.is_empty()) {
                                continue;
                            }
                            inner.shelves.insert(
                                row.contact,
                                ShelfEntry {
                                    page_key: row.page_key,
                                    version: row.version,
                                    heard_ms: row.heard_ms,
                                    headers,
                                },
                            );
                        }
                        for row in file.asks {
                            if inner.asks.contains_key(&row.contact)
                                || !matches!(row.sent.as_str(), "nearby" | "internet" | "waiting")
                                || row.problem.as_deref().is_some_and(|problem| {
                                    !matches!(
                                        problem,
                                        "space_full" | "future" | "damaged" | "not_published"
                                    )
                                })
                            {
                                continue;
                            }
                            inner.asks.insert(
                                row.contact,
                                OpenAsk {
                                    label: row.label,
                                    asked_ms: row.asked_ms,
                                    have: row.have,
                                    sent: row.sent,
                                    sends: row.sends,
                                    last_sent_ms: row.last_sent_ms,
                                    problem: row.problem,
                                    last_list_ms: row.last_list_ms,
                                    ahead: row.ahead,
                                    answered: row.answered,
                                    ahead_version: row.ahead_version,
                                },
                            );
                        }
                        inner.ahead_last_internet_ms = file.ahead_last_internet_ms;
                        for row in file.ahead_tries {
                            if inner.ahead_tries.contains_key(&row.contact)
                                || row.tries.len() > MAX_SHELF_PAGES
                            {
                                continue;
                            }
                            let mut map = BTreeMap::new();
                            for try_row in row.tries {
                                if try_row.tries > AHEAD_TRIES_MAX
                                    || map.contains_key(&try_row.label)
                                {
                                    continue;
                                }
                                map.insert(
                                    try_row.label,
                                    AheadTry {
                                        version: try_row.version,
                                        tries: try_row.tries,
                                        last_ms: try_row.last_ms,
                                    },
                                );
                            }
                            if !map.is_empty() {
                                inner.ahead_tries.insert(row.contact, map);
                            }
                        }
                        for row in file.ahead_asks {
                            if inner.ahead_ask_times.contains_key(&row.contact)
                                || row.times.len() > AHEAD_ASKS_PER_HOUR
                            {
                                continue;
                            }
                            let mut times = row.times;
                            times.sort_unstable();
                            if !times.is_empty() {
                                inner.ahead_ask_times.insert(row.contact, times);
                            }
                        }
                    }
                    None => storage::set_aside_old_state(&shelves_path),
                }
            }
            Err(_) => storage::set_aside_old_state(&shelves_path),
            Ok(None) => {}
        }
        let mut moved_aside = false;
        if let Some(plain) = match read_sealed(
            &self.index_path(),
            &self.identity,
            &index_label(&self.owner),
            PAGE_INDEX_FILE_LIMIT,
        ) {
            Ok(value) => value,
            Err(_) => {
                storage::set_aside_old_state(&self.index_path());
                moved_aside = true;
                None
            }
        } {
            match serde_json::from_slice::<IndexFile>(&plain) {
                Ok(file) if file.version == PAGE_INDEX_VERSION && file.owner == self.owner => {
                    inner.shelf_version = file.shelf_version;
                    for row in file.pages {
                        let Some(bytes) = decode_base64_strict(&row.header) else {
                            continue;
                        };
                        let Ok(header) = PageHeader::decode_verified(&bytes) else {
                            continue;
                        };
                        if header.page_key != row.page_key
                            || header.label != row.label
                            || header.page_version != row.version
                            || header.gone != row.gone
                        {
                            continue;
                        }
                        if inner.pages.contains_key(&(row.page_key, row.label.clone())) {
                            continue;
                        }
                        let claim = inner.claim_state(&row.page_key);
                        inner.pages.insert(
                            (row.page_key, row.label),
                            PageEntry {
                                header,
                                sender: row.sender,
                                conflict: row.conflict,
                                claim,
                                shared: row.shared,
                                visit: row.visit,
                                ahead: row.ahead && row.visit,
                            },
                        );
                    }
                }
                _ => {
                    storage::set_aside_old_state(&self.index_path());
                    moved_aside = true;
                }
            }
        }
        // Blocked authors never keep pages on this phone. A crash between the block file and
        // the index is repaired here.
        let blocked_keys: Vec<(PageKey, PageLabel)> = inner
            .pages
            .keys()
            .filter(|(key, _)| inner.blocks.contains(key))
            .cloned()
            .collect();
        if !blocked_keys.is_empty() {
            for key_label in &blocked_keys {
                inner.pages.remove(key_label);
            }
            let _ = self.save_index(&inner);
            for (key, label) in blocked_keys {
                self.remove_html_files_for(&key, &label, None);
            }
        }
        // Gone notices never keep HTML; orphan HTML from an interrupted save is removed.
        if !moved_aside {
            let live: BTreeSet<String> = inner
                .pages
                .iter()
                .filter(|(_, entry)| !entry.header.gone)
                .map(|((key, label), entry)| {
                    self.html_path(key, label, entry.header.page_version)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            if let Ok(entries) = fs::read_dir(&self.pages_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.ends_with(".html") || live.contains(&name) {
                        continue;
                    }
                    let path = entry.path();
                    if let Ok(meta) = fs::symlink_metadata(&path)
                        && meta.is_file()
                        && !meta.file_type().is_symlink()
                    {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn page_key(&self) -> Option<PageKey> {
        let inner = self.inner.lock().unwrap();
        inner.key.as_ref().map(PageKey::from_signing_key)
    }

    /// A claim that the stored page key belongs to `identity`, signed with that key.
    /// `None` when no page key exists yet (never creates one) or the key is blocked here.
    pub(crate) fn own_claim(&self, identity: NodeId) -> Option<PageClaim> {
        let inner = self.inner.lock().unwrap();
        let key = inner.key.as_ref()?;
        let page_key = PageKey::from_signing_key(key);
        if inner.blocks.contains(&page_key) {
            return None;
        }
        Some(PageClaim::sign(key, identity))
    }

    /// The claim and the current `shelf` list, built under one lock so the version and the
    /// headers that go with it agree. `None` when no page key exists or it is blocked here.
    pub(crate) fn own_claim_and_shelf(
        &self,
        identity: NodeId,
        now_ms: u64,
    ) -> Option<(PageClaim, PageShelf)> {
        let inner = self.inner.lock().unwrap();
        let key = inner.key.as_ref()?;
        let page_key = PageKey::from_signing_key(key);
        if inner.blocks.contains(&page_key) {
            return None;
        }
        let claim = PageClaim::sign(key, identity);
        let headers = inner.shelf_headers(now_ms);
        let shelf = PageShelf::from_headers(inner.shelf_version, &headers);
        Some((claim, shelf))
    }

    /// The claim, list and (when asked for) a live page newer than `have` for one ask. A
    /// phone without a page key makes one and answers with an empty list.
    pub(crate) fn own_ask_answer(
        &self,
        identity: NodeId,
        label: Option<&PageLabel>,
        have: u64,
        now_ms: u64,
    ) -> Result<AskAnswer, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let key = self.ensure_key(&mut inner)?;
        if inner.blocks.contains(&key) {
            return Err(PageStoreError::Blocked);
        }
        let claim = PageClaim::sign(inner.key.as_ref().ok_or(PageStoreError::Storage)?, identity);
        let headers = inner.shelf_headers(now_ms);
        let shelf = PageShelf::from_headers(inner.shelf_version, &headers);
        let page_header = label.and_then(|label| {
            headers
                .iter()
                .find(|header| header.label == *label && !header.gone && header.page_version > have)
                .cloned()
        });
        drop(inner);
        let page = match page_header {
            Some(header) => {
                let html = self.read_html(&key, &header.label, &header)?;
                Some((header, html))
            }
            None => None,
        };
        Ok(AskAnswer { claim, shelf, page })
    }

    /// Whether this phone ever made (or was given) any own page; a key created only to
    /// answer an empty-list ask does not make claims go out on their own.
    pub(crate) fn has_own_page(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.pages.keys().any(|(key, _)| inner.owns_key(key))
    }

    pub(crate) fn shelf_version(&self) -> u64 {
        self.inner.lock().unwrap().shelf_version
    }

    pub(crate) fn stored_shelf_version(&self, contact: NodeId) -> Option<u64> {
        self.inner
            .lock()
            .unwrap()
            .shelves
            .get(&contact)
            .map(|entry| entry.version)
    }

    /// The page key, creating and saving `page.key` (0600, atomic, never overwritten) if there
    /// is none yet. Called on the first publish, and when a claim has to be sent.
    pub(crate) fn ensure_page_key(&self) -> Result<PageKey, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        self.ensure_key(&mut inner)
    }

    fn ensure_key(&self, inner: &mut Inner) -> Result<PageKey, PageStoreError> {
        if let Some(key) = &inner.key {
            return Ok(PageKey::from_signing_key(key));
        }
        if inner.key_damaged {
            return Err(PageStoreError::KeyDamaged);
        }
        let key = pathweft_core::SigningKey::generate().map_err(|_| PageStoreError::Storage)?;
        let file = KeyFile {
            version: FILE_VERSION,
            seed: hex::encode(key.seed_bytes()),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?);
        match create_private_new(&self.key_path(), &bytes, KEY_FILE_LIMIT) {
            Ok(true) => {}
            Ok(false) => {
                // Another writer created it first: use the existing key, never overwrite.
                let existing = match read_page_key(&self.key_path()) {
                    Ok(key) => key,
                    Err(_) => {
                        inner.key_damaged = true;
                        return Err(PageStoreError::KeyDamaged);
                    }
                };
                let key = existing.ok_or(PageStoreError::Storage)?;
                let page_key = PageKey::from_signing_key(&key);
                inner.key = Some(key);
                return Ok(page_key);
            }
            Err(_) => return Err(PageStoreError::Storage),
        }
        let page_key = PageKey::from_signing_key(&key);
        inner.key = Some(key);
        Ok(page_key)
    }

    pub(crate) fn revision(&self) -> u64 {
        self.inner.lock().unwrap().revision
    }

    fn save_index(&self, inner: &Inner) -> Result<(), PageStoreError> {
        let file = IndexFile {
            version: PAGE_INDEX_VERSION,
            owner: self.owner,
            pages: inner
                .pages
                .iter()
                .map(|((key, label), entry)| PageFile::from_entry(key, label, entry))
                .collect(),
            shelf_version: inner.shelf_version,
        };
        let plain = serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?;
        if plain.len() > MAX_PAGE_INDEX_BYTES {
            return Err(PageStoreError::SpaceFull);
        }
        let sealed = self
            .identity
            .seal_at_rest(&index_label(&self.owner), &plain)
            .map_err(|_| PageStoreError::Storage)?;
        storage::write_private_state(
            &self.index_path(),
            self.owner,
            &sealed,
            PAGE_INDEX_FILE_LIMIT,
        )
        .map_err(|_| PageStoreError::Storage)
    }

    fn save_counters(&self, inner: &Inner) -> Result<(), PageStoreError> {
        let file = CountersFile {
            version: PAGE_COUNTERS_VERSION,
            owner: self.owner,
            counters: inner
                .counters
                .iter()
                .map(|((key, label), counter)| CounterFile {
                    page_key: *key,
                    label: label.clone(),
                    version: counter.version,
                    publish_ms: counter.publish_ms,
                })
                .collect(),
        };
        let plain = serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?;
        if plain.len() > MAX_PAGE_COUNTERS_BYTES {
            return Err(PageStoreError::SpaceFull);
        }
        let sealed = self
            .identity
            .seal_at_rest(&counters_label(&self.owner), &plain)
            .map_err(|_| PageStoreError::Storage)?;
        storage::write_private_state(
            &self.counters_path(),
            self.owner,
            &sealed,
            PAGE_COUNTERS_FILE_LIMIT,
        )
        .map_err(|_| PageStoreError::Storage)
    }

    fn shelves_file(owner: NodeId, inner: &Inner) -> ShelvesFile {
        ShelvesFile {
            version: PAGE_SHELVES_VERSION,
            owner,
            contacts: inner
                .shelves
                .iter()
                .map(|(contact, entry)| ShelfContactFile {
                    contact: *contact,
                    page_key: entry.page_key,
                    version: entry.version,
                    heard_ms: entry.heard_ms,
                    pages: entry
                        .headers
                        .iter()
                        .map(|header| BASE64.encode(header.bytes()))
                        .collect(),
                })
                .collect(),
            asks: inner
                .asks
                .iter()
                .map(|(contact, ask)| AskContactFile {
                    contact: *contact,
                    label: ask.label.clone(),
                    asked_ms: ask.asked_ms,
                    have: ask.have,
                    sent: ask.sent.clone(),
                    sends: ask.sends,
                    last_sent_ms: ask.last_sent_ms,
                    problem: ask.problem.clone(),
                    last_list_ms: ask.last_list_ms,
                    ahead: ask.ahead,
                    answered: ask.answered,
                    ahead_version: ask.ahead_version,
                })
                .collect(),
            ahead_tries: inner
                .ahead_tries
                .iter()
                .filter(|(contact, _)| inner.shelves.contains_key(contact))
                .map(|(contact, tries)| AheadTriesFile {
                    contact: *contact,
                    tries: tries
                        .iter()
                        .map(|(label, entry)| AheadTryFile {
                            label: label.clone(),
                            version: entry.version,
                            tries: entry.tries,
                            last_ms: entry.last_ms,
                        })
                        .collect(),
                })
                .filter(|row| !row.tries.is_empty())
                .collect(),
            ahead_asks: inner
                .ahead_ask_times
                .iter()
                .filter(|(contact, _)| inner.shelves.contains_key(contact))
                .map(|(contact, times)| AheadAsksFile {
                    contact: *contact,
                    times: times.clone(),
                })
                .filter(|row| !row.times.is_empty())
                .collect(),
            ahead_last_internet_ms: inner.ahead_last_internet_ms,
        }
    }

    /// Drop ahead tries that no longer match a live page on the contact's list.
    fn prune_ahead_tries(inner: &mut Inner) {
        let shelves = &inner.shelves;
        inner.ahead_tries.retain(|contact, tries| {
            let Some(shelf) = shelves.get(contact) else {
                return false;
            };
            tries.retain(|label, entry| {
                shelf.headers.iter().any(|header| {
                    !header.gone && header.label == *label && header.page_version == entry.version
                })
            });
            !tries.is_empty()
        });
        inner
            .ahead_ask_times
            .retain(|contact, _| shelves.contains_key(contact));
    }

    /// Keep at most 1,024 contacts and 1 MiB of lists (the oldest `heard_ms` goes first) and at
    /// most 32 open asks (the oldest `asked_ms` goes first).
    fn fit_shelves(&self, inner: &mut Inner) {
        Self::prune_ahead_tries(inner);
        while inner.asks.len() > MAX_OPEN_ASKS {
            let Some(victim) = inner
                .asks
                .iter()
                .min_by(|(ca, a), (cb, b)| {
                    a.asked_ms
                        .cmp(&b.asked_ms)
                        .then_with(|| ca.as_bytes().cmp(cb.as_bytes()))
                })
                .map(|(contact, _)| *contact)
            else {
                break;
            };
            inner.asks.remove(&victim);
        }
        loop {
            let file = Self::shelves_file(self.owner, inner);
            let len = serde_json::to_vec(&file)
                .map(|v| v.len())
                .unwrap_or(usize::MAX);
            if inner.shelves.len() <= MAX_SHELVES
                && inner.asks.len() <= MAX_OPEN_ASKS
                && len <= MAX_SHELVES_BYTES
            {
                return;
            }
            if inner.shelves.len() > MAX_SHELVES
                || (len > MAX_SHELVES_BYTES && !inner.shelves.is_empty())
            {
                let Some(victim) = inner
                    .shelves
                    .iter()
                    .min_by(|(ca, a), (cb, b)| {
                        a.heard_ms
                            .cmp(&b.heard_ms)
                            .then_with(|| ca.as_bytes().cmp(cb.as_bytes()))
                    })
                    .map(|(contact, _)| *contact)
                else {
                    return;
                };
                inner.shelves.remove(&victim);
                inner.ahead_tries.remove(&victim);
            } else if inner.asks.len() > MAX_OPEN_ASKS
                || (len > MAX_SHELVES_BYTES && !inner.asks.is_empty())
            {
                let Some(victim) = inner
                    .asks
                    .iter()
                    .min_by(|(ca, a), (cb, b)| {
                        a.asked_ms
                            .cmp(&b.asked_ms)
                            .then_with(|| ca.as_bytes().cmp(cb.as_bytes()))
                    })
                    .map(|(contact, _)| *contact)
                else {
                    return;
                };
                inner.asks.remove(&victim);
            } else {
                return;
            }
        }
    }

    fn save_shelves(&self, inner: &mut Inner) -> Result<(), PageStoreError> {
        self.fit_shelves(inner);
        let file = Self::shelves_file(self.owner, inner);
        let plain = serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?;
        if plain.len() > MAX_SHELVES_BYTES {
            return Err(PageStoreError::SpaceFull);
        }
        let sealed = self
            .identity
            .seal_at_rest(&shelves_label(&self.owner), &plain)
            .map_err(|_| PageStoreError::Storage)?;
        storage::write_private_state(
            &self.shelves_path(),
            self.owner,
            &sealed,
            MAX_SHELVES_FILE_LIMIT,
        )
        .map_err(|_| PageStoreError::Storage)
    }

    fn save_claims(&self, inner: &Inner) -> Result<(), PageStoreError> {
        let file = ClaimsFile {
            version: PAGE_CLAIMS_VERSION,
            owner: self.owner,
            claims: inner.claims.clone(),
            conflicts: inner.claim_conflicts.clone(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?;
        if bytes.len() > MAX_PAGE_CLAIMS_BYTES {
            return Err(PageStoreError::SpaceFull);
        }
        storage::write_private_state(
            &self.claims_path(),
            self.owner,
            &bytes,
            MAX_PAGE_CLAIMS_BYTES,
        )
        .map_err(|_| PageStoreError::Storage)
    }

    fn save_blocks(&self, inner: &Inner) -> Result<(), PageStoreError> {
        let file = BlocksFile {
            version: PAGE_BLOCKS_VERSION,
            owner: self.owner,
            blocked: inner.blocks.iter().copied().collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|_| PageStoreError::Storage)?;
        if bytes.len() > MAX_PAGE_BLOCKS_BYTES {
            return Err(PageStoreError::SpaceFull);
        }
        storage::write_private_state(
            &self.blocks_path(),
            self.owner,
            &bytes,
            MAX_PAGE_BLOCKS_BYTES,
        )
        .map_err(|_| PageStoreError::Storage)
    }

    /// Reserve and durably save the next version and publish time before signing.
    fn reserve_counter(
        &self,
        inner: &mut Inner,
        key: PageKey,
        label: &PageLabel,
        now_ms: u64,
    ) -> Result<(u64, u64), PageStoreError> {
        let slot = (key, label.clone());
        let previous = inner.counters.get(&slot).copied();
        let highest = inner.highest_stored(&key);
        let (last_version, last_publish) = previous
            .map(|counter| (counter.version, counter.publish_ms))
            .unwrap_or((0, 0));
        let last_version = last_version.max(highest.0);
        let last_publish = last_publish.max(highest.1);
        let (version, publish_ms) = next_page_version(last_version, last_publish, now_ms);
        if previous.is_none() && inner.counters.len() >= MAX_COUNTER_ROWS {
            return Err(PageStoreError::SpaceFull);
        }
        inner.counters.insert(
            slot.clone(),
            Counter {
                version,
                publish_ms,
            },
        );
        if let Err(error) = self.save_counters(inner) {
            match previous {
                Some(counter) => {
                    inner.counters.insert(slot, counter);
                }
                None => {
                    inner.counters.remove(&slot);
                }
            }
            return Err(error);
        }
        Ok((version, publish_ms))
    }

    /// Publish a live page as the author. Reserves and saves the version before signing; writes
    /// the sealed HTML and the index before deleting the previous version's HTML.
    pub(crate) fn publish(
        &self,
        label: &str,
        title: &str,
        name: &str,
        end_ms: u64,
        html: &[u8],
        now_ms: u64,
    ) -> Result<PublishOutcome, PageStoreError> {
        self.publish_with_share(label, title, name, end_ms, html, now_ms, None)
    }

    /// Publish a live page, optionally marking it for contacts (`share`: absent = keep, a new
    /// page starts unshared). A ninth marked page is refused before anything is saved.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn publish_with_share(
        &self,
        label: &str,
        title: &str,
        name: &str,
        end_ms: u64,
        html: &[u8],
        now_ms: u64,
        share: Option<bool>,
    ) -> Result<PublishOutcome, PageStoreError> {
        validate_label(label)?;
        let label = PageLabel::parse(label)?;
        validate_title(title)?;
        validate_name(name)?;
        if html.is_empty() {
            return Err(PageStoreError::BadRequest);
        }
        if html.len() > MAX_PAGE_HTML_BYTES {
            return Err(PageStoreError::TooLarge);
        }
        let mut inner = self.inner.lock().unwrap();
        let key = self.ensure_key(&mut inner)?;
        if inner.blocks.contains(&key) {
            return Err(PageStoreError::Blocked);
        }
        let slot = (key, label.clone());
        let existing = inner.pages.get(&slot);
        let was_shared = existing.is_some_and(|entry| entry.shared);
        let now_shared = share.unwrap_or(was_shared);
        if now_shared && !was_shared && inner.shared_count() >= MAX_SHELF_PAGES {
            return Err(PageStoreError::ShelfFull);
        }
        let list_changed = now_shared || was_shared;
        let old_shelf_version = inner.shelf_version;
        let old_size = existing.map(Inner::entry_bytes).unwrap_or(0);
        let old_header = existing.map(|entry| entry.header.clone());
        let had_existing = existing.is_some();
        let own_size = html.len() as u64;
        let over_own_space = |inner: &Inner| {
            (!had_existing && inner.pages.len() >= MAX_PAGES)
                || inner
                    .used_bytes()
                    .saturating_sub(old_size)
                    .saturating_add(own_size)
                    > MAX_PAGE_BYTES
        };
        let mut evicted: Vec<((PageKey, PageLabel), PageEntry)> = Vec::new();
        while over_own_space(&inner) {
            let Some(candidate) = inner.eviction_order(now_ms, Some(&slot)).into_iter().next()
            else {
                break;
            };
            if let Some(entry) = inner.pages.remove(&candidate) {
                evicted.push((candidate, entry));
            } else {
                break;
            }
        }
        if over_own_space(&inner) {
            restore_evicted(&mut inner, evicted);
            return Err(PageStoreError::SpaceFull);
        }
        // End time is checked against the publish time this version will get.
        let counter = inner.counters.get(&slot).copied();
        let highest = inner.highest_stored(&key);
        let last_version = counter.map(|c| c.version).unwrap_or(0).max(highest.0);
        let last_publish = counter.map(|c| c.publish_ms).unwrap_or(0).max(highest.1);
        let (candidate_version, candidate_publish) =
            next_page_version(last_version, last_publish, now_ms);
        if end_ms != 0 && end_ms <= candidate_publish {
            return Err(PageStoreError::BadHeader);
        }
        let (version, publish_ms) = match self.reserve_counter(&mut inner, key, &label, now_ms) {
            Ok(value) => value,
            Err(error) => {
                restore_evicted(&mut inner, evicted);
                return Err(error);
            }
        };
        debug_assert_eq!(
            (version, publish_ms),
            (candidate_version, candidate_publish)
        );
        let sha = page_content_hash(html);
        let header = match PageHeader::sign(
            inner.key.as_ref().ok_or(PageStoreError::Storage)?,
            &label,
            version,
            publish_ms,
            end_ms,
            false,
            title,
            name,
            html.len() as u32,
            sha,
        ) {
            Ok(header) => header,
            Err(error) => {
                restore_evicted(&mut inner, evicted);
                return Err(error.into());
            }
        };
        let new_path = self.html_path(&key, &label, version);
        if self.write_html(&new_path, &key, &label, html).is_err() {
            restore_evicted(&mut inner, evicted);
            return Err(PageStoreError::Storage);
        }
        let claim = inner.claim_state(&key);
        if list_changed {
            inner.shelf_version = next_shelf_version(old_shelf_version, now_ms);
        }
        let previous_entry = inner.pages.insert(
            slot.clone(),
            PageEntry {
                header: header.clone(),
                sender: None,
                conflict: false,
                claim,
                shared: now_shared,
                visit: false,
                ahead: false,
            },
        );
        if let Err(error) = self.save_index(&inner) {
            inner.shelf_version = old_shelf_version;
            match previous_entry {
                Some(entry) => {
                    inner.pages.insert(slot, entry);
                }
                None => {
                    inner.pages.remove(&slot);
                }
            }
            restore_evicted(&mut inner, evicted);
            let _ = fs::remove_file(&new_path);
            return Err(error);
        }
        for ((key, label), _) in &evicted {
            self.remove_html_files_for(key, label, None);
        }
        inner.bump();
        let revision = inner.revision;
        if let Some(old) = old_header
            && old.page_version != version
        {
            let old_path = self.html_path(&key, &label, old.page_version);
            let _ = fs::remove_file(&old_path);
        }
        Ok(PublishOutcome {
            header,
            revision,
            already_gone: false,
            shared: now_shared,
            list_changed,
        })
    }

    /// Take down an own page: a higher-version gone header, HTML deleted, notice kept. The
    /// `shared` mark stays; a marked page's list version rises so visitors get the notice.
    pub(crate) fn take_down(
        &self,
        label: &str,
        now_ms: u64,
    ) -> Result<PublishOutcome, PageStoreError> {
        validate_label(label)?;
        let label = PageLabel::parse(label)?;
        let mut inner = self.inner.lock().unwrap();
        if inner.key_damaged {
            return Err(PageStoreError::KeyDamaged);
        }
        let key = inner
            .key
            .as_ref()
            .map(PageKey::from_signing_key)
            .ok_or(PageStoreError::NotFound)?;
        let slot = (key, label.clone());
        let existing = inner.pages.get(&slot).ok_or(PageStoreError::NotFound)?;
        if !inner.owns_key(&key) {
            return Err(PageStoreError::NotOwn);
        }
        if existing.header.gone {
            let header = existing.header.clone();
            let shared = existing.shared;
            let revision = inner.revision;
            return Ok(PublishOutcome {
                header,
                revision,
                already_gone: true,
                shared,
                list_changed: false,
            });
        }
        let title = existing.header.title.clone();
        let name = existing.header.name.clone();
        let old_version = existing.header.page_version;
        let shared = existing.shared;
        let old_shelf_version = inner.shelf_version;
        let (version, publish_ms) = self.reserve_counter(&mut inner, key, &label, now_ms)?;
        let header = PageHeader::sign(
            inner.key.as_ref().ok_or(PageStoreError::Storage)?,
            &label,
            version,
            publish_ms,
            0,
            true,
            &title,
            &name,
            0,
            [0; 32],
        )?;
        let claim = inner.claim_state(&key);
        if shared {
            inner.shelf_version = next_shelf_version(old_shelf_version, now_ms);
        }
        let previous = inner.pages.insert(
            slot.clone(),
            PageEntry {
                header: header.clone(),
                sender: None,
                conflict: false,
                claim,
                shared,
                visit: false,
                ahead: false,
            },
        );
        if let Err(error) = self.save_index(&inner) {
            inner.shelf_version = old_shelf_version;
            if let Some(entry) = previous {
                inner.pages.insert(slot, entry);
            }
            return Err(error);
        }
        let _ = fs::remove_file(self.html_path(&key, &label, version));
        if old_version != version {
            let _ = fs::remove_file(self.html_path(&key, &label, old_version));
        }
        inner.bump();
        let revision = inner.revision;
        Ok(PublishOutcome {
            header,
            revision,
            already_gone: false,
            shared,
            list_changed: shared,
        })
    }

    /// Mark or unmark an own live page for contacts (`page_share`). A ninth marked page is
    /// refused `page_shelf_full` and nothing is saved.
    pub(crate) fn set_shared(
        &self,
        label: &str,
        on: bool,
        now_ms: u64,
    ) -> Result<ShareOutcome, PageStoreError> {
        validate_label(label)?;
        let label = PageLabel::parse(label)?;
        let mut inner = self.inner.lock().unwrap();
        let key = inner
            .key
            .as_ref()
            .map(PageKey::from_signing_key)
            .ok_or(PageStoreError::NotFound)?;
        let slot = (key, label);
        let existing = inner.pages.get(&slot).ok_or(PageStoreError::NotFound)?;
        if !inner.owns_key(&key) {
            return Err(PageStoreError::NotOwn);
        }
        if existing.header.gone {
            return Err(PageStoreError::Gone);
        }
        if existing.shared == on {
            return Ok(ShareOutcome {
                page_key: Some(key),
                shared: on,
                revision: inner.revision,
                list_changed: false,
            });
        }
        if on && inner.shared_count() >= MAX_SHELF_PAGES {
            return Err(PageStoreError::ShelfFull);
        }
        let old_shelf_version = inner.shelf_version;
        inner.pages.get_mut(&slot).unwrap().shared = on;
        inner.shelf_version = next_shelf_version(old_shelf_version, now_ms);
        if let Err(error) = self.save_index(&inner) {
            inner.pages.get_mut(&slot).unwrap().shared = !on;
            inner.shelf_version = old_shelf_version;
            return Err(error);
        }
        inner.bump();
        Ok(ShareOutcome {
            page_key: Some(key),
            shared: on,
            revision: inner.revision,
            list_changed: true,
        })
    }

    fn write_html(&self, path: &Path, key: &PageKey, label: &PageLabel, html: &[u8]) -> Result<()> {
        let sealed = self
            .identity
            .seal_at_rest(&page_html_label(key, label), html)?;
        storage::write_private_state(path, self.owner, &sealed, PAGE_HTML_SEALED_LIMIT)
    }

    fn read_html(
        &self,
        key: &PageKey,
        label: &PageLabel,
        header: &PageHeader,
    ) -> Result<Vec<u8>, PageStoreError> {
        if header.gone {
            return Err(PageStoreError::Gone);
        }
        let path = self.html_path(key, label, header.page_version);
        let meta = fs::symlink_metadata(&path).map_err(|_| PageStoreError::Storage)?;
        if !meta.is_file()
            || meta.file_type().is_symlink()
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err(PageStoreError::Storage);
        }
        if meta.len() > PAGE_HTML_SEALED_LIMIT as u64 {
            return Err(PageStoreError::Storage);
        }
        let sealed = fs::read(&path).map_err(|_| PageStoreError::Storage)?;
        let html = self
            .identity
            .open_at_rest(&page_html_label(key, label), &sealed)
            .map_err(|_| PageStoreError::Storage)?;
        if html.len() != header.content_len as usize {
            return Err(PageStoreError::Storage);
        }
        let digest: [u8; 32] = Sha256::digest(&html).into();
        if digest != header.content_sha256 {
            return Err(PageStoreError::Storage);
        }
        Ok(html.as_slice().to_vec())
    }

    fn remove_html_files_for(&self, key: &PageKey, label: &PageLabel, keep: Option<u64>) {
        let prefix = format!("{}_{}.", key, label.as_str());
        if let Ok(entries) = fs::read_dir(&self.pages_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(&prefix) || !name.ends_with(".html") {
                    continue;
                }
                if let Some(version) = keep
                    && name == format!("{prefix}{version}.html")
                {
                    continue;
                }
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Store a verified received page (header bytes already parsed and verified by the caller)
    /// under (page key, label): higher replaces lower; same version identical ignored; same
    /// version other bytes keeps first and sets `conflict`; future refused; blocked dropped.
    /// Bounds: 256 pages (240 received), 240 pages and 15 MiB for received pages (the last 16
    /// places and 1 MiB stay for own pages), 64 pages per sender including notices. Received
    /// gone notices older than 90 days are dropped first when space is needed.
    pub(crate) fn store_received(
        &self,
        header: &PageHeader,
        html: &[u8],
        item_hash: &[u8; 32],
        now_ms: u64,
    ) -> Result<ReceivedOutcome, PageStoreError> {
        self.store_received_from(header, html, item_hash, now_ms, self.owner)
    }

    pub(crate) fn store_received_from(
        &self,
        header: &PageHeader,
        html: &[u8],
        item_hash: &[u8; 32],
        now_ms: u64,
        sender: NodeId,
    ) -> Result<ReceivedOutcome, PageStoreError> {
        self.store_received_inner(header, html, item_hash, now_ms, sender, false)
    }

    /// A page that arrived only by a visit: marked `visit`, so it goes when space runs out
    /// (after old notices, oldest publish date first) or when the page leaves the author's list.
    pub(crate) fn store_received_visit(
        &self,
        header: &PageHeader,
        html: &[u8],
        item_hash: &[u8; 32],
        now_ms: u64,
        sender: NodeId,
    ) -> Result<ReceivedOutcome, PageStoreError> {
        self.store_received_inner(header, html, item_hash, now_ms, sender, true)
    }

    pub(crate) fn is_visit(&self, key: &PageKey, label: &PageLabel) -> bool {
        self.inner
            .lock()
            .unwrap()
            .pages
            .get(&(*key, label.clone()))
            .is_some_and(|entry| entry.visit)
    }

    /// Passing a visited page on removes the `visit` mark.
    pub(crate) fn clear_visit(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let slot = (*key, label.clone());
        let Some(entry) = inner.pages.get_mut(&slot) else {
            return Ok(None);
        };
        if !entry.visit && !entry.ahead {
            return Ok(None);
        }
        let old_visit = entry.visit;
        let old_ahead = entry.ahead;
        entry.visit = false;
        entry.ahead = false;
        if let Err(error) = self.save_index(&inner) {
            let entry = inner.pages.get_mut(&slot).unwrap();
            entry.visit = old_visit;
            entry.ahead = old_ahead;
            return Err(error);
        }
        inner.bump();
        Ok(Some(inner.revision))
    }

    /// Whether the copy of `key`/`label` is still an unopened ahead copy (tests and loader).
    pub(crate) fn is_ahead_copy(&self, key: &PageKey, label: &PageLabel) -> bool {
        self.inner
            .lock()
            .unwrap()
            .pages
            .get(&(*key, label.clone()))
            .is_some_and(|entry| entry.ahead)
    }

    fn store_received_inner(
        &self,
        header: &PageHeader,
        html: &[u8],
        item_hash: &[u8; 32],
        now_ms: u64,
        sender: NodeId,
        visit: bool,
    ) -> Result<ReceivedOutcome, PageStoreError> {
        header.check_item(html, item_hash)?;
        check_page_not_future(header.page_version, header.publish_ms, now_ms)?;
        let key = header.page_key;
        let label = header.label.clone();
        let mut inner = self.inner.lock().unwrap();
        if inner.blocks.contains(&key) {
            return Err(PageStoreError::Blocked);
        }
        let slot = (key, label.clone());
        let received_size = if header.gone {
            0
        } else {
            u64::from(header.content_len)
        };
        if let Some(existing) = inner.pages.get(&slot).cloned() {
            let existing_version = existing.header.page_version;
            if header.page_version < existing_version {
                return Ok(ReceivedOutcome::Older {
                    header: existing.header.clone(),
                });
            }
            if header.page_version == existing_version {
                if header.bytes() == existing.header.bytes() {
                    let existing_header = existing.header.clone();
                    // Getting a visit-marked copy in a chat removes the visit mark.
                    if existing.visit && !visit {
                        let entry = inner.pages.get_mut(&slot).unwrap();
                        entry.visit = false;
                        entry.ahead = false;
                        if let Err(error) = self.save_index(&inner) {
                            let entry = inner.pages.get_mut(&slot).unwrap();
                            entry.visit = true;
                            entry.ahead = existing.ahead;
                            return Err(error);
                        }
                        inner.bump();
                    }
                    return Ok(ReceivedOutcome::Identical {
                        header: existing_header,
                    });
                }
                // Same version, other bytes: keep the first and mark the conflict.
                let existing_header = existing.header.clone();
                let mut changed = false;
                if existing.visit && !visit {
                    let entry = inner.pages.get_mut(&slot).unwrap();
                    entry.visit = false;
                    entry.ahead = false;
                    changed = true;
                }
                if !existing.conflict {
                    inner.pages.get_mut(&slot).unwrap().conflict = true;
                    changed = true;
                }
                if changed {
                    if let Err(error) = self.save_index(&inner) {
                        if let Some(entry) = inner.pages.get_mut(&slot) {
                            entry.visit = existing.visit;
                            entry.ahead = existing.ahead;
                            entry.conflict = existing.conflict;
                        }
                        return Err(error);
                    }
                    inner.bump();
                }
                return Ok(ReceivedOutcome::Conflict {
                    header: existing_header,
                    revision: inner.revision,
                });
            }
        }
        let old_entry = inner.pages.get(&slot).cloned();
        let old_version = old_entry.as_ref().map(|entry| entry.header.page_version);
        let ahead_ask = visit
            && inner
                .asks
                .get(&sender)
                .is_some_and(|ask| ask.ahead && ask.label.as_ref() == Some(&label));
        let new_visit = visit && old_entry.as_ref().is_none_or(|entry| entry.visit);
        let new_ahead =
            new_visit && ahead_ask && old_entry.as_ref().is_none_or(|entry| entry.ahead);
        // Ahead copies never push anything out: without room the copy is refused, the half
        // for received pages stays intact, and old notices, chat and visit copies stay.
        if (ahead_ask
            && inner.received_over_limit(old_entry.as_ref(), received_size, sender, header.gone))
            || (new_ahead && inner.ahead_half_over(&slot, received_size))
        {
            return Err(PageStoreError::SpaceFull);
        }
        let mut evicted: Vec<((PageKey, PageLabel), PageEntry)> = Vec::new();
        if inner.received_over_limit(old_entry.as_ref(), received_size, sender, header.gone) {
            for candidate in inner.eviction_order(now_ms, Some(&slot)) {
                if !inner.received_over_limit(
                    old_entry.as_ref(),
                    received_size,
                    sender,
                    header.gone,
                ) {
                    break;
                }
                if let Some(entry) = inner.pages.remove(&candidate) {
                    evicted.push((candidate, entry));
                }
            }
        }
        if inner.received_over_limit(old_entry.as_ref(), received_size, sender, header.gone) {
            restore_evicted(&mut inner, evicted);
            return Err(PageStoreError::SpaceFull);
        }
        let new_path = self.html_path(&key, &label, header.page_version);
        if !header.gone && self.write_html(&new_path, &key, &label, html).is_err() {
            restore_evicted(&mut inner, evicted);
            return Err(PageStoreError::Storage);
        }
        let claim = inner.claim_state(&key);
        let previous = inner.pages.insert(
            slot.clone(),
            PageEntry {
                header: header.clone(),
                sender: Some(sender),
                conflict: false,
                claim,
                shared: false,
                visit: new_visit,
                ahead: new_ahead,
            },
        );
        if let Err(error) = self.save_index(&inner) {
            match previous {
                Some(entry) => {
                    inner.pages.insert(slot, entry);
                }
                None => {
                    inner.pages.remove(&slot);
                }
            }
            restore_evicted(&mut inner, evicted);
            let _ = fs::remove_file(&new_path);
            return Err(error);
        }
        if let Some(old_version) = old_version
            && old_version != header.page_version
        {
            let _ = fs::remove_file(self.html_path(&key, &label, old_version));
        }
        if header.gone {
            let _ = fs::remove_file(&new_path);
        }
        for ((key, label), _) in &evicted {
            self.remove_html_files_for(key, label, None);
        }
        inner.bump();
        let revision = inner.revision;
        Ok(ReceivedOutcome::Stored {
            header: header.clone(),
            revision,
        })
    }

    /// Capacity and block check for an incoming offer before any row, key or file is made.
    pub(crate) fn offer_check(
        &self,
        meta: &PageMeta,
        total_len: u32,
        sender: NodeId,
        now_ms: u64,
    ) -> PageOfferCheck {
        let inner = self.inner.lock().unwrap();
        if inner.blocks.contains(&meta.page_key) {
            return PageOfferCheck::Blocked;
        }
        let slot = (meta.page_key, meta.label.clone());
        let existing = inner.pages.get(&slot);
        let size = if meta.gone {
            0
        } else {
            u64::from(total_len.saturating_sub(meta.header_len))
        };
        if !inner.received_over_limit(existing, size, sender, meta.gone) {
            return PageOfferCheck::Ok;
        }
        // Check whether dropping all evictable old notices and visit copies would make room.
        let candidates = inner.eviction_order(now_ms, Some(&slot));
        let old_size = existing.map(Inner::entry_bytes).unwrap_or(0);
        let old_received = existing.is_some_and(|entry| entry.sender.is_some());
        let old_same_sender = existing.is_some_and(|entry| entry.sender == Some(sender));
        let mut evicted_bytes = 0u64;
        let mut sender_evicted = 0usize;
        for candidate in &candidates {
            if let Some(entry) = inner.pages.get(candidate) {
                evicted_bytes += Inner::entry_bytes(entry);
                if entry.sender == Some(sender) {
                    sender_evicted += 1;
                }
            }
        }
        let total_pages =
            inner.pages.len() - candidates.len() - usize::from(existing.is_some()) + 1;
        let total_bytes = inner.used_bytes() - old_size - evicted_bytes + size;
        let received_pages =
            inner.received_pages() - candidates.len() - usize::from(old_received) + 1;
        let received_bytes =
            inner.received_bytes() - evicted_bytes - if old_received { old_size } else { 0 } + size;
        let sender_pages =
            inner.sender_pages(sender) - sender_evicted - usize::from(old_same_sender) + 1;
        if total_pages <= MAX_PAGES
            && total_bytes <= MAX_PAGE_BYTES
            && received_pages <= MAX_RECEIVED_PAGES
            && received_bytes <= MAX_RECEIVED_BYTES
            && sender_pages <= MAX_PAGES_PER_SENDER
        {
            PageOfferCheck::Ok
        } else {
            PageOfferCheck::Full
        }
    }

    pub(crate) fn existing(&self, key: &PageKey, label: &PageLabel) -> Option<VersionInfo> {
        let inner = self.inner.lock().unwrap();
        inner
            .pages
            .get(&(*key, label.clone()))
            .map(|entry| VersionInfo {
                version: entry.header.page_version,
                gone: entry.header.gone,
                header: entry.header.clone(),
            })
    }

    /// Internal read (checks, reporting, tests): never changes the unopened ahead flag.
    pub(crate) fn read(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<ReadOutcome, PageStoreError> {
        self.read_inner(key, label, false)
    }

    /// A user opening the page (`page_read`): a copy the user opened once counts as an
    /// ordinary visit copy from then on, so only this clears the unopened ahead flag.
    pub(crate) fn read_opened(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<ReadOutcome, PageStoreError> {
        self.read_inner(key, label, true)
    }

    fn read_inner(
        &self,
        key: &PageKey,
        label: &PageLabel,
        opened: bool,
    ) -> Result<ReadOutcome, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let blocked = inner.blocks.contains(key);
        let page = inner
            .pages
            .get(&(*key, label.clone()))
            .map(|entry| entry.view(inner.claim_state(key), inner.owns_key(key)));
        let html = match &page {
            Some(view) if !view.header.gone => Some(self.read_html(key, label, &view.header)?),
            _ => None,
        };
        let mut cleared = false;
        if opened
            && html.is_some()
            && let Some(entry) = inner.pages.get_mut(&(*key, label.clone()))
            && entry.ahead
        {
            entry.ahead = false;
            if let Err(error) = self.save_index(&inner) {
                inner.pages.get_mut(&(*key, label.clone())).unwrap().ahead = true;
                return Err(error);
            }
            cleared = true;
        }
        if cleared {
            inner.bump();
        }
        let revision = inner.revision;
        drop(inner);
        Ok(ReadOutcome {
            blocked,
            page,
            html,
            revision,
        })
    }

    /// The stored header and plain HTML for passing on unchanged. Gone and blocked pages cannot
    /// be passed on.
    pub(crate) fn read_for_send(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<(PageHeader, Vec<u8>), PageStoreError> {
        let inner = self.inner.lock().unwrap();
        if inner.blocks.contains(key) {
            return Err(PageStoreError::Blocked);
        }
        let entry = inner
            .pages
            .get(&(*key, label.clone()))
            .ok_or(PageStoreError::NotFound)?;
        if entry.header.gone {
            return Err(PageStoreError::Gone);
        }
        let html = self.read_html(key, label, &entry.header)?;
        Ok((entry.header.clone(), html))
    }

    pub(crate) fn list(&self, start: usize, limit: usize) -> ListOutcome {
        let inner = self.inner.lock().unwrap();
        let mut pages: Vec<PageView> = inner
            .pages
            .iter()
            .filter(|((key, _), _)| !inner.blocks.contains(key))
            .map(|((key, _), entry)| entry.view(inner.claim_state(key), inner.owns_key(key)))
            .collect();
        pages.sort_by(|a, b| {
            b.header
                .publish_ms
                .cmp(&a.header.publish_ms)
                .then_with(|| b.header.page_version.cmp(&a.header.page_version))
                .then_with(|| {
                    a.header
                        .page_key
                        .to_string()
                        .cmp(&b.header.page_key.to_string())
                })
                .then_with(|| a.header.label.as_str().cmp(b.header.label.as_str()))
        });
        let total = pages.len();
        let pages = pages.into_iter().skip(start).take(limit).collect();
        ListOutcome {
            pages,
            total,
            revision: inner.revision,
        }
    }

    pub(crate) fn delete(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<DeleteOutcome, PageStoreError> {
        self.delete_at(key, label, 0)
    }

    pub(crate) fn delete_at(
        &self,
        key: &PageKey,
        label: &PageLabel,
        now_ms: u64,
    ) -> Result<DeleteOutcome, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let slot = (*key, label.clone());
        let entry = inner
            .pages
            .get(&slot)
            .cloned()
            .ok_or(PageStoreError::NotFound)?;
        let freed = if entry.header.gone {
            0
        } else {
            u64::from(entry.header.content_len)
        };
        let own_shared = entry.shared && inner.owns_key(key);
        let old_shelf_version = inner.shelf_version;
        inner.pages.remove(&slot);
        if own_shared {
            inner.shelf_version = next_shelf_version(old_shelf_version, now_ms);
        }
        if let Err(error) = self.save_index(&inner) {
            inner.pages.insert(slot, entry);
            inner.shelf_version = old_shelf_version;
            return Err(error);
        }
        self.remove_html_files_for(key, label, None);
        inner.bump();
        Ok(DeleteOutcome {
            deleted: 1,
            freed,
            revision: inner.revision,
            list_changed: own_shared,
        })
    }

    /// Block by author (page key only): deletes every page of that key here and later offers
    /// of any label are dropped silently (main thread decision 2).
    pub(crate) fn block(&self, key: PageKey) -> Result<BlockOutcome, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let newly_blocked = inner.blocks.insert(key);
        if newly_blocked && inner.blocks.len() > MAX_PAGE_BLOCKS {
            inner.blocks.remove(&key);
            return Err(PageStoreError::SpaceFull);
        }
        if newly_blocked && let Err(error) = self.save_blocks(&inner) {
            inner.blocks.remove(&key);
            return Err(error);
        }
        let removed: Vec<(PageKey, PageLabel)> = inner
            .pages
            .keys()
            .filter(|(page_key, _)| *page_key == key)
            .cloned()
            .collect();
        let removed_count = removed.len();
        if removed_count > 0 {
            let old_entries: Vec<((PageKey, PageLabel), PageEntry)> = removed
                .iter()
                .filter_map(|slot| inner.pages.remove(slot).map(|entry| (slot.clone(), entry)))
                .collect();
            if let Err(error) = self.save_index(&inner) {
                for (slot, entry) in old_entries {
                    inner.pages.insert(slot, entry);
                }
                return Err(error);
            }
            for (page_key, label) in removed {
                self.remove_html_files_for(&page_key, &label, None);
            }
        }
        // A blocked page key keeps no received list or open ask either.
        let shelf_contacts: Vec<NodeId> = inner
            .shelves
            .iter()
            .filter(|(_, entry)| entry.page_key == key)
            .map(|(contact, _)| *contact)
            .collect();
        let mut ask_contacts: Vec<NodeId> = inner
            .asks
            .keys()
            .filter(|contact| {
                shelf_contacts.contains(contact) || inner.claims.get(&key) == Some(*contact)
            })
            .copied()
            .collect();
        ask_contacts.sort();
        ask_contacts.dedup();
        let shelf_removed = !shelf_contacts.is_empty() || !ask_contacts.is_empty();
        if shelf_removed {
            for contact in &shelf_contacts {
                inner.shelves.remove(contact);
                inner.ahead_tries.remove(contact);
                inner.ahead_ask_times.remove(contact);
            }
            for contact in &ask_contacts {
                inner.asks.remove(contact);
                if !shelf_contacts.contains(contact) {
                    inner.ahead_tries.remove(contact);
                    inner.ahead_ask_times.remove(contact);
                }
            }
            self.save_shelves(&mut inner)?;
        }
        if newly_blocked || removed_count > 0 || shelf_removed {
            inner.bump();
        }
        Ok(BlockOutcome {
            blocked: true,
            revision: inner.revision,
        })
    }

    /// Unblock by author. Does not restore pages; bumping the revision tells the app the
    /// blocked flag changed.
    pub(crate) fn unblock(&self, key: PageKey) -> Result<BlockOutcome, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.blocks.remove(&key) {
            if let Err(error) = self.save_blocks(&inner) {
                inner.blocks.insert(key);
                return Err(error);
            }
            inner.bump();
        }
        Ok(BlockOutcome {
            blocked: false,
            revision: inner.revision,
        })
    }

    pub(crate) fn blocks(&self) -> Vec<PageKey> {
        self.inner.lock().unwrap().blocks.iter().copied().collect()
    }

    pub(crate) fn is_blocked(&self, key: &PageKey) -> bool {
        self.inner.lock().unwrap().blocks.contains(key)
    }

    pub(crate) fn space(&self) -> SpaceOutcome {
        let inner = self.inner.lock().unwrap();
        SpaceOutcome {
            used: inner.used_bytes(),
            limit: MAX_PAGE_BYTES,
            count: inner.pages.len(),
            count_limit: MAX_PAGES,
            html_limit: MAX_PAGE_HTML_BYTES,
            blocks: inner.blocks.len(),
            blocks_limit: MAX_PAGE_BLOCKS,
        }
    }

    /// Record one verified claim from `contact`. First valid claim wins; a second contact is
    /// ignored and marks `conflict`. At most four page keys per contact and a per-contact
    /// attempt rate limit (answer Full or Same, no new outcome). Bound: 1,024 rows and 128 KiB.
    pub(crate) fn record_claim(
        &self,
        claim: &PageClaim,
        contact: NodeId,
    ) -> Result<ClaimOutcome, PageStoreError> {
        if !claim.verify() {
            return Err(PageStoreError::BadSignature);
        }
        let mut inner = self.inner.lock().unwrap();
        let (outcome, _) = self.record_claim_core(&mut inner, claim, contact)?;
        Ok(outcome)
    }

    /// Returns the claim outcome and whether this attempt is past the per-contact rate limit.
    fn record_claim_core(
        &self,
        inner: &mut Inner,
        claim: &PageClaim,
        contact: NodeId,
    ) -> Result<(ClaimOutcome, bool), PageStoreError> {
        let key = claim.page_key;
        let rate_limited = {
            let now = Instant::now();
            let attempts = inner.claim_attempts.entry(contact).or_default();
            while attempts
                .front()
                .is_some_and(|at| now.duration_since(*at) >= CLAIM_RATE_WINDOW)
            {
                attempts.pop_front();
            }
            if attempts.len() >= CLAIM_RATE_MAX {
                true
            } else {
                attempts.push_back(now);
                false
            }
        };
        match inner.claims.get(&key) {
            Some(&existing) if existing == contact => Ok((ClaimOutcome::Same, rate_limited)),
            Some(_) => {
                if inner.claim_conflicts.contains(&key) {
                    return Ok((ClaimOutcome::Same, rate_limited));
                }
                if rate_limited {
                    return Ok((ClaimOutcome::Full, true));
                }
                inner.claim_conflicts.insert(key);
                if let Err(error) = self.save_claims(inner) {
                    inner.claim_conflicts.remove(&key);
                    return Err(error);
                }
                let state = ClaimState::Conflict;
                let slots: Vec<(PageKey, PageLabel)> = inner
                    .pages
                    .keys()
                    .filter(|(page_key, _)| *page_key == key)
                    .cloned()
                    .collect();
                for slot in slots {
                    if let Some(entry) = inner.pages.get_mut(&slot) {
                        entry.claim = state;
                    }
                }
                let _ = self.save_index(inner);
                inner.bump();
                Ok((
                    ClaimOutcome::Conflict {
                        revision: inner.revision,
                    },
                    false,
                ))
            }
            None => {
                if rate_limited {
                    return Ok((ClaimOutcome::Full, true));
                }
                let owned_by_contact = inner
                    .claims
                    .values()
                    .filter(|owner| **owner == contact)
                    .count();
                if owned_by_contact >= MAX_CLAIMS_PER_CONTACT
                    || inner.claims.len() >= MAX_PAGE_CLAIMS
                {
                    return Ok((ClaimOutcome::Full, false));
                }
                inner.claims.insert(key, contact);
                if let Err(error) = self.save_claims(inner) {
                    inner.claims.remove(&key);
                    return Err(error);
                }
                let state = ClaimState::Contact(contact);
                let slots: Vec<(PageKey, PageLabel)> = inner
                    .pages
                    .keys()
                    .filter(|(page_key, _)| *page_key == key)
                    .cloned()
                    .collect();
                for slot in slots {
                    if let Some(entry) = inner.pages.get_mut(&slot) {
                        entry.claim = state;
                    }
                }
                let _ = self.save_index(inner);
                inner.bump();
                Ok((
                    ClaimOutcome::First {
                        revision: inner.revision,
                    },
                    false,
                ))
            }
        }
    }

    /// Record a claim together with its `shelf` list. The claim is checked as before; the
    /// list counts only if the claim is new or known without conflict and every header
    /// verifies, otherwise all of it is dropped. A higher version replaces the stored list
    /// and applies leaves/notices, an equal one only renews `heard_ms`, a lower one is ignored.
    pub(crate) fn record_claim_with_shelf(
        &self,
        claim: &PageClaim,
        shelf: &PageShelf,
        contact: NodeId,
        now_ms: u64,
    ) -> Result<ClaimShelfOutcome, PageStoreError> {
        if !claim.verify() {
            return Err(PageStoreError::BadSignature);
        }
        let mut inner = self.inner.lock().unwrap();
        let (claim_outcome, rate_limited) = self.record_claim_core(&mut inner, claim, contact)?;
        let page_key = claim.page_key;
        let known = !rate_limited
            && matches!(
                claim_outcome,
                ClaimOutcome::First { .. } | ClaimOutcome::Same
            )
            && inner.claim_state(&page_key) == ClaimState::Contact(contact)
            && !inner.blocks.contains(&page_key);
        let mut shelf_revision = None;
        let mut answer_headers: Option<Vec<PageHeader>> = None;
        if known && let Ok(headers) = shelf.verify(&page_key) {
            match inner.shelves.get(&contact).cloned() {
                Some(old) if shelf.version < old.version => {
                    // A lower list is ignored completely, also for the open ask.
                }
                Some(old) if shelf.version == old.version => {
                    if let Some(entry) = inner.shelves.get_mut(&contact) {
                        entry.heard_ms = now_ms;
                    }
                    if let Err(error) = self.save_shelves(&mut inner) {
                        if let Some(entry) = inner.shelves.get_mut(&contact) {
                            entry.heard_ms = old.heard_ms;
                        }
                        return Err(error);
                    }
                    answer_headers = Some(headers);
                }
                _ => {
                    let entry = ShelfEntry {
                        page_key,
                        version: shelf.version,
                        heard_ms: now_ms,
                        headers: headers.clone(),
                    };
                    self.apply_shelf(&mut inner, contact, entry)?;
                    shelf_revision = Some(inner.revision);
                    answer_headers = Some(headers);
                }
            }
        }
        if let Some(headers) = &answer_headers {
            let old_asks = inner.asks.clone();
            let old_revision = inner.revision;
            if Self::apply_ask_answer(&mut inner, contact, headers, now_ms) {
                if let Err(error) = self.save_shelves(&mut inner) {
                    inner.asks = old_asks;
                    inner.revision = old_revision;
                    return Err(error);
                }
                inner.bump();
                shelf_revision = Some(inner.revision);
            }
        }
        let final_revision = inner.revision;
        let claim = match claim_outcome {
            ClaimOutcome::First { .. } => ClaimOutcome::First {
                revision: final_revision,
            },
            ClaimOutcome::Conflict { .. } => ClaimOutcome::Conflict {
                revision: final_revision,
            },
            other => other,
        };
        Ok(ClaimShelfOutcome {
            claim,
            revision: shelf_revision,
        })
    }

    fn apply_ask_answer(
        inner: &mut Inner,
        contact: NodeId,
        headers: &[PageHeader],
        now_ms: u64,
    ) -> bool {
        let Some(ask) = inner.asks.get(&contact).cloned() else {
            return false;
        };
        if now_ms.saturating_sub(ask.asked_ms) >= PAGE_ASK_TTL_MS {
            inner.asks.remove(&contact);
            return true;
        }
        let Some(label) = ask.label.clone() else {
            inner.asks.remove(&contact);
            return true;
        };
        if ask.ahead {
            // An ahead ask ends when nothing newer is live; when a newer page is live it
            // stays open for the page and is marked answered for its six-hour retry rule.
            let newer = headers
                .iter()
                .find(|header| header.label == label)
                .is_some_and(|header| !header.gone && header.page_version > ask.have);
            if !newer {
                inner.asks.remove(&contact);
                return true;
            }
            if !ask.answered || ask.problem.is_some() {
                if let Some(ask) = inner.asks.get_mut(&contact) {
                    ask.answered = true;
                    ask.problem = None;
                }
                return true;
            }
            return false;
        }
        match headers.iter().find(|header| header.label == label) {
            Some(header) if !header.gone && header.page_version > ask.have => {
                if ask.problem.is_some()
                    && let Some(ask) = inner.asks.get_mut(&contact)
                {
                    ask.problem = None;
                    return true;
                }
                false
            }
            Some(header) if !header.gone && header.page_version <= ask.have => {
                inner.asks.remove(&contact);
                true
            }
            Some(_) | None => {
                if ask.problem.as_deref() == Some("not_published") {
                    return false;
                }
                if let Some(ask) = inner.asks.get_mut(&contact) {
                    ask.problem = Some("not_published".to_owned());
                }
                true
            }
        }
    }

    fn apply_shelf(
        &self,
        inner: &mut Inner,
        contact: NodeId,
        entry: ShelfEntry,
    ) -> Result<(), PageStoreError> {
        let old_pages = inner.pages.clone();
        let old_shelves = inner.shelves.clone();
        let old_revision = inner.revision;
        let page_key = entry.page_key;
        let live: BTreeSet<PageLabel> = entry
            .headers
            .iter()
            .filter(|header| !header.gone)
            .map(|header| header.label.clone())
            .collect();
        let gone: BTreeMap<PageLabel, PageHeader> = entry
            .headers
            .iter()
            .filter(|header| header.gone)
            .map(|header| (header.label.clone(), header.clone()))
            .collect();
        let mut remove_slots: Vec<(PageKey, PageLabel)> = Vec::new();
        let mut take_downs: Vec<((PageKey, PageLabel), PageHeader)> = Vec::new();
        for (slot, stored) in &inner.pages {
            if slot.0 == page_key {
                if let Some(notice) = gone.get(&slot.1) {
                    if notice.page_version > stored.header.page_version {
                        take_downs.push((slot.clone(), notice.clone()));
                    }
                } else if live.contains(&slot.1) {
                    // Still on the list: keep the copy (V2 loads a newer version on a tap).
                } else if stored.visit {
                    // The page left the list: a visit copy goes, a chat copy stays.
                    remove_slots.push(slot.clone());
                }
            } else if stored.visit && stored.sender == Some(contact) {
                // A visit copy of an older key of this contact is no longer on their list.
                remove_slots.push(slot.clone());
            }
        }
        let pages_changed = !remove_slots.is_empty() || !take_downs.is_empty();
        for slot in &remove_slots {
            inner.pages.remove(slot);
        }
        let claim_state = inner.claim_state(&page_key);
        for (slot, header) in &take_downs {
            if let Some(stored) = inner.pages.get_mut(slot) {
                stored.header = header.clone();
                stored.conflict = false;
                stored.claim = claim_state;
            }
        }
        inner.shelves.insert(contact, entry);
        if pages_changed && let Err(error) = self.save_index(inner) {
            inner.pages = old_pages;
            inner.shelves = old_shelves;
            inner.revision = old_revision;
            return Err(error);
        }
        if let Err(error) = self.save_shelves(inner) {
            inner.pages = old_pages;
            inner.shelves = old_shelves;
            inner.revision = old_revision;
            let _ = self.save_index(inner);
            return Err(error);
        }
        for slot in &remove_slots {
            self.remove_html_files_for(&slot.0, &slot.1, None);
        }
        for (slot, _) in &take_downs {
            self.remove_html_files_for(&slot.0, &slot.1, None);
        }
        inner.bump();
        Ok(())
    }

    pub(crate) fn shelf(&self, contact: NodeId, now_ms: u64) -> ShelfOutcome {
        let inner = self.inner.lock().unwrap();
        let revision = inner.revision;
        let ask = inner
            .asks
            .get(&contact)
            .filter(|ask| !ask.ahead && now_ms.saturating_sub(ask.asked_ms) < PAGE_ASK_TTL_MS)
            .map(|ask| AskView {
                label: ask.label.clone(),
                asked_ms: ask.asked_ms,
                sent: ask.sent.clone(),
                problem: ask.problem.clone(),
            });
        let Some(entry) = inner.shelves.get(&contact) else {
            return ShelfOutcome {
                page_key: None,
                heard_ms: None,
                pages: Vec::new(),
                ask,
                revision,
            };
        };
        if inner.blocks.contains(&entry.page_key) {
            return ShelfOutcome {
                page_key: None,
                heard_ms: None,
                pages: Vec::new(),
                ask,
                revision,
            };
        }
        let pages = entry
            .headers
            .iter()
            .map(|header| ShelfPageView {
                have: inner
                    .pages
                    .get(&(entry.page_key, header.label.clone()))
                    .map(|stored| stored.header.page_version)
                    .unwrap_or(0),
                header: header.clone(),
            })
            .collect();
        ShelfOutcome {
            page_key: Some(entry.page_key),
            heard_ms: Some(entry.heard_ms),
            pages,
            ask,
            revision,
        }
    }

    fn prune_asks(inner: &mut Inner, now_ms: u64) -> bool {
        let before = inner.asks.len();
        inner
            .asks
            .retain(|_, ask| now_ms.saturating_sub(ask.asked_ms) < PAGE_ASK_TTL_MS);
        before != inner.asks.len()
    }

    fn save_shelves_change(
        &self,
        inner: &mut Inner,
        old_shelves: BTreeMap<NodeId, ShelfEntry>,
        old_asks: BTreeMap<NodeId, OpenAsk>,
        old_revision: u64,
    ) -> Result<u64, PageStoreError> {
        if let Err(error) = self.save_shelves(inner) {
            inner.shelves = old_shelves;
            inner.asks = old_asks;
            inner.revision = old_revision;
            return Err(error);
        }
        inner.bump();
        Ok(inner.revision)
    }

    /// Begin a page visit tap: same thing less than a minute ago is `Fresh`; otherwise the ask
    /// replaces an open page ask (a list ask rides beside one and replaces nothing). `have` is
    /// the version held here for the label.
    pub(crate) fn start_page_ask(
        &self,
        contact: NodeId,
        label: Option<PageLabel>,
        now_ms: u64,
    ) -> Result<AskStartOutcome, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        let mut dirty = Self::prune_asks(&mut inner, now_ms);
        let page_key = inner.shelves.get(&contact).map(|entry| entry.page_key);
        let have = match (&label, page_key) {
            (Some(label), Some(key)) => inner
                .pages
                .get(&(key, label.clone()))
                .map(|entry| entry.header.page_version)
                .unwrap_or(0),
            _ => 0,
        };
        let existing = inner.asks.get(&contact).cloned();
        if let Some(existing) = existing.as_ref().filter(|ask| !ask.ahead) {
            match &label {
                Some(label) => {
                    if existing.label.as_ref() == Some(label)
                        && existing.have == have
                        && existing.problem.is_none()
                        && now_ms.saturating_sub(existing.asked_ms) < PAGE_ASK_SAME_MS
                    {
                        if dirty {
                            let revision = self.save_shelves_change(
                                &mut inner,
                                old_shelves,
                                old_asks,
                                old_revision,
                            )?;
                            return Ok(AskStartOutcome::Fresh { revision });
                        }
                        return Ok(AskStartOutcome::Fresh {
                            revision: inner.revision,
                        });
                    }
                }
                None => {
                    let last = if existing.label.is_none() {
                        existing.asked_ms
                    } else {
                        existing.last_list_ms
                    };
                    if last != 0
                        && now_ms.saturating_sub(last) < PAGE_ASK_SAME_MS
                        && existing.problem.is_none()
                    {
                        if dirty {
                            let revision = self.save_shelves_change(
                                &mut inner,
                                old_shelves,
                                old_asks,
                                old_revision,
                            )?;
                            return Ok(AskStartOutcome::Fresh { revision });
                        }
                        return Ok(AskStartOutcome::Fresh {
                            revision: inner.revision,
                        });
                    }
                }
            }
        }
        // Asking for the list does not replace an open page ask.
        let list_beside_page_ask = label.is_none()
            && inner
                .asks
                .get(&contact)
                .is_some_and(|ask| ask.label.is_some());
        if list_beside_page_ask {
            let asked_ms = {
                let ask = inner.asks.get_mut(&contact).unwrap();
                ask.last_list_ms = now_ms;
                if ask.problem.take().is_some() {
                    dirty = true;
                }
                ask.asked_ms
            };
            let revision = if dirty {
                self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?
            } else {
                inner.revision
            };
            return Ok(AskStartOutcome::Send {
                label: None,
                have: 0,
                page_key,
                track: false,
                asked_ms,
                revision,
            });
        }
        let old_last_list = inner
            .asks
            .get(&contact)
            .map(|ask| ask.last_list_ms)
            .unwrap_or(0);
        inner.asks.insert(
            contact,
            OpenAsk {
                label: label.clone(),
                asked_ms: now_ms,
                have,
                sent: "waiting".to_owned(),
                sends: 0,
                // Start the 60 s clock at the tap so a sealed message arriving while this
                // first send is in flight cannot trigger a repeat before it was recorded.
                // A send that comes back `waiting` resets this to 0 in record_page_ask_sent.
                last_sent_ms: now_ms,
                problem: None,
                last_list_ms: if label.is_none() {
                    now_ms
                } else {
                    old_last_list
                },
                ahead: false,
                answered: false,
                ahead_version: 0,
            },
        );
        let revision = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?;
        Ok(AskStartOutcome::Send {
            label,
            have,
            page_key,
            track: true,
            asked_ms: now_ms,
            revision,
        })
    }

    /// Remember how an ask was sent (`nearby`, `internet` or `waiting`). Only an actual send
    /// counts toward the three repeats; `waiting` stays open without spending one.
    pub(crate) fn record_page_ask_sent(
        &self,
        contact: NodeId,
        asked_ms: u64,
        sent: &str,
        now_ms: u64,
    ) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        let Some(ask) = inner.asks.get_mut(&contact) else {
            return Ok(None);
        };
        if ask.asked_ms != asked_ms {
            return Ok(None);
        }
        ask.sent = sent.to_owned();
        if sent != "waiting" {
            ask.sends = ask.sends.saturating_add(1);
            ask.last_sent_ms = now_ms;
        } else {
            // Nothing left: the next sealed message from the contact may try at once.
            ask.last_sent_ms = 0;
        }
        let wrapped = inner.asks.get(&contact).cloned();
        let revision = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?;
        let _ = wrapped;
        Ok(Some(revision))
    }

    /// Whether an open ask may be sent again now (60 s apart, at most three repeats, no problem).
    pub(crate) fn ask_retry_ready(
        &self,
        contact: NodeId,
        now_ms: u64,
    ) -> Result<Option<AskRetry>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        if Self::prune_asks(&mut inner, now_ms) {
            let _ = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision);
            return Ok(None);
        }
        let Some(ask) = inner.asks.get(&contact) else {
            return Ok(None);
        };
        if ask.ahead
            || ask.problem.is_some()
            || ask.sends >= 4
            || (ask.last_sent_ms != 0 && now_ms < ask.last_sent_ms.saturating_add(PAGE_ASK_SAME_MS))
        {
            return Ok(None);
        }
        Ok(Some(AskRetry {
            label: ask.label.clone(),
            have: ask.have,
            asked_ms: ask.asked_ms,
        }))
    }

    pub(crate) fn record_page_ask_retry_sent(
        &self,
        contact: NodeId,
        asked_ms: u64,
        sent: &str,
        now_ms: u64,
    ) -> Result<Option<u64>, PageStoreError> {
        self.record_page_ask_sent(contact, asked_ms, sent, now_ms)
    }

    /// Next page to load ahead for `contact`: live, no newer copy here, not blocked, no open
    /// ordinary ask, within the open-ahead, try, six-hour and half-space limits. Newest first.
    pub(crate) fn ahead_candidate(&self, contact: NodeId, now_ms: u64) -> Option<AheadCandidate> {
        let inner = self.inner.lock().unwrap();
        let shelf = inner.shelves.get(&contact)?;
        let page_key = shelf.page_key;
        if inner.blocks.contains(&page_key)
            || inner.claim_state(&page_key) != ClaimState::Contact(contact)
        {
            return None;
        }
        let existing = inner.asks.get(&contact);
        if let Some(ask) = existing
            && (!ask.ahead || !ask.answered)
        {
            return None;
        }
        let recent = inner.ahead_ask_times.get(&contact).map_or(0, |times| {
            times
                .iter()
                .filter(|at| now_ms.saturating_sub(**at) < AHEAD_ASK_WINDOW_MS)
                .count()
        });
        if recent >= AHEAD_ASKS_PER_HOUR {
            return None;
        }
        let ahead_open = inner.asks.values().filter(|ask| ask.ahead).count();
        if existing.is_none() && ahead_open >= MAX_OPEN_AHEAD_ASKS {
            return None;
        }
        let mut live: Vec<&PageHeader> =
            shelf.headers.iter().filter(|header| !header.gone).collect();
        live.sort_by(|a, b| {
            b.publish_ms
                .cmp(&a.publish_ms)
                .then_with(|| b.page_version.cmp(&a.page_version))
                .then_with(|| a.label.as_str().cmp(b.label.as_str()))
        });
        for header in live {
            let slot = (page_key, header.label.clone());
            let have = inner
                .pages
                .get(&slot)
                .map(|entry| entry.header.page_version)
                .unwrap_or(0);
            if header.page_version <= have {
                continue;
            }
            if let Some(entry) = inner
                .ahead_tries
                .get(&contact)
                .and_then(|map| map.get(&header.label))
                && entry.version == header.page_version
            {
                if entry.tries >= AHEAD_TRIES_MAX {
                    continue;
                }
                if entry.tries > 0 && now_ms < entry.last_ms.saturating_add(AHEAD_TRY_GAP_MS) {
                    return None;
                }
            }
            let size = if header.gone {
                0
            } else {
                u64::from(header.content_len)
            };
            if !inner.ahead_room_for(&slot, size, contact) {
                continue;
            }
            return Some(AheadCandidate {
                label: header.label.clone(),
                have,
                version: header.page_version,
            });
        }
        None
    }

    /// Whether an ahead ask may go out over the internet now (30 s after the last one).
    pub(crate) fn ahead_internet_ready(&self, now_ms: u64) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.ahead_last_internet_ms == 0
            || now_ms
                >= inner
                    .ahead_last_internet_ms
                    .saturating_add(AHEAD_INTERNET_GAP_MS)
    }

    /// When the 30 s gap after the last internet ahead ask ends (0 = no gap).
    pub(crate) fn ahead_internet_due_ms(&self) -> u64 {
        let inner = self.inner.lock().unwrap();
        if inner.ahead_last_internet_ms == 0 {
            0
        } else {
            inner
                .ahead_last_internet_ms
                .saturating_add(AHEAD_INTERNET_GAP_MS)
        }
    }

    /// Open (or replace an answered one with) one ahead ask for `candidate`. One ahead ask
    /// open per contact, four in all; taps win: an ordinary open ask is never replaced.
    pub(crate) fn begin_ahead_ask(
        &self,
        contact: NodeId,
        candidate: &AheadCandidate,
        now_ms: u64,
    ) -> Result<Option<AskStartOutcome>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        let Some(shelf) = inner.shelves.get(&contact).cloned() else {
            return Ok(None);
        };
        if inner.blocks.contains(&shelf.page_key)
            || inner.claim_state(&shelf.page_key) != ClaimState::Contact(contact)
        {
            return Ok(None);
        }
        if let Some(times) = inner.ahead_ask_times.get_mut(&contact) {
            times.retain(|at| now_ms.saturating_sub(*at) < AHEAD_ASK_WINDOW_MS);
        }
        if inner
            .ahead_ask_times
            .get(&contact)
            .is_some_and(|times| times.len() >= AHEAD_ASKS_PER_HOUR)
        {
            return Ok(None);
        }
        if let Some(existing) = inner.asks.get(&contact) {
            if !existing.ahead || !existing.answered {
                return Ok(None);
            }
            if let Some(entry) = inner
                .ahead_tries
                .get(&contact)
                .and_then(|map| map.get(&candidate.label))
                && entry.version == candidate.version
            {
                if entry.tries >= AHEAD_TRIES_MAX {
                    return Ok(None);
                }
                if entry.tries > 0 && now_ms < entry.last_ms.saturating_add(AHEAD_TRY_GAP_MS) {
                    return Ok(None);
                }
            }
        } else {
            let ahead_open = inner.asks.values().filter(|ask| ask.ahead).count();
            if ahead_open >= MAX_OPEN_AHEAD_ASKS {
                return Ok(None);
            }
        }
        let old_last_list = inner
            .asks
            .get(&contact)
            .map(|ask| ask.last_list_ms)
            .unwrap_or(0);
        inner.asks.insert(
            contact,
            OpenAsk {
                label: Some(candidate.label.clone()),
                asked_ms: now_ms,
                have: candidate.have,
                sent: "waiting".to_owned(),
                sends: 0,
                last_sent_ms: 0,
                problem: None,
                last_list_ms: old_last_list,
                ahead: true,
                answered: false,
                ahead_version: candidate.version,
            },
        );
        let revision = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?;
        Ok(Some(AskStartOutcome::Send {
            label: Some(candidate.label.clone()),
            have: candidate.have,
            page_key: Some(shelf.page_key),
            track: true,
            asked_ms: now_ms,
            revision,
        }))
    }

    /// Remember how an ahead ask was sent. A real send counts one try for that page version
    /// (30 s internet spacing too); `waiting` drops the ahead ask without spending a try.
    pub(crate) fn record_ahead_ask_sent(
        &self,
        contact: NodeId,
        asked_ms: u64,
        sent: &str,
        now_ms: u64,
    ) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_tries = inner.ahead_tries.clone();
        let old_ask_times = inner.ahead_ask_times.clone();
        let old_last = inner.ahead_last_internet_ms;
        let old_revision = inner.revision;
        let Some(ask) = inner.asks.get(&contact).cloned() else {
            return Ok(None);
        };
        if !ask.ahead || ask.asked_ms != asked_ms {
            return Ok(None);
        }
        if sent == "waiting" {
            inner.asks.remove(&contact);
        } else {
            let version = ask.ahead_version;
            let Some(label) = ask.label.clone() else {
                return Ok(None);
            };
            if let Some(ask) = inner.asks.get_mut(&contact) {
                ask.sent = sent.to_owned();
                ask.sends = ask.sends.saturating_add(1);
                ask.last_sent_ms = now_ms;
            }
            let entry = inner.ahead_tries.entry(contact).or_default();
            let try_entry = entry.entry(label).or_insert(AheadTry {
                version,
                tries: 0,
                last_ms: 0,
            });
            if try_entry.version != version {
                try_entry.version = version;
                try_entry.tries = 0;
            }
            try_entry.tries = try_entry.tries.saturating_add(1);
            try_entry.last_ms = now_ms;
            let times = inner.ahead_ask_times.entry(contact).or_default();
            times.retain(|at| now_ms.saturating_sub(*at) < AHEAD_ASK_WINDOW_MS);
            times.push(now_ms);
            if sent == "internet" {
                inner.ahead_last_internet_ms = now_ms;
            }
        }
        if let Err(error) = self.save_shelves(&mut inner) {
            inner.shelves = old_shelves;
            inner.asks = old_asks;
            inner.ahead_tries = old_tries;
            inner.ahead_ask_times = old_ask_times;
            inner.ahead_last_internet_ms = old_last;
            inner.revision = old_revision;
            return Err(error);
        }
        inner.bump();
        Ok(Some(inner.revision))
    }

    #[cfg(test)]
    pub(crate) fn ahead_try_count(&self, contact: NodeId, label: &PageLabel) -> u32 {
        self.inner
            .lock()
            .unwrap()
            .ahead_tries
            .get(&contact)
            .and_then(|map| map.get(label))
            .map(|entry| entry.tries)
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn ahead_ask_open(&self, contact: NodeId, now_ms: u64) -> bool {
        self.inner
            .lock()
            .unwrap()
            .asks
            .get(&contact)
            .is_some_and(|ask| ask.ahead && now_ms.saturating_sub(ask.asked_ms) < PAGE_ASK_TTL_MS)
    }

    /// The current stored version of an own page that is live and marked for contacts.
    pub(crate) fn own_live_published_version(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Option<u64> {
        let inner = self.inner.lock().unwrap();
        if !inner.owns_key(key) {
            return None;
        }
        let entry = inner.pages.get(&(*key, label.clone()))?;
        (!entry.header.gone && entry.shared).then_some(entry.header.page_version)
    }

    /// Every stored page's current version (for start-up page item cleanup).
    pub(crate) fn page_versions(&self) -> Vec<(PageKey, PageLabel, u64)> {
        let inner = self.inner.lock().unwrap();
        inner
            .pages
            .iter()
            .map(|((key, label), entry)| (*key, label.clone(), entry.header.page_version))
            .collect()
    }

    /// Contacts that still have page state on this phone (shelves, claims, asks, visit copies).
    pub(crate) fn known_contacts(&self) -> Vec<NodeId> {
        let inner = self.inner.lock().unwrap();
        let mut contacts: BTreeSet<NodeId> = BTreeSet::new();
        contacts.extend(inner.shelves.keys().copied());
        contacts.extend(inner.claims.values().copied());
        contacts.extend(inner.asks.keys().copied());
        contacts.extend(inner.ahead_tries.keys().copied());
        contacts.extend(inner.ahead_ask_times.keys().copied());
        contacts.extend(inner.pages.values().filter_map(|entry| entry.sender));
        contacts.into_iter().collect()
    }

    /// Whether the open ask for this contact, page key and label is an ahead ask (loading
    /// ahead); an ordinary tap replaces it and clears this.
    pub(crate) fn visit_ask_is_ahead(
        &self,
        contact: NodeId,
        page_key: PageKey,
        label: &PageLabel,
    ) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.claim_state(&page_key) == ClaimState::Contact(contact)
            && inner
                .asks
                .get(&contact)
                .is_some_and(|ask| ask.ahead && ask.label.as_ref() == Some(label))
    }

    /// A visit offer fits only an open ask for the same contact, the contact's claimed page
    /// key and the same label (docs/names-and-visits V step 4).
    pub(crate) fn visit_offer_fits(
        &self,
        contact: NodeId,
        page_key: PageKey,
        label: &PageLabel,
        now_ms: u64,
    ) -> bool {
        let inner = self.inner.lock().unwrap();
        if inner.blocks.contains(&page_key) {
            return false;
        }
        if inner.claim_state(&page_key) != ClaimState::Contact(contact) {
            return false;
        }
        let Some(ask) = inner.asks.get(&contact) else {
            return false;
        };
        ask.label.as_ref() == Some(label)
            && ask.problem.is_none()
            && now_ms.saturating_sub(ask.asked_ms) < PAGE_ASK_TTL_MS
    }

    /// Set a problem on the open ask (kept until the next tap).
    pub(crate) fn ask_set_problem(
        &self,
        contact: NodeId,
        label: Option<&PageLabel>,
        problem: &str,
        now_ms: u64,
    ) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        let _ = now_ms;
        let Some(ask) = inner.asks.get(&contact) else {
            return Ok(None);
        };
        if let Some(label) = label
            && ask.label.as_ref() != Some(label)
        {
            return Ok(None);
        }
        if ask.ahead {
            // Ahead asks are hidden; a failed page ends the ask, its try stays counted.
            inner.asks.remove(&contact);
        } else {
            let ask = inner.asks.get_mut(&contact).unwrap();
            if ask.problem.as_deref() == Some(problem) {
                return Ok(None);
            }
            ask.problem = Some(problem.to_owned());
        }
        let revision = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?;
        Ok(Some(revision))
    }

    /// The page arrived: the ask is done.
    pub(crate) fn ask_complete(
        &self,
        contact: NodeId,
        label: &PageLabel,
        now_ms: u64,
    ) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        let _ = now_ms;
        let Some(ask) = inner.asks.get(&contact).cloned() else {
            return Ok(None);
        };
        if ask.label.as_ref() != Some(label) {
            return Ok(None);
        }
        let old_shelves = inner.shelves.clone();
        let old_asks = inner.asks.clone();
        let old_revision = inner.revision;
        inner.asks.remove(&contact);
        let revision = self.save_shelves_change(&mut inner, old_shelves, old_asks, old_revision)?;
        Ok(Some(revision))
    }

    /// Forget every page key claimed by `contact`, their received list and visit copies that
    /// came only from them (on removing or blocking them). Returns the new revision when
    /// something changed, so the app can refresh.
    pub(crate) fn forget_contact(&self, contact: NodeId) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        inner.claim_attempts.remove(&contact);
        let keys: Vec<PageKey> = inner
            .claims
            .iter()
            .filter_map(|(key, owner)| (*owner == contact).then_some(*key))
            .collect();
        let shelf_present = inner.shelves.contains_key(&contact);
        let ask_present = inner.asks.contains_key(&contact);
        let tries_present = inner.ahead_tries.contains_key(&contact);
        let ask_times_present = inner.ahead_ask_times.contains_key(&contact);
        let visit_slots: Vec<(PageKey, PageLabel)> = inner
            .pages
            .iter()
            .filter(|(_, entry)| entry.visit && entry.sender == Some(contact))
            .map(|(slot, _)| slot.clone())
            .collect();
        if keys.is_empty()
            && !shelf_present
            && !ask_present
            && !tries_present
            && !ask_times_present
            && visit_slots.is_empty()
        {
            return Ok(None);
        }
        let saved_claims = inner.claims.clone();
        let saved_conflicts = inner.claim_conflicts.clone();
        let saved_pages = inner.pages.clone();
        let saved_shelves = inner.shelves.clone();
        let saved_asks = inner.asks.clone();
        let saved_tries = inner.ahead_tries.clone();
        let saved_ask_times = inner.ahead_ask_times.clone();
        let saved_revision = inner.revision;
        for key in &keys {
            inner.claims.remove(key);
            inner.claim_conflicts.remove(key);
        }
        if !keys.is_empty()
            && let Err(error) = self.save_claims(&inner)
        {
            inner.claims = saved_claims;
            inner.claim_conflicts = saved_conflicts;
            return Err(error);
        }
        if shelf_present {
            inner.shelves.remove(&contact);
        }
        if ask_present {
            inner.asks.remove(&contact);
        }
        inner.ahead_tries.remove(&contact);
        inner.ahead_ask_times.remove(&contact);
        for slot in &visit_slots {
            inner.pages.remove(slot);
        }
        for key in &keys {
            let state = inner.claim_state(key);
            let slots: Vec<(PageKey, PageLabel)> = inner
                .pages
                .keys()
                .filter(|(page_key, _)| page_key == key)
                .cloned()
                .collect();
            for slot in slots {
                if let Some(entry) = inner.pages.get_mut(&slot) {
                    entry.claim = state;
                }
            }
        }
        if let Err(error) = self.save_index(&inner) {
            inner.claims = saved_claims;
            inner.claim_conflicts = saved_conflicts;
            inner.pages = saved_pages;
            inner.shelves = saved_shelves;
            inner.asks = saved_asks;
            inner.ahead_tries = saved_tries;
            inner.ahead_ask_times = saved_ask_times;
            inner.revision = saved_revision;
            return Err(error);
        }
        if (shelf_present || ask_present || tries_present || ask_times_present)
            && let Err(error) = self.save_shelves(&mut inner)
        {
            inner.claims = saved_claims;
            inner.claim_conflicts = saved_conflicts;
            inner.pages = saved_pages;
            inner.shelves = saved_shelves;
            inner.asks = saved_asks;
            inner.ahead_tries = saved_tries;
            inner.ahead_ask_times = saved_ask_times;
            inner.revision = saved_revision;
            let _ = self.save_index(&inner);
            return Err(error);
        }
        for slot in &visit_slots {
            self.remove_html_files_for(&slot.0, &slot.1, None);
        }
        inner.bump();
        Ok(Some(inner.revision))
    }

    pub(crate) fn claim_state(&self, key: &PageKey) -> ClaimState {
        self.inner.lock().unwrap().claim_state(key)
    }
}

fn restore_evicted(inner: &mut Inner, evicted: Vec<((PageKey, PageLabel), PageEntry)>) {
    for (slot, entry) in evicted {
        inner.pages.insert(slot, entry);
    }
}

/// The list version = max(last + 1, now in ms), rising on every change to a marked list.
fn next_shelf_version(last: u64, now_ms: u64) -> u64 {
    last.saturating_add(1).max(now_ms)
}

fn read_page_key(path: &Path) -> Result<Option<pathweft_core::SigningKey>> {
    let Some(file) = storage::read_private_json::<KeyFile>(path, KEY_FILE_LIMIT)? else {
        return Ok(None);
    };
    ensure!(file.version == FILE_VERSION, "unsupported page key version");
    let seed = decode_seed(&file.seed)?;
    let key = pathweft_core::SigningKey::from_seed(seed)?;
    Ok(Some(key))
}

fn decode_seed(text: &str) -> Result<[u8; 32]> {
    ensure!(
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid page key seed"
    );
    let bytes = hex::decode(text).context("invalid page key seed")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid page key seed"))
}

/// Write a brand-new private file without ever replacing an existing one: temp file, fsync,
/// rename to the final name if that is free, fsync the folder. `false` if the name is taken.
/// Callers hold the store's lock and one node owns the folder, so nothing can take the name
/// between the look and the rename. Never a hard link here: Android refuses it to apps.
fn create_private_new(path: &Path, bytes: &[u8], limit: usize) -> Result<bool> {
    ensure!(bytes.len() <= limit, "state exceeds size limit");
    let parent = path.parent().context("state needs a parent directory")?;
    storage::private_directory(parent)?;
    let temporary = storage::state_path(path, ".tmp")?;
    if let Ok(meta) = fs::symlink_metadata(&temporary) {
        ensure!(
            meta.is_file() && !meta.file_type().is_symlink(),
            "temporary state must be a regular file"
        );
        fs::remove_file(&temporary)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| -> Result<bool> {
        file.write_all(bytes)?;
        file.sync_all()?;
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => fs::rename(&temporary, path)?,
            Ok(_) => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        fs::File::open(parent)?.sync_all()?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn decode_base64_strict(text: &str) -> Option<Vec<u8>> {
    let bytes = BASE64.decode(text).ok()?;
    (BASE64.encode(&bytes) == text).then_some(bytes)
}

/// Read a sealed private file and open it with `identity`. Missing is `None`; bad mode, size,
/// seal or empty file is an error.
fn read_sealed(
    path: &Path,
    identity: &Identity,
    label: &[u8],
    limit: usize,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file()
                || meta.file_type().is_symlink()
                || meta.permissions().mode() & 0o077 != 0
                || meta.len() > limit as u64
            {
                bail!("damaged sealed page state");
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let sealed = fs::read(path)?;
    if sealed.len() > limit {
        bail!("sealed page state exceeds size limit");
    }
    let plain = identity
        .open_at_rest(label, &sealed)
        .map_err(|_| anyhow::anyhow!("sealed page state failed authentication"))?;
    Ok(Some(plain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pathweft_core::page::{
        PAGE_FUTURE_MS, PageLabel, PageSignature, page_link, parse_page_link,
    };
    use pathweft_core::{FORMAT, Inner, NodeId, SigningKey, item_hash};

    struct TempState {
        dir: PathBuf,
    }

    impl TempState {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "pw-page-test-{}-{}-{}",
                name,
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            storage::private_directory(&dir).unwrap();
            Self { dir }
        }
        fn control(&self) -> PathBuf {
            self.dir.join("node.sock")
        }
        fn open(&self, identity: &Arc<Identity>) -> Arc<PageStore> {
            PageStore::open(&self.control(), identity.clone(), identity.id()).unwrap()
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn identity(byte: u8) -> Arc<Identity> {
        Arc::new(Identity::from_seed([byte; 32]).unwrap())
    }

    fn node(byte: u8) -> NodeId {
        hex::encode([byte; 32]).parse::<NodeId>().unwrap()
    }

    const HTML: &[u8] = b"<p>Hello page</p>";

    #[test]
    fn page_key_is_created_once_private_and_separate_from_identity() {
        let state = TempState::new("key");
        let id = identity(1);
        let store = state.open(&id);
        assert!(store.page_key().is_none());
        assert!(!state.control().with_file_name("page.key").exists());
        let key = store.ensure_page_key().unwrap();
        let path = state.control().with_file_name("page.key");
        let meta = fs::symlink_metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let text = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["seed"].as_str().unwrap().len(), 64);
        // Never overwritten by a second publish or reopen.
        assert_eq!(store.ensure_page_key().unwrap(), key);
        let reopened = state.open(&id);
        assert_eq!(reopened.page_key(), Some(key));
        // Not derived from the identity: another identity gets another key.
        let other_state = TempState::new("key2");
        let other = other_state.open(&identity(2));
        assert_ne!(other.ensure_page_key().unwrap(), key);
        // A page key is a signing key, separate from the node identity.
        assert_ne!(key.as_bytes(), id.id().as_bytes());
        // A world-readable key file counts as damaged: the node still starts with own pages off.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let damaged = PageStore::open(&state.control(), id.clone(), id.id()).unwrap();
        assert!(damaged.page_key().is_none());
        assert_eq!(
            damaged
                .publish("", "No", "", 0, HTML, 1_800_000_000_000)
                .unwrap_err(),
            PageStoreError::KeyDamaged
        );
    }

    #[test]
    fn publish_stores_sealed_bytes_and_reads_back_the_same_page() {
        let state = TempState::new("publish");
        let id = identity(3);
        let store = state.open(&id);
        let out = store
            .publish("", "Hello", "Aman", 0, HTML, 1_800_000_000_000)
            .unwrap();
        assert_eq!(out.header.title, "Hello");
        assert_eq!(out.header.name, "Aman");
        assert_eq!(out.header.content_len, HTML.len() as u32);
        assert_eq!(out.header.content_sha256, page_content_hash(HTML));
        assert_eq!(out.header.page_version, 1_800_000_000_000);
        let key = out.header.page_key;
        let read = store.read(&key, &PageLabel::home()).unwrap();
        assert!(!read.blocked);
        let page = read.page.unwrap();
        assert!(page.own);
        assert!(!page.conflict);
        assert_eq!(page.header.bytes(), out.header.bytes());
        assert_eq!(read.html.as_deref(), Some(HTML));
        // On disk: the sealed index and HTML do not expose the title or HTML in plain.
        let index = fs::read(state.control().with_file_name("pages/index.json")).unwrap();
        let html_file = state
            .dir
            .join(format!("pages/{key}_.{}.html", 1_800_000_000_000u64));
        let sealed_html = fs::read(&html_file).unwrap();
        assert!(!index.windows(5).any(|w| w == b"Hello"));
        assert!(!sealed_html.windows(5).any(|w| w == b"<p>He"));
        // Reopen reads the same header and HTML.
        let reopened = state.open(&id);
        let again = reopened.read(&key, &PageLabel::home()).unwrap();
        assert_eq!(again.page.unwrap().header.bytes(), out.header.bytes());
        assert_eq!(again.html.as_deref(), Some(HTML));
    }

    #[test]
    fn version_counter_is_saved_before_signing_and_survives_delete_and_takedown() {
        let state = TempState::new("versions");
        let id = identity(4);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let first = store.publish("home", "One", "", 0, HTML, now).unwrap();
        assert_eq!(first.header.page_version, now);
        assert_eq!(first.header.publish_ms, now);
        // Lower clock: next version = last + 1 and publish time = last publish + 1.
        let second = store
            .publish("home", "Two", "", 0, b"<p>two</p>", now - 1000)
            .unwrap();
        assert_eq!(second.header.page_version, now + 1);
        assert_eq!(second.header.publish_ms, now + 1);
        // Local delete keeps the counter.
        let key = first.header.page_key;
        let label = PageLabel::parse("home").unwrap();
        assert_eq!(store.delete(&key, &label).unwrap().deleted, 1);
        let third = store
            .publish("home", "Three", "", 0, b"<p>three</p>", now - 2000)
            .unwrap();
        assert_eq!(third.header.page_version, now + 2);
        // Take-down keeps the counter; a newer live version after take-down is allowed.
        let gone = store.take_down("home", now - 3000).unwrap();
        assert!(gone.header.gone);
        assert_eq!(gone.header.page_version, now + 3);
        assert_eq!(gone.header.content_len, 0);
        assert_eq!(gone.header.content_sha256, [0; 32]);
        // The HTML file is deleted on take-down.
        let html_file = state.dir.join(format!("pages/{key}_home.{}.html", now + 2));
        assert!(!html_file.exists());
        let live = store
            .publish("home", "Back", "", 0, b"<p>back</p>", now - 4000)
            .unwrap();
        assert!(!live.header.gone);
        assert_eq!(live.header.page_version, now + 4);
        // A torn counter write after its rename (crash point) skips a number, never reuses one.
        let counters_path = state.dir.join("pages/counters.json");
        storage::fail_after_rename::arm(&counters_path);
        let failed = store.publish("home", "Gap", "", 0, b"<p>gap</p>", now - 5000);
        storage::fail_after_rename::disarm(&counters_path);
        assert!(failed.is_err());
        let after = state
            .open(&id)
            .publish("home", "After", "", 0, b"<p>after</p>", now - 6000)
            .unwrap();
        assert_eq!(after.header.page_version, now + 6);
    }

    #[test]
    fn received_versions_replace_conflict_future_takedown_and_conversion() {
        let state = TempState::new("receive");
        let id = identity(5);
        let store = state.open(&id);
        let signer = SigningKey::from_seed([0x41; 32]).unwrap();
        let label = PageLabel::parse("menu").unwrap();
        let now = 1_800_000_000_000u64;
        let sign = |version: u64, publish: u64, gone: bool, html: &[u8], title: &str| {
            let sha = page_content_hash(html);
            let header = PageHeader::sign(
                &signer,
                &label,
                version,
                publish,
                0,
                gone,
                title,
                "Aman",
                html.len() as u32,
                if gone { [0; 32] } else { sha },
            )
            .unwrap();
            let mut item = header.bytes().to_vec();
            item.extend_from_slice(html);
            (header, item_hash(&item))
        };
        let (h1, hash1) = sign(5, now, false, b"<p>v5</p>", "Menu");
        match store
            .store_received(&h1, b"<p>v5</p>", &hash1, now)
            .unwrap()
        {
            ReceivedOutcome::Stored { header, .. } => assert_eq!(header, h1),
            other => panic!("expected stored, got {other:?}"),
        }
        // Same version identical ignored.
        assert!(matches!(
            store
                .store_received(&h1, b"<p>v5</p>", &hash1, now)
                .unwrap(),
            ReceivedOutcome::Identical { .. }
        ));
        // Same version other bytes: first kept, conflict set, warning revision bumped.
        let (h5b, hash5b) = sign(5, now, false, b"<p>other</p>", "Menu");
        let before = store.revision();
        match store
            .store_received(&h5b, b"<p>other</p>", &hash5b, now)
            .unwrap()
        {
            ReceivedOutcome::Conflict { header, revision } => {
                assert_eq!(header, h1);
                assert_eq!(revision, before + 1);
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        let view = store.read(&h1.page_key, &label).unwrap();
        assert!(view.page.unwrap().conflict);
        assert_eq!(view.html.as_deref(), Some(b"<p>v5</p>".as_slice()));
        // Future version or publish time refused.
        let (hf, hashf) = sign(
            now + PAGE_FUTURE_MS + 1,
            now + PAGE_FUTURE_MS + 1,
            false,
            b"<p>f</p>",
            "Menu",
        );
        assert_eq!(
            store.store_received(&hf, b"<p>f</p>", &hashf, now),
            Err(PageStoreError::FromFuture)
        );
        let (hp, hashp) = sign(6, now + PAGE_FUTURE_MS + 1, false, b"<p>p</p>", "Menu");
        assert_eq!(
            store.store_received(&hp, b"<p>p</p>", &hashp, now),
            Err(PageStoreError::FromFuture)
        );
        // Higher replaces lower and clears conflict.
        let (h2, hash2) = sign(10, now + 100, false, b"<p>v10</p>", "Menu ten");
        match store
            .store_received(&h2, b"<p>v10</p>", &hash2, now)
            .unwrap()
        {
            ReceivedOutcome::Stored { header, .. } => assert_eq!(header, h2),
            other => panic!("expected stored, got {other:?}"),
        }
        let view = store.read(&h1.page_key, &label).unwrap();
        assert!(!view.page.as_ref().unwrap().conflict);
        assert_eq!(view.html.as_deref(), Some(b"<p>v10</p>".as_slice()));
        // Older is not stored and answers with the newer header.
        let (h3, hash3) = sign(9, now + 50, false, b"<p>v9</p>", "old");
        match store
            .store_received(&h3, b"<p>v9</p>", &hash3, now)
            .unwrap()
        {
            ReceivedOutcome::Older { header } => assert_eq!(header, h2),
            other => panic!("expected older, got {other:?}"),
        }
        assert_eq!(
            store.read(&h1.page_key, &label).unwrap().html.as_deref(),
            Some(b"<p>v10</p>".as_slice())
        );
        // Take-down deletes HTML and keeps the notice; a newer live version may follow.
        let (hg, hashg) = sign(12, now + 200, true, b"", "Menu ten");
        match store.store_received(&hg, b"", &hashg, now).unwrap() {
            ReceivedOutcome::Stored { header, .. } => assert_eq!(header, hg),
            other => panic!("expected stored, got {other:?}"),
        }
        let view = store.read(&h1.page_key, &label).unwrap();
        assert!(view.page.as_ref().unwrap().header.gone);
        assert!(view.html.is_none());
        let old_file = state
            .dir
            .join(format!("pages/{}_{}.{}.html", h1.page_key, "menu", 10));
        assert!(!old_file.exists());
        // Same-version gone different bytes conflicts; older gone/live is Older.
        let (hg_same, hashg_same) = sign(12, now + 200, true, b"", "Other");
        assert!(matches!(
            store
                .store_received(&hg_same, b"", &hashg_same, now)
                .unwrap(),
            ReceivedOutcome::Conflict { .. }
        ));
        // Newer live after take-down allowed.
        let (h13, hash13) = sign(13, now + 300, false, b"<p>v13</p>", "Back");
        assert!(matches!(
            store
                .store_received(&h13, b"<p>v13</p>", &hash13, now)
                .unwrap(),
            ReceivedOutcome::Stored { .. }
        ));
        assert_eq!(
            store.read(&h1.page_key, &label).unwrap().html.as_deref(),
            Some(b"<p>v13</p>".as_slice())
        );
    }

    #[test]
    fn html_hash_and_header_mismatch_are_refused_and_space_is_bounded() {
        let state = TempState::new("space");
        let id = identity(6);
        let store = state.open(&id);
        let signer = SigningKey::from_seed([0x42; 32]).unwrap();
        let label = PageLabel::home();
        let header = PageHeader::sign(
            &signer,
            &label,
            1,
            1_800_000_000_000,
            0,
            false,
            "Hello",
            "Aman",
            HTML.len() as u32,
            page_content_hash(HTML),
        )
        .unwrap();
        let hash = item_hash(&[header.bytes(), HTML].concat());
        // Wrong HTML / wrong item hash refused.
        assert!(
            store
                .store_received(&header, b"<p>other</p>", &hash, 1_800_000_000_000)
                .is_err()
        );
        assert!(
            store
                .store_received(&header, HTML, &[0; 32], 1_800_000_000_000)
                .is_err()
        );
        // Space: 16 MiB total and 256 pages. Fill the page count with small pages.
        let sign_ver = |v: u64, html: &[u8], label: &str| {
            let label = PageLabel::parse(label).unwrap();
            let h = PageHeader::sign(
                &signer,
                &label,
                v,
                1_800_000_000_000 + v,
                0,
                false,
                "Big",
                "",
                html.len() as u32,
                page_content_hash(html),
            )
            .unwrap();
            let item = [h.bytes(), html].concat();
            (h, item_hash(&item))
        };
        // 256 pages max, but received pages leave the last 16 places for own pages.
        for i in 0..MAX_RECEIVED_PAGES {
            let record_label = format!("p{}", i);
            let html = b"<p>x</p>";
            let (h, _) = sign_ver(1, html, &record_label);
            let item = [h.bytes(), html.as_slice()].concat();
            let hash = item_hash(&item);
            let sender = node(0x10 + (i / MAX_PAGES_PER_SENDER) as u8);
            let outcome = store
                .store_received_from(&h, html, &hash, 1_800_000_000_000, sender)
                .unwrap();
            assert!(
                matches!(outcome, ReceivedOutcome::Stored { .. }),
                "page {i}"
            );
        }
        let (h241, _) = sign_ver(1, b"<p>x</p>", "received-too-many");
        let item = [h241.bytes(), b"<p>x</p>".as_slice()].concat();
        assert_eq!(
            store.store_received_from(
                &h241,
                b"<p>x</p>",
                &item_hash(&item),
                1_800_000_000_000,
                node(0x20)
            ),
            Err(PageStoreError::SpaceFull),
            "received pages keep 16 places for own pages"
        );
        for i in 0..RESERVED_OWN_PAGES {
            store
                .publish(
                    &format!("q{}", i),
                    "Own",
                    "",
                    0,
                    b"<p>x</p>",
                    1_800_000_000_000 + i as u64,
                )
                .unwrap();
        }
        let space = store.space();
        assert_eq!(space.count, MAX_PAGES);
        assert_eq!(space.count_limit, MAX_PAGES);
        let (h257, _) = sign_ver(1, b"<p>x</p>", "one-too-many");
        let item = [h257.bytes(), b"<p>x</p>".as_slice()].concat();
        assert_eq!(
            store.store_received(&h257, b"<p>x</p>", &item_hash(&item), 1_800_000_000_000),
            Err(PageStoreError::SpaceFull)
        );
        assert_eq!(
            store
                .publish("q-extra", "Own", "", 0, b"<p>x</p>", 1_800_000_000_100)
                .unwrap_err(),
            PageStoreError::SpaceFull
        );
        // Total bytes: delete one page, then try a page larger than the remaining space.
        let key = header.page_key;
        let _ = key;
        // Our own publish enforces the same limits and a 64 KiB HTML limit.
        let fresh = TempState::new("space2");
        let store2 = fresh.open(&identity(7));
        assert_eq!(
            store2
                .publish(
                    "",
                    "Big",
                    "",
                    0,
                    &vec![b'a'; MAX_PAGE_HTML_BYTES + 1],
                    1_800_000_000_000
                )
                .unwrap_err(),
            PageStoreError::TooLarge
        );
        assert_eq!(
            store2
                .publish("", "Empty", "", 0, b"", 1_800_000_000_000)
                .unwrap_err(),
            PageStoreError::BadRequest
        );
        assert_eq!(
            store2
                .publish(
                    "",
                    "Bad",
                    "",
                    1_800_000_000_000 - 1,
                    HTML,
                    1_800_000_000_000
                )
                .unwrap_err(),
            PageStoreError::BadHeader
        );
    }

    #[test]
    fn space_keeps_sender_limit_old_notices_and_the_index_cap() {
        let state = TempState::new("sender");
        let id = identity(13);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x45; 32]).unwrap();
        let make = |label: &str, version: u64, publish: u64, gone: bool| {
            let label = PageLabel::parse(label).unwrap();
            let html: &[u8] = if gone { b"" } else { b"<p>x</p>" };
            let h = PageHeader::sign(
                &signer,
                &label,
                version,
                publish,
                0,
                gone,
                "T",
                "",
                html.len() as u32,
                if gone {
                    [0; 32]
                } else {
                    page_content_hash(html)
                },
            )
            .unwrap();
            let hash = item_hash(&[h.bytes(), html].concat());
            (h, html.to_vec(), hash)
        };
        let sender_a = node(0xa1);
        for i in 0..MAX_PAGES_PER_SENDER {
            let (label, version, publish, gone) = (format!("a{}", i), 1, now, false);
            let (h, html, hash) = make(&label, version, publish, gone);
            store
                .store_received_from(&h, &html, &hash, now, sender_a)
                .unwrap();
        }
        let (h, html, hash) = make("a-extra", 1, now, false);
        assert_eq!(
            store.store_received_from(&h, &html, &hash, now, sender_a),
            Err(PageStoreError::SpaceFull),
            "64 pages per sender including notices"
        );
        // A newer version of an existing page from the same sender still replaces it.
        let (h, html, hash) = make("a0", 2, now + 1, false);
        assert!(matches!(
            store
                .store_received_from(&h, &html, &hash, now, sender_a)
                .unwrap(),
            ReceivedOutcome::Stored { .. }
        ));
        // The sender is saved with the page: after a restart the limit still holds.
        let reopened = state.open(&id);
        let (h, html, hash) = make("a-extra", 1, now, false);
        assert_eq!(
            reopened.store_received_from(&h, &html, &hash, now, sender_a),
            Err(PageStoreError::SpaceFull)
        );
        // Old received notices from one sender are dropped first when space is needed.
        let sender_b = node(0xb2);
        let old = now - PAGE_NOTICE_KEEP_MS - 1;
        for i in 0..MAX_PAGES_PER_SENDER {
            let (h, html, hash) = make(&format!("b{}", i), 1, old + i as u64, true);
            reopened
                .store_received_from(&h, &html, &hash, now, sender_b)
                .unwrap();
        }
        let (h, html, hash) = make("b-new", 1, now, false);
        assert!(matches!(
            reopened
                .store_received_from(&h, &html, &hash, now, sender_b)
                .unwrap(),
            ReceivedOutcome::Stored { .. }
        ));
        assert!(
            reopened
                .read(&h.page_key, &PageLabel::parse("b0").unwrap())
                .unwrap()
                .page
                .is_none(),
            "the oldest old notice made room"
        );
        // A recent notice is not dropped, so the sender stays full.
        let sender_c = node(0xc3);
        let (h, html, hash) = make("c0", 1, now - 10 * 24 * 60 * 60 * 1000, true);
        reopened
            .store_received_from(&h, &html, &hash, now, sender_c)
            .unwrap();
        for i in 1..MAX_PAGES_PER_SENDER {
            let (h, html, hash) = make(&format!("c{}", i), 1, now, false);
            reopened
                .store_received_from(&h, &html, &hash, now, sender_c)
                .unwrap();
        }
        let (h, html, hash) = make("c-extra", 1, now, false);
        assert_eq!(
            reopened.store_received_from(&h, &html, &hash, now, sender_c),
            Err(PageStoreError::SpaceFull),
            "a recent notice is kept"
        );
    }

    #[test]
    fn index_cap_fits_256_pages_with_largest_headers() {
        let state = TempState::new("indexcap");
        let id = identity(14);
        let store = state.open(&id);
        let title = "T".repeat(80);
        let name = "N".repeat(64);
        for i in 0..MAX_PAGES {
            store
                .publish(
                    &format!("l{}", i),
                    &title,
                    &name,
                    0,
                    b"<p>x</p>",
                    1_800_000_000_000 + i as u64,
                )
                .unwrap_or_else(|error| panic!("page {i}: {error:?}"));
        }
        assert_eq!(store.space().count, MAX_PAGES);
    }

    #[test]
    fn claims_first_wins_conflict_and_blocks_by_key() {
        let state = TempState::new("claims");
        let id = identity(8);
        let store = state.open(&id);
        let page_signer = SigningKey::from_seed([0x51; 32]).unwrap();
        let key = PageKey::from_signing_key(&page_signer);
        let contact_a = node(0xa1);
        let contact_b = node(0xb2);
        let claim_a = PageClaim::sign(&page_signer, contact_a);
        let claim_b = PageClaim::sign(&page_signer, contact_b);
        assert_eq!(
            store.record_claim(&claim_a, contact_a).unwrap(),
            ClaimOutcome::First {
                revision: store.revision()
            }
        );
        assert_eq!(store.claim_state(&key), ClaimState::Contact(contact_a));
        // Same contact again: nothing changed.
        assert_eq!(
            store.record_claim(&claim_a, contact_a).unwrap(),
            ClaimOutcome::Same
        );
        // Second contact claiming the same key: first kept, conflict marked.
        assert!(matches!(
            store.record_claim(&claim_b, contact_b).unwrap(),
            ClaimOutcome::Conflict { .. }
        ));
        assert_eq!(store.claim_state(&key), ClaimState::Conflict);
        // The claims file records first contact and conflict key.
        let claims: serde_json::Value =
            serde_json::from_slice(&fs::read(state.dir.join("page_claims.json")).unwrap()).unwrap();
        assert_eq!(claims["claims"][key.to_string()], contact_a.to_string());
        assert_eq!(claims["conflicts"][0], key.to_string());
        // A claim with a bad signature is refused.
        let mut bad = claim_a.clone();
        bad.signature = PageSignature::from_bytes([0u8; 64]);
        assert_eq!(
            store.record_claim(&bad, contact_a),
            Err(PageStoreError::BadSignature)
        );
        // Claim state cache is in the sealed index and survives reopen.
        let reopened = state.open(&id);
        assert_eq!(reopened.claim_state(&key), ClaimState::Conflict);
        // Blocks are by page key (author): all labels of that key go, later offers drop.
        let own = reopened
            .publish("menu", "Menu", "", 0, HTML, 1_800_000_000_000)
            .unwrap();
        let key2 = own.header.page_key;
        let own2 = reopened
            .publish("about", "About", "", 0, HTML, 1_800_000_000_000)
            .unwrap();
        assert_eq!(own2.header.page_key, key2);
        assert_eq!(reopened.space().count, 2);
        let blocked = reopened.block(key2).unwrap();
        assert!(blocked.blocked);
        assert_eq!(reopened.space().count, 0);
        assert_eq!(reopened.space().blocks, 1);
        assert!(reopened.is_blocked(&key2));
        assert_eq!(
            reopened.blocks(),
            vec![key2],
            "blocks list holds page keys only"
        );
        assert_eq!(
            reopened
                .read_for_send(&key2, &PageLabel::home())
                .unwrap_err(),
            PageStoreError::Blocked
        );
        // A later received page of the same key from anyone is silently dropped.
        let signer = SigningKey::from_seed([0x52; 32]).unwrap();
        let blocked_key = PageKey::from_signing_key(&signer);
        let label = PageLabel::home();
        let header = PageHeader::sign(
            &signer,
            &label,
            1,
            1_800_000_000_000,
            0,
            false,
            "X",
            "",
            HTML.len() as u32,
            page_content_hash(HTML),
        )
        .unwrap();
        let hash = item_hash(&[header.bytes(), HTML].concat());
        // Block this key first (via a synthetic block file entry path using block()).
        let _ = reopened.block(blocked_key).unwrap();
        assert_eq!(
            reopened.store_received(&header, HTML, &hash, 1_800_000_000_000),
            Err(PageStoreError::Blocked)
        );
        // Unblock does not restore pages.
        let unblocked = reopened.unblock(key2).unwrap();
        assert!(!unblocked.blocked);
        assert_eq!(reopened.space().count, 0);
        assert!(!reopened.is_blocked(&key2));
        // Block list limit 512.
        let fresh = TempState::new("blocks");
        let store = fresh.open(&identity(9));
        for i in 0..MAX_PAGE_BLOCKS {
            let mut bytes = [0u8; 32];
            bytes[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            store.block(PageKey::from_bytes(bytes).unwrap()).unwrap();
        }
        let key513 = PageKey::from_bytes([0x77; 32]).unwrap();
        assert_eq!(store.block(key513), Err(PageStoreError::SpaceFull));
        assert_eq!(store.blocks().len(), MAX_PAGE_BLOCKS);
    }

    #[test]
    fn delete_frees_space_and_space_reports_limits() {
        let state = TempState::new("delete");
        let id = identity(10);
        let store = state.open(&id);
        let out = store
            .publish("", "Hello", "Aman", 0, HTML, 1_800_000_000_000)
            .unwrap();
        let key = out.header.page_key;
        assert_eq!(store.space().used, HTML.len() as u64);
        // Replacing a live page frees the old HTML before counting the new one.
        let second = store
            .publish("", "Hello", "Aman", 0, &vec![b'b'; 2000], 1_800_000_000_001)
            .unwrap();
        assert_eq!(second.header.page_version, 1_800_000_000_001);
        assert_eq!(store.space().used, 2000);
        assert_eq!(store.space().count, 1);
        let deleted = store.delete(&key, &PageLabel::home()).unwrap();
        assert_eq!(deleted.deleted, 1);
        assert_eq!(deleted.freed, 2000);
        assert_eq!(store.space().used, 0);
        assert_eq!(store.space().count, 0);
        assert_eq!(
            store.delete(&key, &PageLabel::home()).unwrap_err(),
            PageStoreError::NotFound
        );
        let space = store.space();
        assert_eq!(space.limit, 16_777_216);
        assert_eq!(space.html_limit, 65_536);
        assert_eq!(space.count_limit, 256);
        assert_eq!(space.blocks_limit, 512);
    }

    #[test]
    fn one_contact_cannot_fill_the_claims() {
        let state = TempState::new("claimcap");
        let id = identity(11);
        let store = state.open(&id);
        let contact = node(0xd4);
        let other = node(0xe5);
        let signer_for = |i: u8| SigningKey::from_seed([0x70 + i; 32]).unwrap();
        let mut keys = Vec::new();
        for i in 0..MAX_CLAIMS_PER_CONTACT as u8 {
            let signer = signer_for(i);
            let key = PageKey::from_signing_key(&signer);
            keys.push(key);
            let claim = PageClaim::sign(&signer, contact);
            assert!(matches!(
                store.record_claim(&claim, contact).unwrap(),
                ClaimOutcome::First { .. }
            ));
        }
        // A fifth page key from the same contact is refused Full and stores nothing.
        let fifth_signer = signer_for(10);
        let fifth_key = PageKey::from_signing_key(&fifth_signer);
        let fifth = PageClaim::sign(&fifth_signer, contact);
        assert_eq!(
            store.record_claim(&fifth, contact).unwrap(),
            ClaimOutcome::Full
        );
        assert_eq!(store.claim_state(&fifth_key), ClaimState::None);
        // Re-sending an owned key is still Same.
        let first = PageClaim::sign(&signer_for(0), contact);
        assert_eq!(
            store.record_claim(&first, contact).unwrap(),
            ClaimOutcome::Same
        );
        // Another contact has its own four places.
        let other_signer = signer_for(11);
        let other_key = PageKey::from_signing_key(&other_signer);
        let other_claim = PageClaim::sign(&other_signer, other);
        assert!(matches!(
            store.record_claim(&other_claim, other).unwrap(),
            ClaimOutcome::First { .. }
        ));
        assert_eq!(store.claim_state(&other_key), ClaimState::Contact(other));
        // A conflicted key already owned by another contact stays first; the answer is
        // never a new outcome.
        let second_contact = node(0xf6);
        let on_other = PageClaim::sign(&other_signer, second_contact);
        assert!(matches!(
            store.record_claim(&on_other, second_contact).unwrap(),
            ClaimOutcome::Conflict { .. }
        ));
        assert_eq!(store.claim_state(&other_key), ClaimState::Conflict);
        // Flooding many new keys from one contact stores at most four and every later
        // answer is Full or Same, even past the per-contact rate limit.
        let flood = node(0x17);
        let mut stored_for_flood = 0;
        for i in 0..60_u8 {
            let signer = signer_for(20 + i);
            let claim = PageClaim::sign(&signer, flood);
            match store.record_claim(&claim, flood).unwrap() {
                ClaimOutcome::First { .. } => stored_for_flood += 1,
                ClaimOutcome::Full | ClaimOutcome::Same => {}
                other => panic!("unexpected new outcome {other:?}"),
            }
        }
        assert_eq!(stored_for_flood, MAX_CLAIMS_PER_CONTACT);
        let claims: serde_json::Value =
            serde_json::from_slice(&fs::read(state.dir.join("page_claims.json")).unwrap()).unwrap();
        let flood_rows = claims["claims"]
            .as_object()
            .unwrap()
            .values()
            .filter(|owner| owner.as_str() == Some(flood.to_string().as_str()))
            .count();
        assert_eq!(flood_rows, MAX_CLAIMS_PER_CONTACT);
        // Forget a contact's claims at once; the keys become free.
        let changed = store.forget_contact(contact).unwrap();
        assert!(changed.is_some());
        for key in &keys {
            assert_eq!(store.claim_state(key), ClaimState::None);
        }
        assert_eq!(store.claim_state(&fifth_key), ClaimState::None);
        assert_eq!(store.forget_contact(contact).unwrap(), None);
        let freed = PageClaim::sign(&signer_for(12), contact);
        assert!(matches!(
            store.record_claim(&freed, contact).unwrap(),
            ClaimOutcome::First { .. }
        ));
        // Survives reopen with the forgotten keys gone.
        let reopened = state.open(&id);
        assert_eq!(reopened.claim_state(&keys[0]), ClaimState::None);
        assert_eq!(reopened.claim_state(&other_key), ClaimState::Conflict);
    }

    #[test]
    fn a_page_dated_ahead_by_someone_else_never_moves_our_own_versions() {
        let state = TempState::new("ahead");
        let id = identity(12);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let ahead = now + 86_400_000;
        let signer = SigningKey::from_seed([0x44; 32]).unwrap();
        let foreign = PageHeader::sign(
            &signer,
            &PageLabel::home(),
            ahead,
            ahead,
            0,
            false,
            "Ahead",
            "",
            HTML.len() as u32,
            page_content_hash(HTML),
        )
        .unwrap();
        let hash = item_hash(&[foreign.bytes(), HTML].concat());
        store.store_received(&foreign, HTML, &hash, now).unwrap();
        let own = store.publish("", "Mine", "Aman", 0, HTML, now).unwrap();
        assert_eq!(own.header.page_version, now);
        assert_eq!(own.header.publish_ms, now);
        let gone = store.take_down("", now + 1).unwrap();
        assert_eq!(gone.header.page_version, now + 1);
    }

    #[test]
    fn a_take_down_notice_for_a_held_page_is_taken_from_a_full_sender() {
        let state = TempState::new("fullgone");
        let id = identity(12);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let (first, second) = (node(21), node(22));
        let signer = SigningKey::from_seed([0x45; 32]).unwrap();
        let page = |label: &str, version: u64, gone: bool| {
            let html: &[u8] = if gone { &[] } else { HTML };
            let header = PageHeader::sign(
                &signer,
                &PageLabel::parse(label).unwrap(),
                version,
                now,
                0,
                gone,
                "Title",
                "",
                html.len() as u32,
                if gone {
                    [0; 32]
                } else {
                    page_content_hash(html)
                },
            )
            .unwrap();
            let hash = item_hash(&[header.bytes(), html].concat());
            (header, html.to_vec(), hash)
        };
        let (header, html, hash) = page("held", 5, false);
        store
            .store_received_from(&header, &html, &hash, now, first)
            .unwrap();
        for n in 0..MAX_PAGES_PER_SENDER {
            let (header, html, hash) = page(&format!("p{n}"), 5, false);
            store
                .store_received_from(&header, &html, &hash, now, second)
                .unwrap();
        }
        let (header, html, hash) = page("held", 6, true);
        let outcome = store
            .store_received_from(&header, &html, &hash, now, second)
            .unwrap();
        assert!(matches!(outcome, ReceivedOutcome::Stored { .. }));
        let (header, html, hash) = page("one-more", 5, false);
        assert!(matches!(
            store.store_received_from(&header, &html, &hash, now, second),
            Err(PageStoreError::SpaceFull)
        ));
    }

    /// Android refuses hard links to apps (seen on a virtual phone: no page key, no page).
    /// Only the feed publisher, which phones do not use, may have one.
    #[test]
    fn no_hard_links_in_code_that_runs_on_phones() {
        let word = ["hard", "_link("].concat();
        let mut open = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut seen = 0;
        while let Some(dir) = open.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    open.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && !path.ends_with("feeds.rs")
                {
                    seen += 1;
                    let text = fs::read_to_string(&path).unwrap();
                    assert!(!text.contains(&word), "{}", path.display());
                }
            }
        }
        assert!(seen > 20);
    }

    #[test]
    fn a_new_private_file_never_replaces_one_and_leaves_no_temporary() {
        let state = TempState::new("newfile");
        let path = state.control().with_file_name("one.key");
        assert!(create_private_new(&path, b"first", 64).unwrap());
        assert!(!create_private_new(&path, b"second", 64).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        let left: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().contains("one.key"))
            .collect();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[test]
    fn own_comes_from_the_key_and_publish_stays_above_a_stored_version() {
        let state = TempState::new("ownver");
        let id = identity(12);
        let store = state.open(&id);
        let high = 1_800_000_000_000u64;
        let first = store.publish("", "High", "Aman", 0, HTML, high).unwrap();
        assert_eq!(first.header.page_version, high);
        let key = first.header.page_key;
        // Own is derived from our page key, also after reopen.
        assert!(
            store
                .read(&key, &PageLabel::home())
                .unwrap()
                .page
                .unwrap()
                .own
        );
        // A foreign page is never own, whatever is stored in the index.
        let signer = SigningKey::from_seed([0x43; 32]).unwrap();
        let label = PageLabel::parse("other").unwrap();
        let foreign = PageHeader::sign(
            &signer,
            &label,
            5,
            high,
            0,
            false,
            "Other",
            "",
            HTML.len() as u32,
            page_content_hash(HTML),
        )
        .unwrap();
        let hash = item_hash(&[foreign.bytes(), HTML].concat());
        store.store_received(&foreign, HTML, &hash, high).unwrap();
        assert!(
            !store
                .read(&foreign.page_key, &label)
                .unwrap()
                .page
                .unwrap()
                .own
        );
        assert!(
            store
                .list(0, 10)
                .pages
                .iter()
                .any(|page| page.header.page_key == foreign.page_key && !page.own)
        );
        // Losing the counters file cannot make publish go below the stored version or time.
        let reopened = {
            let _ = fs::remove_file(state.dir.join("pages/counters.json"));
            state.open(&id)
        };
        let low = 1_000_000_000_000u64;
        let second = reopened
            .publish("", "Low clock", "Aman", 0, b"<p>low</p>", low)
            .unwrap();
        assert!(
            second.header.page_version > high,
            "{}",
            second.header.page_version
        );
        assert!(
            second.header.publish_ms > high,
            "{}",
            second.header.publish_ms
        );
        let read = reopened.read(&key, &PageLabel::home()).unwrap();
        assert!(read.page.unwrap().own);
        // The open page survives another reopen with the same own result.
        let again = state.open(&id);
        assert!(
            again
                .read(&key, &PageLabel::home())
                .unwrap()
                .page
                .unwrap()
                .own
        );
        assert!(
            !again
                .read(&foreign.page_key, &label)
                .unwrap()
                .page
                .unwrap()
                .own
        );
    }

    #[test]
    fn damaged_key_file_starts_without_overwriting_and_refuses_publish_and_takedown() {
        let state = TempState::new("badkey");
        let id = identity(15);
        let key_path = state.dir.join("page.key");
        let bad = br#"{"version":1,"seed":"not-a-seed"}"#;
        fs::write(&key_path, bad).unwrap();
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
        let store = state.open(&id);
        assert!(store.page_key().is_none());
        assert_eq!(
            store
                .publish("", "No", "", 0, HTML, 1_800_000_000_000)
                .unwrap_err(),
            PageStoreError::KeyDamaged
        );
        assert_eq!(
            store.take_down("", 1_800_000_000_000).unwrap_err(),
            PageStoreError::KeyDamaged
        );
        assert_eq!(
            store.ensure_page_key().unwrap_err(),
            PageStoreError::KeyDamaged
        );
        assert_eq!(
            fs::read(&key_path).unwrap(),
            bad,
            "key file never overwritten"
        );
        // Still damaged after another start; the file stays untouched.
        let again = state.open(&id);
        assert_eq!(
            again
                .publish("", "No", "", 0, HTML, 1_800_000_000_000)
                .unwrap_err(),
            PageStoreError::KeyDamaged
        );
        assert_eq!(fs::read(&key_path).unwrap(), bad);
    }

    #[test]
    fn damaged_counters_claims_blocks_and_index_are_moved_aside_and_the_node_starts() {
        let state = TempState::new("damaged");
        let id = identity(16);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        store.publish("home", "One", "", 0, HTML, now).unwrap();
        let signer = SigningKey::from_seed([0x47; 32]).unwrap();
        let contact = node(0x4c);
        let claim = PageClaim::sign(&signer, contact);
        store.record_claim(&claim, contact).unwrap();
        store.block(PageKey::from_signing_key(&signer)).unwrap();
        let paths = [
            state.dir.join("page_claims.json"),
            state.dir.join("page_blocks.json"),
            state.dir.join("pages/counters.json"),
            state.dir.join("pages/index.json"),
        ];
        for path in &paths {
            assert!(path.exists(), "{} exists before damage", path.display());
            fs::write(path, b"\x00damaged page state").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let reopened = state.open(&id);
        for path in &paths {
            let aside = PathBuf::from(format!("{}.old", path.to_string_lossy()));
            assert!(aside.exists(), "{} moved aside", path.display());
            assert_eq!(fs::read(&aside).unwrap(), b"\x00damaged page state");
        }
        assert_eq!(reopened.space().count, 0);
        assert!(reopened.blocks().is_empty());
        // The node works again after the damaged files were set aside.
        let fresh = reopened
            .publish("home", "Again", "", 0, HTML, now + 1)
            .unwrap();
        assert_eq!(fresh.header.page_version, now + 1);
        let other = SigningKey::from_seed([0x48; 32]).unwrap();
        let claim = PageClaim::sign(&other, contact);
        assert!(matches!(
            reopened.record_claim(&claim, contact).unwrap(),
            ClaimOutcome::First { .. }
        ));
        reopened.block(PageKey::from_signing_key(&other)).unwrap();
        assert_eq!(reopened.blocks().len(), 1);
    }

    #[test]
    fn page_claim_wire_and_version_are_independent_of_the_store() {
        let signer = SigningKey::from_seed([0x61; 32]).unwrap();
        let identity = node(0x62);
        let claim = PageClaim::sign(&signer, identity);
        assert!(claim.verify());
        let inner = Inner::PageClaim {
            page_key: claim.page_key,
            identity,
            signature: claim.signature,
            shelf: PageShelf::default(),
        };
        let bytes = inner.to_bytes().unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], FORMAT);
        // Page link helper comes from core and includes key and label.
        let link = page_link(&claim.page_key, &PageLabel::home()).unwrap();
        assert_eq!(
            parse_page_link(&link).unwrap(),
            (claim.page_key, PageLabel::home())
        );
    }

    fn shelf_label(text: &str) -> PageLabel {
        PageLabel::parse(text).unwrap()
    }

    fn signed_page(
        signer: &SigningKey,
        label: &str,
        version: u64,
        publish: u64,
        gone: bool,
    ) -> (PageHeader, Vec<u8>, [u8; 32]) {
        let html: &[u8] = if gone { b"" } else { HTML };
        let header = PageHeader::sign(
            signer,
            &shelf_label(label),
            version,
            publish,
            0,
            gone,
            "Title",
            "",
            html.len() as u32,
            if gone {
                [0; 32]
            } else {
                page_content_hash(html)
            },
        )
        .unwrap();
        let hash = item_hash(&[header.bytes(), html].concat());
        (header, html.to_vec(), hash)
    }

    #[test]
    fn shelf_list_builds_marked_live_then_recent_notices_and_never_chat_only() {
        let state = TempState::new("shelflist");
        let id = identity(20);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let key = store.ensure_page_key().unwrap();
        let first = store
            .publish_with_share("first", "First", "Aman", 0, HTML, now, Some(true))
            .unwrap();
        assert!(first.shared && first.list_changed);
        assert_eq!(store.shelf_version(), now);
        let second = store
            .publish_with_share(
                "second",
                "Second",
                "Aman",
                0,
                b"<p>two</p>",
                now + 10,
                Some(true),
            )
            .unwrap();
        assert!(second.shared && second.list_changed);
        assert_eq!(store.shelf_version(), now + 10);
        let chatty = store
            .publish_with_share("chats", "Chats", "Aman", 0, b"<p>chat</p>", now + 20, None)
            .unwrap();
        assert!(!chatty.shared && !chatty.list_changed);
        assert_eq!(store.shelf_version(), now + 10);
        let second_gone = store.take_down("second", now + 30).unwrap();
        assert!(second_gone.shared && second_gone.list_changed && second_gone.header.gone);
        assert_eq!(store.shelf_version(), now + 30);
        let chatty_gone = store.take_down("chats", now + 40).unwrap();
        assert!(!chatty_gone.shared && !chatty_gone.list_changed);
        assert_eq!(store.shelf_version(), now + 30);
        let first2 = store
            .publish_with_share(
                "first",
                "First v2",
                "Aman",
                0,
                b"<p>one v2</p>",
                now + 50,
                None,
            )
            .unwrap();
        assert!(first2.shared && first2.list_changed);
        assert_eq!(store.shelf_version(), now + 50);
        let (_, shelf) = store.own_claim_and_shelf(node(0x99), now + 60).unwrap();
        assert_eq!(shelf.version, now + 50);
        let headers = shelf.verify(&key).unwrap();
        let labels: Vec<&str> = headers.iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, vec!["first", "second"]);
        assert_eq!(headers[0].bytes(), first2.header.bytes());
        assert!(headers[1].gone && headers[1].bytes() == second_gone.header.bytes());
        // Its take-down notice is no longer carried once it is 90 days old.
        let later = now + 30 + SHELF_NOTICE_KEEP_MS;
        let (_, shelf_later) = store.own_claim_and_shelf(node(0x99), later).unwrap();
        let headers_later = shelf_later.verify(&key).unwrap();
        assert_eq!(headers_later.len(), 1);
        assert_eq!(headers_later[0].label.as_str(), "first");
        // A page only sent in chats is never listed, not even its take-down notice.
        let state2 = TempState::new("shelfchat");
        let store2 = state2.open(&identity(21));
        store2.publish("chat", "Chat", "", 0, HTML, now).unwrap();
        store2.take_down("chat", now + 1).unwrap();
        let (_, shelf2) = store2.own_claim_and_shelf(node(0x99), now + 2).unwrap();
        assert!(shelf2.is_empty());
        assert_eq!(shelf2.version, 0);
    }

    #[test]
    fn shelf_version_rises_on_each_change_and_survives_restart() {
        let state = TempState::new("shelfver");
        let id = identity(22);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        store
            .publish_with_share("a", "A", "", 0, HTML, now, Some(true))
            .unwrap();
        assert_eq!(store.shelf_version(), now);
        store
            .publish_with_share("b", "B", "", 0, HTML, now + 10, Some(true))
            .unwrap();
        assert_eq!(store.shelf_version(), now + 10);
        store
            .publish_with_share("a", "A2", "", 0, b"<p>a2</p>", now + 20, None)
            .unwrap();
        assert_eq!(store.shelf_version(), now + 20);
        let gone = store.take_down("b", now + 30).unwrap();
        assert!(gone.shared && gone.list_changed);
        assert_eq!(store.shelf_version(), now + 30);
        let key = store.page_key().unwrap();
        let deleted = store.delete_at(&key, &shelf_label("b"), now + 40).unwrap();
        assert!(deleted.list_changed);
        assert_eq!(store.shelf_version(), now + 40);
        store
            .publish_with_share("chats", "C", "", 0, HTML, now + 50, None)
            .unwrap();
        assert_eq!(store.shelf_version(), now + 40);
        let deleted = store
            .delete_at(&key, &shelf_label("chats"), now + 60)
            .unwrap();
        assert!(!deleted.list_changed);
        assert_eq!(store.shelf_version(), now + 40);
        let off = store.set_shared("a", false, now + 70).unwrap();
        assert!(!off.shared && off.list_changed);
        assert_eq!(store.shelf_version(), now + 70);
        let on = store.set_shared("a", true, now + 80).unwrap();
        assert!(on.shared && on.list_changed);
        assert_eq!(store.shelf_version(), now + 80);
        // Mark, list version and the list itself survive a restart.
        let reopened = state.open(&id);
        assert_eq!(reopened.shelf_version(), now + 80);
        let view = reopened
            .read(&key, &shelf_label("a"))
            .unwrap()
            .page
            .unwrap();
        assert!(view.shared && view.own);
        let (_, shelf) = reopened.own_claim_and_shelf(node(0x99), now + 90).unwrap();
        assert_eq!(shelf.version, now + 80);
        let headers = shelf.verify(&key).unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].label.as_str(), "a");
        let plain = reopened
            .publish_with_share("plain", "P", "", 0, HTML, now + 100, None)
            .unwrap();
        assert!(!plain.shared && !plain.list_changed);
        assert_eq!(reopened.shelf_version(), now + 80);
    }

    #[test]
    fn shelf_refuses_ninth_page_and_saves_nothing() {
        let state = TempState::new("shelf9");
        let id = identity(23);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        for i in 0..8u64 {
            store
                .publish_with_share(&format!("p{}", i), "Page", "", 0, HTML, now + i, Some(true))
                .unwrap();
        }
        let key = store.page_key().unwrap();
        let ninth = store
            .publish_with_share("ninth", "Ninth", "", 0, b"<p>n</p>", now + 100, None)
            .unwrap();
        assert!(!ninth.shared && !ninth.list_changed);
        let ninth_version = ninth.header.page_version;
        let version_before = store.shelf_version();
        let count_before = store.space().count;
        assert_eq!(
            store.set_shared("ninth", true, now + 110),
            Err(PageStoreError::ShelfFull)
        );
        assert_eq!(store.shelf_version(), version_before);
        assert_eq!(store.space().count, count_before);
        let revision = store.revision();
        assert_eq!(
            store
                .publish_with_share("tenth", "Tenth", "", 0, b"<p>t</p>", now + 120, Some(true),)
                .unwrap_err(),
            PageStoreError::ShelfFull
        );
        assert!(
            store
                .read(&key, &shelf_label("tenth"))
                .unwrap()
                .page
                .is_none(),
            "nothing was saved"
        );
        assert_eq!(store.revision(), revision);
        assert_eq!(store.shelf_version(), version_before);
        assert_eq!(
            store
                .publish_with_share(
                    "ninth",
                    "Changed",
                    "",
                    0,
                    b"<p>changed</p>",
                    now + 130,
                    Some(true),
                )
                .unwrap_err(),
            PageStoreError::ShelfFull
        );
        let read = store.read(&key, &shelf_label("ninth")).unwrap();
        assert_eq!(read.page.unwrap().header.page_version, ninth_version);
        assert_eq!(read.html.as_deref(), Some(b"<p>n</p>".as_slice()));
        // Unmarking one makes room for the ninth.
        let off = store.set_shared("p0", false, now + 140).unwrap();
        assert!(off.list_changed);
        let on = store.set_shared("ninth", true, now + 150).unwrap();
        assert!(on.shared && on.list_changed);
        let (_, shelf) = store.own_claim_and_shelf(node(1), now + 160).unwrap();
        let headers = shelf.verify(&key).unwrap();
        assert_eq!(headers.len(), 8);
        assert!(headers.iter().any(|h| h.label.as_str() == "ninth"));
        assert!(!headers.iter().any(|h| h.label.as_str() == "p0"));
    }

    #[test]
    fn received_shelf_versions_verify_and_conflict_claim() {
        let state = TempState::new("receiveshelf");
        let id = identity(24);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x71; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact_a = node(0xa1);
        let contact_b = node(0xb2);
        let claim_a = PageClaim::sign(&signer, contact_a);
        let claim_b = PageClaim::sign(&signer, contact_b);
        let (menu, _, _) = signed_page(&signer, "menu", 5, now, false);
        let (old, _, _) = signed_page(&signer, "old", 3, now - 1000, true);
        let (other, _, _) = signed_page(&signer, "other", 6, now + 5, false);
        let shelf100 = PageShelf::from_headers(100, &[menu.clone(), old.clone()]);
        let outcome = store
            .record_claim_with_shelf(&claim_a, &shelf100, contact_a, now)
            .unwrap();
        assert!(matches!(outcome.claim, ClaimOutcome::First { .. }));
        assert!(outcome.revision.is_some());
        let got = store.shelf(contact_a, 0);
        assert_eq!(got.page_key, Some(page_key));
        assert_eq!(got.heard_ms, Some(now));
        assert_eq!(got.pages.len(), 2);
        assert_eq!(got.pages[0].header.bytes(), menu.bytes());
        assert_eq!(got.pages[0].have, 0);
        assert_eq!(got.pages[1].header.bytes(), old.bytes());
        // Equal version renews heard_ms only, keeping the old pages.
        let equal = PageShelf::from_headers(100, std::slice::from_ref(&other));
        let outcome = store
            .record_claim_with_shelf(&claim_a, &equal, contact_a, now + 100)
            .unwrap();
        assert_eq!(outcome.claim, ClaimOutcome::Same);
        assert!(outcome.revision.is_none());
        let got = store.shelf(contact_a, 0);
        assert_eq!(got.heard_ms, Some(now + 100));
        assert_eq!(got.pages.len(), 2);
        assert_eq!(got.pages[0].header.bytes(), menu.bytes());
        // Lower version is ignored entirely.
        let lower = PageShelf::from_headers(50, std::slice::from_ref(&other));
        store
            .record_claim_with_shelf(&claim_a, &lower, contact_a, now + 200)
            .unwrap();
        let got = store.shelf(contact_a, 0);
        assert_eq!(got.heard_ms, Some(now + 100));
        assert_eq!(got.pages.len(), 2);
        // Higher version replaces.
        let higher = PageShelf::from_headers(200, std::slice::from_ref(&other));
        let outcome = store
            .record_claim_with_shelf(&claim_a, &higher, contact_a, now + 300)
            .unwrap();
        assert!(outcome.revision.is_some());
        let got = store.shelf(contact_a, 0);
        assert_eq!(got.heard_ms, Some(now + 300));
        assert_eq!(got.pages.len(), 1);
        assert_eq!(got.pages[0].header.bytes(), other.bytes());
        // Foreign key, label twice, one bad header: the whole list is dropped.
        let foreign_signer = SigningKey::from_seed([0x72; 32]).unwrap();
        let (foreign, _, _) = signed_page(&foreign_signer, "other", 7, now, false);
        let bad_lists = [
            PageShelf::from_headers(300, std::slice::from_ref(&foreign)),
            PageShelf::from_headers(300, &[other.clone(), other.clone()]),
            PageShelf {
                version: 300,
                pages: vec![{
                    let mut bytes = other.bytes().to_vec();
                    *bytes.last_mut().unwrap() ^= 1;
                    BASE64.encode(&bytes)
                }],
            },
        ];
        for (i, bad) in bad_lists.iter().enumerate() {
            let outcome = store
                .record_claim_with_shelf(&claim_a, bad, contact_a, now + 400 + i as u64)
                .unwrap();
            assert_eq!(
                outcome.claim,
                ClaimOutcome::Same,
                "claim still checked as before"
            );
            let got = store.shelf(contact_a, 0);
            assert_eq!(got.heard_ms, Some(now + 300), "bad list {i} dropped whole");
            assert_eq!(got.pages.len(), 1);
            assert_eq!(got.pages[0].header.bytes(), other.bytes());
        }
        // A conflict claim's list is dropped and the conflicted key keeps no new list.
        let shelf_b = PageShelf::from_headers(400, std::slice::from_ref(&other));
        let outcome = store
            .record_claim_with_shelf(&claim_b, &shelf_b, contact_b, now + 600)
            .unwrap();
        assert!(matches!(outcome.claim, ClaimOutcome::Conflict { .. }));
        assert!(store.shelf(contact_b, 0).page_key.is_none());
        assert!(store.shelf(contact_b, 0).pages.is_empty());
        assert_eq!(store.shelf(contact_a, 0).pages.len(), 1);
        let (newer, _, _) = signed_page(&signer, "newer", 8, now + 700, false);
        let after_conflict = PageShelf::from_headers(500, std::slice::from_ref(&newer));
        store
            .record_claim_with_shelf(&claim_a, &after_conflict, contact_a, now + 700)
            .unwrap();
        let got = store.shelf(contact_a, 0);
        assert_eq!(got.heard_ms, Some(now + 300));
        assert_eq!(got.pages[0].header.bytes(), other.bytes());
        // Blocking the page key removes its stored list; no list is kept after that.
        store.block(page_key).unwrap();
        assert!(store.shelf(contact_a, 0).page_key.is_none());
        assert!(store.shelf(contact_a, 0).pages.is_empty());
    }

    #[test]
    fn shelves_keep_1024_contacts_and_one_mib_oldest_first() {
        let state = TempState::new("shelflimits");
        let id = identity(25);
        let store = state.open(&id);
        let signer = SigningKey::from_seed([0x73; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let header = PageHeader::sign(
            &signer,
            &PageLabel::home(),
            1,
            1_800_000_000_000,
            0,
            false,
            "T",
            "",
            HTML.len() as u32,
            page_content_hash(HTML),
        )
        .unwrap();
        let contact_at = |i: usize| format!("{:064x}", i as u64 + 1).parse::<NodeId>().unwrap();
        {
            let mut inner = store.inner.lock().unwrap();
            for i in 0..=MAX_SHELVES {
                inner.shelves.insert(
                    contact_at(i),
                    ShelfEntry {
                        page_key,
                        version: 1,
                        heard_ms: i as u64,
                        headers: vec![header.clone()],
                    },
                );
            }
        }
        {
            let mut inner = store.inner.lock().unwrap();
            store.save_shelves(&mut inner).unwrap();
            assert_eq!(inner.shelves.len(), MAX_SHELVES);
            assert!(!inner.shelves.contains_key(&contact_at(0)));
            assert!(inner.shelves.contains_key(&contact_at(MAX_SHELVES)));
        }
        let reopened = state.open(&id);
        assert!(reopened.shelf(contact_at(0), 0).page_key.is_none());
        assert_eq!(
            reopened.shelf(contact_at(MAX_SHELVES), 0).heard_ms,
            Some(MAX_SHELVES as u64)
        );
        assert_eq!(reopened.shelf(contact_at(1), 0).pages.len(), 1);
        // 1 MiB cap: 400 contacts with eight maximal headers exceed it; oldest heard go.
        let state2 = TempState::new("shelfbytes");
        let store2 = state2.open(&identity(26));
        let big_signer = SigningKey::from_seed([0x74; 32]).unwrap();
        let big_key = PageKey::from_signing_key(&big_signer);
        let mut big_headers = Vec::new();
        for i in 0..8u64 {
            let label = format!("l{:031}", i);
            big_headers.push(
                PageHeader::sign(
                    &big_signer,
                    &shelf_label(&label),
                    i + 1,
                    1_800_000_000_000 + i,
                    0,
                    false,
                    &"T".repeat(80),
                    &"N".repeat(64),
                    1,
                    page_content_hash(b"x"),
                )
                .unwrap(),
            );
        }
        {
            let mut inner = store2.inner.lock().unwrap();
            for i in 0..400usize {
                inner.shelves.insert(
                    contact_at(i),
                    ShelfEntry {
                        page_key: big_key,
                        version: 1,
                        heard_ms: i as u64,
                        headers: big_headers.clone(),
                    },
                );
            }
            store2.save_shelves(&mut inner).unwrap();
            assert!(inner.shelves.len() < 400);
            assert!(!inner.shelves.contains_key(&contact_at(0)));
            assert!(inner.shelves.contains_key(&contact_at(399)));
        }
        let plain = read_sealed(
            &store2.shelves_path(),
            &identity(26),
            &shelves_label(&identity(26).id()),
            MAX_SHELVES_FILE_LIMIT,
        )
        .unwrap()
        .unwrap();
        assert!(plain.len() <= MAX_SHELVES_BYTES);
        let reopened2 = state2.open(&identity(26));
        assert_eq!(
            reopened2.shelf(contact_at(399), 0).pages.len(),
            8,
            "newest contact kept after reload"
        );
    }

    #[test]
    fn stopping_publishing_deletes_only_visit_copies_and_take_down_works_on_every_copy() {
        let state = TempState::new("visitcopies");
        let id = identity(27);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x72; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact = node(0xa1);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now, false);
        let (guide, guide_html, guide_hash) = signed_page(&signer, "guide", 5, now + 1, false);
        let (note, note_html, note_hash) = signed_page(&signer, "note", 5, now + 2, false);
        let (pass, pass_html, pass_hash) = signed_page(&signer, "pass", 5, now + 3, false);
        let shelf100 = PageShelf::from_headers(
            100,
            &[menu.clone(), guide.clone(), note.clone(), pass.clone()],
        );
        store
            .record_claim_with_shelf(&claim, &shelf100, contact, now)
            .unwrap();
        store
            .store_received_from(&menu, &menu_html, &menu_hash, now, contact)
            .unwrap();
        for (header, html, hash) in [
            (&guide, &guide_html, &guide_hash),
            (&note, &note_html, &note_hash),
            (&pass, &pass_html, &pass_hash),
        ] {
            store
                .store_received_visit(header, html, hash, now, contact)
                .unwrap();
        }
        assert!(store.is_visit(&page_key, &shelf_label("guide")));
        assert!(!store.is_visit(&page_key, &shelf_label("menu")));
        // Passing on removes the visit mark; the copy then counts as a chat copy.
        assert!(
            store
                .clear_visit(&page_key, &shelf_label("pass"))
                .unwrap()
                .is_some()
        );
        assert!(!store.is_visit(&page_key, &shelf_label("pass")));
        // Stopping publishing (page leaves the list): visit copies go, chat copies stay.
        let shelf101 = PageShelf::from_headers(101, &[menu.clone(), note.clone()]);
        store
            .record_claim_with_shelf(&claim, &shelf101, contact, now + 10)
            .unwrap();
        assert!(
            store
                .read(&page_key, &shelf_label("guide"))
                .unwrap()
                .page
                .is_none(),
            "visit copy of a page that left the list is deleted"
        );
        assert!(
            store
                .read(&page_key, &shelf_label("menu"))
                .unwrap()
                .page
                .is_some()
        );
        assert!(
            store
                .read(&page_key, &shelf_label("pass"))
                .unwrap()
                .page
                .is_some(),
            "copy whose visit mark was removed by passing on stays"
        );
        // Take-down notices on the list work on every copy: visit and chat.
        let (note_gone, _, _) = signed_page(&signer, "note", 7, now + 20, true);
        let (menu_gone, _, _) = signed_page(&signer, "menu", 7, now + 20, true);
        let shelf102 = PageShelf::from_headers(102, &[note_gone.clone(), menu_gone.clone()]);
        store
            .record_claim_with_shelf(&claim, &shelf102, contact, now + 20)
            .unwrap();
        for label in ["note", "menu"] {
            let read = store.read(&page_key, &shelf_label(label)).unwrap();
            let page = read.page.unwrap();
            assert!(page.header.gone, "{label} taken down");
            assert!(read.html.is_none(), "{label} HTML deleted");
            assert_eq!(page.header.page_version, 7);
        }
        let old_html = state
            .dir
            .join(format!("pages/{}_{}.5.html", page_key, "note"));
        assert!(!old_html.exists());
        let old_html = state
            .dir
            .join(format!("pages/{}_{}.5.html", page_key, "menu"));
        assert!(!old_html.exists());
    }

    #[test]
    fn full_store_drops_visit_copies_before_chat_copies() {
        let state = TempState::new("visitfull");
        let id = identity(28);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x75; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        for i in 0..MAX_RECEIVED_PAGES {
            let sender = node(0x30 + (i / MAX_PAGES_PER_SENDER) as u8);
            let label = format!("p{}", i);
            let (header, html, hash) = signed_page(&signer, &label, 1, now + i as u64, false);
            if i % 20 == 0 {
                store
                    .store_received_visit(&header, &html, &hash, now, sender)
                    .unwrap();
            } else {
                store
                    .store_received_from(&header, &html, &hash, now, sender)
                    .unwrap();
            }
        }
        let (new1, html1, hash1) = signed_page(&signer, "new1", 1, now + 1000, false);
        store
            .store_received_from(&new1, &html1, &hash1, now, node(0x40))
            .unwrap();
        assert!(
            store
                .read(&page_key, &shelf_label("p0"))
                .unwrap()
                .page
                .is_none(),
            "oldest visit copy goes first"
        );
        assert!(
            store
                .read(&page_key, &shelf_label("p1"))
                .unwrap()
                .page
                .is_some(),
            "an older chat copy stays"
        );
        assert!(
            store
                .read(&page_key, &shelf_label("p20"))
                .unwrap()
                .page
                .is_some()
        );
        let (new2, html2, hash2) = signed_page(&signer, "new2", 1, now + 1001, false);
        store
            .store_received_from(&new2, &html2, &hash2, now, node(0x41))
            .unwrap();
        assert!(
            store
                .read(&page_key, &shelf_label("p20"))
                .unwrap()
                .page
                .is_none(),
            "next visit copy goes before any chat copy"
        );
        assert!(
            store
                .read(&page_key, &shelf_label("p1"))
                .unwrap()
                .page
                .is_some()
        );
    }

    #[test]
    fn restart_keeps_marks_version_and_received_lists() {
        let author_state = TempState::new("restart-author");
        let author_id = identity(29);
        let author = author_state.open(&author_id);
        let now = 1_800_000_000_000u64;
        let out = author
            .publish_with_share("menu", "Menu", "Aman", 0, HTML, now, Some(true))
            .unwrap();
        let version = author.shelf_version();
        let page_key = out.header.page_key;
        let author2 = author_state.open(&author_id);
        assert_eq!(author2.shelf_version(), version);
        let view = author2
            .read(&page_key, &shelf_label("menu"))
            .unwrap()
            .page
            .unwrap();
        assert!(view.shared && view.own);
        let (_, shelf2) = author2.own_claim_and_shelf(node(0x99), now + 10).unwrap();
        assert_eq!(shelf2.version, version);
        let headers = shelf2.verify(&page_key).unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].bytes(), out.header.bytes());
        // Visitor side: received list and visit mark survive a restart.
        let visitor_state = TempState::new("restart-visitor");
        let visitor_id = identity(30);
        let visitor = visitor_state.open(&visitor_id);
        let signer = SigningKey::from_seed([0x76; 32]).unwrap();
        let visitor_key = PageKey::from_signing_key(&signer);
        let contact = node(0xa1);
        let claim = PageClaim::sign(&signer, contact);
        let (contact_header, html, hash) = signed_page(&signer, "menu", 5, now, false);
        let shelf = PageShelf::from_headers(100, std::slice::from_ref(&contact_header));
        visitor
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        visitor
            .store_received_visit(&contact_header, &html, &hash, now, contact)
            .unwrap();
        let visitor2 = visitor_state.open(&visitor_id);
        let got = visitor2.shelf(contact, 0);
        assert_eq!(got.page_key, Some(visitor_key));
        assert_eq!(got.heard_ms, Some(now));
        assert_eq!(got.pages.len(), 1);
        assert_eq!(got.pages[0].header.bytes(), contact_header.bytes());
        assert_eq!(got.pages[0].have, contact_header.page_version);
        assert!(visitor2.is_visit(&visitor_key, &shelf_label("menu")));
    }

    #[test]
    fn block_and_forget_remove_the_list_and_visit_copies() {
        let state = TempState::new("blocklist");
        let id = identity(31);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x77; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact = node(0xa1);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now, false);
        let (guide, guide_html, guide_hash) = signed_page(&signer, "guide", 5, now + 1, false);
        let shelf = PageShelf::from_headers(100, &[menu.clone(), guide.clone()]);
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        store
            .store_received_from(&menu, &menu_html, &menu_hash, now, contact)
            .unwrap();
        store
            .store_received_visit(&guide, &guide_html, &guide_hash, now, contact)
            .unwrap();
        // Berger/removal of a contact deletes their list and visit copies; chat copies stay.
        assert!(store.forget_contact(contact).unwrap().is_some());
        assert!(store.shelf(contact, 0).page_key.is_none());
        assert!(store.shelf(contact, 0).pages.is_empty());
        assert!(
            store
                .read(&page_key, &shelf_label("guide"))
                .unwrap()
                .page
                .is_none()
        );
        assert!(
            store
                .read(&page_key, &shelf_label("menu"))
                .unwrap()
                .page
                .is_some()
        );
        assert_eq!(store.forget_contact(contact).unwrap(), None);
        // Blocking a page key removes its list too.
        let state2 = TempState::new("blocklist2");
        let store2 = state2.open(&identity(32));
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now, false);
        let (guide, guide_html, guide_hash) = signed_page(&signer, "guide", 5, now + 1, false);
        store2
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        store2
            .store_received_visit(&guide, &guide_html, &guide_hash, now, contact)
            .unwrap();
        store2
            .store_received_from(&menu, &menu_html, &menu_hash, now, contact)
            .unwrap();
        store2.block(page_key).unwrap();
        assert!(store2.shelf(contact, 0).page_key.is_none());
        assert_eq!(store2.space().count, 0);
    }

    #[test]
    fn visit_asks_are_fresh_replaced_by_page_expire_and_survive_restart() {
        let state = TempState::new("asks");
        let id = identity(40);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x78; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact = node(0xa1);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now, false);
        let (menu6, _, _) = signed_page(&signer, "menu", 6, now + 1, false);
        let (menu_gone, _, _) = signed_page(&signer, "menu", 7, now + 2, true);
        let (menu8, _, _) = signed_page(&signer, "menu", 8, now + 3, false);
        let shelf5 = PageShelf::from_headers(100, std::slice::from_ref(&menu));
        store
            .record_claim_with_shelf(&claim, &shelf5, contact, now)
            .unwrap();
        // Same ask within a minute is Fresh; after the minute it is sent again.
        let first = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 10)
            .unwrap();
        let AskStartOutcome::Send {
            asked_ms,
            track: true,
            have: 0,
            ..
        } = first
        else {
            panic!("first ask should send: {first:?}");
        };
        store
            .record_page_ask_sent(contact, asked_ms, "nearby", now + 10)
            .unwrap();
        let fresh = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 20_000)
            .unwrap();
        assert!(matches!(fresh, AskStartOutcome::Fresh { .. }));
        assert_eq!(
            store.shelf(contact, now + 20_000).ask.unwrap().asked_ms,
            asked_ms
        );
        let again = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 61_000)
            .unwrap();
        let AskStartOutcome::Send {
            asked_ms: asked2,
            track: true,
            ..
        } = again
        else {
            panic!("ask after a minute should send");
        };
        assert_eq!(asked2, now + 61_000);
        store
            .record_page_ask_sent(contact, asked2, "internet", now + 61_000)
            .unwrap();
        // Asking for the list rides beside a page ask and does not replace it.
        let list_ask = store.start_page_ask(contact, None, now + 70_000).unwrap();
        assert!(
            matches!(list_ask, AskStartOutcome::Send { label: None, track: false, asked_ms: a, .. } if a == asked2),
            "{list_ask:?}"
        );
        let ask = store.shelf(contact, now + 70_000).ask.unwrap();
        assert_eq!(ask.label, Some(shelf_label("menu")));
        assert_eq!(ask.asked_ms, asked2);
        let list_fresh = store.start_page_ask(contact, None, now + 90_000).unwrap();
        assert!(matches!(list_fresh, AskStartOutcome::Fresh { .. }));
        // Another page replaces the open page ask.
        let other = store
            .start_page_ask(contact, Some(shelf_label("guide")), now + 80_000)
            .unwrap();
        assert!(
            matches!(other, AskStartOutcome::Send { label: Some(ref l), track: true, .. } if l.as_str() == "guide")
        );
        assert_eq!(
            store.shelf(contact, now + 80_000).ask.unwrap().label,
            Some(shelf_label("guide"))
        );
        // A list asking for guide (absent) sets not_published and keeps the ask.
        let empty = PageShelf::from_headers(101, &[]);
        let outcome = store
            .record_claim_with_shelf(&claim, &empty, contact, now + 81_000)
            .unwrap();
        assert!(outcome.revision.is_some());
        let ask = store.shelf(contact, now + 81_000).ask.unwrap();
        assert_eq!(ask.problem.as_deref(), Some("not_published"));
        // The ask for a held version ends when the list shows nothing newer.
        let state2 = TempState::new("asks-have");
        let store2 = state2.open(&identity(41));
        store2
            .record_claim_with_shelf(&claim, &shelf5, contact, now)
            .unwrap();
        store2
            .store_received_visit(&menu, &menu_html, &menu_hash, now, contact)
            .unwrap();
        let held = store2
            .start_page_ask(contact, Some(shelf_label("menu")), now + 10)
            .unwrap();
        assert!(
            matches!(
                held,
                AskStartOutcome::Send {
                    label: Some(_),
                    have: 5,
                    track: true,
                    ..
                }
            ),
            "{held:?}"
        );
        let lower = PageShelf::from_headers(50, &[]);
        store2
            .record_claim_with_shelf(&claim, &lower, contact, now + 15)
            .unwrap();
        let still = store2
            .shelf(contact, now + 15)
            .ask
            .expect("lower list keeps ask");
        assert_eq!(still.problem, None, "lower list is ignored for the ask");
        let same = PageShelf::from_headers(100, std::slice::from_ref(&menu));
        store2
            .record_claim_with_shelf(&claim, &same, contact, now + 20)
            .unwrap();
        assert!(store2.shelf(contact, now + 20).ask.is_none());
        // A newer header keeps the ask open and clears an old problem; gone sets it.
        let open = store2
            .start_page_ask(contact, Some(shelf_label("menu")), now + 100)
            .unwrap();
        assert!(matches!(open, AskStartOutcome::Send { .. }));
        store2
            .ask_set_problem(contact, Some(&shelf_label("menu")), "damaged", now + 110)
            .unwrap();
        assert_eq!(
            store2
                .shelf(contact, now + 110)
                .ask
                .unwrap()
                .problem
                .as_deref(),
            Some("damaged")
        );
        let newer = PageShelf::from_headers(101, std::slice::from_ref(&menu6));
        store2
            .record_claim_with_shelf(&claim, &newer, contact, now + 120)
            .unwrap();
        let ask = store2.shelf(contact, now + 120).ask.unwrap();
        assert_eq!(ask.problem, None);
        let gone = PageShelf::from_headers(102, std::slice::from_ref(&menu_gone));
        store2
            .record_claim_with_shelf(&claim, &gone, contact, now + 130)
            .unwrap();
        assert_eq!(
            store2
                .shelf(contact, now + 130)
                .ask
                .unwrap()
                .problem
                .as_deref(),
            Some("not_published")
        );
        let live_again = PageShelf::from_headers(103, std::slice::from_ref(&menu8));
        store2
            .record_claim_with_shelf(&claim, &live_again, contact, now + 140)
            .unwrap();
        let ask = store2.shelf(contact, now + 140).ask.unwrap();
        assert_eq!(ask.problem, None);
        // An expired ask (7 days) is not shown by page_shelf and is pruned on next use.
        let expiry = now + 100 + PAGE_ASK_TTL_MS;
        assert!(store2.shelf(contact, expiry - 1).ask.is_some());
        assert_eq!(store2.shelf(contact, expiry).ask, None);
        assert!(store2.ask_retry_ready(contact, expiry).unwrap().is_none());
        // Open ask survives a restart.
        let state3 = TempState::new("ask-restart");
        let store3 = state3.open(&identity(42));
        store3
            .record_claim_with_shelf(&claim, &shelf5, contact, now)
            .unwrap();
        let ask = store3
            .start_page_ask(contact, Some(shelf_label("menu")), now + 500)
            .unwrap();
        assert!(matches!(ask, AskStartOutcome::Send { .. }));
        store3
            .record_page_ask_sent(contact, now + 500, "nearby", now + 500)
            .unwrap();
        let reopened = state3.open(&identity(42));
        let ask = reopened.shelf(contact, now + 600).ask.unwrap();
        assert_eq!(ask.label, Some(shelf_label("menu")));
        assert_eq!(ask.sent, "nearby");
        assert_eq!(ask.asked_ms, now + 500);
        assert_eq!(page_key, menu.page_key);
    }

    #[test]
    fn visit_ask_retries_at_most_three_and_open_asks_stay_at_32() {
        let state = TempState::new("askretry");
        let id = identity(43);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x79; 32]).unwrap();
        let contact = node(0xa2);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, _, _) = signed_page(&signer, "menu", 5, now, false);
        let shelf = PageShelf::from_headers(100, &[menu]);
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        let first = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 1000)
            .unwrap();
        let AskStartOutcome::Send { asked_ms, .. } = first else {
            panic!("ask should send");
        };
        store
            .record_page_ask_sent(contact, asked_ms, "nearby", now + 1000)
            .unwrap();
        // Not before 60 s; then three repeats, 60 s apart.
        assert!(
            store
                .ask_retry_ready(contact, now + 1000 + 59_999)
                .unwrap()
                .is_none()
        );
        for repeat in 0..3u64 {
            let at = now + 1000 + 60_000 * (repeat + 1);
            let retry = store
                .ask_retry_ready(contact, at)
                .unwrap()
                .expect("retry due");
            assert_eq!(retry.label, Some(shelf_label("menu")));
            assert_eq!(retry.have, 0);
            assert_eq!(retry.asked_ms, asked_ms);
            store
                .record_page_ask_retry_sent(contact, asked_ms, "internet", at)
                .unwrap();
        }
        assert!(
            store
                .ask_retry_ready(contact, now + 1000 + 60_000 * 4)
                .unwrap()
                .is_none()
        );
        // A problem stops retries until the next tap.
        let second = store
            .start_page_ask(contact, Some(shelf_label("guide")), now + 500_000)
            .unwrap();
        let AskStartOutcome::Send {
            asked_ms: asked2, ..
        } = second
        else {
            panic!("ask should send");
        };
        store
            .record_page_ask_sent(contact, asked2, "nearby", now + 500_000)
            .unwrap();
        store
            .ask_set_problem(
                contact,
                Some(&shelf_label("guide")),
                "space_full",
                now + 500_100,
            )
            .unwrap();
        assert!(
            store
                .ask_retry_ready(contact, now + 700_000)
                .unwrap()
                .is_none()
        );
        // At most 32 open asks: the oldest is dropped first.
        let state2 = TempState::new("askcap");
        let store2 = state2.open(&identity(44));
        for i in 0..33u8 {
            let at = now + 1_000_000 + u64::from(i) * 10;
            store2
                .start_page_ask(node(0x10 + i), None, at.max(now))
                .unwrap();
        }
        let kept: Vec<_> = (0..33u8)
            .filter(|i| store2.shelf(node(0x10 + *i), now + 2_000_000).ask.is_some())
            .collect();
        assert_eq!(kept.len(), 32);
        assert!(!kept.contains(&0), "the oldest open ask is dropped");
        assert!(kept.contains(&32));
        let reopened = state2.open(&identity(44));
        assert_eq!(
            (0..33u8)
                .filter(|i| reopened
                    .shelf(node(0x10 + *i), now + 2_000_000)
                    .ask
                    .is_some())
                .count(),
            32
        );
    }

    #[test]
    fn visit_offer_must_fit_open_ask_contact_key_and_label() {
        let state = TempState::new("offerfits");
        let id = identity(45);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x7a; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let other_key = PageKey::from_signing_key(&SigningKey::from_seed([0x7b; 32]).unwrap());
        let contact = node(0xa3);
        let other_contact = node(0xa4);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, _, _) = signed_page(&signer, "menu", 5, now, false);
        let shelf = PageShelf::from_headers(100, &[menu]);
        // No open ask: nothing fits.
        assert!(!store.visit_offer_fits(contact, page_key, &shelf_label("menu"), now));
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        let ask = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 10)
            .unwrap();
        let AskStartOutcome::Send { asked_ms, .. } = ask else {
            panic!("ask should send");
        };
        assert!(store.visit_offer_fits(contact, page_key, &shelf_label("menu"), now + 20));
        assert!(!store.visit_offer_fits(contact, page_key, &shelf_label("guide"), now + 20));
        assert!(!store.visit_offer_fits(contact, other_key, &shelf_label("menu"), now + 20));
        assert!(!store.visit_offer_fits(other_contact, page_key, &shelf_label("menu"), now + 20));
        assert!(!store.visit_offer_fits(
            contact,
            page_key,
            &shelf_label("menu"),
            now + 10 + PAGE_ASK_TTL_MS
        ));
        store
            .ask_set_problem(contact, Some(&shelf_label("menu")), "damaged", now + 30)
            .unwrap();
        assert!(!store.visit_offer_fits(contact, page_key, &shelf_label("menu"), now + 40));
        // Completing the ask needs the same label; then nothing fits.
        assert_eq!(
            store
                .ask_complete(other_contact, &shelf_label("menu"), now + 50)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .ask_complete(contact, &shelf_label("guide"), now + 50)
                .unwrap(),
            None
        );
        assert!(
            store
                .ask_complete(contact, &shelf_label("menu"), now + 50)
                .unwrap()
                .is_some()
        );
        assert!(!store.visit_offer_fits(contact, page_key, &shelf_label("menu"), now + 60));
        assert!(store.shelf(contact, now + 60).ask.is_none());
        // Forget removes an ask and the list.
        let ask = store
            .start_page_ask(contact, Some(shelf_label("menu")), now + 100)
            .unwrap();
        assert!(matches!(ask, AskStartOutcome::Send { .. }));
        assert!(store.forget_contact(contact).unwrap().is_some());
        assert!(store.shelf(contact, now + 110).ask.is_none());
        assert!(!store.visit_offer_fits(contact, page_key, &shelf_label("menu"), now + 110));
        let _ = asked_ms;
    }

    #[test]
    fn ahead_candidate_newest_first_tries_six_hours_and_restart() {
        let state = TempState::new("aheadcand");
        let id = identity(46);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x7c; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact = node(0xa5);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now + 100, false);
        let (guide, guide_html, guide_hash) = signed_page(&signer, "guide", 5, now, false);
        assert_eq!(page_key, menu.page_key);
        let shelf = PageShelf::from_headers(100, &[menu.clone(), guide.clone()]);
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        // Newest publish first.
        let candidate = store.ahead_candidate(contact, now + 1).unwrap();
        assert_eq!(candidate.label, shelf_label("menu"));
        assert_eq!(candidate.have, 0);
        assert_eq!(candidate.version, 5);
        let AskStartOutcome::Send { asked_ms, .. } = store
            .begin_ahead_ask(contact, &candidate, now + 2)
            .unwrap()
            .expect("ahead ask starts")
        else {
            panic!("ahead ask should send");
        };
        store
            .record_ahead_ask_sent(contact, asked_ms, "nearby", now + 2)
            .unwrap();
        assert_eq!(store.ahead_try_count(contact, &shelf_label("menu")), 1);
        assert!(store.ahead_ask_open(contact, now + 3));
        // While the ahead ask waits unanswered, no second one starts and its ask is hidden.
        assert!(store.ahead_candidate(contact, now + 3).is_none());
        assert!(store.shelf(contact, now + 3).ask.is_none());
        // A list answer with the newer live page keeps the ahead ask answered (hidden).
        let shelf101 = PageShelf::from_headers(101, &[menu.clone(), guide.clone()]);
        store
            .record_claim_with_shelf(&claim, &shelf101, contact, now + 10)
            .unwrap();
        assert!(store.ahead_ask_open(contact, now + 11));
        assert!(store.shelf(contact, now + 11).ask.is_none());
        // Six hours apart before the same version is tried again.
        assert!(
            store
                .ahead_candidate(contact, now + 2 + AHEAD_TRY_GAP_MS - 1)
                .is_none()
        );
        let due = now + 2 + AHEAD_TRY_GAP_MS;
        let candidate2 = store.ahead_candidate(contact, due).unwrap();
        assert_eq!(candidate2.label, shelf_label("menu"));
        assert_eq!(candidate2.version, 5);
        let AskStartOutcome::Send {
            asked_ms: asked2, ..
        } = store
            .begin_ahead_ask(contact, &candidate2, due)
            .unwrap()
            .unwrap()
        else {
            panic!("second ahead ask should send");
        };
        store
            .record_ahead_ask_sent(contact, asked2, "internet", due)
            .unwrap();
        assert_eq!(store.ahead_try_count(contact, &shelf_label("menu")), 2);
        // 30 seconds between ahead asks over the internet, in all.
        assert!(!store.ahead_internet_ready(due + AHEAD_INTERNET_GAP_MS - 1));
        assert!(store.ahead_internet_ready(due + AHEAD_INTERNET_GAP_MS));
        // Tries, answered state and internet spacing survive a restart.
        let reopened = state.open(&id);
        assert_eq!(reopened.ahead_try_count(contact, &shelf_label("menu")), 2);
        assert!(reopened.ahead_ask_open(contact, due + 1));
        assert!(reopened.ahead_candidate(contact, due + 1).is_none());
        assert!(!reopened.ahead_internet_ready(due + 1));
        assert!(reopened.ahead_internet_ready(due + AHEAD_INTERNET_GAP_MS));
        // Answer the second try with the list, then the third try.
        let shelf102 = PageShelf::from_headers(102, &[menu.clone(), guide.clone()]);
        reopened
            .record_claim_with_shelf(&claim, &shelf102, contact, due + 5)
            .unwrap();
        let due2 = due + AHEAD_TRY_GAP_MS;
        let candidate3 = reopened.ahead_candidate(contact, due2).unwrap();
        let AskStartOutcome::Send {
            asked_ms: asked3, ..
        } = reopened
            .begin_ahead_ask(contact, &candidate3, due2)
            .unwrap()
            .unwrap()
        else {
            panic!("third ahead ask should send");
        };
        reopened
            .record_ahead_ask_sent(contact, asked3, "nearby", due2)
            .unwrap();
        assert_eq!(reopened.ahead_try_count(contact, &shelf_label("menu")), 3);
        let shelf103 = PageShelf::from_headers(103, &[menu.clone(), guide.clone()]);
        reopened
            .record_claim_with_shelf(&claim, &shelf103, contact, due2 + 5)
            .unwrap();
        // Past three tries for this version, the next listed page is loaded instead.
        let due3 = due2 + AHEAD_TRY_GAP_MS;
        let next = reopened.ahead_candidate(contact, due3).unwrap();
        assert_eq!(next.label, shelf_label("guide"));
        assert_eq!(next.have, 0);
        // A newer version of the same page gets fresh tries at once.
        let (menu6, _, _) = signed_page(&signer, "menu", 6, now + 500, false);
        let shelf104 = PageShelf::from_headers(104, &[menu6.clone(), guide.clone()]);
        reopened
            .record_claim_with_shelf(&claim, &shelf104, contact, due3 + 5)
            .unwrap();
        let fresh = reopened.ahead_candidate(contact, due3 + 6).unwrap();
        assert_eq!(fresh.label, shelf_label("menu"));
        assert_eq!(fresh.version, 6);
        // A copy arriving while the ahead ask is open is marked ahead and readable.
        reopened
            .store_received_visit(&menu, &menu_html, &menu_hash, due3 + 7, contact)
            .unwrap();
        assert!(reopened.is_ahead_copy(&page_key, &shelf_label("menu")));
        assert_eq!(
            reopened
                .read(&page_key, &shelf_label("menu"))
                .unwrap()
                .html
                .as_deref(),
            Some(menu_html.as_slice())
        );
        // A page for another label arriving while the ask is for menu is a plain visit copy.
        reopened
            .store_received_visit(&guide, &guide_html, &guide_hash, due3 + 8, contact)
            .unwrap();
        assert!(!reopened.is_ahead_copy(&page_key, &shelf_label("guide")));
    }

    #[test]
    fn ahead_asks_limit_four_open_taps_replace_and_block_clears_tries() {
        let state = TempState::new("aheadlimits");
        let id = identity(47);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let mut contacts = Vec::new();
        for i in 0..5u8 {
            let signer = SigningKey::from_seed([0x80 + i; 32]).unwrap();
            let contact = node(0xb0 + i);
            let claim = PageClaim::sign(&signer, contact);
            let label = "menu";
            let (header, _, _) = signed_page(&signer, label, 5, now + u64::from(i), false);
            let shelf = PageShelf::from_headers(100, std::slice::from_ref(&header));
            store
                .record_claim_with_shelf(&claim, &shelf, contact, now)
                .unwrap();
            contacts.push((contact, signer, header));
        }
        // Four ahead asks may be open in all.
        for (i, (contact, _, _)) in contacts.iter().take(4).enumerate() {
            let candidate = store.ahead_candidate(*contact, now + 10).unwrap();
            let AskStartOutcome::Send { asked_ms, .. } = store
                .begin_ahead_ask(*contact, &candidate, now + 10)
                .unwrap()
                .unwrap()
            else {
                panic!("ahead ask {i} should start");
            };
            store
                .record_ahead_ask_sent(*contact, asked_ms, "nearby", now + 10)
                .unwrap();
        }
        let fifth = contacts[4].0;
        assert!(
            store.ahead_candidate(fifth, now + 11).is_none(),
            "fifth ahead ask refused while four are open"
        );
        let candidate = AheadCandidate {
            label: shelf_label("menu"),
            have: 0,
            version: 5,
        };
        assert!(
            store
                .begin_ahead_ask(fifth, &candidate, now + 11)
                .unwrap()
                .is_none()
        );
        // Completing one ask frees a place.
        assert!(
            store
                .ask_complete(contacts[0].0, &shelf_label("menu"), now + 12)
                .unwrap()
                .is_some()
        );
        assert!(store.ahead_candidate(fifth, now + 13).is_some());

        // A tap on the same page replaces the hidden ahead ask with an ordinary one.
        let (contact, signer, header) = &contacts[1];
        let shelf = PageShelf::from_headers(101, std::slice::from_ref(header));
        store
            .record_claim_with_shelf(
                &PageClaim::sign(signer, *contact),
                &shelf,
                *contact,
                now + 20,
            )
            .unwrap();
        assert!(store.ahead_ask_open(*contact, now + 21));
        let tap = store
            .start_page_ask(*contact, Some(shelf_label("menu")), now + 22)
            .unwrap();
        assert!(
            matches!(
                tap,
                AskStartOutcome::Send {
                    label: Some(_),
                    track: true,
                    ..
                }
            ),
            "{tap:?}"
        );
        assert!(!store.ahead_ask_open(*contact, now + 23));
        assert_eq!(
            store.shelf(*contact, now + 23).ask.unwrap().label,
            Some(shelf_label("menu"))
        );
        // A tap on another page replaces the ahead ask as well.
        let signer2 = SigningKey::from_seed([0x8a; 32]).unwrap();
        let contact2 = node(0xb8);
        let claim2 = PageClaim::sign(&signer2, contact2);
        let (menu, menu_html, menu_hash) = signed_page(&signer2, "menu", 5, now + 2, false);
        let (other, other_html, other_hash) = signed_page(&signer2, "guide", 5, now + 1, false);
        let shelf2 = PageShelf::from_headers(100, &[menu.clone(), other.clone()]);
        store
            .record_claim_with_shelf(&claim2, &shelf2, contact2, now)
            .unwrap();
        let candidate = store.ahead_candidate(contact2, now + 30).unwrap();
        assert_eq!(candidate.label, shelf_label("menu"));
        let AskStartOutcome::Send { asked_ms, .. } = store
            .begin_ahead_ask(contact2, &candidate, now + 30)
            .unwrap()
            .unwrap()
        else {
            panic!("ahead ask should start");
        };
        store
            .record_ahead_ask_sent(contact2, asked_ms, "nearby", now + 30)
            .unwrap();
        let shelf2b = PageShelf::from_headers(101, &[menu.clone(), other.clone()]);
        store
            .record_claim_with_shelf(&claim2, &shelf2b, contact2, now + 31)
            .unwrap();
        assert!(store.ahead_ask_open(contact2, now + 32));
        let tap = store
            .start_page_ask(contact2, Some(shelf_label("guide")), now + 33)
            .unwrap();
        assert!(
            matches!(tap, AskStartOutcome::Send { label: Some(ref l), track: true, .. } if l.as_str() == "guide"),
            "{tap:?}"
        );
        assert!(!store.ahead_ask_open(contact2, now + 34));
        assert_eq!(
            store.shelf(contact2, now + 34).ask.unwrap().label,
            Some(shelf_label("guide"))
        );
        // The old menu copy received as an ordinary visit is not an ahead copy now.
        store
            .store_received_visit(&menu, &menu_html, &menu_hash, now + 35, contact2)
            .unwrap();
        assert!(!store.is_ahead_copy(&PageKey::from_signing_key(&signer2), &shelf_label("menu")));
        // Blocking the page key clears tries and the open ask.
        let page_key2 = PageKey::from_signing_key(&signer2);
        store.block(page_key2).unwrap();
        assert_eq!(store.ahead_try_count(contact2, &shelf_label("menu")), 0);
        assert!(!store.ahead_ask_open(contact2, now + 36));
        // Forgetting a contact clears tries and the open ask.
        assert!(store.forget_contact(contacts[2].0).unwrap().is_some());
        assert_eq!(
            store.ahead_try_count(contacts[2].0, &shelf_label("menu")),
            0
        );
        assert!(!store.ahead_ask_open(contacts[2].0, now + 37));
        let _ = (other_html, other_hash);
    }

    #[test]
    fn ahead_asks_are_capped_at_twelve_per_contact_per_hour_across_versions_and_restart() {
        let state = TempState::new("aheadrate");
        let id = identity(50);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0xa1; 32]).unwrap();
        let contact = node(0xd1);
        let claim = PageClaim::sign(&signer, contact);
        let try_start = |store: &PageStore, version: u64, at: u64| {
            let (header, _, _) = signed_page(&signer, "menu", version, now + version, false);
            let shelf = PageShelf::from_headers(1000 + version, std::slice::from_ref(&header));
            store
                .record_claim_with_shelf(&claim, &shelf, contact, at)
                .unwrap();
            let Some(candidate) = store.ahead_candidate(contact, at) else {
                return false;
            };
            match store.begin_ahead_ask(contact, &candidate, at).unwrap() {
                Some(AskStartOutcome::Send { asked_ms, .. }) => {
                    store
                        .record_ahead_ask_sent(contact, asked_ms, "nearby", at)
                        .unwrap();
                    true
                }
                _ => false,
            }
        };
        for version in 1..=12u64 {
            assert!(
                try_start(&store, version, now + version),
                "version {version}"
            );
        }
        // A higher version in the 13th answer does not hand out another ask.
        assert!(!try_start(&store, 13, now + 13), "13th ahead ask started");
        // Other contacts are not affected by this contact's cap.
        let other_signer = SigningKey::from_seed([0xa2; 32]).unwrap();
        let other_contact = node(0xd2);
        let other_claim = PageClaim::sign(&other_signer, other_contact);
        let (other_header, _, _) = signed_page(&other_signer, "menu", 1, now + 1, false);
        let other_shelf = PageShelf::from_headers(2001, std::slice::from_ref(&other_header));
        store
            .record_claim_with_shelf(&other_claim, &other_shelf, other_contact, now + 14)
            .unwrap();
        let other_candidate = store.ahead_candidate(other_contact, now + 14).unwrap();
        assert!(matches!(
            store
                .begin_ahead_ask(other_contact, &other_candidate, now + 14)
                .unwrap(),
            Some(AskStartOutcome::Send { .. })
        ));
        // A restart does not hand out a new dozen before the hour is over.
        let reopened = state.open(&id);
        assert!(
            !try_start(&reopened, 14, now + 15),
            "restart reset the ahead rate"
        );
        // An hour after the first ask, asks are allowed again.
        let later = now + 3_600_000 + 20;
        assert!(
            try_start(&reopened, 15, later),
            "an hour later still capped"
        );
    }

    #[test]
    fn claims_past_the_rate_limit_ignore_lists_without_writing_files() {
        let state = TempState::new("claimratelist");
        let id = identity(51);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0xa3; 32]).unwrap();
        let contact = node(0xd3);
        let claim = PageClaim::sign(&signer, contact);
        let mut last_version = 0;
        for version in 1..=32u64 {
            let (header, _, _) = signed_page(&signer, "menu", version, now + version, false);
            let shelf = PageShelf::from_headers(3000 + version, std::slice::from_ref(&header));
            store
                .record_claim_with_shelf(&claim, &shelf, contact, now + version)
                .unwrap();
            last_version = 3000 + version;
        }
        assert_eq!(store.stored_shelf_version(contact), Some(last_version));
        let path = state.dir.join("pages/shelves.json");
        let before = fs::read(&path).unwrap();
        let (header, _, _) = signed_page(&signer, "menu", 33, now + 33, false);
        let shelf = PageShelf::from_headers(3033, std::slice::from_ref(&header));
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now + 33)
            .unwrap();
        assert_eq!(
            store.stored_shelf_version(contact),
            Some(last_version),
            "list past the claim rate limit was applied"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "list past the claim rate limit wrote the shelves file"
        );
    }

    #[test]
    fn ahead_full_half_refuses_without_evicting_and_leaves_chat_and_visit_copies() {
        let state = TempState::new("aheadhalf");
        let id = identity(48);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        // An ordinary chat copy and an ordinary visit copy (not ahead).
        let chat_signer = SigningKey::from_seed([0x91; 32]).unwrap();
        let (chat, chat_html, chat_hash) = signed_page(&chat_signer, "chat", 1, now, false);
        let chat_key = chat.page_key;
        store
            .store_received_from(&chat, &chat_html, &chat_hash, now, node(0xc1))
            .unwrap();
        let visit_signer = SigningKey::from_seed([0x92; 32]).unwrap();
        let (visit, visit_html, visit_hash) =
            signed_page(&visit_signer, "visit", 1, now + 1, false);
        let visit_key = visit.page_key;
        store
            .store_received_visit(&visit, &visit_html, &visit_hash, now, node(0xc2))
            .unwrap();
        assert!(!store.is_ahead_copy(&chat_key, &shelf_label("chat")));
        assert!(!store.is_ahead_copy(&visit_key, &shelf_label("visit")));
        assert!(store.is_visit(&visit_key, &shelf_label("visit")));
        // Fill the ahead half directly (120 unopened ahead copies).
        let ahead_signer = SigningKey::from_seed([0x93; 32]).unwrap();
        let ahead_key = PageKey::from_signing_key(&ahead_signer);
        let sender = node(0xc3);
        {
            let mut inner = store.inner.lock().unwrap();
            for i in 0..MAX_AHEAD_PAGES {
                let (header, _, _) =
                    signed_page(&ahead_signer, &format!("p{i}"), 1, now + i as u64, false);
                inner.pages.insert(
                    (ahead_key, shelf_label(&format!("p{i}"))),
                    PageEntry {
                        header,
                        sender: Some(sender),
                        conflict: false,
                        claim: ClaimState::None,
                        shared: false,
                        visit: true,
                        ahead: true,
                    },
                );
            }
            store.save_index(&inner).unwrap();
        }
        // A missing page on a new contact's list is not asked for while the half is full.
        let target_signer = SigningKey::from_seed([0x94; 32]).unwrap();
        let target_contact = node(0xc4);
        let target_claim = PageClaim::sign(&target_signer, target_contact);
        let (target, target_html, target_hash) =
            signed_page(&target_signer, "target", 1, now + 200, false);
        let target_key = target.page_key;
        let shelf = PageShelf::from_headers(100, std::slice::from_ref(&target));
        store
            .record_claim_with_shelf(&target_claim, &shelf, target_contact, now)
            .unwrap();
        assert!(store.ahead_candidate(target_contact, now + 201).is_none());
        // Even an ahead copy that arrives without room is refused without evicting anything.
        let forced = AheadCandidate {
            label: shelf_label("target"),
            have: 0,
            version: 1,
        };
        let AskStartOutcome::Send { asked_ms, .. } = store
            .begin_ahead_ask(target_contact, &forced, now + 202)
            .unwrap()
            .unwrap()
        else {
            panic!("forced ahead ask should start");
        };
        store
            .record_ahead_ask_sent(target_contact, asked_ms, "nearby", now + 202)
            .unwrap();
        assert_eq!(
            store
                .store_received_visit(
                    &target,
                    &target_html,
                    &target_hash,
                    now + 203,
                    target_contact
                )
                .unwrap_err(),
            PageStoreError::SpaceFull
        );
        assert!(
            store
                .read(&target_key, &shelf_label("target"))
                .unwrap()
                .page
                .is_none()
        );
        assert_eq!(store.space().count, MAX_AHEAD_PAGES + 2);
        // The chat and visit copies are still here, untouched.
        assert!(
            store
                .read(&chat_key, &shelf_label("chat"))
                .unwrap()
                .page
                .is_some()
        );
        assert!(
            store
                .read(&visit_key, &shelf_label("visit"))
                .unwrap()
                .page
                .is_some()
        );
        // A chat copy arriving now still fits.
        let chat2_signer = SigningKey::from_seed([0x95; 32]).unwrap();
        let (chat2, chat2_html, chat2_hash) =
            signed_page(&chat2_signer, "chat2", 1, now + 210, false);
        store
            .store_received_from(&chat2, &chat2_html, &chat2_hash, now + 210, node(0xc5))
            .unwrap();
        assert!(
            store
                .read(&chat2.page_key, &shelf_label("chat2"))
                .unwrap()
                .page
                .is_some()
        );
        assert!(
            store
                .read(&chat_key, &shelf_label("chat"))
                .unwrap()
                .page
                .is_some()
        );
        assert!(
            store
                .read(&visit_key, &shelf_label("visit"))
                .unwrap()
                .page
                .is_some()
        );
    }

    #[test]
    fn ahead_ask_over_old_chat_copy_never_pushes_out_other_copies() {
        let state = TempState::new("aheadchat");
        let id = identity(52);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0xa1; 32]).unwrap();
        let contact = node(0xd1);
        let page_key = PageKey::from_signing_key(&signer);
        // An old version of the page came earlier in a chat from another sender.
        let (old, old_html, old_hash) = signed_page(&signer, "menu", 1, now, false);
        store
            .store_received_from(&old, &old_html, &old_hash, now, node(0xb1))
            .unwrap();
        // The contact already has the per-sender limit of 64 pages here: 57 chat copies
        // and 7 visit copies that are still on the contact's list.
        for i in 0..57 {
            let (header, html, hash) =
                signed_page(&signer, &format!("r{i}"), 1, now + 20 + i as u64, false);
            store
                .store_received_from(&header, &html, &hash, now + 20, contact)
                .unwrap();
        }
        let mut visit_headers = Vec::new();
        for i in 0..7 {
            let (header, html, hash) =
                signed_page(&signer, &format!("q{i}"), 1, now + 1 + i as u64, false);
            store
                .store_received_visit(&header, &html, &hash, now + 1, contact)
                .unwrap();
            visit_headers.push(header);
        }
        assert_eq!(store.space().count, MAX_PAGES_PER_SENDER + 1);
        // A newer version on the contact's list, asked for ahead.
        let claim = PageClaim::sign(&signer, contact);
        let (target, target_html, target_hash) = signed_page(&signer, "menu", 2, now + 300, false);
        let mut headers = vec![target.clone()];
        headers.extend(visit_headers);
        let shelf = PageShelf::from_headers(100, &headers);
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now + 301)
            .unwrap();
        let candidate = AheadCandidate {
            label: shelf_label("menu"),
            have: 0,
            version: 2,
        };
        let AskStartOutcome::Send { asked_ms, .. } = store
            .begin_ahead_ask(contact, &candidate, now + 302)
            .unwrap()
            .expect("ahead ask should start")
        else {
            panic!("ahead ask should send");
        };
        store
            .record_ahead_ask_sent(contact, asked_ms, "nearby", now + 302)
            .unwrap();
        assert!(store.ahead_ask_open(contact, now + 303));
        assert_eq!(store.ahead_try_count(contact, &shelf_label("menu")), 1);
        // The ahead copy is refused without evicting anyone, the chat and visit copies stay.
        assert_eq!(
            store
                .store_received_visit(&target, &target_html, &target_hash, now + 303, contact)
                .unwrap_err(),
            PageStoreError::SpaceFull
        );
        assert_eq!(store.space().count, MAX_PAGES_PER_SENDER + 1);
        let kept = store
            .read(&page_key, &shelf_label("menu"))
            .unwrap()
            .page
            .expect("old chat copy stays");
        assert_eq!(kept.header.page_version, 1);
        for i in 0..57 {
            assert!(
                store
                    .read(&page_key, &shelf_label(&format!("r{i}")))
                    .unwrap()
                    .page
                    .is_some(),
                "sender chat copy r{i} was pushed out"
            );
        }
        for i in 0..7 {
            assert!(
                store
                    .read(&page_key, &shelf_label(&format!("q{i}")))
                    .unwrap()
                    .page
                    .is_some(),
                "sender visit copy q{i} was pushed out"
            );
        }
        assert!(!store.is_visit(&page_key, &shelf_label("menu")));
    }

    #[test]
    fn ahead_flag_is_cleared_only_by_user_open_and_persists_restart() {
        let state = TempState::new("aheadopen");
        let id = identity(49);
        let store = state.open(&id);
        let now = 1_800_000_000_000u64;
        let signer = SigningKey::from_seed([0x96; 32]).unwrap();
        let page_key = PageKey::from_signing_key(&signer);
        let contact = node(0xc6);
        let claim = PageClaim::sign(&signer, contact);
        let (menu, menu_html, menu_hash) = signed_page(&signer, "menu", 5, now, false);
        let shelf = PageShelf::from_headers(100, std::slice::from_ref(&menu));
        store
            .record_claim_with_shelf(&claim, &shelf, contact, now)
            .unwrap();
        let candidate = store.ahead_candidate(contact, now + 1).unwrap();
        let AskStartOutcome::Send { asked_ms, .. } = store
            .begin_ahead_ask(contact, &candidate, now + 1)
            .unwrap()
            .unwrap()
        else {
            panic!("ahead ask should start");
        };
        store
            .record_ahead_ask_sent(contact, asked_ms, "nearby", now + 1)
            .unwrap();
        store
            .store_received_visit(&menu, &menu_html, &menu_hash, now + 2, contact)
            .unwrap();
        assert!(store.is_ahead_copy(&page_key, &shelf_label("menu")));
        let revision = store.revision();
        // Internal reads (checks and reporting) return HTML but never clear the ahead flag.
        let read = store.read(&page_key, &shelf_label("menu")).unwrap();
        assert_eq!(read.html.as_deref(), Some(menu_html.as_slice()));
        assert!(store.is_ahead_copy(&page_key, &shelf_label("menu")));
        assert_eq!(store.revision(), revision);
        let (_, html) = store
            .read_for_send(&page_key, &shelf_label("menu"))
            .unwrap();
        assert_eq!(html, menu_html);
        assert!(store.is_ahead_copy(&page_key, &shelf_label("menu")));
        // It survives a restart and stays an unopened ahead copy until the user opens it.
        let reopened = state.open(&id);
        assert!(reopened.is_ahead_copy(&page_key, &shelf_label("menu")));
        assert!(reopened.is_visit(&page_key, &shelf_label("menu")));
        assert!(
            reopened
                .read(&page_key, &shelf_label("menu"))
                .unwrap()
                .html
                .is_some()
        );
        assert!(reopened.is_ahead_copy(&page_key, &shelf_label("menu")));
        let opened = reopened
            .read_opened(&page_key, &shelf_label("menu"))
            .unwrap();
        assert!(opened.html.is_some());
        assert!(!reopened.is_ahead_copy(&page_key, &shelf_label("menu")));
        assert!(reopened.is_visit(&page_key, &shelf_label("menu")));
        assert!(reopened.revision() != revision);
        // Getting a different same-version copy in a chat clears both visit and ahead flags.
        let signer2 = SigningKey::from_seed([0x97; 32]).unwrap();
        let contact2 = node(0xc7);
        let claim2 = PageClaim::sign(&signer2, contact2);
        let (page, page_html, page_hash) = signed_page(&signer2, "page", 5, now + 10, false);
        let key2 = page.page_key;
        let shelf2 = PageShelf::from_headers(100, std::slice::from_ref(&page));
        reopened
            .record_claim_with_shelf(&claim2, &shelf2, contact2, now + 10)
            .unwrap();
        let candidate2 = reopened.ahead_candidate(contact2, now + 11).unwrap();
        let AskStartOutcome::Send { asked_ms: a2, .. } = reopened
            .begin_ahead_ask(contact2, &candidate2, now + 11)
            .unwrap()
            .unwrap()
        else {
            panic!("ahead ask should start");
        };
        reopened
            .record_ahead_ask_sent(contact2, a2, "nearby", now + 11)
            .unwrap();
        reopened
            .store_received_visit(&page, &page_html, &page_hash, now + 12, contact2)
            .unwrap();
        assert!(reopened.is_ahead_copy(&key2, &shelf_label("page")));
        // Same version, other bytes, arriving in a chat: visit and ahead flags go.
        let other_html = b"<p>other bytes</p>";
        let other_header = PageHeader::sign(
            &signer2,
            &shelf_label("page"),
            5,
            now + 10,
            0,
            false,
            "Title",
            "",
            other_html.len() as u32,
            page_content_hash(other_html),
        )
        .unwrap();
        let other_hash = item_hash(&[other_header.bytes(), other_html].concat());
        let outcome = reopened
            .store_received_from(&other_header, other_html, &other_hash, now + 13, contact2)
            .unwrap();
        assert!(matches!(outcome, ReceivedOutcome::Conflict { .. }));
        assert!(!reopened.is_visit(&key2, &shelf_label("page")));
        assert!(!reopened.is_ahead_copy(&key2, &shelf_label("page")));
    }
}
