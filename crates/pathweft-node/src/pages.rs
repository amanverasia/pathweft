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
    MAX_PAGE_HTML_BYTES, PageError, PageHeader, PageKey, PageLabel, check_page_not_future,
    next_page_version, page_content_hash, validate_label, validate_name, validate_title,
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
            PageError::BadKey | PageError::BadHeader | PageError::BadClaim | PageError::BadLink => {
                PageStoreError::BadHeader
            }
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
}

impl PageEntry {
    fn view(&self, claim: ClaimState, own: bool) -> PageView {
        PageView {
            header: self.header.clone(),
            own,
            conflict: self.conflict,
            claim,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Counter {
    version: u64,
    publish_ms: u64,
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
        }
    }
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
            let Some(candidate) = inner
                .evictable_notices(now_ms, Some(&slot))
                .into_iter()
                .next()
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
        let previous_entry = inner.pages.insert(
            slot.clone(),
            PageEntry {
                header: header.clone(),
                sender: None,
                conflict: false,
                claim,
            },
        );
        if let Err(error) = self.save_index(&inner) {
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
        })
    }

    /// Take down an own page: a higher-version gone header, HTML deleted, notice kept.
    /// Taking down an already taken-down page returns its stored notice again.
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
            let revision = inner.revision;
            return Ok(PublishOutcome {
                header,
                revision,
                already_gone: true,
            });
        }
        let title = existing.header.title.clone();
        let name = existing.header.name.clone();
        let old_version = existing.header.page_version;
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
        let previous = inner.pages.insert(
            slot.clone(),
            PageEntry {
                header: header.clone(),
                sender: None,
                conflict: false,
                claim,
            },
        );
        if let Err(error) = self.save_index(&inner) {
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
        if let Some(existing) = inner.pages.get(&slot) {
            let existing_version = existing.header.page_version;
            if header.page_version < existing_version {
                return Ok(ReceivedOutcome::Older {
                    header: existing.header.clone(),
                });
            }
            if header.page_version == existing_version {
                if header.bytes() == existing.header.bytes() {
                    return Ok(ReceivedOutcome::Identical {
                        header: existing.header.clone(),
                    });
                }
                // Same version, other bytes: keep the first and mark the conflict.
                let existing_header = existing.header.clone();
                if !existing.conflict {
                    inner.pages.get_mut(&slot).unwrap().conflict = true;
                    if let Err(error) = self.save_index(&inner) {
                        inner.pages.get_mut(&slot).unwrap().conflict = false;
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
        let mut evicted: Vec<((PageKey, PageLabel), PageEntry)> = Vec::new();
        if inner.received_over_limit(old_entry.as_ref(), received_size, sender, header.gone) {
            for candidate in inner.evictable_notices(now_ms, Some(&slot)) {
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
        // Check whether dropping all evictable old notices would make room.
        let candidates = inner.evictable_notices(now_ms, Some(&slot));
        let old_size = existing.map(Inner::entry_bytes).unwrap_or(0);
        let old_received = existing.is_some_and(|entry| entry.sender.is_some());
        let old_same_sender = existing.is_some_and(|entry| entry.sender == Some(sender));
        let sender_evicted = candidates
            .iter()
            .filter(|slot| {
                inner
                    .pages
                    .get(*slot)
                    .is_some_and(|entry| entry.sender == Some(sender))
            })
            .count();
        let total_pages =
            inner.pages.len() - candidates.len() - usize::from(existing.is_some()) + 1;
        let total_bytes = inner.used_bytes() - old_size + size;
        let received_pages =
            inner.received_pages() - candidates.len() - usize::from(old_received) + 1;
        let received_bytes =
            inner.received_bytes() - if old_received { old_size } else { 0 } + size;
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

    pub(crate) fn read(
        &self,
        key: &PageKey,
        label: &PageLabel,
    ) -> Result<ReadOutcome, PageStoreError> {
        let inner = self.inner.lock().unwrap();
        let blocked = inner.blocks.contains(key);
        let page = inner
            .pages
            .get(&(*key, label.clone()))
            .map(|entry| entry.view(inner.claim_state(key), inner.owns_key(key)));
        let html = match &page {
            Some(view) if !view.header.gone => Some(self.read_html(key, label, &view.header)?),
            _ => None,
        };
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
        inner.pages.remove(&slot);
        if let Err(error) = self.save_index(&inner) {
            inner.pages.insert(slot, entry);
            return Err(error);
        }
        self.remove_html_files_for(key, label, None);
        inner.bump();
        Ok(DeleteOutcome {
            deleted: 1,
            freed,
            revision: inner.revision,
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
        if newly_blocked || removed_count > 0 {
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
        let key = claim.page_key;
        let mut inner = self.inner.lock().unwrap();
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
            Some(&existing) if existing == contact => Ok(ClaimOutcome::Same),
            Some(_) => {
                if inner.claim_conflicts.contains(&key) {
                    return Ok(ClaimOutcome::Same);
                }
                if rate_limited {
                    return Ok(ClaimOutcome::Full);
                }
                inner.claim_conflicts.insert(key);
                if let Err(error) = self.save_claims(&inner) {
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
                let _ = self.save_index(&inner);
                inner.bump();
                Ok(ClaimOutcome::Conflict {
                    revision: inner.revision,
                })
            }
            None => {
                if rate_limited {
                    return Ok(ClaimOutcome::Full);
                }
                let owned_by_contact = inner
                    .claims
                    .values()
                    .filter(|owner| **owner == contact)
                    .count();
                if owned_by_contact >= MAX_CLAIMS_PER_CONTACT
                    || inner.claims.len() >= MAX_PAGE_CLAIMS
                {
                    return Ok(ClaimOutcome::Full);
                }
                inner.claims.insert(key, contact);
                if let Err(error) = self.save_claims(&inner) {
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
                let _ = self.save_index(&inner);
                inner.bump();
                Ok(ClaimOutcome::First {
                    revision: inner.revision,
                })
            }
        }
    }

    /// Forget every page key claimed by `contact` (on removing or blocking them). Returns
    /// the new revision when something changed, so the app can refresh "your contact".
    pub(crate) fn forget_contact(&self, contact: NodeId) -> Result<Option<u64>, PageStoreError> {
        let mut inner = self.inner.lock().unwrap();
        inner.claim_attempts.remove(&contact);
        let keys: Vec<PageKey> = inner
            .claims
            .iter()
            .filter_map(|(key, owner)| (*owner == contact).then_some(*key))
            .collect();
        if keys.is_empty() {
            return Ok(None);
        }
        let saved_claims = inner.claims.clone();
        let saved_conflicts = inner.claim_conflicts.clone();
        for key in &keys {
            inner.claims.remove(key);
            inner.claim_conflicts.remove(key);
        }
        if let Err(error) = self.save_claims(&inner) {
            inner.claims = saved_claims;
            inner.claim_conflicts = saved_conflicts;
            return Err(error);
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
        let _ = self.save_index(&inner);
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
}
